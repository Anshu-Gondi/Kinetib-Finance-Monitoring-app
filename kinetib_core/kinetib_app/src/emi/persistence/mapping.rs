//! Checked conversion between database rows and the application EMI model.
//! Invalid persisted values fail closed instead of being normalized.

use super::*;

pub(in crate::emi) fn schedule_summary(
    schedule: &kinetib_finance::emi::LoanSchedule,
) -> EmiScheduleSummary {
    EmiScheduleSummary {
        net_disbursed_minor: schedule.net_disbursed_minor,
        total_principal_minor: schedule.total_principal_minor,
        total_interest_minor: schedule.total_interest_minor,
        total_fees_minor: schedule.total_fees_minor,
        total_installments_minor: schedule.total_installments_minor,
        total_finance_charge_minor: schedule.total_finance_charge_minor,
        effective_annual_rate_bps: schedule.effective_annual_rate_bps,
    }
}

pub(in crate::emi) fn map_pg_account(
    row: kinetib_db::emi::EmiAccountRow,
) -> Result<EmiAccountView, EmiServiceError> {
    map_account_fields(
        row.id,
        row.sync_id,
        row.revision,
        row.schedule_revision,
        row.loan_kind as i64,
        row.currency_code,
        row.minor_unit_exponent as i64,
        row.principal_minor,
        row.annual_rate_bps as i64,
        row.apr_bps.map(i64::from),
        row.rate_behavior as i64,
        row.benchmark as i64,
        row.interest_method as i64,
        row.compounds_per_year as i64,
        row.tenure_months as i64,
        row.upfront_fee_minor,
        row.monthly_fee_minor,
        row.first_due_epoch_day,
        row.is_active,
    )
}

pub(in crate::emi) fn map_local_account(
    row: kinetib_db_local::emi::EmiAccountRow,
) -> Result<EmiAccountView, EmiServiceError> {
    map_account_fields(
        row.id,
        row.sync_id,
        row.revision,
        row.schedule_revision,
        row.loan_kind,
        row.currency_code,
        row.minor_unit_exponent,
        row.principal_minor,
        row.annual_rate_bps,
        row.apr_bps,
        row.rate_behavior,
        row.benchmark,
        row.interest_method,
        row.compounds_per_year,
        row.tenure_months,
        row.upfront_fee_minor,
        row.monthly_fee_minor,
        row.first_due_epoch_day,
        row.is_active,
    )
}

#[allow(clippy::too_many_arguments)]
fn map_account_fields(
    id: i64,
    sync_id: Uuid,
    revision: i64,
    schedule_revision: i64,
    loan_kind: i64,
    currency_code: String,
    minor_unit_exponent: i64,
    principal_minor: i64,
    annual_rate_bps: i64,
    apr_bps: Option<i64>,
    rate_behavior: i64,
    benchmark: i64,
    interest_method: i64,
    compounds_per_year: i64,
    tenure_months: i64,
    upfront_fee_minor: i64,
    monthly_fee_minor: i64,
    first_due_epoch_day: i64,
    is_active: bool,
) -> Result<EmiAccountView, EmiServiceError> {
    if id <= 0 || sync_id.is_nil() || revision <= 0 || schedule_revision <= 0 {
        return Err(EmiServiceError::InvalidStoredRecord);
    }
    let currency_code: [u8; 3] = currency_code
        .as_bytes()
        .try_into()
        .map_err(|_| EmiServiceError::InvalidStoredRecord)?;
    let terms = LoanTerms {
        loan_kind: parse_loan_kind(loan_kind)?,
        currency_code,
        minor_unit_exponent: u8::try_from(minor_unit_exponent)
            .map_err(|_| EmiServiceError::InvalidStoredRecord)?,
        principal_minor,
        annual_rate_bps: u32::try_from(annual_rate_bps)
            .map_err(|_| EmiServiceError::InvalidStoredRecord)?,
        apr_bps: apr_bps
            .map(u32::try_from)
            .transpose()
            .map_err(|_| EmiServiceError::InvalidStoredRecord)?,
        rate_behavior: parse_rate_behavior(rate_behavior)?,
        benchmark: parse_benchmark(benchmark)?,
        interest_method: parse_interest_method(interest_method)?,
        compounds_per_year: u8::try_from(compounds_per_year)
            .map_err(|_| EmiServiceError::InvalidStoredRecord)?,
        tenure_months: u16::try_from(tenure_months)
            .map_err(|_| EmiServiceError::InvalidStoredRecord)?,
        upfront_fee_minor,
        monthly_fee_minor,
        first_due_epoch_day,
    };
    terms
        .validate(&[])
        .map_err(|_| EmiServiceError::InvalidStoredRecord)?;
    Ok(EmiAccountView {
        id,
        sync_id,
        revision,
        schedule_revision,
        terms,
        is_active,
    })
}

