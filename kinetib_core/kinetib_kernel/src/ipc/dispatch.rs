//! Protocol-to-application adapter. The kernel is the authority for identity,
//! session scope and data residency; clients never submit an authoritative user ID.

use crate::handlers::auth::{
    authenticate_session, begin_google_authentication, handle_google_sign_in,
    handle_link_google_identity, handle_login_with_storage, handle_signup, logout, refresh_session,
    register_cloud_device, revoke_cloud_device,
};
use crate::handlers::feedback;
use crate::sessions::SessionIdentity;
use crate::state::KernelState;
use kinetib_app::budgets::{self as budgets, BudgetError, BudgetView, NewBudget};
use kinetib_app::transactions::{
    self as tx, FieldChange as AppFieldChange, NewTransaction, TransactionError,
    TransactionRecurringFrequency, TransactionUpdate,
};
use kinetib_ipc_protocol::{
    BudgetPage, BudgetRecord, Command, CreateBudgetRequest, CreateTransactionRequest,
    DeleteBudgetResult, DeleteTransactionResult, ErrorCode, FeedbackSubmissionRequest, FieldChange,
    IpcError, LogoutResult, RecurringFrequency, RequestEnvelope, RequestValidationError,
    ResponseEnvelope, ResponsePayload, SessionStatus, StorageMode, TransactionPage,
    TransactionReceiptData, TransactionRecord, UpdateBudgetRequest, UpdateTransactionRequest,
    IPC_PROTOCOL_VERSION,
};
use std::sync::{atomic::Ordering, Arc};
use zeroize::Zeroize;

