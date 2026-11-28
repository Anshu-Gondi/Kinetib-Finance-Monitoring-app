//! Authenticated application service for principal-prepayment schedule replacement.
//!
//! The storage mode is selected by the caller (kernel session) and never falls
//! back to the other database. The repository rechecks balance and revisions
//! inside its transaction before committing the replacement schedule.

use super::persistence::{
    map_local_account, map_pg_account, map_pg_error, map_sqlite_error, schedule_summary,
    EmiServiceError,
};
use crate::auth::AuthenticatedPrincipal;
use kinetib_db::DbContext;
use kinetib_db_local::LocalDbContext;
use kinetib_finance::emi::{RateReset, MAX_RATE_RESETS};
use kinetib_finance::emi_recast::build_principal_prepayment_recast;
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use thiserror::Error;
use uuid::Uuid;

fn map_pg_recast_error(error: sqlx::Error) -> EmiRecastServiceError {
    match map_pg_error(error) {
        EmiServiceError::NotFoundOrStale => EmiRecastServiceError::NotFoundOrStale,
        _ => EmiRecastServiceError::Database,
    }
}

fn map_sqlite_recast_error(error: sqlx::Error) -> EmiRecastServiceError {
    match map_sqlite_error(error) {
        EmiServiceError::NotFoundOrStale => EmiRecastServiceError::NotFoundOrStale,
        _ => EmiRecastServiceError::Database,
    }
}

#[cfg(test)]
#[path = "recast_tests.rs"]
mod tests;

