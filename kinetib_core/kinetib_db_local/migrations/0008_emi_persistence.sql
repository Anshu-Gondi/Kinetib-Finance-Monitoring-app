-- Kinetib LocalOnly EMI persistence foundation.
-- No cloud dependency. All money is stored as integer minor units.

-- Stable transaction identity is required for explicit EMI payment linkage.
-- SQLite cannot add a volatile expression as a column default, so existing
-- rows are backfilled and an AFTER INSERT trigger fills new rows atomically.
ALTER TABLE transactions ADD COLUMN sync_id TEXT NULL;
ALTER TABLE transactions ADD COLUMN revision INTEGER NOT NULL DEFAULT 1 CHECK (revision > 0);

UPDATE transactions
SET sync_id = lower(hex(randomblob(4))) || '-' ||
              lower(hex(randomblob(2))) || '-4' ||
              substr(lower(hex(randomblob(2))), 2) || '-' ||
              substr('89ab', (abs(random()) % 4) + 1, 1) ||
              substr(lower(hex(randomblob(2))), 2) || '-' ||
              lower(hex(randomblob(6)))
WHERE sync_id IS NULL;

CREATE UNIQUE INDEX uq_local_transactions_owner_sync_id
    ON transactions (user_id, sync_id);

CREATE TRIGGER local_transactions_fill_sync_id
AFTER INSERT ON transactions
WHEN NEW.sync_id IS NULL
BEGIN
    UPDATE transactions SET sync_id =
        lower(hex(randomblob(4))) || '-' ||
        lower(hex(randomblob(2))) || '-4' ||
        substr(lower(hex(randomblob(2))), 2) || '-' ||
        substr('89ab', (abs(random()) % 4) + 1, 1) ||
        substr(lower(hex(randomblob(2))), 2) || '-' ||
        lower(hex(randomblob(6)))
    WHERE id = NEW.id;
END;

CREATE TRIGGER local_transactions_identity_immutable
BEFORE UPDATE OF user_id, sync_id ON transactions
WHEN OLD.sync_id IS NOT NULL
 AND (NEW.user_id IS NOT OLD.user_id OR NEW.sync_id IS NOT OLD.sync_id)
BEGIN
    SELECT RAISE(ABORT, 'transaction_sync_identity_is_immutable');
END;

CREATE TRIGGER local_transactions_revision_bump
AFTER UPDATE ON transactions
WHEN NEW.revision = OLD.revision AND NEW.sync_id IS OLD.sync_id
BEGIN
    UPDATE transactions SET revision = OLD.revision + 1 WHERE id = NEW.id;
END;

CREATE UNIQUE INDEX uq_local_budget_allocations_owner_id
    ON budget_allocations (user_id, id);

CREATE TABLE emi_accounts (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    user_id INTEGER NOT NULL REFERENCES local_users(id) ON DELETE CASCADE,
    sync_id TEXT NOT NULL UNIQUE CHECK (
        length(sync_id) = 36 AND sync_id = lower(sync_id)
        AND sync_id <> '00000000-0000-0000-0000-000000000000'
    ),
    create_request_hash BLOB NOT NULL CHECK (length(create_request_hash) = 32),
    revision INTEGER NOT NULL DEFAULT 1 CHECK (revision > 0),
    schedule_revision INTEGER NOT NULL DEFAULT 1 CHECK (schedule_revision > 0),
    loan_kind INTEGER NOT NULL CHECK (loan_kind IN (1, 2, 3, 4, 5, 6, 255)),
    currency_code TEXT NOT NULL CHECK (length(currency_code) = 3 AND currency_code GLOB '[A-Z][A-Z][A-Z]'),
    minor_unit_exponent INTEGER NOT NULL CHECK (minor_unit_exponent BETWEEN 0 AND 3),
    principal_minor INTEGER NOT NULL CHECK (principal_minor > 0),
    annual_rate_bps INTEGER NOT NULL CHECK (annual_rate_bps BETWEEN 0 AND 100000),
    apr_bps INTEGER NULL CHECK (apr_bps IS NULL OR apr_bps BETWEEN 0 AND 100000),
    rate_behavior INTEGER NOT NULL CHECK (rate_behavior IN (1, 2)),
    benchmark INTEGER NOT NULL CHECK (benchmark IN (0, 1, 2)),
    interest_method INTEGER NOT NULL CHECK (interest_method BETWEEN 1 AND 5),
    compounds_per_year INTEGER NOT NULL CHECK (interest_method <> 2 OR compounds_per_year IN (1, 2, 4, 12)),
    tenure_months INTEGER NOT NULL CHECK (tenure_months BETWEEN 1 AND 600),
    upfront_fee_minor INTEGER NOT NULL CHECK (upfront_fee_minor >= 0),
    monthly_fee_minor INTEGER NOT NULL CHECK (monthly_fee_minor >= 0),
    first_due_epoch_day INTEGER NOT NULL,
    is_active INTEGER NOT NULL DEFAULT 1 CHECK (is_active IN (0, 1)),
    created_at_unix INTEGER NOT NULL CHECK (created_at_unix >= 0),
    updated_at_unix INTEGER NOT NULL CHECK (updated_at_unix >= created_at_unix),
    UNIQUE (user_id, id),
    UNIQUE (user_id, sync_id)
);
CREATE INDEX idx_local_emi_accounts_owner_active
    ON emi_accounts (user_id, is_active, created_at_unix DESC, id DESC);

