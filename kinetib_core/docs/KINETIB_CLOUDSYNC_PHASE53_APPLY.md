# Kinetib CloudSync Phase 5.3 — apply and validate

This patch is based on the uploaded Phase 5.3 source snapshot. It adds a separate `kinetib_db_sync_local` crate and its own SQLite file/migration chain. It does not enable end-to-end CloudSync or move historical LocalOnly rows.

## Important migration safety

`kinetib_db_local/migrations/0007_quarantine_legacy_cloud_sync.sql` is automatically applied by the existing LocalOnly SQLx migration runner on the next LocalOnly database open. It renames the old Phase 5.1 sync tables to `legacy_cloud_sync_*`, disables the old sync flag, clears legacy leases and blocks old queued operations. It preserves every row; it does not transfer or delete legacy content.

**Before running a build that opens the LocalOnly database, close Kinetib and make a consistent SQLite backup.** Use the exact path configured for `KINETIB_LOCAL_DB_PATH`; do not guess the path.

Example WSL backup (set `KINETIB_LOCAL_DB_PATH` to the actual existing database file first):

```bash
: "${KINETIB_LOCAL_DB_PATH:?Set the exact existing LocalOnly SQLite path}"
BACKUP="${KINETIB_LOCAL_DB_PATH}.phase53-before-0007.sqlite3"
python3 - "$KINETIB_LOCAL_DB_PATH" "$BACKUP" <<'PY'
import sqlite3
import sys
from pathlib import Path

source, backup = map(Path, sys.argv[1:])
if not source.is_file() or source.resolve() == backup.resolve():
    raise SystemExit("Invalid LocalOnly source/backup path")
with sqlite3.connect(f"file:{source}?mode=ro", uri=True) as src:
    with sqlite3.connect(backup) as dst:
        src.backup(dst)
        result = dst.execute("PRAGMA integrity_check").fetchone()[0]
        if result != "ok":
            raise SystemExit(f"Backup integrity check failed: {result}")
print(f"Verified SQLite backup: {backup}")
PY
```

Keep this backup until the migration has been exercised on a copy and the live data is verified. The legacy archive tables remain inside the old LocalOnly database after 0007; fully migrating/deleting those archived bytes requires a later, separate user-authorized workflow.

## Apply patch

From the workspace root:

```bash
git apply --check /path/to/kinetib_phase53_option_a.patch
git apply /path/to/kinetib_phase53_option_a.patch
```

Review `git status --short` before building. Do not apply the patch over unrelated local edits without first reviewing the diff.

## Validate SQLite migration invariants

```bash
python3 scripts/test_kinetib_phase53_sqlite.py
```

The script tests migration 0001–0006 plus the additive LocalOnly 0007 quarantine on a disposable SQLite database, and creates a separate CloudSync database to test default-deny consent, scope checks, audit immutability, queue caps, and foreign keys.

## Rust formatting and tests in WSL

```bash
cargo fmt --all
cargo fmt --all -- --check
git diff --check

SQLX_OFFLINE=true cargo test --locked \
    -p kinetib_db_sync_local \
    -p kinetib_db_local \
    -p kinetib_sync_domain
```

The new CloudSync crate uses runtime `sqlx::query` calls and an embedded migration; it does not add compile-time SQL query macros or require a new `.sqlx` metadata set. `SQLX_OFFLINE=true` keeps existing `kinetib_db_local` macro compilation from querying a stale database schema.

Also verify the dependency boundary:

```bash
if cargo tree -p kinetib_db_sync_local | grep -q 'kinetib_db_local'; then
    echo "ERROR: CloudSync crate must not depend on LocalOnly crate"
    exit 1
fi
```

## Scope and explicit non-claims

- `kinetib_db_local` remains the LocalOnly crate. It does not depend on the new CloudSync crate.
- `kinetib_db_sync_local` is a separate SQLite file and database context; it refuses to open a file containing LocalOnly marker tables.
- The kernel must supply an absolute CloudSync database path inside the platform-private application sandbox and the stable installation UUID. The kernel/application currently do not wire this context into IPC or CRUD dispatch; that is a subsequent integration task.
- Consent UI, remote session revocation, server-side consent enforcement, WebSocket transport, initial snapshot bootstrap, server-side journal filtering/skip markers, and historical LocalOnly import are not implemented by this storage patch.
- The global cursor currently requires contiguous delivered changes. Partial-scope pull must not be enabled against the existing global journal until the server provides safe skip markers or a per-scope cursor model.
- Cloud account deletion with a cancellable 30-day grace period and permanent server-side purge remains a backend release requirement; Phase 5.3 does not implement the worker.
- Database encryption and platform key management are not included. Do not ship financial CloudSync storage until SQLCipher or equivalent encrypted-at-rest protection and OS-backed key storage are designed and integrated.
- The 64 KiB setting bounds SQLite's page cache only, not the total process working set. No microsecond end-to-end or cross-platform performance claim is made until release-mode profiling is completed.
