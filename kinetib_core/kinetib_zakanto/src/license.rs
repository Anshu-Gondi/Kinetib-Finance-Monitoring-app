use crate::enrollment::enroll_or_verify_startup;
use crate::error::ZakantoError;
use crate::seal::{verify_key, AlignedKey32};
use crate::signals::{collect_machine_id_hash64, collect_normalized_machine_id, collect_signals};
use ed25519_dalek::{Signature, VerifyingKey};
use std::fs;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

pub const LICENSE_MAGIC: &[u8; 4] = b"KZLC";
pub const LICENSE_VERSION: u8 = 1;
// Payload layout (39 bytes):
// magic (4) + version (1) + license_id (16) + tier (1) + max_devices (1)
// + issued_unix (8) + expires_unix (8)
pub const PAYLOAD_LEN: usize = 39;
pub const SIGNATURE_LEN: usize = 64;
pub const TOKEN_LEN: usize = PAYLOAD_LEN + SIGNATURE_LEN;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LicensePayload {
    pub version: u8,
    pub license_id: [u8; 16],
    pub tier: u8,
    pub max_devices: u8,
    pub issued_unix: u64,
    pub expires_unix: u64, // 0 = perpetual
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecoveryAction {
    Healthy,
    NeedsRebindWithStoredLicense(LicensePayload),
    RequiresNewLicenseToken,
}

impl LicensePayload {
    pub fn encode(&self) -> [u8; PAYLOAD_LEN] {
        let mut buf = [0u8; PAYLOAD_LEN];
        buf[0..4].copy_from_slice(LICENSE_MAGIC);
        buf[4] = self.version;
        buf[5..21].copy_from_slice(&self.license_id);
        buf[21] = self.tier;
        buf[22] = self.max_devices;
        buf[23..31].copy_from_slice(&self.issued_unix.to_le_bytes());
        buf[31..39].copy_from_slice(&self.expires_unix.to_le_bytes());
        buf
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, ZakantoError> {
        if bytes.len() != PAYLOAD_LEN {
            return Err(ZakantoError::InvalidLicense);
        }
        if &bytes[0..4] != LICENSE_MAGIC || bytes[4] != LICENSE_VERSION {
            return Err(ZakantoError::InvalidLicense);
        }
        let tier = bytes[21];
        let max_devices = bytes[22];
        if max_devices == 0 {
            return Err(ZakantoError::InvalidLicense);
        }

        let mut license_id = [0u8; 16];
        license_id.copy_from_slice(&bytes[5..21]);

        let mut issued_bytes = [0u8; 8];
        issued_bytes.copy_from_slice(&bytes[23..31]);

        let mut expires_bytes = [0u8; 8];
        expires_bytes.copy_from_slice(&bytes[31..39]);

        let issued_unix = u64::from_le_bytes(issued_bytes);
        let expires_unix = u64::from_le_bytes(expires_bytes);

        if expires_unix != 0 && expires_unix < issued_unix {
            return Err(ZakantoError::InvalidLicense);
        }

        Ok(Self {
            version: bytes[4],
            license_id,
            tier,
            max_devices,
            issued_unix,
            expires_unix,
        })
    }

    pub fn is_expired_at(&self, now_unix: u64) -> bool {
        self.expires_unix != 0 && now_unix > self.expires_unix
    }
}

fn current_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Verifies an Ed25519 signature over `payload_bytes` using `public_key_bytes`.
pub fn verify_ed25519_signature(
    payload_bytes: &[u8; PAYLOAD_LEN],
    sig_bytes: &[u8; SIGNATURE_LEN],
    public_key_bytes: &[u8; 32],
) -> Result<(), ZakantoError> {
    let verifying_key =
        VerifyingKey::from_bytes(public_key_bytes).map_err(|_| ZakantoError::InvalidLicense)?;
    let signature = Signature::from_bytes(sig_bytes);
    verifying_key
        .verify_strict(payload_bytes, &signature)
        .map_err(|_| ZakantoError::InvalidSignature)
}

/// Parses and cryptographically verifies a full `signed_token` (`payload || signature`)
/// against `public_key_bytes` and checks optional expiration at `now_unix`.
pub fn verify_signed_license_at(
    signed_token: &[u8],
    public_key_bytes: &[u8; 32],
    now_unix: u64,
) -> Result<LicensePayload, ZakantoError> {
    if signed_token.len() != TOKEN_LEN {
        return Err(ZakantoError::InvalidLicense);
    }

    let mut payload_bytes = [0u8; PAYLOAD_LEN];
    payload_bytes.copy_from_slice(&signed_token[..PAYLOAD_LEN]);

    let mut sig_bytes = [0u8; SIGNATURE_LEN];
    sig_bytes.copy_from_slice(&signed_token[PAYLOAD_LEN..TOKEN_LEN]);

    let payload = LicensePayload::decode(&payload_bytes)?;
    verify_ed25519_signature(&payload_bytes, &sig_bytes, public_key_bytes)?;

    if payload.is_expired_at(now_unix) {
        return Err(ZakantoError::ExpiredLicense);
    }

    Ok(payload)
}

pub fn verify_signed_license(
    signed_token: &[u8],
    public_key_bytes: &[u8; 32],
) -> Result<LicensePayload, ZakantoError> {
    verify_signed_license_at(signed_token, public_key_bytes, current_unix_secs())
}

pub fn build_license_salt(base_salt: &[u8], license_id: &[u8; 16]) -> Vec<u8> {
    let mut salt = Vec::with_capacity(base_salt.len() + 1 + 16);
    salt.extend_from_slice(base_salt);
    salt.push(b':');
    salt.extend_from_slice(license_id);
    salt
}

/// Removes local machine binding files (`first_run.bin`, `coded_key.bin`) without
/// deleting `license.bin`, allowing clean re-binding after hardware drift.
pub fn reset_machine_binding_files(state_file: &Path, key_file: &Path) -> Result<(), ZakantoError> {
    for path in [state_file, key_file] {
        if path.exists() {
            fs::remove_file(path).map_err(|_| ZakantoError::IoError)?;
        }
    }
    Ok(())
}

/// Removes `first_run.bin`, `coded_key.bin`, and `license.bin` when deactivating
/// a machine so the license can be shifted cleanly to another device.
pub fn deactivate_local_machine(
    state_file: &Path,
    key_file: &Path,
    license_file: &Path,
) -> Result<(), ZakantoError> {
    for path in [state_file, key_file, license_file] {
        if path.exists() {
            fs::remove_file(path).map_err(|_| ZakantoError::IoError)?;
        }
    }
    Ok(())
}

/// Activates a signed license token on the current machine or shifts a license onto
/// a new/re-enrolled machine by binding `license_id` into the derived key salt.
pub fn activate_or_shift_license_at(
    state_file: &Path,
    key_file: &Path,
    license_file: &Path,
    signed_token: &[u8],
    public_key_bytes: &[u8; 32],
    base_salt: &[u8],
    now_unix: u64,
) -> Result<(LicensePayload, AlignedKey32), ZakantoError> {
    if base_salt.is_empty() {
        return Err(ZakantoError::InvalidArgument);
    }

    let payload = verify_signed_license_at(signed_token, public_key_bytes, now_unix)?;

    if let Some(parent) = license_file.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent).map_err(|_| ZakantoError::IoError)?;
        }
    }

    // Write verified token atomically via temp file + rename when possible
    let tmp_path = license_file.with_extension("tmp");
    fs::write(&tmp_path, signed_token).map_err(|_| ZakantoError::IoError)?;
    if fs::rename(&tmp_path, license_file).is_err() {
        fs::write(license_file, signed_token).map_err(|_| ZakantoError::IoError)?;
        let _ = fs::remove_file(&tmp_path);
    }

    reset_machine_binding_files(state_file, key_file)?;
    let salt = build_license_salt(base_salt, &payload.license_id);
    let key = enroll_or_verify_startup(state_file, key_file, &salt)?;

    Ok((payload, key))
}

