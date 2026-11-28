use crate::outbox::{record_kind_db, record_kind_from_db};
use crate::{
    active_consent_scope, ensure_record_scope, validate_account_id, CloudSyncLocalDbContext,
    CloudSyncLocalDbError,
};
use kinetib_sync_domain::{ChangeContent, ChangeCursor, SyncChange};
use uuid::Uuid;

const MAX_INBOX_PAGE_CHANGES: usize = 2;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InboxState {
    pub last_received_cursor: ChangeCursor,
    pub last_applied_cursor: ChangeCursor,
    pub last_acknowledged_cursor: ChangeCursor,
    pub last_server_cursor: ChangeCursor,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InboxApplyResult {
    pub applied_count: usize,
    pub applied_through: ChangeCursor,
}

impl CloudSyncLocalDbContext {
    /// Durably stages a strictly ordered server page. Replayed pending cursors
    /// must match their original bytes; already-applied cursors are ignored.
    /// The page and `last_received_cursor` advance commit together.
    pub async fn stage_inbox_changes(
        &self,
        cloud_user_id: i64,
        server_head_cursor: ChangeCursor,
        changes: &[SyncChange],
        received_at_unix: i64,
    ) -> Result<ChangeCursor, CloudSyncLocalDbError> {
        validate_account_id(cloud_user_id)?;
        if changes.len() > MAX_INBOX_PAGE_CHANGES || received_at_unix < 0 {
            return Err(CloudSyncLocalDbError::InvalidOperation);
        }
        let server_head = i64::try_from(server_head_cursor.get())
            .map_err(|_| CloudSyncLocalDbError::NumericOverflow)?;
        let device_id = self.device_id.to_string();
        let mut transaction = self
            .pool
            .begin()
            .await
            .map_err(CloudSyncLocalDbError::Database)?;
        active_consent_scope(&mut transaction, cloud_user_id, &device_id).await?;
        let state = sqlx::query!(
            "SELECT last_received_cursor, last_applied_cursor, last_server_cursor \
             FROM cloud_sync_state WHERE cloud_user_id = ?1 AND device_id = ?2",
            cloud_user_id,
            device_id
        )
        .fetch_one(&mut *transaction)
        .await
        .map_err(CloudSyncLocalDbError::Database)?;
        let mut last_received: i64 = state.last_received_cursor;
        let last_applied: i64 = state.last_applied_cursor;
        let last_server: i64 = state.last_server_cursor;
        if server_head < last_received || server_head < last_server {
            return Err(CloudSyncLocalDbError::CursorOutOfOrder);
        }

        let staged_count: i64 = sqlx::query_scalar!(
            "SELECT COUNT(*) FROM cloud_sync_inbox WHERE cloud_user_id = ?1 AND device_id = ?2",
            cloud_user_id,
            device_id
        )
        .fetch_one(&mut *transaction)
        .await
        .map_err(CloudSyncLocalDbError::Database)?;
        let received_cursor =
            u64::try_from(last_received).map_err(|_| CloudSyncLocalDbError::InvalidOperation)?;
        let new_change_count = changes
            .iter()
            .filter(|change| change.cursor.get() > received_cursor)
            .count();
        if staged_count
            .checked_add(
                i64::try_from(new_change_count)
                    .map_err(|_| CloudSyncLocalDbError::NumericOverflow)?,
            )
            .ok_or(CloudSyncLocalDbError::NumericOverflow)?
            > crate::MAX_INBOX_STAGED_CHANGES
        {
            return Err(CloudSyncLocalDbError::QueueAtCapacity);
        }

        let mut previous_in_page = 0_i64;
        for change in changes {
            change
                .validate()
                .map_err(|_| CloudSyncLocalDbError::InvalidOperation)?;
            ensure_record_scope(
                &mut transaction,
                cloud_user_id,
                &device_id,
                change.record.kind,
            )
            .await?;
            let cursor = i64::try_from(change.cursor.get())
                .map_err(|_| CloudSyncLocalDbError::NumericOverflow)?;
            if cursor <= previous_in_page || cursor > server_head {
                return Err(CloudSyncLocalDbError::CursorOutOfOrder);
            }
            previous_in_page = cursor;

            if cursor <= last_received {
                if cursor <= last_applied {
                    continue;
                }
                let stored = sqlx::query!(
                    "SELECT record_kind, record_id, revision, changed_at_unix, origin_device_id, \
                     content_kind, payload FROM cloud_sync_inbox \
                     WHERE cloud_user_id = ?1 AND device_id = ?2 AND cursor = ?3",
                    cloud_user_id,
                    device_id,
                    cursor
                )
                .fetch_optional(&mut *transaction)
                .await
                .map_err(CloudSyncLocalDbError::Database)?
                .ok_or(CloudSyncLocalDbError::CursorReplayMismatch)?;
                if !stored_change_matches(
                    &stored.record_kind,
                    &stored.record_id,
                    stored.revision,
                    stored.changed_at_unix,
                    &stored.origin_device_id,
                    &stored.content_kind,
                    stored.payload.as_deref(),
                    change,
                )? {
                    return Err(CloudSyncLocalDbError::CursorReplayMismatch);
                }
                continue;
            }

            let expected = last_received
                .checked_add(1)
                .ok_or(CloudSyncLocalDbError::NumericOverflow)?;
            if cursor != expected {
                return Err(CloudSyncLocalDbError::CursorOutOfOrder);
            }
            let (content_kind, payload): (&str, Option<&[u8]>) = match &change.content {
                ChangeContent::Upsert(value) => ("upsert", Some(value.as_bytes())),
                ChangeContent::Tombstone => ("tombstone", None),
            };
            let __sqlx_bind_119_4 = record_kind_db(change.record.kind);
            let __sqlx_bind_119_5 = change.record.id.as_uuid().to_string();
            let __sqlx_bind_119_6 = i64::try_from(change.revision.get())
                .map_err(|_| CloudSyncLocalDbError::NumericOverflow)?;
            let __sqlx_bind_119_8 = change.origin_device_id.as_uuid().to_string();
            sqlx::query!(
                "INSERT INTO cloud_sync_inbox \
                 (cloud_user_id, device_id, cursor, record_kind, record_id, revision, \
                  changed_at_unix, origin_device_id, content_kind, payload, received_at_unix) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
                cloud_user_id,
                device_id,
                cursor,
                __sqlx_bind_119_4,
                __sqlx_bind_119_5,
                __sqlx_bind_119_6,
                change.changed_at_unix,
                __sqlx_bind_119_8,
                content_kind,
                payload,
                received_at_unix
            )
            .execute(&mut *transaction)
            .await
            .map_err(CloudSyncLocalDbError::Database)?;
            last_received = cursor;
        }

        sqlx::query!(
            "UPDATE cloud_sync_state SET last_received_cursor = ?3, \
             last_server_cursor = MAX(last_server_cursor, ?4), \
             updated_at_unix = MAX(updated_at_unix, ?5) \
             WHERE cloud_user_id = ?1 AND device_id = ?2",
            cloud_user_id,
            device_id,
            last_received,
            server_head,
            received_at_unix
        )
        .execute(&mut *transaction)
        .await
        .map_err(CloudSyncLocalDbError::Database)?;

        transaction
            .commit()
            .await
            .map_err(CloudSyncLocalDbError::Database)?;
        Ok(ChangeCursor::new(
            u64::try_from(last_received).map_err(|_| CloudSyncLocalDbError::InvalidOperation)?,
        ))
    }

    /// Applies up to two consecutive inbox changes in one transaction.
    /// Replica mutation, the CloudSync profile's visible local record (when it
    /// has no pending local edit), cursor advancement and inbox deletion are
    /// atomic. A crash replays the entire batch or none of it.
    pub async fn apply_next_inbox_batch(
        &self,
        cloud_user_id: i64,
        max_changes: usize,
        applied_at_unix: i64,
    ) -> Result<InboxApplyResult, CloudSyncLocalDbError> {
        validate_account_id(cloud_user_id)?;
        if !(1..=MAX_INBOX_PAGE_CHANGES).contains(&max_changes) || applied_at_unix < 0 {
            return Err(CloudSyncLocalDbError::InvalidOperation);
        }
        let device_id = self.device_id.to_string();
        let mut transaction = self
            .pool
            .begin()
            .await
            .map_err(CloudSyncLocalDbError::Database)?;
        active_consent_scope(&mut transaction, cloud_user_id, &device_id).await?;
        let last_applied: i64 = sqlx::query_scalar!(
            "SELECT last_applied_cursor FROM cloud_sync_state \
             WHERE cloud_user_id = ?1 AND device_id = ?2",
            cloud_user_id,
            device_id
        )
        .fetch_one(&mut *transaction)
        .await
        .map_err(CloudSyncLocalDbError::Database)?;
        let __sqlx_bind_163_4 =
            i64::try_from(max_changes).map_err(|_| CloudSyncLocalDbError::NumericOverflow)?;
        let rows = sqlx::query!(
            "SELECT cursor, record_kind, record_id, revision, changed_at_unix, \
             origin_device_id, content_kind, payload FROM cloud_sync_inbox \
             WHERE cloud_user_id = ?1 AND device_id = ?2 AND cursor > ?3 \
             ORDER BY cursor LIMIT ?4",
            cloud_user_id,
            device_id,
            last_applied,
            __sqlx_bind_163_4
        )
        .fetch_all(&mut *transaction)
        .await
        .map_err(CloudSyncLocalDbError::Database)?;

        if rows.is_empty() {
            transaction
                .commit()
                .await
                .map_err(CloudSyncLocalDbError::Database)?;
            return Ok(InboxApplyResult {
                applied_count: 0,
                applied_through: ChangeCursor::new(
                    u64::try_from(last_applied)
                        .map_err(|_| CloudSyncLocalDbError::InvalidOperation)?,
                ),
            });
        }

        let mut expected_cursor = last_applied;
        for row in &rows {
            let cursor: i64 = row.cursor;
            expected_cursor = expected_cursor
                .checked_add(1)
                .ok_or(CloudSyncLocalDbError::NumericOverflow)?;
            if cursor != expected_cursor {
                return Err(CloudSyncLocalDbError::CursorOutOfOrder);
            }
            apply_replica_change(
                &mut transaction,
                cloud_user_id,
                &device_id,
                &row.record_kind,
                &row.record_id,
                row.revision,
                row.cursor,
                &row.content_kind,
                row.payload.as_deref(),
                applied_at_unix,
            )
            .await?;
        }

        sqlx::query!(
            "UPDATE cloud_sync_state SET last_applied_cursor = ?3, \
             updated_at_unix = MAX(updated_at_unix, ?4) \
             WHERE cloud_user_id = ?1 AND device_id = ?2",
            cloud_user_id,
            device_id,
            expected_cursor,
            applied_at_unix
        )
        .execute(&mut *transaction)
        .await
        .map_err(CloudSyncLocalDbError::Database)?;

        sqlx::query!("DELETE FROM cloud_sync_inbox WHERE cloud_user_id = ?1 AND device_id = ?2 AND cursor <= ?3", cloud_user_id, device_id, expected_cursor)
        .execute(&mut *transaction)
        .await
        .map_err(CloudSyncLocalDbError::Database)?;

        transaction
            .commit()
            .await
            .map_err(CloudSyncLocalDbError::Database)?;
        Ok(InboxApplyResult {
            applied_count: rows.len(),
            applied_through: ChangeCursor::new(
                u64::try_from(expected_cursor)
                    .map_err(|_| CloudSyncLocalDbError::InvalidOperation)?,
            ),
        })
    }

    /// Monotonic acknowledgement is allowed only through a cursor that was
    /// fully applied to the CloudSync SQLite replica.
    pub async fn acknowledge_applied_cursor(
        &self,
        cloud_user_id: i64,
        requested: ChangeCursor,
        acknowledged_at_unix: i64,
    ) -> Result<ChangeCursor, CloudSyncLocalDbError> {
        validate_account_id(cloud_user_id)?;
        if acknowledged_at_unix < 0 {
            return Err(CloudSyncLocalDbError::InvalidOperation);
        }
        let requested =
            i64::try_from(requested.get()).map_err(|_| CloudSyncLocalDbError::NumericOverflow)?;
        let device_id = self.device_id.to_string();
        let mut transaction = self
            .pool
            .begin()
            .await
            .map_err(CloudSyncLocalDbError::Database)?;
        active_consent_scope(&mut transaction, cloud_user_id, &device_id).await?;
        let row = sqlx::query!(
            "SELECT last_acknowledged_cursor, last_applied_cursor \
             FROM cloud_sync_state WHERE cloud_user_id = ?1 AND device_id = ?2",
            cloud_user_id,
            device_id
        )
        .fetch_one(&mut *transaction)
        .await
        .map_err(CloudSyncLocalDbError::Database)?;
        let current_ack: i64 = row.last_acknowledged_cursor;
        let applied: i64 = row.last_applied_cursor;
        if requested < current_ack || requested > applied {
            return Err(CloudSyncLocalDbError::AcknowledgementBeyondApplied);
        }
        sqlx::query!(
            "UPDATE cloud_sync_state SET last_acknowledged_cursor = ?3, \
             updated_at_unix = MAX(updated_at_unix, ?4) \
             WHERE cloud_user_id = ?1 AND device_id = ?2",
            cloud_user_id,
            device_id,
            requested,
            acknowledged_at_unix
        )
        .execute(&mut *transaction)
        .await
        .map_err(CloudSyncLocalDbError::Database)?;
        transaction
            .commit()
            .await
            .map_err(CloudSyncLocalDbError::Database)?;
        Ok(ChangeCursor::new(
            u64::try_from(requested).map_err(|_| CloudSyncLocalDbError::InvalidOperation)?,
        ))
    }

    pub async fn inbox_state(
        &self,
        cloud_user_id: i64,
    ) -> Result<InboxState, CloudSyncLocalDbError> {
        validate_account_id(cloud_user_id)?;
        let __sqlx_bind_263_2 = self.device_id.to_string();
        let row = sqlx::query!(
            "SELECT last_received_cursor, last_applied_cursor, \
             last_acknowledged_cursor, last_server_cursor \
             FROM cloud_sync_state WHERE cloud_user_id = ?1 AND device_id = ?2",
            cloud_user_id,
            __sqlx_bind_263_2
        )
        .fetch_one(&self.pool)
        .await
        .map_err(CloudSyncLocalDbError::Database)?;
        let received: i64 = row.last_received_cursor;
        let applied: i64 = row.last_applied_cursor;
        let acknowledged: i64 = row.last_acknowledged_cursor;
        let head: i64 = row.last_server_cursor;
        Ok(InboxState {
            last_received_cursor: to_cursor(received)?,
            last_applied_cursor: to_cursor(applied)?,
            last_acknowledged_cursor: to_cursor(acknowledged)?,
            last_server_cursor: to_cursor(head)?,
        })
    }
}

async fn apply_replica_change(
    transaction: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    cloud_user_id: i64,
    device_id: &str,
    kind: &str,
    record_id: &str,
    revision: i64,
    cursor: i64,
    content_kind: &str,
    payload: Option<&[u8]>,
    applied_at_unix: i64,
) -> Result<(), CloudSyncLocalDbError> {
    let typed_kind = record_kind_from_db(kind)?;
    ensure_record_scope(transaction, cloud_user_id, device_id, typed_kind).await?;
    let record_id =
        Uuid::parse_str(record_id).map_err(|_| CloudSyncLocalDbError::InvalidOperation)?;
    let is_deleted = match content_kind {
        "upsert" if payload.is_some_and(|bytes| !bytes.is_empty() && bytes.len() <= 16 * 1024) => {
            0_i64
        }
        "tombstone" if payload.is_none() => 1_i64,
        _ => return Err(CloudSyncLocalDbError::InvalidOperation),
    };
    let __sqlx_bind_302_4 = record_id.to_string();
    let existing_revision: Option<i64> = sqlx::query_scalar!(
        "SELECT revision FROM cloud_sync_records WHERE cloud_user_id = ?1 AND device_id = ?2 \
         AND record_kind = ?3 AND record_id = ?4",
        cloud_user_id,
        device_id,
        kind,
        __sqlx_bind_302_4
    )
    .fetch_optional(&mut **transaction)
    .await
    .map_err(CloudSyncLocalDbError::Database)?;
    if existing_revision.is_some_and(|previous| revision <= previous) {
        return Err(CloudSyncLocalDbError::RevisionDidNotAdvance);
    }

    let __sqlx_bind_317_4 = record_id.to_string();
    sqlx::query!(
        "INSERT INTO cloud_sync_records \
         (cloud_user_id, device_id, record_kind, record_id, revision, is_deleted, payload, source_cursor, updated_at_unix) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9) \
         ON CONFLICT(cloud_user_id, device_id, record_kind, record_id) DO UPDATE SET \
            revision = excluded.revision, is_deleted = excluded.is_deleted, \
            payload = excluded.payload, source_cursor = excluded.source_cursor, \
            updated_at_unix = excluded.updated_at_unix",
        cloud_user_id,
        device_id,
        kind,
        __sqlx_bind_317_4,
        revision,
        is_deleted,
        payload,
        cursor,
        applied_at_unix
    )
    .execute(&mut **transaction)
    .await
    .map_err(CloudSyncLocalDbError::Database)?;

    let __sqlx_bind_339_4 = record_id.to_string();
    let has_pending_local_operation: i64 = sqlx::query_scalar!(
        "SELECT EXISTS(SELECT 1 FROM cloud_sync_outbox WHERE cloud_user_id = ?1 \
         AND device_id = ?2 AND record_kind = ?3 AND record_id = ?4)",
        cloud_user_id,
        device_id,
        kind,
        __sqlx_bind_339_4
    )
    .fetch_one(&mut **transaction)
    .await
    .map_err(CloudSyncLocalDbError::Database)?;

    // Do not overwrite a local edit while its outbound operation is pending.
    // The remote replica advances; the local edit remains for conflict handling.
    if has_pending_local_operation == 0 {
        let __sqlx_bind_354_4 = record_id.to_string();
        let current_local_revision: Option<i64> = sqlx::query_scalar!(
            "SELECT local_revision FROM cloud_sync_local_records WHERE cloud_user_id = ?1 \
             AND device_id = ?2 AND record_kind = ?3 AND record_id = ?4",
            cloud_user_id,
            device_id,
            kind,
            __sqlx_bind_354_4
        )
        .fetch_optional(&mut **transaction)
        .await
        .map_err(CloudSyncLocalDbError::Database)?;
        let local_revision = current_local_revision
            .map(|value| {
                value
                    .checked_add(1)
                    .ok_or(CloudSyncLocalDbError::NumericOverflow)
            })
            .transpose()?
            .unwrap_or(1);
        let __sqlx_bind_369_4 = record_id.to_string();
        sqlx::query!(
            "INSERT INTO cloud_sync_local_records \
             (cloud_user_id, device_id, record_kind, record_id, local_revision, cloud_revision, \
              is_deleted, payload, updated_at_unix) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9) \
             ON CONFLICT(cloud_user_id, device_id, record_kind, record_id) DO UPDATE SET \
                local_revision = excluded.local_revision, cloud_revision = excluded.cloud_revision, \
                is_deleted = excluded.is_deleted, payload = excluded.payload, \
                updated_at_unix = excluded.updated_at_unix",
            cloud_user_id,
            device_id,
            kind,
            __sqlx_bind_369_4,
            local_revision,
            revision,
            is_deleted,
            payload,
            applied_at_unix
        )
        .execute(&mut **transaction)
        .await
        .map_err(CloudSyncLocalDbError::Database)?;
    }
    Ok(())
}

fn stored_change_matches(
    kind: &str,
    record_id: &str,
    revision: i64,
    changed_at: i64,
    origin: &str,
    content_kind: &str,
    payload: Option<&[u8]>,
    change: &SyncChange,
) -> Result<bool, CloudSyncLocalDbError> {
    let (expected_content, expected_payload): (&str, Option<&[u8]>) = match &change.content {
        ChangeContent::Upsert(payload) => ("upsert", Some(payload.as_bytes())),
        ChangeContent::Tombstone => ("tombstone", None),
    };
    Ok(kind == record_kind_db(change.record.kind)
        && record_id == change.record.id.as_uuid().to_string()
        && revision
            == i64::try_from(change.revision.get())
                .map_err(|_| CloudSyncLocalDbError::NumericOverflow)?
        && changed_at == change.changed_at_unix
        && origin == change.origin_device_id.as_uuid().to_string()
        && content_kind == expected_content
        && payload == expected_payload)
}

fn to_cursor(value: i64) -> Result<ChangeCursor, CloudSyncLocalDbError> {
    Ok(ChangeCursor::new(
        u64::try_from(value).map_err(|_| CloudSyncLocalDbError::InvalidOperation)?,
    ))
}
