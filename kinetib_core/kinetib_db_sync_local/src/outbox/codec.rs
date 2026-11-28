use super::{operation_kind_from_db, record_kind_from_db, LeasedOperation};
use crate::CloudSyncLocalDbError;
use kinetib_cloud_domain::CloudDeviceId;
use kinetib_sync_domain::{OperationId, RecordId, RecordKey, Revision};
use uuid::Uuid;

pub(super) fn map_leased_operation(
    outbox_id: i64,
    record_kind: &str,
    record_id: &str,
    operation_id: &str,
    origin_device_id: &str,
    operation_kind: &str,
    expected_revision: Option<i64>,
    lease_token: &str,
    fingerprint: &[u8],
    client_created_at_unix: i64,
    payload: Vec<u8>,
    attempt_count: i64,
    lease_until_unix: i64,
) -> Result<LeasedOperation, CloudSyncLocalDbError> {
    let mut fingerprint_bytes = [0_u8; 32];
    if fingerprint.len() != fingerprint_bytes.len() {
        return Err(CloudSyncLocalDbError::InvalidOperation);
    }
    fingerprint_bytes.copy_from_slice(fingerprint);
    let record_id =
        Uuid::parse_str(record_id).map_err(|_| CloudSyncLocalDbError::InvalidOperation)?;
    let operation_id =
        Uuid::parse_str(operation_id).map_err(|_| CloudSyncLocalDbError::InvalidOperation)?;
    let origin_device_id = Uuid::parse_str(origin_device_id)
        .map_err(|_| CloudSyncLocalDbError::InvalidDeviceIdentity)?;
    let lease_token = Uuid::parse_str(lease_token).map_err(|_| CloudSyncLocalDbError::LeaseLost)?;
    let kind = record_kind_from_db(record_kind)?;
    let operation_kind = operation_kind_from_db(operation_kind)?;
    let expected_revision = match expected_revision {
        Some(value) => Some(
            Revision::new(
                u64::try_from(value).map_err(|_| CloudSyncLocalDbError::InvalidOperation)?,
            )
            .map_err(|_| CloudSyncLocalDbError::InvalidOperation)?,
        ),
        None => None,
    };
    Ok(LeasedOperation {
        outbox_id,
        operation_id: OperationId::from_uuid(operation_id),
        record: RecordKey::new(kind, RecordId::from_uuid(record_id))
            .map_err(|_| CloudSyncLocalDbError::InvalidOperation)?,
        kind: operation_kind,
        expected_revision,
        origin_device_id: CloudDeviceId::from_uuid(origin_device_id),
        client_created_at_unix,
        payload,
        request_fingerprint: fingerprint_bytes,
        attempt_count,
        lease_token,
        lease_until_unix,
    })
}

pub(super) fn validate_error_code(error_code: &str) -> Result<(), CloudSyncLocalDbError> {
    if error_code.is_empty()
        || error_code.len() > 64
        || !error_code
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_')
    {
        return Err(CloudSyncLocalDbError::InvalidOperation);
    }
    Ok(())
}
