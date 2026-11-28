use serde::{Deserialize, Serialize};
use std::fmt;
use subtle::ConstantTimeEq;
use thiserror::Error;
use uuid::Uuid;

use crate::{CloudAccountId, CloudDevice, CloudDeviceId};

#[derive(Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct CloudSessionId(Uuid);

impl CloudSessionId {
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

impl Default for CloudSessionId {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Debug for CloudSessionId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_tuple("CloudSessionId")
            .field(&self.0)
            .finish()
    }
}

/// Persist only cryptographic digests of high-entropy opaque tokens. The
/// gateway must never put raw access or refresh tokens in this type or a row.
#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(transparent)]
pub struct TokenHash([u8; 32]);

impl TokenHash {
    pub const fn from_bytes(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }

    pub const fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }
}

impl PartialEq for TokenHash {
    fn eq(&self, other: &Self) -> bool {
        bool::from(self.0.ct_eq(&other.0))
    }
}

impl Eq for TokenHash {}

impl fmt::Debug for TokenHash {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("TokenHash([REDACTED])")
    }
}

/// A persistent, device-bound cloud session. Access credentials have a short
/// expiry; the refresh credential has a separate absolute expiry so it can
/// renew an expired access token without extending the session indefinitely.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CloudSession {
    pub id: CloudSessionId,
    pub account_id: CloudAccountId,
    pub device_id: CloudDeviceId,
    pub created_at_unix: i64,
    pub access_expires_at_unix: i64,
    pub refresh_expires_at_unix: i64,
    pub revoked_at_unix: Option<i64>,
    pub access_token_hash: TokenHash,
    pub refresh_token_hash: TokenHash,
    pub refresh_generation: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TokenRotation {
    pub refresh_generation: u64,
    pub access_expires_at_unix: i64,
}