pub async fn dispatch(state: &Arc<KernelState>, mut request: RequestEnvelope) -> ResponseEnvelope {
    let request_id = request.request_id;
    let validation = request.validate();
    // A bearer token is moved into a zeroize-on-drop guard after validation so
    // early returns and async cancellation do not leave it in a plain String.
    let session_token_guard = request.session_token.take().map(zeroize::Zeroizing::new);
    let session_token = session_token_guard.as_deref().map(String::as_str);
    let result = match validation {
        Err(error) => Err(IpcError {
            code: validation_error_code(error),
        }),
        Ok(()) => match request.command {
            Command::Login { mut password, .. } => {
                // v6 requires an explicit storage mode. The legacy command
                // cannot safely choose CloudSync implicitly or create a
                // memory-only cloud session that bypasses device revocation.
                password.zeroize();
                Err(IpcError {
                    code: ErrorCode::NotImplemented,
                })
            }
            Command::SignUp {
                display_name,
                email,
                password,
                storage_mode,
            } => {
                let password = zeroize::Zeroizing::new(password);
                let result =
                    handle_signup(state, &display_name, &email, &password, storage_mode).await;
                result
                    .map(ResponsePayload::Authenticated)
                    .map_err(|code| IpcError { code })
            }
            Command::LoginWithStorage {
                email,
                password,
                storage_mode,
            } => {
                let password = zeroize::Zeroizing::new(password);
                let result =
                    handle_login_with_storage(state, &email, &password, storage_mode).await;
                result
                    .map(ResponsePayload::Authenticated)
                    .map_err(|code| IpcError { code })
            }
            Command::BeginGoogleAuthentication => begin_google_authentication(state)
                .map(ResponsePayload::GoogleAuthChallenge)
                .map_err(|code| IpcError { code }),
            Command::GoogleSignIn {
                id_token, nonce, ..
            } => {
                let id_token = zeroize::Zeroizing::new(id_token);
                let nonce = zeroize::Zeroizing::new(nonce);
                handle_google_sign_in(state, &id_token, &nonce, false)
                    .await
                    .map(ResponsePayload::Authenticated)
                    .map_err(|code| IpcError { code })
            }
            Command::GoogleSignUp {
                id_token, nonce, ..
            } => {
                let id_token = zeroize::Zeroizing::new(id_token);
                let nonce = zeroize::Zeroizing::new(nonce);
                handle_google_sign_in(state, &id_token, &nonce, true)
                    .await
                    .map(ResponsePayload::Authenticated)
                    .map_err(|code| IpcError { code })
            }
            Command::LinkGoogleIdentity { id_token, nonce } => {
                let id_token = zeroize::Zeroizing::new(id_token);
                let nonce = zeroize::Zeroizing::new(nonce);
                let token = session_token.unwrap_or_default();
                handle_link_google_identity(state, token, &id_token, &nonce)
                    .await
                    .map(|()| ResponsePayload::GoogleIdentityLinked)
                    .map_err(|code| IpcError { code })
            }
            Command::RefreshSession { refresh_token } => {
                let refresh_token = zeroize::Zeroizing::new(refresh_token);
                refresh_session(state, refresh_token)
                    .await
                    .map(ResponsePayload::Authenticated)
                    .map_err(|code| IpcError { code })
            }
            Command::RegisterCloudDevice { registration } => {
                let token = session_token.unwrap_or_default();
                register_cloud_device(state, token, registration)
                    .await
                    .map(ResponsePayload::CloudDeviceRegistered)
                    .map_err(|code| IpcError { code })
            }
            Command::RevokeCloudDevice { device_id } => {
                let token = session_token.unwrap_or_default();
                revoke_cloud_device(state, token, device_id)
                    .await
                    .map(ResponsePayload::CloudDeviceRevoked)
                    .map_err(|code| IpcError { code })
            }
            Command::Logout => {
                let token = session_token.unwrap_or_default();
                logout(state, token)
                    .await
                    .map(|revoked| ResponsePayload::LoggedOut(LogoutResult { revoked }))
                    .map_err(|code| IpcError { code })
            }
            Command::CheckSession => {
                let token = session_token.unwrap_or_default();
                match authenticate_session(state, token).await {
                    Ok(identity) => Ok(ResponsePayload::SessionStatus(SessionStatus {
                        authenticated: true,
                        storage_mode: Some(identity.storage_mode),
                        provider: Some(identity.provider),
                        expires_at_unix_seconds: Some(identity.expires_at_unix_seconds),
                    })),
                    Err(_) => Err(IpcError {
                        code: ErrorCode::Unauthenticated,
                    }),
                }
            }
            Command::SubmitFeedback { submission } => {
                dispatch_feedback(state, session_token, submission).await
            }
            Command::GetFeedbackStatus { submission_id } => {
                async {
                    let identity = authenticate_session(state, session_token.unwrap_or_default())
                        .await
                        .map_err(|_| IpcError {
                            code: ErrorCode::Unauthenticated,
                        })?;

                    feedback::get_status(state, &identity, submission_id)
                        .await
                        .map(ResponsePayload::FeedbackStatus)
                        .map_err(|code| {
                            if code == ErrorCode::Internal {
                                tracing::warn!("feedback status lookup failed");
                            }

                            IpcError { code }
                        })
                }
                .await
            }

            // Protocol v5 contracts are deliberately introduced before their
            // persistence/application handlers. Fail explicitly rather than
            // silently acknowledging a cloud operation that is not wired yet.
            Command::GetCloudStatus
            | Command::BeginSynchronization { .. }
            | Command::PushSyncOperations { .. }
            | Command::PullSyncChanges { .. }
            | Command::AcknowledgeSyncCursor { .. }
            | Command::GetSyncOperationResult { .. }
            | Command::ResolveSyncConflict { .. }
            | Command::SwitchToLocalOnly => {
                dispatch_cloud_v5_not_implemented(state, session_token).await
            }
            Command::ListTransactions { page, page_size } => {
                dispatch_transaction(
                    state,
                    session_token,
                    TransactionOperation::List { page, page_size },
                )
                .await
            }
            Command::CreateTransaction { transaction } => {
                dispatch_transaction(
                    state,
                    session_token,
                    TransactionOperation::Create(map_create_request(transaction)),
                )
                .await
            }
            Command::UpdateTransaction { transaction } => {
                dispatch_transaction(
                    state,
                    session_token,
                    TransactionOperation::Update(map_update_request(transaction)),
                )
                .await
            }
            Command::DeleteTransaction { transaction_id } => {
                dispatch_transaction(
                    state,
                    session_token,
                    TransactionOperation::Delete { transaction_id },
                )
                .await
            }
            Command::GetTransactionReceipt { transaction_id } => {
                dispatch_transaction(
                    state,
                    session_token,
                    TransactionOperation::Receipt { transaction_id },
                )
                .await
            }
            Command::ListBudgets => {
                dispatch_budget(state, session_token, BudgetOperation::List).await
            }
            Command::CreateBudget { budget } => {
                dispatch_budget(
                    state,
                    session_token,
                    BudgetOperation::Create(map_new_budget(budget)),
                )
                .await
            }
            Command::UpdateBudget { budget } => {
                dispatch_budget(
                    state,
                    session_token,
                    BudgetOperation::Update {
                        id: budget.id,
                        expected_revision: budget.expected_revision,
                        input: map_new_budget_from_update(budget),
                    },
                )
                .await
            }
            Command::DeleteBudget { budget } => {
                dispatch_budget(
                    state,
                    session_token,
                    BudgetOperation::Delete {
                        id: budget.id,
                        expected_revision: budget.expected_revision,
                    },
                )
                .await
            }
        },
    };

    if result.is_err() {
        state.metrics.dispatch_error();
    }

    ResponseEnvelope {
        protocol_version: IPC_PROTOCOL_VERSION,
        request_id,
        result,
    }
}

