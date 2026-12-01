//! Request-correlated IPC client with bounded payloads, deadlines, and auth APIs.
//!
//! This crate transports authentication intent. It does not verify Google tokens,
//! choose a database, or grant permissions; those remain kernel/application duties.

use crate::config::ClientConfig;
use crate::error::{ClientError, TransportError};
use crate::timeout::with_timeout;
use crate::transport::PayloadTransport;
use kinetib_ipc_protocol::{
    decode_payload, encode_payload, BudgetPage, BudgetRecord, CloudDeviceId, Command,
    ConflictResolution, CreateBudgetRequest, CreateTransactionRequest, DeleteBudgetRequest,
    DeleteBudgetResult, DeleteTransactionResult, ErrorCode, FeedbackReceipt,
    FeedbackSubmissionRequest, FieldChange, IdentityProvider, RequestEnvelope, ResponseEnvelope,
    ResponsePayload, StorageMode, TransactionPage, TransactionReceiptData, TransactionRecord,
    UpdateBudgetRequest, UpdateTransactionRequest, IPC_PROTOCOL_VERSION, MAX_PAYLOAD_BYTES,
    MAX_REQUEST_PAYLOAD_BYTES,
};
use std::time::Duration;
use zeroize::{Zeroize, Zeroizing};

mod auth;
mod cloud_sync;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SessionMetadata {
    pub storage_mode: StorageMode,
    pub provider: IdentityProvider,
    pub expires_at_unix_seconds: Option<u64>,
}

pub struct IpcClient<T> {
    transport: T,
    config: ClientConfig,
    next_request_id: Option<u64>,
    session_token: Option<Zeroizing<String>>,
    refresh_token: Option<Zeroizing<String>>,
    session_metadata: Option<SessionMetadata>,
    registered_device_id: Option<CloudDeviceId>,
    unusable: bool,
}

impl<T: PayloadTransport> IpcClient<T> {
    pub fn new(transport: T, config: ClientConfig) -> Self {
        Self {
            transport,
            config,
            next_request_id: Some(1),
            session_token: None,
            refresh_token: None,
            session_metadata: None,
            registered_device_id: None,
            unusable: false,
        }
    }

    pub fn has_session(&self) -> bool {
        self.session_token.is_some()
    }

    /// Metadata is a UI hint only. Server-side session state remains authoritative.
    pub fn session_metadata(&self) -> Option<SessionMetadata> {
        self.session_metadata
    }

    /// Clears this client's in-memory token only. Use `logout()` to request server
    /// revocation as well. Tokens should not be persisted in ordinary UI settings.
    pub fn clear_local_session(&mut self) {
        self.session_token = None;
        self.refresh_token = None;
        self.session_metadata = None;
        self.registered_device_id = None;
    }

    pub async fn list_transactions(
        &mut self,
        page: u32,
        page_size: u16,
    ) -> Result<TransactionPage, ClientError> {
        let token = self
            .session_token
            .as_ref()
            .ok_or(ClientError::NotAuthenticated)?
            .as_str()
            .to_owned();

        let response = self
            .round_trip(Command::ListTransactions { page, page_size }, Some(token))
            .await;

        let payload = match response {
            Ok(payload) => payload,
            Err(error) => {
                if matches!(error, ClientError::Remote(ErrorCode::Unauthenticated)) {
                    self.clear_local_session();
                }
                return Err(error);
            }
        };

        match payload {
            ResponsePayload::Transactions(page)
                if page.is_well_formed()
                    && page.items.iter().all(|record| {
                        self.transaction_response_has_profile_identity(record.sync_id.is_some())
                    }) =>
            {
                Ok(page)
            }
            mut other => {
                #[cfg(not(target_arch = "wasm32"))]
                if let ResponsePayload::Transactions(page) = &other {
                    let page_well_formed = page.is_well_formed();

                    let profile_identity_rejections = page
                        .items
                        .iter()
                        .filter(|record| {
                            !self
                                .transaction_response_has_profile_identity(record.sync_id.is_some())
                        })
                        .count();

                    eprintln!(
                        "[KINETIB TRANSACTION VALIDATION] \
                         operation=ListTransactions, \
                         page={}, page_size={}, item_count={}, \
                         page_well_formed={}, profile_identity_rejections={}",
                        page.page,
                        page.page_size,
                        page.items.len(),
                        page_well_formed,
                        profile_identity_rejections,
                    );
                }

                let malformed = matches!(&other, ResponsePayload::Transactions(_));
                zeroize_payload(&mut other);
                self.unusable = true;

                Err(if malformed {
                    ClientError::MalformedResponse
                } else {
                    ClientError::UnexpectedResponse
                })
            }
        }
    }

