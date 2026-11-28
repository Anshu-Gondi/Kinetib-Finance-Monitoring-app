//! Explainable household cash-flow indicators for proposed and existing EMIs.
//!
//! This module is pure: it does not query a database, inspect recurring
//! transactions, discover loans, or contact a bank. The trusted caller supplies
//! manually entered values and may supply existing Kinetib financial history
//! only after the user's separate, explicit consent has been checked.

use core::fmt;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum Confidence {
    Insufficient = 0,
    Low = 1,
    Medium = 2,
    High = 3,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HouseholdSnapshot {
    /// All amounts in this snapshot must use this declared currency and scale.
    pub currency_code: [u8; 3],
    pub minor_unit_exponent: u8,
    pub monthly_income_minor: Option<i64>,
    pub essential_expenses_minor: Option<i64>,
    pub existing_emi_minor: Option<i64>,
    pub proposed_emi_minor: i64,
    pub other_fixed_commitments_minor: Option<i64>,
    pub emergency_reserve_minor: Option<i64>,
    /// Number of months represented by the supplied historical aggregates.
    /// Zero means the analysis is based only on manually entered current values.
    pub observed_months: u8,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SnapshotError {
    InvalidCurrency,
    NegativeAmount,
    NonPositiveIncome,
    ArithmeticOverflow,
}

impl fmt::Display for SnapshotError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::InvalidCurrency => "currency code or minor-unit exponent is invalid",
            Self::NegativeAmount => "financial snapshot amounts cannot be negative",
            Self::NonPositiveIncome => "monthly income must be positive",
            Self::ArithmeticOverflow => "financial snapshot arithmetic overflowed",
        })
    }
}

impl std::error::Error for SnapshotError {}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EmiAssessment {
    pub currency_code: [u8; 3],
    pub minor_unit_exponent: u8,
    pub monthly_debt_commitments_minor: Option<i64>,
    pub post_commitment_surplus_minor: Option<i64>,
    /// Basis points: 10_000 = 100% of the supplied monthly income.
    pub debt_service_ratio_bps: Option<u32>,
    /// Essential expenses + debt + other fixed commitments, divided by income.
    pub committed_outflow_ratio_bps: Option<u32>,
    /// Tenths of a month, e.g. 25 = 2.5 months of covered commitments.
    pub emergency_buffer_months_tenths: Option<u16>,
    /// 0–100, higher means more modeled room in the supplied cash-flow data.
    /// This is not a credit score, credit decision, or judgement about a family.
    pub resilience_indicator: Option<u8>,
    pub debt_load_component: Option<u8>,
    pub cashflow_component: Option<u8>,
    pub reserve_component: Option<u8>,
    pub confidence: Confidence,
    /// Bit 0 income missing; bit 1 essential expenses missing; bit 2 current EMI
    /// commitments missing; bit 3 other fixed commitments missing; bit 4
    /// emergency reserve missing; bit 5 fewer than three observed months.
    pub warning_flags: u8,
}

