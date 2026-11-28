-- FinTally Budget v2: period allocations, custom reminder rules, threshold
-- crossing state, and a durable notification outbox.
--
-- The legacy `budgets` table is intentionally left intact during rollout.
-- Existing rows are copied to `budget_allocations` when the expected legacy
-- columns are present. `is_recurring` is NOT translated into a reminder rule:
-- a boolean does not contain enough information to infer a custom schedule.

CREATE TABLE IF NOT EXISTS budget_allocations (
    id BIGSERIAL PRIMARY KEY,
    user_id BIGINT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    category TEXT NOT NULL CHECK (octet_length(category) BETWEEN 1 AND 64),
    amount_minor_units BIGINT NOT NULL CHECK (amount_minor_units > 0),
    period_start_unix BIGINT NOT NULL,
    period_end_unix BIGINT NULL,
    is_active BOOLEAN NOT NULL DEFAULT TRUE,
    created_at_unix BIGINT NOT NULL,
    updated_at_unix BIGINT NOT NULL,
    revision BIGINT NOT NULL DEFAULT 1 CHECK (revision > 0),
    CHECK (period_end_unix IS NULL OR period_end_unix >= period_start_unix)
);

CREATE INDEX IF NOT EXISTS idx_budget_allocations_owner_active_period
    ON budget_allocations (user_id, is_active, period_start_unix DESC, id DESC);

CREATE INDEX IF NOT EXISTS idx_budget_allocations_owner_category_period
    ON budget_allocations (user_id, category, period_start_unix, period_end_unix);

-- Serialize writes for one owner/category and enforce non-overlapping periods
-- even when two clients attempt to create budgets concurrently. The advisory
-- key only serializes; the row predicate remains the source of truth.
CREATE OR REPLACE FUNCTION fintally_enforce_budget_period_non_overlap()
RETURNS trigger
LANGUAGE plpgsql
AS $$
BEGIN
    PERFORM pg_advisory_xact_lock(
        hashtextextended(NEW.user_id::text || ':' || NEW.category, 0)
    );

    IF NEW.is_active AND EXISTS (
        SELECT 1
        FROM budget_allocations AS existing
        WHERE existing.is_active = TRUE
          AND existing.user_id = NEW.user_id
          AND existing.category = NEW.category
          AND existing.id <> NEW.id
          AND (existing.period_end_unix IS NULL
               OR existing.period_end_unix >= NEW.period_start_unix)
          AND (NEW.period_end_unix IS NULL
               OR existing.period_start_unix <= NEW.period_end_unix)
    ) THEN
        RAISE EXCEPTION 'budget period overlaps an existing allocation'
            USING ERRCODE = '23P01';
    END IF;
    RETURN NEW;
END;
$$;

DROP TRIGGER IF EXISTS trg_budget_period_non_overlap ON budget_allocations;
CREATE TRIGGER trg_budget_period_non_overlap
BEFORE INSERT OR UPDATE OF user_id, category, period_start_unix, period_end_unix, is_active
ON budget_allocations
FOR EACH ROW
EXECUTE FUNCTION fintally_enforce_budget_period_non_overlap();

-- Custom recurrence consists of exactly one of:
--   interval: every N minutes/hours/days/weeks;
--   weekly: one or more weekdays selected by a 7-bit Monday-first mask;
--   monthly: a calendar day 1..31 (months without that day are skipped).
-- All calendar rules use timezone_name + local_time_minute. The scheduler must
-- compute DST transitions and next_run_at_unix using an IANA timezone database.
CREATE TABLE IF NOT EXISTS budget_reminder_schedules (
    id BIGSERIAL PRIMARY KEY,
    user_id BIGINT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    budget_id BIGINT NOT NULL REFERENCES budget_allocations(id) ON DELETE CASCADE,
    rule_kind TEXT NOT NULL CHECK (rule_kind IN ('interval', 'weekly', 'monthly')),
    interval_every INTEGER NULL,
    interval_unit TEXT NULL CHECK (
        interval_unit IS NULL OR interval_unit IN ('minutes', 'hours', 'days', 'weeks')
    ),
    weekday_mask SMALLINT NULL CHECK (weekday_mask IS NULL OR weekday_mask BETWEEN 1 AND 127),
    day_of_month SMALLINT NULL CHECK (day_of_month IS NULL OR day_of_month BETWEEN 1 AND 31),
    local_time_minute SMALLINT NOT NULL CHECK (local_time_minute BETWEEN 0 AND 1439),
    timezone_name TEXT NOT NULL CHECK (octet_length(timezone_name) BETWEEN 1 AND 64),
    starts_at_unix BIGINT NOT NULL,
    ends_at_unix BIGINT NULL,
    next_run_at_unix BIGINT NOT NULL,
    is_enabled BOOLEAN NOT NULL DEFAULT TRUE,
    created_at_unix BIGINT NOT NULL,
    updated_at_unix BIGINT NOT NULL,
    CHECK (ends_at_unix IS NULL OR ends_at_unix >= starts_at_unix),
    CHECK (
        (rule_kind = 'interval'
            AND interval_every IS NOT NULL
            AND interval_every BETWEEN 1 AND 100000
            AND interval_unit IS NOT NULL
            AND weekday_mask IS NULL
            AND day_of_month IS NULL)
        OR
        (rule_kind = 'weekly'
            AND interval_every IS NULL
            AND interval_unit IS NULL
            AND weekday_mask IS NOT NULL
            AND weekday_mask BETWEEN 1 AND 127
            AND day_of_month IS NULL)
        OR
        (rule_kind = 'monthly'
            AND interval_every IS NULL
            AND interval_unit IS NULL
            AND weekday_mask IS NULL
            AND day_of_month IS NOT NULL
            AND day_of_month BETWEEN 1 AND 31)
    )
);

