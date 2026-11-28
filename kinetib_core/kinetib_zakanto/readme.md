# `kinetib_zakanto`

**High-performance, offline-first device fingerprinting, cryptographic key derivation, and runtime integrity gating.**

`kinetib_zakanto` binds application execution and runtime parameters to a target device using a modular **Zig 0.17.1** cryptographic/SIMD core paired with a safe **Rust** OS-abstraction and FFI layer. Designed for low-latency native applications, games, and local-first software, it operates within a strict **< 1 MB memory footprint** and executes hot-path cryptographic operations in **sub-microsecond (< 1 µs) latency**.

---

## Core Architecture

Rather than relying on a single binary `if (is_valid)` check that can be easily patched in a disassembler, `kinetib_zakanto` uses **keyed computation (unmasking)**:

1. **OS & Hardware Signal Collection (Rust + Zig):**
* **OS Identifiers:** Collects and normalizes platform-specific machine identifiers (Linux `/etc/machine-id` & DMI UUID, Windows Registry `MachineGuid`, macOS `IOPlatformUUID`, Android `ro.build.fingerprint`).
* **CPU & SIMD Profiling:** Probes logical thread counts, ISA feature flags (`SSE4.2`, `AVX2`, `AVX-512`, `NEON`, `DOTPROD`, `AES-NI`), and executes an 8-lane `@mulAdd` vector checksum.
* **Install Anchor:** Tracks persistent `first_run_unix_secs` alongside per-run telemetry and entropy seeds.


2. **Blake3 Key Derivation (Zig):**
* Derives a deterministic, 64-byte cache-aligned 256-bit device key (`AlignedKey32`) using domain-separated **Blake3** (`kinetib.zakanto.v3`) over the normalized OS ID, domain salt, SIMD checksum, CPU features, and install timestamp.


3. **Constant-Time Verification & Runtime Unmasking (Zig):**
* Verifies enrolled keys via constant-time bitwise XOR accumulation (`zakanto_verify_key_ct`) to eliminate early-exit timing side channels.
* Exposes `zakanto_unmask_word` to derive key-dependent 64-bit runtime constants/gates—if the binary is cloned to an unauthorized machine, derived runtime values corrupt naturally without requiring brittle branch checks.



---

## Directory Structure

```text
kinetib_zakanto/
├── Cargo.toml
├── build.rs                  # Cross-target Zig build & bindgen C-ABI generator
├── include/
│   └── zakanto.h             # C ABI header for Rust, C, and C++ consumers
├── src/
│   └── lib.rs                # Safe Rust wrapper, OS collectors, & alignment types
└── zig_core/
    ├── build.zig             # Zig 0.17.1 static PIC library build configuration
    └── src/
        ├── lib.zig           # C ABI entrypoints (zakanto_*) & benchmark suite
        ├── types.zig         # C-compatible Status, CpuFeatures, & Signals structs
        ├── signals.zig       # SIMD vector probe, CPU feature flags, & entropy mix
        └── crypto.zig        # Blake3 key derivation, CT verify, & word unmasking

```

---

## Performance & Memory Budget

* **Memory Footprint:** Zero heap allocations on the hot path. Uses 64-byte cache-aligned structures (`AlignedKey32`, `DOMAIN_PAD`) to prevent false sharing across worker threads, staying well below the **1 MB** budget.
* **Measured Latency (`ReleaseFast` / `--release`):**
* **Key Derivation (`deriveKey32`):** ~0.33 µs/op
* **Runtime Unmasking (`unmaskWord`):** ~0.45 µs/op
* **Multi-Threaded Rust + FFI Throughput (8 threads, 80,000 ops):** ~0.29 µs/op (comfortably under the 5–25 µs target ceiling)



---

## Usage (Rust)

### Startup Enrollment & Verification

```rust
use std::path::Path;
use kinetib_zakanto::{enroll_or_verify_startup, unmask_word};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let state_file = Path::new("./data/first_run.bin");
    let key_file = Path::new("./data/coded_key.bin");
    let domain_salt = b"kinetib.prod";

    // Enrolls on first run; verifies in constant time on subsequent runs
    let device_key = enroll_or_verify_startup(state_file, key_file, domain_salt)
        .map_err(|e| format!("Device verification failed: {e:?}"))?;

    // Gate a critical runtime constant using the derived 32-byte key
    let masked_config_magic: u64 = 0x9f8e_7d6c_5b4a_3928;
    let runtime_magic = unmask_word(&device_key.0, 0, masked_config_magic)?;

    println!("Runtime unmasked value: 0x{runtime_magic:016x}");
    Ok(())
}

```

### C / C++ FFI Integration

Link against the static library (`libzakanto_core.a`) and include `include/zakanto.h`:

```c
#include "zakanto.h"

ZakantoSignals signals;
uint8_t derived_key[32];

if (zakanto_collect_signals(first_run, now, -1, 0, seed, &signals) == ZAKANTO_OK) {
    zakanto_derive_key(&signals, salt, salt_len, machine_id, mid_len, derived_key, 32);
}

```

---

## Building & Testing

### Prerequisites

* **Rust** (Cargo & `bindgen` build dependencies)
* **Zig 0.17.1** (`zig` available in `PATH`)

### Run Rust + FFI Integration & Load Tests

```bash
cargo nextest run --release --nocapture

```

### Run Zig Core Unit Benchmarks

```bash
cd zig_core
zig build test -Doptimize=ReleaseFast --summary all

```

---

## Supported Targets

`build.rs` automatically maps Cargo target triples to Zig cross-compilation targets (`-fPIC` enabled):

* **Linux:** `x86_64-unknown-linux-gnu`, `aarch64-unknown-linux-gnu`
* **Windows:** `x86_64-pc-windows-msvc`, `x86_64-pc-windows-gnu`, `aarch64-pc-windows-msvc`
* **macOS & iOS:** `x86_64-apple-darwin`, `aarch64-apple-darwin`, `aarch64-apple-ios`, `aarch64-apple-ios-sim`
* **Android:** `aarch64-linux-android`, `x86_64-linux-android`