pub fn activate_or_shift_license(
    state_file: &Path,
    key_file: &Path,
    license_file: &Path,
    signed_token: &[u8],
    public_key_bytes: &[u8; 32],
    base_salt: &[u8],
) -> Result<(LicensePayload, AlignedKey32), ZakantoError> {
    activate_or_shift_license_at(
        state_file,
        key_file,
        license_file,
        signed_token,
        public_key_bytes,
        base_salt,
        current_unix_secs(),
    )
}

/// Verifies a stored `license.bin` and runs startup enrollment/verification for the
/// current machine. Returns `RecoveryAction` if `first_run.bin` or `coded_key.bin`
/// was tampered with or hardware shifted (`KeyMismatch`), letting the caller/UI
/// re-bind if `license.bin` is intact and non-expired.
pub fn verify_licensed_startup_at(
    state_file: &Path,
    key_file: &Path,
    license_file: &Path,
    public_key_bytes: &[u8; 32],
    base_salt: &[u8],
    now_unix: u64,
) -> Result<(LicensePayload, AlignedKey32, RecoveryAction), ZakantoError> {
    if base_salt.is_empty() {
        return Err(ZakantoError::InvalidArgument);
    }
    if !license_file.exists() {
        return Err(ZakantoError::InvalidLicense);
    }

    let token_bytes = fs::read(license_file).map_err(|_| ZakantoError::IoError)?;
    let payload = verify_signed_license_at(&token_bytes, public_key_bytes, now_unix)?;
    let salt = build_license_salt(base_salt, &payload.license_id);

    match enroll_or_verify_startup(state_file, key_file, &salt) {
        Ok(key) => Ok((payload, key, RecoveryAction::Healthy)),
        Err(ZakantoError::KeyMismatch) => {
            // Re-verify token at current time to confirm recovery eligibility
            let _ = verify_signed_license_at(&token_bytes, public_key_bytes, now_unix)?;
            Err(ZakantoError::KeyMismatch)
        }
        Err(err) => Err(err),
    }
}

