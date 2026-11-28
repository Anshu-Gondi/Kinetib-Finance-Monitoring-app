-- Kinetib EMI persistence foundation.
-- Additive only: no loan is inferred from transactions and no existing
-- transaction or budget row is rewritten. All values are integer minor units.

CREATE UNIQUE INDEX IF NOT EXISTS uq_budget_allocations_owner_id
    ON public.budget_allocations (user_id, id);

CREATE TABLE public.emi_accounts (
    id BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    user_id BIGINT NOT NULL REFERENCES public.users(id) ON DELETE CASCADE,
    sync_id UUID NOT NULL DEFAULT gen_random_uuid()
        CHECK (sync_id <> '00000000-0000-0000-0000-000000000000'::uuid),
    create_request_hash BYTEA NOT NULL CHECK (octet_length(create_request_hash) = 32),
    revision BIGINT NOT NULL DEFAULT 1 CHECK (revision > 0),
    schedule_revision BIGINT NOT NULL DEFAULT 1 CHECK (schedule_revision > 0),
    loan_kind SMALLINT NOT NULL CHECK (loan_kind IN (1, 2, 3, 4, 5, 6, 255)),
    currency_code TEXT NOT NULL CHECK (currency_code ~ '^[A-Z]{3}$'),
    minor_unit_exponent SMALLINT NOT NULL CHECK (minor_unit_exponent BETWEEN 0 AND 3),
    principal_minor BIGINT NOT NULL CHECK (principal_minor > 0),
    annual_rate_bps INTEGER NOT NULL CHECK (annual_rate_bps BETWEEN 0 AND 100000),
    apr_bps INTEGER NULL CHECK (apr_bps IS NULL OR apr_bps BETWEEN 0 AND 100000),
    rate_behavior SMALLINT NOT NULL CHECK (rate_behavior IN (1, 2)),
    benchmark SMALLINT NOT NULL CHECK (benchmark IN (0, 1, 2)),
    interest_method SMALLINT NOT NULL CHECK (interest_method BETWEEN 1 AND 5),
    compounds_per_year SMALLINT NOT NULL CHECK (
        interest_method <> 2 OR compounds_per_year IN (1, 2, 4, 12)
    ),
    tenure_months SMALLINT NOT NULL CHECK (tenure_months BETWEEN 1 AND 600),
    upfront_fee_minor BIGINT NOT NULL CHECK (upfront_fee_minor >= 0),
    monthly_fee_minor BIGINT NOT NULL CHECK (monthly_fee_minor >= 0),
    first_due_epoch_day BIGINT NOT NULL,
    is_active BOOLEAN NOT NULL DEFAULT TRUE,
    created_at_unix BIGINT NOT NULL CHECK (created_at_unix >= 0),
    updated_at_unix BIGINT NOT NULL CHECK (updated_at_unix >= created_at_unix),
    UNIQUE (user_id, id),
    UNIQUE (user_id, sync_id)
);

CREATE INDEX idx_emi_accounts_owner_active
    ON public.emi_accounts (user_id, is_active, created_at_unix DESC, id DESC);

CREATE TABLE public.emi_rate_resets (
    user_id BIGINT NOT NULL,
    account_id BIGINT NOT NULL,
    effective_installment SMALLINT NOT NULL CHECK (effective_installment BETWEEN 2 AND 600),
    annual_rate_bps INTEGER NOT NULL CHECK (annual_rate_bps BETWEEN 0 AND 100000),
    updated_at_unix BIGINT NOT NULL CHECK (updated_at_unix >= 0),
    PRIMARY KEY (account_id, effective_installment),
    FOREIGN KEY (user_id, account_id)
        REFERENCES public.emi_accounts (user_id, id) ON DELETE CASCADE
);

-- Immutable user-entered rate-change audit. Current rate_resets may be replaced
-- when a schedule is revised; the history is never rewritten.
CREATE TABLE public.emi_rate_history (
    event_id UUID PRIMARY KEY DEFAULT gen_random_uuid()
        CHECK (event_id <> '00000000-0000-0000-0000-000000000000'::uuid),
    user_id BIGINT NOT NULL,
    account_id BIGINT NOT NULL,
    effective_installment SMALLINT NOT NULL CHECK (effective_installment BETWEEN 1 AND 600),
    annual_rate_bps INTEGER NOT NULL CHECK (annual_rate_bps BETWEEN 0 AND 100000),
    event_kind TEXT NOT NULL CHECK (event_kind IN ('initial_rate', 'rate_reset', 'rate_revision')),
    recorded_at_unix BIGINT NOT NULL CHECK (recorded_at_unix >= 0),
    FOREIGN KEY (user_id, account_id)
        REFERENCES public.emi_accounts (user_id, id) ON DELETE CASCADE
);
CREATE INDEX idx_emi_rate_history_owner_account_time
    ON public.emi_rate_history (user_id, account_id, recorded_at_unix, effective_installment);

