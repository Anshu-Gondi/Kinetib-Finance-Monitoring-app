//! Compile-time checked PostgreSQL persistence for explicitly entered EMI data.
//!
//! This repository never discovers loans from transaction history. A payment
//! source must be explicitly confirmed, and allocations are append-only.

use kinetib_finance::emi::{Installment, LoanTerms, RateReset};
use sqlx::PgPool;
use std::collections::HashSet;
use uuid::Uuid;

/// Transactional schedule recasting after confirmed principal prepayment.
pub mod recast;
pub use recast::{EmiRecastContext, ScheduleRecastWrite};

pub const MAX_EMI_ACCOUNTS_PER_RESPONSE: i64 = 32;
pub const MAX_EMI_INSTALLMENTS_PER_PAGE: i64 = 64;

#[derive(Debug, Clone)]
pub struct EmiAccountRow {
    pub id: i64,
    pub sync_id: Uuid,
    pub revision: i64,
    pub schedule_revision: i64,
    pub loan_kind: i16,
    pub currency_code: String,
    pub minor_unit_exponent: i16,
    pub principal_minor: i64,
    pub annual_rate_bps: i32,
    pub apr_bps: Option<i32>,
    pub rate_behavior: i16,
    pub benchmark: i16,
    pub interest_method: i16,
    pub compounds_per_year: i16,
    pub tenure_months: i16,
    pub upfront_fee_minor: i64,
    pub monthly_fee_minor: i64,
    pub first_due_epoch_day: i64,
    pub is_active: bool,
}

#[derive(Debug, Clone)]
pub struct EmiInstallmentRow {
    pub id: i64,
    pub sync_id: Uuid,
    pub revision: i64,
    pub schedule_revision: i64,
    pub installment_number: i16,
    pub due_epoch_day: i64,
    pub annual_rate_bps: i32,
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
pub enum AllocationKind {
    Installment,
    PrincipalPrepayment,
}

impl AllocationKind {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Installment => "installment",
            Self::PrincipalPrepayment => "principal_prepayment",
        }
    }
}

