#!/usr/bin/env bash
set -Eeuo pipefail

ROOT="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd -P)"
cd "$ROOT"

for tool in cargo docker python3 tar rg; do
    command -v "$tool" >/dev/null 2>&1 || {
        printf 'ERROR: required tool missing: %s\n' "$tool" >&2
        exit 1
    }
done

test -f Cargo.toml
test -f Cargo.lock
test -f kinetib_db/src/sync/operations.rs
test -f kinetib_db/tests/sync_operations_postgres.rs

SQLX_ENV_FILE="/tmp/kinetib-phase51-sqlx-${UID}.env"
if [[ ! -s "$SQLX_ENV_FILE" ]]; then
    cat >&2 <<'MSG'
ERROR: the retained Phase 5.1 disposable PostgreSQL connection file is missing.
Create it first using the existing schema-only validator:

  source <(your existing staging PGHOST/PGPORT/PGUSER/PGDATABASE setup)
  KINETIB_KEEP_TEST_PG=1 KINETIB_TEST_PG_PORT=55432 \
    bash scripts/validate_kinetib_phase5_1_postgres.sh

The validator reads the staging schema only and prepares a LOCAL disposable
PostgreSQL 17 clone; it does not copy staging rows or modify staging.
MSG
    exit 1
fi

# The connection file contains only a local disposable DB URL and its temp paths.
# shellcheck disable=SC1090
source "$SQLX_ENV_FILE"
: "${DATABASE_URL:?Disposable DATABASE_URL is missing}"
: "${KINETIB_PHASE51_CONTAINER:?Disposable container name is missing}"

python3 - <<'PY'
import os
from urllib.parse import urlsplit

u = urlsplit(os.environ["DATABASE_URL"])
if u.scheme not in {"postgres", "postgresql"}:
    raise SystemExit("ERROR: refusing non-PostgreSQL SQLx target")
if u.hostname != "127.0.0.1" or u.port != 55432 or u.path != "/postgres":
    raise SystemExit("ERROR: refusing any database except local disposable PostgreSQL at 127.0.0.1:55432/postgres")
if u.query != "sslmode=disable" or not u.password:
    raise SystemExit("ERROR: disposable database URL has unexpected SSL mode or missing password")
print("PASS: SQLx target is the local disposable PostgreSQL database.")
PY

RUNNING="$(docker inspect -f '{{.State.Running}}' "$KINETIB_PHASE51_CONTAINER" 2>/dev/null || true)"
if [[ "$RUNNING" != "true" ]]; then
    echo "ERROR: retained disposable PostgreSQL container is not running." >&2
    exit 1
fi

printf '\n========== BACK UP EXISTING POSTGRESQL SQLX METADATA ==========\n'
META_BACKUP="/tmp/kinetib-db-sqlx-before-phase54-$(date -u +%Y%m%dT%H%M%SZ).tar.gz"
tar -czf "$META_BACKUP" kinetib_db/.sqlx
chmod 600 "$META_BACKUP"
printf 'Metadata backup: %s\n' "$META_BACKUP"

printf '\n========== PREPARE SQLX METADATA: kinetib_db ==========\n'
(
    cd kinetib_db
    env -u SQLX_OFFLINE -u SQLX_OFFLINE_DIR \
        SQLX_OFFLINE=false \
        DATABASE_URL="$DATABASE_URL" \
        cargo sqlx prepare -- --all-targets --locked
)

test -d kinetib_db/.sqlx
META_COUNT="$(find kinetib_db/.sqlx -maxdepth 1 -type f -name 'query-*.json' | wc -l)"
printf 'kinetib_db SQLx metadata files: %s\n' "$META_COUNT"

printf '\n========== OFFLINE CLOUDSYNC AND DOMAIN REGRESSION SUITE ==========\n'
env -u DATABASE_URL -u SQLX_OFFLINE_DIR \
    SQLX_OFFLINE=true \
    KINETIB_PHASE54_TEST_DATABASE_URL="$DATABASE_URL" \
    cargo test --locked \
        -p kinetib_db \
        -p kinetib_app \
        -p kinetib_db_local \
        -p kinetib_db_sync_local \
        -p kinetib_cloud_domain \
        -p kinetib_cloud_protocol \
        -p kinetib_sync_domain

printf '\n========== VERIFY COMPILE-TIME MACROS ONLY IN PHASE 5.4 ==========\n'
if rg -n 'sqlx::query\s*\(|sqlx::query_scalar\s*\(|sqlx::query_as\s*\(|SqliteRow|try_get\s*\(|sqlx::Row' \
    kinetib_db/src/sync kinetib_db/tests/sync_operations_postgres.rs; then
    echo "FAIL: runtime SQLx query/row API found in Phase 5.4 sources." >&2
    exit 1
fi
echo "PASS: Phase 5.4 SQL uses SQLx compile-time query macros only."

printf '\n========== SOURCE FILE SIZE ==========\n'
python3 - <<'PY'
from pathlib import Path
import sys

roots = [Path("kinetib_db/src/sync"), Path("kinetib_db/tests")]
files = sorted(path for root in roots for path in root.rglob("*.rs"))
failed = False
for path in files:
    lines = len(path.read_text(encoding="utf-8").splitlines())
    print(f"{lines:4} lines  {path}")
    if lines >= 1000:
        failed = True
if failed:
    raise SystemExit("FAIL: a Phase 5.4 Rust source file reaches 1,000 lines")
print("PASS: all Phase 5.4 Rust source files are below 1,000 lines.")
PY

printf '\n========== FORMATTING ==========\n'
cargo fmt --all -- --check

printf '\n========== DIFF VALIDATION ==========\n'
git diff --check

printf '\n========== PHASE 5.4 VALIDATION COMPLETE ==========\n'
printf 'Disposable database retained: %s\n' "$KINETIB_PHASE51_CONTAINER"
printf 'Metadata backup: %s\n' "$META_BACKUP"
printf 'Staging and production databases were not used by this script.\n'