    /// Create a transaction in the current authenticated storage scope.
    pub async fn create_transaction(
        &mut self,
        transaction: CreateTransactionRequest,
    ) -> Result<TransactionRecord, ClientError> {
        let token = self.current_token()?;

        let response = self
            .round_trip(Command::CreateTransaction { transaction }, Some(token))
            .await;

        let payload = self.clear_session_on_auth_failure(response)?;

        match payload {
            ResponsePayload::TransactionCreated(record)
                if record.is_well_formed()
                    && self.transaction_response_has_profile_identity(record.sync_id.is_some()) =>
            {
                Ok(record)
            }
            mut other => {
                #[cfg(not(target_arch = "wasm32"))]
                if let ResponsePayload::TransactionCreated(record) = &other {
                    let record_well_formed = record.is_well_formed();
                    let profile_identity_present = record.sync_id.is_some();
                    let profile_identity_accepted =
                        self.transaction_response_has_profile_identity(profile_identity_present);

                    eprintln!(
                        "[KINETIB TRANSACTION VALIDATION] \
                         operation=CreateTransaction, \
                         record_well_formed={}, profile_identity_present={}, \
                         profile_identity_accepted={}",
                        record_well_formed, profile_identity_present, profile_identity_accepted,
                    );
                }

                let malformed = matches!(&other, ResponsePayload::TransactionCreated(_));
                zeroize_payload(&mut other);
                self.unusable = true;

                Err(if malformed {
                    ClientError::MalformedResponse
                } else {
                    ClientError::UnexpectedResponse
                })
            }
        }
    }

    /// Apply explicit field changes. Nullable fields use `Clear`; omission means
    /// unchanged. A successful response contains the canonical stored record.
    pub async fn update_transaction(
        &mut self,
        transaction: UpdateTransactionRequest,
    ) -> Result<TransactionRecord, ClientError> {
        let token = self.current_token()?;

        let response = self
            .round_trip(Command::UpdateTransaction { transaction }, Some(token))
            .await;

        let payload = self.clear_session_on_auth_failure(response)?;

        match payload {
            ResponsePayload::TransactionUpdated(record)
                if record.is_well_formed()
                    && self.transaction_response_has_profile_identity(record.sync_id.is_some()) =>
            {
                Ok(record)
            }
            mut other => {
                #[cfg(not(target_arch = "wasm32"))]
                if let ResponsePayload::TransactionUpdated(record) = &other {
                    let record_well_formed = record.is_well_formed();
                    let profile_identity_present = record.sync_id.is_some();
                    let profile_identity_accepted =
                        self.transaction_response_has_profile_identity(profile_identity_present);

                    eprintln!(
                        "[KINETIB TRANSACTION VALIDATION] \
                         operation=UpdateTransaction, \
                         record_well_formed={}, profile_identity_present={}, \
                         profile_identity_accepted={}",
                        record_well_formed, profile_identity_present, profile_identity_accepted,
                    );
                }

                let malformed = matches!(&other, ResponsePayload::TransactionUpdated(_));
                zeroize_payload(&mut other);
                self.unusable = true;

                Err(if malformed {
                    ClientError::MalformedResponse
                } else {
                    ClientError::UnexpectedResponse
                })
            }
        }
    }

    /// Delete a transaction owned by the current session principal.
    pub async fn delete_transaction(
        &mut self,
        transaction_id: i64,
    ) -> Result<DeleteTransactionResult, ClientError> {
        let token = self.current_token()?;
        let response = self
            .round_trip(Command::DeleteTransaction { transaction_id }, Some(token))
            .await;
        let payload = self.clear_session_on_auth_failure(response)?;
        match payload {
            ResponsePayload::TransactionDeleted(result) => Ok(result),
            mut other => {
                zeroize_payload(&mut other);
                self.unusable = true;
                Err(ClientError::UnexpectedResponse)
            }
        }
    }

