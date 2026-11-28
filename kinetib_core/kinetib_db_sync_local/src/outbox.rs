mod codec;

use self::codec::{map_leased_operation, validate_error_code};

use crate::{
    ensure_record_scope, validate_account_id, CloudSyncLocalDbContext, CloudSyncLocalDbError,
    MAX_LEASE_SECONDS, MAX_OUTBOX_ATTEMPTS, MAX_OUTBOX_OPERATIONS,
    MAX_OUTBOX_OPERATION_PAYLOAD_BYTES,
};
use kinetib_cloud_domain::CloudDeviceId;
use kinetib_sync_domain::{
    OperationId, OperationKind, RecordKey, RecordKind, Revision, SyncOperation,
    SyncOperationOutcome, SyncOperationResult, MAX_SYNC_PAYLOAD_BYTES,
};
use std::fmt;
use uuid::Uuid;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EnqueueDisposition {
    Queued { outbox_id: i64 },
    AlreadyQueued { outbox_id: i64 },
    AlreadyCompleted,
}

#[derive(Clone, PartialEq, Eq)]
pub struct LeasedOperation {
    pub outbox_id: i64,
    pub operation_id: OperationId,
    pub record: RecordKey,
    pub kind: OperationKind,
    pub expected_revision: Option<Revision>,
    pub origin_device_id: CloudDeviceId,
    pub client_created_at_unix: i64,
    pub payload: Vec<u8>,
    pub request_fingerprint: [u8; 32],
    pub attempt_count: i64,
    pub lease_token: Uuid,
    pub lease_until_unix: i64,
}

impl fmt::Debug for LeasedOperation {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("LeasedOperation")
            .field("outbox_id", &self.outbox_id)
            .field("operation_id", &self.operation_id)
            .field("record", &self.record)
            .field("kind", &self.kind)
            .field("expected_revision", &self.expected_revision)
            .field("origin_device_id", &self.origin_device_id)
            .field("client_created_at_unix", &self.client_created_at_unix)
            .field("payload_bytes", &self.payload.len())
            .field("payload", &"[REDACTED]")
            .field("attempt_count", &self.attempt_count)
            .field("lease_token", &"[REDACTED]")
            .field("lease_until_unix", &self.lease_until_unix)
            .finish()
    }
}

#[derive(Clone, PartialEq, Eq)]
pub struct LocalSyncRecord {
    pub record: RecordKey,
    pub local_revision: i64,
    pub cloud_revision: Option<Revision>,
    pub is_deleted: bool,
    pub payload: Option<Vec<u8>>,
    pub updated_at_unix: i64,
}

impl fmt::Debug for LocalSyncRecord {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("LocalSyncRecord")
            .field("record", &self.record)
            .field("local_revision", &self.local_revision)
            .field("cloud_revision", &self.cloud_revision)
            .field("is_deleted", &self.is_deleted)
            .field("payload_bytes", &self.payload.as_ref().map(Vec::len))
            .field("payload", &"[REDACTED]")
            .field("updated_at_unix", &self.updated_at_unix)
            .finish()
    }
}

