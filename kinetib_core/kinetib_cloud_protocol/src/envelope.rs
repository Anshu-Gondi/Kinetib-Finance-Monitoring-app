use serde::{Deserialize, Serialize};
use thiserror::Error;
use uuid::Uuid;

use crate::message::{CloudClientMessage, CloudServerMessage};
use crate::version::CLOUD_PROTOCOL_VERSION;

/// Client-to-gateway envelope. `message_id` correlates one transport exchange;
/// it is not a durable financial `operation_id`.
#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CloudClientEnvelope {
    pub protocol_version: u16,
    pub message_id: Uuid,
    pub message: CloudClientMessage,
}

impl CloudClientEnvelope {
    pub fn new(message: CloudClientMessage) -> Self {
        Self {
            protocol_version: CLOUD_PROTOCOL_VERSION,
            message_id: Uuid::new_v4(),
            message,
        }
    }

    pub fn validate(&self) -> Result<(), EnvelopeValidationError> {
        if self.protocol_version != crate::CLOUD_PROTOCOL_VERSION || self.message_id.is_nil() {
            return Err(EnvelopeValidationError::InvalidIdentityOrVersion);
        }
        self.message
            .validate()
            .map_err(|_| EnvelopeValidationError::InvalidMessage)
    }
}

/// Gateway-to-client envelope. A response may carry a correlation ID, while
/// unsolicited change notifications leave it empty.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CloudServerEnvelope {
    pub protocol_version: u16,
    pub message_id: Uuid,
    pub correlation_id: Option<Uuid>,
    pub message: CloudServerMessage,
}

impl CloudServerEnvelope {
    pub fn new(message: CloudServerMessage, correlation_id: Option<Uuid>) -> Self {
        Self {
            protocol_version: CLOUD_PROTOCOL_VERSION,
            message_id: Uuid::new_v4(),
            correlation_id,
            message,
        }
    }

    pub fn validate(&self) -> Result<(), EnvelopeValidationError> {
        if self.protocol_version != CLOUD_PROTOCOL_VERSION
            || self.message_id.is_nil()
            || self.correlation_id.is_some_and(|id| id.is_nil())
        {
            return Err(EnvelopeValidationError::InvalidIdentityOrVersion);
        }
        self.message
            .validate()
            .map_err(|_| EnvelopeValidationError::InvalidMessage)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum EnvelopeValidationError {
    #[error("cloud envelope identity or protocol version is invalid")]
    InvalidIdentityOrVersion,
    #[error("cloud envelope message failed validation")]
    InvalidMessage,
}