CREATE TABLE public.emi_installments (
    id BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    user_id BIGINT NOT NULL,
    account_id BIGINT NOT NULL,
    sync_id UUID NOT NULL DEFAULT gen_random_uuid()
        CHECK (sync_id <> '00000000-0000-0000-0000-000000000000'::uuid),
    revision BIGINT NOT NULL DEFAULT 1 CHECK (revision > 0),
    schedule_revision BIGINT NOT NULL CHECK (schedule_revision > 0),
    installment_number SMALLINT NOT NULL CHECK (installment_number BETWEEN 1 AND 600),
    due_epoch_day BIGINT NOT NULL,
    annual_rate_bps INTEGER NOT NULL CHECK (annual_rate_bps BETWEEN 0 AND 100000),
    principal_due_minor BIGINT NOT NULL CHECK (principal_due_minor >= 0),
    interest_due_minor BIGINT NOT NULL CHECK (interest_due_minor >= 0),
    fees_due_minor BIGINT NOT NULL CHECK (fees_due_minor >= 0),
    total_due_minor BIGINT NOT NULL CHECK (total_due_minor >= 0),
    remaining_principal_minor BIGINT NOT NULL CHECK (remaining_principal_minor >= 0),
    is_active BOOLEAN NOT NULL DEFAULT TRUE,
    created_at_unix BIGINT NOT NULL CHECK (created_at_unix >= 0),
    updated_at_unix BIGINT NOT NULL CHECK (updated_at_unix >= created_at_unix),
    CHECK (principal_due_minor + interest_due_minor + fees_due_minor = total_due_minor),
    UNIQUE (user_id, id),
    UNIQUE (user_id, sync_id),
    UNIQUE (account_id, schedule_revision, installment_number),
    FOREIGN KEY (user_id, account_id)
        REFERENCES public.emi_accounts (user_id, id) ON DELETE CASCADE
);
CREATE INDEX idx_emi_installments_owner_due
    ON public.emi_installments (user_id, is_active, due_epoch_day, account_id, installment_number);

-- Each replacement schedule is a new immutable revision. Old installment rows
-- retain their stable IDs and are deactivated rather than overwritten.
CREATE TABLE public.emi_schedule_revisions (
    revision_id UUID PRIMARY KEY CHECK (revision_id <> '00000000-0000-0000-0000-000000000000'::uuid),
    user_id BIGINT NOT NULL,
    account_id BIGINT NOT NULL,
    schedule_revision BIGINT NOT NULL CHECK (schedule_revision > 0),
    request_id UUID NOT NULL CHECK (request_id <> '00000000-0000-0000-0000-000000000000'::uuid),
    change_kind TEXT NOT NULL CHECK (change_kind IN ('initial', 'rate_change', 'prepayment', 'manual_restructure')),
    effective_installment SMALLINT NOT NULL CHECK (effective_installment BETWEEN 1 AND 600),
    principal_basis_minor BIGINT NOT NULL CHECK (principal_basis_minor > 0),
    tenure_months SMALLINT NOT NULL CHECK (tenure_months BETWEEN 1 AND 600),
    first_due_epoch_day BIGINT NOT NULL,
    recorded_at_unix BIGINT NOT NULL CHECK (recorded_at_unix >= 0),
    UNIQUE (user_id, account_id, schedule_revision),
    UNIQUE (user_id, request_id),
    FOREIGN KEY (user_id, account_id)
        REFERENCES public.emi_accounts (user_id, id) ON DELETE CASCADE
);
CREATE INDEX idx_emi_schedule_revisions_account_time
    ON public.emi_schedule_revisions (user_id, account_id, schedule_revision);

-- A payment source is explicitly confirmed by the user. The existing
-- transactions table has no currency column, so this table records the
-- currency/scale confirmed by the user when linking that transaction.
CREATE TABLE public.emi_payment_sources (
    user_id BIGINT NOT NULL,
    transaction_sync_id UUID NOT NULL
        CHECK (transaction_sync_id <> '00000000-0000-0000-0000-000000000000'::uuid),
    currency_code TEXT NOT NULL CHECK (currency_code ~ '^[A-Z]{3}$'),
    minor_unit_exponent SMALLINT NOT NULL CHECK (minor_unit_exponent BETWEEN 0 AND 3),
    source_amount_minor BIGINT NOT NULL CHECK (source_amount_minor > 0),
    confirmed_at_unix BIGINT NOT NULL CHECK (confirmed_at_unix >= 0),
    PRIMARY KEY (user_id, transaction_sync_id),
    FOREIGN KEY (user_id, transaction_sync_id)
        REFERENCES public.transactions (user_id, sync_id) ON DELETE RESTRICT
);