CREATE TRIGGER local_emi_accounts_identity_immutable
BEFORE UPDATE OF user_id, sync_id ON emi_accounts
WHEN NEW.user_id IS NOT OLD.user_id OR NEW.sync_id IS NOT OLD.sync_id
BEGIN SELECT RAISE(ABORT, 'emi_account_identity_is_immutable'); END;

CREATE TRIGGER local_emi_accounts_revision_bump
AFTER UPDATE ON emi_accounts
WHEN NEW.revision = OLD.revision
BEGIN UPDATE emi_accounts SET revision = OLD.revision + 1 WHERE id = NEW.id; END;

CREATE TABLE emi_rate_resets (
    user_id INTEGER NOT NULL,
    account_id INTEGER NOT NULL,
    effective_installment INTEGER NOT NULL CHECK (effective_installment BETWEEN 2 AND 600),
    annual_rate_bps INTEGER NOT NULL CHECK (annual_rate_bps BETWEEN 0 AND 100000),
    updated_at_unix INTEGER NOT NULL CHECK (updated_at_unix >= 0),
    PRIMARY KEY (account_id, effective_installment),
    FOREIGN KEY (user_id, account_id) REFERENCES emi_accounts (user_id, id) ON DELETE CASCADE
);

CREATE TABLE emi_rate_history (
    event_id TEXT PRIMARY KEY CHECK (length(event_id) = 36 AND event_id <> '00000000-0000-0000-0000-000000000000'),
    user_id INTEGER NOT NULL,
    account_id INTEGER NOT NULL,
    effective_installment INTEGER NOT NULL CHECK (effective_installment BETWEEN 1 AND 600),
    annual_rate_bps INTEGER NOT NULL CHECK (annual_rate_bps BETWEEN 0 AND 100000),
    event_kind TEXT NOT NULL CHECK (event_kind IN ('initial_rate', 'rate_reset', 'rate_revision')),
    recorded_at_unix INTEGER NOT NULL CHECK (recorded_at_unix >= 0),
    FOREIGN KEY (user_id, account_id) REFERENCES emi_accounts (user_id, id) ON DELETE CASCADE
);
CREATE INDEX idx_local_emi_rate_history_owner_account_time
    ON emi_rate_history (user_id, account_id, recorded_at_unix, effective_installment);
CREATE TRIGGER local_emi_rate_history_immutable_update
BEFORE UPDATE ON emi_rate_history
BEGIN SELECT RAISE(ABORT, 'emi_audit_records_are_append_only'); END;
CREATE TRIGGER local_emi_rate_history_immutable_delete
BEFORE DELETE ON emi_rate_history
BEGIN SELECT RAISE(ABORT, 'emi_audit_records_are_append_only'); END;

CREATE TABLE emi_installments (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    user_id INTEGER NOT NULL,
    account_id INTEGER NOT NULL,
    sync_id TEXT NOT NULL UNIQUE CHECK (
        length(sync_id) = 36 AND sync_id = lower(sync_id)
        AND sync_id <> '00000000-0000-0000-0000-000000000000'
    ),
    revision INTEGER NOT NULL DEFAULT 1 CHECK (revision > 0),
    schedule_revision INTEGER NOT NULL CHECK (schedule_revision > 0),
    installment_number INTEGER NOT NULL CHECK (installment_number BETWEEN 1 AND 600),
    due_epoch_day INTEGER NOT NULL,
    annual_rate_bps INTEGER NOT NULL CHECK (annual_rate_bps BETWEEN 0 AND 100000),
    principal_due_minor INTEGER NOT NULL CHECK (principal_due_minor >= 0),
    interest_due_minor INTEGER NOT NULL CHECK (interest_due_minor >= 0),
    fees_due_minor INTEGER NOT NULL CHECK (fees_due_minor >= 0),
    total_due_minor INTEGER NOT NULL CHECK (total_due_minor >= 0),
    remaining_principal_minor INTEGER NOT NULL CHECK (remaining_principal_minor >= 0),
    is_active INTEGER NOT NULL DEFAULT 1 CHECK (is_active IN (0, 1)),
    created_at_unix INTEGER NOT NULL CHECK (created_at_unix >= 0),
    updated_at_unix INTEGER NOT NULL CHECK (updated_at_unix >= created_at_unix),
    CHECK (principal_due_minor + interest_due_minor + fees_due_minor = total_due_minor),
    UNIQUE (user_id, id),
    UNIQUE (user_id, sync_id),
    UNIQUE (account_id, schedule_revision, installment_number),
    FOREIGN KEY (user_id, account_id) REFERENCES emi_accounts (user_id, id) ON DELETE CASCADE
);
CREATE INDEX idx_local_emi_installments_owner_due
    ON emi_installments (user_id, is_active, due_epoch_day, account_id, installment_number);

