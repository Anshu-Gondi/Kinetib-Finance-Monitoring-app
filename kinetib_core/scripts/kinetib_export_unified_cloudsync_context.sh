#!/usr/bin/env bash
set -Eeuo pipefail

ROOT="$HOME/projects/KINETIB-Finance-Monitoring-app/kinetib_core"
OUT="${1:-$HOME/kinetib_unified_cloudsync_inventory.txt}"
TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT
cd "$ROOT"

if [[ ! -f .env ]]; then
    echo "ERROR: .env not found in $ROOT" >&2
    exit 1
fi

# Extract only DATABASE_URL. Never source .env or print the credential.
DATABASE_URL="$(python3 - <<'PY'
from pathlib import Path
import re
import sys
values = []
for raw in Path('.env').read_text(encoding='utf-8').splitlines():
    line = raw.strip()
    if not line or line.startswith('#'):
        continue
    if line.startswith('export '):
        line = line[7:].lstrip()
    if '=' not in line:
        continue
    key, value = line.split('=', 1)
    if key.strip() != 'DATABASE_URL':
        continue
    value = value.strip()
    if value.startswith(("'", '"')):
        quote = value[0]
        end = value.find(quote, 1)
        if end < 0:
            sys.exit('ERROR: unterminated DATABASE_URL quote')
        value = value[1:end]
    else:
        value = re.split(r'\s+#', value, maxsplit=1)[0].strip()
    values.append(value)
if len(values) != 1 or not values[0].startswith(('postgresql://', 'postgres://')):
    sys.exit('ERROR: expected exactly one PostgreSQL DATABASE_URL in .env')
print(values[0])
PY
)"
export DATABASE_URL PGSSLMODE=require PGAPPNAME=kinetib_unified_cloudsync_inventory

mkdir -p "$(dirname "$OUT")"

