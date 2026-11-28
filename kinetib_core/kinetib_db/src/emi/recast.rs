//! Transactional PostgreSQL schedule replacement after a confirmed principal prepayment.
//!
//! All writes (audit revision, new installments, rate state, budget remapping,
//! old-row deactivation and account revision) commit or roll back together.

use super::{list_account_by_sync_id, EmiAccountRow};
use kinetib_finance::emi::{Installment, RateReset, MAX_ANNUAL_RATE_BPS, MAX_RATE_RESETS};
use sqlx::PgPool;
use std::collections::HashSet;
use uuid::Uuid;

#[derive(Debug, Clone)]
pub struct EmiRecastContext {
    pub account: EmiAccountRow,
    pub outstanding_principal_minor: i64,
    pub first_due_epoch_day: i64,
    pub rate_resets: Vec<RateReset>,
}

#[derive(Debug, Clone, Copy)]
pub struct ScheduleRecastWrite<'a> {
    pub account_sync_id: Uuid,
    pub request_id: Uuid,
    pub request_hash: &'a [u8; 32],
    pub source_allocation_id: Uuid,
    pub expected_account_revision: i64,
    pub expected_schedule_revision: i64,
    pub effective_installment: u16,
    pub principal_basis_minor: i64,
    pub first_due_epoch_day: i64,
    pub rate_resets: &'a [RateReset],
    pub installment_sync_ids: &'a [Uuid],
    pub installments: &'a [Installment],
    pub now_unix: i64,
}

/// Loads the current principal balance, due date and active future rate resets.
/// The final write rechecks all financial facts under an account row lock.
pub async fn load_recast_context(
    pool: &PgPool,
    user_id: i64,
    account_sync_id: Uuid,
    effective_installment: u16,
) -> Result<EmiRecastContext, sqlx::Error> {
    if user_id <= 0 || account_sync_id.is_nil() || !(1..=600).contains(&effective_installment) {
        return Err(sqlx::Error::Protocol(
            "invalid EMI recast context identity".into(),
        ));
    }
    let account_sync_id_text = account_sync_id;
    let account = list_account_by_sync_id(pool, user_id, account_sync_id_text).await?;
    if !account.is_active || effective_installment > account.tenure_months as u16 {
        return Err(sqlx::Error::RowNotFound);
    }

    let effective_i16 = i16::try_from(effective_installment)
        .map_err(|_| sqlx::Error::Protocol("invalid effective installment".into()))?;
    let state = sqlx::query!(
        r#"
        SELECT i.due_epoch_day AS "first_due_epoch_day!",
               (
                 a.principal_minor
                 - COALESCE((
                     SELECT SUM(p.principal_paid_minor)
                     FROM public.emi_payment_allocations p
                     WHERE p.user_id = a.user_id AND p.account_id = a.id
                   ), 0)
                 + COALESCE((
                     SELECT SUM(r.principal_reversed_minor)
                     FROM public.emi_payment_allocation_reversals r
                     JOIN public.emi_payment_allocations p USING (allocation_id)
                     WHERE p.user_id = a.user_id AND p.account_id = a.id
                   ), 0)
               )::bigint AS "outstanding_principal_minor!"
        FROM public.emi_accounts a
        JOIN public.emi_installments i
          ON i.user_id = a.user_id AND i.account_id = a.id
         AND i.schedule_revision = a.schedule_revision
        WHERE a.user_id = $1 AND a.sync_id = $2 AND a.is_active = TRUE
          AND i.installment_number = $3 AND i.is_active = TRUE
        "#,
        user_id,
        account_sync_id,
        effective_i16,
    )
    .fetch_optional(pool)
    .await?
    .ok_or(sqlx::Error::RowNotFound)?;

    if state.outstanding_principal_minor <= 0 {
        return Err(sqlx::Error::Protocol(
            "EMI principal is already fully repaid".into(),
        ));
    }

    let rows = sqlx::query!(
        r#"SELECT effective_installment AS "effective_installment!",
                  annual_rate_bps AS "annual_rate_bps!"
           FROM public.emi_rate_resets
           WHERE user_id = $1 AND account_id = $2
           ORDER BY effective_installment ASC"#,
        user_id,
        account.id,
    )
    .fetch_all(pool)
    .await?;
    if rows.len() > MAX_RATE_RESETS {
        return Err(sqlx::Error::Protocol(
            "stored EMI rate-reset history exceeds its bound".into(),
        ));
    }
    let mut rate_resets = Vec::with_capacity(rows.len());
    for row in rows {
        let effective_installment = u16::try_from(row.effective_installment)
            .map_err(|_| sqlx::Error::Protocol("invalid stored EMI rate reset".into()))?;
        let annual_rate_bps = u32::try_from(row.annual_rate_bps)
            .map_err(|_| sqlx::Error::Protocol("invalid stored EMI rate reset".into()))?;
        rate_resets.push(RateReset {
            effective_installment,
            annual_rate_bps,
        });
    }

    Ok(EmiRecastContext {
        account,
        outstanding_principal_minor: state.outstanding_principal_minor,
        first_due_epoch_day: state.first_due_epoch_day,
        rate_resets,
    })
}