/// Keep the protocol-v5 placeholder fail-closed: only a real authenticated
/// CloudSync session may learn that the cloud handler is pending. A syntactically
/// valid but forged token must not be treated as an authenticated principal.
async fn dispatch_cloud_v5_not_implemented(
    state: &Arc<KernelState>,
    session_token: Option<&str>,
) -> Result<ResponsePayload, IpcError> {
    let identity = authenticate_session(state, session_token.unwrap_or_default())
        .await
        .map_err(|_| IpcError {
            code: ErrorCode::Unauthenticated,
        })?;

    if identity.storage_mode != StorageMode::CloudSync {
        return Err(IpcError {
            code: ErrorCode::Forbidden,
        });
    }

    Err(IpcError {
        code: ErrorCode::NotImplemented,
    })
}

async fn dispatch_feedback(
    state: &Arc<KernelState>,
    session_token: Option<&str>,
    submission: FeedbackSubmissionRequest,
) -> Result<ResponsePayload, IpcError> {
    let identity = authenticate_session(state, session_token.unwrap_or_default())
        .await
        .map_err(|_| IpcError {
            code: ErrorCode::Unauthenticated,
        })?;

    feedback::submit(state, &identity, &submission)
        .await
        .map(ResponsePayload::FeedbackSubmitted)
        .map_err(|code| {
            if code == ErrorCode::Internal {
                tracing::warn!("feedback persistence failed");
            }
            IpcError { code }
        })
}

enum BudgetOperation {
    List,
    Create(NewBudget),
    Update {
        id: i64,
        expected_revision: i64,
        input: NewBudget,
    },
    Delete {
        id: i64,
        expected_revision: i64,
    },
}

async fn dispatch_budget(
    state: &Arc<KernelState>,
    session_token: Option<&str>,
    operation: BudgetOperation,
) -> Result<ResponsePayload, IpcError> {
    let identity = authenticate_session(state, session_token.unwrap_or_default())
        .await
        .map_err(|_| IpcError {
            code: ErrorCode::Unauthenticated,
        })?;

    // The CloudSync worker applies the complete additive migration directory.
    // Never route a budget request to a cloud schema before that migration is ready.
    if identity.storage_mode == StorageMode::CloudSync
        && !state.cloud_schema_ready.load(Ordering::Acquire)
    {
        return Err(IpcError {
            code: ErrorCode::Busy,
        });
    }

    perform_budget(state, &identity, operation)
        .await
        .map_err(|error| {
            let code = budget_error_code(&error);
            tracing::warn!(error = %error, "budget operation failed");
            IpcError { code }
        })
}