CREATE TABLE emi_schedule_revisions (
    revision_id TEXT PRIMARY KEY CHECK (length(revision_id)=36 AND revision_id <> '00000000-0000-0000-0000-000000000000'),
    user_id INTEGER NOT NULL,
    account_id INTEGER NOT NULL,
    schedule_revision INTEGER NOT NULL CHECK (schedule_revision > 0),
    request_id TEXT NOT NULL CHECK (length(request_id)=36 AND request_id <> '00000000-0000-0000-0000-000000000000'),
    change_kind TEXT NOT NULL CHECK (change_kind IN ('initial','rate_change','prepayment','manual_restructure')),
    effective_installment INTEGER NOT NULL CHECK (effective_installment BETWEEN 1 AND 600),
    principal_basis_minor INTEGER NOT NULL CHECK (principal_basis_minor > 0),
    tenure_months INTEGER NOT NULL CHECK (tenure_months BETWEEN 1 AND 600),
    first_due_epoch_day INTEGER NOT NULL,
    recorded_at_unix INTEGER NOT NULL CHECK (recorded_at_unix >= 0),
    UNIQUE (user_id, account_id, schedule_revision),
    UNIQUE (user_id, request_id),
    FOREIGN KEY (user_id, account_id) REFERENCES emi_accounts (user_id, id) ON DELETE CASCADE
);
CREATE INDEX idx_local_emi_schedule_revisions_account_time
    ON emi_schedule_revisions (user_id, account_id, schedule_revision);
CREATE TRIGGER local_emi_schedule_revisions_immutable_update
BEFORE UPDATE ON emi_schedule_revisions
BEGIN SELECT RAISE(ABORT, 'emi_audit_records_are_append_only'); END;
CREATE TRIGGER local_emi_schedule_revisions_immutable_delete
BEFORE DELETE ON emi_schedule_revisions
BEGIN SELECT RAISE(ABORT, 'emi_audit_records_are_append_only'); END;
CREATE TRIGGER local_emi_installments_identity_immutable
BEFORE UPDATE OF user_id, account_id, sync_id ON emi_installments
WHEN NEW.user_id IS NOT OLD.user_id OR NEW.account_id IS NOT OLD.account_id OR NEW.sync_id IS NOT OLD.sync_id
BEGIN SELECT RAISE(ABORT, 'emi_installment_identity_is_immutable'); END;
CREATE TRIGGER local_emi_installments_revision_bump
AFTER UPDATE ON emi_installments
WHEN NEW.revision = OLD.revision
BEGIN UPDATE emi_installments SET revision = OLD.revision + 1 WHERE id = NEW.id; END;

CREATE TABLE emi_payment_sources (
    user_id INTEGER NOT NULL,
    transaction_sync_id TEXT NOT NULL,
    currency_code TEXT NOT NULL CHECK (length(currency_code) = 3 AND currency_code GLOB '[A-Z][A-Z][A-Z]'),
    minor_unit_exponent INTEGER NOT NULL CHECK (minor_unit_exponent BETWEEN 0 AND 3),
    source_amount_minor INTEGER NOT NULL CHECK (source_amount_minor > 0),
    confirmed_at_unix INTEGER NOT NULL CHECK (confirmed_at_unix >= 0),
    PRIMARY KEY (user_id, transaction_sync_id),
    FOREIGN KEY (user_id, transaction_sync_id) REFERENCES transactions (user_id, sync_id) ON DELETE RESTRICT
);

CREATE TRIGGER local_emi_payment_sources_validate
BEFORE INSERT ON emi_payment_sources
WHEN NOT EXISTS (
    SELECT 1 FROM transactions t
    WHERE t.user_id = NEW.user_id AND t.sync_id = NEW.transaction_sync_id
      AND t.price < 0
      AND CAST(ROUND(ABS(t.price) * CASE NEW.minor_unit_exponent
          WHEN 0 THEN 1 WHEN 1 THEN 10 WHEN 2 THEN 100 WHEN 3 THEN 1000 END) AS INTEGER)
          = NEW.source_amount_minor
)
BEGIN SELECT RAISE(ABORT, 'emi_payment_source_must_match_expense_transaction'); END;
CREATE TRIGGER local_emi_payment_sources_immutable_update
BEFORE UPDATE ON emi_payment_sources
BEGIN SELECT RAISE(ABORT, 'emi_payment_source_is_immutable'); END;
CREATE TRIGGER local_emi_payment_sources_immutable_delete
BEFORE DELETE ON emi_payment_sources
BEGIN SELECT RAISE(ABORT, 'emi_payment_source_is_immutable'); END;

