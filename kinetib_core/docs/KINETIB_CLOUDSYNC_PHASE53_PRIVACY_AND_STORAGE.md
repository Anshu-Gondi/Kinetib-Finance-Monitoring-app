# Kinetib CloudSync — Phase 5.3 storage and privacy contract

## 1. Physical storage boundary (Option A)

`kinetib_db_local` remains the LocalOnly SQLite database. It owns local identities and local financial records. It does not depend on the CloudSync database crate.

`kinetib_db_sync_local` is a separate Rust crate, database context, SQLite file and migration chain. It has no dependency on `kinetib_db_local`, never attaches its file, and contains no LocalOnly user/transaction/budget tables. Its open routine rejects a database containing LocalOnly marker tables before applying CloudSync migrations. The trusted kernel injects the stable installation UUID.

The CloudSync profile's local financial view (`cloud_sync_local_records`) and its outbound operation (`cloud_sync_outbox`) commit in the same SQLite transaction. Therefore a CloudSync-profile edit is locally durable before the transport worker can send it. The database crate itself performs no network requests.

The kernel must not open/create the CloudSync database for a LocalOnly session. It opens this crate only after the user has explicitly chosen CloudSync and the authenticated account/device context has been established. The stable installation UUID can be supplied by the kernel from `LocalDbContext::installation_device_id()` without this crate depending on or reading the LocalOnly database.

## 2. Existing Phase 5.1 SQLite migration handling

Migration `kinetib_db_local/migrations/0006_cloud_sync_foundation.sql` is retained unchanged for SQLx migration-history compatibility.

Migration `0007_quarantine_legacy_cloud_sync.sql` renames the old CloudSync tables to `legacy_cloud_sync_*`, disables their former `sync_enabled` flags, clears leases and marks queued operations blocked. It does not delete or upload any old rows. This is intentional: data in the old single-file design may have been created by a previous opt-in. It must not be destroyed or silently transferred. A later importer must require a fresh explicit consent and preserve operation IDs/fingerprints; that importer is not part of 5.3.

Fresh LocalOnly databases also run 0006 followed by 0007. Their active schema contains no current CloudSync state, replica, outbox or inbox tables; only quarantined legacy table names remain. **Important transition caveat:** for an already-upgraded installation, the legacy archive tables remain physically inside the old LocalOnly SQLite file until a separate explicit migration/export or user-authorized cleanup is implemented. The active new CloudSync store is physically separate, but this patch does not claim that pre-existing legacy archive bytes have already been moved to another file.

## 3. Explicit consent and data scope

The new CloudSync database starts with no consent rows and no synchronization state rows. Missing consent means disabled. `grant_cloud_sync_consent` is the repository entry point for an affirmative action. The UI must show the exact policy version, account and selected data scope before calling it.

Supported scope bits are:

| Bit | Scope |
|---:|---|
| `1 << 0` | Transactions |
| `1 << 1` | Budgets, reminders and threshold rules |
| `1 << 2` | EMI records (reserved and not grantable until Phase 6) |

Only transaction and budget scopes are grantable in Phase 5.3. EMI rows and the scope bit are reserved for Phase 6; the crate and SQLite constraints reject EMI consent until its domain and repositories exist. Unknown or reserved scope bits are rejected. Enqueue, outbound lease and inbound stage/apply each check the selected scope. Narrowing consent pauses queued operations outside the new scope. Revocation pauses every pending/leased operation. A later consent grant never silently resumes previously paused operations: the UI must show the number of paused in-scope operations and obtain a separate affirmative "send previously queued changes" action, recorded in an append-only authorization audit table with a bounded history query for the privacy UI. Out-of-scope inbox data is not applied. The server pull protocol must also filter/represent skipped out-of-scope journal positions before selective-scope incremental pull can be enabled; that protocol work is later integration, not claimed complete here.

SQLite triggers also reject creation of sync state without an active consent record, reject outbox/inbox inserts outside the selected scope, and reject leasing when consent or scope is absent. A database-level consent transition trigger pauses pending/leased rows when consent is revoked or their scope is removed, even if the consent row was changed outside the repository. A later direct SQL grant does not resume paused rows. Consent insert/update triggers automatically append immutable, local audit events. A separate queue-authorization audit is required before the repository releases paused operations. A bounded history query is available for a future privacy/settings UI. These triggers are defense in depth, not a replacement for kernel authorization or server-side consent enforcement.

The cloud account ID passed into this crate must be derived from the authenticated kernel principal. It must never come from a client-supplied account-ID field. A newly granted consent authorizes only new in-scope mutations; old paused operations remain held until the separate queue-release confirmation.

## 4. Disconnect, revoke and historical LocalOnly data

`revoke_cloud_sync_consent` locally disables transmission and pauses leased/pending operations while preserving queued bytes, local CloudSync-profile records, replica rows and cursors. The CloudSync profile can continue saving local-only edits while consent is revoked or the record kind is outside the selected scope. Such an edit blocks any older queued operation for that same record so stale payload bytes cannot later be released. A later sync attempt must create a fresh operation after an explicit reconciliation decision. The caller must also revoke the corresponding remote device session through the authenticated kernel/server path. This local database method alone does not revoke a remote session.

Disconnecting one device is not account deletion: cloud account data is preserved. LocalOnly data remains in its own SQLite file.

Enabling CloudSync does not automatically copy pre-existing `kinetib_db_local` transactions, budgets, reminders or other data. Historical import is a separate, explicit action and is not implemented in Phase 5.3. There is no `ATTACH`, cross-file copy or background importer in this crate.