/// Inserts a complete account, its user-entered rate resets and bounded schedule
/// in one transaction. The caller must calculate `schedule` from `terms` using
/// `kinetib_finance::emi::build_schedule` before calling this function.
pub async fn create_account_with_schedule(
    pool: &PgPool,
    user_id: i64,
    sync_id: Uuid,
    create_request_hash: &[u8; 32],
    terms: &LoanTerms,
    rate_resets: &[RateReset],
    installment_sync_ids: &[Uuid],
    installments: &[Installment],
    now_unix: i64,
) -> Result<EmiAccountRow, sqlx::Error> {
    validate_write(
        user_id,
        sync_id,
        terms,
        rate_resets,
        installment_sync_ids,
        installments,
        now_unix,
    )?;
    let currency = String::from_utf8(terms.currency_code.to_vec())
        .map_err(|_| sqlx::Error::Protocol("invalid EMI currency".into()))?;
    let mut tx = pool.begin().await?;
    let row = sqlx::query!(
        r#"
        INSERT INTO public.emi_accounts (
            user_id, sync_id, create_request_hash, loan_kind, currency_code, minor_unit_exponent,
            principal_minor, annual_rate_bps, apr_bps, rate_behavior, benchmark,
            interest_method, compounds_per_year, tenure_months, upfront_fee_minor,
            monthly_fee_minor, first_due_epoch_day, created_at_unix, updated_at_unix
        ) VALUES (
            $1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16, $17, $18, $18
        )
        ON CONFLICT (user_id, sync_id) DO NOTHING
        RETURNING id AS "id!"
        "#,
        user_id,
        sync_id,
        create_request_hash.to_vec(),
        terms.loan_kind as u8 as i16,
        currency,
        terms.minor_unit_exponent as u8 as i16,
        terms.principal_minor,
        terms.annual_rate_bps as i64 as i32,
        terms.apr_bps.map(|value| value as i64 as i32),
        terms.rate_behavior as u8 as i16,
        terms.benchmark as u8 as i16,
        terms.interest_method as u8 as i16,
        terms.compounds_per_year as u8 as i16,
        terms.tenure_months as u16 as i16,
        terms.upfront_fee_minor,
        terms.monthly_fee_minor,
        terms.first_due_epoch_day,
        now_unix,
    )
    .fetch_optional(&mut *tx)
    .await?;
    let account_id = match row {
        Some(row) => row.id,
        None => {
            let existing = sqlx::query!(
                r#"SELECT create_request_hash AS "create_request_hash!"
                   FROM public.emi_accounts WHERE user_id=$1 AND sync_id=$2 FOR UPDATE"#,
                user_id,
                sync_id
            )
            .fetch_optional(&mut *tx)
            .await?;
            let Some(existing) = existing else {
                return Err(sqlx::Error::Protocol(
                    "EMI create request conflicted without a stored account".into(),
                ));
            };
            if existing.create_request_hash.as_slice() != create_request_hash {
                return Err(sqlx::Error::Protocol(
                    "EMI account identity was reused with a different create payload".into(),
                ));
            }
            tx.commit().await?;
            return list_account_by_sync_id(pool, user_id, sync_id).await;
        }
    };

    sqlx::query!(
        r#"INSERT INTO public.emi_schedule_revisions (
              revision_id,user_id,account_id,schedule_revision,request_id,change_kind,
              effective_installment,principal_basis_minor,tenure_months,first_due_epoch_day,recorded_at_unix
           ) VALUES (gen_random_uuid(),$1,$2,1,$3,'initial',1,$4,$5,$6,$7)"#,
        user_id, account_id, sync_id, terms.principal_minor, terms.tenure_months as i16,
        terms.first_due_epoch_day, now_unix,
    ).execute(&mut *tx).await?;

    sqlx::query!(
        r#"INSERT INTO public.emi_rate_history
           (user_id, account_id, effective_installment, annual_rate_bps, event_kind, recorded_at_unix)
           VALUES ($1, $2, 1, $3, 'initial_rate', $4)"#,
        user_id,
        account_id,
        terms.annual_rate_bps as i64 as i32,
        now_unix,
    )
    .execute(&mut *tx)
    .await?;

    for reset in rate_resets {
        let effective = reset.effective_installment as u16 as i16;
        let rate = reset.annual_rate_bps as i64 as i32;
        sqlx::query!(
            r#"INSERT INTO public.emi_rate_resets
               (user_id, account_id, effective_installment, annual_rate_bps, updated_at_unix)
               VALUES ($1, $2, $3, $4, $5)"#,
            user_id,
            account_id,
            effective,
            rate,
            now_unix,
        )
        .execute(&mut *tx)
        .await?;
        sqlx::query!(
            r#"INSERT INTO public.emi_rate_history
               (user_id, account_id, effective_installment, annual_rate_bps, event_kind, recorded_at_unix)
               VALUES ($1, $2, $3, $4, 'rate_reset', $5)"#,
            user_id,
            account_id,
            effective,
            rate,
            now_unix,
        )
        .execute(&mut *tx)
        .await?;
    }

    // A single UNNEST insert persists at most 600 installments without a
    // per-row network round trip or a large dynamic SQL statement.
    let sync_ids = installment_sync_ids.to_vec();
    let numbers: Vec<i16> = installments.iter().map(|item| item.number as i16).collect();
    let due_days: Vec<i64> = installments.iter().map(|item| item.due_epoch_day).collect();
    let rates: Vec<i32> = installments
        .iter()
        .map(|item| item.annual_rate_bps as i32)
        .collect();
    let principal: Vec<i64> = installments
        .iter()
        .map(|item| item.principal_due_minor)
        .collect();
    let interest: Vec<i64> = installments
        .iter()
        .map(|item| item.interest_due_minor)
        .collect();
    let fees: Vec<i64> = installments
        .iter()
        .map(|item| item.fees_due_minor)
        .collect();
    let totals: Vec<i64> = installments
        .iter()
        .map(|item| item.total_due_minor)
        .collect();
    let balances: Vec<i64> = installments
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
        1_i64,
        &sync_ids,
        &numbers,
        &due_days,
        &rates,
        &principal,
        &interest,
        &fees,
        &totals,
        &balances,
        now_unix,
    )
    .execute(&mut *tx)
    .await?;

    tx.commit().await?;
    list_account_by_sync_id(pool, user_id, sync_id).await
}