async fn perform_budget(
    state: &Arc<KernelState>,
    identity: &SessionIdentity,
    operation: BudgetOperation,
) -> Result<ResponsePayload, BudgetError> {
    let now_unix = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()
        .and_then(|duration| i64::try_from(duration.as_secs()).ok())
        .ok_or(BudgetError::InvalidInput)?;

    match (identity.storage_mode, operation) {
        (StorageMode::LocalOnly, BudgetOperation::List) => {
            let items = budgets::list_budgets_local(&state.local_db, &identity.principal).await?;
            Ok(ResponsePayload::Budgets(map_budget_page(items)))
        }
        (StorageMode::CloudSync, BudgetOperation::List) => {
            let db = state.db.as_ref().ok_or(BudgetError::Database)?;
            let items = budgets::list_budgets(db, &identity.principal).await?;
            Ok(ResponsePayload::Budgets(map_budget_page(items)))
        }
        (StorageMode::LocalOnly, BudgetOperation::Create(input)) => {
            let record =
                budgets::create_budget_local(&state.local_db, &identity.principal, input, now_unix)
                    .await?;
            Ok(ResponsePayload::BudgetCreated(map_budget_record(record)))
        }
        (StorageMode::CloudSync, BudgetOperation::Create(input)) => {
            let db = state.db.as_ref().ok_or(BudgetError::Database)?;
            let record = budgets::create_budget(db, &identity.principal, input, now_unix).await?;
            Ok(ResponsePayload::BudgetCreated(map_budget_record(record)))
        }
        (
            StorageMode::LocalOnly,
            BudgetOperation::Update {
                id,
                expected_revision,
                input,
            },
        ) => {
            let record = budgets::update_budget_local(
                &state.local_db,
                &identity.principal,
                id,
                expected_revision,
                input,
                now_unix,
            )
            .await?;
            Ok(ResponsePayload::BudgetUpdated(map_budget_record(record)))
        }
        (
            StorageMode::CloudSync,
            BudgetOperation::Update {
                id,
                expected_revision,
                input,
            },
        ) => {
            let db = state.db.as_ref().ok_or(BudgetError::Database)?;
            let record = budgets::update_budget(
                db,
                &identity.principal,
                id,
                expected_revision,
                input,
                now_unix,
            )
            .await?;
            Ok(ResponsePayload::BudgetUpdated(map_budget_record(record)))
        }
        (
            StorageMode::LocalOnly,
            BudgetOperation::Delete {
                id,
                expected_revision,
            },
        ) => {
            let result = budgets::delete_budget_local(
                &state.local_db,
                &identity.principal,
                id,
                expected_revision,
            )
            .await?;
            Ok(ResponsePayload::BudgetDeleted(map_budget_delete(result)))
        }
        (
            StorageMode::CloudSync,
            BudgetOperation::Delete {
                id,
                expected_revision,
            },
        ) => {
            let db = state.db.as_ref().ok_or(BudgetError::Database)?;
            let result =
                budgets::delete_budget(db, &identity.principal, id, expected_revision).await?;
            Ok(ResponsePayload::BudgetDeleted(map_budget_delete(result)))
        }
    }
}

fn map_new_budget(input: CreateBudgetRequest) -> NewBudget {
    NewBudget {
        category: input.category,
        amount_minor_units: input.amount_minor_units,
        period_start_unix: input.period_start_unix,
        period_end_unix: input.period_end_unix,
    }
}

