//! Cloud identity and synchronization DTOs for IPC protocol v5.
//!
//! These DTOs are transport contracts only. The kernel derives account and
//! device authorization from the authenticated session; no account/user ID is
//! accepted from a caller.

use kinetib_cloud_domain::{CloudDeviceClass, CloudDeviceId, MAX_DEVICE_NAME_BYTES};
use kinetib_sync_domain::{
    ChangeCursor, ConflictId, ConflictResolution, SyncChange, SyncOperation, SyncOperationResult,
};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;

use crate::limits::{
    MAX_IPC_SYNC_BATCH_PAYLOAD_BYTES, MAX_IPC_SYNC_OPERATION_PAYLOAD_BYTES,
    MAX_SYNC_CHANGES_PER_IPC_RESPONSE, MAX_SYNC_OPERATIONS_PER_IPC_REQUEST,
};

/// Minimal current-device information; database account identifiers are never
/// serialized to native clients.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CloudDeviceSummary {
    pub device_id: CloudDeviceId,
    pub class: CloudDeviceClass,
    pub display_name: String,
    pub created_at_unix: i64,
    pub last_seen_at_unix: i64,
}

impl CloudDeviceSummary {
    pub fn is_well_formed(&self) -> bool {
        !self.device_id.is_nil()
            && !self.display_name.trim().is_empty()
            && self.display_name.len() <= MAX_DEVICE_NAME_BYTES
            && !self.display_name.chars().any(char::is_control)
            && self.created_at_unix >= 0
            && self.last_seen_at_unix >= self.created_at_unix
    }
}

impl std::fmt::Debug for CloudDeviceSummary {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("CloudDeviceSummary")
            .field("device_id", &self.device_id)
            .field("class", &self.class)
            .field("display_name", &"[REDACTED]")
            .field("created_at_unix", &self.created_at_unix)
            .field("last_seen_at_unix", &self.last_seen_at_unix)
            .finish()
    }
}

/// Current device and account-level change-journal state.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CloudStatusResponse {
    pub device: Option<CloudDeviceSummary>,
    pub head_cursor: ChangeCursor,
    pub acknowledged_cursor: ChangeCursor,
    pub last_successful_sync_at_unix: Option<i64>,
}

impl CloudStatusResponse {
    pub fn is_well_formed(&self) -> bool {
        self.acknowledged_cursor <= self.head_cursor
            && self.last_successful_sync_at_unix.is_none_or(|timestamp| {
                timestamp >= 0
                    && self
                        .device
                        .as_ref()
                        .is_none_or(|device| timestamp >= device.created_at_unix)
            })
            && self
                .device
                .as_ref()
                .is_none_or(CloudDeviceSummary::is_well_formed)
            && (self.device.is_some()
                || (self.acknowledged_cursor == ChangeCursor::START
                    && self.last_successful_sync_at_unix.is_none()))
    }
}

impl std::fmt::Debug for CloudStatusResponse {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("CloudStatusResponse")
            .field("device_registered", &self.device.is_some())
            .field("head_cursor", &self.head_cursor)
            .field("acknowledged_cursor", &self.acknowledged_cursor)
            .field(
                "last_successful_sync_at_unix",
                &self.last_successful_sync_at_unix,
            )
            .finish()
    }
}

/// Stable installation-generated device identity plus a user-facing label.
/// The caller must persist this UUID locally and reuse it across app restarts.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RegisterCloudDeviceRequest {
    pub device_id: CloudDeviceId,
    pub class: CloudDeviceClass,
    pub display_name: String,
}

impl std::fmt::Debug for RegisterCloudDeviceRequest {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("RegisterCloudDeviceRequest")
            .field("device_id", &self.device_id)
            .field("class", &self.class)
            .field("display_name", &"[REDACTED]")
            .finish()
    }
}