impl CloudSyncLocalDbContext {
    /// Commits the CloudSync profile's local record change and its exact
    /// outbound operation atomically. The cloud account ID must come from the
    /// authenticated kernel principal, never from an IPC request field.
    pub async fn enqueue_operation(
        &self,
        cloud_user_id: i64,
        operation: &SyncOperation,
        now_unix: i64,
    ) -> Result<EnqueueDisposition, CloudSyncLocalDbError> {
        validate_account_id(cloud_user_id)?;
        if now_unix < 0
            || operation.validate().is_err()
            || operation.origin_device_id.as_uuid() != self.device_id
            || operation.payload.len() > MAX_OUTBOX_OPERATION_PAYLOAD_BYTES
        {
            return Err(CloudSyncLocalDbError::InvalidOperation);
        }

        let kind = record_kind_db(operation.record.kind);
        let operation_kind = operation_kind_db(operation.kind);
        let record_id = operation.record.id.as_uuid().to_string();
        let operation_id = operation.operation_id.as_uuid().to_string();
        let device_id = self.device_id.to_string();
        let fingerprint = *operation.request_fingerprint().as_bytes();
        let payload = operation.payload.as_bytes();
        let expected_revision = operation
            .expected_revision
            .map(|revision| i64::try_from(revision.get()))
            .transpose()
            .map_err(|_| CloudSyncLocalDbError::NumericOverflow)?;

        let mut transaction = self
            .pool
            .begin()
            .await
            .map_err(CloudSyncLocalDbError::Database)?;
        ensure_record_scope(
            &mut transaction,
            cloud_user_id,
            &device_id,
            operation.record.kind,
        )
        .await?;

        if let Some(row) = sqlx::query!(
            "SELECT outbox_id AS \"outbox_id!\", request_fingerprint FROM cloud_sync_outbox \
             WHERE cloud_user_id = ?1 AND operation_id = ?2",
            cloud_user_id,
            operation_id
        )
        .fetch_optional(&mut *transaction)
        .await
        .map_err(CloudSyncLocalDbError::Database)?
        {
            let stored: Vec<u8> = row.request_fingerprint;
            if stored.as_slice() != fingerprint.as_slice() {
                return Err(CloudSyncLocalDbError::IdempotencyKeyReuse);
            }
            let outbox_id: i64 = row.outbox_id;
            transaction
                .commit()
                .await
                .map_err(CloudSyncLocalDbError::Database)?;
            return Ok(EnqueueDisposition::AlreadyQueued { outbox_id });
        }

        if let Some(row) = sqlx::query!(
            "SELECT request_fingerprint FROM cloud_sync_operation_receipts \
             WHERE cloud_user_id = ?1 AND operation_id = ?2",
            cloud_user_id,
            operation_id
        )
        .fetch_optional(&mut *transaction)
        .await
        .map_err(CloudSyncLocalDbError::Database)?
        {
            let stored: Vec<u8> = row.request_fingerprint;
            if stored.as_slice() != fingerprint.as_slice() {
                return Err(CloudSyncLocalDbError::IdempotencyKeyReuse);
            }
            transaction
                .commit()
                .await
                .map_err(CloudSyncLocalDbError::Database)?;
            return Ok(EnqueueDisposition::AlreadyCompleted);
        }

        let queued_count: i64 = sqlx::query_scalar!(
            "SELECT COUNT(*) FROM cloud_sync_outbox WHERE cloud_user_id = ?1 AND device_id = ?2",
            cloud_user_id,
            device_id
        )
        .fetch_one(&mut *transaction)
        .await
        .map_err(CloudSyncLocalDbError::Database)?;
        if queued_count >= MAX_OUTBOX_OPERATIONS {
            return Err(CloudSyncLocalDbError::QueueAtCapacity);
        }

        let current = sqlx::query!(
            "SELECT local_revision, cloud_revision, is_deleted \
             FROM cloud_sync_local_records \
             WHERE cloud_user_id = ?1 AND device_id = ?2 \
               AND record_kind = ?3 AND record_id = ?4",
            cloud_user_id,
            device_id,
            kind,
            record_id
        )
        .fetch_optional(&mut *transaction)
        .await
        .map_err(CloudSyncLocalDbError::Database)?;

        let next_local_revision = match operation.kind {
            OperationKind::Create => {
                if current.is_some() || expected_revision.is_some() {
                    return Err(CloudSyncLocalDbError::RecordStateConflict);
                }
                1_i64
            }
            OperationKind::Update | OperationKind::Delete => {
                let row = current.ok_or(CloudSyncLocalDbError::RecordStateConflict)?;
                let local_revision: i64 = row.local_revision;
                let is_deleted: i64 = row.is_deleted;
                if is_deleted != 0 {
                    return Err(CloudSyncLocalDbError::RecordStateConflict);
                }
                let latest = sqlx::query!(
                    "SELECT operation_kind, expected_revision, status \
                     FROM cloud_sync_outbox WHERE cloud_user_id = ?1 AND device_id = ?2 \
                       AND record_kind = ?3 AND record_id = ?4 \
                     ORDER BY outbox_id DESC LIMIT 1",
                    cloud_user_id,
                    device_id,
                    kind,
                    record_id
                )
                .fetch_optional(&mut *transaction)
                .await
                .map_err(CloudSyncLocalDbError::Database)?;

                let next_cloud_revision = if let Some(latest) = latest {
                    let latest_status: String = latest.status;
                    if latest_status == "blocked" || latest_status == "paused_consent" {
                        return Err(CloudSyncLocalDbError::RecordHasPendingOperation);
                    }
                    let latest_kind: String = latest.operation_kind;
                    match latest_kind.as_str() {
                        "create" => 1_i64,
                        "update" => {
                            let base: Option<i64> = latest.expected_revision;
                            base.and_then(|value| value.checked_add(1))
                                .ok_or(CloudSyncLocalDbError::NumericOverflow)?
                        }
                        "delete" => return Err(CloudSyncLocalDbError::RecordStateConflict),
                        _ => return Err(CloudSyncLocalDbError::InvalidOperation),
                    }
                } else {
                    let base: Option<i64> = row.cloud_revision;
                    base.ok_or(CloudSyncLocalDbError::RecordStateConflict)?
                };
                if expected_revision != Some(next_cloud_revision) {
                    return Err(CloudSyncLocalDbError::RecordStateConflict);
                }
                local_revision
                    .checked_add(1)
                    .ok_or(CloudSyncLocalDbError::NumericOverflow)?
            }
        };

        match operation.kind {
            OperationKind::Create => {
                sqlx::query!(
                    "INSERT INTO cloud_sync_local_records \
                     (cloud_user_id, device_id, record_kind, record_id, local_revision, \
                      cloud_revision, is_deleted, payload, updated_at_unix) \
                     VALUES (?1, ?2, ?3, ?4, 1, NULL, 0, ?5, ?6)",
                    cloud_user_id,
                    device_id,
                    kind,
                    record_id,
                    payload,
                    now_unix
                )
                .execute(&mut *transaction)
                .await
                .map_err(CloudSyncLocalDbError::Database)?;
            }
            OperationKind::Update => {
                sqlx::query!(
                    "UPDATE cloud_sync_local_records SET local_revision = ?5, \
                     is_deleted = 0, payload = ?6, updated_at_unix = ?7 \
                     WHERE cloud_user_id = ?1 AND device_id = ?2 \
                       AND record_kind = ?3 AND record_id = ?4",
                    cloud_user_id,
                    device_id,
                    kind,
                    record_id,
                    next_local_revision,
                    payload,
                    now_unix
                )
                .execute(&mut *transaction)
                .await
                .map_err(CloudSyncLocalDbError::Database)?;
            }
            OperationKind::Delete => {
                sqlx::query!(
                    "UPDATE cloud_sync_local_records SET local_revision = ?5, \
                     is_deleted = 1, payload = NULL, updated_at_unix = ?6 \
                     WHERE cloud_user_id = ?1 AND device_id = ?2 \
                       AND record_kind = ?3 AND record_id = ?4",
                    cloud_user_id,
                    device_id,
                    kind,
                    record_id,
                    next_local_revision,
                    now_unix
                )
                .execute(&mut *transaction)
                .await
                .map_err(CloudSyncLocalDbError::Database)?;
            }
        }

        let __sqlx_bind_244_10 = fingerprint.as_slice();
        let result = sqlx::query!(
            "INSERT INTO cloud_sync_outbox \
             (cloud_user_id, device_id, operation_id, record_kind, record_id, operation_kind, \
              expected_revision, origin_device_id, client_created_at_unix, payload, \
              request_fingerprint, status, attempt_count, available_at_unix, \
              created_at_unix, updated_at_unix) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?2, ?8, ?9, ?10, 'pending', 0, ?11, ?11, ?11) \
             RETURNING outbox_id AS \"outbox_id!\"",
            cloud_user_id,
            device_id,
            operation_id,
            kind,
            record_id,
            operation_kind,
            expected_revision,
            operation.client_created_at_unix,
            payload,
            __sqlx_bind_244_10,
            now_unix
        )
        .fetch_one(&mut *transaction)
        .await
        .map_err(CloudSyncLocalDbError::Database)?;
        let outbox_id: i64 = result.outbox_id;

        transaction
            .commit()
            .await
            .map_err(CloudSyncLocalDbError::Database)?;
        Ok(EnqueueDisposition::Queued { outbox_id })
    }