CREATE TRIGGER local_emi_linked_transaction_amount_immutable
BEFORE UPDATE OF price ON transactions
WHEN NEW.price IS NOT OLD.price AND EXISTS (
    SELECT 1 FROM emi_payment_sources s
    WHERE s.user_id=OLD.user_id AND s.transaction_sync_id=OLD.sync_id
)
BEGIN SELECT RAISE(ABORT, 'emi_linked_transaction_amount_is_immutable'); END;

CREATE TABLE emi_payment_allocations (
    allocation_id TEXT PRIMARY KEY CHECK (length(allocation_id) = 36 AND allocation_id <> '00000000-0000-0000-0000-000000000000'),
    user_id INTEGER NOT NULL,
    account_id INTEGER NOT NULL,
    installment_id INTEGER NULL,
    transaction_sync_id TEXT NOT NULL,
    allocation_kind TEXT NOT NULL CHECK (allocation_kind IN ('installment', 'principal_prepayment')),
    effective_installment INTEGER NOT NULL CHECK (effective_installment BETWEEN 1 AND 600),
    amount_minor INTEGER NOT NULL CHECK (amount_minor > 0),
    principal_paid_minor INTEGER NOT NULL CHECK (principal_paid_minor >= 0),
    interest_paid_minor INTEGER NOT NULL CHECK (interest_paid_minor >= 0),
    fees_paid_minor INTEGER NOT NULL CHECK (fees_paid_minor >= 0),
    created_at_unix INTEGER NOT NULL CHECK (created_at_unix >= 0),
    CHECK (principal_paid_minor + interest_paid_minor + fees_paid_minor = amount_minor),
    FOREIGN KEY (user_id, account_id) REFERENCES emi_accounts (user_id, id) ON DELETE RESTRICT,
    FOREIGN KEY (user_id, installment_id) REFERENCES emi_installments (user_id, id) ON DELETE RESTRICT,
    FOREIGN KEY (user_id, transaction_sync_id) REFERENCES emi_payment_sources (user_id, transaction_sync_id) ON DELETE RESTRICT,
    CHECK ((allocation_kind = 'installment' AND installment_id IS NOT NULL)
        OR (allocation_kind = 'principal_prepayment' AND installment_id IS NULL))
);
CREATE INDEX idx_local_emi_payment_allocations_owner_account
    ON emi_payment_allocations (user_id, account_id, created_at_unix, allocation_id);
CREATE INDEX idx_local_emi_payment_allocations_source
    ON emi_payment_allocations (user_id, transaction_sync_id);
CREATE INDEX idx_local_emi_payment_allocations_installment
    ON emi_payment_allocations (user_id, installment_id) WHERE installment_id IS NOT NULL;

CREATE TABLE emi_payment_allocation_reversals (
    reversal_id TEXT PRIMARY KEY CHECK (length(reversal_id) = 36 AND reversal_id <> '00000000-0000-0000-0000-000000000000'),
    user_id INTEGER NOT NULL,
    allocation_id TEXT NOT NULL,
    amount_minor INTEGER NOT NULL CHECK (amount_minor > 0),
    principal_reversed_minor INTEGER NOT NULL CHECK (principal_reversed_minor >= 0),
    interest_reversed_minor INTEGER NOT NULL CHECK (interest_reversed_minor >= 0),
    fees_reversed_minor INTEGER NOT NULL CHECK (fees_reversed_minor >= 0),
    "reason" TEXT NOT NULL CHECK (length(CAST("reason" AS BLOB)) BETWEEN 1 AND 256),
    created_at_unix INTEGER NOT NULL CHECK (created_at_unix >= 0),
    CHECK (principal_reversed_minor + interest_reversed_minor + fees_reversed_minor = amount_minor),
    FOREIGN KEY (allocation_id) REFERENCES emi_payment_allocations (allocation_id) ON DELETE RESTRICT
);
CREATE INDEX idx_local_emi_allocation_reversals_owner_allocation
    ON emi_payment_allocation_reversals (user_id, allocation_id);

CREATE TABLE emi_principal_adjustments (
    adjustment_id TEXT PRIMARY KEY CHECK (length(adjustment_id) = 36 AND adjustment_id <> '00000000-0000-0000-0000-000000000000'),
    user_id INTEGER NOT NULL,
    account_id INTEGER NOT NULL,
    allocation_id TEXT NOT NULL UNIQUE,
    amount_minor INTEGER NOT NULL CHECK (amount_minor > 0),
    effective_installment INTEGER NOT NULL CHECK (effective_installment BETWEEN 1 AND 600),
    created_at_unix INTEGER NOT NULL CHECK (created_at_unix >= 0),
    FOREIGN KEY (user_id, account_id) REFERENCES emi_accounts (user_id, id) ON DELETE RESTRICT,
    FOREIGN KEY (allocation_id) REFERENCES emi_payment_allocations (allocation_id) ON DELETE RESTRICT
);

