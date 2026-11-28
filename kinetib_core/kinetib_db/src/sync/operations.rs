//! Account-scoped, durable PostgreSQL synchronization operation processing.
//!
//! The account cursor row is locked before idempotency lookup and mutation.
//! This serializes one account's CloudSync writes so committed cursor order is
//! the same as transaction commit order.

use super::{
    conflicts::{
        conflict_outcome, current_record_cursor, missing_or_deleted_conflict, record_has_history,
        revision_from_i64,
    },
    journal::{allocate_cursor, append_change},
    payload::{parse_pg_frequency, parse_transaction_payload, to_pg_frequency, TransactionPayload},
    SyncOperationRepositoryError,
};
use kinetib_cloud_domain::CloudDeviceId;
use kinetib_sync_domain::{
    ConflictReason, OperationKind, OperationRejectionCode, OperationValidationError, RecordKind,
    SyncOperation, SyncOperationOutcome, SyncOperationResult,
};
use sqlx::{PgPool, Postgres, Transaction};
use uuid::Uuid;

/// Process one immutable operation under a trusted account/device principal.
///
/// `user_id` and `authenticated_device_id` must come from a validated cloud
/// session, never directly from request fields. The device row is locked
/// against concurrent revocation for the lifetime of this transaction.
pub async fn process_sync_operation(
    pool: &PgPool,
    user_id: i64,
    authenticated_device_id: CloudDeviceId,
    operation: &SyncOperation,
) -> Result<SyncOperationResult, SyncOperationRepositoryError> {
    if user_id <= 0 || authenticated_device_id.is_nil() {
        return Err(SyncOperationRepositoryError::InvalidPrincipal);
    }
    operation.validate()?;
    operation.validate_origin_device(authenticated_device_id)?;

    let fingerprint = operation.request_fingerprint();
    let fingerprint_bytes = *fingerprint.as_bytes();
    let operation_id = operation.operation_id.as_uuid();
    let device_id = authenticated_device_id.as_uuid();

    // Bind the authenticated account to the transaction-local PostgreSQL GUC
    // used by the existing RLS policies in the finance schema.
    let mut transaction = crate::begin_user_transaction(pool, user_id).await?;

    let now_unix = sqlx::query_scalar!(
        r#"SELECT FLOOR(EXTRACT(EPOCH FROM statement_timestamp()))::bigint AS "now_unix!""#
    )
    .fetch_one(&mut *transaction)
    .await?;

    // FOR SHARE conflicts with a device revocation UPDATE. Once this check
    // succeeds, a concurrent revoke cannot race this operation's commit.
    let device = sqlx::query!(
        r#"SELECT device_id FROM public.cloud_devices
           WHERE user_id = $1 AND device_id = $2 AND revoked_at_unix IS NULL
           FOR SHARE"#,
        user_id,
        device_id,
    )
    .fetch_optional(&mut *transaction)
    .await?;
    if device.is_none() {
        transaction.rollback().await?;
        return Err(SyncOperationRepositoryError::DeviceNotAuthorized);
    }

    // New accounts can be created after the Phase 5.1 migration. Initialize
    // their cursor row idempotently, then lock it before checking operation ID.
    sqlx::query!(
        r#"INSERT INTO public.cloud_sync_account_state
               (user_id, last_committed_cursor, created_at_unix, updated_at_unix)
           VALUES ($1, 0, $2, $2)
           ON CONFLICT (user_id) DO NOTHING"#,
        user_id,
        now_unix,
    )
    .execute(&mut *transaction)
    .await?;

    let account_cursor = sqlx::query_scalar!(
        r#"SELECT last_committed_cursor AS "last_committed_cursor!"
           FROM public.cloud_sync_account_state WHERE user_id = $1 FOR UPDATE"#,
        user_id,
    )
    .fetch_one(&mut *transaction)
    .await?;

    // Serializing by account state closes the concurrent same-operation-ID
    // race without a placeholder row or a separately committed idempotency
    // claim. The outcome and its financial mutation commit atomically below.
    let existing = sqlx::query!(
        r#"SELECT request_fingerprint, outcome_json
           FROM public.cloud_sync_operation_results
           WHERE user_id = $1 AND operation_id = $2"#,
        user_id,
        operation_id,
    )
    .fetch_optional(&mut *transaction)
    .await?;

    if let Some(existing) = existing {
        if existing.request_fingerprint.as_slice() != fingerprint_bytes.as_slice() {
            transaction.rollback().await?;
            return Ok(SyncOperationResult {
                operation_id: operation.operation_id,
                request_fingerprint: fingerprint,
                outcome: SyncOperationOutcome::Rejected(
                    OperationRejectionCode::IdempotencyKeyReuse,
                ),
            });
        }

        let outcome: SyncOperationOutcome = serde_json::from_value(existing.outcome_json)
            .map_err(|_| SyncOperationRepositoryError::InvalidStoredOutcome)?;
        let result = SyncOperationResult {
            operation_id: operation.operation_id,
            request_fingerprint: fingerprint,
            outcome,
        };
        result
            .validate()
            .map_err(|_| SyncOperationRepositoryError::InvalidStoredOutcome)?;
        transaction.rollback().await?;
        return Ok(result);
    }

    let outcome = process_operation_inner(
        &mut transaction,
        user_id,
        authenticated_device_id,
        operation,
        account_cursor,
        now_unix,
    )
    .await?;

    let result = SyncOperationResult {
        operation_id: operation.operation_id,
        request_fingerprint: fingerprint,
        outcome,
    };
    result
        .validate()
        .map_err(|_| SyncOperationRepositoryError::InvalidStoredOutcome)?;

    let outcome_json = serde_json::to_value(&result.outcome)
        .map_err(|_| SyncOperationRepositoryError::InvalidStoredOutcome)?;

    sqlx::query!(
        r#"INSERT INTO public.cloud_sync_operation_results
               (user_id, operation_id, request_fingerprint, outcome_json, created_at_unix)
           VALUES ($1, $2, $3, $4, $5)"#,
        user_id,
        operation_id,
        &fingerprint_bytes[..],
        outcome_json,
        now_unix,
    )
    .execute(&mut *transaction)
    .await?;

    transaction.commit().await?;
    Ok(result)
}