CREATE TABLE public.emi_payment_allocations (
    allocation_id UUID PRIMARY KEY
        CHECK (allocation_id <> '00000000-0000-0000-0000-000000000000'::uuid),
    user_id BIGINT NOT NULL,
    account_id BIGINT NOT NULL,
    installment_id BIGINT NULL,
    transaction_sync_id UUID NOT NULL,
    allocation_kind TEXT NOT NULL CHECK (allocation_kind IN ('installment', 'principal_prepayment')),
    effective_installment SMALLINT NOT NULL CHECK (effective_installment BETWEEN 1 AND 600),
    amount_minor BIGINT NOT NULL CHECK (amount_minor > 0),
    principal_paid_minor BIGINT NOT NULL CHECK (principal_paid_minor >= 0),
    interest_paid_minor BIGINT NOT NULL CHECK (interest_paid_minor >= 0),
    fees_paid_minor BIGINT NOT NULL CHECK (fees_paid_minor >= 0),
    created_at_unix BIGINT NOT NULL CHECK (created_at_unix >= 0),
    CHECK (principal_paid_minor + interest_paid_minor + fees_paid_minor = amount_minor),
    FOREIGN KEY (user_id, account_id)
        REFERENCES public.emi_accounts (user_id, id) ON DELETE RESTRICT,
    FOREIGN KEY (user_id, installment_id)
        REFERENCES public.emi_installments (user_id, id) ON DELETE RESTRICT,
    FOREIGN KEY (user_id, transaction_sync_id)
        REFERENCES public.emi_payment_sources (user_id, transaction_sync_id) ON DELETE RESTRICT,
    CHECK (
        (allocation_kind = 'installment' AND installment_id IS NOT NULL)
        OR (allocation_kind = 'principal_prepayment' AND installment_id IS NULL)
    )
);
CREATE INDEX idx_emi_payment_allocations_owner_account
    ON public.emi_payment_allocations (user_id, account_id, created_at_unix, allocation_id);
CREATE INDEX idx_emi_payment_allocations_source
    ON public.emi_payment_allocations (user_id, transaction_sync_id);
CREATE INDEX idx_emi_payment_allocations_installment
    ON public.emi_payment_allocations (user_id, installment_id)
    WHERE installment_id IS NOT NULL;

CREATE TABLE public.emi_payment_allocation_reversals (
    reversal_id UUID PRIMARY KEY
        CHECK (reversal_id <> '00000000-0000-0000-0000-000000000000'::uuid),
    user_id BIGINT NOT NULL,
    allocation_id UUID NOT NULL,
    amount_minor BIGINT NOT NULL CHECK (amount_minor > 0),
    principal_reversed_minor BIGINT NOT NULL CHECK (principal_reversed_minor >= 0),
    interest_reversed_minor BIGINT NOT NULL CHECK (interest_reversed_minor >= 0),
    fees_reversed_minor BIGINT NOT NULL CHECK (fees_reversed_minor >= 0),
    CHECK (principal_reversed_minor + interest_reversed_minor + fees_reversed_minor = amount_minor),
    reason TEXT NOT NULL CHECK (octet_length(reason) BETWEEN 1 AND 256),
    created_at_unix BIGINT NOT NULL CHECK (created_at_unix >= 0),
    FOREIGN KEY (allocation_id)
        REFERENCES public.emi_payment_allocations (allocation_id) ON DELETE RESTRICT
);
CREATE INDEX idx_emi_allocation_reversals_owner_allocation
    ON public.emi_payment_allocation_reversals (user_id, allocation_id);

-- Principal prepayments are represented by immutable adjustment events linked
-- to the underlying payment allocation. Reversals are separate events above.
CREATE TABLE public.emi_principal_adjustments (
    adjustment_id UUID PRIMARY KEY
        CHECK (adjustment_id <> '00000000-0000-0000-0000-000000000000'::uuid),
    user_id BIGINT NOT NULL,
    account_id BIGINT NOT NULL,
    allocation_id UUID NOT NULL UNIQUE,
    amount_minor BIGINT NOT NULL CHECK (amount_minor > 0),
    effective_installment SMALLINT NOT NULL CHECK (effective_installment BETWEEN 1 AND 600),
    created_at_unix BIGINT NOT NULL CHECK (created_at_unix >= 0),
    FOREIGN KEY (user_id, account_id)
        REFERENCES public.emi_accounts (user_id, id) ON DELETE RESTRICT,
    FOREIGN KEY (allocation_id)
        REFERENCES public.emi_payment_allocations (allocation_id) ON DELETE RESTRICT
);

-- A planned commitment points to a real budget allocation and an installment.
-- Payment allocations reduce the outstanding planned amount; the linked real
-- transaction remains part of actual spending and is never copied as spending.
CREATE TABLE public.emi_budget_commitments (
    user_id BIGINT NOT NULL,
    account_id BIGINT NOT NULL,
    installment_id BIGINT NOT NULL,
    budget_id BIGINT NOT NULL,
    -- Existing budget amounts are stored at a fixed 1/100 scale. The caller
    -- must obtain explicit user confirmation that this is the budget currency.
    currency_code TEXT NOT NULL CHECK (currency_code ~ '^[A-Z]{3}$'),
    minor_unit_exponent SMALLINT NOT NULL CHECK (minor_unit_exponent = 2),
    amount_minor BIGINT NOT NULL CHECK (amount_minor >= 0),
    is_active BOOLEAN NOT NULL DEFAULT TRUE,
    revision BIGINT NOT NULL DEFAULT 1 CHECK (revision > 0),
    updated_at_unix BIGINT NOT NULL CHECK (updated_at_unix >= 0),
    PRIMARY KEY (installment_id),
    FOREIGN KEY (user_id, account_id)
        REFERENCES public.emi_accounts (user_id, id) ON DELETE RESTRICT,
    FOREIGN KEY (user_id, installment_id)
        REFERENCES public.emi_installments (user_id, id) ON DELETE RESTRICT,
    FOREIGN KEY (user_id, budget_id)
        REFERENCES public.budget_allocations (user_id, id) ON DELETE RESTRICT
);
CREATE INDEX idx_emi_budget_commitments_budget
    ON public.emi_budget_commitments (user_id, budget_id, is_active, installment_id);

