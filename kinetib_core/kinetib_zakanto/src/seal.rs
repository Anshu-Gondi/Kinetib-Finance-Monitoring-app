use crate::error::ZakantoError;
use crate::ffi::{self, build_seal, ffi_derive_key, ffi_unmask_word, ffi_verify_key_ct};
use std::sync::OnceLock;

#[repr(C, align(64))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AlignedKey32(pub [u8; 32]);

#[repr(C, align(64))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ZakantoSealedKey {
    pub bytes: [u8; 32],
    pub seal_tag: u64,
    pub _pad: [u8; 24],
}

static BINARY_SEAL: OnceLock<ZakantoSealedKey> = OnceLock::new();

pub fn derive_coded_key(
    signals: &ffi::raw::ZakantoSignals,
    domain_salt: &[u8],
    machine_id: &[u8],
) -> Result<AlignedKey32, ZakantoError> {
    if domain_salt.is_empty() {
        return Err(ZakantoError::InvalidArgument);
    }

    let mut sealed_salt = Vec::with_capacity(domain_salt.len() + 8);
    sealed_salt.extend_from_slice(domain_salt);
    sealed_salt.extend_from_slice(&build_seal::ZAKANTO_BUILD_SEAL_BYTES);

    let mut out_key = AlignedKey32([0u8; 32]);
    ffi_derive_key(signals, &sealed_salt, machine_id, &mut out_key.0)?;
    Ok(out_key)
}

pub fn verify_key(expected: &[u8; 32], actual: &[u8; 32]) -> Result<(), ZakantoError> {
    ffi_verify_key_ct(expected, actual)
}

pub fn unmask_word(key: &[u8; 32], slot_index: u64, masked_word: u64) -> Result<u64, ZakantoError> {
    ffi_unmask_word(key, slot_index, masked_word)
}

/// Seals the derived device key into immutable process memory once per binary.
/// Subsequent calls return the already-sealed key without overwriting it.
pub fn seal_binary_once(key: &AlignedKey32) -> &'static ZakantoSealedKey {
    BINARY_SEAL.get_or_init(|| ZakantoSealedKey {
        bytes: key.0,
        seal_tag: build_seal::ZAKANTO_BUILD_SEAL_U64,
        _pad: [0u8; 24],
    })
}

pub fn sealed_key() -> Option<&'static ZakantoSealedKey> {
    BINARY_SEAL.get()
}

pub fn unmask_sealed_word(slot_index: u64, masked_word: u64) -> Result<u64, ZakantoError> {
    let sealed = BINARY_SEAL.get().ok_or(ZakantoError::NotInitialized)?;
    unmask_word(&sealed.bytes, slot_index ^ sealed.seal_tag, masked_word)
}
