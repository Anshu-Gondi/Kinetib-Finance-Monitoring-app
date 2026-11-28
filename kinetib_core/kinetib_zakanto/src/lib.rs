pub mod enrollment;
pub mod error;
pub mod ffi;
pub mod license;
pub mod seal;
pub mod signals;

pub use enrollment::*;
pub use error::*;
pub use license::*;
pub use seal::*;
pub use signals::*;

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn unique_temp_dir(label: &str) -> std::path::PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        std::env::temp_dir().join(format!("zakanto_{label}_{nanos}"))
    }

    #[test]
    fn enroll_and_verify_roundtrip() {
        let dir = unique_temp_dir("roundtrip");
        let state_file = dir.join("first_run.bin");
        let key_file = dir.join("coded_key.bin");

        let first_key = enroll_or_verify_startup(&state_file, &key_file, b"kinetib.prod").unwrap();
        let second_key = enroll_or_verify_startup(&state_file, &key_file, b"kinetib.prod").unwrap();

        println!("Derived 32-byte key: {first_key:02x?}");
        assert_eq!(first_key.0.len(), 32);
        assert_eq!(first_key, second_key);

        let sealed = seal_binary_once(&first_key);
        let alt_key = AlignedKey32([0x5a; 32]);
        let still_sealed = seal_binary_once(&alt_key);
        assert_eq!(sealed.bytes, still_sealed.bytes);

        let unmasked = unmask_sealed_word(7, 0xdead_beef_cafe_babe).unwrap();
        assert_ne!(unmasked, 0xdead_beef_cafe_babe);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn detects_tampered_enrolled_key() {
        let dir = unique_temp_dir("tamper");
        let state_file = dir.join("first_run.bin");
        let key_file = dir.join("coded_key.bin");

        let _ = enroll_or_verify_startup(&state_file, &key_file, b"kinetib.prod").unwrap();

        let mut tampered = fs::read(&key_file).unwrap();
        tampered[0] ^= 0xFF;
        fs::write(&key_file, tampered).unwrap();

        let err = enroll_or_verify_startup(&state_file, &key_file, b"kinetib.prod").unwrap_err();
        assert_eq!(err, ZakantoError::KeyMismatch);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn rejects_copied_enrollment_on_different_machine() {
        let machine_a_dir = unique_temp_dir("machine_a");
        let machine_b_dir = unique_temp_dir("machine_b");

        let a_state = machine_a_dir.join("first_run.bin");
        let a_key_file = machine_a_dir.join("coded_key.bin");

        // 1. Enroll on "Machine A"
        let key_a = enroll_or_verify_startup(&a_state, &a_key_file, b"kinetib.prod").unwrap();

        // 2. Simulate copying state + key files to "Machine B"
        let b_state = machine_b_dir.join("first_run.bin");
        let b_key_file = machine_b_dir.join("coded_key.bin");
        fs::create_dir_all(&machine_b_dir).unwrap();
        fs::copy(&a_state, &b_state).unwrap();
        fs::copy(&a_key_file, &b_key_file).unwrap();

        // 3. Derive a key as if running on a different machine ID / hardware state
        let mut b_signals = collect_signals(&b_state).unwrap();
        b_signals.machine_id_hash64 ^= 0x0101_0101_0101_0101;
        let b_machine_id = b"different-machine-id-b";
        let key_b = derive_coded_key(&b_signals, b"kinetib.prod", b_machine_id).unwrap();

        // Verification against Machine A's enrolled key must fail
        let enrolled_bytes = fs::read(&b_key_file).unwrap();
        let mut expected_a = [0u8; 32];
        expected_a.copy_from_slice(&enrolled_bytes);
        assert_eq!(
            verify_key(&expected_a, &key_b.0),
            Err(ZakantoError::KeyMismatch)
        );

        // Unmasked runtime word must also differ when using Machine B's key
        let masked_gate: u64 = 0x9f8e_7d6c_5b4a_3928;
        let word_a = unmask_word(&key_a.0, 1, masked_gate).unwrap();
        let word_b = unmask_word(&key_b.0, 1, masked_gate).unwrap();
        assert_ne!(word_a, word_b);

        let _ = fs::remove_dir_all(&machine_a_dir);
        let _ = fs::remove_dir_all(&machine_b_dir);
    }
}

#[cfg(test)]
mod bench_tests {
    use super::*;
    use std::fs;
    use std::thread;
    use std::time::Instant;

    #[test]
    fn heavy_load_ffi_and_multithread_latency() {
        let state_file = std::env::temp_dir().join("zakanto_bench_first_run.bin");
        let base_signals = collect_signals(&state_file).unwrap();
        let machine_id = collect_normalized_machine_id();
        let salt = b"kinetib.prod";

        let iters_per_thread = 10_000usize;
        let threads = 8usize;

        let start = Instant::now();
        thread::scope(|s| {
            for t in 0..threads {
                let sig = base_signals;
                let mid = &machine_id;
                s.spawn(move || {
                    let mut acc = 0u64;
                    for i in 0..iters_per_thread {
                        let key = derive_coded_key(&sig, salt, mid).unwrap();
                        let word = unmask_word(
                            &key.0,
                            (t * iters_per_thread + i) as u64,
                            0x1122_3344_5566_7788,
                        )
                        .unwrap();
                        acc ^= word;
                    }
                    std::hint::black_box(acc);
                });
            }
        });
        let elapsed = start.elapsed();
        let total_ops = (iters_per_thread * threads) as f64;
        let avg_us = (elapsed.as_secs_f64() * 1_000_000.0) / total_ops;

        println!(
            "Rust+FFI heavy load: {} ops across {} threads in {:?} ({:.3} us/op)",
            total_ops as usize, threads, elapsed, avg_us
        );
        assert!(avg_us < 25.0, "exceeded 25us budget: {avg_us:.3} us/op");

        let _ = fs::remove_file(state_file);
    }
}