CREATE FUNCTION public.kinetib_emi_validate_budget_currency()
RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE
    account_currency TEXT;
    account_exponent SMALLINT;
    conflicting_currency TEXT;
BEGIN
    SELECT currency_code, minor_unit_exponent
      INTO account_currency, account_exponent
      FROM public.emi_accounts
     WHERE user_id = NEW.user_id AND id = NEW.account_id;
    IF NOT FOUND OR account_currency <> NEW.currency_code
       OR account_exponent <> NEW.minor_unit_exponent OR NEW.minor_unit_exponent <> 2 THEN
        RAISE EXCEPTION 'emi_budget_currency_confirmation_mismatch' USING ERRCODE = '23514';
    END IF;
    SELECT MIN(currency_code) INTO conflicting_currency
      FROM public.emi_budget_commitments
     WHERE user_id = NEW.user_id AND budget_id = NEW.budget_id
       AND is_active = TRUE AND installment_id <> NEW.installment_id;
    IF conflicting_currency IS NOT NULL AND conflicting_currency <> NEW.currency_code THEN
        RAISE EXCEPTION 'emi_budget_currency_conflict' USING ERRCODE = '23514';
    END IF;
    RETURN NEW;
END;
$$;
CREATE TRIGGER trg_emi_budget_currency_validate
BEFORE INSERT OR UPDATE OF user_id, account_id, installment_id, budget_id, currency_code, minor_unit_exponent
ON public.emi_budget_commitments
FOR EACH ROW EXECUTE FUNCTION public.kinetib_emi_validate_budget_currency();

CREATE FUNCTION public.kinetib_emi_guard_revision()
RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF NEW.user_id IS DISTINCT FROM OLD.user_id
       OR NEW.sync_id IS DISTINCT FROM OLD.sync_id THEN
        RAISE EXCEPTION 'emi_record_identity_is_immutable' USING ERRCODE = '22000';
    END IF;
    IF OLD.revision = 9223372036854775807 THEN
        RAISE EXCEPTION 'emi_record_revision_overflow' USING ERRCODE = '22003';
    END IF;
    NEW.revision := OLD.revision + 1;
    RETURN NEW;
END;
$$;
CREATE TRIGGER trg_emi_accounts_revision
BEFORE UPDATE ON public.emi_accounts
FOR EACH ROW EXECUTE FUNCTION public.kinetib_emi_guard_revision();
CREATE TRIGGER trg_emi_installments_revision
BEFORE UPDATE ON public.emi_installments
FOR EACH ROW EXECUTE FUNCTION public.kinetib_emi_guard_revision();

CREATE FUNCTION public.kinetib_emi_commitment_amount_sync()
RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    UPDATE public.emi_budget_commitments
    SET amount_minor = NEW.total_due_minor,
        updated_at_unix = GREATEST(updated_at_unix, NEW.updated_at_unix)
    WHERE user_id = NEW.user_id AND installment_id = NEW.id
      AND amount_minor IS DISTINCT FROM NEW.total_due_minor;
    RETURN NEW;
END;
$$;
CREATE TRIGGER trg_emi_installment_commitment_amount
AFTER UPDATE OF total_due_minor ON public.emi_installments
FOR EACH ROW EXECUTE FUNCTION public.kinetib_emi_commitment_amount_sync();

CREATE FUNCTION public.kinetib_emi_budget_commitment_revision()
RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF OLD.revision = 9223372036854775807 THEN
        RAISE EXCEPTION 'emi_budget_commitment_revision_overflow' USING ERRCODE = '22003';
    END IF;
    NEW.revision := OLD.revision + 1;
    RETURN NEW;
END;
$$;
CREATE TRIGGER trg_emi_budget_commitment_revision
BEFORE UPDATE ON public.emi_budget_commitments
FOR EACH ROW EXECUTE FUNCTION public.kinetib_emi_budget_commitment_revision();

CREATE FUNCTION public.kinetib_emi_validate_payment_source()
RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE
    tx_price DOUBLE PRECISION;
    expected_minor NUMERIC;