    /// Get bounded metadata for a transaction receipt. The operation does not
    /// return a filesystem path or an unbounded attachment.
    pub async fn get_transaction_receipt(
        &mut self,
        transaction_id: i64,
    ) -> Result<TransactionReceiptData, ClientError> {
        let token = self.current_token()?;
        let response = self
            .round_trip(
                Command::GetTransactionReceipt { transaction_id },
                Some(token),
            )
            .await;
        let payload = self.clear_session_on_auth_failure(response)?;
        match payload {
            ResponsePayload::TransactionReceipt(receipt) => Ok(receipt),
            mut other => {
                zeroize_payload(&mut other);
                self.unusable = true;
                Err(ClientError::UnexpectedResponse)
            }
        }
    }

    /// List budgets from the authenticated session's explicitly selected store.
    pub async fn list_budgets(&mut self) -> Result<BudgetPage, ClientError> {
        let token = self.current_token()?;
        let response = self.round_trip(Command::ListBudgets, Some(token)).await;
        let payload = self.clear_session_on_auth_failure(response)?;
        match payload {
            ResponsePayload::Budgets(page)
                if page.is_well_formed()
                    && page.items.iter().all(|record| {
                        self.response_sync_identity_matches_scope(record.sync_id.is_some())
                    }) =>
            {
                Ok(page)
            }
            mut other => {
                let malformed = matches!(&other, ResponsePayload::Budgets(_));
                zeroize_payload(&mut other);
                self.unusable = true;
                Err(if malformed {
                    ClientError::MalformedResponse
                } else {
                    ClientError::UnexpectedResponse
                })
            }
        }
    }

    /// Create a budget allocation. The kernel creates the default threshold rules
    /// in the same storage transaction as the allocation.
    pub async fn create_budget(
        &mut self,
        budget: CreateBudgetRequest,
    ) -> Result<BudgetRecord, ClientError> {
        let token = self.current_token()?;
        let response = self
            .round_trip(Command::CreateBudget { budget }, Some(token))
            .await;
        let payload = self.clear_session_on_auth_failure(response)?;
        match payload {
            ResponsePayload::BudgetCreated(record)
                if record.is_well_formed()
                    && self.response_sync_identity_matches_scope(record.sync_id.is_some()) =>
            {
                Ok(record)
            }
            mut other => {
                let malformed = matches!(&other, ResponsePayload::BudgetCreated(_));
                zeroize_payload(&mut other);
                self.unusable = true;
                Err(if malformed {
                    ClientError::MalformedResponse
                } else {
                    ClientError::UnexpectedResponse
                })
            }
        }
    }

    /// Update using optimistic revision matching. Stale forms are rejected.
    pub async fn update_budget(
        &mut self,
        budget: UpdateBudgetRequest,
    ) -> Result<BudgetRecord, ClientError> {
        let token = self.current_token()?;
        let response = self
            .round_trip(Command::UpdateBudget { budget }, Some(token))
            .await;
        let payload = self.clear_session_on_auth_failure(response)?;
        match payload {
            ResponsePayload::BudgetUpdated(record)
                if record.is_well_formed()
                    && self.response_sync_identity_matches_scope(record.sync_id.is_some()) =>
            {
                Ok(record)
            }
            mut other => {
                let malformed = matches!(&other, ResponsePayload::BudgetUpdated(_));
                zeroize_payload(&mut other);
                self.unusable = true;
                Err(if malformed {
                    ClientError::MalformedResponse
                } else {
                    ClientError::UnexpectedResponse
                })
            }
        }
    }

    /// Delete only the matching owner's current budget revision.
    pub async fn delete_budget(
        &mut self,
        budget: DeleteBudgetRequest,
    ) -> Result<DeleteBudgetResult, ClientError> {
        let token = self.current_token()?;
        let response = self
            .round_trip(Command::DeleteBudget { budget }, Some(token))
            .await;
        let payload = self.clear_session_on_auth_failure(response)?;
        match payload {
            ResponsePayload::BudgetDeleted(result) => Ok(result),
            mut other => {
                zeroize_payload(&mut other);
                self.unusable = true;
                Err(ClientError::UnexpectedResponse)
            }
        }
    }

