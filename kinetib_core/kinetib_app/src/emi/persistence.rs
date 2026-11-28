//! Authenticated application services for persisted EMI and budget commitments.
//!
//! This module keeps the LocalOnly and CloudSync stores separate. The kernel
//! selects exactly one service from the session storage mode; no fallback is
//! performed when a selected store is unavailable.

use crate::auth::AuthenticatedPrincipal;
use kinetib_db::DbContext;
use kinetib_db_local::LocalDbContext;
use kinetib_finance::emi::{
    build_schedule, EmiError, InterestMethod, LoanKind, LoanTerms, RateBehavior, RateBenchmark,
    RateReset,
};
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use thiserror::Error;
use uuid::Uuid;

mod mapping;
#[cfg(test)]
use mapping::map_rate_history_fields;
pub(super) use mapping::{map_local_account, map_pg_account, schedule_summary};
use mapping::{
    map_local_installment, map_local_rate_history, map_pg_installment, map_pg_rate_history,
};

pub const MAX_EMI_ACCOUNTS_PER_RESPONSE: usize = 32;
pub const MAX_EMI_INSTALLMENTS_PER_RESPONSE: usize = 64;

#[derive(Debug, Clone)]
pub struct NewEmiAccount {
    /// Stable identity supplied by the caller and retained across retries.
    pub sync_id: Uuid,
    /// Stable IDs for the bounded schedule, supplied with the create request so
    /// replaying the same request does not generate different child identities.
    pub installment_sync_ids: Vec<Uuid>,
    pub terms: LoanTerms,
    pub rate_resets: Vec<RateReset>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EmiAccountView {
    pub id: i64,
    pub sync_id: Uuid,
    pub revision: i64,
    pub schedule_revision: i64,
    pub terms: LoanTerms,
    pub is_active: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EmiInstallmentView {
    pub id: i64,
    pub sync_id: Uuid,
    pub revision: i64,
    pub schedule_revision: i64,
    pub installment_number: u16,
    pub due_epoch_day: i64,
    pub annual_rate_bps: u32,
    pub principal_due_minor: i64,
    pub interest_due_minor: i64,
    pub fees_due_minor: i64,
    pub total_due_minor: i64,
    pub remaining_principal_minor: i64,
    pub paid_minor: i64,
    pub principal_paid_minor: i64,
    pub interest_paid_minor: i64,
    pub fees_paid_minor: i64,
    pub outstanding_minor: i64,
    pub is_active: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EmiRateHistoryKind {
    InitialRate,
    RateReset,
    RateRevision,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EmiRateHistoryView {
    pub event_id: Uuid,
    pub effective_installment: u16,
    pub annual_rate_bps: u32,
    pub kind: EmiRateHistoryKind,
    pub recorded_at_unix: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EmiScheduleSummary {
    pub net_disbursed_minor: i64,
    pub total_principal_minor: i64,
    pub total_interest_minor: i64,
    pub total_fees_minor: i64,
    pub total_installments_minor: i64,
    pub total_finance_charge_minor: i64,
    pub effective_annual_rate_bps: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CreatedEmiAccount {
    pub account: EmiAccountView,
    pub schedule: EmiScheduleSummary,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EmiAllocationKind {
    Installment,
    PrincipalPrepayment,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EmiPaymentAllocation {
    pub allocation_id: Uuid,
    pub account_sync_id: Uuid,
    pub installment_sync_id: Option<Uuid>,
    pub transaction_sync_id: Uuid,
    pub kind: EmiAllocationKind,
    pub effective_installment: u16,
    pub amount_minor: i64,
    pub principal_paid_minor: i64,
    pub interest_paid_minor: i64,
    pub fees_paid_minor: i64,
    pub created_at_unix: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EmiPaymentReversal {
    pub reversal_id: Uuid,
    pub allocation_id: Uuid,
    pub amount_minor: i64,
    pub principal_reversed_minor: i64,
    pub interest_reversed_minor: i64,
    pub fees_reversed_minor: i64,
    pub reason: String,
    pub created_at_unix: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EmiBudgetCommitment {
    pub account_sync_id: Uuid,
    pub installment_sync_id: Uuid,
    pub budget_id: i64,
    /// User-confirmed budget currency. Existing budget allocations are fixed
    /// at a two-decimal minor-unit scale; other exponents are rejected.
    pub currency_code: String,
    pub expected_revision: Option<i64>,
    pub updated_at_unix: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlannedCommitments {
    pub amount_minor: i64,
    pub currency_code: Option<String>,
    pub minor_unit_exponent: Option<u8>,
}

#[derive(Debug, Error)]
pub enum EmiServiceError {
    #[error("invalid EMI input or identity")]
    InvalidInput,
    #[error("EMI account or installment was not found or is no longer active")]
    NotFoundOrStale,
    #[error("EMI schedule calculation failed: {0}")]
    Calculation(#[from] EmiError),
    #[error("EMI database operation failed")]
    Database,
    #[error("stored EMI account or installment is invalid")]
    InvalidStoredRecord,
    #[error("EMI response exceeded its bounded result limit")]
    ResponseTooLarge,
}

pub async fn create_account(
    db: &DbContext,
    principal: &AuthenticatedPrincipal,
    input: &NewEmiAccount,
    now_unix: i64,
) -> Result<CreatedEmiAccount, EmiServiceError> {
    let schedule = validate_and_build_schedule(input, now_unix)?;
    let summary = schedule_summary(&schedule);
    let request_hash = account_request_fingerprint(input);
    let row = kinetib_db::emi::create_account_with_schedule(
        &db.pool,
        principal.user_id(),
        input.sync_id,
        &request_hash,
        &input.terms,
        &input.rate_resets,
        &input.installment_sync_ids,
        &schedule.installments,
        now_unix,
    )
    .await
    .map_err(map_pg_error)?;
    Ok(CreatedEmiAccount {
        account: map_pg_account(row)?,
        schedule: summary,
    })
}

pub async fn create_account_local(
    db: &LocalDbContext,
    principal: &AuthenticatedPrincipal,
    input: &NewEmiAccount,
    now_unix: i64,
) -> Result<CreatedEmiAccount, EmiServiceError> {
    let schedule = validate_and_build_schedule(input, now_unix)?;
    let summary = schedule_summary(&schedule);
    let request_hash = account_request_fingerprint(input);
    let row = kinetib_db_local::emi::create_account_with_schedule(
        db,
        principal.user_id(),
        input.sync_id,
        &request_hash,
        &input.terms,
        &input.rate_resets,
        &input.installment_sync_ids,
        &schedule.installments,
        now_unix,
    )
    .await
    .map_err(map_sqlite_error)?;
    Ok(CreatedEmiAccount {
        account: map_local_account(row)?,
        schedule: summary,
    })
}

pub async fn list_accounts(
    db: &DbContext,
    principal: &AuthenticatedPrincipal,
) -> Result<Vec<EmiAccountView>, EmiServiceError> {
    let rows = kinetib_db::emi::list_accounts(&db.pool, principal.user_id())
        .await
        .map_err(map_pg_error)?;
    if rows.len() > MAX_EMI_ACCOUNTS_PER_RESPONSE {
        return Err(EmiServiceError::ResponseTooLarge);
    }
    rows.into_iter().map(map_pg_account).collect()
}

pub async fn list_accounts_local(
    db: &LocalDbContext,
    principal: &AuthenticatedPrincipal,
) -> Result<Vec<EmiAccountView>, EmiServiceError> {
    let rows = kinetib_db_local::emi::list_accounts(db, principal.user_id())
        .await
        .map_err(map_sqlite_error)?;
    if rows.len() > MAX_EMI_ACCOUNTS_PER_RESPONSE {
        return Err(EmiServiceError::ResponseTooLarge);
    }
    rows.into_iter().map(map_local_account).collect()
}

pub async fn list_installments(
    db: &DbContext,
    principal: &AuthenticatedPrincipal,
    account_sync_id: Uuid,
    after_installment: u16,
    page_size: u16,
) -> Result<Vec<EmiInstallmentView>, EmiServiceError> {
    validate_installment_page(account_sync_id, after_installment, page_size)?;
    let rows = kinetib_db::emi::list_installments(
        &db.pool,
        principal.user_id(),
        account_sync_id,
        after_installment as i16,
        i64::from(page_size),
    )
    .await
    .map_err(map_pg_error)?;
    rows.into_iter().map(map_pg_installment).collect()
}

pub async fn list_installments_local(
    db: &LocalDbContext,
    principal: &AuthenticatedPrincipal,
    account_sync_id: Uuid,
    after_installment: u16,
    page_size: u16,
) -> Result<Vec<EmiInstallmentView>, EmiServiceError> {
    validate_installment_page(account_sync_id, after_installment, page_size)?;
    let rows = kinetib_db_local::emi::list_installments(
        db,
        principal.user_id(),
        account_sync_id,
        i64::from(after_installment),
        i64::from(page_size),
    )
    .await
    .map_err(map_sqlite_error)?;
    rows.into_iter().map(map_local_installment).collect()
}

pub async fn list_rate_history(
    db: &DbContext,
    principal: &AuthenticatedPrincipal,
    account_sync_id: Uuid,
) -> Result<Vec<EmiRateHistoryView>, EmiServiceError> {
    validate_account_identity(account_sync_id)?;
    let rows = kinetib_db::emi::list_rate_history(&db.pool, principal.user_id(), account_sync_id)
        .await
        .map_err(map_pg_error)?;
    rows.into_iter().map(map_pg_rate_history).collect()
}

pub async fn list_rate_history_local(
    db: &LocalDbContext,
    principal: &AuthenticatedPrincipal,
    account_sync_id: Uuid,
) -> Result<Vec<EmiRateHistoryView>, EmiServiceError> {
    validate_account_identity(account_sync_id)?;
    let rows = kinetib_db_local::emi::list_rate_history(db, principal.user_id(), account_sync_id)
        .await
        .map_err(map_sqlite_error)?;
    rows.into_iter().map(map_local_rate_history).collect()
}

pub async fn confirm_payment_source(
    db: &DbContext,
    principal: &AuthenticatedPrincipal,
    transaction_sync_id: Uuid,
    currency_code: &str,
    minor_unit_exponent: u8,
    source_amount_minor: i64,
    confirmed_at_unix: i64,
) -> Result<(), EmiServiceError> {
    validate_payment_source(
        transaction_sync_id,
        currency_code,
        minor_unit_exponent,
        source_amount_minor,
        confirmed_at_unix,
    )?;
    kinetib_db::emi::confirm_payment_source(
        &db.pool,
        principal.user_id(),
        transaction_sync_id,
        currency_code,
        minor_unit_exponent,
        source_amount_minor,
        confirmed_at_unix,
    )
    .await
    .map_err(map_pg_error)
}

pub async fn confirm_payment_source_local(
    db: &LocalDbContext,
    principal: &AuthenticatedPrincipal,
    transaction_sync_id: Uuid,
    currency_code: &str,
    minor_unit_exponent: u8,
    source_amount_minor: i64,
    confirmed_at_unix: i64,
) -> Result<(), EmiServiceError> {
    validate_payment_source(
        transaction_sync_id,
        currency_code,
        minor_unit_exponent,
        source_amount_minor,
        confirmed_at_unix,
    )?;
    kinetib_db_local::emi::confirm_payment_source(
        db,
        principal.user_id(),
        transaction_sync_id,
        currency_code,
        minor_unit_exponent,
        source_amount_minor,
        confirmed_at_unix,
    )
    .await
    .map_err(map_sqlite_error)
}

pub async fn allocate_payment(
    db: &DbContext,
    principal: &AuthenticatedPrincipal,
    allocation: EmiPaymentAllocation,
) -> Result<(), EmiServiceError> {
    validate_allocation(&allocation)?;
    kinetib_db::emi::allocate_payment(
        &db.pool,
        principal.user_id(),
        allocation.allocation_id,
        allocation.account_sync_id,
        allocation.installment_sync_id,
        allocation.transaction_sync_id,
        to_pg_allocation_kind(allocation.kind),
        allocation.effective_installment,
        allocation.amount_minor,
        allocation.principal_paid_minor,
        allocation.interest_paid_minor,
        allocation.fees_paid_minor,
        allocation.created_at_unix,
    )
    .await
    .map_err(map_pg_error)
}

pub async fn allocate_payment_local(
    db: &LocalDbContext,
    principal: &AuthenticatedPrincipal,
    allocation: EmiPaymentAllocation,
) -> Result<(), EmiServiceError> {
    validate_allocation(&allocation)?;
    kinetib_db_local::emi::allocate_payment(
        db,
        principal.user_id(),
        allocation.allocation_id,
        allocation.account_sync_id,
        allocation.installment_sync_id,
        allocation.transaction_sync_id,
        to_local_allocation_kind(allocation.kind),
        allocation.effective_installment,
        allocation.amount_minor,
        allocation.principal_paid_minor,
        allocation.interest_paid_minor,
        allocation.fees_paid_minor,
        allocation.created_at_unix,
    )
    .await
    .map_err(map_sqlite_error)
}

pub async fn reverse_payment_allocation(
    db: &DbContext,
    principal: &AuthenticatedPrincipal,
    reversal: &EmiPaymentReversal,
) -> Result<(), EmiServiceError> {
    validate_reversal(reversal)?;
    kinetib_db::emi::reverse_payment_allocation(
        &db.pool,
        principal.user_id(),
        reversal.reversal_id,
        reversal.allocation_id,
        reversal.amount_minor,
        reversal.principal_reversed_minor,
        reversal.interest_reversed_minor,
        reversal.fees_reversed_minor,
        &reversal.reason,
        reversal.created_at_unix,
    )
    .await
    .map_err(map_pg_error)
}

pub async fn reverse_payment_allocation_local(
    db: &LocalDbContext,
    principal: &AuthenticatedPrincipal,
    reversal: &EmiPaymentReversal,
) -> Result<(), EmiServiceError> {
    validate_reversal(reversal)?;
    kinetib_db_local::emi::reverse_payment_allocation(
        db,
        principal.user_id(),
        reversal.reversal_id,
        reversal.allocation_id,
        reversal.amount_minor,
        reversal.principal_reversed_minor,
        reversal.interest_reversed_minor,
        reversal.fees_reversed_minor,
        &reversal.reason,
        reversal.created_at_unix,
    )
    .await
    .map_err(map_sqlite_error)
}

pub async fn assign_budget_commitment(
    db: &DbContext,
    principal: &AuthenticatedPrincipal,
    commitment: &EmiBudgetCommitment,
) -> Result<(), EmiServiceError> {
    validate_commitment(commitment)?;
    kinetib_db::emi::assign_budget_commitment(
        &db.pool,
        principal.user_id(),
        commitment.account_sync_id,
        commitment.installment_sync_id,
        commitment.budget_id,
        &commitment.currency_code,
        2,
        commitment.expected_revision,
        commitment.updated_at_unix,
    )
    .await
    .map_err(map_pg_error)
}

pub async fn assign_budget_commitment_local(
    db: &LocalDbContext,
    principal: &AuthenticatedPrincipal,
    commitment: &EmiBudgetCommitment,
) -> Result<(), EmiServiceError> {
    validate_commitment(commitment)?;
    kinetib_db_local::emi::assign_budget_commitment(
        db,
        principal.user_id(),
        commitment.account_sync_id,
        commitment.installment_sync_id,
        commitment.budget_id,
        &commitment.currency_code,
        2,
        commitment.expected_revision,
        commitment.updated_at_unix,
    )
    .await
    .map_err(map_sqlite_error)
}

pub async fn planned_commitments_for_budget(
    db: &DbContext,
    principal: &AuthenticatedPrincipal,
    budget_id: i64,
    period_start_unix: i64,
    period_end_unix: Option<i64>,
) -> Result<PlannedCommitments, EmiServiceError> {
    validate_budget_period(budget_id, period_start_unix, period_end_unix)?;
    let (amount_minor, currency_code, minor_unit_exponent) =
        kinetib_db::emi::planned_commitments_for_budget(
            &db.pool,
            principal.user_id(),
            budget_id,
            period_start_unix,
            period_end_unix,
        )
        .await
        .map_err(map_pg_error)?;
    map_planned_commitments(amount_minor, currency_code, minor_unit_exponent)
}

pub async fn planned_commitments_for_budget_local(
    db: &LocalDbContext,
    principal: &AuthenticatedPrincipal,
    budget_id: i64,
    period_start_unix: i64,
    period_end_unix: Option<i64>,
) -> Result<PlannedCommitments, EmiServiceError> {
    validate_budget_period(budget_id, period_start_unix, period_end_unix)?;
    let (amount_minor, currency_code, minor_unit_exponent) =
        kinetib_db_local::emi::planned_commitments_for_budget(
            db,
            principal.user_id(),
            budget_id,
            period_start_unix,
            period_end_unix,
        )
        .await
        .map_err(map_sqlite_error)?;
    map_planned_commitments(amount_minor, currency_code, minor_unit_exponent)
}

fn validate_and_build_schedule(
    input: &NewEmiAccount,
    now_unix: i64,
) -> Result<kinetib_finance::emi::LoanSchedule, EmiServiceError> {
    // Reject unbounded payloads before allocating the duplicate-ID set or
    // constructing the schedule. The largest accepted schedule is 600 rows.
    if input.sync_id.is_nil()
        || now_unix < 0
        || input.rate_resets.len() > kinetib_finance::emi::MAX_RATE_RESETS
        || input.terms.tenure_months == 0
        || input.terms.tenure_months > kinetib_finance::emi::MAX_TENURE_MONTHS
        || input.installment_sync_ids.len() > kinetib_finance::emi::MAX_TENURE_MONTHS as usize
    {
        return Err(EmiServiceError::InvalidInput);
    }
    input.terms.validate(&input.rate_resets)?;
    if input.installment_sync_ids.len() != input.terms.tenure_months as usize {
        return Err(EmiServiceError::InvalidInput);
    }
    let mut unique_ids = HashSet::with_capacity(input.installment_sync_ids.len());
    if input
        .installment_sync_ids
        .iter()
        .any(|id| id.is_nil() || !unique_ids.insert(*id))
    {
        return Err(EmiServiceError::InvalidInput);
    }
    let schedule = build_schedule(&input.terms, &input.rate_resets)?;
    if schedule.installments.len() != input.installment_sync_ids.len()
        || schedule.installments.len() > kinetib_finance::emi::MAX_TENURE_MONTHS as usize
    {
        return Err(EmiServiceError::InvalidInput);
    }
    Ok(schedule)
}

/// Stable, non-secret fingerprint for idempotent account creation. The timestamp
/// is intentionally excluded so a retry after a lost response has the same hash.
fn account_request_fingerprint(input: &NewEmiAccount) -> [u8; 32] {
    let mut hash = Sha256::new();
    hash.update(b"kinetib/emi-account-create/v1");
    hash.update([input.terms.loan_kind as u8]);
    hash.update(input.terms.currency_code);
    hash.update([input.terms.minor_unit_exponent]);
    hash.update(input.terms.principal_minor.to_le_bytes());
    hash.update(input.terms.annual_rate_bps.to_le_bytes());
    match input.terms.apr_bps {
        Some(value) => {
            hash.update([1]);
            hash.update(value.to_le_bytes());
        }
        None => hash.update([0]),
    }
    hash.update([input.terms.rate_behavior as u8]);
    hash.update([input.terms.benchmark as u8]);
    hash.update([input.terms.interest_method as u8]);
    hash.update([input.terms.compounds_per_year]);
    hash.update(input.terms.tenure_months.to_le_bytes());
    hash.update(input.terms.upfront_fee_minor.to_le_bytes());
    hash.update(input.terms.monthly_fee_minor.to_le_bytes());
    hash.update(input.terms.first_due_epoch_day.to_le_bytes());
    hash.update((input.rate_resets.len() as u32).to_le_bytes());
    for reset in &input.rate_resets {
        hash.update(reset.effective_installment.to_le_bytes());
        hash.update(reset.annual_rate_bps.to_le_bytes());
    }
    hash.update((input.installment_sync_ids.len() as u32).to_le_bytes());
    for id in &input.installment_sync_ids {
        hash.update(id.as_bytes());
    }
    hash.finalize().into()
}

fn validate_account_identity(account_sync_id: Uuid) -> Result<(), EmiServiceError> {
    if account_sync_id.is_nil() {
        return Err(EmiServiceError::InvalidInput);
    }
    Ok(())
}

fn validate_installment_page(
    account_sync_id: Uuid,
    after: u16,
    page_size: u16,
) -> Result<(), EmiServiceError> {
    if account_sync_id.is_nil()
        || after > 600
        || page_size == 0
        || page_size as usize > MAX_EMI_INSTALLMENTS_PER_RESPONSE
    {
        return Err(EmiServiceError::InvalidInput);
    }
    Ok(())
}

fn validate_payment_source(
    transaction_sync_id: Uuid,
    currency_code: &str,
    minor_unit_exponent: u8,
    source_amount_minor: i64,
    confirmed_at_unix: i64,
) -> Result<(), EmiServiceError> {
    if transaction_sync_id.is_nil()
        || currency_code.len() != 3
        || !currency_code.bytes().all(|byte| byte.is_ascii_uppercase())
        || minor_unit_exponent > 3
        || source_amount_minor <= 0
        || confirmed_at_unix < 0
    {
        return Err(EmiServiceError::InvalidInput);
    }
    Ok(())
}

fn validate_allocation(value: &EmiPaymentAllocation) -> Result<(), EmiServiceError> {
    let components = value
        .principal_paid_minor
        .checked_add(value.interest_paid_minor)
        .and_then(|amount| amount.checked_add(value.fees_paid_minor));
    if value.allocation_id.is_nil()
        || value.account_sync_id.is_nil()
        || value.transaction_sync_id.is_nil()
        || value.effective_installment == 0
        || value.effective_installment > 600
        || value.amount_minor <= 0
        || value.created_at_unix < 0
        || value.principal_paid_minor < 0
        || value.interest_paid_minor < 0
        || value.fees_paid_minor < 0
        || components != Some(value.amount_minor)
        || (value.kind == EmiAllocationKind::Installment && value.installment_sync_id.is_none())
        || (value.kind == EmiAllocationKind::PrincipalPrepayment
            && value.installment_sync_id.is_some())
        || (value.kind == EmiAllocationKind::PrincipalPrepayment
            && (value.principal_paid_minor != value.amount_minor
                || value.interest_paid_minor != 0
                || value.fees_paid_minor != 0))
        || value.installment_sync_id.is_some_and(|id| id.is_nil())
    {
        return Err(EmiServiceError::InvalidInput);
    }
    Ok(())
}

fn validate_reversal(value: &EmiPaymentReversal) -> Result<(), EmiServiceError> {
    let components = value
        .principal_reversed_minor
        .checked_add(value.interest_reversed_minor)
        .and_then(|amount| amount.checked_add(value.fees_reversed_minor));
    if value.reversal_id.is_nil()
        || value.allocation_id.is_nil()
        || value.amount_minor <= 0
        || value.principal_reversed_minor < 0
        || value.interest_reversed_minor < 0
        || value.fees_reversed_minor < 0
        || components != Some(value.amount_minor)
        || value.reason.trim().is_empty()
        || value.reason.len() > 256
        || value.created_at_unix < 0
    {
        return Err(EmiServiceError::InvalidInput);
    }
    Ok(())
}

fn validate_commitment(value: &EmiBudgetCommitment) -> Result<(), EmiServiceError> {
    if value.account_sync_id.is_nil()
        || value.installment_sync_id.is_nil()
        || value.budget_id <= 0
        || value.currency_code.len() != 3
        || !value
            .currency_code
            .bytes()
            .all(|byte| byte.is_ascii_uppercase())
        || value
            .expected_revision
            .is_some_and(|revision| revision <= 0)
        || value.updated_at_unix < 0
    {
        return Err(EmiServiceError::InvalidInput);
    }
    Ok(())
}

fn validate_budget_period(
    budget_id: i64,
    start: i64,
    end: Option<i64>,
) -> Result<(), EmiServiceError> {
    if budget_id <= 0 || start < 0 || end.is_some_and(|end| end < start) {
        return Err(EmiServiceError::InvalidInput);
    }
    Ok(())
}

fn map_planned_commitments(
    amount_minor: i64,
    currency_code: Option<String>,
    minor_unit_exponent: Option<u8>,
) -> Result<PlannedCommitments, EmiServiceError> {
    if amount_minor < 0
        || currency_code.as_ref().is_some_and(|code| {
            code.len() != 3 || !code.bytes().all(|byte| byte.is_ascii_uppercase())
        })
        || minor_unit_exponent.is_some_and(|value| value != 2)
        || currency_code.is_some() != minor_unit_exponent.is_some()
    {
        return Err(EmiServiceError::InvalidStoredRecord);
    }
    Ok(PlannedCommitments {
        amount_minor,
        currency_code,
        minor_unit_exponent,
    })
}

fn to_pg_allocation_kind(kind: EmiAllocationKind) -> kinetib_db::emi::AllocationKind {
    match kind {
        EmiAllocationKind::Installment => kinetib_db::emi::AllocationKind::Installment,
        EmiAllocationKind::PrincipalPrepayment => {
            kinetib_db::emi::AllocationKind::PrincipalPrepayment
        }
    }
}

fn to_local_allocation_kind(kind: EmiAllocationKind) -> kinetib_db_local::emi::AllocationKind {
    match kind {
        EmiAllocationKind::Installment => kinetib_db_local::emi::AllocationKind::Installment,
        EmiAllocationKind::PrincipalPrepayment => {
            kinetib_db_local::emi::AllocationKind::PrincipalPrepayment
        }
    }
}

pub(super) fn map_pg_error(error: sqlx::Error) -> EmiServiceError {
    match &error {
        sqlx::Error::RowNotFound => EmiServiceError::NotFoundOrStale,
        sqlx::Error::Database(database) if database.is_foreign_key_violation() => {
            EmiServiceError::NotFoundOrStale
        }
        _ => EmiServiceError::Database,
    }
}

pub(super) fn map_sqlite_error(error: sqlx::Error) -> EmiServiceError {
    match &error {
        sqlx::Error::RowNotFound => EmiServiceError::NotFoundOrStale,
        sqlx::Error::Database(database) if database.is_foreign_key_violation() => {
            EmiServiceError::NotFoundOrStale
        }
        _ => EmiServiceError::Database,
    }
}

#[cfg(test)]
#[path = "persistence_tests.rs"]
mod tests;