    /// Atomically leases the next eligible operation. Only the oldest
    /// unresolved operation for a given record can be leased, preserving that
    /// record's causal order across retries and concurrent workers.
    pub async fn claim_next_operation(
        &self,
        cloud_user_id: i64,
        now_unix: i64,
        lease_seconds: i64,
    ) -> Result<Option<LeasedOperation>, CloudSyncLocalDbError> {
        validate_account_id(cloud_user_id)?;
        if now_unix < 0 || !(1..=MAX_LEASE_SECONDS).contains(&lease_seconds) {
            return Err(CloudSyncLocalDbError::InvalidOperation);
        }
        let lease_until = now_unix
            .checked_add(lease_seconds)
            .ok_or(CloudSyncLocalDbError::NumericOverflow)?;
        let device_id = self.device_id.to_string();
        let lease_token = Uuid::new_v4();
        let mut transaction = self
            .pool
            .begin()
            .await
            .map_err(CloudSyncLocalDbError::Database)?;

        // Bound automatic retries. Rows that have exhausted the retry budget
        // become terminally blocked and cannot spin forever under outages.
        sqlx::query!(
            "UPDATE cloud_sync_outbox SET status = 'blocked', lease_token = NULL, \
             lease_until_unix = NULL, last_error_code = 'retry_limit_exceeded', \
             updated_at_unix = MAX(updated_at_unix, ?3) \
             WHERE cloud_user_id = ?1 AND device_id = ?2 AND attempt_count >= ?4 \
               AND ((status = 'pending' AND available_at_unix <= ?3) \
                    OR (status = 'leased' AND lease_until_unix <= ?3))",
            cloud_user_id,
            device_id,
            now_unix,
            MAX_OUTBOX_ATTEMPTS
        )
        .execute(&mut *transaction)
        .await
        .map_err(CloudSyncLocalDbError::Database)?;

        let __sqlx_bind_290_1 = lease_token.to_string();
        let row = sqlx::query!("UPDATE cloud_sync_outbox SET status = 'leased', lease_token = ?1, \
             lease_until_unix = ?2, attempt_count = attempt_count + 1, \
             updated_at_unix = MAX(updated_at_unix, ?3) \
             WHERE outbox_id = ( \
                 SELECT candidate.outbox_id FROM cloud_sync_outbox AS candidate \
                 WHERE candidate.cloud_user_id = ?4 AND candidate.device_id = ?5 \
                   AND candidate.attempt_count < ?6 \
                   AND ((candidate.status = 'pending' AND candidate.available_at_unix <= ?3) \
                        OR (candidate.status = 'leased' AND candidate.lease_until_unix <= ?3)) \
                   AND EXISTS (SELECT 1 FROM cloud_sync_consent AS consent \
                       WHERE consent.cloud_user_id = candidate.cloud_user_id \
                         AND consent.device_id = candidate.device_id \
                         AND consent.consent_status = 'granted' \
                         AND ((candidate.record_kind = 'transaction' AND (consent.data_scope_mask & 1) != 0) \
                           OR (candidate.record_kind IN ('budget_allocation', 'budget_reminder_schedule', 'budget_threshold_rule') AND (consent.data_scope_mask & 2) != 0) \
                           OR (candidate.record_kind IN ('emi_account', 'emi_installment') AND (consent.data_scope_mask & 4) != 0))) \
                   AND NOT EXISTS (SELECT 1 FROM cloud_sync_outbox AS earlier \
                       WHERE earlier.cloud_user_id = candidate.cloud_user_id \
                         AND earlier.device_id = candidate.device_id \
                         AND earlier.record_kind = candidate.record_kind \
                         AND earlier.record_id = candidate.record_id \
                         AND earlier.outbox_id < candidate.outbox_id) \
                 ORDER BY candidate.outbox_id LIMIT 1 \
             ) \
             AND cloud_user_id = ?4 AND device_id = ?5 \
             RETURNING outbox_id AS \"outbox_id!\", operation_id, record_kind, record_id, operation_kind, \
                       expected_revision, origin_device_id, client_created_at_unix, payload, \
                       request_fingerprint, attempt_count, lease_token AS \"lease_token!\", lease_until_unix AS \"lease_until_unix!\"", __sqlx_bind_290_1, lease_until, now_unix, cloud_user_id, device_id, MAX_OUTBOX_ATTEMPTS)
        .fetch_optional(&mut *transaction)
        .await
        .map_err(CloudSyncLocalDbError::Database)?;
        transaction
            .commit()
            .await
            .map_err(CloudSyncLocalDbError::Database)?;
        row.map(|row| {
            map_leased_operation(
                row.outbox_id,
                &row.record_kind,
                &row.record_id,
                &row.operation_id,
                &row.origin_device_id,
                &row.operation_kind,
                row.expected_revision,
                &row.lease_token,
                &row.request_fingerprint,
                row.client_created_at_unix,
                row.payload,
                row.attempt_count,
                row.lease_until_unix,
            )
        })
        .transpose()
    }