    /// Submit bounded feedback for the current authenticated CloudSync session.
    /// The kernel remains authoritative and rejects LocalOnly sessions.
    pub async fn submit_feedback(
        &mut self,
        submission: FeedbackSubmissionRequest,
    ) -> Result<FeedbackReceipt, ClientError> {
        if matches!(self.session_metadata, Some(metadata) if metadata.storage_mode != StorageMode::CloudSync)
        {
            return Err(ClientError::Remote(ErrorCode::Forbidden));
        }
        let token = self.current_token()?;
        let response = self
            .round_trip(Command::SubmitFeedback { submission }, Some(token))
            .await;
        let payload = self.clear_session_on_auth_failure(response)?;
        match payload {
            ResponsePayload::FeedbackSubmitted(receipt) => Ok(receipt),
            mut other => {
                zeroize_payload(&mut other);
                self.unusable = true;
                Err(ClientError::UnexpectedResponse)
            }
        }
    }

    fn transaction_response_has_profile_identity(&self, has_profile_identity: bool) -> bool {
        transaction_profile_identity_is_valid(
            self.session_metadata.map(|metadata| metadata.storage_mode),
            has_profile_identity,
        )
    }

    fn response_sync_identity_matches_scope(&self, has_sync_identity: bool) -> bool {
        match self.session_metadata {
            Some(metadata) if metadata.storage_mode == StorageMode::CloudSync => has_sync_identity,
            Some(metadata) if metadata.storage_mode == StorageMode::LocalOnly => !has_sync_identity,
            // Legacy in-memory sessions do not carry a declared storage scope.
            // The record-level UUID/revision pair is still validated separately.
            None => true,
            Some(_) => false,
        }
    }

    fn current_token(&self) -> Result<String, ClientError> {
        self.session_token
            .as_ref()
            .map(|token| token.as_str().to_owned())
            .ok_or(ClientError::NotAuthenticated)
    }

    fn clear_session_on_auth_failure(
        &mut self,
        response: Result<ResponsePayload, ClientError>,
    ) -> Result<ResponsePayload, ClientError> {
        match response {
            Ok(payload) => Ok(payload),
            Err(error) => {
                if matches!(error, ClientError::Remote(ErrorCode::Unauthenticated)) {
                    self.clear_local_session();
                }
                Err(error)
            }
        }
    }

    fn allocate_request_id(&mut self) -> Result<u64, ClientError> {
        let request_id = self
            .next_request_id
            .ok_or(ClientError::RequestIdExhausted)?;
        self.next_request_id = request_id.checked_add(1);
        Ok(request_id)
    }

