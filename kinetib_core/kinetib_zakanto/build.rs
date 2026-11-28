use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

fn cargo_target_to_zig_target(target: &str) -> Option<&'static str> {
    match target {
        "x86_64-unknown-linux-gnu" => Some("x86_64-linux-gnu"),
        "aarch64-unknown-linux-gnu" => Some("aarch64-linux-gnu"),
        "x86_64-pc-windows-msvc" => Some("x86_64-windows-msvc"),
        "x86_64-pc-windows-gnu" => Some("x86_64-windows-gnu"),
        "aarch64-pc-windows-msvc" => Some("aarch64-windows-msvc"),
        "x86_64-apple-darwin" => Some("x86_64-macos"),
        "aarch64-apple-darwin" => Some("aarch64-macos"),
        "aarch64-apple-ios" => Some("aarch64-ios"),
        "aarch64-apple-ios-sim" => Some("aarch64-ios-simulator"),
        "aarch64-linux-android" => Some("aarch64-linux-android"),
        "x86_64-linux-android" => Some("x86_64-linux-android"),
        _ => None,
    }
}

fn find_zig_include_dir() -> Option<PathBuf> {
    let fallback = PathBuf::from("/opt/zig/zig-x86_64-linux-0.17.1/lib/include");
    if fallback.is_dir() {
        return Some(fallback);
    }

    let path_var = env::var_os("PATH")?;
    for dir in env::split_paths(&path_var) {
        let zig_bin = dir.join("zig");
        if zig_bin.is_file() {
            let resolved = fs::canonicalize(&zig_bin).unwrap_or(zig_bin);
            if let Some(root) = resolved.parent().and_then(|p| p.parent()) {
                let inc = root.join("lib/include");
                if inc.is_dir() {
                    return Some(inc);
                }
            }
        }
    }
    None
}

fn emit_build_seal(out_dir: &Path, profile: &str, target: &str) {
    println!("cargo:rerun-if-env-changed=ZAKANTO_BUILD_SECRET");

    let extra_secret = env::var("ZAKANTO_BUILD_SECRET").unwrap_or_default();
    let mut seed: u64 = 0x9e37_79b9_7f4a_7c15;

    for &b in profile.as_bytes() {
        seed = seed.rotate_left(7) ^ (b as u64);
        seed = seed.wrapping_mul(0xbf58_476d_1ce4_e5b9);
    }
    for &b in target.as_bytes() {
        seed = seed.rotate_left(11) ^ (b as u64);
        seed = seed.wrapping_mul(0x94d0_49bb_1331_11eb);
    }
    for &b in extra_secret.as_bytes() {
        seed = seed.rotate_left(13) ^ (b as u64);
        seed = seed.wrapping_mul(0xd6e8_feb8_6659_fd93);
    }

    let seal_code = format!(
        "pub const ZAKANTO_BUILD_SEAL_U64: u64 = 0x{seed:016x};\n\
         pub const ZAKANTO_BUILD_SEAL_BYTES: [u8; 8] = {seed:#018x}_u64.to_le_bytes();\n"
    );
    fs::write(out_dir.join("build_seal.rs"), seal_code).expect("failed to write build_seal.rs");
}

fn main() {
    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    let zig_build_file = manifest_dir.join("zig_core/build.zig");
    let header_path = manifest_dir.join("include/zakanto.h");
    let out_dir = PathBuf::from(env::var("OUT_DIR").unwrap());
    let zig_prefix = out_dir.join("zig-install");

    let target = env::var("TARGET").unwrap();
    let profile = env::var("PROFILE").unwrap();
    let optimize = if profile == "release" {
        "ReleaseFast"
    } else {
        "Debug"
    };

    emit_build_seal(&out_dir, &profile, &target);

    // 1. Set current_dir and an isolated --cache-dir for `zig build`.
    let mut cmd = Command::new("zig");
    cmd.current_dir(manifest_dir.join("zig_core"))
        .arg("build")
        .arg("--build-file")
        .arg(&zig_build_file)
        .arg("--prefix")
        .arg(&zig_prefix)
        .arg("--cache-dir")
        .arg(out_dir.join("zig-cache"))
        .arg(format!("-Doptimize={optimize}"));

    if let Some(zig_target) = cargo_target_to_zig_target(&target) {
        cmd.arg(format!("-Dtarget={zig_target}"));
    }

    let status = cmd.status().expect("failed to run `zig build`");
    assert!(status.success(), "`zig build` failed for zakanto_core");

    let lib_dir = zig_prefix.join("lib");

    // 2. Ensure `libzakanto_core.a` exists for `-windows-gnu` static linking.
    if target.ends_with("-windows-gnu") {
        let msvc_style_lib = lib_dir.join("zakanto_core.lib");
        let gnu_style_lib = lib_dir.join("libzakanto_core.a");
        if msvc_style_lib.exists() && !gnu_style_lib.exists() {
            fs::copy(&msvc_style_lib, &gnu_style_lib)
                .expect("failed to copy zakanto_core.lib to libzakanto_core.a");
        }
    }

    for file in [
        "zig_core/build.zig",
        "zig_core/src/lib.zig",
        "zig_core/src/types.zig",
        "zig_core/src/signals.zig",
        "zig_core/src/crypto.zig",
        "include/zakanto.h",
    ] {
        println!(
            "cargo:rerun-if-changed={}",
            manifest_dir.join(file).display()
        );
    }

    println!("cargo:rustc-link-search=native={}", lib_dir.display());
    println!("cargo:rustc-link-lib=static=zakanto_core");

    // 3. Configure target triple and cross-compilation headers for bindgen.
    let clang_target = match target.as_str() {
        "aarch64-linux-android" | "x86_64-linux-android" => format!("{target}24"),
        "aarch64-apple-ios-sim" => "arm64-apple-ios14.0-simulator".to_string(),
        _ => target.clone(),
    };

    let mut bindgen_builder = bindgen::Builder::default()
        .header(header_path.to_str().unwrap())
        .clang_arg(format!("--target={clang_target}"))
        .allowlist_function("zakanto_.*")
        .allowlist_type("Zakanto.*")
        .parse_callbacks(Box::new(bindgen::CargoCallbacks::new()));

    if target.contains("-apple-") {
        if let Some(zig_include) = find_zig_include_dir() {
            bindgen_builder = bindgen_builder
                .clang_arg("-nostdinc")
                .clang_arg(format!("-isystem{}", zig_include.display()));
        }
    }

    let bindings = bindgen_builder
        .generate()
        .expect("failed to generate bindgen bindings for zakanto.h");

    bindings
        .write_to_file(out_dir.join("bindings.rs"))
        .expect("failed to write bindings.rs");
}
