//! Versioned WebSocket cloud protocol, separate from the local IPC protocol.
//!
//! This crate defines bounded wire messages only. It does not open sockets,
//! authenticate users, access PostgreSQL, or select local/cloud storage modes.

mod codec;
mod envelope;
mod limits;
mod message;
mod version;

pub use codec::{
    decode_client_envelope, decode_server_envelope, encode_client_envelope, encode_server_envelope,
    CloudCodecError,
};
pub use envelope::{CloudClientEnvelope, CloudServerEnvelope, EnvelopeValidationError};
pub use limits::*;
pub use message::{
    CloudClientMessage, CloudProtocolErrorCode, CloudServerMessage, MessageValidationError,
    SecretToken,
};
pub use version::{negotiate_protocol_version, ProtocolNegotiationError, CLOUD_PROTOCOL_VERSION};