    async fn round_trip(
        &mut self,
        command: Command,
        session_token: Option<String>,
    ) -> Result<ResponsePayload, ClientError> {
        let mut request = RequestEnvelope {
            protocol_version: IPC_PROTOCOL_VERSION,
            request_id: 0,
            session_token,
            command,
        };

        if self.unusable {
            zeroize_request(&mut request);
            return Err(ClientError::ConnectionUnusable);
        }

        let request_id = match self.allocate_request_id() {
            Ok(request_id) => request_id,
            Err(error) => {
                zeroize_request(&mut request);
                return Err(error);
            }
        };
        request.request_id = request_id;

        if request.validate().is_err() {
            zeroize_request(&mut request);
            return Err(ClientError::InvalidRequest);
        }

        let encoded_request = encode_payload(&request);
        zeroize_request(&mut request);
        let payload = match encoded_request {
            Ok(payload) => {
                let payload = Zeroizing::new(payload);
                if payload.len() > MAX_REQUEST_PAYLOAD_BYTES {
                    return Err(ClientError::PayloadTooLarge);
                }
                payload
            }
            Err(kinetib_ipc_protocol::CodecError::PayloadTooLarge) => {
                return Err(ClientError::PayloadTooLarge)
            }
            Err(_) => return Err(ClientError::EncodeFailed),
        };

        let exchange = with_timeout(
            self.config.request_timeout(),
            self.transport.exchange_payload(payload.as_slice()),
        )
        .await;

        let response_bytes = match exchange {
            Err(_) => {
                self.unusable = true;
                return Err(ClientError::RequestTimeout);
            }
            Ok(Err(error)) => {
                self.unusable = true;
                return Err(map_transport_error(error));
            }
            Ok(Ok(bytes)) => Zeroizing::new(bytes),
        };

        if response_bytes.len() > MAX_PAYLOAD_BYTES {
            self.unusable = true;
            return Err(ClientError::PayloadTooLarge);
        }

        let mut response: ResponseEnvelope = match decode_payload(response_bytes.as_slice()) {
            Ok(response) => response,
            Err(error) => {
                #[cfg(not(target_arch = "wasm32"))]
                {
                    let prefix_hex = response_bytes
                        .iter()
                        .take(8)
                        .map(|byte| format!("{byte:02x}"))
                        .collect::<String>();

                    eprintln!(
                        "[KINETIB IPC DECODE FAILURE] \
                         response_bytes={}, prefix_hex={}, codec_error={error:?}",
                        response_bytes.len(),
                        prefix_hex,
                    );
                }

                self.unusable = true;
                return Err(ClientError::MalformedResponse);
            }
        };

        if response.protocol_version != IPC_PROTOCOL_VERSION {
            self.unusable = true;
            zeroize_response(&mut response);
            return Err(ClientError::IncompatibleProtocolVersion);
        }
        if response.request_id != request_id {
            self.unusable = true;
            zeroize_response(&mut response);
            return Err(ClientError::RequestIdMismatch);
        }

        match response.result {
            Ok(payload) => Ok(payload),
            Err(error) => Err(ClientError::Remote(error.code)),
        }
    }
}

fn map_transport_error(error: TransportError) -> ClientError {
    match error {
        TransportError::InvalidFrameHeader
        | TransportError::PayloadTooLarge
        | TransportError::InvalidFrameLength => ClientError::InvalidFrame,
        TransportError::AllocationFailed => ClientError::Transport,
        TransportError::Io | TransportError::Closed => ClientError::Transport,
    }
}

fn zeroize_request(request: &mut RequestEnvelope) {
    if let Some(session_token) = request.session_token.as_mut() {
        session_token.zeroize();
    }
    match &mut request.command {
        Command::Login { email, password }
        | Command::LoginWithStorage {
            email, password, ..
        } => {
            email.zeroize();
            password.zeroize();
        }
        Command::SignUp {
            display_name,
            email,
            password,
            ..
        } => {
            display_name.zeroize();
            email.zeroize();
            password.zeroize();
        }
        Command::GoogleSignIn {
            id_token, nonce, ..
        }
        | Command::GoogleSignUp {
            id_token, nonce, ..
        }
        | Command::LinkGoogleIdentity { id_token, nonce } => {
            id_token.zeroize();
            nonce.zeroize();
        }
        Command::RefreshSession { refresh_token } => refresh_token.zeroize(),
        Command::CreateTransaction { transaction } => {
            transaction.name.zeroize();
            transaction.price.zeroize();
            transaction.description.zeroize();
            transaction.datetime_unix_seconds.zeroize();
            transaction.category.zeroize();
            transaction.is_recurring = false;
            transaction.recurring_frequency = None;
        }
        Command::UpdateTransaction { transaction } => {
            zeroize_change_string(&mut transaction.name);
            zeroize_change_f64(&mut transaction.price);
            zeroize_change_string(&mut transaction.description);
            zeroize_change_i64(&mut transaction.datetime_unix_seconds);
            zeroize_change_string(&mut transaction.category);
            zeroize_change_bool(&mut transaction.is_recurring);
            transaction.recurring_frequency = FieldChange::Unchanged;
            transaction.id.zeroize();
        }
        Command::DeleteTransaction { transaction_id }
        | Command::GetTransactionReceipt { transaction_id } => transaction_id.zeroize(),
        Command::CreateBudget { budget } => {
            budget.category.zeroize();
            budget.amount_minor_units.zeroize();
            budget.period_start_unix.zeroize();
            if let Some(period_end) = budget.period_end_unix.as_mut() {
                period_end.zeroize();
            }
        }
        Command::UpdateBudget { budget } => {
            budget.id.zeroize();
            budget.expected_revision.zeroize();
            budget.category.zeroize();
            budget.amount_minor_units.zeroize();
            budget.period_start_unix.zeroize();
            if let Some(period_end) = budget.period_end_unix.as_mut() {
                period_end.zeroize();
            }
        }
        Command::DeleteBudget { budget } => {
            budget.id.zeroize();
            budget.expected_revision.zeroize();
        }
        Command::SubmitFeedback { submission } => {
            submission.title.zeroize();
            submission.message.zeroize();
            submission.contact_name.zeroize();
            submission.contact_email.zeroize();
            submission.app_version.zeroize();
            if let Some(diagnostics) = submission.diagnostics.as_mut() {
                diagnostics.os_version.zeroize();
                diagnostics.locale.zeroize();
            }
        }
        Command::RegisterCloudDevice { registration } => {
            registration.display_name.zeroize();
        }
        Command::PushSyncOperations { operations } => operations.clear(),
        Command::ResolveSyncConflict { resolution, .. } => {
            *resolution = ConflictResolution::AcceptCloud;
        }
        Command::Logout
        | Command::CheckSession
        | Command::BeginGoogleAuthentication
        | Command::RevokeCloudDevice { .. }
        | Command::ListTransactions { .. }
        | Command::ListBudgets
        | Command::GetFeedbackStatus { .. }
        | Command::GetCloudStatus
        | Command::BeginSynchronization { .. }
        | Command::PullSyncChanges { .. }
        | Command::AcknowledgeSyncCursor { .. }
        | Command::GetSyncOperationResult { .. }
        | Command::SwitchToLocalOnly => {}
    }
    if let Some(token) = request.session_token.as_mut() {
        token.zeroize();
    }
}