impl RegisterCloudDeviceRequest {
    pub fn is_well_formed(&self) -> bool {
        !self.device_id.is_nil()
            && !self.display_name.trim().is_empty()
            && self.display_name.len() <= MAX_DEVICE_NAME_BYTES
            && !self.display_name.chars().any(char::is_control)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RegisterCloudDeviceResponse {
    pub device_id: CloudDeviceId,
    pub registered_at_unix: i64,
    pub last_seen_at_unix: i64,
}

impl RegisterCloudDeviceResponse {
    pub fn is_well_formed(&self) -> bool {
        !self.device_id.is_nil()
            && self.registered_at_unix >= 0
            && self.last_seen_at_unix >= self.registered_at_unix
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SynchronizationReadyResponse {
    pub requested_after_cursor: ChangeCursor,
    pub head_cursor: ChangeCursor,
    pub acknowledged_cursor: ChangeCursor,
    pub initial_bootstrap_required: bool,
}

impl SynchronizationReadyResponse {
    pub fn is_well_formed(&self) -> bool {
        self.requested_after_cursor <= self.head_cursor
            && self.acknowledged_cursor <= self.head_cursor
    }
}

/// Bounded result set for a push batch. Results must be unique by operation ID.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SyncOperationsResponse {
    pub results: Vec<SyncOperationResult>,
}

impl SyncOperationsResponse {
    pub fn validate(&self) -> bool {
        if self.results.is_empty() || self.results.len() > MAX_SYNC_OPERATIONS_PER_IPC_REQUEST {
            return false;
        }
        let mut ids = HashSet::with_capacity(self.results.len());
        self.results
            .iter()
            .all(|result| result.validate().is_ok() && ids.insert(result.operation_id))
    }
}

/// Incremental change page. `next_cursor` is exactly the last delivered cursor,
/// or equals `after_cursor` for an empty page; it never skips unseen changes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SyncChangePage {
    pub after_cursor: ChangeCursor,
    pub next_cursor: ChangeCursor,
    pub has_more: bool,
    pub changes: Vec<SyncChange>,
}

impl SyncChangePage {
    pub fn validate(&self) -> bool {
        if self.changes.len() > MAX_SYNC_CHANGES_PER_IPC_RESPONSE
            || self.next_cursor < self.after_cursor
        {
            return false;
        }
        if self.changes.is_empty() {
            return !self.has_more && self.next_cursor == self.after_cursor;
        }

        let mut previous = self.after_cursor;
        for change in &self.changes {
            if change.validate().is_err()
                || change.cursor <= previous
                || change.cursor > self.next_cursor
            {
                return false;
            }
            previous = change.cursor;
        }
        previous == self.next_cursor
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SyncCursorAcknowledgement {
    pub acknowledged_cursor: ChangeCursor,
}

/// Optional because the operation may still be unknown to the server after a
/// lost request/response. A missing result is not proof that a new operation ID
/// should be generated; retry the original immutable operation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SyncOperationStatusResponse {
    pub result: Option<SyncOperationResult>,
}

impl SyncOperationStatusResponse {
    pub fn is_well_formed(&self) -> bool {
        self.result
            .as_ref()
            .is_none_or(|result| result.validate().is_ok())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SyncConflictResolutionResponse {
    pub conflict_id: ConflictId,
    /// Present when ReapplyLocal created a new cloud operation result. Absent
    /// when the client accepted the current cloud state.
    pub replacement_result: Option<SyncOperationResult>,
}

impl SyncConflictResolutionResponse {
    pub fn is_well_formed(&self) -> bool {
        !self.conflict_id.is_nil()
            && self
                .replacement_result
                .as_ref()
                .is_none_or(|result| result.validate().is_ok())
    }
}

/// A successful local-only transition revokes this device's cloud session but
/// deliberately leaves the cloud account and its existing data untouched.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LocalOnlyTransitionResponse {
    pub cloud_session_revoked: bool,
    pub cloud_data_preserved: bool,
}

impl LocalOnlyTransitionResponse {
    pub const fn is_well_formed(self) -> bool {
        self.cloud_session_revoked && self.cloud_data_preserved
    }
}

/// Helper used by request validation to enforce transport-specific sizing in
/// addition to the larger domain-level SyncPayload bound.
pub fn valid_ipc_sync_operations(operations: &[SyncOperation]) -> bool {
    if operations.is_empty() || operations.len() > MAX_SYNC_OPERATIONS_PER_IPC_REQUEST {
        return false;
    }
    let Some(first) = operations.first() else {
        return false;
    };
    let batch_device_id = first.origin_device_id;
    let mut ids = HashSet::with_capacity(operations.len());
    let mut aggregate_payload_bytes = 0_usize;
    operations.iter().all(|operation| {
        if operation.validate().is_err()
            || operation.origin_device_id != batch_device_id
            || operation.payload.len() > MAX_IPC_SYNC_OPERATION_PAYLOAD_BYTES
            || ids.contains(&operation.operation_id)
        {
            return false;
        }
        let Some(total) = aggregate_payload_bytes.checked_add(operation.payload.len()) else {
            return false;
        };
        if total > MAX_IPC_SYNC_BATCH_PAYLOAD_BYTES {
            return false;
        }
        aggregate_payload_bytes = total;
        ids.insert(operation.operation_id)
    })
}

/// Helper used by request validation; the replacement operation must remain
/// bound to the conflict's record and current cloud revision.
pub fn valid_conflict_resolution(conflict_id: ConflictId, resolution: &ConflictResolution) -> bool {
    if conflict_id.is_nil() {
        return false;
    }
    match resolution {
        ConflictResolution::AcceptCloud => true,
        ConflictResolution::ReapplyLocal(operation) => {
            operation.validate().is_ok()
                && operation.payload.len() <= MAX_IPC_SYNC_OPERATION_PAYLOAD_BYTES
        }
    }
}

pub fn valid_pull_limit(limit: u16) -> bool {
    limit > 0 && usize::from(limit) <= MAX_SYNC_CHANGES_PER_IPC_RESPONSE
}

pub fn valid_register_cloud_device(value: &RegisterCloudDeviceRequest) -> bool {
    value.is_well_formed()
}

pub fn valid_begin_sync_response(value: &SynchronizationReadyResponse) -> bool {
    value.is_well_formed()
}

#[cfg(test)]
mod tests {
    use super::*;
    use kinetib_cloud_domain::CloudDeviceId;
    use kinetib_sync_domain::{
        OperationId, OperationKind, RecordId, RecordKey, RecordKind, SyncPayload,
    };

    fn operation() -> SyncOperation {
        SyncOperation::new(
            OperationId::new(),
            RecordKey::new(RecordKind::Transaction, RecordId::new()).unwrap(),
            CloudDeviceId::new(),
            OperationKind::Create,
            None,
            1_800_000_000,
            SyncPayload::new(vec![1, 2, 3]).unwrap(),
        )
        .unwrap()
    }

    #[test]
    fn device_registration_requires_non_nil_id_and_bounded_label() {
        let valid = RegisterCloudDeviceRequest {
            device_id: CloudDeviceId::new(),
            class: CloudDeviceClass::Laptop,
            display_name: "Development laptop".into(),
        };
        assert!(valid.is_well_formed());
        let mut invalid = valid;
        invalid.display_name = "\ninvalid".into();
        assert!(!invalid.is_well_formed());
    }

    #[test]
    fn device_registration_debug_redacts_the_display_name() {
        let request = RegisterCloudDeviceRequest {
            device_id: CloudDeviceId::new(),
            class: CloudDeviceClass::Phone,
            display_name: "private device label".into(),
        };
        let debug = format!("{request:?}");
        assert!(debug.contains("REDACTED"));
        assert!(!debug.contains("private device label"));
    }

    #[test]
    fn cloud_status_requires_acknowledged_cursor_not_ahead_of_head() {
        let response = CloudStatusResponse {
            device: None,
            head_cursor: ChangeCursor::new(4),
            acknowledged_cursor: ChangeCursor::new(5),
            last_successful_sync_at_unix: None,
        };
        assert!(!response.is_well_formed());
    }

    #[test]
    fn sync_push_checks_unique_ids_and_ipc_payload_bound() {
        let valid = operation();
        assert!(valid_ipc_sync_operations(std::slice::from_ref(&valid)));
        let mut duplicate = valid.clone();
        duplicate.payload = SyncPayload::new(vec![4, 5, 6]).unwrap();
        assert!(!valid_ipc_sync_operations(&[valid.clone(), duplicate]));
        let mut foreign_device = valid.clone();
        foreign_device.operation_id = OperationId::new();
        foreign_device.origin_device_id = CloudDeviceId::new();
        assert!(!valid_ipc_sync_operations(&[valid.clone(), foreign_device]));
        let too_large =
            SyncPayload::new(vec![0; MAX_IPC_SYNC_OPERATION_PAYLOAD_BYTES + 1]).unwrap();
        let oversized = SyncOperation::new(
            OperationId::new(),
            valid.record,
            valid.origin_device_id,
            OperationKind::Create,
            None,
            1_800_000_000,
            too_large,
        )
        .unwrap();
        assert!(!valid_ipc_sync_operations(&[oversized]));
    }

    #[test]
    fn sync_push_checks_aggregate_payload_budget() {
        let first = operation();
        let second = SyncOperation::new(
            OperationId::new(),
            RecordKey::new(RecordKind::Transaction, RecordId::new()).unwrap(),
            CloudDeviceId::new(),
            OperationKind::Create,
            None,
            1_800_000_000,
            SyncPayload::new(vec![7; MAX_IPC_SYNC_BATCH_PAYLOAD_BYTES / 2 + 1]).unwrap(),
        )
        .unwrap();
        let first = SyncOperation::new(
            first.operation_id,
            first.record,
            first.origin_device_id,
            OperationKind::Create,
            None,
            first.client_created_at_unix,
            SyncPayload::new(vec![8; MAX_IPC_SYNC_BATCH_PAYLOAD_BYTES / 2]).unwrap(),
        )
        .unwrap();
        assert!(!valid_ipc_sync_operations(&[first, second]));
    }

    #[test]
    fn pull_page_must_not_acknowledge_undelivered_changes() {
        let page = SyncChangePage {
            after_cursor: ChangeCursor::new(3),
            next_cursor: ChangeCursor::new(4),
            has_more: false,
            changes: Vec::new(),
        };
        assert!(!page.validate());
    }

    #[test]
    fn initial_sync_state_cannot_report_acknowledgement_ahead_of_head() {
        let response = SynchronizationReadyResponse {
            requested_after_cursor: ChangeCursor::new(0),
            head_cursor: ChangeCursor::new(3),
            acknowledged_cursor: ChangeCursor::new(4),
            initial_bootstrap_required: true,
        };
        assert!(!valid_begin_sync_response(&response));
    }

    #[test]
    fn local_only_transition_requires_revocation_and_preservation() {
        assert!(LocalOnlyTransitionResponse {
            cloud_session_revoked: true,
            cloud_data_preserved: true,
        }
        .is_well_formed());
        assert!(!LocalOnlyTransitionResponse {
            cloud_session_revoked: true,
            cloud_data_preserved: false,
        }
        .is_well_formed());
    }

    #[test]
    fn conflict_resolution_helper_rejects_nil_conflict_ids() {
        assert!(!valid_conflict_resolution(
            ConflictId::from_uuid(uuid::Uuid::nil()),
            &ConflictResolution::AcceptCloud,
        ));
    }
}