{
    echo 'KINETIB UNIFIED CLOUDSYNC INVENTORY'
    echo "Generated UTC: $(date -u +%Y-%m-%dT%H:%M:%SZ)"
    echo "Repository: $ROOT"
    echo 'NOTE: Database section contains schema metadata only; no financial/user rows or credentials.'

    echo; echo '========== 1. STAGING DATABASE METADATA (READ ONLY) =========='
    psql "$DATABASE_URL" -X -v ON_ERROR_STOP=1 -P pager=off <<'SQL'
BEGIN READ ONLY;
SELECT current_database() AS database_name,
       current_user AS connected_role,
       current_setting('server_version') AS postgres_version,
       current_setting('transaction_read_only') AS read_only;

SELECT c.relname AS table_name,
       pg_size_pretty(pg_total_relation_size(c.oid)) AS total_size,
       c.reltuples::bigint AS estimated_rows,
       c.relrowsecurity AS rls_enabled,
       c.relforcerowsecurity AS rls_forced
FROM pg_class c
JOIN pg_namespace n ON n.oid = c.relnamespace
WHERE n.nspname = 'public' AND c.relkind IN ('r','p')
ORDER BY c.relname;

SELECT table_name, column_name, data_type, is_nullable, column_default
FROM information_schema.columns
WHERE table_schema = 'public'
ORDER BY table_name, ordinal_position;

SELECT tc.table_name, tc.constraint_name, tc.constraint_type,
       pg_get_constraintdef(pc.oid) AS definition
FROM information_schema.table_constraints tc
JOIN pg_constraint pc ON pc.conname = tc.constraint_name
JOIN pg_namespace pn ON pn.oid = pc.connamespace
WHERE tc.constraint_schema = 'public' AND pn.nspname = 'public'
ORDER BY tc.table_name, tc.constraint_type, tc.constraint_name;

SELECT schemaname, tablename, policyname, permissive, roles, cmd, qual, with_check
FROM pg_policies
WHERE schemaname = 'public'
ORDER BY tablename, policyname;

SELECT trigger_name, event_object_table AS table_name,
       action_timing, event_manipulation, action_statement
FROM information_schema.triggers
WHERE trigger_schema = 'public'
ORDER BY event_object_table, trigger_name;

SELECT version, description, success, installed_on, execution_time
FROM public._sqlx_migrations
ORDER BY version;
ROLLBACK;
SQL

    echo; echo '========== 2. WORKSPACE CRATES =========='
    cargo metadata --no-deps --format-version 1 |
        python3 -c 'import json,sys; d=json.load(sys.stdin); [print("{} v{} | {}".format(p["name"],p["version"],p["manifest_path"])) for p in sorted(d["packages"], key=lambda x:x["name"])]'

    echo; echo '========== 3. CARGO MANIFEST FILES =========='
    find . -path './target' -prune -o -path './.git' -prune -o \
        -type f -name Cargo.toml -print | sort

    echo; echo '========== 4. RUST SOURCE FILES AND LINE COUNTS =========='
    find . -path './target' -prune -o -path './.git' -prune -o \
        -type f -name '*.rs' -print0 |
        while IFS= read -r -d '' f; do
            printf '%6s  %s\n' "$(wc -l < "$f")" "$f"
        done | sort -k2

    echo; echo '========== 5. EMI / LOAN / INSTALLMENT SOURCE MATCHES =========='
    (rg -n -i -C 2 --glob '*.rs' --glob '*.sql' --glob '*.toml' \
        '(\bemi\b|loan|installment|repayment|prepayment|principal|interest_rate|tenure_months|scheduled_for)' \
        . -g '!target/**' -g '!.git/**' -g '!*.orig' -g '!*.pre-*' || true) > "$TMP/emi.txt"
    sed -n '1,900p' "$TMP/emi.txt"

    echo; echo '========== 6. BUDGET / CASHFLOW SOURCE MATCHES =========='
    (rg -n -i -C 2 --glob '*.rs' --glob '*.sql' --glob '*.toml' \
        '(budget|allocation|threshold|reminder|cash.?flow|affordability|expense_category|spending)' \
        . -g '!target/**' -g '!.git/**' -g '!*.orig' -g '!*.pre-*' || true) > "$TMP/budget.txt"
    sed -n '1,900p' "$TMP/budget.txt"

    echo; echo '========== 7. ANALYTICS / SCORING / CHATBOT SOURCE MATCHES =========='
    (rg -n -i -C 2 --glob '*.rs' --glob '*.sql' --glob '*.toml' \
        '(analytics|financial.?score|health.?score|score|insight|forecast|chatbot|chat_service|conversation|chat_message|message_history|assistant|llm|recommendation)' \
        . -g '!target/**' -g '!.git/**' -g '!*.orig' -g '!*.pre-*' || true) > "$TMP/analytics_chat.txt"
    sed -n '1,1300p' "$TMP/analytics_chat.txt"

    echo; echo '========== 8. CLOUDSYNC / IDENTITY / REVISION SOURCE MATCHES =========='
    (rg -n -i -C 2 --glob '*.rs' --glob '*.sql' --glob '*.toml' \
        '(cloud_sync|sync_id|revision|change_cursor|operation_id|outbox|inbox|journal|device_cursor|idempot)' \
        kinetib_app kinetib_db kinetib_db_local kinetib_db_sync_local \
        kinetib_kernel kinetib_sync_domain kinetib_cloud_domain kinetib_cloud_protocol \
        kinetib_ipc_protocol kinetib_ipc_client kinetib_ui \
        -g '!target/**' -g '!*.orig' -g '!*.pre-*' || true) > "$TMP/sync.txt"
    sed -n '1,1300p' "$TMP/sync.txt"

    echo; echo '========== 9. DATABASE MIGRATION FILES =========='
    find kinetib_db/migrations -maxdepth 1 -type f -name '*.sql' -printf '%f\n' | sort
    for f in kinetib_db/migrations/*.sql; do
        [[ -f "$f" ]] || continue
        echo; echo "----- $f (first 260 lines) -----"
        sed -n '1,260p' "$f"
    done

    echo; echo '========== 10. RELEVANT REPOSITORY CHANGE SUMMARY =========='
    git diff --stat || true
    echo; git status --short --untracked-files=no || true

    echo; echo '========== END OF INVENTORY =========='
} > "$OUT" 2>&1

unset DATABASE_URL
chmod 600 "$OUT"
printf 'Inventory created: %s\n' "$OUT"
printf 'Size: '; du -h "$OUT" | awk '{print $1}'
printf 'Lines: '; wc -l < "$OUT"
printf 'Credential check: DATABASE_URL was not printed or included.\n'
printf '\nUpload this text file in the chat.\n'
