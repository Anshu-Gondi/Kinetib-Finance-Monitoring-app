-- Phase 2B: replay-safe, auditable principal-prepayment schedule replacement.
-- Old installment and budget rows are deactivated, not deleted.

ALTER TABLE emi_schedule_revisions
    ADD COLUMN request_hash BLOB
        CHECK (request_hash IS NULL OR length(request_hash) = 32);

ALTER TABLE emi_schedule_revisions
    ADD COLUMN source_allocation_id TEXT
        CHECK (
            source_allocation_id IS NULL
            OR (length(source_allocation_id) = 36
                AND source_allocation_id = lower(source_allocation_id)
                AND source_allocation_id <> '00000000-0000-0000-0000-000000000000')
        );

CREATE UNIQUE INDEX uq_local_emi_schedule_revisions_source_allocation
    ON emi_schedule_revisions (user_id, source_allocation_id)
    WHERE source_allocation_id IS NOT NULL;

CREATE TRIGGER local_emi_schedule_revisions_prepayment_request_validate
BEFORE INSERT ON emi_schedule_revisions
WHEN NEW.change_kind = 'prepayment'
 AND (
    NEW.request_hash IS NULL
    OR length(NEW.request_hash) <> 32
    OR NEW.source_allocation_id IS NULL
    OR NOT EXISTS (
        SELECT 1
        FROM emi_principal_adjustments p
        WHERE p.user_id = NEW.user_id
          AND p.account_id = NEW.account_id
          AND p.allocation_id = NEW.source_allocation_id
          AND p.effective_installment = NEW.effective_installment
    )
 )
BEGIN
    SELECT RAISE(ABORT, 'emi_prepayment_schedule_revision_requires_matching_audit_allocation');
END;


-- Record every principal allocation included in the balance used by this
-- schedule revision. This allows later reversals of newer payments while
-- protecting the historical principal basis of prior recasts.
CREATE TABLE emi_schedule_recast_basis_allocations (
    user_id INTEGER NOT NULL,
    account_id INTEGER NOT NULL,
    schedule_revision INTEGER NOT NULL CHECK (schedule_revision > 0),
    allocation_id TEXT NOT NULL,
    principal_paid_minor INTEGER NOT NULL CHECK (principal_paid_minor > 0),
    principal_reversed_minor INTEGER NOT NULL CHECK (principal_reversed_minor >= 0),
    net_principal_minor INTEGER NOT NULL CHECK (net_principal_minor >= 0),
    CHECK (principal_reversed_minor <= principal_paid_minor),
    CHECK (net_principal_minor = principal_paid_minor - principal_reversed_minor),
    PRIMARY KEY (user_id, account_id, schedule_revision, allocation_id),
    FOREIGN KEY (user_id, account_id, schedule_revision)
        REFERENCES emi_schedule_revisions (user_id, account_id, schedule_revision)
        ON DELETE RESTRICT,
    FOREIGN KEY (allocation_id)
        REFERENCES emi_payment_allocations (allocation_id) ON DELETE RESTRICT
);
CREATE INDEX idx_local_emi_recast_basis_allocation
    ON emi_schedule_recast_basis_allocations (user_id, allocation_id);

CREATE TRIGGER local_emi_recast_basis_validate
BEFORE INSERT ON emi_schedule_recast_basis_allocations
WHEN NOT EXISTS (
    SELECT 1 FROM emi_payment_allocations a
     WHERE a.user_id=NEW.user_id AND a.account_id=NEW.account_id
       AND a.allocation_id=NEW.allocation_id
       AND a.principal_paid_minor=NEW.principal_paid_minor
       AND NEW.principal_reversed_minor = COALESCE((
           SELECT SUM(r.principal_reversed_minor)
             FROM emi_payment_allocation_reversals r
            WHERE r.user_id=NEW.user_id AND r.allocation_id=NEW.allocation_id
       ),0)
)
BEGIN SELECT RAISE(ABORT, 'emi_recast_basis_allocation_mismatch'); END;

CREATE TRIGGER local_emi_recast_basis_immutable_update
BEFORE UPDATE ON emi_schedule_recast_basis_allocations
BEGIN SELECT RAISE(ABORT, 'emi_recast_basis_is_append_only'); END;
CREATE TRIGGER local_emi_recast_basis_immutable_delete
BEFORE DELETE ON emi_schedule_recast_basis_allocations
BEGIN SELECT RAISE(ABORT, 'emi_recast_basis_is_append_only'); END;

-- SQLite serializes writers. A principal reversal after recast is blocked only
-- when its allocation was captured in a schedule's basis snapshot.
CREATE TRIGGER local_emi_recast_guard_principal_reversal
BEFORE INSERT ON emi_payment_allocation_reversals
WHEN NEW.principal_reversed_minor > 0 AND EXISTS (
    SELECT 1 FROM emi_schedule_recast_basis_allocations b
     WHERE b.user_id=NEW.user_id AND b.allocation_id=NEW.allocation_id
)
BEGIN
    SELECT RAISE(ABORT, 'emi_recast_principal_reversal_requires_compensating_schedule');
END;

-- Local revision bump triggers are AFTER UPDATE; prevent signed overflow before
-- the update starts so the revision invariants remain integer-exact.
CREATE TRIGGER local_emi_accounts_revision_overflow
BEFORE UPDATE ON emi_accounts
WHEN OLD.revision = 9223372036854775807
BEGIN SELECT RAISE(ABORT, 'emi_account_revision_overflow'); END;
CREATE TRIGGER local_emi_installments_revision_overflow
BEFORE UPDATE ON emi_installments
WHEN OLD.revision = 9223372036854775807
BEGIN SELECT RAISE(ABORT, 'emi_installment_revision_overflow'); END;
CREATE TRIGGER local_emi_budget_commitments_revision_overflow
BEFORE UPDATE ON emi_budget_commitments
WHEN OLD.revision = 9223372036854775807
BEGIN SELECT RAISE(ABORT, 'emi_budget_commitment_revision_overflow'); END;
