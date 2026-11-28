-- LocalOnly budget and notification schema. This migration is deliberately
-- SQLite-only and references local_users, never the PostgreSQL users table.

CREATE TABLE budget_allocations (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    user_id INTEGER NOT NULL REFERENCES local_users(id) ON DELETE CASCADE,
    category TEXT NOT NULL CHECK (length(CAST(category AS BLOB)) BETWEEN 1 AND 64),
    amount_minor_units INTEGER NOT NULL CHECK (amount_minor_units > 0),
    period_start_unix INTEGER NOT NULL,
    period_end_unix INTEGER NULL,
    is_active INTEGER NOT NULL DEFAULT 1 CHECK (is_active IN (0, 1)),
    created_at_unix INTEGER NOT NULL,
    updated_at_unix INTEGER NOT NULL,
    revision INTEGER NOT NULL DEFAULT 1 CHECK (revision > 0),
    CHECK (period_end_unix IS NULL OR period_end_unix >= period_start_unix)
);

CREATE INDEX idx_budget_allocations_owner_active_period
    ON budget_allocations (user_id, is_active, period_start_unix DESC, id DESC);

CREATE INDEX idx_budget_allocations_owner_category_period
    ON budget_allocations (user_id, category, period_start_unix, period_end_unix);

-- SQLite serializes writers; triggers enforce the same owner/category period
-- invariant as PostgreSQL without requiring a separate overlap preflight.
CREATE TRIGGER budget_allocations_no_overlap_insert
BEFORE INSERT ON budget_allocations
BEGIN
    SELECT RAISE(ABORT, 'budget_period_overlap')
    WHERE EXISTS (
        SELECT 1 FROM budget_allocations AS existing
        WHERE NEW.is_active = 1
          AND existing.is_active = 1
          AND existing.user_id = NEW.user_id
          AND existing.category = NEW.category
          AND (existing.period_end_unix IS NULL
               OR existing.period_end_unix >= NEW.period_start_unix)
          AND (NEW.period_end_unix IS NULL
               OR existing.period_start_unix <= NEW.period_end_unix)
    );
END;

CREATE TRIGGER budget_allocations_no_overlap_update
BEFORE UPDATE OF user_id, category, period_start_unix, period_end_unix, is_active
ON budget_allocations
BEGIN
    SELECT RAISE(ABORT, 'budget_period_overlap')
    WHERE EXISTS (
        SELECT 1 FROM budget_allocations AS existing
        WHERE NEW.is_active = 1
          AND existing.is_active = 1
          AND existing.user_id = NEW.user_id
          AND existing.category = NEW.category
          AND existing.id <> NEW.id
          AND (existing.period_end_unix IS NULL
               OR existing.period_end_unix >= NEW.period_start_unix)
          AND (NEW.period_end_unix IS NULL
               OR existing.period_start_unix <= NEW.period_end_unix)
    );
END;