/// Lists at most 32 active and archived loan identities for one owner.
pub async fn list_accounts(pool: &PgPool, user_id: i64) -> Result<Vec<EmiAccountRow>, sqlx::Error> {
    let rows = sqlx::query!(
        r#"
        SELECT id AS "id!", sync_id AS "sync_id!", revision AS "revision!",
               schedule_revision AS "schedule_revision!", loan_kind AS "loan_kind!",
               currency_code AS "currency_code!", minor_unit_exponent AS "minor_unit_exponent!",
               principal_minor AS "principal_minor!", annual_rate_bps AS "annual_rate_bps!",
               apr_bps AS "apr_bps?", rate_behavior AS "rate_behavior!", benchmark AS "benchmark!",
               interest_method AS "interest_method!", compounds_per_year AS "compounds_per_year!",
               tenure_months AS "tenure_months!", upfront_fee_minor AS "upfront_fee_minor!",
               monthly_fee_minor AS "monthly_fee_minor!", first_due_epoch_day AS "first_due_epoch_day!",
               is_active AS "is_active!"
        FROM public.emi_accounts WHERE user_id = $1
        ORDER BY is_active DESC, created_at_unix DESC, id DESC LIMIT $2
        "#,
        user_id,
        MAX_EMI_ACCOUNTS_PER_RESPONSE,
    )
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .map(|row| EmiAccountRow {
            id: row.id,
            sync_id: row.sync_id,
            revision: row.revision,
            schedule_revision: row.schedule_revision,
            loan_kind: row.loan_kind,
            currency_code: row.currency_code,
            minor_unit_exponent: row.minor_unit_exponent,
            principal_minor: row.principal_minor,
            annual_rate_bps: row.annual_rate_bps,
            apr_bps: row.apr_bps,
            rate_behavior: row.rate_behavior,
            benchmark: row.benchmark,
            interest_method: row.interest_method,
            compounds_per_year: row.compounds_per_year,
            tenure_months: row.tenure_months,
            upfront_fee_minor: row.upfront_fee_minor,
            monthly_fee_minor: row.monthly_fee_minor,
            first_due_epoch_day: row.first_due_epoch_day,
            is_active: row.is_active,
        })
        .collect())
}

async fn list_account_by_sync_id(
    pool: &PgPool,
    user_id: i64,
    sync_id: Uuid,
) -> Result<EmiAccountRow, sqlx::Error> {
    let row = sqlx::query!(
        r#"SELECT id AS "id!", sync_id AS "sync_id!", revision AS "revision!",
                  schedule_revision AS "schedule_revision!", loan_kind AS "loan_kind!",
                  currency_code AS "currency_code!", minor_unit_exponent AS "minor_unit_exponent!",
                  principal_minor AS "principal_minor!", annual_rate_bps AS "annual_rate_bps!",
                  apr_bps AS "apr_bps?", rate_behavior AS "rate_behavior!", benchmark AS "benchmark!",
                  interest_method AS "interest_method!", compounds_per_year AS "compounds_per_year!",
                  tenure_months AS "tenure_months!", upfront_fee_minor AS "upfront_fee_minor!",
                  monthly_fee_minor AS "monthly_fee_minor!", first_due_epoch_day AS "first_due_epoch_day!",
                  is_active AS "is_active!"
           FROM public.emi_accounts WHERE user_id=$1 AND sync_id=$2"#,
        user_id, sync_id
    ).fetch_one(pool).await?;
    Ok(EmiAccountRow {
        id: row.id,
        sync_id: row.sync_id,
        revision: row.revision,
        schedule_revision: row.schedule_revision,
        loan_kind: row.loan_kind,
        currency_code: row.currency_code,
        minor_unit_exponent: row.minor_unit_exponent,
        principal_minor: row.principal_minor,
        annual_rate_bps: row.annual_rate_bps,
        apr_bps: row.apr_bps,
        rate_behavior: row.rate_behavior,
        benchmark: row.benchmark,
        interest_method: row.interest_method,
        compounds_per_year: row.compounds_per_year,
        tenure_months: row.tenure_months,
        upfront_fee_minor: row.upfront_fee_minor,
        monthly_fee_minor: row.monthly_fee_minor,
        first_due_epoch_day: row.first_due_epoch_day,
        is_active: row.is_active,
    })
}

/// Returns one bounded page of installment rows with actual net payment
/// allocations and remaining planned amounts computed independently.
/// Bounded, append-only user-entered rate history for one loan identity.
#[derive(Debug, Clone)]
pub struct EmiRateHistoryRow {
    pub event_id: Uuid,
    pub effective_installment: i16,
    pub annual_rate_bps: i32,
    pub event_kind: String,
    pub recorded_at_unix: i64,
}

