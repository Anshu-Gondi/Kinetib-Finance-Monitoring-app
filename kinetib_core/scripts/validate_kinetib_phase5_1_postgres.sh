#!/usr/bin/env bash
set -Eeuo pipefail

SCRIPT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd -P)"
ROOT="$(cd -- "$SCRIPT_DIR/.." && pwd -P)"
PG_MIGRATION="$ROOT/kinetib_db/migrations/20261111000000_cloud_sync_foundation.sql"

if [[ ! -f "$PG_MIGRATION" ]]; then
    echo "ERROR: PostgreSQL migration not found: $PG_MIGRATION" >&2
    echo "Run this script from the Kinetib workspace root." >&2
    exit 1
fi

for tool in docker pg_dump psql; do
    if ! command -v "$tool" >/dev/null 2>&1; then
        echo "ERROR: required tool '$tool' is not installed/in PATH." >&2
        exit 1
    fi
done

: "${PGHOST:?Load the STAGING session-pooler PGHOST first}"
: "${PGPORT:?Load the STAGING session-pooler PGPORT first}"
: "${PGUSER:?Load the STAGING session-pooler PGUSER first}"
: "${PGDATABASE:?Load the STAGING PGDATABASE first}"
if [[ -z "${PGPASSWORD:-}" ]]; then
    read -rsp "Enter rotated STAGING PostgreSQL password: " PGPASSWORD
    printf '\n'
    export PGPASSWORD
fi
export PGSSLMODE=require
export PGCONNECT_TIMEOUT=15

EXPECTED_HOST="aws-1-eu-central-1.pooler.supabase.com"
if [[ "$PGHOST" != "$EXPECTED_HOST" ]]; then
    echo "ERROR: Refusing unexpected PGHOST '$PGHOST'. Expected staging pooler '$EXPECTED_HOST'." >&2
    exit 1
fi

SERVER_VERSION_NUM="$(psql -X -A -t -v ON_ERROR_STOP=1 -c 'SHOW server_version_num')"
SERVER_MAJOR="$((SERVER_VERSION_NUM / 10000))"
if [[ "$SERVER_MAJOR" -ne 17 ]]; then
    echo "ERROR: Expected staging PostgreSQL major version 17; got $SERVER_MAJOR." >&2
    exit 1
fi

DUMP_MAJOR="$(pg_dump --version | sed -E 's/.* ([0-9]+)\..*/\1/')"
if [[ "$DUMP_MAJOR" -lt 17 ]]; then
    echo "ERROR: pg_dump major version $DUMP_MAJOR cannot dump PostgreSQL 17. Use PostgreSQL 17 client tools." >&2
    exit 1
fi

PORT="${KINETIB_TEST_PG_PORT:-55432}"
CONTAINER="kinetib-pg17-phase51-$$"
TMP_DIR="$(mktemp -d -t kinetib-phase51-pg.XXXXXX)"
DUMP_FILE="$TMP_DIR/staging-public-schema.sql"
LOCAL_PASSWORD="$(od -An -N24 -tx1 /dev/urandom | tr -d ' \n')"

KEEP_TEST_PG="${KINETIB_KEEP_TEST_PG:-0}"
VALIDATION_PASSED=0
SQLX_ENV_FILE="/tmp/kinetib-phase51-sqlx-${UID}.env"

cleanup() {
    if [[ "$KEEP_TEST_PG" == "1" && "$VALIDATION_PASSED" == "1" ]]; then
        local test_database_url="postgresql://postgres:${LOCAL_PASSWORD}@127.0.0.1:${PORT}/postgres?sslmode=disable"

        umask 077

        printf 'export DATABASE_URL=%q\n' "$test_database_url" > "$SQLX_ENV_FILE"
        printf 'export KINETIB_PHASE51_CONTAINER=%q\n' "$CONTAINER" >> "$SQLX_ENV_FILE"
        printf 'export KINETIB_PHASE51_TMP_DIR=%q\n' "$TMP_DIR" >> "$SQLX_ENV_FILE"

        chmod 600 "$SQLX_ENV_FILE"

        printf '\n========== DISPOSABLE DATABASE RETAINED FOR SQLX PREPARATION ==========\n'
        printf 'Container: %s\n' "$CONTAINER"
        printf 'Connection env file: %s\n' "$SQLX_ENV_FILE"
        printf 'Host port: %s\n' "$PORT"
        printf 'Temporary schema dump: %s\n' "$TMP_DIR"
        printf 'Staging database was not modified.\n'
    else
        docker rm -f "$CONTAINER" >/dev/null 2>&1 || true
        rm -rf "$TMP_DIR"
    fi
}
trap cleanup EXIT