pub(super) fn map_pg_installment(
    row: kinetib_db::emi::EmiInstallmentRow,
) -> Result<EmiInstallmentView, EmiServiceError> {
    map_installment_fields(
        row.id,
        row.sync_id,
        row.revision,
        row.schedule_revision,
        row.installment_number as i64,
        row.due_epoch_day,
        row.annual_rate_bps as i64,
        row.principal_due_minor,
        row.interest_due_minor,
        row.fees_due_minor,
        row.total_due_minor,
        row.remaining_principal_minor,
        row.paid_minor,
        row.principal_paid_minor,
        row.interest_paid_minor,
        row.fees_paid_minor,
        row.outstanding_minor,
        row.is_active,
    )
}

pub(super) fn map_local_installment(
    row: kinetib_db_local::emi::EmiInstallmentRow,
) -> Result<EmiInstallmentView, EmiServiceError> {
    map_installment_fields(
        row.id,
        row.sync_id,
        row.revision,
        row.schedule_revision,
        row.installment_number,
        row.due_epoch_day,
        row.annual_rate_bps,
        row.principal_due_minor,
        row.interest_due_minor,
        row.fees_due_minor,
        row.total_due_minor,
        row.remaining_principal_minor,
        row.paid_minor,
        row.principal_paid_minor,
        row.interest_paid_minor,
        row.fees_paid_minor,
        row.outstanding_minor,
        row.is_active,
    )
}

#[allow(clippy::too_many_arguments)]
fn map_installment_fields(
    id: i64,
    sync_id: Uuid,
    revision: i64,
    schedule_revision: i64,
    installment_number: i64,
    due_epoch_day: i64,
    annual_rate_bps: i64,
    principal_due_minor: i64,
    interest_due_minor: i64,
    fees_due_minor: i64,
    total_due_minor: i64,
    remaining_principal_minor: i64,
    paid_minor: i64,
    principal_paid_minor: i64,
    interest_paid_minor: i64,
    fees_paid_minor: i64,
    outstanding_minor: i64,
    is_active: bool,
) -> Result<EmiInstallmentView, EmiServiceError> {
    let component_total = principal_due_minor
        .checked_add(interest_due_minor)
        .and_then(|value| value.checked_add(fees_due_minor));
    let paid_components = principal_paid_minor
        .checked_add(interest_paid_minor)
        .and_then(|value| value.checked_add(fees_paid_minor));
    if id <= 0
        || sync_id.is_nil()
        || revision <= 0
        || schedule_revision <= 0
        || !(1..=600).contains(&installment_number)
        || !(0..=i64::from(kinetib_finance::emi::MAX_ANNUAL_RATE_BPS)).contains(&annual_rate_bps)
        || [
            principal_due_minor,
            interest_due_minor,
            fees_due_minor,
            total_due_minor,
            remaining_principal_minor,
            paid_minor,
            principal_paid_minor,
            interest_paid_minor,
            fees_paid_minor,
            outstanding_minor,
        ]
        .iter()
        .any(|v| *v < 0)
        || component_total != Some(total_due_minor)
        || paid_components != Some(paid_minor)
        || paid_minor.checked_add(outstanding_minor) != Some(total_due_minor)
    {
        return Err(EmiServiceError::InvalidStoredRecord);
    }
    Ok(EmiInstallmentView {
        id,
        sync_id,
        revision,
        schedule_revision,
        installment_number: installment_number as u16,
        due_epoch_day,
        annual_rate_bps: u32::try_from(annual_rate_bps)
            .map_err(|_| EmiServiceError::InvalidStoredRecord)?,
        principal_due_minor,
        interest_due_minor,
        fees_due_minor,
        total_due_minor,
        remaining_principal_minor,
        paid_minor,
        principal_paid_minor,
        interest_paid_minor,
        fees_paid_minor,
        outstanding_minor,
        is_active,
    })
}

