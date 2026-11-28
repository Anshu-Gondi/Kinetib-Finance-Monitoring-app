-- Phase 2B: replay-safe, auditable principal-prepayment schedule replacement.
-- Existing schedule revisions remain append-only; old installments and budget
-- commitments are deactivated, never deleted or rewritten into new identities.

ALTER TABLE public.emi_schedule_revisions
    ADD COLUMN request_hash BYTEA
        CHECK (request_hash IS NULL OR octet_length(request_hash) = 32),
    ADD COLUMN source_allocation_id UUID;

ALTER TABLE public.emi_schedule_revisions
    ADD CONSTRAINT emi_schedule_revisions_source_allocation_fk
        FOREIGN KEY (source_allocation_id)
        REFERENCES public.emi_payment_allocations (allocation_id)
        ON DELETE RESTRICT,
    ADD CONSTRAINT emi_schedule_revisions_prepayment_request_check
        CHECK (
            change_kind <> 'prepayment'
            OR (request_hash IS NOT NULL AND source_allocation_id IS NOT NULL)
        ) NOT VALID;

CREATE UNIQUE INDEX uq_emi_schedule_revisions_source_allocation
    ON public.emi_schedule_revisions (user_id, source_allocation_id)
    WHERE source_allocation_id IS NOT NULL;

COMMENT ON COLUMN public.emi_schedule_revisions.request_hash IS
    'SHA-256 fingerprint of the complete immutable schedule-recast request; NULL for legacy/initial revisions.';
COMMENT ON COLUMN public.emi_schedule_revisions.source_allocation_id IS
    'Principal-prepayment allocation which caused this schedule revision; NULL for non-prepayment revisions.';

-- A prepayment which has already funded a replacement schedule cannot be
-- reversed in isolation: doing so would increase principal without rebuilding
-- the active schedule. Lock the account before the existing reversal validator
-- runs. This serializes a concurrent reversal against schedule recasting.
CREATE TABLE public.emi_schedule_recast_basis_allocations (
    user_id BIGINT NOT NULL,
    account_id BIGINT NOT NULL,
    schedule_revision BIGINT NOT NULL CHECK (schedule_revision > 0),
    allocation_id UUID NOT NULL,
    principal_paid_minor BIGINT NOT NULL CHECK (principal_paid_minor > 0),
    principal_reversed_minor BIGINT NOT NULL CHECK (principal_reversed_minor >= 0),
    net_principal_minor BIGINT NOT NULL CHECK (net_principal_minor >= 0),
    CHECK (principal_reversed_minor <= principal_paid_minor),
    CHECK (net_principal_minor = principal_paid_minor - principal_reversed_minor),
    PRIMARY KEY (user_id, account_id, schedule_revision, allocation_id),
    FOREIGN KEY (user_id, account_id, schedule_revision)
        REFERENCES public.emi_schedule_revisions (user_id, account_id, schedule_revision)
        ON DELETE RESTRICT,
    FOREIGN KEY (allocation_id)
        REFERENCES public.emi_payment_allocations (allocation_id) ON DELETE RESTRICT
);
CREATE INDEX idx_emi_recast_basis_allocation
    ON public.emi_schedule_recast_basis_allocations (user_id, allocation_id);

CREATE FUNCTION public.kinetib_emi_recast_basis_validate()
RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE
    allocation_row public.emi_payment_allocations%ROWTYPE;
    reversed_principal BIGINT;
BEGIN
    SELECT * INTO allocation_row
      FROM public.emi_payment_allocations
     WHERE user_id = NEW.user_id
       AND account_id = NEW.account_id
       AND allocation_id = NEW.allocation_id;
    IF NOT FOUND OR allocation_row.principal_paid_minor <> NEW.principal_paid_minor THEN
        RAISE EXCEPTION 'emi_recast_basis_allocation_mismatch' USING ERRCODE = '23514';
    END IF;
    SELECT COALESCE(SUM(principal_reversed_minor), 0)
      INTO reversed_principal
      FROM public.emi_payment_allocation_reversals
     WHERE user_id = NEW.user_id AND allocation_id = NEW.allocation_id;
    IF reversed_principal <> NEW.principal_reversed_minor THEN
        RAISE EXCEPTION 'emi_recast_basis_reversal_mismatch' USING ERRCODE = '23514';
    END IF;
    RETURN NEW;
END;
$$;
CREATE TRIGGER trg_emi_recast_basis_validate
BEFORE INSERT ON public.emi_schedule_recast_basis_allocations
FOR EACH ROW EXECUTE FUNCTION public.kinetib_emi_recast_basis_validate();

CREATE FUNCTION public.kinetib_emi_recast_basis_immutable()
RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    RAISE EXCEPTION 'emi_recast_basis_is_append_only' USING ERRCODE = '55000';
END;
$$;
CREATE TRIGGER trg_emi_recast_basis_immutable
BEFORE UPDATE OR DELETE ON public.emi_schedule_recast_basis_allocations
FOR EACH ROW EXECUTE FUNCTION public.kinetib_emi_recast_basis_immutable();

-- A reversal of principal used in a schedule-recast basis would invalidate the
-- resulting amortization. Lock the account before insert so a concurrent recast
-- either observes the committed reversal or commits its basis before this guard.
CREATE FUNCTION public.kinetib_emi_guard_recast_principal_reversal()
RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE
    allocation_row public.emi_payment_allocations%ROWTYPE;
BEGIN
    IF NEW.principal_reversed_minor <= 0 THEN
        RETURN NEW;
    END IF;

    SELECT * INTO allocation_row
      FROM public.emi_payment_allocations
     WHERE user_id = NEW.user_id AND allocation_id = NEW.allocation_id
     FOR UPDATE;
    IF NOT FOUND THEN
        RAISE EXCEPTION 'emi_allocation_missing' USING ERRCODE = '23503';
    END IF;

    PERFORM 1
      FROM public.emi_accounts
     WHERE user_id = allocation_row.user_id AND id = allocation_row.account_id
     FOR UPDATE;
    IF NOT FOUND THEN
        RAISE EXCEPTION 'emi_account_missing' USING ERRCODE = '23503';
    END IF;

    IF EXISTS (
        SELECT 1 FROM public.emi_schedule_recast_basis_allocations b
         WHERE b.user_id = NEW.user_id AND b.allocation_id = NEW.allocation_id
    ) THEN
        RAISE EXCEPTION 'emi_recast_principal_reversal_requires_compensating_schedule'
            USING ERRCODE = '23514';
    END IF;
    RETURN NEW;
END;
$$;

-- PostgreSQL executes same-kind triggers alphabetically. The 'a_' prefix makes
-- this account-lock/basis check run before the existing reversal validator.
CREATE TRIGGER a_emi_recast_guard_principal_reversal
BEFORE INSERT ON public.emi_payment_allocation_reversals
FOR EACH ROW EXECUTE FUNCTION public.kinetib_emi_guard_recast_principal_reversal();

COMMENT ON FUNCTION public.kinetib_emi_guard_recast_principal_reversal() IS
    'Serializes principal reversals with schedule recasting and blocks reversal of any allocation captured in an immutable recast principal-basis snapshot.';