async fn process_operation_inner(
    transaction: &mut Transaction<'_, Postgres>,
    user_id: i64,
    device_id: CloudDeviceId,
    operation: &SyncOperation,
    account_cursor: i64,
    now_unix: i64,
) -> Result<SyncOperationOutcome, SyncOperationRepositoryError> {
    if operation.record.kind != RecordKind::Transaction {
        return Ok(SyncOperationOutcome::Rejected(
            OperationRejectionCode::UnsupportedRecordKind,
        ));
    }

    let record_id = operation.record.id.as_uuid();
    match operation.kind {
        OperationKind::Create => {
            let Some(payload) = parse_transaction_payload(operation) else {
                return Ok(SyncOperationOutcome::Rejected(
                    OperationRejectionCode::InvalidPayload,
                ));
            };
            create_transaction(
                transaction,
                user_id,
                device_id,
                operation,
                payload,
                now_unix,
            )
            .await
        }
        OperationKind::Update => {
            let Some(payload) = parse_transaction_payload(operation) else {
                return Ok(SyncOperationOutcome::Rejected(
                    OperationRejectionCode::InvalidPayload,
                ));
            };
            update_transaction(
                transaction,
                user_id,
                device_id,
                operation,
                record_id,
                payload,
                account_cursor,
                now_unix,
            )
            .await
        }
        OperationKind::Delete => {
            delete_transaction(
                transaction,
                user_id,
                device_id,
                operation,
                record_id,
                account_cursor,
                now_unix,
            )
            .await
        }
    }
}

