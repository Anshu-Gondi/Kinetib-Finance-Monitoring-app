//! Bounded, storage-independent loan and EMI calculation domain.
//!
//! All monetary values are integer minor units. Rates are integer basis points
//! (1 basis point = 0.01%). Floating point is restricted to bounded rate-factor
//! calculations; balances, interest, installments and totals remain checked
//! integer minor units.
//!
//! This module never reads transactions, bank data, budgets, or external
//! accounts. Callers must construct `LoanTerms` from information the user
//! explicitly entered. Existing Kinetib financial history may only be supplied
//! to a separate analytics call after the relevant consent has been checked by
//! the trusted application service.

use core::fmt;

pub const MAX_TENURE_MONTHS: u16 = 600;
pub const MAX_RATE_RESETS: usize = 24;
pub const MAX_ANNUAL_RATE_BPS: u32 = 100_000;
pub const MAX_INSTALLMENT_BUFFER_BYTES: usize = 64 * MAX_TENURE_MONTHS as usize;
const MONTHLY_RATE_DENOMINATOR: i128 = 120_000;
const RATE_SCALE: i128 = 1_000_000_000_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum LoanKind {
    Personal = 1,
    Home = 2,
    Vehicle = 3,
    Education = 4,
    Business = 5,
    Medical = 6,
    Other = 255,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum RateBehavior {
    Fixed = 1,
    Variable = 2,
}

/// Interest calculation contract. APR and benchmark indexes are deliberately
/// modeled separately; neither is an interest-accrual formula.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum InterestMethod {
    /// Simple interest on opening principal, with equal principal repayment.
    Simple = 1,
    /// Nominal rate compounded at the declared frequency, repaid monthly.
    Compound = 2,
    /// Monthly interest on outstanding principal with a level installment.
    ReducingBalance = 3,
    /// Interest computed on original principal for the complete term.
    AddOn = 4,
    /// Simple interest withheld from proceeds at disbursement; face principal
    /// is repaid in equal monthly principal installments.
    DiscountedUpfront = 5,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum RateBenchmark {
    None = 0,
    Prime = 1,
    UserDefined = 2,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LoanTerms {
    pub loan_kind: LoanKind,
    /// Three uppercase currency-code bytes from the application currency catalog.
    pub currency_code: [u8; 3],
    /// Number of decimal digits in the currency minor unit (0 through 3).
    pub minor_unit_exponent: u8,
    /// Face/original principal in the currency's minor unit.
    pub principal_minor: i64,
    /// Contractual nominal annual rate in basis points.
    pub annual_rate_bps: u32,
    /// User-entered disclosure value. This is not inferred from the nominal
    /// rate because APR may include lender-specific finance charges.
    pub apr_bps: Option<u32>,
    pub rate_behavior: RateBehavior,
    pub benchmark: RateBenchmark,
    pub interest_method: InterestMethod,
    /// Used only by `Compound`: 1, 2, 4 or 12 capitalization periods/year.
    pub compounds_per_year: u8,
    pub tenure_months: u16,
    /// Both fee values are deducted from disbursement proceeds.
    pub upfront_fee_minor: i64,
    pub monthly_fee_minor: i64,
    /// Days since 1970-01-01. Due dates are generated from this anchor while
    /// preserving the anchor day where possible (e.g. Jan 31 -> Feb 28/29).
    pub first_due_epoch_day: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RateReset {
    /// One-based installment number at which the manually entered rate starts.
    pub effective_installment: u16,
    pub annual_rate_bps: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(C, align(64))]
pub struct Installment {
    pub number: u16,
    pub due_epoch_day: i64,
    pub annual_rate_bps: u32,
    pub principal_due_minor: i64,
    pub interest_due_minor: i64,
    pub fees_due_minor: i64,
    pub total_due_minor: i64,
    pub remaining_principal_minor: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoanSchedule {
    pub installments: Vec<Installment>,
    pub loan_kind: LoanKind,
    pub currency_code: [u8; 3],
    pub minor_unit_exponent: u8,
    pub rate_behavior: RateBehavior,
    pub benchmark: RateBenchmark,
    pub interest_method: InterestMethod,
    pub nominal_annual_rate_bps: u32,
    pub apr_bps: Option<u32>,
    pub face_principal_minor: i64,
    pub net_disbursed_minor: i64,
    pub total_principal_minor: i64,
    pub total_interest_minor: i64,
    pub total_fees_minor: i64,
    pub total_installments_minor: i64,
    /// Installments + deducted fees less net proceeds. This is a monetary
    /// financing-cost total, not an APR or an investment-return measure.
    pub total_finance_charge_minor: i64,
    /// Derived effective annual rate for periodic-compounding methods only.
    /// Add-on and discounted loans require cash-flow IRR to derive an effective
    /// rate; this engine intentionally does not mislabel their nominal rate.
    pub effective_annual_rate_bps: Option<u32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EmiError {
    InvalidPrincipal,
    InvalidCurrency,
    InvalidAnnualRate,
    InvalidApr,
    InvalidInflationRate,
    InvalidTenure,
    InvalidFee,
    InvalidCompoundingFrequency,
    VariableRateRequiresBenchmark,
    UnsupportedVariableRateMethod,
    RateResetOnFixedRateLoan,
    TooManyRateResets,
    InvalidRateResetOrder,
    RateResetOutOfRange,
    RateOverflow,
    ArithmeticOverflow,
    NegativeAmortization,
    NonPositiveNetDisbursement,
    InvalidCalendarDate,
    UnsupportedRecastInterestMethod,
}

impl fmt::Display for EmiError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::InvalidPrincipal => "principal must be positive",
            Self::InvalidCurrency => "currency code or minor-unit exponent is invalid",
            Self::InvalidAnnualRate => "annual rate is outside the supported range",
            Self::InvalidApr => "APR is outside the supported range",
            Self::InvalidInflationRate => "inflation assumption is outside the supported range",
            Self::InvalidTenure => "tenure must be between 1 and 600 months",
            Self::InvalidFee => "fees cannot be negative",
            Self::InvalidCompoundingFrequency => {
                "compound frequency must be 1, 2, 4 or 12 per year"
            }
            Self::VariableRateRequiresBenchmark => {
                "variable rates require a user-selected benchmark"
            }
            Self::UnsupportedVariableRateMethod => {
                "variable rates are supported only for compound and reducing-balance loans"
            }
            Self::RateResetOnFixedRateLoan => "fixed-rate loans cannot contain rate resets",
            Self::TooManyRateResets => "too many rate changes; maximum is 24",
            Self::InvalidRateResetOrder => {
                "rate changes must be strictly increasing by installment"
            }
            Self::RateResetOutOfRange => "rate change installment is outside the loan term",
            Self::RateOverflow => "rate conversion overflowed",
            Self::ArithmeticOverflow => "loan calculation exceeded the supported monetary range",
            Self::NegativeAmortization => "scheduled payment does not cover accrued interest",
            Self::NonPositiveNetDisbursement => {
                "fees and discounted interest consume the complete principal"
            }
            Self::InvalidCalendarDate => {
                "first repayment date is outside the supported calendar range"
            }
            Self::UnsupportedRecastInterestMethod => {
                "this interest method requires lender-confirmed recast terms"
            }
        })
    }
}

impl std::error::Error for EmiError {}

impl LoanTerms {
    pub fn validate(&self, rate_resets: &[RateReset]) -> Result<(), EmiError> {
        if self.principal_minor <= 0 {
            return Err(EmiError::InvalidPrincipal);
        }
        if !self
            .currency_code
            .iter()
            .all(|byte| byte.is_ascii_uppercase())
            || !(0..=3).contains(&self.minor_unit_exponent)
        {
            return Err(EmiError::InvalidCurrency);
        }
        if self.annual_rate_bps > MAX_ANNUAL_RATE_BPS {
            return Err(EmiError::InvalidAnnualRate);
        }
        if self.apr_bps.is_some_and(|apr| apr > MAX_ANNUAL_RATE_BPS) {
            return Err(EmiError::InvalidApr);
        }
        if self.tenure_months == 0 || self.tenure_months > MAX_TENURE_MONTHS {
            return Err(EmiError::InvalidTenure);
        }
        if self.upfront_fee_minor < 0 || self.monthly_fee_minor < 0 {
            return Err(EmiError::InvalidFee);
        }
        if self.interest_method == InterestMethod::Compound
            && !matches!(self.compounds_per_year, 1 | 2 | 4 | 12)
        {
            return Err(EmiError::InvalidCompoundingFrequency);
        }
        if self.rate_behavior == RateBehavior::Variable {
            if self.benchmark == RateBenchmark::None {
                return Err(EmiError::VariableRateRequiresBenchmark);
            }
            if !matches!(
                self.interest_method,
                InterestMethod::Compound | InterestMethod::ReducingBalance
            ) {
                return Err(EmiError::UnsupportedVariableRateMethod);
            }
        }
        if self.rate_behavior == RateBehavior::Fixed && !rate_resets.is_empty() {
            return Err(EmiError::RateResetOnFixedRateLoan);
        }
        if rate_resets.len() > MAX_RATE_RESETS {
            return Err(EmiError::TooManyRateResets);
        }

        let mut previous = 1_u16;
        for reset in rate_resets {
            if reset.effective_installment <= previous {
                return Err(EmiError::InvalidRateResetOrder);
            }
            if reset.effective_installment > self.tenure_months {
                return Err(EmiError::RateResetOutOfRange);
            }
            if reset.annual_rate_bps > MAX_ANNUAL_RATE_BPS {
                return Err(EmiError::InvalidAnnualRate);
            }
            previous = reset.effective_installment;
        }

        // Fail before schedule allocation if the anchor cannot be converted
        // to a Gregorian date supported by this bounded calendar helper.
        let _ = civil_from_days(self.first_due_epoch_day)?;
        Ok(())
    }
}

/// Computes the Fisher real-rate approximation using a nominal annual rate
/// and a user-supplied annual inflation assumption. Inflation is an analytics
/// input, not a lender rate or an automatically retrieved external value.
pub fn real_annual_rate_bps(
    nominal_rate_bps: u32,
    inflation_rate_bps: i32,
) -> Result<i32, EmiError> {
    if nominal_rate_bps > MAX_ANNUAL_RATE_BPS {
        return Err(EmiError::InvalidAnnualRate);
    }
    if inflation_rate_bps <= -10_000 || inflation_rate_bps > MAX_ANNUAL_RATE_BPS as i32 {
        return Err(EmiError::InvalidInflationRate);
    }
    let nominal = 1.0 + nominal_rate_bps as f64 / 10_000.0;
    let inflation = 1.0 + inflation_rate_bps as f64 / 10_000.0;
    let real_bps = ((nominal / inflation) - 1.0) * 10_000.0;
    if !real_bps.is_finite() || real_bps < i32::MIN as f64 || real_bps > i32::MAX as f64 {
        return Err(EmiError::RateOverflow);
    }
    Ok(real_bps.round() as i32)
}

/// Builds a complete monthly schedule with at most 600 cache-line-sized
/// installment records (38,400 bytes at the configured maximum tenure).
pub fn build_schedule(
    terms: &LoanTerms,
    rate_resets: &[RateReset],
) -> Result<LoanSchedule, EmiError> {
    terms.validate(rate_resets)?;

    let months = terms.tenure_months as usize;
    let mut installments = Vec::with_capacity(months);
    let mut balance = terms.principal_minor;
    let mut total_interest = 0_i64;
    let mut total_fees = terms.upfront_fee_minor;
    let mut total_installments = 0_i64;
    let mut active_rate = terms.annual_rate_bps;
    let mut active_monthly_rate =
        monthly_rate_fixed(terms.interest_method, active_rate, terms.compounds_per_year)?;
    let mut reset_index = 0_usize;
    let discount_interest = if terms.interest_method == InterestMethod::DiscountedUpfront {
        flat_interest_minor(
            terms.principal_minor,
            terms.annual_rate_bps,
            terms.tenure_months,
        )?
    } else {
        0
    };
    let net_disbursed = terms
        .principal_minor
        .checked_sub(terms.upfront_fee_minor)
        .and_then(|v| v.checked_sub(discount_interest))
        .ok_or(EmiError::ArithmeticOverflow)?;
    if net_disbursed <= 0 {
        return Err(EmiError::NonPositiveNetDisbursement);
    }

    let add_on_interest = if terms.interest_method == InterestMethod::AddOn {
        flat_interest_minor(
            terms.principal_minor,
            terms.annual_rate_bps,
            terms.tenure_months,
        )?
    } else {
        0
    };
    let mut level_payment = if matches!(
        terms.interest_method,
        InterestMethod::Compound | InterestMethod::ReducingBalance
    ) {
        Some(level_payment_minor(
            terms.principal_minor,
            active_monthly_rate,
            terms.tenure_months,
        )?)
    } else {
        None
    };

    for index in 0..months {
        let installment_number = (index + 1) as u16;
        while reset_index < rate_resets.len()
            && rate_resets[reset_index].effective_installment == installment_number
        {
            active_rate = rate_resets[reset_index].annual_rate_bps;
            let remaining_months = (months - index) as u16;
            active_monthly_rate =
                monthly_rate_fixed(terms.interest_method, active_rate, terms.compounds_per_year)?;
            level_payment = Some(level_payment_minor(
                balance,
                active_monthly_rate,
                remaining_months,
            )?);
            reset_index += 1;
        }

        let rate_for_period = active_rate;
        let due_epoch_day = add_months_preserving_anchor(terms.first_due_epoch_day, index as u16)?;
        let (principal_due, interest_due) = match terms.interest_method {
            InterestMethod::Simple => {
                let principal = equal_share(terms.principal_minor, months, index)?;
                let interest = ratio_round(
                    (balance as i128)
                        .checked_mul(active_rate as i128)
                        .ok_or(EmiError::ArithmeticOverflow)?,
                    MONTHLY_RATE_DENOMINATOR,
                )?;
                (principal.min(balance), interest)
            }
            InterestMethod::AddOn => (
                equal_share(terms.principal_minor, months, index)?,
                equal_share(add_on_interest, months, index)?,
            ),
            InterestMethod::DiscountedUpfront => (
                equal_share(terms.principal_minor, months, index)?.min(balance),
                0,
            ),
            InterestMethod::Compound | InterestMethod::ReducingBalance => {
                let interest = ratio_round(
                    (balance as i128)
                        .checked_mul(active_monthly_rate as i128)
                        .ok_or(EmiError::ArithmeticOverflow)?,
                    RATE_SCALE,
                )?;
                let payment = level_payment.ok_or(EmiError::ArithmeticOverflow)?;
                let due = if index + 1 == months {
                    balance
                        .checked_add(interest)
                        .ok_or(EmiError::ArithmeticOverflow)?
                } else {
                    payment
                };
                if due <= interest && balance > 0 {
                    return Err(EmiError::NegativeAmortization);
                }
                ((due - interest).min(balance), interest)
            }
        };

        balance = balance
            .checked_sub(principal_due)
            .ok_or(EmiError::ArithmeticOverflow)?;
        let monthly_fee = terms.monthly_fee_minor;
        let total_due = principal_due
            .checked_add(interest_due)
            .and_then(|v| v.checked_add(monthly_fee))
            .ok_or(EmiError::ArithmeticOverflow)?;
        total_interest = total_interest
            .checked_add(interest_due)
            .ok_or(EmiError::ArithmeticOverflow)?;
        total_fees = total_fees
            .checked_add(monthly_fee)
            .ok_or(EmiError::ArithmeticOverflow)?;
        total_installments = total_installments
            .checked_add(total_due)
            .ok_or(EmiError::ArithmeticOverflow)?;

        installments.push(Installment {
            number: installment_number,
            due_epoch_day,
            annual_rate_bps: rate_for_period,
            principal_due_minor: principal_due,
            interest_due_minor: interest_due,
            fees_due_minor: monthly_fee,
            total_due_minor: total_due,
            remaining_principal_minor: balance,
        });
    }

    if balance != 0 {
        return Err(EmiError::ArithmeticOverflow);
    }

    total_interest = total_interest
        .checked_add(discount_interest)
        .ok_or(EmiError::ArithmeticOverflow)?;
    let total_finance_charge = total_installments
        .checked_sub(net_disbursed)
        .ok_or(EmiError::ArithmeticOverflow)?;
    let effective_annual_rate = effective_annual_rate_bps(
        terms.interest_method,
        terms.annual_rate_bps,
        terms.compounds_per_year,
    )?;

    Ok(LoanSchedule {
        installments,
        loan_kind: terms.loan_kind,
        currency_code: terms.currency_code,
        minor_unit_exponent: terms.minor_unit_exponent,
        rate_behavior: terms.rate_behavior,
        benchmark: terms.benchmark,
        interest_method: terms.interest_method,
        nominal_annual_rate_bps: terms.annual_rate_bps,
        apr_bps: terms.apr_bps,
        face_principal_minor: terms.principal_minor,
        net_disbursed_minor: net_disbursed,
        total_principal_minor: terms.principal_minor,
        total_interest_minor: total_interest,
        total_fees_minor: total_fees,
        total_installments_minor: total_installments,
        total_finance_charge_minor: total_finance_charge,
        effective_annual_rate_bps: effective_annual_rate,
    })
}

fn monthly_rate_fixed(
    method: InterestMethod,
    annual_rate_bps: u32,
    compounds_per_year: u8,
) -> Result<u64, EmiError> {
    if method != InterestMethod::Compound {
        let numerator = (annual_rate_bps as u128)
            .checked_mul(RATE_SCALE as u128)
            .ok_or(EmiError::RateOverflow)?;
        let denominator = MONTHLY_RATE_DENOMINATOR as u128;
        let rounded = numerator
            .checked_add(denominator / 2)
            .ok_or(EmiError::RateOverflow)?
            / denominator;
        return u64::try_from(rounded).map_err(|_| EmiError::RateOverflow);
    }

    let frequency = compounds_per_year as f64;
    let nominal = annual_rate_bps as f64 / 10_000.0;
    let monthly = (1.0 + nominal / frequency).powf(frequency / 12.0) - 1.0;
    if !monthly.is_finite() || monthly < 0.0 || monthly > 1.0 {
        return Err(EmiError::RateOverflow);
    }
    let scaled = (monthly * RATE_SCALE as f64).round();
    if !scaled.is_finite() || scaled > u64::MAX as f64 {
        return Err(EmiError::RateOverflow);
    }
    Ok(scaled as u64)
}

fn level_payment_minor(
    principal: i64,
    monthly_rate_fixed: u64,
    months: u16,
) -> Result<i64, EmiError> {
    if principal <= 0 || months == 0 {
        return Err(EmiError::InvalidPrincipal);
    }
    if monthly_rate_fixed == 0 {
        return ceil_div_positive(principal, months as i64);
    }
    // Fixed-point annuity factor. q = 1 / (1 + r), represented in fixed-point units.
    // Exponentiation by squaring is bounded by log2(600) iterations and avoids
    // platform-specific floating-point rounding in the payment amount.
    let scale = RATE_SCALE as u128;
    let base = scale
        .checked_add(monthly_rate_fixed as u128)
        .ok_or(EmiError::ArithmeticOverflow)?;
    let q = scale
        .checked_mul(scale)
        .and_then(|v| v.checked_add(base / 2))
        .ok_or(EmiError::ArithmeticOverflow)?
        / base;
    let discount = fixed_pow_scaled(q, months)?;
    let denominator = scale
        .checked_sub(discount)
        .ok_or(EmiError::ArithmeticOverflow)?;
    if denominator == 0 {
        return Err(EmiError::ArithmeticOverflow);
    }
    let numerator = (principal as u128)
        .checked_mul(monthly_rate_fixed as u128)
        .ok_or(EmiError::ArithmeticOverflow)?;
    let payment = numerator
        .checked_add(denominator / 2)
        .ok_or(EmiError::ArithmeticOverflow)?
        / denominator;
    i64::try_from(payment).map_err(|_| EmiError::ArithmeticOverflow)
}

fn fixed_pow_scaled(mut base: u128, mut exponent: u16) -> Result<u128, EmiError> {
    let scale = RATE_SCALE as u128;
    let mut result = scale;
    while exponent != 0 {
        if exponent & 1 != 0 {
            result = result
                .checked_mul(base)
                .and_then(|v| v.checked_add(scale / 2))
                .ok_or(EmiError::ArithmeticOverflow)?
                / scale;
        }
        exponent >>= 1;
        if exponent != 0 {
            base = base
                .checked_mul(base)
                .and_then(|v| v.checked_add(scale / 2))
                .ok_or(EmiError::ArithmeticOverflow)?
                / scale;
        }
    }
    Ok(result)
}

fn flat_interest_minor(principal: i64, annual_rate_bps: u32, months: u16) -> Result<i64, EmiError> {
    let numerator = (principal as i128)
        .checked_mul(annual_rate_bps as i128)
        .and_then(|v| v.checked_mul(months as i128))
        .ok_or(EmiError::ArithmeticOverflow)?;
    ratio_round(numerator, MONTHLY_RATE_DENOMINATOR)
}

fn equal_share(total: i64, parts: usize, index: usize) -> Result<i64, EmiError> {
    if total < 0 || parts == 0 || index >= parts {
        return Err(EmiError::ArithmeticOverflow);
    }
    let divisor = parts as i64;
    let base = total / divisor;
    let remainder = total % divisor;
    base.checked_add(if (index as i64) < remainder { 1 } else { 0 })
        .ok_or(EmiError::ArithmeticOverflow)
}

fn ratio_round(numerator: i128, denominator: i128) -> Result<i64, EmiError> {
    if numerator < 0 || denominator <= 0 {
        return Err(EmiError::ArithmeticOverflow);
    }
    let rounded = numerator
        .checked_add(denominator / 2)
        .ok_or(EmiError::ArithmeticOverflow)?
        / denominator;
    i64::try_from(rounded).map_err(|_| EmiError::ArithmeticOverflow)
}

fn ceil_div_positive(value: i64, divisor: i64) -> Result<i64, EmiError> {
    if value < 0 || divisor <= 0 {
        return Err(EmiError::ArithmeticOverflow);
    }
    value
        .checked_add(divisor - 1)
        .ok_or(EmiError::ArithmeticOverflow)
        .map(|v| v / divisor)
}

fn effective_annual_rate_bps(
    method: InterestMethod,
    annual_rate_bps: u32,
    compounds_per_year: u8,
) -> Result<Option<u32>, EmiError> {
    match method {
        InterestMethod::Compound => {
            let m = compounds_per_year as f64;
            let nominal = annual_rate_bps as f64 / 10_000.0;
            let effective = (1.0 + nominal / m).powf(m) - 1.0;
            let scaled = (effective * 10_000.0).round();
            if !scaled.is_finite() || scaled < 0.0 || scaled > u32::MAX as f64 {
                return Err(EmiError::RateOverflow);
            }
            Ok(Some(scaled as u32))
        }
        InterestMethod::Simple
        | InterestMethod::ReducingBalance
        | InterestMethod::AddOn
        | InterestMethod::DiscountedUpfront => Ok(None),
    }
}

fn add_months_preserving_anchor(first_day: i64, month_offset: u16) -> Result<i64, EmiError> {
    let (year, month, day) = civil_from_days(first_day)?;
    let absolute_month = year
        .checked_mul(12)
        .and_then(|v| v.checked_add(month as i64 - 1))
        .and_then(|v| v.checked_add(month_offset as i64))
        .ok_or(EmiError::InvalidCalendarDate)?;
    let target_year = absolute_month.div_euclid(12);
    let target_month = absolute_month.rem_euclid(12) + 1;
    let target_day = day.min(days_in_month(target_year, target_month));
    days_from_civil(target_year, target_month, target_day)
}

// Proleptic Gregorian conversion (Howard Hinnant), using days since 1970-01-01.
fn civil_from_days(days: i64) -> Result<(i64, i64, i64), EmiError> {
    if !(-719_162..=2_932_896).contains(&days) {
        return Err(EmiError::InvalidCalendarDate);
    }
    let z = days
        .checked_add(719_468)
        .ok_or(EmiError::InvalidCalendarDate)?;
    let era = if z >= 0 { z } else { z - 146_096 }.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let mut year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = mp + if mp < 10 { 3 } else { -9 };
    if month <= 2 {
        year += 1;
    }
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return Err(EmiError::InvalidCalendarDate);
    }
    Ok((year, month, day))
}