BEGIN
    SELECT price INTO tx_price
    FROM public.transactions
    WHERE user_id = NEW.user_id AND sync_id = NEW.transaction_sync_id;
    IF NOT FOUND OR tx_price >= 0 OR tx_price IS NULL OR tx_price = 'NaN'::double precision
       OR tx_price = 'Infinity'::double precision OR tx_price = '-Infinity'::double precision THEN
        RAISE EXCEPTION 'emi_payment_source_must_be_an_expense_transaction' USING ERRCODE = '23514';
    END IF;
    expected_minor := ROUND(ABS(tx_price::numeric) * POWER(10::numeric, NEW.minor_unit_exponent));
    IF expected_minor <> NEW.source_amount_minor::numeric THEN
        RAISE EXCEPTION 'emi_payment_source_amount_mismatch' USING ERRCODE = '23514';
    END IF;
    RETURN NEW;
END;
$$;
CREATE TRIGGER trg_emi_payment_source_validate
BEFORE INSERT ON public.emi_payment_sources
FOR EACH ROW EXECUTE FUNCTION public.kinetib_emi_validate_payment_source();

CREATE FUNCTION public.kinetib_emi_guard_linked_transaction_amount()
RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF NEW.price IS DISTINCT FROM OLD.price AND EXISTS (
        SELECT 1 FROM public.emi_payment_sources s
        WHERE s.user_id = OLD.user_id AND s.transaction_sync_id = OLD.sync_id
    ) THEN
        RAISE EXCEPTION 'emi_linked_transaction_amount_is_immutable' USING ERRCODE = '55000';
    END IF;
    RETURN NEW;
END;
$$;
CREATE TRIGGER trg_emi_linked_transaction_amount_immutable
BEFORE UPDATE OF price ON public.transactions
FOR EACH ROW EXECUTE FUNCTION public.kinetib_emi_guard_linked_transaction_amount();

CREATE FUNCTION public.kinetib_emi_validate_payment_allocation()
RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE
    source_row public.emi_payment_sources%ROWTYPE;
    account_row public.emi_accounts%ROWTYPE;
    installment_row public.emi_installments%ROWTYPE;
    existing_row public.emi_payment_allocations%ROWTYPE;
    allocated BIGINT;
    reversed BIGINT;