/// Atomically replaces only the unpaid tail of the current schedule.
/// Installments with any existing payment allocation at/after the effective
/// installment are rejected: their immutable allocation history must never be
/// silently detached from a revised installment.
pub async fn replace_schedule_after_prepayment(
    pool: &PgPool,
    user_id: i64,
    write: ScheduleRecastWrite<'_>,
) -> Result<EmiAccountRow, sqlx::Error> {
    if user_id <= 0
        || write.account_sync_id.is_nil()
        || write.request_id.is_nil()
        || write.source_allocation_id.is_nil()
        || write.expected_account_revision <= 0
        || write.expected_schedule_revision <= 0
        || write.effective_installment == 0
        || write.principal_basis_minor <= 0
        || write.now_unix < 0
        || write.request_hash.iter().all(|byte| *byte == 0)
    {
        return Err(sqlx::Error::Protocol(
            "invalid EMI schedule-recast request".into(),
        ));
    }
    validate_recast_rows(&write)?;
    let first_installment = write
        .installments
        .first()
        .ok_or_else(|| sqlx::Error::Protocol("EMI recast schedule cannot be empty".into()))?;

    let mut tx = pool.begin().await?;
    let account = sqlx::query!(
        r#"SELECT id AS "id!", revision AS "revision!", schedule_revision AS "schedule_revision!",
                  principal_minor AS "principal_minor!", annual_rate_bps AS "annual_rate_bps!",
                  monthly_fee_minor AS "monthly_fee_minor!", tenure_months AS "tenure_months!",
                  is_active AS "is_active!"
           FROM public.emi_accounts
           WHERE user_id = $1 AND sync_id = $2
           FOR UPDATE"#,
        user_id,
        write.account_sync_id,
    )
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(sqlx::Error::RowNotFound)?;

    // The request key is checked after taking the account lock. Concurrent
    // retries therefore see the first transaction's committed result.
    let replay = sqlx::query!(
        r#"SELECT account_id AS "account_id!", request_hash AS "request_hash?: Vec<u8>",
                  source_allocation_id AS "source_allocation_id?"
           FROM public.emi_schedule_revisions
           WHERE user_id = $1 AND request_id = $2"#,
        user_id,
        write.request_id,
    )
    .fetch_optional(&mut *tx)
    .await?;
    if let Some(replay) = replay {
        if replay.account_id == account.id
            && replay.request_hash.as_deref() == Some(write.request_hash.as_slice())
            && replay.source_allocation_id == Some(write.source_allocation_id)
        {
            tx.commit().await?;
            return list_account_by_sync_id(pool, user_id, write.account_sync_id).await;
        }
        return Err(sqlx::Error::Protocol(
            "EMI schedule request ID was reused with a different payload".into(),
        ));
    }

    if !account.is_active
        || account.revision != write.expected_account_revision
        || account.schedule_revision != write.expected_schedule_revision
    {
        return Err(sqlx::Error::RowNotFound);
    }
    let next_schedule_revision = account
        .schedule_revision
        .checked_add(1)
        .ok_or_else(|| sqlx::Error::Protocol("EMI schedule revision overflow".into()))?;

    let source = sqlx::query!(
        r#"SELECT p.effective_installment AS "effective_installment!",
                  p.amount_minor AS "amount_minor!",
                  COALESCE(SUM(r.principal_reversed_minor), 0)::bigint AS "principal_reversed_minor!"
           FROM public.emi_principal_adjustments p
           LEFT JOIN public.emi_payment_allocation_reversals r
             ON r.user_id = p.user_id AND r.allocation_id = p.allocation_id
           WHERE p.user_id = $1 AND p.account_id = $2 AND p.allocation_id = $3
           GROUP BY p.effective_installment, p.amount_minor"#,
        user_id,
        account.id,
        write.source_allocation_id,
    )
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(sqlx::Error::RowNotFound)?;
    if source.effective_installment != write.effective_installment as i16
        || source.principal_reversed_minor != 0
        || source.amount_minor <= 0
    {
        return Err(sqlx::Error::RowNotFound);
    }

    let balance = sqlx::query!(
        r#"SELECT (
                 a.principal_minor
                 - COALESCE((SELECT SUM(p.principal_paid_minor) FROM public.emi_payment_allocations p
                             WHERE p.user_id = a.user_id AND p.account_id = a.id), 0)
                 + COALESCE((SELECT SUM(r.principal_reversed_minor)
                             FROM public.emi_payment_allocation_reversals r
                             JOIN public.emi_payment_allocations p USING (allocation_id)
                             WHERE p.user_id = a.user_id AND p.account_id = a.id), 0)
               )::bigint AS "outstanding_principal_minor!"
           FROM public.emi_accounts a WHERE a.user_id = $1 AND a.id = $2"#,
        user_id,
        account.id,
    )
    .fetch_one(&mut *tx)
    .await?;
    if balance.outstanding_principal_minor != write.principal_basis_minor {
        return Err(sqlx::Error::RowNotFound);
    }

    let effective = write.effective_installment as i16;
    let current_due = sqlx::query!(
        r#"SELECT due_epoch_day AS "due_epoch_day!"
           FROM public.emi_installments
           WHERE user_id = $1 AND account_id = $2 AND schedule_revision = $3
             AND installment_number = $4 AND is_active = TRUE"#,
        user_id,
        account.id,
        account.schedule_revision,
        effective,
    )
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(sqlx::Error::RowNotFound)?;
    if current_due.due_epoch_day != write.first_due_epoch_day {
        return Err(sqlx::Error::RowNotFound);
    }

    let future_allocations = sqlx::query!(
        r#"SELECT EXISTS (
               SELECT 1
               FROM public.emi_payment_allocations p
               JOIN public.emi_installments i
                 ON i.user_id = p.user_id AND i.id = p.installment_id
               WHERE i.user_id = $1 AND i.account_id = $2
                 AND i.schedule_revision = $3 AND i.installment_number >= $4
                 AND i.is_active = TRUE
           ) AS "has_allocations!""#,
        user_id,
        account.id,
        account.schedule_revision,
        effective,
    )
    .fetch_one(&mut *tx)
    .await?;
    if future_allocations.has_allocations {
        return Err(sqlx::Error::Protocol("cannot recast an installment tail with existing payment history; choose the next unpaid installment or use a separately audited restructure".into()));
    }

    let stored_rate_rows = sqlx::query!(
        r#"SELECT effective_installment AS "effective_installment!",
                  annual_rate_bps AS "annual_rate_bps!"
           FROM public.emi_rate_resets
           WHERE user_id = $1 AND account_id = $2
           ORDER BY effective_installment ASC"#,
        user_id,
        account.id,
    )
    .fetch_all(&mut *tx)
    .await?;
    if stored_rate_rows.len() > MAX_RATE_RESETS {
        return Err(sqlx::Error::Protocol(
            "stored EMI rate-reset history exceeds its bound".into(),
        ));
    }
    let mut stored_rate_resets = Vec::with_capacity(stored_rate_rows.len());
    for row in stored_rate_rows {
        stored_rate_resets.push(RateReset {
            effective_installment: u16::try_from(row.effective_installment)
                .map_err(|_| sqlx::Error::Protocol("invalid stored EMI rate reset".into()))?,
            annual_rate_bps: u32::try_from(row.annual_rate_bps)
                .map_err(|_| sqlx::Error::Protocol("invalid stored EMI rate reset".into()))?,
        });
    }
    let persisted_base_rate = u32::try_from(account.annual_rate_bps)
        .map_err(|_| sqlx::Error::Protocol("invalid stored EMI base rate".into()))?;
    validate_authoritative_rate_plan(
        persisted_base_rate,
        &stored_rate_resets,
        write.effective_installment,
        first_installment.annual_rate_bps,
        write.rate_resets,
    )?;
    validate_against_account(
        &write,
        account.monthly_fee_minor,
        account.tenure_months as u16,
    )?;

    let expected_next_account_revision = write
        .expected_account_revision
        .checked_add(1)
        .ok_or_else(|| sqlx::Error::Protocol("EMI account revision overflow".into()))?;
    let revision_id = Uuid::new_v4();
    let request_hash_bytes = write.request_hash.to_vec();
    let new_tenure_i16 = i16::try_from(write.installments.len())
        .map_err(|_| sqlx::Error::Protocol("invalid EMI recast tenure".into()))?;
    let first_rate = i32::try_from(first_installment.annual_rate_bps)
        .map_err(|_| sqlx::Error::Protocol("invalid EMI recast first rate".into()))?;
    sqlx::query!(
        r#"INSERT INTO public.emi_schedule_revisions (
               revision_id, user_id, account_id, schedule_revision, request_id, change_kind,
               effective_installment, principal_basis_minor, tenure_months, first_due_epoch_day,
               recorded_at_unix, request_hash, source_allocation_id
           ) VALUES ($1,$2,$3,$4,$5,'prepayment',$6,$7,$8,$9,$10,$11,$12)"#,
        revision_id,
        user_id,
        account.id,
        next_schedule_revision,
        write.request_id,
        effective,
        write.principal_basis_minor,
        new_tenure_i16,
        write.first_due_epoch_day,
        write.now_unix,
        &request_hash_bytes,
        write.source_allocation_id,
    )
    .execute(&mut *tx)
    .await?;

    let expected_repaid_principal_minor = account
        .principal_minor
        .checked_sub(write.principal_basis_minor)
        .ok_or_else(|| {
            sqlx::Error::Protocol("recast principal basis exceeds original loan principal".into())
        })?;
    sqlx::query!(
        r#"INSERT INTO public.emi_schedule_recast_basis_allocations (
               user_id, account_id, schedule_revision, allocation_id,
               principal_paid_minor, principal_reversed_minor, net_principal_minor
           )
           SELECT a.user_id, a.account_id, $3, a.allocation_id,
                  a.principal_paid_minor,
                  COALESCE(SUM(r.principal_reversed_minor), 0)::bigint,
                  (a.principal_paid_minor - COALESCE(SUM(r.principal_reversed_minor), 0))::bigint
             FROM public.emi_payment_allocations a
             LEFT JOIN public.emi_payment_allocation_reversals r
               ON r.user_id = a.user_id AND r.allocation_id = a.allocation_id
            WHERE a.user_id = $1 AND a.account_id = $2 AND a.principal_paid_minor > 0
            GROUP BY a.user_id, a.account_id, a.allocation_id, a.principal_paid_minor"#,
        user_id,
        account.id,
        next_schedule_revision,
    )
    .execute(&mut *tx)
    .await?;
    let captured_basis = sqlx::query!(
        r#"SELECT COALESCE(SUM(net_principal_minor), 0)::bigint AS "captured_principal_minor!"
           FROM public.emi_schedule_recast_basis_allocations
          WHERE user_id = $1 AND account_id = $2 AND schedule_revision = $3"#,
        user_id,
        account.id,
        next_schedule_revision,
    )
    .fetch_one(&mut *tx)
    .await?;
    if captured_basis.captured_principal_minor != expected_repaid_principal_minor {
        return Err(sqlx::Error::Protocol(
            "immutable recast principal-basis snapshot does not reconcile".into(),
        ));
    }

    insert_installments_pg(&mut tx, user_id, account.id, next_schedule_revision, &write).await?;

    // Copy active budget assignments by stable installment number. The new
    // planned amount comes from the replacement installment; actual transaction
    // spending is untouched and remains in the normal budget aggregate.
    sqlx::query!(
        r#"INSERT INTO public.emi_budget_commitments (
               user_id, account_id, installment_id, budget_id, currency_code,
               minor_unit_exponent, amount_minor, is_active, updated_at_unix
           )
           SELECT old_c.user_id, old_c.account_id, new_i.id, old_c.budget_id,
                  old_c.currency_code, old_c.minor_unit_exponent, new_i.total_due_minor,
                  TRUE, $5
           FROM public.emi_budget_commitments old_c
           JOIN public.emi_installments old_i
             ON old_i.user_id = old_c.user_id AND old_i.id = old_c.installment_id
           JOIN public.emi_installments new_i
             ON new_i.user_id = old_i.user_id AND new_i.account_id = old_i.account_id
            AND new_i.schedule_revision = $4
            AND new_i.installment_number = old_i.installment_number
            AND new_i.is_active = TRUE
           WHERE old_c.user_id = $1 AND old_c.account_id = $2
             AND old_i.schedule_revision = $3 AND old_i.installment_number >= $6
             AND old_i.is_active = TRUE AND old_c.is_active = TRUE"#,
        user_id,
        account.id,
        account.schedule_revision,
        next_schedule_revision,
        write.now_unix,
        effective,
    )
    .execute(&mut *tx)
    .await?;

    sqlx::query!(
        r#"UPDATE public.emi_budget_commitments
           SET is_active = FALSE, updated_at_unix = GREATEST(updated_at_unix, $5)
           WHERE user_id = $1 AND account_id = $2 AND is_active = TRUE
             AND installment_id IN (
               SELECT id FROM public.emi_installments
               WHERE user_id = $1 AND account_id = $2 AND schedule_revision = $3
                 AND installment_number >= $4 AND is_active = TRUE
             )"#,
        user_id,
        account.id,
        account.schedule_revision,
        effective,
        write.now_unix,
    )
    .execute(&mut *tx)
    .await?;

    sqlx::query!(
        r#"UPDATE public.emi_installments
           SET is_active = FALSE, updated_at_unix = GREATEST(updated_at_unix, $5)
           WHERE user_id = $1 AND account_id = $2 AND schedule_revision = $3
             AND installment_number >= $4 AND is_active = TRUE"#,
        user_id,
        account.id,
        account.schedule_revision,
        effective,
        write.now_unix,
    )
    .execute(&mut *tx)
    .await?;

    sqlx::query!(
        "DELETE FROM public.emi_rate_resets WHERE user_id = $1 AND account_id = $2",
        user_id,
        account.id,
    )
    .execute(&mut *tx)
    .await?;

    for reset in write.rate_resets {
        let reset_number = i16::try_from(reset.effective_installment)
            .map_err(|_| sqlx::Error::Protocol("invalid EMI recast reset installment".into()))?;
        let rate = i32::try_from(reset.annual_rate_bps)
            .map_err(|_| sqlx::Error::Protocol("invalid EMI recast reset rate".into()))?;
        sqlx::query!(
            r#"INSERT INTO public.emi_rate_resets
               (user_id, account_id, effective_installment, annual_rate_bps, updated_at_unix)
               VALUES ($1,$2,$3,$4,$5)"#,
            user_id,
            account.id,
            reset_number,
            rate,
            write.now_unix,
        )
        .execute(&mut *tx)
        .await?;
    }

    sqlx::query!(
        r#"INSERT INTO public.emi_rate_history
           (user_id, account_id, effective_installment, annual_rate_bps, event_kind, recorded_at_unix)
           VALUES ($1,$2,$3,$4,'rate_revision',$5)"#,
        user_id,
        account.id,
        effective,
        first_rate,
        write.now_unix,
    )
    .execute(&mut *tx)
    .await?;
    for reset in write.rate_resets {
        let reset_number = i16::try_from(reset.effective_installment)
            .map_err(|_| sqlx::Error::Protocol("invalid EMI rate-history installment".into()))?;
        let rate = i32::try_from(reset.annual_rate_bps)
            .map_err(|_| sqlx::Error::Protocol("invalid EMI rate-history rate".into()))?;
        sqlx::query!(
            r#"INSERT INTO public.emi_rate_history
               (user_id, account_id, effective_installment, annual_rate_bps, event_kind, recorded_at_unix)
               VALUES ($1,$2,$3,$4,'rate_revision',$5)"#,
            user_id,
            account.id,
            reset_number,
            rate,
            write.now_unix,
        )
        .execute(&mut *tx)
        .await?;
    }

    let account_update = sqlx::query!(
        r#"UPDATE public.emi_accounts
           SET schedule_revision = $1, annual_rate_bps = $2,
               first_due_epoch_day = $3, updated_at_unix = GREATEST(updated_at_unix, $4)
           WHERE user_id = $5 AND id = $6 AND revision = $7 AND schedule_revision = $8"#,
        next_schedule_revision,
        first_rate,
        write.first_due_epoch_day,
        write.now_unix,
        user_id,
        account.id,
        write.expected_account_revision,
        write.expected_schedule_revision,
    )
    .execute(&mut *tx)
    .await?;
    if account_update.rows_affected() != 1 {
        return Err(sqlx::Error::RowNotFound);
    }
    let updated_account = sqlx::query!(
        r#"SELECT revision AS "revision!" FROM public.emi_accounts
           WHERE user_id = $1 AND id = $2"#,
        user_id,
        account.id,
    )
    .fetch_one(&mut *tx)
    .await?;
    if updated_account.revision != expected_next_account_revision {
        return Err(sqlx::Error::RowNotFound);
    }

    tx.commit().await?;
    list_account_by_sync_id(pool, user_id, write.account_sync_id).await
}

