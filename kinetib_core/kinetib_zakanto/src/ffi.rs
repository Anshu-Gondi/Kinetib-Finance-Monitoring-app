use crate::error::{map_status, ZakantoError};

pub mod raw {
    #![allow(non_upper_case_globals)]
    #![allow(non_camel_case_types)]
    #![allow(non_snake_case)]
    #![allow(dead_code)]

    include!(concat!(env!("OUT_DIR"), "/bindings.rs"));
}

pub mod build_seal {
    include!(concat!(env!("OUT_DIR"), "/build_seal.rs"));
}

pub(crate) fn ffi_collect_signals(
    first_run: u64,
    now_secs: u64,
    machine_id_hash64: u64,
    battery_percent: i32,
    battery_charging: u32,
    entropy_seed: u64,
) -> Result<raw::ZakantoSignals, ZakantoError> {
    let mut signals: raw::ZakantoSignals = unsafe { std::mem::zeroed() };
    let code = unsafe {
        raw::zakanto_collect_signals(
            first_run,
            now_secs,
            machine_id_hash64,
            battery_percent,
            battery_charging,
            entropy_seed,
            &mut signals,
        )
    };
    map_status(code)?;
    Ok(signals)
}

pub(crate) fn ffi_derive_key(
    signals: &raw::ZakantoSignals,
    sealed_salt: &[u8],
    machine_id: &[u8],
    out_key: &mut [u8; 32],
) -> Result<(), ZakantoError> {
    let mid_ptr = if machine_id.is_empty() {
        std::ptr::null()
    } else {
        machine_id.as_ptr()
    };
    let code = unsafe {
        raw::zakanto_derive_key(
            signals as *const raw::ZakantoSignals,
            sealed_salt.as_ptr(),
            sealed_salt.len(),
            mid_ptr,
            machine_id.len(),
            out_key.as_mut_ptr(),
            out_key.len(),
        )
    };
    map_status(code)
}

pub(crate) fn ffi_verify_key_ct(
    expected: &[u8; 32],
    actual: &[u8; 32],
) -> Result<(), ZakantoError> {
    let code = unsafe { raw::zakanto_verify_key_ct(expected.as_ptr(), actual.as_ptr(), 32) };
    map_status(code)
}

pub(crate) fn ffi_unmask_word(
    key: &[u8; 32],
    slot_index: u64,
    masked_word: u64,
) -> Result<u64, ZakantoError> {
    let mut out: u64 = 0;
    let code = unsafe {
        raw::zakanto_unmask_word(key.as_ptr(), key.len(), slot_index, masked_word, &mut out)
    };
    map_status(code)?;
    Ok(out)
}