pub async fn list_rate_history(
    pool: &PgPool,
    user_id: i64,
    account_sync_id: Uuid,
) -> Result<Vec<EmiRateHistoryRow>, sqlx::Error> {
    if user_id <= 0 || account_sync_id.is_nil() {
        return Err(sqlx::Error::Protocol(
            "invalid EMI rate-history identity".into(),
        ));
    }
    let rows = sqlx::query!(
        r#"
        SELECT h.event_id AS "event_id!",
               h.effective_installment AS "effective_installment!",
               h.annual_rate_bps AS "annual_rate_bps!",
               h.event_kind AS "event_kind!",
               h.recorded_at_unix AS "recorded_at_unix!"
        FROM public.emi_rate_history AS h
        JOIN public.emi_accounts AS a
          ON a.user_id = h.user_id AND a.id = h.account_id
        WHERE h.user_id = $1 AND a.sync_id = $2
        ORDER BY h.recorded_at_unix ASC, h.effective_installment ASC, h.event_id ASC
        LIMIT 25
        "#,
        user_id,
        account_sync_id,
    )
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .map(|row| EmiRateHistoryRow {
            event_id: row.event_id,
            effective_installment: row.effective_installment,
            annual_rate_bps: row.annual_rate_bps,
            event_kind: row.event_kind,
            recorded_at_unix: row.recorded_at_unix,
        })
        .collect())
}

pub async fn list_installments(
    pool: &PgPool,
    user_id: i64,
    account_sync_id: Uuid,
    after_installment: i16,
    page_size: i64,
) -> Result<Vec<EmiInstallmentRow>, sqlx::Error> {
    let limit = page_size.clamp(1, MAX_EMI_INSTALLMENTS_PER_PAGE);
    let rows = sqlx::query!(
        r#"
        SELECT i.id AS "id!", i.sync_id AS "sync_id!", i.revision AS "revision!",
               i.schedule_revision AS "schedule_revision!", i.installment_number AS "installment_number!",
               i.due_epoch_day AS "due_epoch_day!", i.annual_rate_bps AS "annual_rate_bps!",
               i.principal_due_minor AS "principal_due_minor!", i.interest_due_minor AS "interest_due_minor!",
               i.fees_due_minor AS "fees_due_minor!", i.total_due_minor AS "total_due_minor!",
               i.remaining_principal_minor AS "remaining_principal_minor!",
               (COALESCE((SELECT SUM(a.amount_minor) FROM public.emi_payment_allocations a
                          WHERE a.user_id=i.user_id AND a.installment_id=i.id),0)
                - COALESCE((SELECT SUM(r.amount_minor) FROM public.emi_payment_allocation_reversals r
                            JOIN public.emi_payment_allocations a USING(allocation_id)
                            WHERE a.user_id=i.user_id AND a.installment_id=i.id),0))::bigint AS "paid_minor!",
               (COALESCE((SELECT SUM(a.principal_paid_minor) FROM public.emi_payment_allocations a WHERE a.user_id=i.user_id AND a.installment_id=i.id),0)
                - COALESCE((SELECT SUM(r.principal_reversed_minor) FROM public.emi_payment_allocation_reversals r JOIN public.emi_payment_allocations a USING(allocation_id) WHERE a.user_id=i.user_id AND a.installment_id=i.id),0))::bigint AS "principal_paid_minor!",
               (COALESCE((SELECT SUM(a.interest_paid_minor) FROM public.emi_payment_allocations a WHERE a.user_id=i.user_id AND a.installment_id=i.id),0)
                - COALESCE((SELECT SUM(r.interest_reversed_minor) FROM public.emi_payment_allocation_reversals r JOIN public.emi_payment_allocations a USING(allocation_id) WHERE a.user_id=i.user_id AND a.installment_id=i.id),0))::bigint AS "interest_paid_minor!",
               (COALESCE((SELECT SUM(a.fees_paid_minor) FROM public.emi_payment_allocations a WHERE a.user_id=i.user_id AND a.installment_id=i.id),0)
                - COALESCE((SELECT SUM(r.fees_reversed_minor) FROM public.emi_payment_allocation_reversals r JOIN public.emi_payment_allocations a USING(allocation_id) WHERE a.user_id=i.user_id AND a.installment_id=i.id),0))::bigint AS "fees_paid_minor!",
               GREATEST(i.total_due_minor - (
                COALESCE((SELECT SUM(a.amount_minor) FROM public.emi_payment_allocations a
                          WHERE a.user_id=i.user_id AND a.installment_id=i.id),0)
                - COALESCE((SELECT SUM(r.amount_minor) FROM public.emi_payment_allocation_reversals r
                            JOIN public.emi_payment_allocations a USING(allocation_id)
                            WHERE a.user_id=i.user_id AND a.installment_id=i.id),0)
               ),0)::bigint AS "outstanding_minor!",
               i.is_active AS "is_active!"
        FROM public.emi_installments i
        JOIN public.emi_accounts a ON a.id=i.account_id AND a.user_id=i.user_id
        WHERE i.user_id=$1 AND a.sync_id=$2 AND i.is_active=TRUE AND i.installment_number>$3
        ORDER BY i.installment_number LIMIT $4
        "#,
        user_id, account_sync_id, after_installment, limit
    ).fetch_all(pool).await?;
    Ok(rows
        .into_iter()
        .map(|row| EmiInstallmentRow {
            id: row.id,
            sync_id: row.sync_id,
            revision: row.revision,
            schedule_revision: row.schedule_revision,
            installment_number: row.installment_number,
            due_epoch_day: row.due_epoch_day,
            annual_rate_bps: row.annual_rate_bps,
            principal_due_minor: row.principal_due_minor,
            interest_due_minor: row.interest_due_minor,
            fees_due_minor: row.fees_due_minor,
            total_due_minor: row.total_due_minor,
            remaining_principal_minor: row.remaining_principal_minor,
            paid_minor: row.paid_minor,
            principal_paid_minor: row.principal_paid_minor,
            interest_paid_minor: row.interest_paid_minor,
            fees_paid_minor: row.fees_paid_minor,
            outstanding_minor: row.outstanding_minor,
            is_active: row.is_active,
        })
        .collect())
}