/// Completes recovery after a `KeyMismatch` when `license.bin` is valid:
/// re-enrolls `first_run.bin` and `coded_key.bin` on the current machine.
pub fn recover_binding_from_stored_license_at(
    state_file: &Path,
    key_file: &Path,
    license_file: &Path,
    public_key_bytes: &[u8; 32],
    base_salt: &[u8],
    now_unix: u64,
) -> Result<(LicensePayload, AlignedKey32), ZakantoError> {
    if !license_file.exists() {
        return Err(ZakantoError::InvalidLicense);
    }
    let token_bytes = fs::read(license_file).map_err(|_| ZakantoError::IoError)?;
    activate_or_shift_license_at(
        state_file,
        key_file,
        license_file,
        &token_bytes,
        public_key_bytes,
        base_salt,
        now_unix,
    )
}

/// Audit helper to inspect whether local binding files match expected bytes and
/// whether machine signal collection is non-empty.
pub fn audit_local_binding_integrity(
    state_file: &Path,
    key_file: &Path,
    expected_key: &[u8; 32],
) -> Result<(), ZakantoError> {
    if !state_file.exists() || !key_file.exists() {
        return Err(ZakantoError::IoError);
    }
    let state_bytes = fs::read(state_file).map_err(|_| ZakantoError::IoError)?;
    if state_bytes.len() != 8 {
        return Err(ZakantoError::IoError);
    }
    let key_bytes = fs::read(key_file).map_err(|_| ZakantoError::IoError)?;
    if key_bytes.len() != 32 {
        return Err(ZakantoError::KeyMismatch);
    }
    let mut actual = [0u8; 32];
    actual.copy_from_slice(&key_bytes);
    verify_key(expected_key, &actual)?;

    let _signals = collect_signals(state_file)?;
    let _machine_id = collect_normalized_machine_id();
    let _hash = collect_machine_id_hash64();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ed25519_dalek::{Signer, SigningKey};
    use rand_core::OsRng;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn unique_dir(label: &str) -> std::path::PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        std::env::temp_dir().join(format!("zakanto_lic_{label}_{nanos}"))
    }

    fn issue_test_token(
        signing_key: &SigningKey,
        license_id: [u8; 16],
        issued_unix: u64,
        expires_unix: u64,
    ) -> Vec<u8> {
        let payload = LicensePayload {
            version: LICENSE_VERSION,
            license_id,
            tier: 1,
            max_devices: 2,
            issued_unix,
            expires_unix,
        };
        let encoded = payload.encode();
        let sig = signing_key.sign(&encoded);
        let mut token = Vec::with_capacity(TOKEN_LEN);
        token.extend_from_slice(&encoded);
        token.extend_from_slice(&sig.to_bytes());
        token
    }

    #[test]
    fn license_transfer_and_safe_startup() {
        let dir = unique_dir("transfer_safe");
        let a_state = dir.join("m1/first_run.bin");
        let a_key = dir.join("m1/coded_key.bin");
        let a_lic = dir.join("m1/license.bin");

        let b_state = dir.join("m2/first_run.bin");
        let b_key = dir.join("m2/coded_key.bin");
        let b_lic = dir.join("m2/license.bin");

        let signing_key = SigningKey::generate(&mut OsRng);
        let verifying_key = signing_key.verifying_key().to_bytes();
        let token = issue_test_token(&signing_key, *b"kinetib-lic-0001", 1_700_000_000, 0);

        // Activate on Machine 1
        let (p1, k1) = activate_or_shift_license_at(
            &a_state,
            &a_key,
            &a_lic,
            &token,
            &verifying_key,
            b"kinetib.prod",
            1_750_000_000,
        )
        .unwrap();
        assert_eq!(p1.license_id, *b"kinetib-lic-0001");
        audit_local_binding_integrity(&a_state, &a_key, &k1.0).unwrap();

        // Deactivate Machine 1 and transfer license token to Machine 2
        deactivate_local_machine(&a_state, &a_key, &a_lic).unwrap();
        assert!(!a_state.exists());
        assert!(!a_key.exists());
        assert!(!a_lic.exists());

        let (p2, k2) = activate_or_shift_license_at(
            &b_state,
            &b_key,
            &b_lic,
            &token,
            &verifying_key,
            b"kinetib.prod",
            1_750_000_100,
        )
        .unwrap();
        assert_eq!(p2.license_id, p1.license_id);

        // Subsequent startup on Machine 2 verifies cleanly
        let (_p3, k3, action) = verify_licensed_startup_at(
            &b_state,
            &b_key,
            &b_lic,
            &verifying_key,
            b"kinetib.prod",
            1_750_000_200,
        )
        .unwrap();
        assert_eq!(action, RecoveryAction::Healthy);
        assert_eq!(k2, k3);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn corrupted_license_and_key_recovery_test() {
        struct TempDirGuard(std::path::PathBuf);
        impl Drop for TempDirGuard {
            fn drop(&mut self) {
                let _ = fs::remove_dir_all(&self.0);
            }
        }

        let dir = unique_dir("corrupt_recovery");
        let _guard = TempDirGuard(dir.clone());
        let state = dir.join("first_run.bin");
        let key_file = dir.join("coded_key.bin");
        let lic_file = dir.join("license.bin");

        let signing_key = SigningKey::generate(&mut OsRng);
        let verifying_key = signing_key.verifying_key().to_bytes();
        let token = issue_test_token(&signing_key, *b"kinetib-lic-0002", 1_700_000_000, 0);

        let (_payload, initial_key) = activate_or_shift_license_at(
            &state,
            &key_file,
            &lic_file,
            &token,
            &verifying_key,
            b"kinetib.prod",
            1_750_000_000,
        )
        .unwrap();
        assert_ne!(initial_key.0, [0u8; 32]);

        // 1. Corrupt coded_key.bin -> KeyMismatch, then recover using intact license.bin
        let mut bad_key = fs::read(&key_file).unwrap();
        bad_key[10] ^= 0x80;
        let mut corrupted_raw = [0u8; 32];
        corrupted_raw.copy_from_slice(&bad_key);
        fs::write(&key_file, bad_key).unwrap();

        let err = verify_licensed_startup_at(
            &state,
            &key_file,
            &lic_file,
            &verifying_key,
            b"kinetib.prod",
            1_750_000_050,
        )
        .unwrap_err();
        assert_eq!(err, ZakantoError::KeyMismatch);

        let (_rec_payload, recovered_key) = recover_binding_from_stored_license_at(
            &state,
            &key_file,
            &lic_file,
            &verifying_key,
            b"kinetib.prod",
            1_750_000_060,
        )
        .unwrap();
        assert_ne!(recovered_key.0, corrupted_raw);
        assert_ne!(recovered_key.0, [0u8; 32]);

        let (_verified_payload, verified_key, action) = verify_licensed_startup_at(
            &state,
            &key_file,
            &lic_file,
            &verifying_key,
            b"kinetib.prod",
            1_750_000_070,
        )
        .unwrap();
        assert_eq!(action, RecoveryAction::Healthy);
        assert_eq!(verified_key, recovered_key);

        // 2. Corrupt license.bin signature -> InvalidSignature
        let mut bad_lic = fs::read(&lic_file).unwrap();
        let last = bad_lic.len() - 1;
        bad_lic[last] ^= 0x01;
        fs::write(&lic_file, bad_lic).unwrap();

        let lic_err = verify_licensed_startup_at(
            &state,
            &key_file,
            &lic_file,
            &verifying_key,
            b"kinetib.prod",
            1_750_000_100,
        )
        .unwrap_err();
        assert_eq!(lic_err, ZakantoError::InvalidSignature);

        // 3. Truncated first_run.bin -> IoError
        fs::write(&state, b"short").unwrap();
        let state_err =
            audit_local_binding_integrity(&state, &key_file, &recovered_key.0).unwrap_err();
        assert_eq!(state_err, ZakantoError::IoError);
    }

    #[test]
    fn security_checks_forged_key_wrong_issuer_and_expired_token() {
        let dir = unique_dir("security_checks");
        let state = dir.join("first_run.bin");
        let key_file = dir.join("coded_key.bin");
        let lic_file = dir.join("license.bin");

        let real_signer = SigningKey::generate(&mut OsRng);
        let attacker_signer = SigningKey::generate(&mut OsRng);
        let real_pub = real_signer.verifying_key().to_bytes();

        // Forged signature from an attacker keypair must fail signature verification
        let forged_token =
            issue_test_token(&attacker_signer, *b"kinetib-lic-0003", 1_700_000_000, 0);
        let forge_res = activate_or_shift_license_at(
            &state,
            &key_file,
            &lic_file,
            &forged_token,
            &real_pub,
            b"kinetib.prod",
            1_750_000_000,
        );
        assert_eq!(forge_res, Err(ZakantoError::InvalidSignature));

        // Expired license token must be rejected
        let expired_token = issue_test_token(
            &real_signer,
            *b"kinetib-lic-0004",
            1_700_000_000,
            1_720_000_000,
        );
        let exp_res = activate_or_shift_license_at(
            &state,
            &key_file,
            &lic_file,
            &expired_token,
            &real_pub,
            b"kinetib.prod",
            1_750_000_000,
        );
        assert_eq!(exp_res, Err(ZakantoError::ExpiredLicense));

        // Different license_id must derive a distinct key salt
        let salt_a = build_license_salt(b"kinetib.prod", b"kinetib-lic-000A");
        let salt_b = build_license_salt(b"kinetib.prod", b"kinetib-lic-000B");
        assert_ne!(salt_a, salt_b);

        // Empty salt must be rejected
        let empty_salt_res = activate_or_shift_license_at(
            &state,
            &key_file,
            &lic_file,
            &issue_test_token(&real_signer, *b"kinetib-lic-0005", 1_700_000_000, 0),
            &real_pub,
            b"",
            1_750_000_000,
        );
        assert_eq!(empty_salt_res, Err(ZakantoError::InvalidArgument));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn missing_license_and_malformed_payload_checks() {
        struct TempDirGuard(std::path::PathBuf);
        impl Drop for TempDirGuard {
            fn drop(&mut self) {
                let _ = fs::remove_dir_all(&self.0);
            }
        }

        let dir = unique_dir("malformed_lic");
        let _guard = TempDirGuard(dir.clone());
        let state = dir.join("first_run.bin");
        let key_file = dir.join("coded_key.bin");
        let lic_file = dir.join("license.bin");

        let signing_key = SigningKey::generate(&mut OsRng);
        let verifying_key = signing_key.verifying_key().to_bytes();

        // Missing license.bin returns InvalidLicense on startup and recovery
        let startup_missing = verify_licensed_startup_at(
            &state,
            &key_file,
            &lic_file,
            &verifying_key,
            b"kinetib.prod",
            1_750_000_000,
        );
        assert_eq!(startup_missing, Err(ZakantoError::InvalidLicense));

        let recover_missing = recover_binding_from_stored_license_at(
            &state,
            &key_file,
            &lic_file,
            &verifying_key,
            b"kinetib.prod",
            1_750_000_000,
        );
        assert_eq!(recover_missing, Err(ZakantoError::InvalidLicense));

        // Truncated token fails with InvalidLicense
        let short_token = vec![0u8; TOKEN_LEN - 1];
        let short_res = activate_or_shift_license_at(
            &state,
            &key_file,
            &lic_file,
            &short_token,
            &verifying_key,
            b"kinetib.prod",
            1_750_000_000,
        );
        assert_eq!(short_res, Err(ZakantoError::InvalidLicense));

        // Payload with max_devices == 0 fails decode with InvalidLicense
        let zero_dev_payload = LicensePayload {
            version: LICENSE_VERSION,
            license_id: *b"kinetib-lic-0006",
            tier: 1,
            max_devices: 0,
            issued_unix: 1_700_000_000,
            expires_unix: 0,
        }
        .encode();
        let zero_dev_sig = signing_key.sign(&zero_dev_payload).to_bytes();
        let mut zero_dev_token = Vec::with_capacity(TOKEN_LEN);
        zero_dev_token.extend_from_slice(&zero_dev_payload);
        zero_dev_token.extend_from_slice(&zero_dev_sig);

        let zero_dev_res = activate_or_shift_license_at(
            &state,
            &key_file,
            &lic_file,
            &zero_dev_token,
            &verifying_key,
            b"kinetib.prod",
            1_750_000_000,
        );
        assert_eq!(zero_dev_res, Err(ZakantoError::InvalidLicense));

        // Payload with expires_unix < issued_unix fails decode with InvalidLicense
        let bad_window_payload = LicensePayload {
            version: LICENSE_VERSION,
            license_id: *b"kinetib-lic-0007",
            tier: 1,
            max_devices: 1,
            issued_unix: 1_750_000_500,
            expires_unix: 1_750_000_100,
        }
        .encode();
        let bad_window_sig = signing_key.sign(&bad_window_payload).to_bytes();
        let mut bad_window_token = Vec::with_capacity(TOKEN_LEN);
        bad_window_token.extend_from_slice(&bad_window_payload);
        bad_window_token.extend_from_slice(&bad_window_sig);

        let bad_window_res = activate_or_shift_license_at(
            &state,
            &key_file,
            &lic_file,
            &bad_window_token,
            &verifying_key,
            b"kinetib.prod",
            1_750_000_000,
        );
        assert_eq!(bad_window_res, Err(ZakantoError::InvalidLicense));
    }

    #[test]
    fn audit_integrity_detects_corrupted_key_bytes() {
        struct TempDirGuard(std::path::PathBuf);
        impl Drop for TempDirGuard {
            fn drop(&mut self) {
                let _ = fs::remove_dir_all(&self.0);
            }
        }

        let dir = unique_dir("audit_key_mismatch");
        let _guard = TempDirGuard(dir.clone());
        let state = dir.join("first_run.bin");
        let key_file = dir.join("coded_key.bin");
        let lic_file = dir.join("license.bin");

        let signing_key = SigningKey::generate(&mut OsRng);
        let verifying_key = signing_key.verifying_key().to_bytes();
        let token = issue_test_token(&signing_key, *b"kinetib-lic-0008", 1_700_000_000, 0);

        let (_payload, active_key) = activate_or_shift_license_at(
            &state,
            &key_file,
            &lic_file,
            &token,
            &verifying_key,
            b"kinetib.prod",
            1_750_000_000,
        )
        .unwrap();

        let mut tampered = fs::read(&key_file).unwrap();
        tampered[0] ^= 0xFF;
        fs::write(&key_file, tampered).unwrap();

        let audit_err =
            audit_local_binding_integrity(&state, &key_file, &active_key.0).unwrap_err();
        assert_eq!(audit_err, ZakantoError::KeyMismatch);
    }
}