printf '\n========== PHASE 5.1 POSTGRESQL VALIDATION ==========\n'
printf 'Staging target verified: %s:%s / %s\n' "$PGHOST" "$PGPORT" "$PGDATABASE"
printf 'Staging PostgreSQL major: %s\n' "$SERVER_MAJOR"
printf 'Dump mode: schema-only (NO STAGING ROW DATA COPIED)\n'
printf 'Disposable PostgreSQL: 17, localhost port %s\n' "$PORT"

printf '\n========== EXPORT STAGING PUBLIC SCHEMA ONLY ==========\n'
pg_dump \
    --no-password \
    --host="$PGHOST" \
    --port="$PGPORT" \
    --username="$PGUSER" \
    --dbname="$PGDATABASE" \
    --schema-only \
    --schema=public \
    --no-owner \
    --no-acl \
    --format=plain \
    --file="$DUMP_FILE"

if [[ ! -s "$DUMP_FILE" ]]; then
    echo "ERROR: schema-only dump is empty." >&2
    exit 1
fi

printf '\n========== START DISPOSABLE POSTGRESQL 17 ==========\n'
docker run -d \
    --name "$CONTAINER" \
    -e POSTGRES_PASSWORD="$LOCAL_PASSWORD" \
    -p "127.0.0.1:${PORT}:5432" \
    postgres:17 >/dev/null

ready=0
for _ in $(seq 1 60); do
    if docker exec "$CONTAINER" pg_isready -U postgres -d postgres >/dev/null 2>&1; then
        ready=1
        break
    fi
    sleep 1
done
if [[ "$ready" -ne 1 ]]; then
    echo "ERROR: disposable PostgreSQL did not become ready." >&2
    exit 1
fi

printf '\n========== CREATE SUPABASE API ROLES IN TEST CLONE ==========\n'
docker exec -i "$CONTAINER" psql -X -U postgres -d postgres -v ON_ERROR_STOP=1 <<'SQL'
DO $roles$
BEGIN
    IF NOT EXISTS (SELECT 1 FROM pg_roles WHERE rolname = 'anon') THEN
        CREATE ROLE anon NOLOGIN;
    END IF;
    IF NOT EXISTS (SELECT 1 FROM pg_roles WHERE rolname = 'authenticated') THEN
        CREATE ROLE authenticated NOLOGIN;
    END IF;
    IF NOT EXISTS (SELECT 1 FROM pg_roles WHERE rolname = 'service_role') THEN
        CREATE ROLE service_role NOLOGIN;
    END IF;
END
$roles$;
SQL

printf '\n========== RESTORE STAGING PUBLIC SCHEMA INTO DISPOSABLE DATABASE ==========\n'
docker exec "$CONTAINER" psql -X -U postgres -d postgres -v ON_ERROR_STOP=1 -c 'DROP SCHEMA public CASCADE;'
docker exec -i "$CONTAINER" psql -X -U postgres -d postgres -v ON_ERROR_STOP=1 < "$DUMP_FILE"

printf '\n========== INSERT SYNTHETIC PRE-MIGRATION ROWS ==========\n'
docker exec -i "$CONTAINER" psql -X -U postgres -d postgres -v ON_ERROR_STOP=1 <<'SQL'
INSERT INTO public.users (id, name, email, password, created_at)
OVERRIDING SYSTEM VALUE
VALUES (9876543210, 'Phase 5.1 test', 'phase51-migration-test@example.invalid', 'not-a-real-password-hash', 1800000000);

INSERT INTO public.transactions (
    user_id, name, price, description, datetime, category, is_recurring
) VALUES (
    9876543210, 'Phase 5.1 transaction', 12.34, 'Disposable migration fixture',
    1800000000, 'General', FALSE
);

INSERT INTO public.budget_allocations (
    user_id, category, amount_minor_units, period_start_unix,
    period_end_unix, is_active, created_at_unix, updated_at_unix
) VALUES (
    9876543210, 'Phase 5.1 test category', 10000, 1800000000,
    1800086400, TRUE, 1800000000, 1800000000
);