fn zeroize_change_string(change: &mut FieldChange<String>) {
    if let FieldChange::Set(value) = change {
        value.zeroize();
    }
    *change = FieldChange::Unchanged;
}

fn zeroize_change_f64(change: &mut FieldChange<f64>) {
    if let FieldChange::Set(value) = change {
        value.zeroize();
    }
    *change = FieldChange::Unchanged;
}

fn zeroize_change_i64(change: &mut FieldChange<i64>) {
    if let FieldChange::Set(value) = change {
        value.zeroize();
    }
    *change = FieldChange::Unchanged;
}

fn zeroize_change_bool(change: &mut FieldChange<bool>) {
    if let FieldChange::Set(value) = change {
        *value = false;
    }
    *change = FieldChange::Unchanged;
}

fn zeroize_record(record: &mut TransactionRecord) {
    record.id.zeroize();
    record.sync_id = None;
    record.revision = None;
    record.name.zeroize();
    record.price.zeroize();
    record.description.zeroize();
    record.datetime_unix_seconds.zeroize();
    record.category.zeroize();
    record.is_recurring.zeroize();
    record.recurring_frequency = None;
    if let Some(receipt_url) = record.receipt_url.as_mut() {
        receipt_url.zeroize();
    }
}

fn zeroize_budget_record(record: &mut BudgetRecord) {
    record.id.zeroize();
    record.sync_id = None;
    record.category.zeroize();
    record.amount_minor_units.zeroize();
    record.spent_minor_units.zeroize();
    record.remaining_minor_units.zeroize();
    record.utilization_percent_x100.zeroize();
    record.period_start_unix.zeroize();
    if let Some(period_end) = record.period_end_unix.as_mut() {
        period_end.zeroize();
    }
    record.is_active = false;
    record.revision.zeroize();
}