#[derive(Debug, Clone)]
pub struct PrincipalPrepaymentRecastRequest {
    /// Loan identity.
    pub account_sync_id: Uuid,
    /// Immutable payment allocation created by the principal-prepayment workflow.
    pub source_allocation_id: Uuid,
    /// Stable operation identity reused for retries of this exact request.
    pub request_id: Uuid,
    pub expected_account_revision: i64,
    pub expected_schedule_revision: i64,
    /// Original one-based installment number at which the replacement begins.
    pub effective_installment: u16,
    /// Caller-generated stable IDs for the replacement installments. Reuse them
    /// unchanged when retrying the same request after an interrupted response.
    pub installment_sync_ids: Vec<Uuid>,
    pub recorded_at_unix: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrincipalPrepaymentRecastResult {
    pub account: super::persistence::EmiAccountView,
    pub effective_installment: u16,
    pub outstanding_principal_minor: i64,
    pub schedule: super::persistence::EmiScheduleSummary,
}

#[derive(Debug, Error)]
pub enum EmiRecastServiceError {
    #[error("invalid EMI recast request")]
    InvalidInput,
    #[error("EMI account, prepayment, or expected revision is missing or stale")]
    NotFoundOrStale,
    #[error("EMI recast calculation failed: {0}")]
    Calculation(#[from] kinetib_finance::emi::EmiError),
    #[error("EMI recast persistence failed")]
    Database,
}

pub async fn recast_after_principal_prepayment(
    db: &DbContext,
    principal: &AuthenticatedPrincipal,
    request: &PrincipalPrepaymentRecastRequest,
) -> Result<PrincipalPrepaymentRecastResult, EmiRecastServiceError> {
    validate_request(request)?;
    let context = kinetib_db::emi::recast::load_recast_context(
        &db.pool,
        principal.user_id(),
        request.account_sync_id,
        request.effective_installment,
    )
    .await
    .map_err(map_pg_recast_error)?;
    let account = map_pg_account(context.account).map_err(|_| EmiRecastServiceError::Database)?;
    let recast = build_principal_prepayment_recast(
        &account.terms,
        &context.rate_resets,
        context.outstanding_principal_minor,
        request.effective_installment,
        context.first_due_epoch_day,
    )?;
    validate_child_ids(
        &request.installment_sync_ids,
        recast.schedule.installments.len(),
    )?;
    let new_rate_resets = rate_resets_from_schedule(&recast.schedule.installments)?;
    let request_hash = recast_request_fingerprint(
        request,
        context.outstanding_principal_minor,
        context.first_due_epoch_day,
        &recast.schedule.installments,
        &new_rate_resets,
    );
    let write = kinetib_db::emi::recast::ScheduleRecastWrite {
        account_sync_id: request.account_sync_id,
        request_id: request.request_id,
        request_hash: &request_hash,
        source_allocation_id: request.source_allocation_id,
        expected_account_revision: request.expected_account_revision,
        expected_schedule_revision: request.expected_schedule_revision,
        effective_installment: request.effective_installment,
        principal_basis_minor: context.outstanding_principal_minor,
        first_due_epoch_day: context.first_due_epoch_day,
        rate_resets: &new_rate_resets,
        installment_sync_ids: &request.installment_sync_ids,
        installments: &recast.schedule.installments,
        now_unix: request.recorded_at_unix,
    };
    let row = kinetib_db::emi::recast::replace_schedule_after_prepayment(
        &db.pool,
        principal.user_id(),
        write,
    )
    .await
    .map_err(map_pg_recast_error)?;
    Ok(PrincipalPrepaymentRecastResult {
        account: map_pg_account(row).map_err(|_| EmiRecastServiceError::Database)?,
        effective_installment: recast.effective_installment,
        outstanding_principal_minor: context.outstanding_principal_minor,
        schedule: schedule_summary(&recast.schedule),
    })
}

pub async fn recast_after_principal_prepayment_local(
    db: &LocalDbContext,
    principal: &AuthenticatedPrincipal,
    request: &PrincipalPrepaymentRecastRequest,
) -> Result<PrincipalPrepaymentRecastResult, EmiRecastServiceError> {
    validate_request(request)?;
    let context = kinetib_db_local::emi::recast::load_recast_context(
        db,
        principal.user_id(),
        request.account_sync_id,
        request.effective_installment,
    )
    .await
    .map_err(map_sqlite_recast_error)?;
    let account =
        map_local_account(context.account).map_err(|_| EmiRecastServiceError::Database)?;
    let recast = build_principal_prepayment_recast(
        &account.terms,
        &context.rate_resets,
        context.outstanding_principal_minor,
        request.effective_installment,
        context.first_due_epoch_day,
    )?;
    validate_child_ids(
        &request.installment_sync_ids,
        recast.schedule.installments.len(),
    )?;
    let new_rate_resets = rate_resets_from_schedule(&recast.schedule.installments)?;
    let request_hash = recast_request_fingerprint(
        request,
        context.outstanding_principal_minor,
        context.first_due_epoch_day,
        &recast.schedule.installments,
        &new_rate_resets,
    );
    let write = kinetib_db_local::emi::recast::ScheduleRecastWrite {
        account_sync_id: request.account_sync_id,
        request_id: request.request_id,
        request_hash: &request_hash,
        source_allocation_id: request.source_allocation_id,
        expected_account_revision: request.expected_account_revision,
        expected_schedule_revision: request.expected_schedule_revision,
        effective_installment: request.effective_installment,
        principal_basis_minor: context.outstanding_principal_minor,
        first_due_epoch_day: context.first_due_epoch_day,
        rate_resets: &new_rate_resets,
        installment_sync_ids: &request.installment_sync_ids,
        installments: &recast.schedule.installments,
        now_unix: request.recorded_at_unix,
    };
    let row = kinetib_db_local::emi::recast::replace_schedule_after_prepayment(
        db,
        principal.user_id(),
        write,
    )
    .await
    .map_err(map_sqlite_recast_error)?;
    Ok(PrincipalPrepaymentRecastResult {
        account: map_local_account(row).map_err(|_| EmiRecastServiceError::Database)?,
        effective_installment: recast.effective_installment,
        outstanding_principal_minor: context.outstanding_principal_minor,
        schedule: schedule_summary(&recast.schedule),
    })
}

fn validate_request(
    request: &PrincipalPrepaymentRecastRequest,
) -> Result<(), EmiRecastServiceError> {
    if request.account_sync_id.is_nil()
        || request.source_allocation_id.is_nil()
        || request.request_id.is_nil()
        || request.expected_account_revision <= 0
        || request.expected_schedule_revision <= 0
        || !(1..=600).contains(&request.effective_installment)
        || request.recorded_at_unix < 0
        || request.installment_sync_ids.is_empty()
        || request.installment_sync_ids.len() > 600
    {
        return Err(EmiRecastServiceError::InvalidInput);
    }
    let mut seen = HashSet::with_capacity(request.installment_sync_ids.len());
    if request
        .installment_sync_ids
        .iter()
        .any(|id| id.is_nil() || !seen.insert(*id))
    {
        return Err(EmiRecastServiceError::InvalidInput);
    }
    Ok(())
}

fn validate_child_ids(ids: &[Uuid], expected_len: usize) -> Result<(), EmiRecastServiceError> {
    if ids.len() != expected_len || ids.is_empty() || ids.len() > 600 {
        return Err(EmiRecastServiceError::InvalidInput);
    }
    let mut seen = HashSet::with_capacity(ids.len());
    if ids.iter().any(|id| id.is_nil() || !seen.insert(*id)) {
        return Err(EmiRecastServiceError::InvalidInput);
    }
    Ok(())
}

fn rate_resets_from_schedule(
    installments: &[kinetib_finance::emi::Installment],
) -> Result<Vec<RateReset>, EmiRecastServiceError> {
    let Some(first) = installments.first() else {
        return Err(EmiRecastServiceError::InvalidInput);
    };
    let mut result = Vec::with_capacity(MAX_RATE_RESETS);
    let mut previous_rate = first.annual_rate_bps;
    for item in installments.iter().skip(1) {
        if item.annual_rate_bps != previous_rate {
            if result.len() == MAX_RATE_RESETS {
                return Err(EmiRecastServiceError::InvalidInput);
            }
            result.push(RateReset {
                effective_installment: item.number,
                annual_rate_bps: item.annual_rate_bps,
            });
            previous_rate = item.annual_rate_bps;
        }
    }
    Ok(result)
}

fn recast_request_fingerprint(
    request: &PrincipalPrepaymentRecastRequest,
    principal_basis_minor: i64,
    first_due_epoch_day: i64,
    installments: &[kinetib_finance::emi::Installment],
    rate_resets: &[RateReset],
) -> [u8; 32] {
    let mut hash = Sha256::new();
    hash.update(b"KINETIB-EMI-RECAST-v1\0");
    hash.update(request.account_sync_id.as_bytes());
    hash.update(request.source_allocation_id.as_bytes());
    hash.update(request.request_id.as_bytes());
    hash.update(request.expected_account_revision.to_le_bytes());
    hash.update(request.expected_schedule_revision.to_le_bytes());
    hash.update(request.effective_installment.to_le_bytes());
    hash.update(request.recorded_at_unix.to_le_bytes());
    hash.update(principal_basis_minor.to_le_bytes());
    hash.update(first_due_epoch_day.to_le_bytes());
    hash.update((installments.len() as u16).to_le_bytes());
    for item in installments {
        hash.update(item.number.to_le_bytes());
        hash.update(item.due_epoch_day.to_le_bytes());
        hash.update(item.annual_rate_bps.to_le_bytes());
        hash.update(item.principal_due_minor.to_le_bytes());
        hash.update(item.interest_due_minor.to_le_bytes());
        hash.update(item.fees_due_minor.to_le_bytes());
        hash.update(item.total_due_minor.to_le_bytes());
        hash.update(item.remaining_principal_minor.to_le_bytes());
    }
    hash.update((rate_resets.len() as u16).to_le_bytes());
    for reset in rate_resets {
        hash.update(reset.effective_installment.to_le_bytes());
        hash.update(reset.annual_rate_bps.to_le_bytes());
    }
    for id in &request.installment_sync_ids {
        hash.update(id.as_bytes());
    }
    hash.finalize().into()
}
