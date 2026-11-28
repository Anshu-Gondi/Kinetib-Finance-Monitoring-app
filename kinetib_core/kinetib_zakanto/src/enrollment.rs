use crate::error::ZakantoError;
use crate::seal::derive_coded_key;
use crate::seal::{seal_binary_once, verify_key, AlignedKey32};
use crate::signals::{collect_normalized_machine_id, collect_signals};
use std::fs;
use std::path::Path;

pub fn enroll_or_verify_startup(
    state_file: &Path,
    enrolled_key_file: &Path,
    domain_salt: &[u8],
) -> Result<AlignedKey32, ZakantoError> {
    let signals = collect_signals(state_file)?;
    let machine_id = collect_normalized_machine_id();
    let current_key = derive_coded_key(&signals, domain_salt, &machine_id)?;

    if enrolled_key_file.exists() {
        let bytes = fs::read(enrolled_key_file).map_err(|_| ZakantoError::IoError)?;
        if bytes.len() != 32 {
            return Err(ZakantoError::KeyMismatch);
        }
        let mut expected = [0u8; 32];
        expected.copy_from_slice(&bytes);
        verify_key(&expected, &current_key.0)?;
        let _ = seal_binary_once(&current_key);
        Ok(current_key)
    } else {
        if let Some(parent) = enrolled_key_file.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent).map_err(|_| ZakantoError::IoError)?;
            }
        }
        fs::write(enrolled_key_file, current_key.0).map_err(|_| ZakantoError::IoError)?;
        let _ = seal_binary_once(&current_key);
        Ok(current_key)
    }
}