CREATE TABLE emi_budget_commitments (
    user_id INTEGER NOT NULL,
    account_id INTEGER NOT NULL,
    installment_id INTEGER NOT NULL PRIMARY KEY,
    budget_id INTEGER NOT NULL,
    -- Existing budget amounts use a fixed 1/100 scale; this stores the
    -- currency explicitly confirmed by the user when linking this EMI.
    currency_code TEXT NOT NULL CHECK (length(currency_code) = 3 AND currency_code GLOB '[A-Z][A-Z][A-Z]'),
    minor_unit_exponent INTEGER NOT NULL CHECK (minor_unit_exponent = 2),
    amount_minor INTEGER NOT NULL CHECK (amount_minor >= 0),
    is_active INTEGER NOT NULL DEFAULT 1 CHECK (is_active IN (0, 1)),
    revision INTEGER NOT NULL DEFAULT 1 CHECK (revision > 0),
    updated_at_unix INTEGER NOT NULL CHECK (updated_at_unix >= 0),
    FOREIGN KEY (user_id, account_id) REFERENCES emi_accounts (user_id, id) ON DELETE RESTRICT,
    FOREIGN KEY (user_id, installment_id) REFERENCES emi_installments (user_id, id) ON DELETE RESTRICT,
    FOREIGN KEY (user_id, budget_id) REFERENCES budget_allocations (user_id, id) ON DELETE RESTRICT
);
CREATE INDEX idx_local_emi_budget_commitments_budget
    ON emi_budget_commitments (user_id, budget_id, is_active, installment_id);

CREATE TRIGGER local_emi_budget_currency_validate_insert
BEFORE INSERT ON emi_budget_commitments
BEGIN
    SELECT CASE WHEN NOT EXISTS (
        SELECT 1 FROM emi_accounts a
        WHERE a.user_id=NEW.user_id AND a.id=NEW.account_id
          AND a.currency_code=NEW.currency_code
          AND a.minor_unit_exponent=NEW.minor_unit_exponent
          AND NEW.minor_unit_exponent=2
    ) THEN RAISE(ABORT, 'emi_budget_currency_confirmation_mismatch') END;
    SELECT CASE WHEN EXISTS (
        SELECT 1 FROM emi_budget_commitments c
        WHERE c.user_id=NEW.user_id AND c.budget_id=NEW.budget_id
          AND c.is_active=1 AND c.installment_id<>NEW.installment_id
          AND c.currency_code<>NEW.currency_code
    ) THEN RAISE(ABORT, 'emi_budget_currency_conflict') END;
END;

CREATE TRIGGER local_emi_budget_currency_validate_update
BEFORE UPDATE OF user_id, account_id, installment_id, budget_id, currency_code, minor_unit_exponent
ON emi_budget_commitments
BEGIN
    SELECT CASE WHEN NOT EXISTS (
        SELECT 1 FROM emi_accounts a
        WHERE a.user_id=NEW.user_id AND a.id=NEW.account_id
          AND a.currency_code=NEW.currency_code
          AND a.minor_unit_exponent=NEW.minor_unit_exponent
          AND NEW.minor_unit_exponent=2
    ) THEN RAISE(ABORT, 'emi_budget_currency_confirmation_mismatch') END;
    SELECT CASE WHEN EXISTS (
        SELECT 1 FROM emi_budget_commitments c
        WHERE c.user_id=NEW.user_id AND c.budget_id=NEW.budget_id
          AND c.is_active=1 AND c.installment_id<>NEW.installment_id
          AND c.currency_code<>NEW.currency_code
    ) THEN RAISE(ABORT, 'emi_budget_currency_conflict') END;
END;