INSERT INTO public.budget_reminder_schedules (
    user_id, budget_id, rule_kind, weekday_mask, local_time_minute,
    timezone_name, starts_at_unix, next_run_at_unix,
    is_enabled, created_at_unix, updated_at_unix
)
SELECT 9876543210, id, 'weekly', 1, 600, 'UTC',
       1800000000, 1800000000, TRUE, 1800000000, 1800000000
FROM public.budget_allocations
WHERE user_id = 9876543210;

INSERT INTO public.budget_threshold_rules (
    user_id, budget_id, threshold_percent, is_enabled,
    created_at_unix, updated_at_unix
)
SELECT 9876543210, id, 80, TRUE, 1800000000, 1800000000
FROM public.budget_allocations
WHERE user_id = 9876543210;
SQL

printf '\n========== APPLY PHASE 5.1 MIGRATION TRANSACTIONALLY TO CLONE ==========\n'
docker exec -i "$CONTAINER" psql -X -U postgres -d postgres -v ON_ERROR_STOP=1 --single-transaction < "$PG_MIGRATION"

printf '\n========== VERIFY BACKFILL, REVISION TRIGGERS AND IMMUTABILITY ==========\n'
docker exec -i "$CONTAINER" psql -X -U postgres -d postgres -v ON_ERROR_STOP=1 <<'SQL'
DO $test$
DECLARE
    tx_id BIGINT;
    budget_id BIGINT;
    schedule_id BIGINT;
    rule_id BIGINT;
    revision_value BIGINT;
BEGIN
    SELECT id INTO STRICT tx_id FROM public.transactions WHERE user_id = 9876543210;
    SELECT id INTO STRICT budget_id FROM public.budget_allocations WHERE user_id = 9876543210;
    SELECT id INTO STRICT schedule_id FROM public.budget_reminder_schedules WHERE user_id = 9876543210;
    SELECT id INTO STRICT rule_id FROM public.budget_threshold_rules WHERE user_id = 9876543210;

    IF (SELECT sync_id IS NULL OR sync_id = '00000000-0000-0000-0000-000000000000'::uuid FROM public.transactions WHERE id = tx_id) THEN
        RAISE EXCEPTION 'transaction sync UUID backfill invalid';
    END IF;
    IF (SELECT sync_id IS NULL OR sync_id = '00000000-0000-0000-0000-000000000000'::uuid FROM public.budget_allocations WHERE id = budget_id) THEN
        RAISE EXCEPTION 'budget sync UUID backfill invalid';
    END IF;
    IF (SELECT sync_id IS NULL OR sync_id = '00000000-0000-0000-0000-000000000000'::uuid FROM public.budget_reminder_schedules WHERE id = schedule_id) THEN
        RAISE EXCEPTION 'reminder sync UUID backfill invalid';
    END IF;
    IF (SELECT sync_id IS NULL OR sync_id = '00000000-0000-0000-0000-000000000000'::uuid FROM public.budget_threshold_rules WHERE id = rule_id) THEN
        RAISE EXCEPTION 'threshold sync UUID backfill invalid';
    END IF;

    UPDATE public.transactions SET price = price + 1 WHERE id = tx_id;
    SELECT revision INTO revision_value FROM public.transactions WHERE id = tx_id;
    IF revision_value <> 2 THEN RAISE EXCEPTION 'transaction revision expected 2, got %', revision_value; END IF;

    UPDATE public.budget_allocations SET amount_minor_units = amount_minor_units + 1 WHERE id = budget_id;
    SELECT revision INTO revision_value FROM public.budget_allocations WHERE id = budget_id;
    IF revision_value <> 2 THEN RAISE EXCEPTION 'budget revision expected 2, got %', revision_value; END IF;

    UPDATE public.budget_reminder_schedules SET next_run_at_unix = next_run_at_unix + 1 WHERE id = schedule_id;
    SELECT revision INTO revision_value FROM public.budget_reminder_schedules WHERE id = schedule_id;
    IF revision_value <> 2 THEN RAISE EXCEPTION 'schedule revision expected 2, got %', revision_value; END IF;

    UPDATE public.budget_threshold_rules SET is_enabled = FALSE WHERE id = rule_id;
    SELECT revision INTO revision_value FROM public.budget_threshold_rules WHERE id = rule_id;
    IF revision_value <> 2 THEN RAISE EXCEPTION 'threshold revision expected 2, got %', revision_value; END IF;

    BEGIN
        UPDATE public.transactions SET sync_id = gen_random_uuid() WHERE id = tx_id;
        RAISE EXCEPTION 'immutable sync_id trigger did not reject identity mutation';
    EXCEPTION WHEN SQLSTATE '22000' THEN
        NULL;
    END;