fn map_new_budget_from_update(input: UpdateBudgetRequest) -> NewBudget {
    NewBudget {
        category: input.category,
        amount_minor_units: input.amount_minor_units,
        period_start_unix: input.period_start_unix,
        period_end_unix: input.period_end_unix,
    }
}

fn map_budget_page(items: Vec<BudgetView>) -> BudgetPage {
    BudgetPage {
        items: items.into_iter().map(map_budget_record).collect(),
    }
}

fn map_budget_record(record: BudgetView) -> BudgetRecord {
    BudgetRecord {
        id: record.id,
        sync_id: record.sync_id,
        category: record.category,
        amount_minor_units: record.amount_minor_units,
        spent_minor_units: record.spent_minor_units,
        planned_commitment_minor_units: record.planned_commitment_minor_units,
        committed_minor_units: record.committed_minor_units,
        remaining_minor_units: record.remaining_minor_units,
        utilization_percent_x100: record.utilization_percent_x100,
        committed_utilization_percent_x100: record.committed_utilization_percent_x100,
        period_start_unix: record.period_start_unix,
        period_end_unix: record.period_end_unix,
        is_active: record.is_active,
        revision: record.revision,
    }
}

fn map_budget_delete(result: budgets::BudgetDeleteResult) -> DeleteBudgetResult {
    DeleteBudgetResult {
        budget_id: result.budget_id,
        deleted: result.deleted,
    }
}

fn budget_error_code(error: &BudgetError) -> ErrorCode {
    match error {
        BudgetError::InvalidInput | BudgetError::ResponseTooLarge => ErrorCode::InvalidRequest,
        BudgetError::NotFoundOrStale | BudgetError::PeriodConflict => ErrorCode::Conflict,
        BudgetError::Database | BudgetError::InvalidStoredRecord => ErrorCode::Internal,
    }
}

enum TransactionOperation {
    List { page: u32, page_size: u16 },
    Create(NewTransaction),
    Update(TransactionUpdate),
    Delete { transaction_id: i64 },
    Receipt { transaction_id: i64 },
}

async fn dispatch_transaction(
    state: &Arc<KernelState>,
    session_token: Option<&str>,
    operation: TransactionOperation,
) -> Result<ResponsePayload, IpcError> {
    let token = session_token.unwrap_or_default();
    let identity = authenticate_session(state, token)
        .await
        .map_err(|_| IpcError {
            code: ErrorCode::Unauthenticated,
        })?;

    // CloudSync UPDATE now resets recurrence metadata in the same SQL
    // statement. Keep it behind the cloud schema-readiness gate.
    if identity.storage_mode == StorageMode::CloudSync
        && matches!(&operation, TransactionOperation::Update(_))
        && !state.cloud_schema_ready.load(Ordering::Acquire)
    {
        return Err(IpcError {
            code: ErrorCode::Busy,
        });
    }

    perform_transaction(state, &identity, operation)
        .await
        .map_err(|error| {
            let code = transaction_error_code(&error);
            tracing::warn!(error = %error, "transaction operation failed");
            IpcError { code }
        })
}