/// Stores the currency and amount explicitly confirmed for a transaction.
/// The database verifies the transaction exists, is an expense and matches the
/// selected scale; the transaction schema currently has no currency column.
pub async fn confirm_payment_source(
    pool: &PgPool,
    user_id: i64,
    transaction_sync_id: Uuid,
    currency_code: &str,
    minor_unit_exponent: u8,
    source_amount_minor: i64,
    confirmed_at_unix: i64,
) -> Result<(), sqlx::Error> {
    if user_id <= 0
        || transaction_sync_id.is_nil()
        || currency_code.len() != 3
        || !currency_code.bytes().all(|byte| byte.is_ascii_uppercase())
        || minor_unit_exponent > 3
        || source_amount_minor <= 0
        || confirmed_at_unix < 0
    {
        return Err(sqlx::Error::Protocol("invalid EMI payment source".into()));
    }
    sqlx::query!(
        r#"INSERT INTO public.emi_payment_sources
           (user_id, transaction_sync_id, currency_code, minor_unit_exponent, source_amount_minor, confirmed_at_unix)
           VALUES ($1,$2,$3,$4,$5,$6) ON CONFLICT (user_id, transaction_sync_id) DO NOTHING"#,
        user_id, transaction_sync_id, currency_code, minor_unit_exponent as i16,
        source_amount_minor, confirmed_at_unix
    ).execute(pool).await?;
    let row = sqlx::query!(
        r#"SELECT currency_code AS "currency_code!", minor_unit_exponent AS "minor_unit_exponent!",
                  source_amount_minor AS "source_amount_minor!"
           FROM public.emi_payment_sources WHERE user_id=$1 AND transaction_sync_id=$2"#,
        user_id,
        transaction_sync_id
    )
    .fetch_one(pool)
    .await?;
    if row.currency_code != currency_code
        || row.minor_unit_exponent != minor_unit_exponent as i16
        || row.source_amount_minor != source_amount_minor
    {
        return Err(sqlx::Error::Protocol(
            "EMI payment source identity was reused with different values".into(),
        ));
    }
    Ok(())
}

