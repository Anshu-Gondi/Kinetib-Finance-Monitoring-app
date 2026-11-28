//! Storage- and transport-independent cloud identity contracts.
//!
//! This crate deliberately contains no database, HTTP, WebSocket, IPC, UI, or
//! cryptographic token-verification implementation. Provider claims entering
//! this domain must already have been verified by a trusted server adapter.

mod device;
mod identity;
mod session;

pub use device::{
    CloudDevice, CloudDeviceClass, CloudDeviceError, CloudDeviceId, CloudDeviceStatus,
    MAX_DEVICE_NAME_BYTES,
};
pub use identity::{
    identity_link_decision, CloudAccountId, CloudAccountIdError, ExternalIdentityProvider,
    IdentityLinkDecision, ProviderIdentity, ProviderIdentityError, ProviderIdentityId,
};
pub use session::{CloudSession, CloudSessionError, CloudSessionId, TokenHash, TokenRotation};
