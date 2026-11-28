// src/core/finance/emi.rs

use crate::core::types::*;
use crate::core::utils::domain_error::EmiError;
use analytics_engine::emi_domain::{
    build_schedule, EmiError as DomainEmiError, InterestMethod, LoanKind, LoanTerms, RateBehavior,
    RateBenchmark,
};

/// Backward-compatible major-unit wrapper over the shared integer-minor-unit
/// EMI domain. New workflows should call `build_schedule` with explicit terms.
pub fn calculate_emi(
    principal: f64,
    annual_rate: f64,
    tenure_months: u32,
) -> Result<f64, EmiError> {
    if !principal.is_finite() || principal <= 0.0 {
        return Err(EmiError::InvalidPrincipal(principal));
    }
    if !annual_rate.is_finite() || annual_rate < 0.0 {
        return Err(EmiError::InvalidRate(annual_rate));
    }
    if tenure_months == 0 || tenure_months > 600 {
        return Err(EmiError::InvalidTenure(tenure_months));
    }

    let principal_minor_f = (principal * 100.0).round();
    let annual_rate_bps_f = (annual_rate * 100.0).round();
    if !principal_minor_f.is_finite()
        || principal_minor_f <= 0.0
        || principal_minor_f > i64::MAX as f64
    {
        return Err(EmiError::InvalidPrincipal(principal));
    }
    if !annual_rate_bps_f.is_finite() || annual_rate_bps_f < 0.0 || annual_rate_bps_f > 100_000.0 {
        return Err(EmiError::InvalidRate(annual_rate));
    }

    let terms = LoanTerms {
        loan_kind: LoanKind::Personal,
        currency_code: *b"XXX",
        minor_unit_exponent: 2,
        principal_minor: principal_minor_f as i64,
        annual_rate_bps: annual_rate_bps_f as u32,
        apr_bps: None,
        rate_behavior: RateBehavior::Fixed,
        benchmark: RateBenchmark::None,
        interest_method: InterestMethod::ReducingBalance,
        compounds_per_year: 12,
        tenure_months: tenure_months as u16,
        upfront_fee_minor: 0,
        monthly_fee_minor: 0,
        first_due_epoch_day: 0,
    };

    let schedule = build_schedule(&terms, &[]).map_err(|error| match error {
        DomainEmiError::InvalidPrincipal => EmiError::InvalidPrincipal(principal),
        DomainEmiError::InvalidTenure => EmiError::InvalidTenure(tenure_months),
        DomainEmiError::InvalidAnnualRate
        | DomainEmiError::InvalidApr
        | DomainEmiError::InvalidCompoundingFrequency
        | DomainEmiError::RateOverflow => EmiError::InvalidRate(annual_rate),
        _ => EmiError::InvalidEmi(0.0),
    })?;

    let first = schedule
        .installments
        .first()
        .ok_or(EmiError::InvalidEmi(0.0))?;
    Ok(first.total_due_minor as f64 / 100.0)
}