pub async fn allocate_payment(
    pool: &PgPool,
    user_id: i64,
    allocation_id: Uuid,
    account_sync_id: Uuid,
    installment_sync_id: Option<Uuid>,
    transaction_sync_id: Uuid,
    kind: AllocationKind,
    effective_installment: u16,
    amount_minor: i64,
    principal_paid_minor: i64,
    interest_paid_minor: i64,
    fees_paid_minor: i64,
    created_at_unix: i64,
) -> Result<(), sqlx::Error> {
    if user_id <= 0
        || allocation_id.is_nil()
        || account_sync_id.is_nil()
        || transaction_sync_id.is_nil()
        || effective_installment == 0
        || effective_installment > 600
        || amount_minor <= 0
        || created_at_unix < 0
        || principal_paid_minor < 0
        || interest_paid_minor < 0
        || fees_paid_minor < 0
        || principal_paid_minor
            .checked_add(interest_paid_minor)
            .and_then(|v| v.checked_add(fees_paid_minor))
            != Some(amount_minor)
        || (kind == AllocationKind::PrincipalPrepayment
            && (principal_paid_minor != amount_minor
                || interest_paid_minor != 0
                || fees_paid_minor != 0))
        || (kind == AllocationKind::Installment && installment_sync_id.is_none())
        || (kind == AllocationKind::PrincipalPrepayment && installment_sync_id.is_some())
    {
        return Err(sqlx::Error::Protocol(
            "invalid EMI payment allocation".into(),
        ));
    }
    let kind_text = kind.as_str();
    let row = sqlx::query!(
        r#"
        INSERT INTO public.emi_payment_allocations (
            allocation_id,user_id,account_id,installment_id,transaction_sync_id,
            allocation_kind,effective_installment,amount_minor,principal_paid_minor,
            interest_paid_minor,fees_paid_minor,created_at_unix
        )
        SELECT $1,$2,a.id,i.id,$5,$6,$7,$8,$9,$10,$11,$12
        FROM public.emi_accounts a
        LEFT JOIN public.emi_installments i
          ON i.user_id=a.user_id AND i.account_id=a.id AND i.sync_id=$4 AND i.is_active=TRUE
        WHERE a.user_id=$2 AND a.sync_id=$3 AND a.is_active=TRUE
          AND (($6='installment' AND i.id IS NOT NULL AND i.installment_number=$7)
            OR ($6='principal_prepayment' AND $4::uuid IS NULL))
        RETURNING allocation_id AS "allocation_id!"
        "#,
        allocation_id,
        user_id,
        account_sync_id,
        installment_sync_id,
        transaction_sync_id,
        kind_text,
        effective_installment as u16 as i16,
        amount_minor,
        principal_paid_minor,
        interest_paid_minor,
        fees_paid_minor,
        created_at_unix
    )
    .fetch_optional(pool)
    .await?;
    if row.is_none() {
        let existing = sqlx::query!(
            r#"SELECT a.user_id AS "user_id!", a.sync_id AS "account_sync_id!",
                      i.sync_id AS "installment_sync_id?", a0.transaction_sync_id AS "transaction_sync_id!",
                      a0.allocation_kind AS "allocation_kind!", a0.effective_installment AS "effective_installment!",
                      a0.amount_minor AS "amount_minor!", a0.principal_paid_minor AS "principal_paid_minor!",
                      a0.interest_paid_minor AS "interest_paid_minor!", a0.fees_paid_minor AS "fees_paid_minor!",
                      a0.created_at_unix AS "created_at_unix!"
               FROM public.emi_payment_allocations a0
               JOIN public.emi_accounts a ON a.id=a0.account_id AND a.user_id=a0.user_id
               LEFT JOIN public.emi_installments i ON i.id=a0.installment_id AND i.user_id=a0.user_id
               WHERE a0.allocation_id=$1"#,
            allocation_id
        ).fetch_optional(pool).await?;
        let Some(existing) = existing else {
            return Err(sqlx::Error::Protocol(
                "EMI account or installment was not found".into(),
            ));
        };
        let expected_installment = installment_sync_id;
        if existing.user_id != user_id
            || existing.account_sync_id != account_sync_id
            || existing.installment_sync_id != expected_installment
            || existing.transaction_sync_id != transaction_sync_id
            || existing.allocation_kind != kind_text
            || existing.effective_installment != effective_installment as i16
            || existing.amount_minor != amount_minor
            || existing.principal_paid_minor != principal_paid_minor
            || existing.interest_paid_minor != interest_paid_minor
            || existing.fees_paid_minor != fees_paid_minor
            || existing.created_at_unix != created_at_unix
        {
            return Err(sqlx::Error::Protocol(
                "EMI allocation ID was reused with a different payload".into(),
            ));
        }
    }
    Ok(())
}

