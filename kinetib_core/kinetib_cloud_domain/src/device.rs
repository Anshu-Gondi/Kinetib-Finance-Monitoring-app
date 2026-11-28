use serde::{Deserialize, Serialize};
use std::fmt;
use thiserror::Error;
use uuid::Uuid;

use crate::CloudAccountId;

pub const MAX_DEVICE_NAME_BYTES: usize = 128;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct CloudDeviceId(Uuid);

impl CloudDeviceId {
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

impl Default for CloudDeviceId {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CloudDeviceClass {
    Desktop,
    Laptop,
    Tablet,
    Phone,
    Watch,
    Embedded,
    Browser,
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CloudDeviceStatus {
    Active,
    Revoked,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CloudDevice {
    pub id: CloudDeviceId,
    pub account_id: CloudAccountId,
    pub class: CloudDeviceClass,
    pub display_name: String,
    pub created_at_unix: i64,
    pub last_seen_at_unix: i64,
    pub revoked_at_unix: Option<i64>,
}

impl fmt::Debug for CloudDevice {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("CloudDevice")
            .field("id", &self.id)
            .field("account_id", &self.account_id)
            .field("class", &self.class)
            .field("display_name", &"[REDACTED]")
            .field("created_at_unix", &self.created_at_unix)
            .field("last_seen_at_unix", &self.last_seen_at_unix)
            .field("revoked_at_unix", &self.revoked_at_unix)
            .finish()
    }
}

impl CloudDevice {
    pub fn new(
        id: CloudDeviceId,
        account_id: CloudAccountId,
        class: CloudDeviceClass,
        display_name: String,
        created_at_unix: i64,
    ) -> Result<Self, CloudDeviceError> {
        let name = normalize_device_name(&display_name)?;
        if id.is_nil() || created_at_unix < 0 {
            return Err(CloudDeviceError::InvalidIdentityOrTime);
        }
        Ok(Self {
            id,
            account_id,
            class,
            display_name: name,
            created_at_unix,
            last_seen_at_unix: created_at_unix,
            revoked_at_unix: None,
        })
    }

    pub fn status(&self) -> CloudDeviceStatus {
        if self.revoked_at_unix.is_some() {
            CloudDeviceStatus::Revoked
        } else {
            CloudDeviceStatus::Active
        }
    }

    pub fn is_active_at(&self, now_unix: i64) -> bool {
        now_unix >= self.created_at_unix && self.revoked_at_unix.is_none()
    }

    /// Update the server-observed last-seen value monotonically. Client clocks
    /// are not accepted as a source of device activity time.
    pub fn mark_seen(&mut self, server_now_unix: i64) -> Result<(), CloudDeviceError> {
        self.validate()?;
        if server_now_unix < self.created_at_unix {
            return Err(CloudDeviceError::InvalidIdentityOrTime);
        }
        if self.revoked_at_unix.is_some() {
            return Err(CloudDeviceError::DeviceRevoked);
        }
        self.last_seen_at_unix = self.last_seen_at_unix.max(server_now_unix);
        Ok(())
    }

    /// Revocation is one-way. Repeating it is idempotent and does not rewrite
    /// the original audit timestamp.
    pub fn revoke(&mut self, server_now_unix: i64) -> Result<bool, CloudDeviceError> {
        self.validate()?;
        if server_now_unix < self.last_seen_at_unix {
            return Err(CloudDeviceError::InvalidIdentityOrTime);
        }
        if self.revoked_at_unix.is_some() {
            return Ok(false);
        }
        self.revoked_at_unix = Some(server_now_unix);
        Ok(true)
    }

    pub fn validate(&self) -> Result<(), CloudDeviceError> {
        if self.id.is_nil()
            || self.created_at_unix < 0
            || self.last_seen_at_unix < self.created_at_unix
            || self
                .revoked_at_unix
                .is_some_and(|revoked| revoked < self.last_seen_at_unix)
        {
            return Err(CloudDeviceError::InvalidIdentityOrTime);
        }
        let normalized = normalize_device_name(&self.display_name)?;
        if normalized != self.display_name {
            return Err(CloudDeviceError::InvalidDisplayName);
        }
        Ok(())
    }
}

fn normalize_device_name(value: &str) -> Result<String, CloudDeviceError> {
    let name = value.trim();
    if name.is_empty() || name.len() > MAX_DEVICE_NAME_BYTES || name.chars().any(char::is_control) {
        return Err(CloudDeviceError::InvalidDisplayName);
    }
    Ok(name.to_owned())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum CloudDeviceError {
    #[error("device identity or timestamp is invalid")]
    InvalidIdentityOrTime,
    #[error("device display name is invalid")]
    InvalidDisplayName,
    #[error("device has been revoked")]
    DeviceRevoked,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn device() -> CloudDevice {
        CloudDevice::new(
            CloudDeviceId::new(),
            CloudAccountId::new(9).unwrap(),
            CloudDeviceClass::Laptop,
            "  Anshu laptop  ".into(),
            100,
        )
        .unwrap()
    }

    #[test]
    fn device_debug_redacts_user_supplied_display_name() {
        let debug = format!("{:?}", device());
        assert!(debug.contains("REDACTED"));
        assert!(!debug.contains("Anshu laptop"));
    }

    #[test]
    fn trims_and_bounds_device_name() {
        assert_eq!(device().display_name, "Anshu laptop");
        assert!(CloudDevice::new(
            CloudDeviceId::new(),
            CloudAccountId::new(9).unwrap(),
            CloudDeviceClass::Laptop,
            "\n".into(),
            100,
        )
        .is_err());
    }

    #[test]
    fn last_seen_is_server_owned_and_monotonic() {
        let mut device = device();
        device.mark_seen(110).unwrap();
        device.mark_seen(105).unwrap();
        assert_eq!(device.last_seen_at_unix, 110);
    }

    #[test]
    fn revocation_rejects_server_clock_regression_before_last_seen() {
        let mut device = device();
        device.mark_seen(120).unwrap();
        assert_eq!(
            device.revoke(119),
            Err(CloudDeviceError::InvalidIdentityOrTime)
        );
        assert_eq!(device.revoked_at_unix, None);
    }

    #[test]
    fn revocation_is_one_way_and_idempotent() {
        let mut device = device();
        assert!(device.revoke(120).unwrap());
        assert!(!device.revoke(130).unwrap());
        assert_eq!(device.revoked_at_unix, Some(120));
        assert_eq!(device.mark_seen(140), Err(CloudDeviceError::DeviceRevoked));
        assert!(!device.is_active_at(140));
    }
}
