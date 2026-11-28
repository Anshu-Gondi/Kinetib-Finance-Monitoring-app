use kinetib_cloud_domain::CloudDeviceId;
use kinetib_ipc_protocol::GoogleAuthChallenge;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use thiserror::Error;
use zeroize::{Zeroize, Zeroizing};

const CHALLENGE_TTL: Duration = Duration::from_secs(5 * 60);
const MAX_CHALLENGES: usize = 1_024;
const NONCE_BYTES: usize = 32;

#[derive(Debug, Error, Clone, Copy, PartialEq, Eq)]
pub enum GoogleChallengeError {
    #[error("Google authentication challenge capacity reached")]
    AtCapacity,
    #[error("Google authentication challenge generation failed")]
    Randomness,
    #[error("Google authentication challenge is invalid, expired or already used")]
    InvalidOrExpired,
}

struct ChallengeEntry {
    device_id: CloudDeviceId,
    expires_at: Instant,
    expires_at_unix_seconds: u64,
}

/// Bounded, one-time nonce store. Only SHA-256 nonce fingerprints are held in
/// memory; the nonce itself is returned once to the platform auth adapter.
pub struct GoogleAuthChallengeStore {
    entries: Mutex<HashMap<[u8; 32], ChallengeEntry>>,
}

impl Default for GoogleAuthChallengeStore {
    fn default() -> Self {
        Self {
            entries: Mutex::new(HashMap::new()),
        }
    }
}

impl GoogleAuthChallengeStore {
    pub fn begin(
        &self,
        device_id: CloudDeviceId,
    ) -> Result<GoogleAuthChallenge, GoogleChallengeError> {
        if device_id.is_nil() {
            return Err(GoogleChallengeError::InvalidOrExpired);
        }
        let mut random = [0_u8; NONCE_BYTES];
        if getrandom::getrandom(&mut random).is_err() {
            random.zeroize();
            return Err(GoogleChallengeError::Randomness);
        }
        let nonce = Zeroizing::new(hex_encode(&random));
        random.zeroize();
        let fingerprint = nonce_fingerprint(nonce.as_str());
        let now_unix = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|_| GoogleChallengeError::InvalidOrExpired)?
            .as_secs();
        let expires_at_unix_seconds = now_unix.saturating_add(CHALLENGE_TTL.as_secs());

        let mut entries = self
            .entries
            .lock()
            .map_err(|_| GoogleChallengeError::AtCapacity)?;
        let now = Instant::now();
        // A kernel instance represents one installation/device. A newer
        // challenge supersedes its older outstanding challenge, preventing a
        // local client from filling the bounded nonce map and blocking sign-in.
        entries.retain(|_, entry| entry.expires_at > now && entry.device_id != device_id);
        if entries.len() >= MAX_CHALLENGES {
            return Err(GoogleChallengeError::AtCapacity);
        }
        entries
            .try_reserve(1)
            .map_err(|_| GoogleChallengeError::AtCapacity)?;
        entries.insert(
            fingerprint,
            ChallengeEntry {
                device_id,
                expires_at: now + CHALLENGE_TTL,
                expires_at_unix_seconds,
            },
        );
        Ok(GoogleAuthChallenge {
            device_id,
            nonce: nonce.to_string(),
            expires_at_unix_seconds,
        })
    }

    /// Consume before OIDC verification so even an invalid token cannot replay
    /// a nonce. The caller separately verifies the signed nonce claim.
    pub fn consume(
        &self,
        nonce: &str,
        expected_device_id: CloudDeviceId,
    ) -> Result<u64, GoogleChallengeError> {
        if nonce.len() != 64 || !nonce.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return Err(GoogleChallengeError::InvalidOrExpired);
        }
        let fingerprint = nonce_fingerprint(nonce);
        let mut entries = self
            .entries
            .lock()
            .map_err(|_| GoogleChallengeError::InvalidOrExpired)?;
        let entry = entries
            .remove(&fingerprint)
            .ok_or(GoogleChallengeError::InvalidOrExpired)?;
        if entry.device_id != expected_device_id || entry.expires_at <= Instant::now() {
            return Err(GoogleChallengeError::InvalidOrExpired);
        }
        Ok(entry.expires_at_unix_seconds)
    }
}

fn nonce_fingerprint(nonce: &str) -> [u8; 32] {
    let digest = Sha256::digest(nonce.as_bytes());
    let mut fingerprint = [0_u8; 32];
    fingerprint.copy_from_slice(&digest);
    fingerprint
}

fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut value = String::with_capacity(bytes.len() * 2);
    for byte in bytes.iter().copied() {
        value.push(HEX[(byte >> 4) as usize] as char);
        value.push(HEX[(byte & 0x0f) as usize] as char);
    }
    value
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nonce_is_device_bound_and_one_time() {
        let store = GoogleAuthChallengeStore::default();
        let first_device = CloudDeviceId::new();
        let second_device = CloudDeviceId::new();
        let challenge = store.begin(first_device).unwrap();
        assert_eq!(challenge.nonce.len(), 64);
        assert!(store.consume(&challenge.nonce, second_device).is_err());
        assert!(store.consume(&challenge.nonce, first_device).is_err());
    }

    #[test]
    fn newer_challenge_supersedes_previous_challenge_for_same_device() {
        let store = GoogleAuthChallengeStore::default();
        let device = CloudDeviceId::new();
        let old = store.begin(device).unwrap();
        let current = store.begin(device).unwrap();
        assert!(store.consume(&old.nonce, device).is_err());
        assert!(store.consume(&current.nonce, device).is_ok());
    }

    #[test]
    fn nonce_is_consumed_on_first_attempt_even_when_device_mismatches() {
        let store = GoogleAuthChallengeStore::default();
        let device = CloudDeviceId::new();
        let challenge = store.begin(device).unwrap();
        assert!(store
            .consume(&challenge.nonce, CloudDeviceId::new())
            .is_err());
        assert!(store.consume(&challenge.nonce, device).is_err());
    }
}