pub async fn reverse_payment_allocation(
    pool: &PgPool,
    user_id: i64,
    reversal_id: Uuid,
    allocation_id: Uuid,
    amount_minor: i64,
    principal_reversed_minor: i64,
    interest_reversed_minor: i64,
    fees_reversed_minor: i64,
    reason: &str,
    created_at_unix: i64,
) -> Result<(), sqlx::Error> {
    if user_id <= 0
        || reversal_id.is_nil()
        || allocation_id.is_nil()
        || amount_minor <= 0
        || principal_reversed_minor < 0
        || interest_reversed_minor < 0
        || fees_reversed_minor < 0
        || principal_reversed_minor
            .checked_add(interest_reversed_minor)
            .and_then(|v| v.checked_add(fees_reversed_minor))
            != Some(amount_minor)
        || reason.trim().is_empty()
        || reason.len() > 256
        || created_at_unix < 0
    {
        return Err(sqlx::Error::Protocol(
            "invalid EMI allocation reversal".into(),
        ));
    }
    let row = sqlx::query!(
        r#"INSERT INTO public.emi_payment_allocation_reversals
           (reversal_id,user_id,allocation_id,amount_minor,principal_reversed_minor,
            interest_reversed_minor,fees_reversed_minor,reason,created_at_unix)
           SELECT $1,$2,a.allocation_id,$4,$5,$6,$7,$8,$9
           FROM public.emi_payment_allocations a
           WHERE a.user_id=$2 AND a.allocation_id=$3
           RETURNING reversal_id AS "reversal_id!""#,
        reversal_id,
        user_id,
        allocation_id,
        amount_minor,
        principal_reversed_minor,
        interest_reversed_minor,
        fees_reversed_minor,
        reason,
        created_at_unix
    )
    .fetch_optional(pool)
    .await?;
    if row.is_none() {
        let existing = sqlx::query!(
            r#"SELECT user_id AS "user_id!", allocation_id AS "allocation_id!",
                      amount_minor AS "amount_minor!", principal_reversed_minor AS "principal_reversed_minor!",
                      interest_reversed_minor AS "interest_reversed_minor!", fees_reversed_minor AS "fees_reversed_minor!",
                      reason AS "reason!", created_at_unix AS "created_at_unix!"
               FROM public.emi_payment_allocation_reversals WHERE reversal_id=$1"#,
            reversal_id
        ).fetch_optional(pool).await?;
        let Some(existing) = existing else {
            return Err(sqlx::Error::Protocol("EMI allocation was not found".into()));
        };
        if existing.user_id != user_id
            || existing.allocation_id != allocation_id
            || existing.amount_minor != amount_minor
            || existing.principal_reversed_minor != principal_reversed_minor
            || existing.interest_reversed_minor != interest_reversed_minor
            || existing.fees_reversed_minor != fees_reversed_minor
            || existing.reason != reason
            || existing.created_at_unix != created_at_unix
        {
            return Err(sqlx::Error::Protocol(
                "EMI reversal ID was reused with a different payload".into(),
            ));
        }
    }
    Ok(())
}

