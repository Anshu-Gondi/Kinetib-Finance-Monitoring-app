use serde::{de, Deserialize, Deserializer, Serialize, Serializer};
use std::collections::HashSet;
use std::fmt;
use thiserror::Error;
use zeroize::Zeroize;

use kinetib_cloud_domain::CloudDeviceId;
use kinetib_sync_domain::{
    ChangeContent, ChangeCursor, ConflictId, ConflictResolution, OperationId, SyncChange,
    SyncOperation, SyncOperationResult,
};

use crate::limits::{
    MAX_BEARER_TOKEN_BYTES, MAX_CLIENT_BUILD_BYTES, MAX_SYNC_CHANGES_PER_PAGE,
    MAX_SYNC_OPERATIONS_PER_BATCH,
};
use crate::version::CLOUD_PROTOCOL_VERSION;

/// Transient bearer credential. Its Debug output is redacted and its owned
/// allocation is zeroized on drop. Do not clone it or log serialized messages.
pub struct SecretToken(String);

impl SecretToken {
    pub fn new(mut value: String) -> Result<Self, MessageValidationError> {
        let invalid = value.is_empty()
            || value.len() > MAX_BEARER_TOKEN_BYTES
            || !value.is_ascii()
            || value
                .bytes()
                .any(|byte| byte.is_ascii_control() || byte.is_ascii_whitespace());
        if invalid {
            value.zeroize();
            return Err(MessageValidationError::InvalidBearerToken);
        }
        Ok(Self(value))
    }

    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for SecretToken {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("SecretToken([REDACTED])")
    }
}

impl PartialEq for SecretToken {
    fn eq(&self, other: &Self) -> bool {
        self.0 == other.0
    }
}

impl Eq for SecretToken {}

impl Drop for SecretToken {
    fn drop(&mut self) {
        self.0.zeroize();
    }
}

impl Serialize for SecretToken {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.serialize_str(&self.0)
    }
}

impl<'de> Deserialize<'de> for SecretToken {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let value = String::deserialize(deserializer)?;
        Self::new(value).map_err(de::Error::custom)
    }
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "type",
    content = "payload",
    rename_all = "snake_case",
    deny_unknown_fields
)]
pub enum CloudClientMessage {
    /// First message on a connection. Negotiation must complete before auth.
    Hello {
        minimum_protocol_version: u16,
        maximum_protocol_version: u16,
        client_build: Option<String>,
    },
    /// The bearer token is transient and must not be persisted by the gateway.
    Authenticate {
        device_id: CloudDeviceId,
        access_token: SecretToken,
    },
    BeginSync {
        after_cursor: ChangeCursor,
    },
    PushOperations {
        operations: Vec<SyncOperation>,
    },
    PullChanges {
        after_cursor: ChangeCursor,
        limit: u16,
    },
    /// Acknowledge only after all changes through this cursor commit locally.
    AcknowledgeCursor {
        applied_through: ChangeCursor,
    },
    /// Resolve an uncertain transport outcome using the original durable ID.
    GetOperationResult {
        operation_id: OperationId,
    },
    ResolveConflict {
        conflict_id: ConflictId,
        resolution: ConflictResolution,
    },
    Ping {
        nonce: u64,
    },
}