    /// Releases a lease for bounded retry. The caller supplies a backoff time;
    /// untrusted server or device text is never stored as an error message.
    pub async fn release_operation_for_retry(
        &self,
        cloud_user_id: i64,
        operation_id: OperationId,
        lease_token: Uuid,
        available_at_unix: i64,
        error_code: &str,
        now_unix: i64,
    ) -> Result<(), CloudSyncLocalDbError> {
        validate_account_id(cloud_user_id)?;
        validate_error_code(error_code)?;
        if lease_token.is_nil() || available_at_unix < now_unix || now_unix < 0 {
            return Err(CloudSyncLocalDbError::InvalidOperation);
        }
        let __sqlx_bind_357_2 = self.device_id.to_string();
        let __sqlx_bind_357_3 = operation_id.as_uuid().to_string();
        let __sqlx_bind_357_4 = lease_token.to_string();
        let result = sqlx::query!("UPDATE cloud_sync_outbox SET status = 'pending', available_at_unix = ?5, \
             lease_token = NULL, lease_until_unix = NULL, last_error_code = ?6, updated_at_unix = MAX(updated_at_unix, ?7) \
             WHERE cloud_user_id = ?1 AND device_id = ?2 AND operation_id = ?3 \
               AND lease_token = ?4 AND status = 'leased'", cloud_user_id, __sqlx_bind_357_2, __sqlx_bind_357_3, __sqlx_bind_357_4, available_at_unix, error_code, now_unix)
        .execute(&self.pool)
        .await
        .map_err(CloudSyncLocalDbError::Database)?;
        if result.rows_affected() != 1 {
            return Err(CloudSyncLocalDbError::LeaseLost);
        }
        Ok(())
    }