async fn create_transaction(
    transaction: &mut Transaction<'_, Postgres>,
    user_id: i64,
    device_id: CloudDeviceId,
    operation: &SyncOperation,
    payload: TransactionPayload,
    now_unix: i64,
) -> Result<SyncOperationOutcome, SyncOperationRepositoryError> {
    let record_id = operation.record.id.as_uuid();
    let existing = sqlx::query!(
        r#"SELECT revision AS "revision!"
           FROM public.transactions
           WHERE user_id = $1 AND sync_id = $2 FOR UPDATE"#,
        user_id,
        record_id,
    )
    .fetch_optional(&mut **transaction)
    .await?;

    if let Some(existing) = existing {
        let current_cursor =
            current_record_cursor(transaction, user_id, record_id, existing.revision).await?;
        return conflict_outcome(
            operation,
            Some(existing.revision),
            false,
            current_cursor,
            ConflictReason::RecordAlreadyExists,
        );
    }

    // UUIDs are never recycled. A tombstoned key cannot be recreated with a
    // reset revision; callers must create a new RecordId for a new entity.
    let historical = record_has_history(transaction, user_id, record_id).await?;
    if historical {
        return Ok(SyncOperationOutcome::Rejected(
            OperationRejectionCode::RecordAlreadyExists,
        ));
    }

    let frequency = payload.recurring_frequency.map(to_pg_frequency);
    let schedule_anchor_at = payload
        .is_recurring
        .then_some(payload.datetime_unix_seconds);

    let inserted = sqlx::query!(
        r#"INSERT INTO public.transactions
               (user_id, sync_id, name, price, description, datetime, category,
                is_recurring, recurring_frequency, receipt_url, schedule_anchor_at,
                last_generated_at, next_run_at)
           VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9::public.recurring_frequency,
                   NULL, $10, NULL, NULL)
           RETURNING revision AS "revision!""#,
        user_id,
        record_id,
        payload.name,
        payload.price,
        payload.description,
        payload.datetime_unix_seconds,
        payload.category,
        payload.is_recurring,
        frequency as _,
        schedule_anchor_at,
    )
    .fetch_one(&mut **transaction)
    .await?;

    let cursor = allocate_cursor(transaction, user_id, now_unix).await?;
    append_change(
        transaction,
        user_id,
        cursor,
        record_id,
        inserted.revision,
        device_id,
        "upsert",
        Some(operation.payload.as_bytes()),
        now_unix,
    )
    .await?;

    Ok(SyncOperationOutcome::Applied {
        revision: revision_from_i64(inserted.revision)?,
        cursor,
    })
}

async fn update_transaction(
    transaction: &mut Transaction<'_, Postgres>,
    user_id: i64,
    device_id: CloudDeviceId,
    operation: &SyncOperation,
    record_id: Uuid,
    payload: TransactionPayload,
    account_cursor: i64,
    now_unix: i64,
) -> Result<SyncOperationOutcome, SyncOperationRepositoryError> {
    let current = sqlx::query!(
        r#"SELECT id, revision AS "revision!", datetime AS "datetime!", is_recurring,
                  recurring_frequency::text AS "recurring_frequency?",
                  schedule_anchor_at AS "schedule_anchor_at?",
                  last_generated_at AS "last_generated_at?",
                  next_run_at AS "next_run_at?"
           FROM public.transactions
           WHERE user_id = $1 AND sync_id = $2 FOR UPDATE"#,
        user_id,
        record_id,
    )
    .fetch_optional(&mut **transaction)
    .await?;

    let Some(current) = current else {
        return missing_or_deleted_conflict(
            transaction,
            user_id,
            operation,
            record_id,
            account_cursor,
        )
        .await;
    };

    let expected =
        operation
            .expected_revision
            .ok_or(SyncOperationRepositoryError::InvalidOperation(
                OperationValidationError::ExpectedRevisionRequired,
            ))?;
    let expected_i64 = match i64::try_from(expected.get()) {
        Ok(value) => value,
        Err(_) => {
            let cursor =
                current_record_cursor(transaction, user_id, record_id, current.revision).await?;
            return conflict_outcome(
                operation,
                Some(current.revision),
                false,
                cursor,
                ConflictReason::RevisionMismatch,
            );
        }
    };

    if current.revision != expected_i64 {
        let cursor =
            current_record_cursor(transaction, user_id, record_id, current.revision).await?;
        return conflict_outcome(
            operation,
            Some(current.revision),
            false,
            cursor,
            ConflictReason::RevisionMismatch,
        );
    }

    let current_frequency = parse_pg_frequency(current.recurring_frequency.as_deref())?;
    let datetime_changed = payload.datetime_unix_seconds != current.datetime;
    let recurring_changed = payload.is_recurring != current.is_recurring;
    let frequency_changed = payload.recurring_frequency != current_frequency;
    let schedule_changed = datetime_changed || recurring_changed || frequency_changed;

    let schedule_anchor_at = if datetime_changed {
        Some(payload.datetime_unix_seconds)
    } else if recurring_changed {
        Some(current.datetime)
    } else if frequency_changed {
        current.schedule_anchor_at.or(Some(current.datetime))
    } else {
        current.schedule_anchor_at
    };
    let last_generated_at = if schedule_changed {
        None
    } else {
        current.last_generated_at
    };
    let next_run_at = if schedule_changed {
        None
    } else {
        current.next_run_at
    };
    let frequency = payload.recurring_frequency.map(to_pg_frequency);

    let updated = sqlx::query!(
        r#"UPDATE public.transactions
           SET name = $1,
               price = $2,
               description = $3,
               datetime = $4,
               category = $5,
               is_recurring = $6,
               recurring_frequency = $7::public.recurring_frequency,
               schedule_anchor_at = $8,
               last_generated_at = $9,
               next_run_at = $10
           WHERE id = $11 AND user_id = $12 AND sync_id = $13 AND revision = $14
           RETURNING revision AS "revision!""#,
        payload.name,
        payload.price,
        payload.description,
        payload.datetime_unix_seconds,
        payload.category,
        payload.is_recurring,
        frequency as _,
        schedule_anchor_at,
        last_generated_at,
        next_run_at,
        current.id,
        user_id,
        record_id,
        expected_i64,
    )
    .fetch_optional(&mut **transaction)
    .await?;

    let Some(updated) = updated else {
        return Err(SyncOperationRepositoryError::ConcurrentMutationInvariant);
    };

    let cursor = allocate_cursor(transaction, user_id, now_unix).await?;
    append_change(
        transaction,
        user_id,
        cursor,
        record_id,
        updated.revision,
        device_id,
        "upsert",
        Some(operation.payload.as_bytes()),
        now_unix,
    )
    .await?;

    Ok(SyncOperationOutcome::Applied {
        revision: revision_from_i64(updated.revision)?,
        cursor,
    })
}

