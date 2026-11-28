//! Transactional account cursor allocation and append-only journal writes.

use super::SyncOperationRepositoryError;
use kinetib_cloud_domain::CloudDeviceId;
use kinetib_sync_domain::ChangeCursor;
use sqlx::{Postgres, Transaction};
use uuid::Uuid;

pub(super) async fn allocate_cursor(
    transaction: &mut Transaction<'_, Postgres>,
    user_id: i64,
    now_unix: i64,
) -> Result<ChangeCursor, SyncOperationRepositoryError> {
    let row = sqlx::query!(
        r#"UPDATE public.cloud_sync_account_state
           SET last_committed_cursor = last_committed_cursor + 1,
               updated_at_unix = GREATEST(updated_at_unix, $2)
           WHERE user_id = $1 AND last_committed_cursor < 9223372036854775807
           RETURNING last_committed_cursor AS "last_committed_cursor!""#,
        user_id,
        now_unix,
    )
    .fetch_optional(&mut **transaction)
    .await?;

    let cursor = row
        .ok_or(SyncOperationRepositoryError::NumericOverflow)?
        .last_committed_cursor;
    Ok(ChangeCursor::new(u64::try_from(cursor).map_err(|_| {
        SyncOperationRepositoryError::NumericOverflow
    })?))
}

pub(super) async fn append_change(
    transaction: &mut Transaction<'_, Postgres>,
    user_id: i64,
    cursor: ChangeCursor,
    record_id: Uuid,
    revision: i64,
    device_id: CloudDeviceId,
    content_kind: &str,
    payload: Option<&[u8]>,
    changed_at_unix: i64,
) -> Result<(), SyncOperationRepositoryError> {
    let cursor_i64 =
        i64::try_from(cursor.get()).map_err(|_| SyncOperationRepositoryError::NumericOverflow)?;
    let origin_device_id = device_id.as_uuid();
    sqlx::query!(
        r#"INSERT INTO public.cloud_sync_changes
               (user_id, cursor, record_kind, record_id, revision, changed_at_unix,
                origin_device_id, content_kind, payload)
           VALUES ($1, $2, 'transaction', $3, $4, $5, $6, $7, $8)"#,
        user_id,
        cursor_i64,
        record_id,
        revision,
        changed_at_unix,
        origin_device_id,
        content_kind,
        payload,
    )
    .execute(&mut **transaction)
    .await?;
    Ok(())
}
