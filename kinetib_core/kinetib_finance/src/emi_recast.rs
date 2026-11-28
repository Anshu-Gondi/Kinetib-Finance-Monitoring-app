//! Deterministic schedule recasting after an explicitly recorded principal prepayment.
//!
//! The function accepts the *current outstanding principal* and a user-selected
//! effective installment. It does not inspect payment history or infer a balance;
//! the trusted persistence service must calculate and transactionally revalidate
//! that balance before storing the returned schedule.
//!
//! The supported policy keeps the remaining contractual term and recalculates
//! the installment amount. Add-on and discounted-upfront loans are rejected because
//! their finance charges are contract-specific and must not be silently repriced.

use crate::emi::{
    build_schedule, EmiError, InterestMethod, LoanSchedule, LoanTerms, RateReset, MAX_RATE_RESETS,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecastSchedule {
    /// Original one-based installment number at which the replacement schedule starts.
    pub effective_installment: u16,
    /// Number of installments remaining, including the effective installment.
    pub remaining_tenure_months: u16,
    /// Replacement schedule whose installment numbers retain the original numbering.
    pub schedule: LoanSchedule,
}

/// Rebuilds the unpaid portion of a loan after a principal-only prepayment.
///
/// Policy: keep the remaining contractual tenure and recalculate the scheduled
/// principal/interest amounts. `outstanding_principal_minor` must already include
/// all confirmed principal allocations and subtract all confirmed reversals.
/// `first_due_epoch_day` must be the persisted due date for `effective_installment`.
///
/// Existing rate resets at or before the effective installment are folded into
/// the new opening rate. Later resets retain their original effective installment
/// after being translated to the replacement schedule's relative numbering.
///
/// The function is pure and bounded: at most 600 `Installment` records and 24
/// rate resets are considered. It allocates only the replacement schedule and a
/// small bounded reset vector. It does not mutate `original_terms` or the inputs.
pub fn build_principal_prepayment_recast(
    original_terms: &LoanTerms,
    original_rate_resets: &[RateReset],
    outstanding_principal_minor: i64,
    effective_installment: u16,
    first_due_epoch_day: i64,
) -> Result<RecastSchedule, EmiError> {
    original_terms.validate(original_rate_resets)?;

    if effective_installment == 0 || effective_installment > original_terms.tenure_months {
        return Err(EmiError::InvalidTenure);
    }
    if outstanding_principal_minor <= 0
        || outstanding_principal_minor > original_terms.principal_minor
    {
        return Err(EmiError::InvalidPrincipal);
    }
    if original_terms.interest_method == InterestMethod::AddOn
        || original_terms.interest_method == InterestMethod::DiscountedUpfront
    {
        return Err(EmiError::UnsupportedRecastInterestMethod);
    }

    let remaining_tenure_months = original_terms
        .tenure_months
        .checked_sub(effective_installment)
        .and_then(|months| months.checked_add(1))
        .ok_or(EmiError::InvalidTenure)?;
    if remaining_tenure_months == 0 {
        return Err(EmiError::InvalidTenure);
    }

    let mut opening_rate_bps = original_terms.annual_rate_bps;
    let mut future_resets = Vec::with_capacity(original_rate_resets.len().min(MAX_RATE_RESETS));

    for reset in original_rate_resets {
        if reset.effective_installment <= effective_installment {
            opening_rate_bps = reset.annual_rate_bps;
        } else {
            let relative_installment = reset
                .effective_installment
                .checked_sub(effective_installment)
                .and_then(|value| value.checked_add(1))
                .ok_or(EmiError::RateResetOutOfRange)?;
            future_resets.push(RateReset {
                effective_installment: relative_installment,
                annual_rate_bps: reset.annual_rate_bps,
            });
        }
    }

    let mut recast_terms = *original_terms;
    recast_terms.principal_minor = outstanding_principal_minor;
    recast_terms.annual_rate_bps = opening_rate_bps;
    recast_terms.tenure_months = remaining_tenure_months;
    recast_terms.upfront_fee_minor = 0;
    recast_terms.first_due_epoch_day = first_due_epoch_day;

    let mut schedule = build_schedule(&recast_terms, &future_resets)?;

    // The schedule begins at installment 1 internally. Preserve the loan's
    // stable, original installment numbering in the returned replacement rows.
    for installment in &mut schedule.installments {
        installment.number = installment
            .number
            .checked_add(effective_installment - 1)
            .ok_or(EmiError::ArithmeticOverflow)?;
    }

    // A recast is not a new disbursement. The opening outstanding principal is
    // the basis for the revised financing-cost total, not fresh loan proceeds.
    schedule.net_disbursed_minor = outstanding_principal_minor;
    schedule.total_finance_charge_minor = schedule
        .total_installments_minor
        .checked_sub(outstanding_principal_minor)
        .ok_or(EmiError::ArithmeticOverflow)?;

    Ok(RecastSchedule {
        effective_installment,
        remaining_tenure_months,
        schedule,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::emi::{LoanKind, RateBehavior, RateBenchmark, MAX_INSTALLMENT_BUFFER_BYTES};

    fn fixed_terms(method: InterestMethod, tenure_months: u16) -> LoanTerms {
        LoanTerms {
            loan_kind: LoanKind::Personal,
            currency_code: *b"INR",
            minor_unit_exponent: 2,
            principal_minor: 1_000_000,
            annual_rate_bps: 1_200,
            apr_bps: Some(1_350),
            rate_behavior: RateBehavior::Fixed,
            benchmark: RateBenchmark::None,
            interest_method: method,
            compounds_per_year: 12,
            tenure_months,
            upfront_fee_minor: 5_000,
            monthly_fee_minor: 25,
            first_due_epoch_day: 20_119,
        }
    }

    #[test]
    fn reducing_balance_recast_keeps_term_and_reduces_scheduled_payment() {
        let terms = fixed_terms(InterestMethod::ReducingBalance, 12);
        let original = build_schedule(&terms, &[]).unwrap();
        let effective = 4;
        let due_day = original.installments[(effective - 1) as usize].due_epoch_day;
        let recast =
            build_principal_prepayment_recast(&terms, &[], 700_000, effective, due_day).unwrap();

        assert_eq!(recast.effective_installment, effective);
        assert_eq!(recast.remaining_tenure_months, 9);
        assert_eq!(recast.schedule.installments.len(), 9);
        assert_eq!(recast.schedule.installments[0].number, 4);
        assert_eq!(recast.schedule.installments[0].due_epoch_day, due_day);
        assert_eq!(recast.schedule.total_principal_minor, 700_000);
        assert_eq!(recast.schedule.face_principal_minor, 700_000);
        assert_eq!(recast.schedule.net_disbursed_minor, 700_000);
        assert_eq!(
            recast
                .schedule
                .installments
                .last()
                .unwrap()
                .remaining_principal_minor,
            0
        );

        let old_due = original.installments[(effective - 1) as usize].principal_due_minor
            + original.installments[(effective - 1) as usize].interest_due_minor;
        let new_due = recast.schedule.installments[0].principal_due_minor
            + recast.schedule.installments[0].interest_due_minor;
        assert!(
            new_due < old_due,
            "the same remaining term should lower the installment after a principal reduction"
        );
        assert_eq!(
            terms.principal_minor, 1_000_000,
            "the caller's contractual terms must remain unchanged"
        );
    }

    #[test]
    fn variable_rate_resets_are_rebased_without_losing_original_installment_numbers() {
        let mut terms = fixed_terms(InterestMethod::ReducingBalance, 12);
        terms.rate_behavior = RateBehavior::Variable;
        terms.benchmark = RateBenchmark::UserDefined;
        let resets = [
            RateReset {
                effective_installment: 3,
                annual_rate_bps: 800,
            },
            RateReset {
                effective_installment: 7,
                annual_rate_bps: 1_500,
            },
            RateReset {
                effective_installment: 10,
                annual_rate_bps: 1_000,
            },
        ];
        let original = build_schedule(&terms, &resets).unwrap();
        let effective = 5;
        let due_day = original.installments[(effective - 1) as usize].due_epoch_day;
        let recast =
            build_principal_prepayment_recast(&terms, &resets, 600_000, effective, due_day)
                .unwrap();

        let rows = &recast.schedule.installments;
        assert_eq!(rows[0].number, 5);
        assert_eq!(rows[0].annual_rate_bps, 800);
        assert_eq!(rows[1].number, 6);
        assert_eq!(rows[1].annual_rate_bps, 800);
        assert_eq!(rows[2].number, 7);
        assert_eq!(rows[2].annual_rate_bps, 1_500);
        assert_eq!(rows[5].number, 10);
        assert_eq!(rows[5].annual_rate_bps, 1_000);
    }

    #[test]
    fn recast_rejects_invalid_balance_and_effective_installment() {
        let terms = fixed_terms(InterestMethod::ReducingBalance, 12);
        assert_eq!(
            build_principal_prepayment_recast(&terms, &[], 0, 4, 20_119),
            Err(EmiError::InvalidPrincipal),
        );
        assert_eq!(
            build_principal_prepayment_recast(&terms, &[], 1_000_001, 4, 20_119),
            Err(EmiError::InvalidPrincipal),
        );
        assert_eq!(
            build_principal_prepayment_recast(&terms, &[], 700_000, 13, 20_119),
            Err(EmiError::InvalidTenure),
        );
    }

    #[test]
    fn add_on_and_discounted_upfront_require_lender_confirmed_recast_terms() {
        for method in [InterestMethod::AddOn, InterestMethod::DiscountedUpfront] {
            let terms = fixed_terms(method, 12);
            assert_eq!(
                build_principal_prepayment_recast(&terms, &[], 700_000, 4, 20_119),
                Err(EmiError::UnsupportedRecastInterestMethod),
            );
        }
    }

    #[test]
    fn maximum_schedule_remains_within_the_bounded_installment_working_set() {
        let terms = fixed_terms(InterestMethod::ReducingBalance, 600);
        let recast = build_principal_prepayment_recast(&terms, &[], 900_000, 1, 20_119).unwrap();
        assert_eq!(recast.schedule.installments.len(), 600);
        assert!(
            recast.schedule.installments.len() * core::mem::size_of::<crate::emi::Installment>()
                <= MAX_INSTALLMENT_BUFFER_BYTES
        );
        assert_eq!(core::mem::size_of::<crate::emi::Installment>(), 64);
        assert_eq!(core::mem::align_of::<crate::emi::Installment>(), 64);
    }
}
