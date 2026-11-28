-- LocalOnly recurring schedule state. Unix timestamps are stored as INTEGER
-- seconds, matching the transaction IPC contract.
ALTER TABLE transactions ADD COLUMN last_generated_at INTEGER NULL;
ALTER TABLE transactions ADD COLUMN schedule_anchor_at INTEGER NULL;
ALTER TABLE transactions ADD COLUMN next_run_at INTEGER NULL;
ALTER TABLE transactions ADD COLUMN ends_at INTEGER NULL;
ALTER TABLE transactions ADD COLUMN template_id INTEGER NULL
    REFERENCES transactions(id) ON DELETE SET NULL;
ALTER TABLE transactions ADD COLUMN scheduled_for INTEGER NULL;

CREATE UNIQUE INDEX uq_transactions_recurring_occurrence
    ON transactions (template_id, scheduled_for)
    WHERE template_id IS NOT NULL AND scheduled_for IS NOT NULL;

CREATE INDEX idx_transactions_recurring_due
    ON transactions (next_run_at, id)
    WHERE is_recurring = 1 AND recurring_frequency IS NOT NULL;