async fn perform_transaction(
    state: &Arc<KernelState>,
    identity: &SessionIdentity,
    operation: TransactionOperation,
) -> Result<ResponsePayload, TransactionError> {
    match identity.storage_mode {
        StorageMode::LocalOnly => match operation {
            TransactionOperation::List { page, page_size } => {
                tx::list_transactions_local(&state.local_db, &identity.principal, page, page_size)
                    .await
                    .map(map_transaction_page)
                    .map(ResponsePayload::Transactions)
            }
            TransactionOperation::Create(input) => {
                tx::create_transaction_local(&state.local_db, &identity.principal, input)
                    .await
                    .map(map_transaction_record)
                    .map(ResponsePayload::TransactionCreated)
            }
            TransactionOperation::Update(input) => {
                tx::update_transaction_local(&state.local_db, &identity.principal, input)
                    .await
                    .map(map_transaction_record)
                    .map(ResponsePayload::TransactionUpdated)
            }
            TransactionOperation::Delete { transaction_id } => {
                tx::delete_transaction_local(&state.local_db, &identity.principal, transaction_id)
                    .await
                    .map(map_delete_result)
                    .map(ResponsePayload::TransactionDeleted)
            }
            TransactionOperation::Receipt { transaction_id } => tx::get_transaction_receipt_local(
                &state.local_db,
                &identity.principal,
                transaction_id,
            )
            .await
            .map(map_receipt_data)
            .map(ResponsePayload::TransactionReceipt),
        },
        StorageMode::CloudSync => {
            let db = state.db.as_ref().ok_or(TransactionError::Database)?;
            match operation {
                TransactionOperation::List { page, page_size } => {
                    tx::list_transactions(db, &identity.principal, page, page_size)
                        .await
                        .map(map_transaction_page)
                        .map(ResponsePayload::Transactions)
                }
                TransactionOperation::Create(input) => {
                    tx::create_transaction(db, &identity.principal, input)
                        .await
                        .map(map_transaction_record)
                        .map(ResponsePayload::TransactionCreated)
                }
                TransactionOperation::Update(input) => {
                    tx::update_transaction(db, &identity.principal, input)
                        .await
                        .map(map_transaction_record)
                        .map(ResponsePayload::TransactionUpdated)
                }
                TransactionOperation::Delete { transaction_id } => {
                    tx::delete_transaction(db, &identity.principal, transaction_id)
                        .await
                        .map(map_delete_result)
                        .map(ResponsePayload::TransactionDeleted)
                }
                TransactionOperation::Receipt { transaction_id } => {
                    tx::get_transaction_receipt(db, &identity.principal, transaction_id)
                        .await
                        .map(map_receipt_data)
                        .map(ResponsePayload::TransactionReceipt)
                }
            }
        }
    }
}

fn map_create_request(request: CreateTransactionRequest) -> NewTransaction {
    NewTransaction {
        name: request.name,
        price: request.price,
        description: request.description,
        datetime_unix_seconds: request.datetime_unix_seconds,
        category: request.category,
        is_recurring: request.is_recurring,
        recurring_frequency: request.recurring_frequency.map(map_recurring_frequency),
    }
}

fn map_update_request(request: UpdateTransactionRequest) -> TransactionUpdate {
    TransactionUpdate {
        id: request.id,
        name: map_field_change(request.name, |value| value),
        price: map_field_change(request.price, |value| value),
        description: map_field_change(request.description, |value| value),
        datetime_unix_seconds: map_field_change(request.datetime_unix_seconds, |value| value),
        category: map_field_change(request.category, |value| value),
        is_recurring: map_field_change(request.is_recurring, |value| value),
        recurring_frequency: map_field_change(request.recurring_frequency, map_recurring_frequency),
    }
}

fn map_field_change<T, U>(change: FieldChange<T>, map: impl FnOnce(T) -> U) -> AppFieldChange<U> {
    match change {
        FieldChange::Unchanged => AppFieldChange::Unchanged,
        FieldChange::Set(value) => AppFieldChange::Set(map(value)),
        FieldChange::Clear => AppFieldChange::Clear,
    }
}

fn map_recurring_frequency(frequency: RecurringFrequency) -> TransactionRecurringFrequency {
    match frequency {
        RecurringFrequency::Daily => TransactionRecurringFrequency::Daily,
        RecurringFrequency::Weekly => TransactionRecurringFrequency::Weekly,
        RecurringFrequency::Monthly => TransactionRecurringFrequency::Monthly,
    }
}

fn map_transaction_page(page: tx::TransactionPage) -> TransactionPage {
    TransactionPage {
        page: page.page,
        page_size: page.page_size,
        has_more: page.has_more,
        items: page.items.into_iter().map(map_transaction_record).collect(),
    }
}

