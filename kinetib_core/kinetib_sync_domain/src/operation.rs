use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use thiserror::Error;
use uuid::Uuid;

use kinetib_cloud_domain::CloudDeviceId;

use crate::{ChangeCursor, RecordKey, Revision, SyncConflict, SyncPayload};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct OperationId(Uuid);

impl OperationId {
    pub fn new() -> Self {
        Self(Uuid::new_v4())
    }

    pub const fn from_uuid(value: Uuid) -> Self {
        Self(value)
    }

    pub const fn as_uuid(self) -> Uuid {
        self.0
    }

    pub const fn is_nil(self) -> bool {
        self.0.is_nil()
    }
}

impl Default for OperationId {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[repr(u8)]
#[serde(rename_all = "snake_case")]
pub enum OperationKind {
    Create = 1,
    Update = 2,
    Delete = 3,
}

impl OperationKind {
    const fn fingerprint_tag(self) -> u8 {
        self as u8
    }
}

/// SHA-256 digest of an operation's complete immutable request semantics.
/// It is an idempotency comparison value, not an authentication credential.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct OperationFingerprint([u8; 32]);

impl OperationFingerprint {
    pub const fn from_bytes(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }

    pub const fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }
}

/// One durable client mutation. The same operation ID and exact immutable
/// fields must be retained across IPC/WSS retries. Account ownership and the
/// authoritative commit timestamp are always server-derived.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SyncOperation {
    pub operation_id: OperationId,
    pub record: RecordKey,
    pub origin_device_id: CloudDeviceId,
    pub kind: OperationKind,
    pub expected_revision: Option<Revision>,
    /// Untrusted client timestamp for diagnostics only. It must never determine
    /// ordering, authorization, retention, or conflict winners.
    pub client_created_at_unix: i64,
    pub payload: SyncPayload,
}

impl SyncOperation {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        operation_id: OperationId,
        record: RecordKey,
        origin_device_id: CloudDeviceId,
        kind: OperationKind,
        expected_revision: Option<Revision>,
        client_created_at_unix: i64,
        payload: SyncPayload,
    ) -> Result<Self, OperationValidationError> {
        let operation = Self {
            operation_id,
            record,
            origin_device_id,
            kind,
            expected_revision,
            client_created_at_unix,
            payload,
        };
        operation.validate()?;
        Ok(operation)
    }

    pub fn validate(&self) -> Result<(), OperationValidationError> {
        if self.operation_id.is_nil()
            || self.origin_device_id.is_nil()
            || self.client_created_at_unix < 0
        {
            return Err(OperationValidationError::InvalidIdentityOrTime);
        }
        self.record
            .validate()
            .map_err(|_| OperationValidationError::InvalidRecord)?;
        match self.kind {
            OperationKind::Create if self.expected_revision.is_some() => {
                Err(OperationValidationError::CreateHasBaseRevision)
            }
            OperationKind::Create if self.payload.is_empty() => {
                Err(OperationValidationError::PayloadRequired)
            }
            OperationKind::Update if self.expected_revision.is_none() => {
                Err(OperationValidationError::ExpectedRevisionRequired)
            }
            OperationKind::Update if self.payload.is_empty() => {
                Err(OperationValidationError::PayloadRequired)
            }
            OperationKind::Delete if self.expected_revision.is_none() => {
                Err(OperationValidationError::ExpectedRevisionRequired)
            }
            OperationKind::Delete if !self.payload.is_empty() => {
                Err(OperationValidationError::DeletePayloadMustBeEmpty)
            }
            _ => Ok(()),
        }
    }

    /// The gateway must call this after bearer-token validation and before any
    /// repository access. A client-supplied device ID is never authorization.
    pub fn validate_origin_device(
        &self,
        authenticated_device_id: CloudDeviceId,
    ) -> Result<(), OperationValidationError> {
        if authenticated_device_id.is_nil() || self.origin_device_id != authenticated_device_id {
            return Err(OperationValidationError::DeviceBindingMismatch);
        }
        Ok(())
    }

    /// Hashes a deterministic, domain-separated encoding of every immutable
    /// mutation field except `operation_id`, which is the database idempotency
    /// key itself. Hashing payload bytes alone is unsafe: an attacker could
    /// reuse an operation ID and identical payload for another record or verb.
    pub fn request_fingerprint(&self) -> OperationFingerprint {
        let mut hasher = Sha256::new();
        hasher.update(b"kinetib.sync.operation.v1\0");
        hasher.update([self.record.kind.fingerprint_tag()]);
        hasher.update(self.record.id.as_uuid().as_bytes());
        hasher.update(self.origin_device_id.as_uuid().as_bytes());
        hasher.update([self.kind.fingerprint_tag()]);
        match self.expected_revision {
            Some(revision) => {
                hasher.update([1]);
                hasher.update(revision.get().to_be_bytes());
            }
            None => hasher.update([0]),
        }
        hasher.update(self.client_created_at_unix.to_be_bytes());
        hasher.update((self.payload.len() as u32).to_be_bytes());
        hasher.update(self.payload.as_bytes());
        let digest = hasher.finalize();
        let mut bytes = [0_u8; 32];
        bytes.copy_from_slice(&digest);
        OperationFingerprint::from_bytes(bytes)
    }
}