BEGIN
    SELECT * INTO existing_row
    FROM public.emi_payment_allocations
    WHERE allocation_id = NEW.allocation_id
    FOR UPDATE;
    IF FOUND THEN
        IF existing_row.user_id = NEW.user_id
           AND existing_row.account_id = NEW.account_id
           AND existing_row.installment_id IS NOT DISTINCT FROM NEW.installment_id
           AND existing_row.transaction_sync_id = NEW.transaction_sync_id
           AND existing_row.allocation_kind = NEW.allocation_kind
           AND existing_row.effective_installment = NEW.effective_installment
           AND existing_row.amount_minor = NEW.amount_minor
           AND existing_row.principal_paid_minor = NEW.principal_paid_minor
           AND existing_row.interest_paid_minor = NEW.interest_paid_minor
           AND existing_row.fees_paid_minor = NEW.fees_paid_minor
           AND existing_row.created_at_unix = NEW.created_at_unix THEN
            RETURN NULL;
        END IF;
        RAISE EXCEPTION 'emi_allocation_id_reused_with_different_payload' USING ERRCODE = '23505';
    END IF;

    SELECT * INTO source_row
    FROM public.emi_payment_sources
    WHERE user_id = NEW.user_id AND transaction_sync_id = NEW.transaction_sync_id
    FOR UPDATE;
    IF NOT FOUND THEN
        RAISE EXCEPTION 'emi_payment_source_missing' USING ERRCODE = '23503';
    END IF;
    SELECT * INTO account_row
    FROM public.emi_accounts
    WHERE user_id = NEW.user_id AND id = NEW.account_id AND is_active = TRUE
    FOR UPDATE;
    IF NOT FOUND THEN
        RAISE EXCEPTION 'emi_account_missing_or_inactive' USING ERRCODE = '23503';
    END IF;
    IF source_row.currency_code <> account_row.currency_code
       OR source_row.minor_unit_exponent <> account_row.minor_unit_exponent THEN
        RAISE EXCEPTION 'emi_payment_currency_mismatch' USING ERRCODE = '22000';
    END IF;

    SELECT COALESCE(SUM(amount_minor), 0) INTO allocated
    FROM public.emi_payment_allocations
    WHERE user_id = NEW.user_id AND transaction_sync_id = NEW.transaction_sync_id;
    SELECT COALESCE(SUM(amount_minor), 0) INTO reversed
    FROM public.emi_payment_allocation_reversals AS r
    JOIN public.emi_payment_allocations AS a USING (allocation_id)
    WHERE a.user_id = NEW.user_id AND a.transaction_sync_id = NEW.transaction_sync_id;
    IF allocated - reversed + NEW.amount_minor > source_row.source_amount_minor THEN
        RAISE EXCEPTION 'emi_payment_source_overallocated' USING ERRCODE = '23514';
    END IF;

    IF NEW.allocation_kind = 'installment' THEN
        SELECT * INTO installment_row
        FROM public.emi_installments
        WHERE user_id = NEW.user_id AND id = NEW.installment_id
          AND account_id = NEW.account_id AND is_active = TRUE
        FOR UPDATE;
        IF NOT FOUND THEN
            RAISE EXCEPTION 'emi_installment_missing_or_inactive' USING ERRCODE = '23503';
        END IF;
        IF installment_row.installment_number <> NEW.effective_installment THEN
            RAISE EXCEPTION 'emi_installment_number_mismatch' USING ERRCODE = '22000';
        END IF;
        SELECT COALESCE(SUM(amount_minor), 0) INTO allocated
        FROM public.emi_payment_allocations
        WHERE user_id = NEW.user_id AND installment_id = NEW.installment_id;
        SELECT COALESCE(SUM(amount_minor), 0) INTO reversed
        FROM public.emi_payment_allocation_reversals AS r
        JOIN public.emi_payment_allocations AS a USING (allocation_id)
        WHERE a.user_id = NEW.user_id AND a.installment_id = NEW.installment_id;
        IF allocated - reversed + NEW.amount_minor > installment_row.total_due_minor THEN
            RAISE EXCEPTION 'emi_installment_overpaid' USING ERRCODE = '23514';
        END IF;
        SELECT
            COALESCE((SELECT SUM(a.principal_paid_minor) FROM public.emi_payment_allocations a WHERE a.user_id=NEW.user_id AND a.installment_id=NEW.installment_id),0)
            - COALESCE((SELECT SUM(r.principal_reversed_minor) FROM public.emi_payment_allocation_reversals r JOIN public.emi_payment_allocations a USING(allocation_id) WHERE a.user_id=NEW.user_id AND a.installment_id=NEW.installment_id),0)
        INTO allocated;
        IF allocated + NEW.principal_paid_minor > installment_row.principal_due_minor THEN
            RAISE EXCEPTION 'emi_installment_principal_component_overpaid' USING ERRCODE = '23514';
        END IF;
        SELECT
            COALESCE((SELECT SUM(a.interest_paid_minor) FROM public.emi_payment_allocations a WHERE a.user_id=NEW.user_id AND a.installment_id=NEW.installment_id),0)
            - COALESCE((SELECT SUM(r.interest_reversed_minor) FROM public.emi_payment_allocation_reversals r JOIN public.emi_payment_allocations a USING(allocation_id) WHERE a.user_id=NEW.user_id AND a.installment_id=NEW.installment_id),0)
        INTO allocated;
        IF allocated + NEW.interest_paid_minor > installment_row.interest_due_minor THEN
            RAISE EXCEPTION 'emi_installment_interest_component_overpaid' USING ERRCODE = '23514';
        END IF;
        SELECT
            COALESCE((SELECT SUM(a.fees_paid_minor) FROM public.emi_payment_allocations a WHERE a.user_id=NEW.user_id AND a.installment_id=NEW.installment_id),0)
            - COALESCE((SELECT SUM(r.fees_reversed_minor) FROM public.emi_payment_allocation_reversals r JOIN public.emi_payment_allocations a USING(allocation_id) WHERE a.user_id=NEW.user_id AND a.installment_id=NEW.installment_id),0)
        INTO allocated;
        IF allocated + NEW.fees_paid_minor > installment_row.fees_due_minor THEN
            RAISE EXCEPTION 'emi_installment_fee_component_overpaid' USING ERRCODE = '23514';
        END IF;
    ELSE
        IF NEW.effective_installment > account_row.tenure_months THEN
            RAISE EXCEPTION 'emi_prepayment_effective_installment_out_of_range' USING ERRCODE = '23514';
        END IF;
        IF NEW.principal_paid_minor <> NEW.amount_minor
           OR NEW.interest_paid_minor <> 0 OR NEW.fees_paid_minor <> 0 THEN
            RAISE EXCEPTION 'emi_prepayment_must_reduce_principal_only' USING ERRCODE = '23514';
        END IF;
        SELECT
            COALESCE((SELECT SUM(a.principal_paid_minor) FROM public.emi_payment_allocations a WHERE a.user_id=NEW.user_id AND a.account_id=NEW.account_id),0)
            - COALESCE((SELECT SUM(r.principal_reversed_minor) FROM public.emi_payment_allocation_reversals r JOIN public.emi_payment_allocations a USING(allocation_id) WHERE a.user_id=NEW.user_id AND a.account_id=NEW.account_id),0)
        INTO allocated;
        IF allocated + NEW.principal_paid_minor > account_row.principal_minor THEN
            RAISE EXCEPTION 'emi_principal_prepayment_exceeds_outstanding_principal' USING ERRCODE = '23514';
        END IF;
    END IF;
    RETURN NEW;
END;
$$;
CREATE TRIGGER trg_emi_payment_allocation_validate
BEFORE INSERT ON public.emi_payment_allocations
FOR EACH ROW EXECUTE FUNCTION public.kinetib_emi_validate_payment_allocation();