async fn delete_transaction(
    transaction: &mut Transaction<'_, Postgres>,
    user_id: i64,
    device_id: CloudDeviceId,
    operation: &SyncOperation,
    record_id: Uuid,
    account_cursor: i64,
    now_unix: i64,
) -> Result<SyncOperationOutcome, SyncOperationRepositoryError> {
    let current = sqlx::query!(
        r#"SELECT id, revision AS "revision!"
           FROM public.transactions
           WHERE user_id = $1 AND sync_id = $2 FOR UPDATE"#,
        user_id,
        record_id,
    )
    .fetch_optional(&mut **transaction)
    .await?;

    let Some(current) = current else {
        return missing_or_deleted_conflict(
            transaction,
            user_id,
            operation,
            record_id,
            account_cursor,
        )
        .await;
    };

    let expected =
        operation
            .expected_revision
            .ok_or(SyncOperationRepositoryError::InvalidOperation(
                OperationValidationError::ExpectedRevisionRequired,
            ))?;
    let expected_i64 = match i64::try_from(expected.get()) {
        Ok(value) => value,
        Err(_) => {
            let cursor =
                current_record_cursor(transaction, user_id, record_id, current.revision).await?;
            return conflict_outcome(
                operation,
                Some(current.revision),
                false,
                cursor,
                ConflictReason::RevisionMismatch,
            );
        }
    };

    if current.revision != expected_i64 {
        let cursor =
            current_record_cursor(transaction, user_id, record_id, current.revision).await?;
        return conflict_outcome(
            operation,
            Some(current.revision),
            false,
            cursor,
            ConflictReason::RevisionMismatch,
        );
    }

    let tombstone_revision = current
        .revision
        .checked_add(1)
        .ok_or(SyncOperationRepositoryError::NumericOverflow)?;

    let deleted = sqlx::query!(
        r#"DELETE FROM public.transactions
           WHERE id = $1 AND user_id = $2 AND sync_id = $3 AND revision = $4
           RETURNING id"#,
        current.id,
        user_id,
        record_id,
        expected_i64,
    )
    .fetch_optional(&mut **transaction)
    .await?;
    if deleted.is_none() {
        return Err(SyncOperationRepositoryError::ConcurrentMutationInvariant);
    }

    let cursor = allocate_cursor(transaction, user_id, now_unix).await?;
    append_change(
        transaction,
        user_id,
        cursor,
        record_id,
        tombstone_revision,
        device_id,
        "tombstone",
        None,
        now_unix,
    )
    .await?;

    Ok(SyncOperationOutcome::Applied {
        revision: revision_from_i64(tombstone_revision)?,
        cursor,
    })
}