## 5. Durable queue, inbox and recovery invariants

- One outbound operation retains its original operation UUID, exact payload bytes and full domain-separated SHA-256 fingerprint across retries.
- Reusing an operation UUID with different immutable content fails.
- The CloudSync-profile local record mutation and outbox insert are one SQLite transaction.
- Only the oldest unresolved operation for a record may be leased.
- Leases are bounded and reclaimable after expiry; a retry receives a new lease token but retains the same operation identity.
- Automatic lease attempts are capped at 32. Exhausted operations become blocked and require explicit recovery/reconciliation; they do not spin forever.
- A blocked/paused earlier operation prevents later operations for the same record from passing it.
- Successful server acknowledgement, local cloud-revision update, compact receipt insertion and outbox deletion are one transaction.
- Inbox staging checks cursor ordering and pending duplicate payload equality.
- Inbox replica application, CloudSync local-view refresh (when no local edit is pending), cursor advancement and inbox deletion are one transaction.
- Cursor acknowledgements cannot exceed the applied cursor.
- Outbound operation payloads in this phase are limited to 6 KiB, matching the existing IPC v5 per-operation budget.
- Inbox stage/apply is bounded to two changes per page/batch, matching the current protocol's pull-page limit.
- The durable outbox is capped at 512 unresolved rows per account/device (approximately 3 MiB of maximum-sized 6 KiB payloads); the inbox is capped at 16 staged changes. Both caps are checked in Rust and enforced by SQLite triggers. A full queue returns backpressure instead of growing indefinitely; the caller must apply/resolve existing work before accepting more.

Bootstrap/snapshot barriers, journal pruning, conflict resolution, server push processing, and app/kernel CRUD wiring remain follow-on work. The storage layer is not a claim that multi-device sync is enabled end-to-end yet.

## 6. Cloud deletion lifecycle — server-side release requirement

Cloud disconnection and cloud account/data deletion are different operations. Disconnect revokes the selected device's remote session and pauses that device's local queue while preserving cloud account data. It is not an account deletion request.

The account deletion lifecycle required by product policy is:

`ACTIVE -> PENDING_DELETION -> PURGING -> PURGED`

A deletion request immediately disables cloud access/writes and revokes all account sessions/devices. Local device data is not deleted by the server-side purge unless the user separately chooses a local-device deletion action. The backend stores a server-generated `requested_at` and `purge_after = requested_at + 2,592,000 seconds` (30 days). The user may cancel only before `purge_after` and before the deletion worker claims the purge. Cancellation restores `ACTIVE` and creates an audit event. At/after the deadline, the server job atomically claims `PURGING` under a row lock; a delayed job does not extend the user's cancellation window. Once `PURGING` begins, the UI must not offer a false restore.

The idempotent purge worker must remove account-owned financial data, feedback, devices/sessions, sync journals, idempotency results, object-store files and other live cloud copies. `PURGED` is terminal. Every state transition and the exact deletion deadline must be visible to the user.

Backup expiry and disaster-recovery snapshots need an explicit retention policy. Deleting live rows does not instantly rewrite historical backups. The product must disclose the backup expiry window and enforce deletion when a backup is restored. Phase 5.3 does not implement this PostgreSQL lifecycle or scheduled worker; it is a release requirement for the account/deletion phase, not a claim that permanent erasure is already available.

## 7. Performance and portability

This crate currently configures WAL, `synchronous=FULL`, one SQLite connection, an 8-command SQLx worker buffer, a 2-row return buffer, a 32-entry prepared-statement cache and a 64 KiB SQLite page-cache target. These are independently bounded components, not a proof of a 64 KiB total memory footprint. The page-cache setting is only one component of memory use; it does **not** prove that the complete Rust process, SQLite WAL buffers, SQLx statement cache, input DTOs and runtime fit in 64 KiB. A measured working-set budget and release-mode benchmark are still required before claiming the ESP32-S3 artificial profile is met.

The artificial ESP32-S3 reference profile is a maximum 64 KiB data cache and a selectable 16- or 32-byte cache block. The current software alignment target is 32 bytes only where a measured contended structure needs it; do not blanket-pad every struct or assume all desktop/mobile CPUs share the same cache-line size. `#[repr(u8)]` is applied to simple hot-path domain enums with explicit discriminants; it controls in-memory representation, not wire/database encoding. Serde wire names and fingerprint tags remain explicit/stable.

Windows/macOS/Linux/Android/iOS callers must supply a database path inside the platform's private application-data sandbox and enforce platform-specific file protection/ACLs. Unix file mode is restricted to `0600`; this alone is not a substitute for Windows ACLs or Apple/Android platform file protection. WAL and shared-memory sidecar files must remain in the same protected directory. **Application-level database encryption is not implemented in Phase 5.3.** Before production, select and integrate SQLCipher or an equivalent encrypted-store design with keys held by the platform secure storage (Keychain/Keystore/Windows credential protection); do not store encryption keys next to the SQLite file. Web browsers do not open this SQLite file directly; they communicate with the shared Rust kernel/server transport layer.

Phase 5.3 is storage-only. It introduces the independent CloudSync crate and storage context, but does not yet wire that context into `KernelState`, IPC dispatch or application CRUD. Kernel/application routing, explicit consent UI, remote session revocation integration, historical import, server deletion worker, WebSocket gateway and platform-specific path protection remain separate integration work. No REST application API is introduced here.