async fn insert_installments_pg(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    user_id: i64,
    account_id: i64,
    schedule_revision: i64,
    write: &ScheduleRecastWrite<'_>,
) -> Result<(), sqlx::Error> {
    let sync_ids = write.installment_sync_ids.to_vec();
    let numbers: Vec<i16> = write
        .installments
        .iter()
        .map(|item| item.number as i16)
        .collect();
    let due_days: Vec<i64> = write
        .installments
        .iter()
        .map(|item| item.due_epoch_day)
        .collect();
    let rates: Vec<i32> = write
        .installments
        .iter()
        .map(|item| item.annual_rate_bps as i32)
        .collect();
    let principal: Vec<i64> = write
        .installments
        .iter()
        .map(|item| item.principal_due_minor)
        .collect();
    let interest: Vec<i64> = write
        .installments
        .iter()
        .map(|item| item.interest_due_minor)
        .collect();
    let fees: Vec<i64> = write
        .installments
        .iter()
        .map(|item| item.fees_due_minor)
        .collect();
    let totals: Vec<i64> = write
        .installments
        .iter()
        .map(|item| item.total_due_minor)
        .collect();
    let balances: Vec<i64> = write
        .installments
        .iter()
        .map(|item| item.remaining_principal_minor)
        .collect();
    sqlx::query!(
        r#"
        INSERT INTO public.emi_installments (
            user_id, account_id, sync_id, schedule_revision, installment_number, due_epoch_day,
            annual_rate_bps, principal_due_minor, interest_due_minor, fees_due_minor,
            total_due_minor, remaining_principal_minor, created_at_unix, updated_at_unix
        )
        SELECT $1, $2, v.sync_id, $3, v.installment_number, v.due_epoch_day, v.annual_rate_bps,
               v.principal_due_minor, v.interest_due_minor, v.fees_due_minor,
               v.total_due_minor, v.remaining_principal_minor, $13, $13
        FROM UNNEST(
            $4::uuid[], $5::smallint[], $6::bigint[], $7::integer[], $8::bigint[],
            $9::bigint[], $10::bigint[], $11::bigint[], $12::bigint[]
        ) AS v(sync_id, installment_number, due_epoch_day, annual_rate_bps, principal_due_minor,
              interest_due_minor, fees_due_minor, total_due_minor, remaining_principal_minor)
        "#,
        user_id,
        account_id,
        schedule_revision,
        &sync_ids,
        &numbers,
        &due_days,
        &rates,
        &principal,
        &interest,
        &fees,
        &totals,
        &balances,
        write.now_unix,
    )
    .execute(&mut **tx)
    .await?;
    Ok(())
}