pub fn assess_emi_impact(snapshot: &HouseholdSnapshot) -> Result<EmiAssessment, SnapshotError> {
    if !snapshot
        .currency_code
        .iter()
        .all(|byte| byte.is_ascii_uppercase())
        || !(0..=3).contains(&snapshot.minor_unit_exponent)
    {
        return Err(SnapshotError::InvalidCurrency);
    }
    if snapshot.proposed_emi_minor < 0
        || snapshot.monthly_income_minor.is_some_and(|v| v < 0)
        || snapshot.essential_expenses_minor.is_some_and(|v| v < 0)
        || snapshot.existing_emi_minor.is_some_and(|v| v < 0)
        || snapshot
            .other_fixed_commitments_minor
            .is_some_and(|v| v < 0)
        || snapshot.emergency_reserve_minor.is_some_and(|v| v < 0)
    {
        return Err(SnapshotError::NegativeAmount);
    }
    if snapshot.monthly_income_minor == Some(0) {
        return Err(SnapshotError::NonPositiveIncome);
    }

    let income = snapshot.monthly_income_minor;
    let debt = match snapshot.existing_emi_minor {
        Some(existing) => Some(
            existing
                .checked_add(snapshot.proposed_emi_minor)
                .ok_or(SnapshotError::ArithmeticOverflow)?,
        ),
        None => None,
    };
    let debt_ratio = match (income, debt) {
        (Some(income), Some(debt)) => Some(ratio_bps(debt, income)?),
        _ => None,
    };

    let outflows = match (
        snapshot.essential_expenses_minor,
        debt,
        snapshot.other_fixed_commitments_minor,
    ) {
        (Some(essentials), Some(debt), Some(other)) => Some(
            essentials
                .checked_add(debt)
                .and_then(|v| v.checked_add(other))
                .ok_or(SnapshotError::ArithmeticOverflow)?,
        ),
        _ => None,
    };
    let outflow_ratio = match (income, outflows) {
        (Some(income), Some(outflows)) => Some(ratio_bps(outflows, income)?),
        _ => None,
    };
    let surplus = match (income, outflows) {
        (Some(income), Some(outflows)) => Some(
            income
                .checked_sub(outflows)
                .ok_or(SnapshotError::ArithmeticOverflow)?,
        ),
        _ => None,
    };

    let reserve_months = match (snapshot.emergency_reserve_minor, outflows) {
        (Some(reserve), Some(monthly_outflow)) if monthly_outflow > 0 => {
            let tenths = (reserve as i128)
                .checked_mul(10)
                .ok_or(SnapshotError::ArithmeticOverflow)?
                / monthly_outflow as i128;
            Some(tenths.min(u16::MAX as i128) as u16)
        }
        (Some(_), Some(0)) => None,
        _ => None,
    };

    let debt_component = debt_ratio.map(|ratio| {
        // A 50% debt-service ratio maps to zero on this explanatory component.
        100_u32
            .saturating_sub(ratio.saturating_mul(100) / 5_000)
            .min(100) as u8
    });
    let cashflow_component = match (surplus, income) {
        (Some(surplus), Some(income)) => {
            let positive = surplus.max(0) as i128;
            let scaled =
                positive.saturating_mul(100) / ((income as i128).saturating_mul(20) / 100).max(1);
            Some(scaled.min(100) as u8)
        }
        _ => None,
    };
    let reserve_component = reserve_months
        .map(|months_tenths| ((months_tenths as u32).saturating_mul(100) / 60).min(100) as u8);

    // Income is a mandatory prerequisite for an overall resilience indicator.
    // Individual components may still be available without income (for example,
    // reserve coverage), but such partial information must never become an
    // apparently valid household resilience score.
    let resilience = if income.is_some() {
        weighted_available_score(debt_component, cashflow_component, reserve_component)
    } else {
        None
    };

    let mut warning_flags = 0_u8;
    if income.is_none() {
        warning_flags |= 1 << 0;
    }
    if snapshot.essential_expenses_minor.is_none() {
        warning_flags |= 1 << 1;
    }
    if snapshot.existing_emi_minor.is_none() {
        warning_flags |= 1 << 2;
    }
    if snapshot.other_fixed_commitments_minor.is_none() {
        warning_flags |= 1 << 3;
    }
    if snapshot.emergency_reserve_minor.is_none() {
        warning_flags |= 1 << 4;
    }
    if snapshot.observed_months < 3 {
        warning_flags |= 1 << 5;
    }

    let confidence = if income.is_none() {
        Confidence::Insufficient
    } else if snapshot.essential_expenses_minor.is_some()
        && snapshot.existing_emi_minor.is_some()
        && snapshot.other_fixed_commitments_minor.is_some()
        && snapshot.emergency_reserve_minor.is_some()
        && snapshot.observed_months >= 6
    {
        Confidence::High
    } else if snapshot.essential_expenses_minor.is_some()
        && snapshot.existing_emi_minor.is_some()
        && snapshot.observed_months >= 3
    {
        Confidence::Medium
    } else {
        Confidence::Low
    };

    Ok(EmiAssessment {
        currency_code: snapshot.currency_code,
        minor_unit_exponent: snapshot.minor_unit_exponent,
        monthly_debt_commitments_minor: debt,
        post_commitment_surplus_minor: surplus,
        debt_service_ratio_bps: debt_ratio,
        committed_outflow_ratio_bps: outflow_ratio,
        emergency_buffer_months_tenths: reserve_months,
        resilience_indicator: resilience,
        debt_load_component: debt_component,
        cashflow_component,
        reserve_component,
        confidence,
        warning_flags,
    })
}