CREATE FUNCTION public.kinetib_emi_payment_allocation_revision()
RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF NEW.installment_id IS NOT NULL THEN
        UPDATE public.emi_installments
        SET updated_at_unix = GREATEST(updated_at_unix, NEW.created_at_unix)
        WHERE id = NEW.installment_id AND user_id = NEW.user_id;
    END IF;
    IF NEW.allocation_kind = 'principal_prepayment' THEN
        INSERT INTO public.emi_principal_adjustments (
            adjustment_id, user_id, account_id, allocation_id,
            amount_minor, effective_installment, created_at_unix
        ) VALUES (
            gen_random_uuid(), NEW.user_id, NEW.account_id, NEW.allocation_id,
            NEW.amount_minor,
            NEW.effective_installment,
            NEW.created_at_unix
        );
        UPDATE public.emi_accounts
        SET updated_at_unix = GREATEST(updated_at_unix, NEW.created_at_unix)
        WHERE id = NEW.account_id AND user_id = NEW.user_id;
    END IF;
    RETURN NEW;
END;
$$;
CREATE TRIGGER trg_emi_payment_allocation_revision
AFTER INSERT ON public.emi_payment_allocations
FOR EACH ROW EXECUTE FUNCTION public.kinetib_emi_payment_allocation_revision();

CREATE FUNCTION public.kinetib_emi_validate_allocation_reversal()
RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE
    allocated BIGINT;
    reversed BIGINT;
    existing_row public.emi_payment_allocation_reversals%ROWTYPE;
BEGIN
    SELECT * INTO existing_row
    FROM public.emi_payment_allocation_reversals
    WHERE reversal_id = NEW.reversal_id
    FOR UPDATE;
    IF FOUND THEN
        IF existing_row.user_id = NEW.user_id
           AND existing_row.allocation_id = NEW.allocation_id
           AND existing_row.amount_minor = NEW.amount_minor
           AND existing_row.principal_reversed_minor = NEW.principal_reversed_minor
           AND existing_row.interest_reversed_minor = NEW.interest_reversed_minor
           AND existing_row.fees_reversed_minor = NEW.fees_reversed_minor
           AND existing_row.reason = NEW.reason
           AND existing_row.created_at_unix = NEW.created_at_unix THEN
            RETURN NULL;
        END IF;
        RAISE EXCEPTION 'emi_reversal_id_reused_with_different_payload' USING ERRCODE = '23505';
    END IF;
    SELECT amount_minor INTO allocated
    FROM public.emi_payment_allocations
    WHERE allocation_id = NEW.allocation_id AND user_id = NEW.user_id
    FOR UPDATE;
    IF NOT FOUND THEN
        RAISE EXCEPTION 'emi_allocation_missing' USING ERRCODE = '23503';
    END IF;
    SELECT COALESCE(SUM(amount_minor), 0) INTO reversed
    FROM public.emi_payment_allocation_reversals
    WHERE allocation_id = NEW.allocation_id;
    IF reversed + NEW.amount_minor > allocated THEN
        RAISE EXCEPTION 'emi_allocation_over_reversed' USING ERRCODE = '23514';
    END IF;
    SELECT amount_minor INTO allocated FROM public.emi_payment_allocations WHERE allocation_id=NEW.allocation_id;
    SELECT COALESCE(SUM(principal_reversed_minor),0) INTO reversed FROM public.emi_payment_allocation_reversals WHERE allocation_id=NEW.allocation_id;
    IF reversed + NEW.principal_reversed_minor > (SELECT principal_paid_minor FROM public.emi_payment_allocations WHERE allocation_id=NEW.allocation_id) THEN
        RAISE EXCEPTION 'emi_allocation_principal_over_reversed' USING ERRCODE = '23514';
    END IF;
    SELECT COALESCE(SUM(interest_reversed_minor),0) INTO reversed FROM public.emi_payment_allocation_reversals WHERE allocation_id=NEW.allocation_id;
    IF reversed + NEW.interest_reversed_minor > (SELECT interest_paid_minor FROM public.emi_payment_allocations WHERE allocation_id=NEW.allocation_id) THEN
        RAISE EXCEPTION 'emi_allocation_interest_over_reversed' USING ERRCODE = '23514';
    END IF;
    SELECT COALESCE(SUM(fees_reversed_minor),0) INTO reversed FROM public.emi_payment_allocation_reversals WHERE allocation_id=NEW.allocation_id;
    IF reversed + NEW.fees_reversed_minor > (SELECT fees_paid_minor FROM public.emi_payment_allocations WHERE allocation_id=NEW.allocation_id) THEN
        RAISE EXCEPTION 'emi_allocation_fee_over_reversed' USING ERRCODE = '23514';
    END IF;
    RETURN NEW;
END;
$$;
CREATE TRIGGER trg_emi_allocation_reversal_validate
BEFORE INSERT ON public.emi_payment_allocation_reversals
FOR EACH ROW EXECUTE FUNCTION public.kinetib_emi_validate_allocation_reversal();

CREATE FUNCTION public.kinetib_emi_payment_reversal_revision()
RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE
    allocation_row public.emi_payment_allocations%ROWTYPE;