fn map_transaction_record(record: tx::TransactionRecord) -> TransactionRecord {
    TransactionRecord {
        id: record.id,
        sync_id: record.sync_id,
        revision: record.revision,
        name: record.name,
        price: record.price,
        description: record.description,
        datetime_unix_seconds: record.datetime_unix_seconds,
        category: record.category,
        is_recurring: record.is_recurring,
        recurring_frequency: record.recurring_frequency.map(|frequency| match frequency {
            TransactionRecurringFrequency::Daily => RecurringFrequency::Daily,
            TransactionRecurringFrequency::Weekly => RecurringFrequency::Weekly,
            TransactionRecurringFrequency::Monthly => RecurringFrequency::Monthly,
        }),
        receipt_url: record.receipt_url,
    }
}

fn map_delete_result(result: tx::TransactionDeleteResult) -> DeleteTransactionResult {
    DeleteTransactionResult {
        transaction_id: result.transaction_id,
        deleted: result.deleted,
    }
}

fn map_receipt_data(receipt: tx::TransactionReceiptData) -> TransactionReceiptData {
    TransactionReceiptData {
        transaction_id: receipt.transaction_id,
        name: receipt.name,
        price: receipt.price,
        description: receipt.description,
        datetime_unix_seconds: receipt.datetime_unix_seconds,
        category: receipt.category,
    }
}

fn validation_error_code(error: RequestValidationError) -> ErrorCode {
    match error {
        RequestValidationError::UnsupportedProtocolVersion => ErrorCode::UnsupportedProtocolVersion,
        RequestValidationError::MissingSessionToken
        | RequestValidationError::InvalidSessionToken => ErrorCode::Unauthenticated,
        RequestValidationError::InvalidPagination
        | RequestValidationError::InvalidRequestId
        | RequestValidationError::UnexpectedSessionToken
        | RequestValidationError::InvalidCredentialsPayload
        | RequestValidationError::InvalidGoogleCredential
        | RequestValidationError::InvalidDisplayName
        | RequestValidationError::InvalidGoogleNonce
        | RequestValidationError::InvalidRefreshToken
        | RequestValidationError::InvalidDeviceId
        | RequestValidationError::InvalidTransactionPayload
        | RequestValidationError::InvalidBudgetPayload
        | RequestValidationError::InvalidFeedbackPayload
        | RequestValidationError::InvalidFeedbackSubmissionId
        | RequestValidationError::InvalidCloudDevicePayload
        | RequestValidationError::InvalidSyncOperationBatch
        | RequestValidationError::InvalidSyncPullLimit
        | RequestValidationError::InvalidSyncOperationId
        | RequestValidationError::InvalidConflictResolution => ErrorCode::InvalidRequest,
    }
}

fn transaction_error_code(error: &TransactionError) -> ErrorCode {
    match error {
        TransactionError::InvalidInput
        | TransactionError::InvalidPagination
        | TransactionError::ResponseTooLarge => ErrorCode::InvalidRequest,
        TransactionError::NotFound => ErrorCode::NotFound,
        TransactionError::Database
        | TransactionError::InvalidStoredPrice
        | TransactionError::InvalidStoredFieldLength
        | TransactionError::InvalidStoredRecord
        | TransactionError::InvalidStoredRecurringFrequency => ErrorCode::Internal,
    }
}

#[cfg(test)]
mod tests {
    use super::{transaction_error_code, validation_error_code};
    use kinetib_app::transactions::TransactionError;
    use kinetib_ipc_protocol::{ErrorCode, RequestValidationError};

    #[test]
    fn maps_missing_token_to_unauthenticated() {
        assert_eq!(
            validation_error_code(RequestValidationError::MissingSessionToken),
            ErrorCode::Unauthenticated
        );
    }

    #[test]
    fn maps_invalid_google_credential_to_invalid_request() {
        assert_eq!(
            validation_error_code(RequestValidationError::InvalidGoogleCredential),
            ErrorCode::InvalidRequest
        );
    }