fn ratio_bps(numerator: i64, denominator: i64) -> Result<u32, SnapshotError> {
    if denominator <= 0 || numerator < 0 {
        return Err(SnapshotError::NonPositiveIncome);
    }
    let value = (numerator as i128)
        .checked_mul(10_000)
        .ok_or(SnapshotError::ArithmeticOverflow)?
        / denominator as i128;
    Ok(value.min(u32::MAX as i128) as u32)
}

fn weighted_available_score(
    debt: Option<u8>,
    cashflow: Option<u8>,
    reserve: Option<u8>,
) -> Option<u8> {
    let mut weighted = 0_u32;
    let mut weight = 0_u32;
    if let Some(value) = debt {
        weighted += value as u32 * 40;
        weight += 40;
    }
    if let Some(value) = cashflow {
        weighted += value as u32 * 40;
        weight += 40;
    }
    if let Some(value) = reserve {
        weighted += value as u32 * 20;
        weight += 20;
    }
    if weight == 0 {
        None
    } else {
        Some((weighted / weight).min(100) as u8)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn full_snapshot() -> HouseholdSnapshot {
        HouseholdSnapshot {
            currency_code: *b"INR",
            minor_unit_exponent: 2,
            monthly_income_minor: Some(100_000),
            essential_expenses_minor: Some(35_000),
            existing_emi_minor: Some(10_000),
            proposed_emi_minor: 15_000,
            other_fixed_commitments_minor: Some(5_000),
            emergency_reserve_minor: Some(300_000),
            observed_months: 6,
        }
    }

    #[test]
    fn assessment_uses_only_explicit_values_and_reports_surplus() {
        let result = assess_emi_impact(&full_snapshot()).unwrap();
        assert_eq!(result.monthly_debt_commitments_minor, Some(25_000));
        assert_eq!(result.post_commitment_surplus_minor, Some(35_000));
        assert_eq!(result.debt_service_ratio_bps, Some(2_500));
        assert_eq!(result.confidence, Confidence::High);
        assert_eq!(result.resilience_indicator, Some(75));
    }

    #[test]
    fn missing_income_never_becomes_a_zero_or_safe_score() {
        let mut snapshot = full_snapshot();
        snapshot.monthly_income_minor = None;
        let result = assess_emi_impact(&snapshot).unwrap();
        assert!(result.reserve_component.is_some());
        assert_eq!(result.resilience_indicator, None);
        assert_eq!(result.confidence, Confidence::Insufficient);
        assert_ne!(result.warning_flags & 1, 0);
    }

    #[test]
    fn partial_data_produces_low_confidence_and_exposes_missing_fields() {
        let snapshot = HouseholdSnapshot {
            currency_code: *b"INR",
            minor_unit_exponent: 2,
            monthly_income_minor: Some(50_000),
            essential_expenses_minor: None,
            existing_emi_minor: None,
            proposed_emi_minor: 5_000,
            other_fixed_commitments_minor: None,
            emergency_reserve_minor: None,
            observed_months: 0,
        };
        let result = assess_emi_impact(&snapshot).unwrap();
        assert_eq!(result.confidence, Confidence::Low);
        assert_eq!(result.post_commitment_surplus_minor, None);
        assert_eq!(result.debt_service_ratio_bps, None);
    }

    #[test]
    fn currency_mismatch_metadata_is_rejected() {
        let mut snapshot = full_snapshot();
        snapshot.currency_code = *b"inr";
        assert_eq!(
            assess_emi_impact(&snapshot),
            Err(SnapshotError::InvalidCurrency)
        );
        snapshot.currency_code = *b"INR";
        snapshot.minor_unit_exponent = 4;
        assert_eq!(
            assess_emi_impact(&snapshot),
            Err(SnapshotError::InvalidCurrency)
        );
    }

    #[test]
    fn negative_values_and_zero_income_fail_closed() {
        let mut snapshot = full_snapshot();
        snapshot.proposed_emi_minor = -1;
        assert_eq!(
            assess_emi_impact(&snapshot),
            Err(SnapshotError::NegativeAmount)
        );
        snapshot.proposed_emi_minor = 1;
        snapshot.monthly_income_minor = Some(0);
        assert_eq!(
            assess_emi_impact(&snapshot),
            Err(SnapshotError::NonPositiveIncome)
        );
    }

    #[test]
    fn reserve_buffer_uses_only_the_supplied_monthly_commitments() {
        let result = assess_emi_impact(&full_snapshot()).unwrap();
        assert_eq!(result.emergency_buffer_months_tenths, Some(46));
        assert_eq!(result.reserve_component, Some(76));
    }
}