pub(super) fn map_pg_rate_history(
    row: kinetib_db::emi::EmiRateHistoryRow,
) -> Result<EmiRateHistoryView, EmiServiceError> {
    map_rate_history_fields(
        row.event_id,
        row.effective_installment as i64,
        row.annual_rate_bps as i64,
        &row.event_kind,
        row.recorded_at_unix,
    )
}

pub(super) fn map_local_rate_history(
    row: kinetib_db_local::emi::EmiRateHistoryRow,
) -> Result<EmiRateHistoryView, EmiServiceError> {
    map_rate_history_fields(
        row.event_id,
        row.effective_installment,
        row.annual_rate_bps,
        &row.event_kind,
        row.recorded_at_unix,
    )
}

pub(super) fn map_rate_history_fields(
    event_id: Uuid,
    effective_installment: i64,
    annual_rate_bps: i64,
    event_kind: &str,
    recorded_at_unix: i64,
) -> Result<EmiRateHistoryView, EmiServiceError> {
    if event_id.is_nil()
        || !(1..=600).contains(&effective_installment)
        || !(0..=100_000).contains(&annual_rate_bps)
        || recorded_at_unix < 0
    {
        return Err(EmiServiceError::InvalidStoredRecord);
    }
    let kind = match event_kind {
        "initial_rate" => EmiRateHistoryKind::InitialRate,
        "rate_reset" => EmiRateHistoryKind::RateReset,
        "rate_revision" => EmiRateHistoryKind::RateRevision,
        _ => return Err(EmiServiceError::InvalidStoredRecord),
    };
    Ok(EmiRateHistoryView {
        event_id,
        effective_installment: u16::try_from(effective_installment)
            .map_err(|_| EmiServiceError::InvalidStoredRecord)?,
        annual_rate_bps: u32::try_from(annual_rate_bps)
            .map_err(|_| EmiServiceError::InvalidStoredRecord)?,
        kind,
        recorded_at_unix,
    })
}

fn parse_loan_kind(value: i64) -> Result<LoanKind, EmiServiceError> {
    match value {
        1 => Ok(LoanKind::Personal),
        2 => Ok(LoanKind::Home),
        3 => Ok(LoanKind::Vehicle),
        4 => Ok(LoanKind::Education),
        5 => Ok(LoanKind::Business),
        6 => Ok(LoanKind::Medical),
        255 => Ok(LoanKind::Other),
        _ => Err(EmiServiceError::InvalidStoredRecord),
    }
}

fn parse_rate_behavior(value: i64) -> Result<RateBehavior, EmiServiceError> {
    match value {
        1 => Ok(RateBehavior::Fixed),
        2 => Ok(RateBehavior::Variable),
        _ => Err(EmiServiceError::InvalidStoredRecord),
    }
}

fn parse_benchmark(value: i64) -> Result<RateBenchmark, EmiServiceError> {
    match value {
        0 => Ok(RateBenchmark::None),
        1 => Ok(RateBenchmark::Prime),
        2 => Ok(RateBenchmark::UserDefined),
        _ => Err(EmiServiceError::InvalidStoredRecord),
    }
}

fn parse_interest_method(value: i64) -> Result<InterestMethod, EmiServiceError> {
    match value {
        1 => Ok(InterestMethod::Simple),
        2 => Ok(InterestMethod::Compound),
        3 => Ok(InterestMethod::ReducingBalance),
        4 => Ok(InterestMethod::AddOn),
        5 => Ok(InterestMethod::DiscountedUpfront),
        _ => Err(EmiServiceError::InvalidStoredRecord),
    }
}