CREATE TRIGGER local_emi_payment_allocation_validate
BEFORE INSERT ON emi_payment_allocations
BEGIN
    SELECT CASE WHEN EXISTS (
        SELECT 1 FROM emi_payment_allocations a
        WHERE a.allocation_id=NEW.allocation_id
          AND a.user_id=NEW.user_id AND a.account_id=NEW.account_id
          AND a.installment_id IS NEW.installment_id
          AND a.transaction_sync_id=NEW.transaction_sync_id
          AND a.allocation_kind=NEW.allocation_kind
          AND a.effective_installment=NEW.effective_installment
          AND a.amount_minor=NEW.amount_minor
          AND a.principal_paid_minor=NEW.principal_paid_minor
          AND a.interest_paid_minor=NEW.interest_paid_minor
          AND a.fees_paid_minor=NEW.fees_paid_minor
          AND a.created_at_unix=NEW.created_at_unix
    ) THEN RAISE(IGNORE) END;
    SELECT CASE WHEN EXISTS (
        SELECT 1 FROM emi_payment_allocations a WHERE a.allocation_id=NEW.allocation_id
    ) THEN RAISE(ABORT, 'emi_allocation_id_reused_with_different_payload') END;
    SELECT CASE WHEN NOT EXISTS (
        SELECT 1 FROM emi_payment_sources s
        JOIN emi_accounts a ON a.user_id = s.user_id
        WHERE s.user_id = NEW.user_id AND s.transaction_sync_id = NEW.transaction_sync_id
          AND a.user_id = NEW.user_id AND a.id = NEW.account_id AND a.is_active = 1
          AND s.currency_code = a.currency_code
          AND s.minor_unit_exponent = a.minor_unit_exponent
    ) THEN RAISE(ABORT, 'emi_payment_source_or_currency_invalid') END;
    SELECT CASE WHEN NEW.allocation_kind = 'installment' AND NOT EXISTS (
        SELECT 1 FROM emi_installments i
        WHERE i.user_id = NEW.user_id AND i.id = NEW.installment_id
          AND i.account_id = NEW.account_id AND i.is_active = 1
          AND i.installment_number = NEW.effective_installment
    ) THEN RAISE(ABORT, 'emi_installment_missing_or_inactive') END;
    SELECT CASE WHEN NEW.amount_minor > (
        SELECT s.source_amount_minor
             - COALESCE((SELECT SUM(a.amount_minor) FROM emi_payment_allocations a
                         WHERE a.user_id = NEW.user_id AND a.transaction_sync_id = NEW.transaction_sync_id), 0)
             + COALESCE((SELECT SUM(r.amount_minor) FROM emi_payment_allocation_reversals r
                         JOIN emi_payment_allocations a ON a.allocation_id = r.allocation_id
                         WHERE a.user_id = NEW.user_id AND a.transaction_sync_id = NEW.transaction_sync_id), 0)
        FROM emi_payment_sources s
        WHERE s.user_id = NEW.user_id AND s.transaction_sync_id = NEW.transaction_sync_id
    ) THEN RAISE(ABORT, 'emi_payment_source_overallocated') END;
    SELECT CASE WHEN NEW.allocation_kind = 'installment' AND NEW.amount_minor > (
        SELECT i.total_due_minor
             - COALESCE((SELECT SUM(a.amount_minor) FROM emi_payment_allocations a
                         WHERE a.user_id = NEW.user_id AND a.installment_id = NEW.installment_id), 0)
             + COALESCE((SELECT SUM(r.amount_minor) FROM emi_payment_allocation_reversals r
                         JOIN emi_payment_allocations a ON a.allocation_id = r.allocation_id
                         WHERE a.user_id = NEW.user_id AND a.installment_id = NEW.installment_id), 0)
        FROM emi_installments i WHERE i.user_id = NEW.user_id AND i.id = NEW.installment_id
    ) THEN RAISE(ABORT, 'emi_installment_overpaid') END;
    SELECT CASE WHEN NEW.allocation_kind = 'installment' AND NEW.principal_paid_minor > (
        SELECT i.principal_due_minor
             - COALESCE((SELECT SUM(a.principal_paid_minor) FROM emi_payment_allocations a
                         WHERE a.user_id=NEW.user_id AND a.installment_id=NEW.installment_id),0)
             + COALESCE((SELECT SUM(r.principal_reversed_minor) FROM emi_payment_allocation_reversals r
                         JOIN emi_payment_allocations a ON a.allocation_id=r.allocation_id
                         WHERE a.user_id=NEW.user_id AND a.installment_id=NEW.installment_id),0)
        FROM emi_installments i WHERE i.user_id=NEW.user_id AND i.id=NEW.installment_id
    ) THEN RAISE(ABORT, 'emi_installment_principal_component_overpaid') END;
    SELECT CASE WHEN NEW.allocation_kind = 'installment' AND NEW.interest_paid_minor > (
        SELECT i.interest_due_minor
             - COALESCE((SELECT SUM(a.interest_paid_minor) FROM emi_payment_allocations a
                         WHERE a.user_id=NEW.user_id AND a.installment_id=NEW.installment_id),0)
             + COALESCE((SELECT SUM(r.interest_reversed_minor) FROM emi_payment_allocation_reversals r
                         JOIN emi_payment_allocations a ON a.allocation_id=r.allocation_id
                         WHERE a.user_id=NEW.user_id AND a.installment_id=NEW.installment_id),0)
        FROM emi_installments i WHERE i.user_id=NEW.user_id AND i.id=NEW.installment_id
    ) THEN RAISE(ABORT, 'emi_installment_interest_component_overpaid') END;
    SELECT CASE WHEN NEW.allocation_kind = 'installment' AND NEW.fees_paid_minor > (
        SELECT i.fees_due_minor
             - COALESCE((SELECT SUM(a.fees_paid_minor) FROM emi_payment_allocations a
                         WHERE a.user_id=NEW.user_id AND a.installment_id=NEW.installment_id),0)
             + COALESCE((SELECT SUM(r.fees_reversed_minor) FROM emi_payment_allocation_reversals r
                         JOIN emi_payment_allocations a ON a.allocation_id=r.allocation_id
                         WHERE a.user_id=NEW.user_id AND a.installment_id=NEW.installment_id),0)
        FROM emi_installments i WHERE i.user_id=NEW.user_id AND i.id=NEW.installment_id
    ) THEN RAISE(ABORT, 'emi_installment_fee_component_overpaid') END;
    SELECT CASE WHEN NEW.allocation_kind = 'principal_prepayment' AND (
        NEW.principal_paid_minor <> NEW.amount_minor OR NEW.interest_paid_minor <> 0 OR NEW.fees_paid_minor <> 0
    ) THEN RAISE(ABORT, 'emi_prepayment_must_reduce_principal_only') END;
    SELECT CASE WHEN NEW.allocation_kind = 'principal_prepayment' AND NEW.effective_installment > (
        SELECT tenure_months FROM emi_accounts WHERE user_id=NEW.user_id AND id=NEW.account_id
    ) THEN RAISE(ABORT, 'emi_prepayment_effective_installment_out_of_range') END;
    SELECT CASE WHEN NEW.allocation_kind = 'principal_prepayment' AND NEW.principal_paid_minor > (
        SELECT a.principal_minor
             - COALESCE((SELECT SUM(p.principal_paid_minor) FROM emi_payment_allocations p
                         WHERE p.user_id=NEW.user_id AND p.account_id=NEW.account_id),0)
             + COALESCE((SELECT SUM(r.principal_reversed_minor) FROM emi_payment_allocation_reversals r
                         JOIN emi_payment_allocations p ON p.allocation_id=r.allocation_id
                         WHERE p.user_id=NEW.user_id AND p.account_id=NEW.account_id),0)
        FROM emi_accounts a WHERE a.user_id=NEW.user_id AND a.id=NEW.account_id
    ) THEN RAISE(ABORT, 'emi_principal_prepayment_exceeds_outstanding_principal') END;