    /// Stops the operation and every later operation for that record until an
    /// explicit conflict/rejection workflow resolves it.
    pub async fn block_operation(
        &self,
        cloud_user_id: i64,
        operation_id: OperationId,
        lease_token: Uuid,
        error_code: &str,
        now_unix: i64,
    ) -> Result<(), CloudSyncLocalDbError> {
        validate_account_id(cloud_user_id)?;
        validate_error_code(error_code)?;
        if lease_token.is_nil() || now_unix < 0 {
            return Err(CloudSyncLocalDbError::InvalidOperation);
        }
        let __sqlx_bind_385_2 = self.device_id.to_string();
        let __sqlx_bind_385_3 = operation_id.as_uuid().to_string();
        let __sqlx_bind_385_4 = lease_token.to_string();
        let result = sqlx::query!("UPDATE cloud_sync_outbox SET status = 'blocked', lease_token = NULL, \
             lease_until_unix = NULL, last_error_code = ?5, updated_at_unix = MAX(updated_at_unix, ?6) \
             WHERE cloud_user_id = ?1 AND device_id = ?2 AND operation_id = ?3 \
               AND lease_token = ?4 AND status = 'leased'", cloud_user_id, __sqlx_bind_385_2, __sqlx_bind_385_3, __sqlx_bind_385_4, error_code, now_unix)
        .execute(&self.pool)
        .await
        .map_err(CloudSyncLocalDbError::Database)?;
        if result.rows_affected() != 1 {
            return Err(CloudSyncLocalDbError::LeaseLost);
        }
        Ok(())
    }