fn zeroize_payload(payload: &mut ResponsePayload) {
    match payload {
        ResponsePayload::Login(login) => login.session_token.zeroize(),
        ResponsePayload::Authenticated(session) => {
            session.session_token.zeroize();
            if let Some(refresh_token) = session.refresh_token.as_mut() {
                refresh_token.zeroize();
            }
        }
        ResponsePayload::GoogleAuthChallenge(challenge) => challenge.nonce.zeroize(),
        ResponsePayload::CloudDeviceRevoked(_)
        | ResponsePayload::GoogleIdentityLinked
        | ResponsePayload::SessionStatus(_)
        | ResponsePayload::FeedbackSubmitted(_)
        | ResponsePayload::FeedbackStatus(_)
        | ResponsePayload::CloudDeviceRegistered(_)
        | ResponsePayload::SynchronizationReady(_)
        | ResponsePayload::SyncCursorAcknowledged(_)
        | ResponsePayload::LocalOnlyTransitioned(_)
        | ResponsePayload::LoggedOut(_) => {}
        ResponsePayload::CloudStatus(status) => {
            if let Some(device) = status.device.as_mut() {
                device.display_name.zeroize();
            }
        }
        ResponsePayload::SyncOperationsProcessed(results) => results.results.clear(),
        ResponsePayload::SyncChanges(page) => page.changes.clear(),
        ResponsePayload::SyncOperationStatus(status) => status.result = None,
        ResponsePayload::SyncConflictResolved(result) => result.replacement_result = None,
        ResponsePayload::Transactions(page) => {
            page.page.zeroize();
            page.page_size.zeroize();
            for record in &mut page.items {
                zeroize_record(record);
            }
            page.items.clear();
        }
        ResponsePayload::TransactionCreated(record)
        | ResponsePayload::TransactionUpdated(record) => {
            zeroize_record(record);
        }
        ResponsePayload::TransactionDeleted(result) => {
            result.transaction_id.zeroize();
            result.deleted = false;
        }
        ResponsePayload::TransactionReceipt(receipt) => {
            receipt.transaction_id.zeroize();
            receipt.name.zeroize();
            receipt.price.zeroize();
            receipt.description.zeroize();
            receipt.datetime_unix_seconds.zeroize();
            receipt.category.zeroize();
        }
        ResponsePayload::Budgets(page) => {
            for record in &mut page.items {
                zeroize_budget_record(record);
            }
            page.items.clear();
        }
        ResponsePayload::BudgetCreated(record) | ResponsePayload::BudgetUpdated(record) => {
            zeroize_budget_record(record)
        }
        ResponsePayload::BudgetDeleted(result) => {
            result.budget_id.zeroize();
            result.deleted = false;
        }
    }
}

fn zeroize_response(response: &mut ResponseEnvelope) {
    if let Ok(payload) = &mut response.result {
        zeroize_payload(payload);
    }
}

/// Auth requests include password hashing and/or remote Google verification;
/// this timeout is intentionally a seconds-scale budget, not a hot-path target.
pub const DEFAULT_REQUEST_TIMEOUT: Duration = Duration::from_secs(5);

/// Active LocalOnly and CloudSync records both carry stable profile identity.
/// A missing pair remains accepted for metadata-free legacy sessions.
fn transaction_profile_identity_is_valid(
    storage_mode: Option<StorageMode>,
    has_profile_identity: bool,
) -> bool {
    match storage_mode {
        Some(StorageMode::LocalOnly | StorageMode::CloudSync) => has_profile_identity,
        None => true,
    }
}

#[cfg(test)]
mod transaction_profile_identity_tests {
    use super::{transaction_profile_identity_is_valid, StorageMode};

    #[test]
    fn local_only_accepts_profile_local_identity() {
        assert!(transaction_profile_identity_is_valid(
            Some(StorageMode::LocalOnly),
            true,
        ));
    }

    #[test]
    fn local_only_rejects_missing_identity() {
        assert!(!transaction_profile_identity_is_valid(
            Some(StorageMode::LocalOnly),
            false,
        ));
    }

    #[test]
    fn cloud_sync_requires_profile_identity() {
        assert!(transaction_profile_identity_is_valid(
            Some(StorageMode::CloudSync),
            true,
        ));

        assert!(!transaction_profile_identity_is_valid(
            Some(StorageMode::CloudSync),
            false,
        ));
    }

    #[test]
    fn legacy_metadata_free_session_remains_compatible() {
        assert!(transaction_profile_identity_is_valid(None, false));
        assert!(transaction_profile_identity_is_valid(None, true));
    }
}