BEGIN
    SELECT * INTO allocation_row
    FROM public.emi_payment_allocations
    WHERE allocation_id = NEW.allocation_id AND user_id = NEW.user_id;
    IF NOT FOUND THEN
        RAISE EXCEPTION 'emi_allocation_missing' USING ERRCODE = '23503';
    END IF;
    IF allocation_row.installment_id IS NOT NULL THEN
        UPDATE public.emi_installments
        SET updated_at_unix = GREATEST(updated_at_unix, NEW.created_at_unix)
        WHERE id = allocation_row.installment_id AND user_id = NEW.user_id;
    END IF;
    UPDATE public.emi_accounts
    SET updated_at_unix = GREATEST(updated_at_unix, NEW.created_at_unix)
    WHERE id = allocation_row.account_id AND user_id = NEW.user_id;
    RETURN NEW;
END;
$$;
CREATE TRIGGER trg_emi_payment_reversal_revision
AFTER INSERT ON public.emi_payment_allocation_reversals
FOR EACH ROW EXECUTE FUNCTION public.kinetib_emi_payment_reversal_revision();

CREATE FUNCTION public.kinetib_emi_append_only()
RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    RAISE EXCEPTION 'emi_audit_records_are_append_only' USING ERRCODE = '55000';
END;
$$;
CREATE TRIGGER trg_emi_payment_sources_immutable
BEFORE UPDATE OR DELETE ON public.emi_payment_sources
FOR EACH ROW EXECUTE FUNCTION public.kinetib_emi_append_only();
CREATE TRIGGER trg_emi_payment_allocations_immutable
BEFORE UPDATE OR DELETE ON public.emi_payment_allocations
FOR EACH ROW EXECUTE FUNCTION public.kinetib_emi_append_only();
CREATE TRIGGER trg_emi_payment_reversals_immutable
BEFORE UPDATE OR DELETE ON public.emi_payment_allocation_reversals
FOR EACH ROW EXECUTE FUNCTION public.kinetib_emi_append_only();
CREATE TRIGGER trg_emi_rate_history_immutable
BEFORE UPDATE OR DELETE ON public.emi_rate_history
FOR EACH ROW EXECUTE FUNCTION public.kinetib_emi_append_only();
CREATE TRIGGER trg_emi_schedule_revisions_immutable
BEFORE UPDATE OR DELETE ON public.emi_schedule_revisions
FOR EACH ROW EXECUTE FUNCTION public.kinetib_emi_append_only();
CREATE TRIGGER trg_emi_principal_adjustments_immutable
BEFORE UPDATE OR DELETE ON public.emi_principal_adjustments
FOR EACH ROW EXECUTE FUNCTION public.kinetib_emi_append_only();

ALTER TABLE public.emi_accounts ENABLE ROW LEVEL SECURITY;
ALTER TABLE public.emi_rate_resets ENABLE ROW LEVEL SECURITY;
ALTER TABLE public.emi_rate_history ENABLE ROW LEVEL SECURITY;
ALTER TABLE public.emi_installments ENABLE ROW LEVEL SECURITY;
ALTER TABLE public.emi_schedule_revisions ENABLE ROW LEVEL SECURITY;
ALTER TABLE public.emi_payment_sources ENABLE ROW LEVEL SECURITY;
ALTER TABLE public.emi_payment_allocations ENABLE ROW LEVEL SECURITY;
ALTER TABLE public.emi_payment_allocation_reversals ENABLE ROW LEVEL SECURITY;
ALTER TABLE public.emi_principal_adjustments ENABLE ROW LEVEL SECURITY;
ALTER TABLE public.emi_budget_commitments ENABLE ROW LEVEL SECURITY;

REVOKE ALL PRIVILEGES ON TABLE
    public.emi_accounts,
    public.emi_rate_resets,
    public.emi_rate_history,
    public.emi_installments,
    public.emi_schedule_revisions,
    public.emi_payment_sources,
    public.emi_payment_allocations,
    public.emi_payment_allocation_reversals,
    public.emi_principal_adjustments,
    public.emi_budget_commitments
FROM PUBLIC, anon, authenticated, service_role;

DO $emi_sequences$
DECLARE sequence_name TEXT;
BEGIN
    FOREACH sequence_name IN ARRAY ARRAY[
        pg_get_serial_sequence('public.emi_accounts', 'id'),
        pg_get_serial_sequence('public.emi_installments', 'id')
    ] LOOP
        IF sequence_name IS NOT NULL THEN
            EXECUTE format(
                'REVOKE ALL PRIVILEGES ON SEQUENCE %s FROM PUBLIC, anon, authenticated, service_role',
                sequence_name::regclass
            );
        END IF;
    END LOOP;
END
$emi_sequences$;

COMMENT ON TABLE public.emi_accounts IS
    'Explicitly user-entered loan agreements; never inferred from transactions.';
COMMENT ON TABLE public.emi_payment_allocations IS
    'Immutable allocations from user-confirmed transaction payment sources to installments or principal prepayments.';
COMMENT ON TABLE public.emi_budget_commitments IS
    'Planned EMI obligations; actual expenditure remains in transactions.';
