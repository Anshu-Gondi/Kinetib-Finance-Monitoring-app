# Kinetib EMI foundation — corrected apply bundle

The previous helper stopped before applying the source patch because the ZIP had already extracted `docs/KINETIB_EMI_ANALYTICS_FOUNDATION.md` and the patch attempted to create the same file. This helper excludes **only that already-extracted documentation hunk**. All Rust and Cargo.lock changes remain checked and applied.

## Apply

Run from the `kinetib_core` workspace directory:

```bash
unzip -o ~/Downloads/kinetib_emi_foundation_bundle_v2.zip -d .
bash ./kinetib_apply_emi_foundation.sh
```

The helper safely adds the `kinetib_finance` path dependencies to `analytics_engine` and `kinetib_app` only when missing. It refuses a conflicting dependency.

## Validate

```bash
bash ./kinetib_validate_emi_foundation.sh
```

The three already-existing files that exceed 999 lines are grandfathered at their observed baseline sizes:

- `kinetib_chatbot/src/core/config.rs` — 1,107
- `analytics_engine/src/analytics_service.rs` — 1,058
- `kinetib_voice/offline_builder/src/kmeans.rs` — 1,165

The checker ensures these exceptions do not grow beyond their baseline. All other Rust files, including new files, must remain at or below 999 lines. This does not require an unrelated historical refactor before EMI persistence work can proceed.

## Prepare the next implementation slice

After applying and validating the foundation, collect the actual manifests and current active source files needed for PostgreSQL + SQLite EMI persistence and budget linkage:

```bash
bash ./kinetib_collect_emi_persistence_context.sh
```

Upload `~/kinetib_emi_persistence_context.tar.gz`.

That archive excludes `.env`, database contents, model weights, SQLite database files, build output and `.git`. It includes the crate manifests, PostgreSQL/SQLite migrations and `.sqlx` metadata, app services, database repositories, sync domain and active Kernel/IPC code.

## Scope boundary

`kinetib_axum` is deliberately excluded. The next implementation is for the active Kernel + IPC + PostgreSQL/SQLite path. No staging migration is applied by this bundle.
