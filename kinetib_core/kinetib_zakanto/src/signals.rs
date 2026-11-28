use crate::error::ZakantoError;
use crate::ffi::{self, ffi_collect_signals};
use std::collections::hash_map::RandomState;
use std::fs;
use std::hash::{BuildHasher, DefaultHasher, Hasher};
use std::path::Path;
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

fn hash_bytes_64(data: &[u8]) -> u64 {
    let mut h = DefaultHasher::new();
    h.write_u64(0x5a61_6b61_6e74_6f31);
    h.write_u64(0x4b69_6e65_7469_6232);
    h.write(data);
    h.finish()
}

pub fn collect_normalized_machine_id() -> Vec<u8> {
    let mut parts: Vec<String> = Vec::new();

    #[cfg(target_os = "linux")]
    {
        for p in [
            "/etc/machine-id",
            "/var/lib/dbus/machine-id",
            "/sys/class/dmi/id/product_uuid",
        ] {
            if let Ok(content) = fs::read_to_string(p) {
                let norm = content.trim().to_ascii_lowercase();
                if !norm.is_empty() && !parts.contains(&norm) {
                    parts.push(norm);
                }
            }
        }
        if let Ok(prop) = Command::new("getprop").arg("ro.build.fingerprint").output() {
            if prop.status.success() {
                let norm = String::from_utf8_lossy(&prop.stdout)
                    .trim()
                    .to_ascii_lowercase();
                if !norm.is_empty() && !parts.contains(&norm) {
                    parts.push(norm);
                }
            }
        }
    }

    #[cfg(target_os = "windows")]
    {
        if let Ok(out) = Command::new("reg")
            .args([
                "query",
                r"HKLM\SOFTWARE\Microsoft\Cryptography",
                "/v",
                "MachineGuid",
            ])
            .output()
        {
            if out.status.success() {
                let norm = String::from_utf8_lossy(&out.stdout)
                    .trim()
                    .to_ascii_lowercase();
                if !norm.is_empty() {
                    parts.push(norm);
                }
            }
        }
    }

    #[cfg(target_os = "macos")]
    {
        if let Ok(out) = Command::new("ioreg")
            .args(["-rd1", "-c", "IOPlatformExpertDevice"])
            .output()
        {
            if out.status.success() {
                let norm = String::from_utf8_lossy(&out.stdout)
                    .trim()
                    .to_ascii_lowercase();
                if !norm.is_empty() {
                    parts.push(norm);
                }
            }
        }
    }

    if parts.is_empty() {
        if let Ok(host) = std::env::var("HOSTNAME").or_else(|_| std::env::var("COMPUTERNAME")) {
            let norm = host.trim().to_ascii_lowercase();
            if !norm.is_empty() {
                parts.push(norm);
            }
        }
    }

    parts.join("|").into_bytes()
}

pub fn collect_machine_id_hash64() -> u64 {
    let mut combined = Vec::with_capacity(256);

    #[cfg(target_os = "linux")]
    {
        for p in [
            "/etc/machine-id",
            "/var/lib/dbus/machine-id",
            "/sys/class/dmi/id/product_uuid",
        ] {
            if let Ok(content) = fs::read_to_string(p) {
                let trimmed = content.trim();
                if !trimmed.is_empty() {
                    combined.extend_from_slice(trimmed.as_bytes());
                    combined.push(b'|');
                }
            }
        }
        if let Ok(prop) = Command::new("getprop").arg("ro.build.fingerprint").output() {
            if prop.status.success() {
                combined.extend_from_slice(String::from_utf8_lossy(&prop.stdout).trim().as_bytes());
            }
        }
    }

    #[cfg(target_os = "windows")]
    {
        if let Ok(out) = Command::new("reg")
            .args([
                "query",
                r"HKLM\SOFTWARE\Microsoft\Cryptography",
                "/v",
                "MachineGuid",
            ])
            .output()
        {
            if out.status.success() {
                combined.extend_from_slice(&out.stdout);
            }
        }
    }

    #[cfg(target_os = "macos")]
    {
        if let Ok(out) = Command::new("ioreg")
            .args(["-rd1", "-c", "IOPlatformExpertDevice"])
            .output()
        {
            if out.status.success() {
                combined.extend_from_slice(&out.stdout);
            }
        }
    }

    if combined.is_empty() {
        if let Ok(host) = std::env::var("HOSTNAME").or_else(|_| std::env::var("COMPUTERNAME")) {
            combined.extend_from_slice(host.as_bytes());
        }
    }

    hash_bytes_64(&combined)
}

fn now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn runtime_entropy_seed() -> u64 {
    let mut hasher = RandomState::new().build_hasher();
    hasher.write_u64(now_unix_secs());
    hasher.finish()
}

fn load_or_init_first_run(state_file: &Path, now_secs: u64) -> Result<u64, ZakantoError> {
    if state_file.exists() {
        let bytes = fs::read(state_file).map_err(|_| ZakantoError::IoError)?;
        if bytes.len() == 8 {
            let mut arr = [0u8; 8];
            arr.copy_from_slice(&bytes);
            return Ok(u64::from_le_bytes(arr));
        }
    }

    if let Some(parent) = state_file.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent).map_err(|_| ZakantoError::IoError)?;
        }
    }
    fs::write(state_file, now_secs.to_le_bytes()).map_err(|_| ZakantoError::IoError)?;
    Ok(now_secs)
}

fn read_battery_info() -> (i32, u32) {
    #[cfg(target_os = "linux")]
    {
        if let Ok(raw_cap) = fs::read_to_string("/sys/class/power_supply/BAT0/capacity") {
            if let Ok(pct) = raw_cap.trim().parse::<i32>() {
                let charging = fs::read_to_string("/sys/class/power_supply/BAT0/status")
                    .map(|s| {
                        let st = s.trim();
                        if st == "Charging" || st == "Full" {
                            1
                        } else {
                            0
                        }
                    })
                    .unwrap_or(0);
                return (pct, charging);
            }
        }
    }

    (-1, 0)
}

pub fn collect_signals(state_file: &Path) -> Result<ffi::raw::ZakantoSignals, ZakantoError> {
    let now_secs = now_unix_secs();
    let first_run = load_or_init_first_run(state_file, now_secs)?;
    let machine_id_hash64 = collect_machine_id_hash64();
    let (battery_percent, battery_charging) = read_battery_info();
    let entropy_seed = runtime_entropy_seed();

    ffi_collect_signals(
        first_run,
        now_secs,
        machine_id_hash64,
        battery_percent,
        battery_charging,
        entropy_seed,
    )
}