END;

CREATE TRIGGER local_emi_payment_allocation_revision
AFTER INSERT ON emi_payment_allocations
BEGIN
    UPDATE emi_installments SET updated_at_unix = MAX(updated_at_unix, NEW.created_at_unix)
    WHERE id = NEW.installment_id AND user_id = NEW.user_id AND NEW.installment_id IS NOT NULL;
    UPDATE emi_accounts SET updated_at_unix = MAX(updated_at_unix, NEW.created_at_unix)
    WHERE id = NEW.account_id AND user_id = NEW.user_id AND NEW.allocation_kind = 'principal_prepayment';
    INSERT INTO emi_principal_adjustments (
        adjustment_id, user_id, account_id, allocation_id, amount_minor,
        effective_installment, created_at_unix
    )
    SELECT lower(hex(randomblob(4))) || '-' || lower(hex(randomblob(2))) || '-4' ||
           substr(lower(hex(randomblob(2))), 2) || '-' ||
           substr('89ab', (abs(random()) % 4) + 1, 1) ||
           substr(lower(hex(randomblob(2))), 2) || '-' || lower(hex(randomblob(6))),
           NEW.user_id, NEW.account_id, NEW.allocation_id, NEW.amount_minor,
           NEW.effective_installment, NEW.created_at_unix
    WHERE NEW.allocation_kind = 'principal_prepayment';
END;

CREATE TRIGGER local_emi_payment_allocation_immutable_update
BEFORE UPDATE ON emi_payment_allocations
BEGIN SELECT RAISE(ABORT, 'emi_audit_records_are_append_only'); END;
CREATE TRIGGER local_emi_payment_allocation_immutable_delete
BEFORE DELETE ON emi_payment_allocations
BEGIN SELECT RAISE(ABORT, 'emi_audit_records_are_append_only'); END;