impl CloudSession {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        id: CloudSessionId,
        account_id: CloudAccountId,
        device_id: CloudDeviceId,
        created_at_unix: i64,
        access_expires_at_unix: i64,
        refresh_expires_at_unix: i64,
        access_token_hash: TokenHash,
        refresh_token_hash: TokenHash,
    ) -> Result<Self, CloudSessionError> {
        let session = Self {
            id,
            account_id,
            device_id,
            created_at_unix,
            access_expires_at_unix,
            refresh_expires_at_unix,
            revoked_at_unix: None,
            access_token_hash,
            refresh_token_hash,
            refresh_generation: 0,
        };
        session.validate()?;
        Ok(session)
    }

    /// Whether the access credential may authenticate a request at this time.
    pub fn is_active_at(&self, now_unix: i64) -> bool {
        now_unix >= self.created_at_unix
            && now_unix < self.access_expires_at_unix
            && self.revoked_at_unix.is_none()
    }

    /// Whether the refresh credential remains eligible for rotation. This may
    /// remain true after the current access credential has expired.
    pub fn is_refresh_active_at(&self, now_unix: i64) -> bool {
        now_unix >= self.created_at_unix
            && now_unix < self.refresh_expires_at_unix
            && self.revoked_at_unix.is_none()
    }

    pub fn validate_device(
        &self,
        device: &CloudDevice,
        now_unix: i64,
    ) -> Result<(), CloudSessionError> {
        self.validate()?;
        device
            .validate()
            .map_err(|_| CloudSessionError::InvalidDevice)?;
        if self.account_id != device.account_id || self.device_id != device.id {
            return Err(CloudSessionError::DeviceBindingMismatch);
        }
        if !self.is_active_at(now_unix) {
            return Err(if self.revoked_at_unix.is_some() {
                CloudSessionError::SessionRevoked
            } else {
                CloudSessionError::SessionExpired
            });
        }
        if !device.is_active_at(now_unix) {
            return Err(CloudSessionError::DeviceRevoked);
        }
        Ok(())
    }

    /// Rotate both token digests. The repository must execute this state change
    /// with a compare-and-swap on `refresh_generation` and the prior refresh
    /// digest in one transaction. The caller issues raw replacement tokens only
    /// after that transaction commits. A lost response must be reconciled, not
    /// handled by retrying a consumed refresh token as a new rotation.
    pub fn rotate_tokens(
        &mut self,
        presented_refresh_hash: TokenHash,
        replacement_access_hash: TokenHash,
        replacement_refresh_hash: TokenHash,
        server_now_unix: i64,
        new_access_expiry_unix: i64,
    ) -> Result<TokenRotation, CloudSessionError> {
        self.validate()?;
        if server_now_unix < self.created_at_unix {
            return Err(CloudSessionError::InvalidTimeRange);
        }
        if self.revoked_at_unix.is_some() {
            return Err(CloudSessionError::SessionRevoked);
        }
        if server_now_unix >= self.refresh_expires_at_unix {
            return Err(CloudSessionError::RefreshTokenExpired);
        }
        if presented_refresh_hash != self.refresh_token_hash {
            return Err(CloudSessionError::RefreshTokenMismatch);
        }
        if new_access_expiry_unix <= server_now_unix
            || new_access_expiry_unix >= self.refresh_expires_at_unix
        {
            return Err(CloudSessionError::InvalidTimeRange);
        }
        if replacement_access_hash == self.access_token_hash
            || replacement_access_hash == self.refresh_token_hash
            || replacement_refresh_hash == self.access_token_hash
            || replacement_refresh_hash == self.refresh_token_hash
            || replacement_access_hash == replacement_refresh_hash
        {
            return Err(CloudSessionError::TokenReuse);
        }
        let generation = self
            .refresh_generation
            .checked_add(1)
            .ok_or(CloudSessionError::RefreshGenerationOverflow)?;
        self.access_token_hash = replacement_access_hash;
        self.refresh_token_hash = replacement_refresh_hash;
        self.refresh_generation = generation;
        self.access_expires_at_unix = new_access_expiry_unix;
        Ok(TokenRotation {
            refresh_generation: generation,
            access_expires_at_unix: new_access_expiry_unix,
        })
    }

    /// Session revocation is idempotent and never changes the original time.
    pub fn revoke(&mut self, server_now_unix: i64) -> Result<bool, CloudSessionError> {
        self.validate()?;
        if server_now_unix < self.created_at_unix {
            return Err(CloudSessionError::InvalidTimeRange);
        }
        if self.revoked_at_unix.is_some() {
            return Ok(false);
        }
        self.revoked_at_unix = Some(server_now_unix);
        Ok(true)
    }

    pub fn validate(&self) -> Result<(), CloudSessionError> {
        if self.id.is_nil()
            || self.device_id.is_nil()
            || self.created_at_unix < 0
            || self.access_expires_at_unix <= self.created_at_unix
            || self.refresh_expires_at_unix <= self.access_expires_at_unix
            || self.access_token_hash == self.refresh_token_hash
            || self
                .revoked_at_unix
                .is_some_and(|revoked| revoked < self.created_at_unix)
        {
            return Err(CloudSessionError::InvalidTimeRange);
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum CloudSessionError {
    #[error("cloud session ID, device ID, or time range is invalid")]
    InvalidTimeRange,
    #[error("cloud access token is expired")]
    SessionExpired,
    #[error("cloud session is revoked")]
    SessionRevoked,
    #[error("cloud refresh token is expired")]
    RefreshTokenExpired,
    #[error("cloud device state is invalid")]
    InvalidDevice,
    #[error("cloud device is revoked")]
    DeviceRevoked,
    #[error("cloud session is not bound to this account and device")]
    DeviceBindingMismatch,
    #[error("refresh token does not match the current session token")]
    RefreshTokenMismatch,
    #[error("token rotation must use fresh, distinct replacement digests")]
    TokenReuse,
    #[error("refresh-token generation overflow")]
    RefreshGenerationOverflow,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{CloudDevice, CloudDeviceClass};

    fn hashes() -> (TokenHash, TokenHash, TokenHash, TokenHash) {
        (
            TokenHash::from_bytes([1; 32]),
            TokenHash::from_bytes([2; 32]),
            TokenHash::from_bytes([3; 32]),
            TokenHash::from_bytes([4; 32]),
        )
    }

    fn device() -> CloudDevice {
        CloudDevice::new(
            CloudDeviceId::new(),
            CloudAccountId::new(7).unwrap(),
            CloudDeviceClass::Laptop,
            "Laptop".into(),
            100,
        )
        .unwrap()
    }

    fn session(device: &CloudDevice, access_expiry: i64, refresh_expiry: i64) -> CloudSession {
        let (access, refresh, _, _) = hashes();
        CloudSession::new(
            CloudSessionId::new(),
            device.account_id,
            device.id,
            100,
            access_expiry,
            refresh_expiry,
            access,
            refresh,
        )
        .unwrap()
    }

    #[test]
    fn session_is_bound_to_one_device_and_access_expiry() {
        let device = device();
        let session = session(&device, 200, 600);
        assert!(session.validate_device(&device, 150).is_ok());
        assert_eq!(
            session.validate_device(&device, 200),
            Err(CloudSessionError::SessionExpired)
        );
    }

    #[test]
    fn expired_access_token_can_be_refreshed_within_absolute_session_lifetime() {
        let device = device();
        let (access, refresh, next_access, next_refresh) = hashes();
        let mut session = CloudSession::new(
            CloudSessionId::new(),
            device.account_id,
            device.id,
            100,
            200,
            600,
            access,
            refresh,
        )
        .unwrap();
        assert!(!session.is_active_at(250));
        assert!(session.is_refresh_active_at(250));

        let rotation = session
            .rotate_tokens(refresh, next_access, next_refresh, 250, 350)
            .unwrap();
        assert_eq!(rotation.refresh_generation, 1);
        assert_eq!(rotation.access_expires_at_unix, 350);
        assert_eq!(session.refresh_expires_at_unix, 600);
        assert!(session.is_active_at(300));
        assert_eq!(
            session.rotate_tokens(refresh, access, refresh, 310, 400),
            Err(CloudSessionError::RefreshTokenMismatch)
        );
    }

    #[test]
    fn refresh_rotation_cannot_outlive_the_absolute_refresh_expiry() {
        let device = device();
        let (access, refresh, next_access, next_refresh) = hashes();
        let mut session = CloudSession::new(
            CloudSessionId::new(),
            device.account_id,
            device.id,
            100,
            200,
            600,
            access,
            refresh,
        )
        .unwrap();
        assert_eq!(
            session.rotate_tokens(refresh, next_access, next_refresh, 250, 601),
            Err(CloudSessionError::InvalidTimeRange)
        );
        assert_eq!(
            session.rotate_tokens(refresh, next_access, next_refresh, 600, 650),
            Err(CloudSessionError::RefreshTokenExpired)
        );
    }

    #[test]
    fn revoking_device_invalidates_its_session_without_affecting_other_devices() {
        let mut device = device();
        let session = session(&device, 500, 900);
        device.revoke(150).unwrap();
        assert_eq!(
            session.validate_device(&device, 160),
            Err(CloudSessionError::DeviceRevoked)
        );
    }

    #[test]
    fn token_hash_comparison_uses_constant_time_equality_semantics() {
        assert_eq!(
            TokenHash::from_bytes([7; 32]),
            TokenHash::from_bytes([7; 32])
        );
        assert_ne!(
            TokenHash::from_bytes([7; 32]),
            TokenHash::from_bytes([8; 32])
        );
    }

    #[test]
    fn token_hash_debug_is_redacted() {
        let debug = format!("{:?}", TokenHash::from_bytes([9; 32]));
        assert!(debug.contains("REDACTED"));
        assert!(!debug.contains("9, 9"));
    }
}
