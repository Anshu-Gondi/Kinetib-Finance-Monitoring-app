-- Recurring-generation metadata for CloudSync transactions.
-- Existing `last_generated_at` and `tenure_months` are retained for a safe
-- in-place upgrade. Legacy tenure is converted to `ends_at` by the worker using
-- the same UTC calendar-month implementation used for new schedules.

ALTER TABLE transactions
    ADD COLUMN IF NOT EXISTS schedule_anchor_at BIGINT NULL,
    ADD COLUMN IF NOT EXISTS next_run_at BIGINT NULL,
    ADD COLUMN IF NOT EXISTS ends_at BIGINT NULL,
    ADD COLUMN IF NOT EXISTS template_id BIGINT NULL
        REFERENCES transactions(id) ON DELETE SET NULL,
    ADD COLUMN IF NOT EXISTS scheduled_for BIGINT NULL;

CREATE UNIQUE INDEX IF NOT EXISTS uq_transactions_recurring_occurrence
    ON transactions (template_id, scheduled_for)
    WHERE template_id IS NOT NULL AND scheduled_for IS NOT NULL;

CREATE INDEX IF NOT EXISTS idx_transactions_recurring_due
    ON transactions (next_run_at, id)
    WHERE is_recurring = TRUE AND recurring_frequency IS NOT NULL;
