use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::fmt;
use std::num::NonZeroI64;
use thiserror::Error;
use uuid::Uuid;

/// The existing PostgreSQL `users.id` is BIGINT. Keep that database identity
/// distinct from UUIDs used for devices and synchronized financial records.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct CloudAccountId(NonZeroI64);

impl CloudAccountId {
    pub fn new(value: i64) -> Result<Self, CloudAccountIdError> {
        NonZeroI64::new(value)
            .map(Self)
            .filter(|id| id.0.get() > 0)
            .ok_or(CloudAccountIdError::InvalidAccountId)
    }

    pub const fn get(self) -> i64 {
        self.0.get()
    }
}

impl Serialize for CloudAccountId {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.serialize_i64(self.get())
    }
}

impl<'de> Deserialize<'de> for CloudAccountId {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let value = i64::deserialize(deserializer)?;
        Self::new(value).map_err(serde::de::Error::custom)
    }
}

/// External identity providers supported by the first cloud release.
/// Adding a provider is an explicit domain and database migration decision.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExternalIdentityProvider {
    Google,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ProviderIdentityId(Uuid);

impl ProviderIdentityId {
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

/// Deterministic guard for the unique `(provider, subject)` database key.
/// The caller must still prove ownership of the requested Kinetib account
/// before persisting a new link.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IdentityLinkDecision {
    LinkToRequestedAccount,
    AlreadyLinkedToRequestedAccount,
    RejectOwnedByDifferentAccount,
}

pub fn identity_link_decision(
    existing_owner: Option<CloudAccountId>,
    requested_owner: CloudAccountId,
) -> IdentityLinkDecision {
    match existing_owner {
        None => IdentityLinkDecision::LinkToRequestedAccount,
        Some(owner) if owner == requested_owner => {
            IdentityLinkDecision::AlreadyLinkedToRequestedAccount
        }
        Some(_) => IdentityLinkDecision::RejectOwnedByDifferentAccount,
    }
}

impl Default for ProviderIdentityId {
    fn default() -> Self {
        Self::new()
    }
}

/// A provider identity after server-side signature, issuer, audience,
/// expiration and nonce checks have succeeded. Constructing this value does
/// not itself verify an OIDC token; only the trusted OIDC adapter may do that.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProviderIdentity {
    pub id: ProviderIdentityId,
    pub account_id: CloudAccountId,
    pub provider: ExternalIdentityProvider,
    pub issuer: String,
    pub subject: String,
    pub email: Option<String>,
    pub email_verified: bool,
    pub verified_at_unix: i64,
}

impl fmt::Debug for ProviderIdentity {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ProviderIdentity")
            .field("id", &self.id)
            .field("account_id", &self.account_id)
            .field("provider", &self.provider)
            .field("issuer", &self.issuer)
            .field("subject", &"[REDACTED]")
            .field("email", &self.email.as_ref().map(|_| "[REDACTED]"))
            .field("email_verified", &self.email_verified)
            .field("verified_at_unix", &self.verified_at_unix)
            .finish()
    }
}

impl ProviderIdentity {
    pub fn new_verified(
        account_id: CloudAccountId,
        provider: ExternalIdentityProvider,
        issuer: String,
        subject: String,
        email: Option<String>,
        email_verified: bool,
        verified_at_unix: i64,
    ) -> Result<Self, ProviderIdentityError> {
        let identity = Self {
            id: ProviderIdentityId::new(),
            account_id,
            provider,
            issuer,
            subject,
            email,
            email_verified,
            verified_at_unix,
        };
        identity.validate()?;
        Ok(identity)
    }

    pub fn validate(&self) -> Result<(), ProviderIdentityError> {
        if self.id.is_nil() {
            return Err(ProviderIdentityError::InvalidIdentityId);
        }
        if self.issuer.trim().is_empty()
            || self.issuer.trim() != self.issuer.as_str()
            || self.issuer.len() > 256
            || has_control(&self.issuer)
        {
            return Err(ProviderIdentityError::InvalidIssuer);
        }
        if self.subject.trim().is_empty()
            || self.subject.trim() != self.subject.as_str()
            || self.subject.len() > 255
            || has_control(&self.subject)
        {
            return Err(ProviderIdentityError::InvalidSubject);
        }
        if self.verified_at_unix < 0 {
            return Err(ProviderIdentityError::InvalidVerificationTime);
        }
        match self.email.as_deref() {
            Some(email)
                if email.trim().is_empty()
                    || email.trim() != email
                    || email.len() > 320
                    || has_control(email)
                    || !email.contains('@') =>
            {
                return Err(ProviderIdentityError::InvalidEmail);
            }
            None if self.email_verified => {
                return Err(ProviderIdentityError::InvalidEmail);
            }
            _ => {}
        }
        Ok(())
    }
}

