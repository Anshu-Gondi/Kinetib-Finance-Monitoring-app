-- Kinetib Cloud Sync Phase 5.1: PostgreSQL synchronization foundation.
-- Additive migration: preserves existing BIGINT primary keys and financial rows.
-- The application allocates account cursors inside the same transaction as
-- each financial mutation and its journal entry. Do not use a global sequence
-- for per-account change ordering.

-- Stable cross-device identities. Keep existing numeric IDs for all current
-- repository queries and foreign keys.
ALTER TABLE public.transactions
    ADD COLUMN sync_id UUID,
    ADD COLUMN revision BIGINT NOT NULL DEFAULT 1;

UPDATE public.transactions
SET sync_id = gen_random_uuid()
WHERE sync_id IS NULL;

ALTER TABLE public.transactions
    ALTER COLUMN sync_id SET DEFAULT gen_random_uuid(),
    ALTER COLUMN sync_id SET NOT NULL;

ALTER TABLE public.transactions
    ADD CONSTRAINT transactions_sync_id_non_nil
        CHECK (sync_id <> '00000000-0000-0000-0000-000000000000'::uuid),
    ADD CONSTRAINT transactions_sync_revision_positive
        CHECK (revision > 0);

CREATE UNIQUE INDEX uq_transactions_owner_sync_id
    ON public.transactions (user_id, sync_id);

-- budget_allocations already has a positive revision column from the existing
-- budget migration. Only its stable synchronization identity is added here.
ALTER TABLE public.budget_allocations
    ADD COLUMN sync_id UUID;

UPDATE public.budget_allocations
SET sync_id = gen_random_uuid()
WHERE sync_id IS NULL;

ALTER TABLE public.budget_allocations
    ALTER COLUMN sync_id SET DEFAULT gen_random_uuid(),
    ALTER COLUMN sync_id SET NOT NULL;

ALTER TABLE public.budget_allocations
    ADD CONSTRAINT budget_allocations_sync_id_non_nil
        CHECK (sync_id <> '00000000-0000-0000-0000-000000000000'::uuid);

CREATE UNIQUE INDEX uq_budget_allocations_owner_sync_id
    ON public.budget_allocations (user_id, sync_id);

-- Reminder schedules and threshold rules are configurable records represented
-- in kinetib_sync_domain::RecordKind. Their current BIGINT IDs remain local
-- foreign-key identifiers; sync_id is the stable cross-device identity.
ALTER TABLE public.budget_reminder_schedules
    ADD COLUMN sync_id UUID,
    ADD COLUMN revision BIGINT NOT NULL DEFAULT 1;

UPDATE public.budget_reminder_schedules
SET sync_id = gen_random_uuid()
WHERE sync_id IS NULL;

ALTER TABLE public.budget_reminder_schedules
    ALTER COLUMN sync_id SET DEFAULT gen_random_uuid(),
    ALTER COLUMN sync_id SET NOT NULL;

ALTER TABLE public.budget_reminder_schedules
    ADD CONSTRAINT budget_reminder_schedules_sync_id_non_nil
        CHECK (sync_id <> '00000000-0000-0000-0000-000000000000'::uuid),
    ADD CONSTRAINT budget_reminder_schedules_sync_revision_positive
        CHECK (revision > 0);

CREATE UNIQUE INDEX uq_budget_reminder_schedules_owner_sync_id
    ON public.budget_reminder_schedules (user_id, sync_id);

ALTER TABLE public.budget_threshold_rules
    ADD COLUMN sync_id UUID,
    ADD COLUMN revision BIGINT NOT NULL DEFAULT 1;

UPDATE public.budget_threshold_rules
SET sync_id = gen_random_uuid()
WHERE sync_id IS NULL;

ALTER TABLE public.budget_threshold_rules
    ALTER COLUMN sync_id SET DEFAULT gen_random_uuid(),
    ALTER COLUMN sync_id SET NOT NULL;

ALTER TABLE public.budget_threshold_rules
    ADD CONSTRAINT budget_threshold_rules_sync_id_non_nil
        CHECK (sync_id <> '00000000-0000-0000-0000-000000000000'::uuid),
    ADD CONSTRAINT budget_threshold_rules_sync_revision_positive
        CHECK (revision > 0);

CREATE UNIQUE INDEX uq_budget_threshold_rules_owner_sync_id
    ON public.budget_threshold_rules (user_id, sync_id);

