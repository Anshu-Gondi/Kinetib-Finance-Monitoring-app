use serde::{Deserialize, Serialize};
use thiserror::Error;

use kinetib_cloud_domain::CloudDeviceId;

use crate::{ChangeCursor, RecordKey, Revision, SyncPayload};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    content = "payload",
    rename_all = "snake_case",
    deny_unknown_fields
)]
pub enum ChangeContent {
    Upsert(SyncPayload),
    Tombstone,
}

/// One ordered server change. Tombstones are first-class changes and must not
/// be physically removed until every eligible device has passed retention.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SyncChange {
    pub cursor: ChangeCursor,
    pub record: RecordKey,
    pub revision: Revision,
    pub changed_at_unix: i64,
    pub origin_device_id: CloudDeviceId,
    pub content: ChangeContent,
}

impl SyncChange {
    pub fn validate(&self) -> Result<(), SyncChangeError> {
        if self.cursor == ChangeCursor::START
            || self.changed_at_unix < 0
            || self.origin_device_id.is_nil()
        {
            return Err(SyncChangeError::InvalidIdentityOrTime);
        }
        self.record
            .validate()
            .map_err(|_| SyncChangeError::InvalidRecord)?;
        if matches!(&self.content, ChangeContent::Upsert(payload) if payload.is_empty()) {
            return Err(SyncChangeError::EmptyUpsertPayload);
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum SyncChangeError {
    #[error("change cursor, device ID, or timestamp is invalid")]
    InvalidIdentityOrTime,
    #[error("change record identity is invalid")]
    InvalidRecord,
    #[error("upsert changes require a payload")]
    EmptyUpsertPayload,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{RecordId, RecordKind};

    #[test]
    fn tombstones_are_valid_and_upserts_require_content() {
        let base = SyncChange {
            cursor: ChangeCursor::new(1),
            record: RecordKey::new(RecordKind::BudgetAllocation, RecordId::new()).unwrap(),
            revision: Revision::INITIAL,
            changed_at_unix: 100,
            origin_device_id: CloudDeviceId::new(),
            content: ChangeContent::Tombstone,
        };
        assert!(base.validate().is_ok());
        let mut empty_upsert = base;
        empty_upsert.content = ChangeContent::Upsert(SyncPayload::empty());
        assert_eq!(
            empty_upsert.validate(),
            Err(SyncChangeError::EmptyUpsertPayload)
        );
    }
}
