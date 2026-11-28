# Kinetib Cloud Sync — Phase 5.4: PostgreSQL idempotent operation processing

## Scope

This slice adds a trusted PostgreSQL repository entry point:

```rust
kinetib_db::sync::operations::process_sync_operation(
    pool,
    authenticated_user_id,
    authenticated_device_id,
    &operation,
).await
```

It accepts transaction operations (`Create`, `Update`, `Delete`). Other `RecordKind` values are durably rejected as `unsupported_record_kind` until their implementation phases. There is no new HTTP/REST route, Axum dependency, WebSocket handler, IPC command, or migration in this slice. Transport adapters must authenticate a cloud session and pass the account and device identities derived from that session; request fields are never authorization evidence.

The existing Phase 5.1 PostgreSQL migration already provides the account cursor allocator, idempotency result table, and append-only change journal. This slice uses those tables rather than creating duplicate schema.

## Operation and transaction guarantees

1. Validate the operation shape and require `origin_device_id` to equal the authenticated device.
2. Lock the active `cloud_devices` row `FOR SHARE`; a concurrent revocation update must wait until this operation commits or rolls back.
3. Initialize and lock the per-account `cloud_sync_account_state` row `FOR UPDATE` before the idempotency lookup. This serializes one account's sync writers so allocated cursor order follows commit order; it is an intentional correctness-first throughput trade-off.
4. Look up `(user_id, operation_id)`. If the 32-byte request fingerprint matches, return the exact stored outcome. If it differs, return `idempotency_key_reuse`; do not overwrite the original result.
5. For a supported transaction mutation, apply owner + UUID + expected-revision predicates, let the database revision trigger own update revision increments, allocate a cursor, and append the upsert or tombstone to `cloud_sync_changes`.
6. Store the terminal operation outcome in `cloud_sync_operation_results` in the same PostgreSQL transaction as the mutation and journal write. A rollback therefore removes all of them together.

Financial records are never resolved with last-write-wins. Update is a full-state replacement guarded by `expected_revision`; conflict resolution requires a new operation ID and an explicit client decision. Delete physically removes the current row but writes a durable tombstone at `old_revision + 1` in the same transaction. A tombstoned UUID cannot be recreated.

Terminal validation failures for an otherwise authenticated operation (`invalid_payload`, `unsupported_record_kind`) are durably remembered. Transient infrastructure/authentication failures are returned as errors and are not cached as operation outcomes.

## Transaction payload contract

Create and Update payload bytes must be strict UTF-8 JSON with exactly these fields (unknown fields are rejected):

```json
{
  "name": "Groceries",
  "price": 42.5,
  "description": "Weekly shopping",
  "datetime_unix_seconds": 1800000000,
  "category": "food",
  "is_recurring": false,
  "recurring_frequency": null
}
```

`name` is non-empty after trimming and at most 128 UTF-8 bytes; `description` is at most 512 bytes; `category` is non-empty after trimming and at most 64 bytes; `price` must be finite. `is_recurring` must agree with whether `recurring_frequency` is present. Supported frequency strings are `daily`, `weekly`, and `monthly`. Payload bytes are the exact bytes journaled for upserts, so callers must retain the same bytes when retrying an operation ID.

The transaction repository's existing `price` contract is a finite `f64`; Phase 5.4 deliberately preserves that existing schema instead of silently introducing a money-model migration.

## Fail-closed boundary until Phase 5.5

The pre-existing PostgreSQL CRUD and recurring-worker write paths do not yet append journal entries. Therefore this processor checks that a live row's latest journal revision equals its current database revision before returning a record-specific conflict cursor. If the revision/history pair is inconsistent, it returns `JournalHistoryUnavailable` rather than presenting a stale cursor as current. Similarly, a missing row whose latest journal record is an upsert indicates an unjournaled physical delete and fails closed.

**Do not enable production CloudSync writes for all application paths until Phase 5.5 routes every transaction writer (ordinary CRUD and recurring generation) through the same atomic mutation + cursor + journal contract, and Phase 5.10 completes the device bootstrap barrier.** Phase 5.4 proves and tests the dedicated operation path; it does not claim that legacy writers or initial-device bootstrap are already integrated.

## Compile-time SQL and metadata

All SQL in `kinetib_db/src/sync/**` and `kinetib_db/tests/sync_operations_postgres.rs` uses SQLx compile-time macros (`query!` / `query_scalar!`). There are no runtime `query()`, `query_as()`, or `query_scalar()` calls in the new sync repository. Regenerate `kinetib_db/.sqlx` against the disposable PostgreSQL 17 clone using `scripts/validate_kinetib_phase54.sh`; do not point preparation at staging or production. The script backs up the existing crate metadata before preparation.

## Cross-platform and performance boundary

The repository is transport-agnostic. Native desktop/mobile/tablet clients are expected to reach it through the authenticated kernel IPC path; a browser client uses the secure WebSocket transport because browser runtimes cannot open the native local IPC mechanisms. This phase adds neither transport endpoint. There are no REST application endpoints in this design.

One operation accepts at most the domain's 16 KiB sync payload. The processor creates no unbounded batch and does not clone the payload for journal storage. The 2 MiB workflow cap and 64 KiB hot-path budget still require end-to-end accounting and measurement across kernel, IPC/WSS, TLS, SQLx, and database driver allocations. The account-row serialization is visible in this phase's latency profile and must be benchmarked under multi-device load.

10–20 µs targets apply only to suitable isolated in-memory operations. They are not a valid promise for a remote PostgreSQL commit, TLS handshake, IPC round trip, or WebSocket request. Cache-line alignment and `#[repr(align(N))]` must be introduced only for measured hot structures; blanket padding wastes the very small memory budget on ESP32-class devices. Stable small enums continue to use explicit `#[repr(u8)]` in the shared domain.

## Verification

Run `scripts/validate_kinetib_phase54.sh` from the workspace root. It requires the retained Phase 5.1 disposable PostgreSQL 17 container and the permission-restricted connection file created by `KINETIB_KEEP_TEST_PG=1`. The PostgreSQL integration test creates a synthetic test user and deletes it on success. The validation script refuses any connection except `127.0.0.1:55432/postgres?sslmode=disable`.

## Apply and validate in the workspace

From the workspace root, first preserve the current crate and apply the patch (or unzip the accompanying source overlay):

```bash
cp -a kinetib_db /tmp/kinetib_db_before_phase54
patch --dry-run -p1 < /path/to/kinetib_cloudsync_phase54_postgres_ops.patch
patch -p1 < /path/to/kinetib_cloudsync_phase54_postgres_ops.patch
cargo fmt --all
```

Then run:

```bash
bash scripts/validate_kinetib_phase54.sh
```

The validation script requires the retained local PostgreSQL 17 clone created by the existing Phase 5.1 schema-only validator. If that container and `/tmp/kinetib-phase51-sqlx-${UID}.env` were already cleaned up, recreate them with the existing `scripts/validate_kinetib_phase5_1_postgres.sh` in `KINETIB_KEEP_TEST_PG=1` mode. The script refuses to run SQLx preparation or integration tests against staging or production, backs up `kinetib_db/.sqlx`, and leaves the disposable database running for inspection.

SQLx metadata is deliberately generated on the receiving workspace. Do not copy fabricated metadata or delete existing `.sqlx` entries.