-- Enforce immutable cross-device identity and monotonic revisions even for
-- existing trusted CRUD paths and recurring workers. The sync operation path
-- still performs an expected-revision predicate; this trigger is the final
-- database-level guard and sets exactly OLD.revision + 1 (not NEW + 1).
CREATE FUNCTION public.kinetib_sync_guard_identity_and_bump_revision()
RETURNS trigger
LANGUAGE plpgsql
AS $$
BEGIN
    IF NEW.sync_id IS DISTINCT FROM OLD.sync_id
       OR NEW.user_id IS DISTINCT FROM OLD.user_id THEN
        RAISE EXCEPTION 'synchronized record identity and ownership are immutable'
            USING ERRCODE = '22000';
    END IF;

    IF OLD.revision = 9223372036854775807 THEN
        RAISE EXCEPTION 'synchronized record revision overflow'
            USING ERRCODE = '22003';
    END IF;

    NEW.revision := OLD.revision + 1;
    RETURN NEW;
END;
$$;

CREATE TRIGGER trg_transactions_sync_revision
BEFORE UPDATE ON public.transactions
FOR EACH ROW
EXECUTE FUNCTION public.kinetib_sync_guard_identity_and_bump_revision();

CREATE TRIGGER trg_budget_allocations_sync_revision
BEFORE UPDATE ON public.budget_allocations
FOR EACH ROW
EXECUTE FUNCTION public.kinetib_sync_guard_identity_and_bump_revision();

CREATE TRIGGER trg_budget_reminder_schedules_sync_revision
BEFORE UPDATE ON public.budget_reminder_schedules
FOR EACH ROW
EXECUTE FUNCTION public.kinetib_sync_guard_identity_and_bump_revision();

CREATE TRIGGER trg_budget_threshold_rules_sync_revision
BEFORE UPDATE ON public.budget_threshold_rules
FOR EACH ROW
EXECUTE FUNCTION public.kinetib_sync_guard_identity_and_bump_revision();

-- One row per cloud account serializes cursor allocation. A writer must lock
-- this row, increment last_committed_cursor, write the change journal and
-- financial mutation, then commit all of them together. Lock acquisition and
-- commit order therefore agree; rolled-back writes do not leave cursor gaps.
CREATE TABLE public.cloud_sync_account_state (
    user_id BIGINT PRIMARY KEY
        REFERENCES public.users(id) ON DELETE CASCADE,
    last_committed_cursor BIGINT NOT NULL DEFAULT 0
        CHECK (last_committed_cursor >= 0),
    created_at_unix BIGINT NOT NULL CHECK (created_at_unix >= 0),
    updated_at_unix BIGINT NOT NULL CHECK (updated_at_unix >= created_at_unix)
);

-- Existing accounts receive cursor zero. New accounts are initialized
-- idempotently by the trusted sync repository before their first sync action.
INSERT INTO public.cloud_sync_account_state (
    user_id, last_committed_cursor, created_at_unix, updated_at_unix
)
SELECT
    u.id,
    0,
    FLOOR(EXTRACT(EPOCH FROM statement_timestamp()))::bigint,
    FLOOR(EXTRACT(EPOCH FROM statement_timestamp()))::bigint
FROM public.users AS u
ON CONFLICT (user_id) DO NOTHING;

-- Durable idempotency results. The fingerprint covers all immutable operation
-- semantics; a repeated operation ID with a different fingerprint is rejected.
-- Results are retained until an explicit, policy-driven retention feature is
-- implemented; do not add a short TTL to financial idempotency records.
CREATE TABLE public.cloud_sync_operation_results (
    user_id BIGINT NOT NULL
        REFERENCES public.users(id) ON DELETE CASCADE,
    operation_id UUID NOT NULL,
    request_fingerprint BYTEA NOT NULL
        CHECK (octet_length(request_fingerprint) = 32),
    outcome_json JSONB NOT NULL CHECK (jsonb_typeof(outcome_json) = 'object'),
    created_at_unix BIGINT NOT NULL CHECK (created_at_unix >= 0),
    PRIMARY KEY (user_id, operation_id),
    CHECK (operation_id <> '00000000-0000-0000-0000-000000000000'::uuid)
);