CREATE TABLE budget_reminder_schedules (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    user_id INTEGER NOT NULL REFERENCES local_users(id) ON DELETE CASCADE,
    budget_id INTEGER NOT NULL REFERENCES budget_allocations(id) ON DELETE CASCADE,
    rule_kind TEXT NOT NULL CHECK (rule_kind IN ('interval', 'weekly', 'monthly')),
    interval_every INTEGER NULL,
    interval_unit TEXT NULL CHECK (
        interval_unit IS NULL OR interval_unit IN ('minutes', 'hours', 'days', 'weeks')
    ),
    weekday_mask INTEGER NULL CHECK (weekday_mask IS NULL OR weekday_mask BETWEEN 1 AND 127),
    day_of_month INTEGER NULL CHECK (day_of_month IS NULL OR day_of_month BETWEEN 1 AND 31),
    local_time_minute INTEGER NOT NULL CHECK (local_time_minute BETWEEN 0 AND 1439),
    timezone_name TEXT NOT NULL CHECK (length(CAST(timezone_name AS BLOB)) BETWEEN 1 AND 64),
    starts_at_unix INTEGER NOT NULL,
    ends_at_unix INTEGER NULL,
    next_run_at_unix INTEGER NOT NULL,
    is_enabled INTEGER NOT NULL DEFAULT 1 CHECK (is_enabled IN (0, 1)),
    created_at_unix INTEGER NOT NULL,
    updated_at_unix INTEGER NOT NULL,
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

CREATE INDEX idx_budget_reminder_schedules_due
    ON budget_reminder_schedules (next_run_at_unix, id)
    WHERE is_enabled = 1;

CREATE INDEX idx_budget_reminder_schedules_owner_budget
    ON budget_reminder_schedules (user_id, budget_id, is_enabled);

CREATE TABLE budget_threshold_rules (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    user_id INTEGER NOT NULL REFERENCES local_users(id) ON DELETE CASCADE,
    budget_id INTEGER NOT NULL REFERENCES budget_allocations(id) ON DELETE CASCADE,
    threshold_percent INTEGER NOT NULL CHECK (threshold_percent BETWEEN 1 AND 1000),
    is_enabled INTEGER NOT NULL DEFAULT 1 CHECK (is_enabled IN (0, 1)),
    created_at_unix INTEGER NOT NULL,
    updated_at_unix INTEGER NOT NULL,
    UNIQUE (budget_id, threshold_percent)
);

CREATE INDEX idx_budget_threshold_rules_owner_enabled
    ON budget_threshold_rules (user_id, is_enabled, budget_id);

CREATE TABLE budget_threshold_state (
    threshold_rule_id INTEGER NOT NULL REFERENCES budget_threshold_rules(id) ON DELETE CASCADE,
    budget_period_start_unix INTEGER NOT NULL,
    is_above INTEGER NOT NULL DEFAULT 0 CHECK (is_above IN (0, 1)),
    crossing_generation INTEGER NOT NULL DEFAULT 0 CHECK (crossing_generation >= 0),
    last_evaluated_at_unix INTEGER NOT NULL,
    PRIMARY KEY (threshold_rule_id, budget_period_start_unix)
);

CREATE TABLE budget_notification_events (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    user_id INTEGER NOT NULL REFERENCES local_users(id) ON DELETE CASCADE,
    budget_id INTEGER NULL REFERENCES budget_allocations(id) ON DELETE SET NULL,
    schedule_id INTEGER NULL REFERENCES budget_reminder_schedules(id) ON DELETE SET NULL,
    threshold_rule_id INTEGER NULL REFERENCES budget_threshold_rules(id) ON DELETE SET NULL,
    event_type TEXT NOT NULL CHECK (event_type IN ('scheduled_reminder', 'threshold_crossed')),
    idempotency_key TEXT NOT NULL UNIQUE CHECK (length(CAST(idempotency_key AS BLOB)) BETWEEN 1 AND 192),
    payload_json TEXT NOT NULL DEFAULT '{}',
    delivery_state TEXT NOT NULL DEFAULT 'pending' CHECK (
        delivery_state IN ('pending', 'processing', 'delivered', 'retryable_failure', 'terminal_failure')
    ),
    attempt_count INTEGER NOT NULL DEFAULT 0 CHECK (attempt_count >= 0),
    available_at_unix INTEGER NOT NULL,
    lease_until_unix INTEGER NULL,
    delivered_at_unix INTEGER NULL,
    last_error_code TEXT NULL CHECK (
        last_error_code IS NULL OR length(CAST(last_error_code AS BLOB)) <= 64
    ),
    created_at_unix INTEGER NOT NULL
);

CREATE INDEX idx_budget_notification_events_pending
    ON budget_notification_events (delivery_state, available_at_unix, id)
    WHERE delivery_state IN ('pending', 'retryable_failure');

CREATE INDEX idx_budget_notification_events_owner_history
    ON budget_notification_events (user_id, created_at_unix DESC, id DESC);

-- Seed the agreed initial thresholds for any allocations present at migration
-- time. Future budget creation must seed them in the same write transaction.
INSERT INTO budget_threshold_rules (
    user_id, budget_id, threshold_percent, is_enabled, created_at_unix, updated_at_unix
)
SELECT b.user_id, b.id, thresholds.threshold_percent, 1,
       CAST(strftime('%s', 'now') AS INTEGER),
       CAST(strftime('%s', 'now') AS INTEGER)
FROM budget_allocations AS b
CROSS JOIN (SELECT 80 AS threshold_percent UNION ALL SELECT 100) AS thresholds
WHERE 1
ON CONFLICT (budget_id, threshold_percent) DO NOTHING;