fn has_control(value: &str) -> bool {
    value.chars().any(char::is_control)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum CloudAccountIdError {
    #[error("cloud account ID must be a positive BIGINT")]
    InvalidAccountId,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum ProviderIdentityError {
    #[error("provider identity ID must not be nil")]
    InvalidIdentityId,
    #[error("provider issuer is invalid")]
    InvalidIssuer,
    #[error("provider subject is invalid")]
    InvalidSubject,
    #[error("provider email is invalid")]
    InvalidEmail,
    #[error("provider verification timestamp is invalid")]
    InvalidVerificationTime,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn account_id_preserves_positive_bigint_semantics() {
        assert_eq!(CloudAccountId::new(42).unwrap().get(), 42);
        assert!(CloudAccountId::new(0).is_err());
        assert!(CloudAccountId::new(-1).is_err());
    }

    #[test]
    fn account_id_deserialization_rejects_zero_and_negative_values() {
        assert!(serde_json::from_str::<CloudAccountId>("0").is_err());
        assert!(serde_json::from_str::<CloudAccountId>("-7").is_err());
        assert_eq!(
            serde_json::from_str::<CloudAccountId>("17").unwrap().get(),
            17
        );
    }

    #[test]
    fn provider_identity_requires_verified_claim_shape() {
        let account = CloudAccountId::new(5).unwrap();
        let valid = ProviderIdentity::new_verified(
            account,
            ExternalIdentityProvider::Google,
            "https://accounts.google.com".into(),
            "stable-provider-subject".into(),
            Some("person@example.com".into()),
            true,
            1_800_000_000,
        );
        assert!(valid.is_ok());

        let invalid = ProviderIdentity::new_verified(
            account,
            ExternalIdentityProvider::Google,
            "https://accounts.google.com".into(),
            "".into(),
            None,
            false,
            1_800_000_000,
        );
        assert_eq!(invalid.unwrap_err(), ProviderIdentityError::InvalidSubject);
    }

    #[test]
    fn provider_identity_debug_redacts_external_subject_and_email() {
        let identity = ProviderIdentity::new_verified(
            CloudAccountId::new(5).unwrap(),
            ExternalIdentityProvider::Google,
            "https://accounts.google.com".into(),
            "private-subject-value".into(),
            Some("private@example.com".into()),
            true,
            1,
        )
        .unwrap();
        let debug = format!("{identity:?}");
        assert!(debug.contains("REDACTED"));
        assert!(!debug.contains("private-subject-value"));
        assert!(!debug.contains("private@example.com"));
    }

    #[test]
    fn identity_linking_never_moves_a_provider_subject_between_accounts() {
        let requested = CloudAccountId::new(7).unwrap();
        let other = CloudAccountId::new(8).unwrap();
        assert_eq!(
            identity_link_decision(None, requested),
            IdentityLinkDecision::LinkToRequestedAccount
        );
        assert_eq!(
            identity_link_decision(Some(requested), requested),
            IdentityLinkDecision::AlreadyLinkedToRequestedAccount
        );
        assert_eq!(
            identity_link_decision(Some(other), requested),
            IdentityLinkDecision::RejectOwnedByDifferentAccount
        );
    }

    #[test]
    fn provider_identity_deserialization_is_revalidated_by_consumers() {
        let account = CloudAccountId::new(5).unwrap();
        let mut identity = ProviderIdentity::new_verified(
            account,
            ExternalIdentityProvider::Google,
            "https://accounts.google.com".into(),
            "subject".into(),
            None,
            false,
            1,
        )
        .unwrap();
        identity.subject.clear();
        let encoded = serde_json::to_string(&identity).unwrap();
        let decoded: ProviderIdentity = serde_json::from_str(&encoded).unwrap();
        assert_eq!(
            decoded.validate(),
            Err(ProviderIdentityError::InvalidSubject)
        );
    }
}