    /// Records a server-confirmed success, updates the local cloud revision,
    /// stores a compact idempotency receipt and removes the outbox row in one
    /// transaction. Conflicts/rejections must use `block_operation` instead.
    pub async fn complete_operation(
        &self,
        cloud_user_id: i64,
        result: &SyncOperationResult,
        lease_token: Uuid,
        completed_at_unix: i64,
    ) -> Result<(), CloudSyncLocalDbError> {
        validate_account_id(cloud_user_id)?;
        if result.validate().is_err() || lease_token.is_nil() || completed_at_unix < 0 {
            return Err(CloudSyncLocalDbError::InvalidOperation);
        }
        let (revision, cursor) = match &result.outcome {
            SyncOperationOutcome::Applied { revision, cursor }
            | SyncOperationOutcome::AlreadyApplied { revision, cursor } => (*revision, *cursor),
            _ => return Err(CloudSyncLocalDbError::InvalidOperation),
        };
        let server_revision =
            i64::try_from(revision.get()).map_err(|_| CloudSyncLocalDbError::NumericOverflow)?;
        let server_cursor =
            i64::try_from(cursor.get()).map_err(|_| CloudSyncLocalDbError::NumericOverflow)?;
        if server_cursor <= 0 || server_revision <= 0 {
            return Err(CloudSyncLocalDbError::InvalidOperation);
        }

        let operation_id = result.operation_id.as_uuid().to_string();
        let device_id = self.device_id.to_string();
        let mut transaction = self
            .pool
            .begin()
            .await
            .map_err(CloudSyncLocalDbError::Database)?;
        let __sqlx_bind_426_4 = lease_token.to_string();
        let row = sqlx::query!("SELECT record_kind, record_id, operation_kind, expected_revision, request_fingerprint \
             FROM cloud_sync_outbox WHERE cloud_user_id = ?1 AND device_id = ?2 \
               AND operation_id = ?3 AND lease_token = ?4 AND status = 'leased'", cloud_user_id, device_id, operation_id, __sqlx_bind_426_4)
        .fetch_optional(&mut *transaction)
        .await
        .map_err(CloudSyncLocalDbError::Database)?
        .ok_or(CloudSyncLocalDbError::LeaseLost)?;

        let record_kind: String = row.record_kind;
        let record_id: String = row.record_id;
        let operation_kind: String = row.operation_kind;
        let expected_revision: Option<i64> = row.expected_revision;
        let fingerprint: Vec<u8> = row.request_fingerprint;
        if fingerprint.as_slice() != result.request_fingerprint.as_bytes() {
            return Err(CloudSyncLocalDbError::IdempotencyKeyReuse);
        }
        let expected_server_revision = match operation_kind.as_str() {
            "create" => 1,
            "update" | "delete" => expected_revision
                .and_then(|value| value.checked_add(1))
                .ok_or(CloudSyncLocalDbError::NumericOverflow)?,
            _ => return Err(CloudSyncLocalDbError::InvalidOperation),
        };
        if server_revision != expected_server_revision {
            return Err(CloudSyncLocalDbError::RevisionDidNotAdvance);
        }

        let local_update = sqlx::query!(
            "UPDATE cloud_sync_local_records SET cloud_revision = ?5 \
             WHERE cloud_user_id = ?1 AND device_id = ?2 AND record_kind = ?3 AND record_id = ?4",
            cloud_user_id,
            device_id,
            record_kind,
            record_id,
            server_revision
        )
        .execute(&mut *transaction)
        .await
        .map_err(CloudSyncLocalDbError::Database)?;
        if local_update.rows_affected() != 1 {
            return Err(CloudSyncLocalDbError::RecordStateConflict);
        }

        let __sqlx_bind_462_3 = result.request_fingerprint.as_bytes().as_slice();
        sqlx::query!("INSERT INTO cloud_sync_operation_receipts \
             (cloud_user_id, operation_id, request_fingerprint, server_revision, server_cursor, completed_at_unix) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)", cloud_user_id, operation_id, __sqlx_bind_462_3, server_revision, server_cursor, completed_at_unix)
        .execute(&mut *transaction)
        .await
        .map_err(CloudSyncLocalDbError::Database)?;

        let __sqlx_bind_469_4 = lease_token.to_string();
        let delete_result = sqlx::query!(
            "DELETE FROM cloud_sync_outbox WHERE cloud_user_id = ?1 AND device_id = ?2 \
             AND operation_id = ?3 AND lease_token = ?4 AND status = 'leased'",
            cloud_user_id,
            device_id,
            operation_id,
            __sqlx_bind_469_4
        )
        .execute(&mut *transaction)
        .await
        .map_err(CloudSyncLocalDbError::Database)?;
        if delete_result.rows_affected() != 1 {
            return Err(CloudSyncLocalDbError::LeaseLost);
        }

        sqlx::query!(
            "UPDATE cloud_sync_state SET last_server_cursor = MAX(last_server_cursor, ?3), \
             updated_at_unix = MAX(updated_at_unix, ?4) \
             WHERE cloud_user_id = ?1 AND device_id = ?2",
            cloud_user_id,
            device_id,
            server_cursor,
            completed_at_unix
        )
        .execute(&mut *transaction)
        .await
        .map_err(CloudSyncLocalDbError::Database)?;

        transaction
            .commit()
            .await
            .map_err(CloudSyncLocalDbError::Database)?;
        Ok(())
    }