CREATE TRIGGER local_emi_reversal_validate
BEFORE INSERT ON emi_payment_allocation_reversals
BEGIN
    SELECT CASE WHEN EXISTS (
        SELECT 1 FROM emi_payment_allocation_reversals r
        WHERE r.reversal_id=NEW.reversal_id
          AND r.user_id=NEW.user_id AND r.allocation_id=NEW.allocation_id
          AND r.amount_minor=NEW.amount_minor
          AND r.principal_reversed_minor=NEW.principal_reversed_minor
          AND r.interest_reversed_minor=NEW.interest_reversed_minor
          AND r.fees_reversed_minor=NEW.fees_reversed_minor
          AND r."reason"=NEW."reason"
          AND r.created_at_unix=NEW.created_at_unix
    ) THEN RAISE(IGNORE) END;
    SELECT CASE WHEN EXISTS (
        SELECT 1 FROM emi_payment_allocation_reversals r WHERE r.reversal_id=NEW.reversal_id
    ) THEN RAISE(ABORT, 'emi_reversal_id_reused_with_different_payload') END;
    SELECT CASE WHEN NOT EXISTS (
        SELECT 1 FROM emi_payment_allocations a
        WHERE a.user_id=NEW.user_id AND a.allocation_id=NEW.allocation_id
    ) THEN RAISE(ABORT, 'emi_allocation_missing') END;
    SELECT CASE WHEN NEW.amount_minor > (
        SELECT a.amount_minor - COALESCE((SELECT SUM(r.amount_minor)
          FROM emi_payment_allocation_reversals r WHERE r.allocation_id = a.allocation_id), 0)
        FROM emi_payment_allocations a
        WHERE a.user_id = NEW.user_id AND a.allocation_id = NEW.allocation_id
    ) THEN RAISE(ABORT, 'emi_allocation_over_reversed') END;
    SELECT CASE WHEN NEW.principal_reversed_minor > (
        SELECT a.principal_paid_minor - COALESCE((SELECT SUM(r.principal_reversed_minor)
          FROM emi_payment_allocation_reversals r WHERE r.allocation_id=a.allocation_id),0)
        FROM emi_payment_allocations a WHERE a.user_id=NEW.user_id AND a.allocation_id=NEW.allocation_id
    ) THEN RAISE(ABORT, 'emi_allocation_principal_over_reversed') END;
    SELECT CASE WHEN NEW.interest_reversed_minor > (
        SELECT a.interest_paid_minor - COALESCE((SELECT SUM(r.interest_reversed_minor)
          FROM emi_payment_allocation_reversals r WHERE r.allocation_id=a.allocation_id),0)
        FROM emi_payment_allocations a WHERE a.user_id=NEW.user_id AND a.allocation_id=NEW.allocation_id
    ) THEN RAISE(ABORT, 'emi_allocation_interest_over_reversed') END;
    SELECT CASE WHEN NEW.fees_reversed_minor > (
        SELECT a.fees_paid_minor - COALESCE((SELECT SUM(r.fees_reversed_minor)
          FROM emi_payment_allocation_reversals r WHERE r.allocation_id=a.allocation_id),0)
        FROM emi_payment_allocations a WHERE a.user_id=NEW.user_id AND a.allocation_id=NEW.allocation_id
    ) THEN RAISE(ABORT, 'emi_allocation_fee_over_reversed') END;
END;

CREATE TRIGGER local_emi_reversal_revision
AFTER INSERT ON emi_payment_allocation_reversals
BEGIN
    UPDATE emi_installments SET updated_at_unix = MAX(updated_at_unix, NEW.created_at_unix)
    WHERE id = (SELECT installment_id FROM emi_payment_allocations WHERE allocation_id = NEW.allocation_id)
      AND user_id = NEW.user_id;
    UPDATE emi_accounts SET updated_at_unix = MAX(updated_at_unix, NEW.created_at_unix)
    WHERE id = (SELECT account_id FROM emi_payment_allocations WHERE allocation_id = NEW.allocation_id)
      AND user_id = NEW.user_id;
END;
CREATE TRIGGER local_emi_reversal_immutable_update
BEFORE UPDATE ON emi_payment_allocation_reversals
BEGIN SELECT RAISE(ABORT, 'emi_audit_records_are_append_only'); END;
CREATE TRIGGER local_emi_reversal_immutable_delete
BEFORE DELETE ON emi_payment_allocation_reversals
BEGIN SELECT RAISE(ABORT, 'emi_audit_records_are_append_only'); END;
CREATE TRIGGER local_emi_principal_adjustment_immutable_update
BEFORE UPDATE ON emi_principal_adjustments
BEGIN SELECT RAISE(ABORT, 'emi_audit_records_are_append_only'); END;
CREATE TRIGGER local_emi_principal_adjustment_immutable_delete
BEFORE DELETE ON emi_principal_adjustments
BEGIN SELECT RAISE(ABORT, 'emi_audit_records_are_append_only'); END;

CREATE TRIGGER local_emi_installment_commitment_amount
AFTER UPDATE OF total_due_minor ON emi_installments
WHEN NEW.total_due_minor <> OLD.total_due_minor
BEGIN
    UPDATE emi_budget_commitments
    SET amount_minor = NEW.total_due_minor,
        revision = revision + 1,
        updated_at_unix = MAX(updated_at_unix, NEW.updated_at_unix)
    WHERE installment_id = NEW.id AND user_id = NEW.user_id;
END;