/// Terminal, account-scoped mutation rejection. Transient conditions such as
/// rate limiting are protocol errors, not durable operation results; the server
/// must not permanently cache them under the operation ID.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OperationRejectionCode {
    IdempotencyKeyReuse,
    UnsupportedRecordKind,
    InvalidPayload,
    PermissionDenied,
    RecordNotFound,
    RecordAlreadyExists,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "status",
    content = "detail",
    rename_all = "snake_case",
    deny_unknown_fields
)]
pub enum SyncOperationOutcome {
    Applied {
        revision: Revision,
        cursor: ChangeCursor,
    },
    AlreadyApplied {
        revision: Revision,
        cursor: ChangeCursor,
    },
    Conflict(SyncConflict),
    Rejected(OperationRejectionCode),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SyncOperationResult {
    pub operation_id: OperationId,
    pub request_fingerprint: OperationFingerprint,
    pub outcome: SyncOperationOutcome,
}

impl SyncOperationResult {
    pub fn validate(&self) -> Result<(), OperationValidationError> {
        if self.operation_id.is_nil() {
            return Err(OperationValidationError::InvalidIdentityOrTime);
        }
        match &self.outcome {
            SyncOperationOutcome::Applied { cursor, .. }
            | SyncOperationOutcome::AlreadyApplied { cursor, .. }
                if *cursor == ChangeCursor::START =>
            {
                return Err(OperationValidationError::MissingCommittedCursor);
            }
            SyncOperationOutcome::Conflict(conflict) => {
                conflict
                    .validate()
                    .map_err(|_| OperationValidationError::InvalidConflict)?;
                if conflict.operation_id != self.operation_id {
                    return Err(OperationValidationError::InvalidConflict);
                }
            }
            _ => {}
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum OperationValidationError {
    #[error("operation identity, device identity, or timestamp is invalid")]
    InvalidIdentityOrTime,
    #[error("operation record identity is invalid")]
    InvalidRecord,
    #[error("create operations must not carry a base revision")]
    CreateHasBaseRevision,
    #[error("update and delete operations require an expected revision")]
    ExpectedRevisionRequired,
    #[error("create and update operations require a payload")]
    PayloadRequired,
    #[error("delete operations must not carry a record payload")]
    DeletePayloadMustBeEmpty,
    #[error("operation result contains an invalid conflict")]
    InvalidConflict,
    #[error("operation device does not match the authenticated session")]
    DeviceBindingMismatch,
    #[error("a successful operation must include a committed change cursor")]
    MissingCommittedCursor,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{RecordId, RecordKind, SyncPayload};

    #[test]
    fn operation_kind_has_a_stable_one_byte_representation() {
        assert_eq!(std::mem::size_of::<OperationKind>(), 1);
        assert_eq!(OperationKind::Create as u8, 1);
        assert_eq!(OperationKind::Update as u8, 2);
        assert_eq!(OperationKind::Delete as u8, 3);
    }

    fn make_operation(
        kind: OperationKind,
        expected: Option<Revision>,
        bytes: &[u8],
    ) -> SyncOperation {
        SyncOperation {
            operation_id: OperationId::new(),
            record: RecordKey::new(RecordKind::Transaction, RecordId::new()).unwrap(),
            origin_device_id: CloudDeviceId::new(),
            kind,
            expected_revision: expected,
            client_created_at_unix: 100,
            payload: SyncPayload::new(bytes.to_vec()).unwrap(),
        }
    }

    #[test]
    fn create_update_delete_shapes_are_explicit() {
        assert!(make_operation(OperationKind::Create, None, b"{}")
            .validate()
            .is_ok());
        assert_eq!(
            make_operation(OperationKind::Create, Some(Revision::INITIAL), b"{}").validate(),
            Err(OperationValidationError::CreateHasBaseRevision)
        );
        assert!(
            make_operation(OperationKind::Update, Some(Revision::INITIAL), b"{}")
                .validate()
                .is_ok()
        );
        assert_eq!(
            make_operation(OperationKind::Delete, Some(Revision::INITIAL), b"{}").validate(),
            Err(OperationValidationError::DeletePayloadMustBeEmpty)
        );
        assert!(
            make_operation(OperationKind::Delete, Some(Revision::INITIAL), b"")
                .validate()
                .is_ok()
        );
    }

    #[test]
    fn request_fingerprint_covers_all_immutable_operation_fields() {
        let base = make_operation(OperationKind::Create, None, b"{\"amount\":1}");
        let same = SyncOperation {
            operation_id: OperationId::new(),
            ..base.clone()
        };
        assert_eq!(base.request_fingerprint(), same.request_fingerprint());

        let changed_payload = SyncOperation {
            payload: SyncPayload::new(b"{ \"amount\": 1 }".to_vec()).unwrap(),
            ..base.clone()
        };
        let changed_record = SyncOperation {
            record: RecordKey::new(RecordKind::BudgetAllocation, RecordId::new()).unwrap(),
            ..base.clone()
        };
        let changed_device = SyncOperation {
            origin_device_id: CloudDeviceId::new(),
            ..base.clone()
        };
        let changed_time = SyncOperation {
            client_created_at_unix: base.client_created_at_unix + 1,
            ..base.clone()
        };
        let changed_kind = SyncOperation {
            kind: OperationKind::Update,
            expected_revision: Some(Revision::INITIAL),
            ..base.clone()
        };
        assert_ne!(
            base.request_fingerprint(),
            changed_payload.request_fingerprint()
        );
        assert_ne!(
            base.request_fingerprint(),
            changed_record.request_fingerprint()
        );
        assert_ne!(
            base.request_fingerprint(),
            changed_device.request_fingerprint()
        );
        assert_ne!(
            base.request_fingerprint(),
            changed_time.request_fingerprint()
        );
        assert_ne!(
            base.request_fingerprint(),
            changed_kind.request_fingerprint()
        );
    }

    #[test]
    fn origin_device_must_match_authenticated_session() {
        let operation = make_operation(OperationKind::Create, None, b"{}");
        assert!(operation
            .validate_origin_device(operation.origin_device_id)
            .is_ok());
        assert_eq!(
            operation.validate_origin_device(CloudDeviceId::new()),
            Err(OperationValidationError::DeviceBindingMismatch)
        );
    }
}