CREATE INDEX IF NOT EXISTS idx_budget_reminder_schedules_due
    ON budget_reminder_schedules (next_run_at_unix, id)
    WHERE is_enabled = TRUE;

CREATE INDEX IF NOT EXISTS idx_budget_reminder_schedules_owner_budget
    ON budget_reminder_schedules (user_id, budget_id, is_enabled);

-- Thresholds are configured per budget. The application seeds 80% and 100%
-- on budget creation; this migration seeds the same defaults for migrated rows.
CREATE TABLE IF NOT EXISTS budget_threshold_rules (
    id BIGSERIAL PRIMARY KEY,
    user_id BIGINT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    budget_id BIGINT NOT NULL REFERENCES budget_allocations(id) ON DELETE CASCADE,
    threshold_percent SMALLINT NOT NULL CHECK (threshold_percent BETWEEN 1 AND 1000),
    is_enabled BOOLEAN NOT NULL DEFAULT TRUE,
    created_at_unix BIGINT NOT NULL,
    updated_at_unix BIGINT NOT NULL,
    UNIQUE (budget_id, threshold_percent)
);

CREATE INDEX IF NOT EXISTS idx_budget_threshold_rules_owner_enabled
    ON budget_threshold_rules (user_id, is_enabled, budget_id);

-- Tracks the current side of each threshold and the number of upward crossings
-- in a budget period. A downward crossing re-arms the next upward crossing.
CREATE TABLE IF NOT EXISTS budget_threshold_state (
    threshold_rule_id BIGINT NOT NULL REFERENCES budget_threshold_rules(id) ON DELETE CASCADE,
    budget_period_start_unix BIGINT NOT NULL,
    is_above BOOLEAN NOT NULL DEFAULT FALSE,
    crossing_generation BIGINT NOT NULL DEFAULT 0 CHECK (crossing_generation >= 0),
    last_evaluated_at_unix BIGINT NOT NULL,
    PRIMARY KEY (threshold_rule_id, budget_period_start_unix)
);