fn days_from_civil(year: i64, month: i64, day: i64) -> Result<i64, EmiError> {
    if !(1..=12).contains(&month) || day < 1 || day > days_in_month(year, month) {
        return Err(EmiError::InvalidCalendarDate);
    }
    let adjusted_year = year - if month <= 2 { 1 } else { 0 };
    let era = if adjusted_year >= 0 {
        adjusted_year
    } else {
        adjusted_year - 399
    }
    .div_euclid(400);
    let yoe = adjusted_year - era * 400;
    let doy = (153 * (month + if month > 2 { -3 } else { 9 }) + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era.checked_mul(146_097)
        .and_then(|v| v.checked_add(doe))
        .and_then(|v| v.checked_sub(719_468))
        .ok_or(EmiError::InvalidCalendarDate)
}

fn days_in_month(year: i64, month: i64) -> i64 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if is_leap_year(year) => 29,
        2 => 28,
        _ => 0,
    }
}

fn is_leap_year(year: i64) -> bool {
    year.rem_euclid(4) == 0 && (year.rem_euclid(100) != 0 || year.rem_euclid(400) == 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn terms(method: InterestMethod) -> LoanTerms {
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
            tenure_months: 12,
            upfront_fee_minor: 500,
            monthly_fee_minor: 25,
            first_due_epoch_day: 20_119, // 2025-01-31
        }
    }

    #[test]
    fn currency_metadata_is_validated_before_calculation() {
        let mut input = terms(InterestMethod::ReducingBalance);
        input.currency_code = *b"inr";
        assert_eq!(input.validate(&[]), Err(EmiError::InvalidCurrency));
        input.currency_code = *b"INR";
        input.minor_unit_exponent = 4;
        assert_eq!(input.validate(&[]), Err(EmiError::InvalidCurrency));
    }

    #[test]
    fn zero_interest_reducing_balance_reconciles_exactly() {
        let mut input = terms(InterestMethod::ReducingBalance);
        input.annual_rate_bps = 0;
        input.upfront_fee_minor = 0;
        input.monthly_fee_minor = 0;
        let schedule = build_schedule(&input, &[]).unwrap();
        assert_eq!(schedule.total_principal_minor, 1_000_000);
        assert_eq!(schedule.total_interest_minor, 0);
        assert_eq!(schedule.total_installments_minor, 1_000_000);
        assert_eq!(
            schedule
                .installments
                .last()
                .unwrap()
                .remaining_principal_minor,
            0
        );
    }

    #[test]
    fn reducing_balance_schedule_reconciles_and_has_final_adjustment() {
        let input = terms(InterestMethod::ReducingBalance);
        let schedule = build_schedule(&input, &[]).unwrap();
        let principal: i64 = schedule
            .installments
            .iter()
            .map(|v| v.principal_due_minor)
            .sum();
        let interest: i64 = schedule
            .installments
            .iter()
            .map(|v| v.interest_due_minor)
            .sum();
        assert_eq!(principal, input.principal_minor);
        assert_eq!(interest + 0, schedule.total_interest_minor);
        assert_eq!(
            schedule
                .installments
                .last()
                .unwrap()
                .remaining_principal_minor,
            0
        );
        assert_eq!(schedule.installments.len(), 12);
        assert_eq!(std::mem::size_of::<Installment>(), 64);
        assert_eq!(std::mem::align_of::<Installment>(), 64);
        assert!(MAX_INSTALLMENT_BUFFER_BYTES <= 100 * 1024);
    }

    #[test]
    fn simple_interest_uses_equal_principal_and_non_compounded_interest() {
        let input = terms(InterestMethod::Simple);
        let schedule = build_schedule(&input, &[]).unwrap();
        assert!(
            schedule.installments[0].principal_due_minor
                >= schedule.installments[1].principal_due_minor
        );
        assert!(
            schedule.installments[0].interest_due_minor
                > schedule.installments[11].interest_due_minor
        );
        assert_eq!(
            schedule
                .installments
                .last()
                .unwrap()
                .remaining_principal_minor,
            0
        );
    }

    #[test]
    fn add_on_interest_uses_original_principal_for_full_term() {
        let input = terms(InterestMethod::AddOn);
        let schedule = build_schedule(&input, &[]).unwrap();
        assert_eq!(schedule.total_interest_minor, 120_000); // 1,000,000 * 12% * 1 year
        assert_eq!(
            schedule
                .installments
                .iter()
                .map(|v| v.interest_due_minor)
                .sum::<i64>(),
            120_000
        );
    }

    #[test]
    fn discounted_interest_is_withheld_from_proceeds_not_double_charged() {
        let input = terms(InterestMethod::DiscountedUpfront);
        let schedule = build_schedule(&input, &[]).unwrap();
        assert_eq!(schedule.total_interest_minor, 120_000);
        assert_eq!(schedule.net_disbursed_minor, 879_500);
        assert_eq!(
            schedule
                .installments
                .iter()
                .map(|v| v.interest_due_minor)
                .sum::<i64>(),
            0
        );
        assert_eq!(schedule.total_installments_minor, 1_000_300);
    }

    #[test]
    fn compound_effective_annual_rate_reflects_frequency() {
        let input = terms(InterestMethod::Compound);
        let schedule = build_schedule(&input, &[]).unwrap();
        assert_eq!(schedule.effective_annual_rate_bps, Some(1_268));
    }

    #[test]
    fn variable_rate_changes_are_applied_at_declared_installment() {
        let mut input = terms(InterestMethod::ReducingBalance);
        input.rate_behavior = RateBehavior::Variable;
        input.benchmark = RateBenchmark::Prime;
        let resets = [RateReset {
            effective_installment: 7,
            annual_rate_bps: 1_800,
        }];
        let schedule = build_schedule(&input, &resets).unwrap();
        assert_eq!(schedule.installments[5].annual_rate_bps, 1_200);
        assert_eq!(schedule.installments[6].annual_rate_bps, 1_800);
    }

    #[test]
    fn variable_rate_requires_manual_benchmark_and_supported_method() {
        let mut input = terms(InterestMethod::AddOn);
        input.rate_behavior = RateBehavior::Variable;
        assert_eq!(
            input.validate(&[]),
            Err(EmiError::VariableRateRequiresBenchmark)
        );
        input.benchmark = RateBenchmark::Prime;
        assert_eq!(
            input.validate(&[]),
            Err(EmiError::UnsupportedVariableRateMethod)
        );
    }

    #[test]
    fn monthly_due_dates_preserve_anchor_day_across_leap_february() {
        let first = terms(InterestMethod::Simple).first_due_epoch_day;
        assert_eq!(
            civil_from_days(add_months_preserving_anchor(first, 0).unwrap()).unwrap(),
            (2025, 1, 31)
        );
        assert_eq!(
            civil_from_days(add_months_preserving_anchor(first, 1).unwrap()).unwrap(),
            (2025, 2, 28)
        );
        assert_eq!(
            civil_from_days(add_months_preserving_anchor(first, 2).unwrap()).unwrap(),
            (2025, 3, 31)
        );
        let leap = days_from_civil(2024, 1, 31).unwrap();
        assert_eq!(
            civil_from_days(add_months_preserving_anchor(leap, 1).unwrap()).unwrap(),
            (2024, 2, 29)
        );
    }

    #[test]
    fn tenure_and_rate_reset_limits_are_enforced_before_allocation() {
        let mut input = terms(InterestMethod::ReducingBalance);
        input.tenure_months = MAX_TENURE_MONTHS + 1;
        assert_eq!(input.validate(&[]), Err(EmiError::InvalidTenure));
        input.tenure_months = 12;
        input.rate_behavior = RateBehavior::Variable;
        input.benchmark = RateBenchmark::Prime;
        let resets = (0..=MAX_RATE_RESETS)
            .map(|i| RateReset {
                effective_installment: i as u16 + 2,
                annual_rate_bps: 1_200,
            })
            .collect::<Vec<_>>();
        assert_eq!(input.validate(&resets), Err(EmiError::TooManyRateResets));
    }

    #[test]
    fn nonpositive_net_proceeds_are_rejected() {
        let mut input = terms(InterestMethod::DiscountedUpfront);
        input.annual_rate_bps = 100_000;
        input.tenure_months = 600;
        input.upfront_fee_minor = input.principal_minor;
        assert_eq!(
            build_schedule(&input, &[]),
            Err(EmiError::NonPositiveNetDisbursement)
        );
    }
    #[test]
    fn real_rate_uses_user_provided_inflation_assumption() {
        assert_eq!(real_annual_rate_bps(1_200, 500).unwrap(), 667);
        assert!(matches!(
            real_annual_rate_bps(1_200, -10_000),
            Err(EmiError::InvalidInflationRate)
        ));
    }
}
