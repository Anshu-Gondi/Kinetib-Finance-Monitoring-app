//! Conflict construction and record-history consistency checks.

use super::SyncOperationRepositoryError;
use kinetib_sync_domain::{
    ChangeCursor, ConflictId, ConflictReason, Revision, SyncConflict, SyncOperation,
    SyncOperationOutcome,
};
use sqlx::{Postgres, Transaction};
use uuid::Uuid;

pub(super) async fn missing_or_deleted_conflict(
    transaction: &mut Transaction<'_, Postgres>,
    user_id: i64,
    operation: &SyncOperation,
    record_id: Uuid,
    account_cursor: i64,
) -> Result<SyncOperationOutcome, SyncOperationRepositoryError> {
    let history = latest_change(transaction, user_id, record_id).await?;
    if let Some(history_row) = history {
        if history_row.content_kind == "tombstone" {
            return conflict_outcome(
                operation,
                Some(history_row.revision),
                true,
                ChangeCursor::new(
                    u64::try_from(history_row.cursor)
                        .map_err(|_| SyncOperationRepositoryError::NumericOverflow)?,
                ),
                ConflictReason::RecordDeleted,
            );
        }

        // A live upsert followed by a missing row means a legacy path deleted
        // it without a tombstone. Fail closed until Phase 5.5 journals deletes.
        return Err(SyncOperationRepositoryError::JournalHistoryUnavailable);
    }

    let current_cursor = account_cursor;
    conflict_outcome(
        operation,
        None,
        false,
        ChangeCursor::new(
            u64::try_from(current_cursor)
                .map_err(|_| SyncOperationRepositoryError::NumericOverflow)?,
        ),
        ConflictReason::RecordMissing,
    )
}

pub(super) async fn current_record_cursor(
    transaction: &mut Transaction<'_, Postgres>,
    user_id: i64,
    record_id: Uuid,
    current_revision: i64,
) -> Result<ChangeCursor, SyncOperationRepositoryError> {
    let record_state = sqlx::query!(
        r#"SELECT cursor AS "cursor!", revision AS "revision!"
           FROM public.cloud_sync_changes
           WHERE user_id = $1 AND record_kind = 'transaction' AND record_id = $2
           ORDER BY cursor DESC LIMIT 1"#,
        user_id,
        record_id,
    )
    .fetch_optional(&mut **transaction)
    .await?;

    let record_state =
        record_state.ok_or(SyncOperationRepositoryError::JournalHistoryUnavailable)?;
    if record_state.cursor <= 0 || record_state.revision != current_revision {
        // Existing CRUD and recurring-worker updates are not journal-integrated
        // until Phase 5.5. Do not attach an old cursor to a newer live revision.
        return Err(SyncOperationRepositoryError::JournalHistoryUnavailable);
    }
    let cursor = record_state.cursor;
    Ok(ChangeCursor::new(u64::try_from(cursor).map_err(|_| {
        SyncOperationRepositoryError::NumericOverflow
    })?))
}

struct LatestChange {
    cursor: i64,
    revision: i64,
    content_kind: String,
}

pub(super) async fn record_has_history(
    transaction: &mut Transaction<'_, Postgres>,
    user_id: i64,
    record_id: Uuid,
) -> Result<bool, SyncOperationRepositoryError> {
    let has_history = sqlx::query_scalar!(
        r#"SELECT EXISTS(
            SELECT 1 FROM public.cloud_sync_changes
            WHERE user_id = $1 AND record_kind = 'transaction' AND record_id = $2
        ) AS "has_history!""#,
        user_id,
        record_id,
    )
    .fetch_one(&mut **transaction)
    .await?;
    Ok(has_history)
}

async fn latest_change(
    transaction: &mut Transaction<'_, Postgres>,
    user_id: i64,
    record_id: Uuid,
) -> Result<Option<LatestChange>, SyncOperationRepositoryError> {
    let row = sqlx::query!(
        r#"SELECT cursor AS "cursor!", revision AS "revision!",
                  content_kind AS "content_kind!"
           FROM public.cloud_sync_changes
           WHERE user_id = $1 AND record_kind = 'transaction' AND record_id = $2
           ORDER BY cursor DESC LIMIT 1"#,
        user_id,
        record_id,
    )
    .fetch_optional(&mut **transaction)
    .await?;

    Ok(row.map(|row| LatestChange {
        cursor: row.cursor,
        revision: row.revision,
        content_kind: row.content_kind,
    }))
}

pub(super) fn conflict_outcome(
    operation: &SyncOperation,
    current_revision: Option<i64>,
    current_is_deleted: bool,
    current_cursor: ChangeCursor,
    reason: ConflictReason,
) -> Result<SyncOperationOutcome, SyncOperationRepositoryError> {
    let current_revision = current_revision.map(revision_from_i64).transpose()?;
    let conflict = SyncConflict {
        id: ConflictId::new(),
        operation_id: operation.operation_id,
        record: operation.record,
        expected_revision: operation.expected_revision,
        current_revision,
        current_is_deleted,
        current_cursor,
        reason,
    };
    conflict
        .validate()
        .map_err(|_| SyncOperationRepositoryError::InvalidConflict)?;
    Ok(SyncOperationOutcome::Conflict(conflict))
}

pub(super) fn revision_from_i64(value: i64) -> Result<Revision, SyncOperationRepositoryError> {
    let value = u64::try_from(value).map_err(|_| SyncOperationRepositoryError::NumericOverflow)?;
    Revision::new(value).map_err(|_| SyncOperationRepositoryError::NumericOverflow)
}