-- Durable outbox and notification history. This records logical notifications;
-- a platform delivery adapter still has to claim and deliver pending events.
CREATE TABLE IF NOT EXISTS budget_notification_events (
    id BIGSERIAL PRIMARY KEY,
    user_id BIGINT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    budget_id BIGINT NULL REFERENCES budget_allocations(id) ON DELETE SET NULL,
    schedule_id BIGINT NULL REFERENCES budget_reminder_schedules(id) ON DELETE SET NULL,
    threshold_rule_id BIGINT NULL REFERENCES budget_threshold_rules(id) ON DELETE SET NULL,
    event_type TEXT NOT NULL CHECK (event_type IN ('scheduled_reminder', 'threshold_crossed')),
    idempotency_key TEXT NOT NULL UNIQUE CHECK (octet_length(idempotency_key) BETWEEN 1 AND 192),
    payload JSONB NOT NULL DEFAULT '{}'::jsonb,
    delivery_state TEXT NOT NULL DEFAULT 'pending' CHECK (
        delivery_state IN ('pending', 'processing', 'delivered', 'retryable_failure', 'terminal_failure')
    ),
    attempt_count SMALLINT NOT NULL DEFAULT 0 CHECK (attempt_count >= 0),
    available_at_unix BIGINT NOT NULL,
    lease_until_unix BIGINT NULL,
    delivered_at_unix BIGINT NULL,
    last_error_code TEXT NULL CHECK (last_error_code IS NULL OR octet_length(last_error_code) <= 64),
    created_at_unix BIGINT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_budget_notification_events_pending
    ON budget_notification_events (delivery_state, available_at_unix, id)
    WHERE delivery_state IN ('pending', 'retryable_failure');

CREATE INDEX IF NOT EXISTS idx_budget_notification_events_owner_history
    ON budget_notification_events (user_id, created_at_unix DESC, id DESC);

-- Best-effort additive copy of legacy allocations. Invalid legacy rows are not
-- silently converted; they remain available in `budgets` for manual repair.
DO $budget_migration$
BEGIN
    IF to_regclass('public.budgets') IS NOT NULL
       AND EXISTS (
            SELECT 1 FROM information_schema.columns
            WHERE table_schema = 'public' AND table_name = 'budgets' AND column_name = 'user_id'
       )
       AND EXISTS (
            SELECT 1 FROM information_schema.columns
            WHERE table_schema = 'public' AND table_name = 'budgets' AND column_name = 'amount'
       )
       AND EXISTS (
            SELECT 1 FROM information_schema.columns
            WHERE table_schema = 'public' AND table_name = 'budgets' AND column_name = 'category'
       )
       AND EXISTS (
            SELECT 1 FROM information_schema.columns
            WHERE table_schema = 'public' AND table_name = 'budgets' AND column_name = 'start_date'
       )
       AND EXISTS (
            SELECT 1 FROM information_schema.columns
            WHERE table_schema = 'public' AND table_name = 'budgets' AND column_name = 'end_date'
       )
    THEN
        EXECUTE $copy$
            INSERT INTO budget_allocations (
                user_id, category, amount_minor_units,
                period_start_unix, period_end_unix,
                is_active, created_at_unix, updated_at_unix
            )
            SELECT
                user_id,
                COALESCE(NULLIF(BTRIM(category::text), ''), 'Overall'),
                ROUND(amount::numeric * 100)::bigint,
                COALESCE(start_date, FLOOR(EXTRACT(EPOCH FROM NOW()))::bigint),
                end_date,
                TRUE,
                FLOOR(EXTRACT(EPOCH FROM NOW()))::bigint,
                FLOOR(EXTRACT(EPOCH FROM NOW()))::bigint
            FROM public.budgets
            WHERE amount IS NOT NULL
              AND amount > 0
              AND amount::text NOT IN ('NaN', 'Infinity', '-Infinity')
              AND ROUND(amount::numeric * 100)
                    BETWEEN 1::numeric AND 9223372036854775807::numeric
              AND (category IS NULL OR octet_length(BTRIM(category::text)) <= 64)
              AND (end_date IS NULL OR end_date >=
                    COALESCE(start_date, FLOOR(EXTRACT(EPOCH FROM NOW()))::bigint))
              AND EXISTS (SELECT 1 FROM users AS owner WHERE owner.id = budgets.user_id)
              AND NOT EXISTS (
                    SELECT 1
                    FROM public.budgets AS prior
                    WHERE prior.user_id = budgets.user_id
                      AND COALESCE(NULLIF(BTRIM(prior.category::text), ''), 'Overall')
                          = COALESCE(NULLIF(BTRIM(budgets.category::text), ''), 'Overall')
                      AND prior.id < budgets.id
                      AND (prior.end_date IS NULL OR prior.end_date >=
                           COALESCE(budgets.start_date, FLOOR(EXTRACT(EPOCH FROM NOW()))::bigint))
                      AND (budgets.end_date IS NULL OR prior.start_date <= budgets.end_date)
              )
              AND NOT EXISTS (
                    SELECT 1
                    FROM budget_allocations AS existing
                    WHERE existing.is_active = TRUE
                      AND existing.user_id = budgets.user_id
                      AND existing.category = COALESCE(NULLIF(BTRIM(budgets.category::text), ''), 'Overall')
                      AND (existing.period_end_unix IS NULL OR existing.period_end_unix >=
                           COALESCE(budgets.start_date, FLOOR(EXTRACT(EPOCH FROM NOW()))::bigint))
                      AND (budgets.end_date IS NULL OR existing.period_start_unix <= budgets.end_date)
              )
            ON CONFLICT DO NOTHING
        $copy$;
    END IF;
END
$budget_migration$;

INSERT INTO budget_threshold_rules (
    user_id, budget_id, threshold_percent, is_enabled, created_at_unix, updated_at_unix
)
SELECT b.user_id, b.id, thresholds.threshold_percent, TRUE,
       FLOOR(EXTRACT(EPOCH FROM NOW()))::bigint,
       FLOOR(EXTRACT(EPOCH FROM NOW()))::bigint
FROM budget_allocations AS b
CROSS JOIN (VALUES (80::smallint), (100::smallint)) AS thresholds(threshold_percent)
ON CONFLICT (budget_id, threshold_percent) DO NOTHING;