-- Immutable per-account journal. payload stores the exact entity payload bytes
-- (not a JSONB re-serialization); tombstones have NULL payload. Record kind is
-- the snake_case wire name from kinetib_sync_domain::RecordKind.
CREATE TABLE public.cloud_sync_changes (
    user_id BIGINT NOT NULL
        REFERENCES public.users(id) ON DELETE CASCADE,
    cursor BIGINT NOT NULL CHECK (cursor > 0),
    record_kind TEXT NOT NULL CHECK (record_kind IN (
        'transaction',
        'budget_allocation',
        'budget_reminder_schedule',
        'budget_threshold_rule',
        'emi_account',
        'emi_installment'
    )),
    record_id UUID NOT NULL
        CHECK (record_id <> '00000000-0000-0000-0000-000000000000'::uuid),
    revision BIGINT NOT NULL CHECK (revision > 0),
    changed_at_unix BIGINT NOT NULL CHECK (changed_at_unix >= 0),
    origin_device_id UUID NOT NULL
        CHECK (origin_device_id <> '00000000-0000-0000-0000-000000000000'::uuid),
    content_kind TEXT NOT NULL CHECK (content_kind IN ('upsert', 'tombstone')),
    payload BYTEA NULL,
    PRIMARY KEY (user_id, cursor),
    UNIQUE (user_id, record_kind, record_id, revision),
    CHECK (
        (content_kind = 'upsert'
            AND payload IS NOT NULL
            AND octet_length(payload) BETWEEN 1 AND 16384)
        OR
        (content_kind = 'tombstone' AND payload IS NULL)
    )
);

CREATE INDEX idx_cloud_sync_changes_record_history
    ON public.cloud_sync_changes
       (user_id, record_kind, record_id, cursor DESC);

-- Server-side delivery/acknowledgement watermark for each registered device.
-- last_delivered_cursor is advanced only after a page is successfully prepared
-- for that device; acknowledgements may never exceed it or move backwards.
CREATE TABLE public.cloud_sync_device_cursors (
    user_id BIGINT NOT NULL,
    device_id UUID NOT NULL,
    last_delivered_cursor BIGINT NOT NULL DEFAULT 0
        CHECK (last_delivered_cursor >= 0),
    last_acknowledged_cursor BIGINT NOT NULL DEFAULT 0
        CHECK (last_acknowledged_cursor >= 0),
    bootstrap_cursor BIGINT NULL CHECK (bootstrap_cursor IS NULL OR bootstrap_cursor >= 0),
    bootstrap_complete BOOLEAN NOT NULL DEFAULT FALSE,
    created_at_unix BIGINT NOT NULL CHECK (created_at_unix >= 0),
    updated_at_unix BIGINT NOT NULL CHECK (updated_at_unix >= created_at_unix),
    PRIMARY KEY (user_id, device_id),
    FOREIGN KEY (user_id, device_id)
        REFERENCES public.cloud_devices (user_id, device_id) ON DELETE CASCADE,
    CHECK (last_acknowledged_cursor <= last_delivered_cursor),
    CHECK (NOT bootstrap_complete OR bootstrap_cursor IS NOT NULL)
);

CREATE INDEX idx_cloud_sync_device_cursors_owner_ack
    ON public.cloud_sync_device_cursors
       (user_id, last_acknowledged_cursor, device_id);

-- All synchronization tables are backend-only. RLS is enabled without client
-- policies and ordinary Supabase API roles receive no table privileges.
ALTER TABLE public.cloud_sync_account_state ENABLE ROW LEVEL SECURITY;
ALTER TABLE public.cloud_sync_operation_results ENABLE ROW LEVEL SECURITY;
ALTER TABLE public.cloud_sync_changes ENABLE ROW LEVEL SECURITY;
ALTER TABLE public.cloud_sync_device_cursors ENABLE ROW LEVEL SECURITY;

REVOKE ALL PRIVILEGES ON TABLE
    public.cloud_sync_account_state,
    public.cloud_sync_operation_results,
    public.cloud_sync_changes,
    public.cloud_sync_device_cursors
FROM PUBLIC, anon, authenticated, service_role;

COMMENT ON COLUMN public.transactions.sync_id IS
    'Stable cross-device identity; transactions.id remains the local PostgreSQL primary key.';
COMMENT ON COLUMN public.transactions.revision IS
    'Positive per-record synchronization revision; incremented by the transactional sync write path.';
COMMENT ON COLUMN public.budget_allocations.sync_id IS
    'Stable cross-device identity; budget_allocations.id remains the local PostgreSQL primary key.';
COMMENT ON TABLE public.cloud_sync_account_state IS
    'Per-account cursor allocator. Writers lock this row before appending journal entries.';
COMMENT ON TABLE public.cloud_sync_changes IS
    'Append-only ordered change journal with immutable payload bytes and explicit tombstones.';
COMMENT ON TABLE public.cloud_sync_operation_results IS
    'Account-scoped idempotency results keyed by operation UUID and immutable request fingerprint.';
COMMENT ON TABLE public.cloud_sync_device_cursors IS
    'Per-device delivery and acknowledgement watermarks, including bootstrap barrier state.';
