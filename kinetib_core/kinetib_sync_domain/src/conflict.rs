use serde::{Deserialize, Serialize};
use thiserror::Error;
use uuid::Uuid;

use crate::ChangeCursor;
use crate::{OperationId, OperationValidationError, RecordKey, Revision, SyncOperation};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ConflictId(Uuid);

impl ConflictId {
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

impl Default for ConflictId {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConflictReason {
    RevisionMismatch,
    RecordAlreadyExists,
    RecordDeleted,
    RecordMissing,
}

/// A conflict is an explicit record of a rejected stale or invalid mutation.
/// It contains no user-facing merge guess and no AI-selected winner.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SyncConflict {
    pub id: ConflictId,
    pub operation_id: OperationId,
    pub record: RecordKey,
    pub expected_revision: Option<Revision>,
    pub current_revision: Option<Revision>,
    pub current_is_deleted: bool,
    pub current_cursor: ChangeCursor,
    pub reason: ConflictReason,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "choice",
    content = "replacement",
    rename_all = "snake_case",
    deny_unknown_fields
)]
pub enum ConflictResolution {
    /// Discard the pending local mutation and accept the current cloud state.
    AcceptCloud,
    /// Explicitly submit a new operation against the current cloud revision.
    /// It must have a new operation ID; the original operation remains immutable.
    ReapplyLocal(Box<SyncOperation>),
}

impl SyncConflict {
    pub fn validate(&self) -> Result<(), SyncConflictError> {
        if self.id.is_nil() || self.operation_id.is_nil() {
            return Err(SyncConflictError::InvalidIdentity);
        }
        self.record
            .validate()
            .map_err(|_| SyncConflictError::InvalidRecord)?;
        if self.current_revision.is_some() && self.current_cursor == ChangeCursor::START {
            return Err(SyncConflictError::InvalidRevisionState);
        }
        match self.reason {
            ConflictReason::RevisionMismatch => {
                let (Some(expected), Some(current)) =
                    (self.expected_revision, self.current_revision)
                else {
                    return Err(SyncConflictError::InvalidRevisionState);
                };
                if expected == current || self.current_is_deleted {
                    return Err(SyncConflictError::InvalidRevisionState);
                }
            }
            ConflictReason::RecordAlreadyExists => {
                if self.expected_revision.is_some()
                    || self.current_revision.is_none()
                    || self.current_is_deleted
                {
                    return Err(SyncConflictError::InvalidRevisionState);
                }
            }
            ConflictReason::RecordMissing => {
                if self.expected_revision.is_none()
                    || self.current_revision.is_some()
                    || self.current_is_deleted
                {
                    return Err(SyncConflictError::InvalidRevisionState);
                }
            }
            ConflictReason::RecordDeleted => {
                if self.expected_revision.is_none()
                    || self.current_revision.is_none()
                    || !self.current_is_deleted
                {
                    return Err(SyncConflictError::InvalidRevisionState);
                }
            }
        }
        Ok(())
    }

    pub fn validate_resolution(
        &self,
        resolution: &ConflictResolution,
    ) -> Result<(), SyncConflictError> {
        self.validate()?;
        match resolution {
            ConflictResolution::AcceptCloud => Ok(()),
            ConflictResolution::ReapplyLocal(replacement) => {
                replacement
                    .validate()
                    .map_err(|_| SyncConflictError::InvalidReplacement)?;
                if replacement.operation_id == self.operation_id {
                    return Err(SyncConflictError::ReusedOperationId);
                }
                if replacement.record != self.record {
                    return Err(SyncConflictError::ReplacementRecordMismatch);
                }
                if replacement.expected_revision != self.current_revision {
                    return Err(SyncConflictError::ReplacementRevisionMismatch);
                }
                Ok(())
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum SyncConflictError {
    #[error("conflict or operation identity is invalid")]
    InvalidIdentity,
    #[error("conflict record identity is invalid")]
    InvalidRecord,
    #[error("deleted cloud records must have a revision")]
    DeletedRecordNeedsRevision,
    #[error("conflict reason and revision state are inconsistent")]
    InvalidRevisionState,
    #[error("conflict replacement operation is invalid")]
    InvalidReplacement,
    #[error("conflict resolution must use a new operation ID")]
    ReusedOperationId,
    #[error("conflict replacement targets a different record")]
    ReplacementRecordMismatch,
    #[error("conflict replacement must use the current cloud revision")]
    ReplacementRevisionMismatch,
}

impl From<OperationValidationError> for SyncConflictError {
    fn from(_: OperationValidationError) -> Self {
        Self::InvalidReplacement
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{OperationKind, RecordId, RecordKind, SyncPayload};
    use kinetib_cloud_domain::CloudDeviceId;

    fn conflict() -> SyncConflict {
        SyncConflict {
            id: ConflictId::new(),
            operation_id: OperationId::new(),
            record: RecordKey::new(RecordKind::Transaction, RecordId::new()).unwrap(),
            expected_revision: Some(Revision::new(4).unwrap()),
            current_revision: Some(Revision::new(5).unwrap()),
            current_is_deleted: false,
            current_cursor: ChangeCursor::new(90),
            reason: ConflictReason::RevisionMismatch,
        }
    }

    fn replacement(conflict: &SyncConflict) -> SyncOperation {
        SyncOperation::new(
            OperationId::new(),
            conflict.record,
            CloudDeviceId::new(),
            OperationKind::Update,
            conflict.current_revision,
            100,
            SyncPayload::new(b"{\"reviewed\":true}".to_vec()).unwrap(),
        )
        .unwrap()
    }

    #[test]
    fn explicit_reapply_requires_new_id_same_record_and_current_revision() {
        let conflict = conflict();
        let resolution = ConflictResolution::ReapplyLocal(Box::new(replacement(&conflict)));
        assert!(conflict.validate_resolution(&resolution).is_ok());

        let mut stale = replacement(&conflict);
        stale.expected_revision = conflict.expected_revision;
        assert_eq!(
            conflict.validate_resolution(&ConflictResolution::ReapplyLocal(Box::new(stale))),
            Err(SyncConflictError::ReplacementRevisionMismatch)
        );
    }

    #[test]
    fn conflict_reason_must_match_revision_and_tombstone_state() {
        let mut invalid = conflict();
        invalid.current_is_deleted = true;
        assert_eq!(
            invalid.validate(),
            Err(SyncConflictError::InvalidRevisionState)
        );

        let mut invalid = conflict();
        invalid.reason = ConflictReason::RevisionMismatch;
        invalid.expected_revision = invalid.current_revision;
        assert_eq!(
            invalid.validate(),
            Err(SyncConflictError::InvalidRevisionState)
        );

        let mut missing = conflict();
        missing.reason = ConflictReason::RecordMissing;
        missing.current_revision = None;
        missing.expected_revision = None;
        assert_eq!(
            missing.validate(),
            Err(SyncConflictError::InvalidRevisionState)
        );
    }

    #[test]
    fn accepting_cloud_does_not_need_a_replacement_operation() {
        assert!(conflict()
            .validate_resolution(&ConflictResolution::AcceptCloud)
            .is_ok());
    }
}