END
$test$;

-- The account row was backfilled because this synthetic user existed before
-- the migration. A production registration path must initialize new accounts.
DO $account$
BEGIN
    IF NOT EXISTS (
        SELECT 1 FROM public.cloud_sync_account_state
        WHERE user_id = 9876543210 AND last_committed_cursor = 0
    ) THEN
        RAISE EXCEPTION 'existing-account cursor state was not backfilled';
    END IF;
END
$account$;

INSERT INTO public.cloud_devices (
    user_id, device_id, device_class, display_name,
    created_at_unix, last_seen_at_unix
) VALUES (
    9876543210, '12345678-1234-4234-8234-123456789abc',
    'laptop', 'Phase 5.1 test device', 1800000000, 1800000000
);

INSERT INTO public.cloud_sync_device_cursors (
    user_id, device_id, last_delivered_cursor, last_acknowledged_cursor,
    created_at_unix, updated_at_unix
) VALUES (
    9876543210, '12345678-1234-4234-8234-123456789abc', 0, 0,
    1800000000, 1800000000
);

UPDATE public.cloud_sync_account_state
SET last_committed_cursor = 1, updated_at_unix = 1800000001
WHERE user_id = 9876543210;

INSERT INTO public.cloud_sync_changes (
    user_id, cursor, record_kind, record_id, revision, changed_at_unix,
    origin_device_id, content_kind, payload
)
SELECT 9876543210, 1, 'transaction', sync_id, revision, 1800000001,
       '12345678-1234-4234-8234-123456789abc', 'upsert', convert_to('{}', 'UTF8')
FROM public.transactions WHERE user_id = 9876543210;

INSERT INTO public.cloud_sync_operation_results (
    user_id, operation_id, request_fingerprint, outcome_json, created_at_unix
) VALUES (
    9876543210,
    '22345678-1234-4234-8234-123456789abc',
    decode(repeat('ab', 32), 'hex'),
    '{"status":"applied","revision":2,"cursor":1}'::jsonb,
    1800000001
);

UPDATE public.cloud_sync_device_cursors
SET last_delivered_cursor = 1, last_acknowledged_cursor = 1,
    updated_at_unix = 1800000001
WHERE user_id = 9876543210;

DO $security$
BEGIN
    IF has_table_privilege('anon', 'public.cloud_sync_changes', 'SELECT')
       OR has_table_privilege('authenticated', 'public.cloud_sync_changes', 'SELECT')
       OR has_table_privilege('service_role', 'public.cloud_sync_changes', 'SELECT') THEN
        RAISE EXCEPTION 'ordinary Supabase API role has cloud sync table SELECT privilege';
    END IF;
    IF EXISTS (SELECT 1 FROM pg_policies WHERE schemaname = 'public' AND tablename LIKE 'cloud_sync_%') THEN
        RAISE EXCEPTION 'unexpected direct API RLS policy exists on cloud sync tables';
    END IF;
END
$security$;

SELECT 'PASS: pre-existing record UUID backfill' AS result;
SELECT 'PASS: transaction, budget, reminder and threshold revision triggers' AS result;
SELECT 'PASS: immutable synchronized identity trigger' AS result;
SELECT 'PASS: existing-account cursor initialization' AS result;
SELECT 'PASS: journal, idempotency and per-device acknowledgement tables' AS result;
SELECT 'PASS: no ordinary Supabase API role SELECT privilege / no sync RLS policies' AS result;

SELECT
    (SELECT count(*) FROM public.cloud_sync_changes WHERE user_id = 9876543210) AS journal_rows,
    (SELECT last_committed_cursor FROM public.cloud_sync_account_state WHERE user_id = 9876543210) AS account_cursor,
    (SELECT last_acknowledged_cursor FROM public.cloud_sync_device_cursors WHERE user_id = 9876543210) AS device_ack_cursor;
SQL

VALIDATION_PASSED=1
printf '\n========== POSTGRESQL PHASE 5.1 MIGRATION VALIDATION PASSED ==========\n'
printf 'Staging schema was read only; no staging row data was copied.\n'
