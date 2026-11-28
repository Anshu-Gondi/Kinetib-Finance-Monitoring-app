use std::env;
use std::path::PathBuf;

fn main() {
    println!("cargo:rerun-if-env-changed=KINETIB_SQLX_LOCAL_PREPARE");
    println!("cargo:rerun-if-changed=.sqlx");

    // Explicitly enable online preparation only when refreshing
    // the local SQLite package's own query metadata.
    if env::var("KINETIB_SQLX_LOCAL_PREPARE").as_deref() == Ok("1") {
        println!("cargo:warning=Kinetib local SQLite SQLx metadata preparation mode");
        return;
    }

    // When used as a dependency of a PostgreSQL package, the
    // SQLite queries must consume their own package-local cache.
    let manifest_dir = PathBuf::from(
        env::var_os("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR must be provided by Cargo"),
    );

    let sqlite_cache = manifest_dir.join(".sqlx");

    println!("cargo:rustc-env=SQLX_OFFLINE=true");
    println!(
        "cargo:rustc-env=SQLX_OFFLINE_DIR={}",
        sqlite_cache.display()
    );
}