    /// Saves a CloudSync profile record locally without creating an outbound
    /// operation. This is the write path for an account/device whose cloud
    /// consent is revoked or whose record kind is outside the selected scope.
    /// The prior local/cloud state remains available; any older paused
    /// operation for this same record is blocked so stale bytes cannot be
    /// released later as though they represented the new local value.
    pub async fn save_local_only_record(
        &self,
        cloud_user_id: i64,
        record: RecordKey,
        payload: Option<&[u8]>,
        is_deleted: bool,
        updated_at_unix: i64,
    ) -> Result<LocalSyncRecord, CloudSyncLocalDbError> {
        validate_account_id(cloud_user_id)?;
        record
            .validate()
            .map_err(|_| CloudSyncLocalDbError::InvalidOperation)?;
        if updated_at_unix < 0
            || (is_deleted && payload.is_some())
            || (!is_deleted
                && !payload.is_some_and(|bytes| {
                    !bytes.is_empty() && bytes.len() <= MAX_SYNC_PAYLOAD_BYTES
                }))
        {
            return Err(CloudSyncLocalDbError::InvalidOperation);
        }

        let payload = payload.map(|bytes| bytes.to_vec());
        let device_id = self.device_id.to_string();
        let mut transaction = self
            .pool
            .begin()
            .await
            .map_err(CloudSyncLocalDbError::Database)?;
        let consent = sqlx::query!(
            "SELECT consent_status, data_scope_mask FROM cloud_sync_consent \
             WHERE cloud_user_id = ?1 AND device_id = ?2",
            cloud_user_id,
            device_id
        )
        .fetch_optional(&mut *transaction)
        .await
        .map_err(CloudSyncLocalDbError::Database)?
        .ok_or(CloudSyncLocalDbError::ConsentRequired)?;
        let consent_status: String = consent.consent_status;
        let scope: i64 = consent.data_scope_mask;
        let scope = u64::try_from(scope).map_err(|_| CloudSyncLocalDbError::InvalidConsent)?;
        if consent_status == "granted" && scope & crate::required_scope_mask(record.kind) != 0 {
            return Err(CloudSyncLocalDbError::InvalidOperation);
        }

        let record_kind = record_kind_db(record.kind);
        let record_id = record.id.as_uuid().to_string();
        let current = sqlx::query!(
            "SELECT local_revision, cloud_revision, is_deleted, updated_at_unix \
             FROM cloud_sync_local_records WHERE cloud_user_id = ?1 AND device_id = ?2 \
               AND record_kind = ?3 AND record_id = ?4",
            cloud_user_id,
            device_id,
            record_kind,
            record_id
        )
        .fetch_optional(&mut *transaction)
        .await
        .map_err(CloudSyncLocalDbError::Database)?;

        let (local_revision, cloud_revision) = if let Some(row) = current {
            let previous_revision: i64 = row.local_revision;
            let previous_cloud_revision: Option<i64> = row.cloud_revision;
            let previous_deleted: i64 = row.is_deleted;
            let previous_updated: i64 = row.updated_at_unix;
            if previous_deleted != 0 || updated_at_unix < previous_updated {
                return Err(CloudSyncLocalDbError::RecordStateConflict);
            }
            (
                previous_revision
                    .checked_add(1)
                    .ok_or(CloudSyncLocalDbError::NumericOverflow)?,
                previous_cloud_revision,
            )
        } else {
            if is_deleted {
                return Err(CloudSyncLocalDbError::RecordStateConflict);
            }
            (1, None)
        };

        let __sqlx_bind_559_7 = if is_deleted { 1_i64 } else { 0_i64 };
        let __sqlx_bind_559_8 = payload.as_deref();
        sqlx::query!(
            "INSERT INTO cloud_sync_local_records \
             (cloud_user_id, device_id, record_kind, record_id, local_revision, \
              cloud_revision, is_deleted, payload, updated_at_unix) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9) \
             ON CONFLICT(cloud_user_id, device_id, record_kind, record_id) DO UPDATE SET \
                local_revision = excluded.local_revision, \
                is_deleted = excluded.is_deleted, payload = excluded.payload, \
                updated_at_unix = excluded.updated_at_unix",
            cloud_user_id,
            device_id,
            record_kind,
            record_id,
            local_revision,
            cloud_revision,
            __sqlx_bind_559_7,
            __sqlx_bind_559_8,
            updated_at_unix
        )
        .execute(&mut *transaction)
        .await
        .map_err(CloudSyncLocalDbError::Database)?;

        // A local-only edit supersedes any older queued bytes for this record.
        // Keep those bytes/fingerprints for forensic transparency, but ensure
        // they can never be released by the paused-upload confirmation.
        sqlx::query!(
            "UPDATE cloud_sync_outbox SET status = 'blocked', \
                lease_token = NULL, lease_until_unix = NULL, \
                last_error_code = 'local_edit_after_pause', \
                updated_at_unix = MAX(updated_at_unix, ?5) \
             WHERE cloud_user_id = ?1 AND device_id = ?2 \
               AND record_kind = ?3 AND record_id = ?4 \
               AND status IN ('pending', 'leased', 'paused_consent')",
            cloud_user_id,
            device_id,
            record_kind,
            record_id,
            updated_at_unix
        )
        .execute(&mut *transaction)
        .await
        .map_err(CloudSyncLocalDbError::Database)?;

        transaction
            .commit()
            .await
            .map_err(CloudSyncLocalDbError::Database)?;
        Ok(LocalSyncRecord {
            record,
            local_revision,
            cloud_revision: cloud_revision
                .map(|value| {
                    Revision::new(
                        u64::try_from(value)
                            .map_err(|_| CloudSyncLocalDbError::InvalidOperation)?,
                    )
                    .map_err(|_| CloudSyncLocalDbError::InvalidOperation)
                })
                .transpose()?,
            is_deleted,
            payload,
            updated_at_unix,
        })
    }