fn validate_recast_rows(write: &ScheduleRecastWrite<'_>) -> Result<(), sqlx::Error> {
    if write.installments.is_empty()
        || write.installments.len() > 600
        || write.installments.len() != write.installment_sync_ids.len()
        || write.installments.len() > u16::MAX as usize
        || write.rate_resets.len() > MAX_RATE_RESETS
    {
        return Err(sqlx::Error::Protocol(
            "invalid EMI recast schedule bounds".into(),
        ));
    }
    let mut seen = HashSet::with_capacity(write.installment_sync_ids.len());
    if write
        .installment_sync_ids
        .iter()
        .any(|id| id.is_nil() || !seen.insert(*id))
    {
        return Err(sqlx::Error::Protocol(
            "EMI recast installment identities must be unique and non-nil".into(),
        ));
    }
    let mut previous_reset = write.effective_installment;
    for reset in write.rate_resets {
        if reset.effective_installment <= previous_reset
            || reset.effective_installment > 600
            || reset.annual_rate_bps > MAX_ANNUAL_RATE_BPS
        {
            return Err(sqlx::Error::Protocol(
                "invalid EMI recast rate resets".into(),
            ));
        }
        previous_reset = reset.effective_installment;
    }
    Ok(())
}

fn validate_authoritative_rate_plan(
    persisted_base_rate_bps: u32,
    persisted_resets: &[RateReset],
    effective_installment: u16,
    proposed_first_rate_bps: u32,
    proposed_future_resets: &[RateReset],
) -> Result<(), sqlx::Error> {
    if persisted_base_rate_bps > MAX_ANNUAL_RATE_BPS || effective_installment == 0 {
        return Err(sqlx::Error::Protocol(
            "invalid persisted EMI rate plan".into(),
        ));
    }
    let mut opening_rate_bps = persisted_base_rate_bps;
    let mut expected_future = Vec::with_capacity(persisted_resets.len());
    let mut previous_installment = 1_u16;
    for reset in persisted_resets {
        if reset.effective_installment <= previous_installment
            || reset.effective_installment > 600
            || reset.annual_rate_bps > MAX_ANNUAL_RATE_BPS
        {
            return Err(sqlx::Error::Protocol(
                "invalid persisted EMI rate-reset ordering".into(),
            ));
        }
        previous_installment = reset.effective_installment;
        if reset.effective_installment <= effective_installment {
            opening_rate_bps = reset.annual_rate_bps;
        } else {
            expected_future.push(*reset);
        }
    }
    if opening_rate_bps != proposed_first_rate_bps
        || expected_future.as_slice() != proposed_future_resets
    {
        return Err(sqlx::Error::Protocol(
            "EMI recast rate plan differs from the persisted user-entered rate history".into(),
        ));
    }
    Ok(())
}