    #[test]
    fn maps_invalid_transaction_payload_to_invalid_request() {
        assert_eq!(
            validation_error_code(RequestValidationError::InvalidTransactionPayload),
            ErrorCode::InvalidRequest
        );
    }

    #[test]
    fn maps_not_found_without_database_diagnostics() {
        assert_eq!(
            transaction_error_code(&TransactionError::NotFound),
            ErrorCode::NotFound
        );
        assert_eq!(
            transaction_error_code(&TransactionError::Database),
            ErrorCode::Internal
        );
    }

    #[test]
    fn maps_oversized_response_to_invalid_request() {
        assert_eq!(
            transaction_error_code(&TransactionError::ResponseTooLarge),
            ErrorCode::InvalidRequest
        );
    }
}

#[cfg(test)]
mod sync_identity_mapping_tests {
    use super::{map_budget_record, map_transaction_record};
    use kinetib_app::budgets::BudgetView;
    use kinetib_app::transactions::{TransactionRecord, TransactionRecurringFrequency};
    use uuid::Uuid;

    #[test]
    fn transaction_mapper_preserves_cloud_and_profile_local_identity() {
        let sync_id = Uuid::from_u128(41);
        let cloud = TransactionRecord {
            id: 7,
            sync_id: Some(sync_id),
            revision: Some(3),
            name: "Cloud transaction".into(),
            price: 12.5,
            description: String::new(),
            datetime_unix_seconds: 1_800_000_000,
            category: "General".into(),
            is_recurring: true,
            recurring_frequency: Some(TransactionRecurringFrequency::Monthly),
            receipt_url: None,
        };
        let mapped = map_transaction_record(cloud);
        assert_eq!(mapped.sync_id, Some(sync_id));
        assert_eq!(mapped.revision, Some(3));

        let local_sync_id = Uuid::from_u128(42);
        let local = TransactionRecord {
            id: 8,
            sync_id: Some(local_sync_id),
            revision: Some(2),
            name: "Local transaction".into(),
            price: 1.0,
            description: String::new(),
            datetime_unix_seconds: 1_800_000_001,
            category: "General".into(),
            is_recurring: false,
            recurring_frequency: None,
            receipt_url: None,
        };
        let mapped = map_transaction_record(local);
        assert_eq!(mapped.sync_id, Some(local_sync_id));
        assert_eq!(mapped.revision, Some(2));
    }

    #[test]
    fn budget_mapper_preserves_cloud_identity_and_local_absence() {
        let cloud_sync_id = Uuid::from_u128(99);
        let cloud = BudgetView {
            id: 10,
            sync_id: Some(cloud_sync_id),
            category: "Food".into(),
            amount_minor_units: 20_000,
            spent_minor_units: 5_000,
            planned_commitment_minor_units: 0,
            committed_minor_units: 5_000,
            remaining_minor_units: 15_000,
            utilization_percent_x100: 2_500,
            committed_utilization_percent_x100: 2_500,
            period_start_unix: 1_800_000_000,
            period_end_unix: None,
            is_active: true,
            revision: 6,
        };
        let mapped = map_budget_record(cloud);
        assert_eq!(mapped.sync_id, Some(cloud_sync_id));
        assert_eq!(mapped.revision, 6);

        let local = BudgetView {
            id: 11,
            sync_id: None,
            category: "Transport".into(),
            amount_minor_units: 8_000,
            spent_minor_units: 1_000,
            planned_commitment_minor_units: 0,
            committed_minor_units: 1_000,
            remaining_minor_units: 7_000,
            utilization_percent_x100: 1_250,
            committed_utilization_percent_x100: 1_250,
            period_start_unix: 1_800_000_000,
            period_end_unix: None,
            is_active: true,
            revision: 2,
        };
        let mapped = map_budget_record(local);
        assert_eq!(mapped.sync_id, None);
        assert_eq!(mapped.revision, 2);
    }
}
