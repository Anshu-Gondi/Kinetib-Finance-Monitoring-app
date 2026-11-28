//! Bounded validation for complete persisted EMI schedules.

use super::*;
use std::collections::HashSet;

pub(super) fn validate_write(
    user_id: i64,
    sync_id: Uuid,
    terms: &LoanTerms,
    rate_resets: &[RateReset],
    installment_sync_ids: &[Uuid],
    installments: &[Installment],
    now_unix: i64,
) -> Result<(), sqlx::Error> {
    terms
        .validate(rate_resets)
        .map_err(|_| sqlx::Error::Protocol("invalid EMI loan terms".into()))?;
    if user_id <= 0
        || sync_id.is_nil()
        || now_unix < 0
        || installments.len() != terms.tenure_months as usize
        || installments.len() > 600
        || installment_sync_ids.len() != installments.len()
    {
        return Err(sqlx::Error::Protocol(
            "invalid EMI schedule identity or bounds".into(),
        ));
    }

    // A bounded set catches duplicate client-supplied identities before any
    // database writes. At 600 entries this uses only a small fixed working set.
    let mut seen = HashSet::with_capacity(installment_sync_ids.len());
    if installment_sync_ids
        .iter()
        .any(|id| id.is_nil() || !seen.insert(*id))
    {
        return Err(sqlx::Error::Protocol(
            "EMI installment identities must be unique and non-nil".into(),
        ));
    }

    let mut remaining_principal = terms.principal_minor;
    let mut principal_total = 0_i64;
    let mut expected_rate = terms.annual_rate_bps;
    let mut reset_index = 0_usize;
    let mut previous_due_day = None;
    for (index, item) in installments.iter().enumerate() {
        let number = (index + 1) as u16;
        if item.number != number
            || item.principal_due_minor < 0
            || item.interest_due_minor < 0
            || item.fees_due_minor < 0
            || item.remaining_principal_minor < 0
            || item.annual_rate_bps > 100_000
            || item.due_epoch_day < terms.first_due_epoch_day
            || previous_due_day.is_some_and(|previous| item.due_epoch_day <= previous)
        {
            return Err(sqlx::Error::Protocol(
                "invalid EMI installment values or ordering".into(),
            ));
        }
        while let Some(reset) = rate_resets.get(reset_index) {
            if reset.effective_installment != number {
                break;
            }
            expected_rate = reset.annual_rate_bps;
            reset_index += 1;
        }
        if item.annual_rate_bps != expected_rate || item.fees_due_minor != terms.monthly_fee_minor {
            return Err(sqlx::Error::Protocol(
                "EMI installment rate or fee differs from terms".into(),
            ));
        }
        let total = item
            .principal_due_minor
            .checked_add(item.interest_due_minor)
            .and_then(|value| value.checked_add(item.fees_due_minor))
            .ok_or_else(|| sqlx::Error::Protocol("EMI installment total overflow".into()))?;
        let next_remaining = remaining_principal
            .checked_sub(item.principal_due_minor)
            .ok_or_else(|| sqlx::Error::Protocol("EMI principal schedule underflow".into()))?;
        if total != item.total_due_minor || next_remaining != item.remaining_principal_minor {
            return Err(sqlx::Error::Protocol(
                "EMI installment totals or principal balance are inconsistent".into(),
            ));
        }
        principal_total = principal_total
            .checked_add(item.principal_due_minor)
            .ok_or_else(|| sqlx::Error::Protocol("EMI principal total overflow".into()))?;
        remaining_principal = next_remaining;
        previous_due_day = Some(item.due_epoch_day);
    }
    if principal_total != terms.principal_minor || remaining_principal != 0 {
        return Err(sqlx::Error::Protocol(
            "EMI schedule does not amortize the declared principal".into(),
        ));
    }
    Ok(())
}