fn validate_against_account(
    write: &ScheduleRecastWrite<'_>,
    monthly_fee_minor: i64,
    contractual_tenure: u16,
) -> Result<(), sqlx::Error> {
    let expected_len = contractual_tenure
        .checked_sub(write.effective_installment)
        .and_then(|value| value.checked_add(1))
        .ok_or_else(|| sqlx::Error::Protocol("invalid EMI recast tenure".into()))?;
    let Some(first_installment) = write.installments.first() else {
        return Err(sqlx::Error::Protocol(
            "EMI recast schedule cannot be empty".into(),
        ));
    };
    if write.installments.len() != expected_len as usize
        || first_installment.number != write.effective_installment
        || first_installment.due_epoch_day != write.first_due_epoch_day
        || first_installment.annual_rate_bps > MAX_ANNUAL_RATE_BPS
        || monthly_fee_minor < 0
    {
        return Err(sqlx::Error::Protocol(
            "EMI recast schedule does not match account terms".into(),
        ));
    }

    let mut remaining = write.principal_basis_minor;
    let mut principal_total = 0_i64;
    let mut previous_due = None;
    let mut expected_rate = first_installment.annual_rate_bps;
    let mut reset_index = 0_usize;
    for (index, item) in write.installments.iter().enumerate() {
        let expected_number = write.effective_installment as usize + index;
        if item.number as usize != expected_number
            || item.principal_due_minor < 0
            || item.interest_due_minor < 0
            || item.fees_due_minor != monthly_fee_minor
            || item.remaining_principal_minor < 0
            || item.annual_rate_bps > MAX_ANNUAL_RATE_BPS
            || previous_due.is_some_and(|day| item.due_epoch_day <= day)
        {
            return Err(sqlx::Error::Protocol(
                "invalid EMI recast installment values or ordering".into(),
            ));
        }
        while let Some(reset) = write.rate_resets.get(reset_index) {
            if reset.effective_installment != item.number {
                break;
            }
            expected_rate = reset.annual_rate_bps;
            reset_index += 1;
        }
        if item.annual_rate_bps != expected_rate {
            return Err(sqlx::Error::Protocol(
                "EMI recast rate does not match its rate history".into(),
            ));
        }
        let total = item
            .principal_due_minor
            .checked_add(item.interest_due_minor)
            .and_then(|value| value.checked_add(item.fees_due_minor))
            .ok_or_else(|| sqlx::Error::Protocol("EMI recast installment total overflow".into()))?;
        remaining = remaining
            .checked_sub(item.principal_due_minor)
            .ok_or_else(|| {
                sqlx::Error::Protocol("EMI recast principal balance underflow".into())
            })?;
        if total != item.total_due_minor || remaining != item.remaining_principal_minor {
            return Err(sqlx::Error::Protocol(
                "EMI recast installment totals or balance are inconsistent".into(),
            ));
        }
        principal_total = principal_total
            .checked_add(item.principal_due_minor)
            .ok_or_else(|| sqlx::Error::Protocol("EMI recast principal total overflow".into()))?;
        previous_due = Some(item.due_epoch_day);
    }
    if principal_total != write.principal_basis_minor
        || remaining != 0
        || reset_index != write.rate_resets.len()
    {
        return Err(sqlx::Error::Protocol(
            "EMI recast schedule does not fully amortize its principal".into(),
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn authoritative_rate_plan_folds_effective_and_prior_resets() {
        let stored = [
            RateReset {
                effective_installment: 3,
                annual_rate_bps: 1_500,
            },
            RateReset {
                effective_installment: 8,
                annual_rate_bps: 1_800,
            },
        ];
        let proposed = [RateReset {
            effective_installment: 8,
            annual_rate_bps: 1_800,
        }];
        assert!(validate_authoritative_rate_plan(1_200, &stored, 5, 1_500, &proposed).is_ok());
    }

    #[test]
    fn authoritative_rate_plan_rejects_caller_invented_rate_changes() {
        let stored = [RateReset {
            effective_installment: 8,
            annual_rate_bps: 1_800,
        }];
        let invented = [RateReset {
            effective_installment: 9,
            annual_rate_bps: 2_100,
        }];
        assert!(validate_authoritative_rate_plan(1_200, &stored, 5, 1_200, &invented).is_err());
    }
}
