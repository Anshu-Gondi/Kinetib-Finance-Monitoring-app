use base64::{engine::general_purpose::STANDARD_NO_PAD, Engine as _};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::fmt;
use thiserror::Error;
use uuid::Uuid;
use zeroize::{Zeroize, Zeroizing};

pub const MAX_SYNC_PAYLOAD_BYTES: usize = 16 * 1024;
const MAX_BASE64_PAYLOAD_BYTES: usize = (MAX_SYNC_PAYLOAD_BYTES * 4 + 2) / 3;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[repr(u8)]
#[serde(rename_all = "snake_case")]
pub enum RecordKind {
    Transaction = 1,
    BudgetAllocation = 2,
    BudgetReminderSchedule = 3,
    BudgetThresholdRule = 4,
    EmiAccount = 5,
    EmiInstallment = 6,
}

impl RecordKind {
    /// Stable wire-independent tag used by the operation fingerprint format.
    /// Never reorder or reuse values; add new record kinds with new tags.
    pub(crate) const fn fingerprint_tag(self) -> u8 {
        self as u8
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct RecordId(Uuid);

impl RecordId {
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

impl Default for RecordId {
    fn default() -> Self {
        Self::new()
    }
}

/// A record's global identity is independent of SQLite and PostgreSQL numeric
/// primary keys. The pair is the synchronization namespace for that entity.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RecordKey {
    pub kind: RecordKind,
    pub id: RecordId,
}

impl RecordKey {
    pub fn new(kind: RecordKind, id: RecordId) -> Result<Self, RecordKeyError> {
        let key = Self { kind, id };
        key.validate()?;
        Ok(key)
    }

    pub fn validate(&self) -> Result<(), RecordKeyError> {
        if self.id.is_nil() {
            return Err(RecordKeyError::NilRecordId);
        }
        Ok(())
    }
}

/// Canonical entity payload bytes. The bytes are transmitted as unpadded
/// Base64 in JSON so payloads remain bounded without JSON byte-array expansion.
/// Callers must preserve the exact bytes when retrying the same operation.
#[derive(Clone, PartialEq, Eq, Default)]
pub struct SyncPayload(Vec<u8>);

impl SyncPayload {
    pub fn new(mut bytes: Vec<u8>) -> Result<Self, SyncPayloadError> {
        if bytes.len() > MAX_SYNC_PAYLOAD_BYTES {
            bytes.zeroize();
            return Err(SyncPayloadError::TooLarge);
        }
        Ok(Self(bytes))
    }

    pub const fn empty() -> Self {
        Self(Vec::new())
    }

    pub fn as_bytes(&self) -> &[u8] {
        &self.0
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl Drop for SyncPayload {
    fn drop(&mut self) {
        self.0.zeroize();
    }
}

impl fmt::Debug for SyncPayload {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("SyncPayload")
            .field("length", &self.0.len())
            .field("contents", &"[REDACTED]")
            .finish()
    }
}

impl Serialize for SyncPayload {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        let encoded = Zeroizing::new(STANDARD_NO_PAD.encode(&self.0));
        serializer.serialize_str(encoded.as_str())
    }
}

impl<'de> Deserialize<'de> for SyncPayload {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let mut encoded = String::deserialize(deserializer)?;
        if encoded.len() > MAX_BASE64_PAYLOAD_BYTES {
            encoded.zeroize();
            return Err(serde::de::Error::custom(
                "synchronization payload is too large",
            ));
        }
        let decoded = STANDARD_NO_PAD.decode(encoded.as_bytes());
        encoded.zeroize();
        let decoded = decoded.map_err(serde::de::Error::custom)?;
        Self::new(decoded).map_err(serde::de::Error::custom)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum RecordKeyError {
    #[error("synchronized record UUID must not be nil")]
    NilRecordId,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum SyncPayloadError {
    #[error("synchronization payload exceeds its byte limit")]
    TooLarge,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn record_kind_has_a_stable_one_byte_representation() {
        assert_eq!(std::mem::size_of::<RecordKind>(), 1);
        assert_eq!(RecordKind::Transaction as u8, 1);
        assert_eq!(RecordKind::BudgetAllocation as u8, 2);
        assert_eq!(RecordKind::BudgetReminderSchedule as u8, 3);
        assert_eq!(RecordKind::BudgetThresholdRule as u8, 4);
        assert_eq!(RecordKind::EmiAccount as u8, 5);
        assert_eq!(RecordKind::EmiInstallment as u8, 6);
    }

    #[test]
    fn payload_round_trip_uses_compact_base64_and_redacts_debug() {
        let payload = SyncPayload::new(br#"{"amount_minor_units":1234}"#.to_vec()).unwrap();
        let encoded = serde_json::to_string(&payload).unwrap();
        assert!(encoded.starts_with('"'));
        assert!(!encoded.contains("amount_minor_units"));
        let decoded: SyncPayload = serde_json::from_str(&encoded).unwrap();
        assert_eq!(decoded, payload);
        assert!(!format!("{payload:?}").contains("amount_minor_units"));
    }

    #[test]
    fn payload_size_is_checked_on_construction_and_deserialization() {
        assert_eq!(
            SyncPayload::new(vec![0; MAX_SYNC_PAYLOAD_BYTES + 1]),
            Err(SyncPayloadError::TooLarge)
        );
        let oversized = STANDARD_NO_PAD.encode(vec![0; MAX_SYNC_PAYLOAD_BYTES + 1]);
        let encoded = serde_json::to_string(&oversized).unwrap();
        assert!(serde_json::from_str::<SyncPayload>(&encoded).is_err());
    }

    #[test]
    fn record_key_rejects_nil_uuid() {
        assert_eq!(
            RecordKey::new(RecordKind::Transaction, RecordId::from_uuid(Uuid::nil())),
            Err(RecordKeyError::NilRecordId)
        );
    }
}