pub async fn assign_budget_commitment(
    pool: &PgPool,
    user_id: i64,
    account_sync_id: Uuid,
    installment_sync_id: Uuid,
    budget_id: i64,
    confirmed_currency_code: &str,
    confirmed_minor_unit_exponent: u8,
    expected_revision: Option<i64>,
    now_unix: i64,
) -> Result<(), sqlx::Error> {
    if user_id <= 0
        || account_sync_id.is_nil()
        || installment_sync_id.is_nil()
        || budget_id <= 0
        || confirmed_currency_code.len() != 3
        || !confirmed_currency_code
            .bytes()
            .all(|byte| byte.is_ascii_uppercase())
        || confirmed_minor_unit_exponent != 2
        || expected_revision.is_some_and(|revision| revision <= 0)
        || now_unix < 0
    {
        return Err(sqlx::Error::Protocol(
            "invalid EMI budget commitment".into(),
        ));
    }
    // Match the account-first lock order used by schedule recasting. This
    // serializes commitment assignment with replacement of the unpaid tail.
    let mut tx = pool.begin().await?;
    let account = sqlx::query!(
        r#"SELECT id AS "id!" FROM public.emi_accounts
           WHERE user_id=$1 AND sync_id=$2 AND is_active=TRUE FOR UPDATE"#,
        user_id,
        account_sync_id,
    )
    .fetch_optional(&mut *tx)
    .await?;
    if account.is_none() {
        return Err(sqlx::Error::RowNotFound);
    }
    let row = sqlx::query!(
        r#"
        INSERT INTO public.emi_budget_commitments (
            user_id,account_id,installment_id,budget_id,currency_code,minor_unit_exponent,amount_minor,updated_at_unix
        )
        SELECT $1,a.id,i.id,$4,$5,$6,i.total_due_minor,$8
        FROM public.emi_accounts a
        JOIN public.emi_installments i ON i.user_id=a.user_id AND i.account_id=a.id
        JOIN public.budget_allocations b ON b.user_id=a.user_id AND b.id=$4 AND b.is_active=TRUE
        WHERE a.user_id=$1 AND a.sync_id=$2 AND i.sync_id=$3 AND i.is_active=TRUE
          AND a.currency_code=$5 AND a.minor_unit_exponent=$6 AND $6=2
        ON CONFLICT (installment_id) DO UPDATE
          SET budget_id=EXCLUDED.budget_id, currency_code=EXCLUDED.currency_code,
              minor_unit_exponent=EXCLUDED.minor_unit_exponent, amount_minor=EXCLUDED.amount_minor,
              is_active=TRUE, updated_at_unix=EXCLUDED.updated_at_unix
          WHERE $7::bigint IS NOT NULL AND emi_budget_commitments.revision=$7
        RETURNING installment_id AS "installment_id!"
        "#,
        user_id, account_sync_id, installment_sync_id, budget_id,
        confirmed_currency_code, confirmed_minor_unit_exponent as i16, expected_revision, now_unix
    ).fetch_optional(&mut *tx).await?;
    if row.is_none() {
        // An exact retry can occur when the first commit succeeded but its IPC
        // response was lost. Accept only the same payload at the exact revision
        // produced by that operation; never increment the revision on replay.
        let existing = sqlx::query!(
            r#"SELECT c.budget_id, c.currency_code, c.minor_unit_exponent,
                      c.amount_minor, i.total_due_minor AS "expected_amount_minor!",
                      c.revision, c.updated_at_unix, c.is_active
               FROM public.emi_budget_commitments c
               JOIN public.emi_accounts a ON a.user_id=c.user_id AND a.id=c.account_id
               JOIN public.emi_installments i ON i.user_id=c.user_id AND i.id=c.installment_id
               WHERE c.user_id=$1 AND a.sync_id=$2 AND i.sync_id=$3"#,
            user_id,
            account_sync_id,
            installment_sync_id
        )
        .fetch_optional(&mut *tx)
        .await?;
        let replay_revision = existing
            .as_ref()
            .is_some_and(|value| match expected_revision {
                None => value.revision == 1,
                Some(revision) => revision.checked_add(1) == Some(value.revision),
            });
        let exact_replay = existing.as_ref().is_some_and(|value| {
            value.budget_id == budget_id
                && value.currency_code == confirmed_currency_code
                && value.minor_unit_exponent == confirmed_minor_unit_exponent as i16
                && value.amount_minor == value.expected_amount_minor
                && value.updated_at_unix == now_unix
                && value.is_active
        });
        if !replay_revision || !exact_replay {
            return Err(sqlx::Error::Protocol(
                "EMI commitment target was not found or changed".into(),
            ));
        }
    }
    tx.commit().await?;
    Ok(())
}

/// Planned, unpaid EMI commitments for a single budget period. Actual payment
/// transactions remain in the normal spending aggregate and are not copied.
pub async fn planned_commitments_for_budget(
    pool: &PgPool,
    user_id: i64,
    budget_id: i64,
    period_start_unix: i64,
    period_end_unix: Option<i64>,
) -> Result<(i64, Option<String>, Option<u8>), sqlx::Error> {
    let row = sqlx::query!(
        r#"
        SELECT COALESCE(SUM(GREATEST(c.amount_minor - (
            COALESCE((SELECT SUM(a.amount_minor) FROM public.emi_payment_allocations a
                      WHERE a.user_id=c.user_id AND a.installment_id=i.id),0)
            - COALESCE((SELECT SUM(r.amount_minor) FROM public.emi_payment_allocation_reversals r
                        JOIN public.emi_payment_allocations a USING(allocation_id)
                        WHERE a.user_id=c.user_id AND a.installment_id=i.id),0)
        ),0)),0)::bigint AS "planned_minor!",
               MAX(c.currency_code) AS "currency_code?",
               MAX(c.minor_unit_exponent)::smallint AS "minor_unit_exponent?"
        FROM public.emi_budget_commitments c
        JOIN public.emi_installments i ON i.user_id=c.user_id AND i.id=c.installment_id
        WHERE c.user_id=$1 AND c.budget_id=$2 AND c.is_active=TRUE AND i.is_active=TRUE
          AND i.due_epoch_day * 86400 >= $3
          AND ($4::bigint IS NULL OR i.due_epoch_day * 86400 <= $4)
        "#,
        user_id,
        budget_id,
        period_start_unix,
        period_end_unix
    )
    .fetch_one(pool)
    .await?;
    Ok((
        row.planned_minor,
        row.currency_code,
        row.minor_unit_exponent.map(|value| value as u8),
    ))
}

fn validate_write(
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
        while rate_resets
            .get(reset_index)
            .is_some_and(|reset| reset.effective_installment == number)
        {
            expected_rate = rate_resets[reset_index].annual_rate_bps;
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