pub fn is_emi_affordable(
    emi: f64,
    monthly_income: f64,
    policy: &EmiPolicy,
) -> Result<(), EmiError> {
    if !emi.is_finite() || emi <= 0.0 {
        return Err(EmiError::InvalidEmi(emi));
    }

    if !monthly_income.is_finite() || monthly_income <= 0.0 {
        return Err(EmiError::IncomeTooLow(monthly_income));
    }

    // Policy invariants
    if !policy.max_emi_percent.is_finite()
        || !policy.min_surplus_percent.is_finite()
        || policy.max_emi_percent <= 0.0
        || policy.max_emi_percent > 100.0
        || policy.min_surplus_percent < 0.0
        || policy.min_surplus_percent > 100.0
        || policy.max_emi_percent + policy.min_surplus_percent > 100.0
    {
        return Err(EmiError::InvalidPolicy);
    }

    let emi_percent = (emi / monthly_income) * 100.0;

    if emi_percent > policy.max_emi_percent {
        return Err(EmiError::EmiTooHigh {
            emi_percent,
            max_allowed: policy.max_emi_percent,
        });
    }

    let surplus_percent = 100.0 - emi_percent;

    if surplus_percent < policy.min_surplus_percent {
        return Err(EmiError::InsufficientSurplus {
            surplus_percent,
            required: policy.min_surplus_percent,
        });
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::types::EmiPolicy;

    #[test]
    fn salaried_emi_within_limit() {
        let policy = EmiPolicy::salaried();
        let emi = 20_000.0;
        let income = 60_000.0;

        assert!(is_emi_affordable(emi, income, &policy).is_ok());
    }

    #[test]
    fn salaried_emi_exceeds_limit() {
        let policy = EmiPolicy::salaried();
        let emi = 30_000.0;
        let income = 60_000.0;

        let err = is_emi_affordable(emi, income, &policy).unwrap_err();
        assert!(matches!(err, EmiError::EmiTooHigh { .. }));
    }

    #[test]
    fn self_employed_stricter_cap() {
        let policy = EmiPolicy::self_employed();
        let emi = 20_000.0;
        let income = 50_000.0;

        let err = is_emi_affordable(emi, income, &policy).unwrap_err();
        assert!(matches!(err, EmiError::EmiTooHigh { .. }));
    }

    #[test]
    fn low_income_protection() {
        let policy = EmiPolicy::low_income();
        let emi = 15_000.0;
        let income = 40_000.0;

        let err = is_emi_affordable(emi, income, &policy).unwrap_err();
        assert!(matches!(err, EmiError::EmiTooHigh { .. }));
    }

    #[test]
    fn calculate_emi_basic() {
        let emi = calculate_emi(1_000_000.0, 10.0, 240).unwrap();
        assert!(emi > 0.0);
    }

    #[test]
    fn custom_emi_policy_allows_edge() {
        let policy = EmiPolicy::custom(60.0, 10.0, IncomeType::Variable, false);

        let income = 50_000.0;
        let emi1 = 28_000.0; // allowed
        let emi2 = 31_000.0; // exceeds cap

        assert!(is_emi_affordable(emi1, income, &policy).is_ok());

        let err = is_emi_affordable(emi2, income, &policy).unwrap_err();
        assert!(matches!(err, EmiError::EmiTooHigh { .. }));
    }

    #[test]
    fn custom_emi_policy_surplus_check() {
        let policy = EmiPolicy::custom(75.0, 25.0, IncomeType::Salaried, false);

        let income = 40_000.0;
        let emi1 = 28_000.0; // allowed
        let emi2 = 32_000.0; // surplus violation

        assert!(is_emi_affordable(emi1, income, &policy).is_ok());

        let err = is_emi_affordable(emi2, income, &policy).unwrap_err();
        assert!(matches!(err, EmiError::EmiTooHigh { .. }));
    }

    #[test]
    fn custom_emi_policy_joint_borrower_flag() {
        let policy = EmiPolicy::custom(45.0, 20.0, IncomeType::Salaried, true);
        let income = 60_000.0;
        let emi = 25_000.0;

        assert!(policy.joint_borrowers);
        assert!(is_emi_affordable(emi, income, &policy).is_ok());
    }

    #[test]
    fn invalid_policy_rejection() {
        let policy = EmiPolicy::custom(90.0, 20.0, IncomeType::Salaried, false); // 90 + 20 > 100
        let income = 50_000.0;
        let emi = 40_000.0;

        let err = is_emi_affordable(emi, income, &policy).unwrap_err();
        assert!(matches!(err, EmiError::InvalidPolicy));
    }
    #[test]
    fn zero_interest_is_a_valid_loan() {
        let emi = calculate_emi(120_000.0, 0.0, 12).unwrap();
        assert_eq!(emi, 10_000.0);
    }

    #[test]
    fn non_finite_inputs_are_rejected() {
        assert!(calculate_emi(f64::NAN, 10.0, 12).is_err());
        assert!(calculate_emi(100_000.0, f64::INFINITY, 12).is_err());
        assert!(calculate_emi(100_000.0, -1.0, 12).is_err());
    }
}
