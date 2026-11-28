-- Correct ambiguous reversal amount aggregation in the EMI allocation trigger.
-- The reversal amount must be read from emi_payment_allocation_reversals (r).

CREATE OR REPLACE FUNCTION public.kinetib_emi_validate_payment_allocation()
 RETURNS trigger
 LANGUAGE plpgsql
AS $function$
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
    SELECT COALESCE(SUM(r.amount_minor), 0) INTO reversed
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
        SELECT COALESCE(SUM(r.amount_minor), 0) INTO reversed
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
$function$