impl CloudClientMessage {
    pub fn validate(&self) -> Result<(), MessageValidationError> {
        match self {
            Self::Hello {
                minimum_protocol_version,
                maximum_protocol_version,
                client_build,
            } => {
                if *minimum_protocol_version == 0
                    || minimum_protocol_version > maximum_protocol_version
                {
                    return Err(MessageValidationError::InvalidVersionRange);
                }
                if client_build.as_ref().is_some_and(|build| {
                    build.is_empty()
                        || build.len() > MAX_CLIENT_BUILD_BYTES
                        || build.chars().any(char::is_control)
                }) {
                    return Err(MessageValidationError::InvalidClientBuild);
                }
                Ok(())
            }
            Self::Authenticate {
                device_id,
                access_token,
            } => {
                if device_id.is_nil() || access_token.0.is_empty() {
                    return Err(MessageValidationError::InvalidAuthentication);
                }
                Ok(())
            }
            Self::BeginSync { .. } | Self::AcknowledgeCursor { .. } | Self::Ping { .. } => Ok(()),
            Self::PushOperations { operations } => {
                if operations.is_empty() || operations.len() > MAX_SYNC_OPERATIONS_PER_BATCH {
                    return Err(MessageValidationError::InvalidOperationBatchSize);
                }
                let mut ids = HashSet::with_capacity(operations.len());
                for operation in operations {
                    operation
                        .validate()
                        .map_err(|_| MessageValidationError::InvalidOperation)?;
                    if !ids.insert(operation.operation_id) {
                        return Err(MessageValidationError::DuplicateOperationId);
                    }
                }
                Ok(())
            }
            Self::PullChanges { limit, .. } => {
                if *limit == 0 || usize::from(*limit) > MAX_SYNC_CHANGES_PER_PAGE {
                    return Err(MessageValidationError::InvalidChangePageSize);
                }
                Ok(())
            }
            Self::GetOperationResult { operation_id } => {
                if operation_id.is_nil() {
                    return Err(MessageValidationError::InvalidOperation);
                }
                Ok(())
            }
            Self::ResolveConflict {
                conflict_id,
                resolution,
            } => {
                if conflict_id.is_nil() {
                    return Err(MessageValidationError::InvalidConflict);
                }
                match resolution {
                    ConflictResolution::AcceptCloud => Ok(()),
                    ConflictResolution::ReapplyLocal(operation) => operation
                        .validate()
                        .map_err(|_| MessageValidationError::InvalidOperation),
                }
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "type",
    content = "payload",
    rename_all = "snake_case",
    deny_unknown_fields
)]
pub enum CloudServerMessage {
    HelloAccepted {
        selected_protocol_version: u16,
        server_time_unix: i64,
    },
    Authenticated {
        device_id: CloudDeviceId,
        access_token_expires_at_unix: i64,
    },
    SyncReady {
        head_cursor: ChangeCursor,
        acknowledged_cursor: ChangeCursor,
    },
    OperationsProcessed {
        results: Vec<SyncOperationResult>,
    },
    Changes {
        after_cursor: ChangeCursor,
        next_cursor: ChangeCursor,
        has_more: bool,
        changes: Vec<SyncChange>,
    },
    CursorAcknowledged {
        cursor: ChangeCursor,
    },
    OperationStatus {
        result: Option<SyncOperationResult>,
    },
    ConflictResolved {
        conflict_id: ConflictId,
        result: Option<SyncOperationResult>,
    },
    Pong {
        nonce: u64,
    },
    Error {
        code: CloudProtocolErrorCode,
        retryable: bool,
    },
}

impl CloudServerMessage {
    pub fn validate(&self) -> Result<(), MessageValidationError> {
        match self {
            Self::HelloAccepted {
                selected_protocol_version,
                server_time_unix,
            } => {
                if *selected_protocol_version != CLOUD_PROTOCOL_VERSION || *server_time_unix < 0 {
                    return Err(MessageValidationError::InvalidServerHello);
                }
                Ok(())
            }
            Self::Authenticated {
                device_id,
                access_token_expires_at_unix,
                ..
            } => {
                if device_id.is_nil() || *access_token_expires_at_unix <= 0 {
                    return Err(MessageValidationError::InvalidAuthentication);
                }
                Ok(())
            }
            Self::SyncReady {
                head_cursor,
                acknowledged_cursor,
            } => {
                if acknowledged_cursor > head_cursor {
                    return Err(MessageValidationError::InvalidCursorState);
                }
                Ok(())
            }
            Self::OperationsProcessed { results } => {
                if results.is_empty() || results.len() > MAX_SYNC_OPERATIONS_PER_BATCH {
                    return Err(MessageValidationError::InvalidOperationBatchSize);
                }
                let mut ids = HashSet::with_capacity(results.len());
                for result in results {
                    result
                        .validate()
                        .map_err(|_| MessageValidationError::InvalidOperationResult)?;
                    if !ids.insert(result.operation_id) {
                        return Err(MessageValidationError::DuplicateOperationId);
                    }
                }
                Ok(())
            }
            Self::Changes {
                after_cursor,
                next_cursor,
                has_more,
                changes,
            } => {
                if changes.len() > MAX_SYNC_CHANGES_PER_PAGE || next_cursor < after_cursor {
                    return Err(MessageValidationError::InvalidChangePage);
                }
                // An empty page cannot advance a checkpoint: only delivered
                // change cursors may be acknowledged by a replica.
                if changes.is_empty() && (*has_more || next_cursor != after_cursor) {
                    return Err(MessageValidationError::InvalidChangePage);
                }
                let mut previous = *after_cursor;
                for change in changes {
                    change
                        .validate()
                        .map_err(|_| MessageValidationError::InvalidChangePage)?;
                    if change.cursor <= previous || change.cursor > *next_cursor {
                        return Err(MessageValidationError::InvalidChangePage);
                    }
                    previous = change.cursor;
                }
                if !changes.is_empty() && previous != *next_cursor {
                    return Err(MessageValidationError::InvalidChangePage);
                }
                Ok(())
            }
            Self::CursorAcknowledged { .. } | Self::Pong { .. } | Self::Error { .. } => Ok(()),
            Self::OperationStatus { result } => {
                if let Some(result) = result {
                    result
                        .validate()
                        .map_err(|_| MessageValidationError::InvalidOperationResult)?;
                }
                Ok(())
            }
            Self::ConflictResolved {
                conflict_id,
                result,
            } => {
                if conflict_id.is_nil() {
                    return Err(MessageValidationError::InvalidConflict);
                }
                if let Some(result) = result {
                    result
                        .validate()
                        .map_err(|_| MessageValidationError::InvalidOperationResult)?;
                }
                Ok(())
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CloudProtocolErrorCode {
    UnsupportedProtocolVersion,
    AuthenticationRequired,
    AuthenticationFailed,
    DeviceRevoked,
    InvalidMessage,
    PayloadTooLarge,
    RateLimited,
    Internal,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum MessageValidationError {
    #[error("cloud protocol version range is invalid")]
    InvalidVersionRange,
    #[error("client build label is invalid")]
    InvalidClientBuild,
    #[error("bearer token is invalid")]
    InvalidBearerToken,
    #[error("authentication message is invalid")]
    InvalidAuthentication,
    #[error("operation batch size is invalid")]
    InvalidOperationBatchSize,
    #[error("operation is invalid")]
    InvalidOperation,
    #[error("operation batch contains a duplicate operation ID")]
    DuplicateOperationId,
    #[error("change page size is invalid")]
    InvalidChangePageSize,
    #[error("conflict is invalid")]
    InvalidConflict,
    #[error("server hello response is invalid")]
    InvalidServerHello,
    #[error("server cursor state is invalid")]
    InvalidCursorState,
    #[error("operation result is invalid")]
    InvalidOperationResult,
    #[error("change page is invalid")]
    InvalidChangePage,
}

#[cfg(test)]
mod tests {
    use super::*;
    use kinetib_cloud_domain::{CloudAccountId, CloudDevice, CloudDeviceClass};
    use kinetib_sync_domain::{
        OperationId, OperationKind, RecordId, RecordKey, RecordKind, Revision, SyncPayload,
    };

    fn operation() -> SyncOperation {
        SyncOperation::new(
            OperationId::new(),
            RecordKey::new(RecordKind::Transaction, RecordId::new()).unwrap(),
            CloudDeviceId::new(),
            OperationKind::Create,
            None,
            100,
            SyncPayload::new(b"{\"minor\":123}".to_vec()).unwrap(),
        )
        .unwrap()
    }

    #[test]
    fn secret_token_debug_is_redacted_and_validation_is_bounded() {
        let token = SecretToken::new("sensitive-bearer-token".into()).unwrap();
        let debug = format!("{token:?}");
        assert!(debug.contains("REDACTED"));
        assert!(!debug.contains("sensitive-bearer-token"));
        assert!(SecretToken::new("bad token".into()).is_err());
        assert!(SecretToken::new("x".repeat(MAX_BEARER_TOKEN_BYTES + 1)).is_err());
    }

    #[test]
    fn authenticated_response_requires_a_real_expiry() {
        let invalid = CloudServerMessage::Authenticated {
            device_id: CloudDeviceId::new(),
            access_token_expires_at_unix: 0,
        };
        assert_eq!(
            invalid.validate(),
            Err(MessageValidationError::InvalidAuthentication)
        );
    }

    #[test]
    fn client_push_requires_bounded_unique_valid_operation_ids() {
        let first = operation();
        let second = operation();
        assert!(CloudClientMessage::PushOperations {
            operations: vec![first.clone(), second]
        }
        .validate()
        .is_ok());
        assert_eq!(
            CloudClientMessage::PushOperations {
                operations: vec![first.clone(), first]
            }
            .validate(),
            Err(MessageValidationError::DuplicateOperationId)
        );
    }

    #[test]
    fn empty_change_page_cannot_advance_the_acknowledgement_cursor() {
        let message = CloudServerMessage::Changes {
            after_cursor: ChangeCursor::new(10),
            next_cursor: ChangeCursor::new(11),
            has_more: false,
            changes: Vec::new(),
        };
        assert_eq!(
            message.validate(),
            Err(MessageValidationError::InvalidChangePage)
        );
    }

    #[test]
    fn change_page_requires_strictly_increasing_cursors() {
        let device = CloudDevice::new(
            CloudDeviceId::new(),
            CloudAccountId::new(42).unwrap(),
            CloudDeviceClass::Laptop,
            "Laptop".into(),
            100,
        )
        .unwrap();
        let change = SyncChange {
            cursor: ChangeCursor::new(5),
            record: RecordKey::new(RecordKind::Transaction, RecordId::new()).unwrap(),
            revision: Revision::INITIAL,
            changed_at_unix: 100,
            origin_device_id: device.id,
            content: ChangeContent::Tombstone,
        };
        let valid = CloudServerMessage::Changes {
            after_cursor: ChangeCursor::new(4),
            next_cursor: ChangeCursor::new(5),
            has_more: false,
            changes: vec![change.clone()],
        };
        assert!(valid.validate().is_ok());
        let invalid = CloudServerMessage::Changes {
            after_cursor: ChangeCursor::new(5),
            next_cursor: ChangeCursor::new(5),
            has_more: false,
            changes: vec![change],
        };
        assert_eq!(
            invalid.validate(),
            Err(MessageValidationError::InvalidChangePage)
        );
    }
}