    pub async fn local_sync_record(
        &self,
        cloud_user_id: i64,
        record: RecordKey,
    ) -> Result<Option<LocalSyncRecord>, CloudSyncLocalDbError> {
        validate_account_id(cloud_user_id)?;
        record
            .validate()
            .map_err(|_| CloudSyncLocalDbError::InvalidOperation)?;
        let __sqlx_bind_608_2 = self.device_id.to_string();
        let __sqlx_bind_608_3 = record_kind_db(record.kind);
        let __sqlx_bind_608_4 = record.id.as_uuid().to_string();
        let row = sqlx::query!(
            "SELECT local_revision, cloud_revision, is_deleted, payload, updated_at_unix \
             FROM cloud_sync_local_records WHERE cloud_user_id = ?1 AND device_id = ?2 \
               AND record_kind = ?3 AND record_id = ?4",
            cloud_user_id,
            __sqlx_bind_608_2,
            __sqlx_bind_608_3,
            __sqlx_bind_608_4
        )
        .fetch_optional(&self.pool)
        .await
        .map_err(CloudSyncLocalDbError::Database)?;
        row.map(|row| {
            let cloud_revision: Option<i64> = row.cloud_revision;
            Ok(LocalSyncRecord {
                record,
                local_revision: row.local_revision,
                cloud_revision: cloud_revision
                    .map(|value| {
                        let value = u64::try_from(value)
                            .map_err(|_| CloudSyncLocalDbError::InvalidOperation)?;
                        Revision::new(value).map_err(|_| CloudSyncLocalDbError::InvalidOperation)
                    })
                    .transpose()?,
                is_deleted: row.is_deleted != 0,
                payload: row.payload,
                updated_at_unix: row.updated_at_unix,
            })
        })
        .transpose()
    }
}

pub(crate) fn record_kind_db(kind: RecordKind) -> &'static str {
    match kind {
        RecordKind::Transaction => "transaction",
        RecordKind::BudgetAllocation => "budget_allocation",
        RecordKind::BudgetReminderSchedule => "budget_reminder_schedule",
        RecordKind::BudgetThresholdRule => "budget_threshold_rule",
        RecordKind::EmiAccount => "emi_account",
        RecordKind::EmiInstallment => "emi_installment",
    }
}

pub(crate) fn record_kind_from_db(value: &str) -> Result<RecordKind, CloudSyncLocalDbError> {
    match value {
        "transaction" => Ok(RecordKind::Transaction),
        "budget_allocation" => Ok(RecordKind::BudgetAllocation),
        "budget_reminder_schedule" => Ok(RecordKind::BudgetReminderSchedule),
        "budget_threshold_rule" => Ok(RecordKind::BudgetThresholdRule),
        "emi_account" => Ok(RecordKind::EmiAccount),
        "emi_installment" => Ok(RecordKind::EmiInstallment),
        _ => Err(CloudSyncLocalDbError::InvalidOperation),
    }
}

fn operation_kind_db(kind: OperationKind) -> &'static str {
    match kind {
        OperationKind::Create => "create",
        OperationKind::Update => "update",
        OperationKind::Delete => "delete",
    }
}

fn operation_kind_from_db(value: &str) -> Result<OperationKind, CloudSyncLocalDbError> {
    match value {
        "create" => Ok(OperationKind::Create),
        "update" => Ok(OperationKind::Update),
        "delete" => Ok(OperationKind::Delete),
        _ => Err(CloudSyncLocalDbError::InvalidOperation),
    }
}
