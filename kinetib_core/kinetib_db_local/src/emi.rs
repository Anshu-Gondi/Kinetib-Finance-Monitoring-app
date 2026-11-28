//! Compile-time checked SQLite persistence for device-local EMI records.
//!
//! This crate has no PostgreSQL or CloudSync dependency. A LocalOnly account
//! always remains in this SQLite database until the user explicitly changes
//! storage mode through the separate transition workflow.

use crate::LocalDbContext;
use kinetib_finance::emi::{Installment, LoanTerms, RateReset};
use uuid::Uuid;

/// Transactional schedule recasting after confirmed principal prepayment.
pub mod recast;

mod validation;
pub use recast::{EmiRecastContext, ScheduleRecastWrite};
use validation::validate_write;

pub const MAX_EMI_ACCOUNTS_PER_RESPONSE: i64 = 32;
pub const MAX_EMI_INSTALLMENTS_PER_PAGE: i64 = 64;

#[derive(Debug, Clone)]
pub struct EmiAccountRow {
    pub id: i64,
    pub sync_id: Uuid,
    pub revision: i64,
    pub schedule_revision: i64,
    pub loan_kind: i64,
    pub currency_code: String,
    pub minor_unit_exponent: i64,
    pub principal_minor: i64,
    pub annual_rate_bps: i64,
    pub apr_bps: Option<i64>,
    pub rate_behavior: i64,
    pub benchmark: i64,
    pub interest_method: i64,
    pub compounds_per_year: i64,
    pub tenure_months: i64,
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
    pub installment_number: i64,
    pub due_epoch_day: i64,
    pub annual_rate_bps: i64,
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

pub async fn create_account_with_schedule(
    db: &LocalDbContext,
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
    let sync_id_text = sync_id.to_string();
    let create_request_hash_bytes = create_request_hash.to_vec();
    let loan_kind = terms.loan_kind as u8 as i64;
    let minor_unit_exponent = terms.minor_unit_exponent as u8 as i64;
    let annual_rate_bps = terms.annual_rate_bps as u64 as i64;
    let apr_bps = terms.apr_bps.map(|value| value as u64 as i64);
    let rate_behavior = terms.rate_behavior as u8 as i64;
    let benchmark = terms.benchmark as u8 as i64;
    let interest_method = terms.interest_method as u8 as i64;
    let compounds_per_year = terms.compounds_per_year as u8 as i64;
    let tenure_months = terms.tenure_months as u16 as i64;
    let mut tx = db.pool.begin().await?;
    let row = sqlx::query!(
        r#"
        INSERT INTO emi_accounts (
            user_id,sync_id,create_request_hash,loan_kind,currency_code,minor_unit_exponent,principal_minor,
            annual_rate_bps,apr_bps,rate_behavior,benchmark,interest_method,
            compounds_per_year,tenure_months,upfront_fee_minor,monthly_fee_minor,
            first_due_epoch_day,created_at_unix,updated_at_unix
        ) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18,?18)
        ON CONFLICT(user_id,sync_id) DO NOTHING
        RETURNING id AS "id!"
        "#,
        user_id,
        sync_id_text,
        create_request_hash_bytes,
        loan_kind,
        currency,
        minor_unit_exponent,
        terms.principal_minor,
        annual_rate_bps,
        apr_bps,
        rate_behavior,
        benchmark,
        interest_method,
        compounds_per_year,
        tenure_months,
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
                r#"SELECT create_request_hash AS "create_request_hash!: Vec<u8>"
                   FROM emi_accounts WHERE user_id=?1 AND sync_id=?2"#,
                user_id,
                sync_id_text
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
            return list_account_by_sync_id(db, user_id, sync_id).await;
        }
    };

    let initial_revision_id = Uuid::new_v4().to_string();
    let initial_rate_event_id = Uuid::new_v4().to_string();
    sqlx::query!(
        r#"INSERT INTO emi_schedule_revisions (
              revision_id,user_id,account_id,schedule_revision,request_id,change_kind,
              effective_installment,principal_basis_minor,tenure_months,first_due_epoch_day,recorded_at_unix
           ) VALUES (?1,?2,?3,1,?4,'initial',1,?5,?6,?7,?8)"#,
        initial_revision_id, user_id, account_id, sync_id_text,
        terms.principal_minor, tenure_months,
        terms.first_due_epoch_day, now_unix,
    ).execute(&mut *tx).await?;

    sqlx::query!(
        r#"INSERT INTO emi_rate_history
           (event_id,user_id,account_id,effective_installment,annual_rate_bps,event_kind,recorded_at_unix)
           VALUES (?1,?2,?3,1,?4,'initial_rate',?5)"#,
        initial_rate_event_id, user_id, account_id,
        annual_rate_bps, now_unix
    ).execute(&mut *tx).await?;

    for reset in rate_resets {
        let effective = reset.effective_installment as u16 as i64;
        let rate = reset.annual_rate_bps as u64 as i64;
        sqlx::query!(
            r#"INSERT INTO emi_rate_resets
               (user_id,account_id,effective_installment,annual_rate_bps,updated_at_unix)
               VALUES (?1,?2,?3,?4,?5)"#,
            user_id,
            account_id,
            effective,
            rate,
            now_unix
        )
        .execute(&mut *tx)
        .await?;
        let event_id = Uuid::new_v4().to_string();
        sqlx::query!(
            r#"INSERT INTO emi_rate_history
               (event_id,user_id,account_id,effective_installment,annual_rate_bps,event_kind,recorded_at_unix)
               VALUES (?1,?2,?3,?4,?5,'rate_reset',?6)"#,
            event_id, user_id, account_id, effective, rate, now_unix
        ).execute(&mut *tx).await?;
    }

    for (index, item) in installments.iter().enumerate() {
        let installment_sync_id_text = installment_sync_ids[index].to_string();
        let installment_number = item.number as u16 as i64;
        let installment_rate_bps = item.annual_rate_bps as u64 as i64;
        sqlx::query!(
            r#"INSERT INTO emi_installments (
                user_id,account_id,sync_id,schedule_revision,installment_number,due_epoch_day,
                annual_rate_bps,principal_due_minor,interest_due_minor,fees_due_minor,
                total_due_minor,remaining_principal_minor,created_at_unix,updated_at_unix
            ) VALUES (?1,?2,?3,1,?4,?5,?6,?7,?8,?9,?10,?11,?12,?12)"#,
            user_id,
            account_id,
            installment_sync_id_text,
            installment_number,
            item.due_epoch_day,
            installment_rate_bps,
            item.principal_due_minor,
            item.interest_due_minor,
            item.fees_due_minor,
            item.total_due_minor,
            item.remaining_principal_minor,
            now_unix
        )
        .execute(&mut *tx)
        .await?;
    }

    tx.commit().await?;
    list_account_by_sync_id(db, user_id, sync_id).await
}

pub async fn list_accounts(
    db: &LocalDbContext,
    user_id: i64,
) -> Result<Vec<EmiAccountRow>, sqlx::Error> {
    let rows = sqlx::query!(
        r#"SELECT id AS "id!",sync_id AS "sync_id!",revision AS "revision!",
                  schedule_revision AS "schedule_revision!",loan_kind AS "loan_kind!",
                  currency_code AS "currency_code!",minor_unit_exponent AS "minor_unit_exponent!",
                  principal_minor AS "principal_minor!",annual_rate_bps AS "annual_rate_bps!",
                  apr_bps AS "apr_bps?",rate_behavior AS "rate_behavior!",benchmark AS "benchmark!",
                  interest_method AS "interest_method!",compounds_per_year AS "compounds_per_year!",
                  tenure_months AS "tenure_months!",upfront_fee_minor AS "upfront_fee_minor!",
                  monthly_fee_minor AS "monthly_fee_minor!",first_due_epoch_day AS "first_due_epoch_day!",
                  is_active AS "is_active!: bool"
           FROM emi_accounts WHERE user_id=?1
           ORDER BY is_active DESC,created_at_unix DESC,id DESC LIMIT ?2"#,
        user_id, MAX_EMI_ACCOUNTS_PER_RESPONSE
    ).fetch_all(&db.pool).await?;
    rows.into_iter()
        .map(|row| {
            map_account(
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
        })
        .collect()
}

async fn list_account_by_sync_id(
    db: &LocalDbContext,
    user_id: i64,
    sync_id: Uuid,
) -> Result<EmiAccountRow, sqlx::Error> {
    let sync_id_text = sync_id.to_string();
    let row = sqlx::query!(
        r#"SELECT id AS "id!",sync_id AS "sync_id!",revision AS "revision!",
                  schedule_revision AS "schedule_revision!",loan_kind AS "loan_kind!",
                  currency_code AS "currency_code!",minor_unit_exponent AS "minor_unit_exponent!",
                  principal_minor AS "principal_minor!",annual_rate_bps AS "annual_rate_bps!",
                  apr_bps AS "apr_bps?",rate_behavior AS "rate_behavior!",benchmark AS "benchmark!",
                  interest_method AS "interest_method!",compounds_per_year AS "compounds_per_year!",
                  tenure_months AS "tenure_months!",upfront_fee_minor AS "upfront_fee_minor!",
                  monthly_fee_minor AS "monthly_fee_minor!",first_due_epoch_day AS "first_due_epoch_day!",
                  is_active AS "is_active!: bool"
           FROM emi_accounts WHERE user_id=?1 AND sync_id=?2"#,
        user_id, sync_id_text
    ).fetch_one(&db.pool).await?;
    map_account(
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
fn map_account(
    id: i64,
    sync_id: String,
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
) -> Result<EmiAccountRow, sqlx::Error> {
    let sync_id = Uuid::parse_str(&sync_id)
        .map_err(|_| sqlx::Error::Protocol("stored EMI account UUID is malformed".into()))?;
    if sync_id.is_nil() || id <= 0 || revision <= 0 || schedule_revision <= 0 {
        return Err(sqlx::Error::Protocol(
            "stored EMI account identity or revision is invalid".into(),
        ));
    }
    Ok(EmiAccountRow {
        id,
        sync_id,
        revision,
        schedule_revision,
        loan_kind,
        currency_code,
        minor_unit_exponent,
        principal_minor,
        annual_rate_bps,
        apr_bps,
        rate_behavior,
        benchmark,
        interest_method,
        compounds_per_year,
        tenure_months,
        upfront_fee_minor,
        monthly_fee_minor,
        first_due_epoch_day,
        is_active,
    })
}

/// Bounded, append-only user-entered rate history for one loan identity.
#[derive(Debug, Clone)]
pub struct EmiRateHistoryRow {
    pub event_id: Uuid,
    pub effective_installment: i64,
    pub annual_rate_bps: i64,
    pub event_kind: String,
    pub recorded_at_unix: i64,
}

pub async fn list_rate_history(
    db: &LocalDbContext,
    user_id: i64,
    account_sync_id: Uuid,
) -> Result<Vec<EmiRateHistoryRow>, sqlx::Error> {
    if user_id <= 0 || account_sync_id.is_nil() {
        return Err(sqlx::Error::Protocol(
            "invalid EMI rate-history identity".into(),
        ));
    }
    let account_sync_id_text = account_sync_id.to_string();
    let rows = sqlx::query!(
        r#"
        SELECT h.event_id AS "event_id!: String",
               h.effective_installment AS "effective_installment!",
               h.annual_rate_bps AS "annual_rate_bps!",
               h.event_kind AS "event_kind!: String",
               h.recorded_at_unix AS "recorded_at_unix!"
        FROM emi_rate_history AS h
        JOIN emi_accounts AS a
          ON a.user_id = h.user_id AND a.id = h.account_id
        WHERE h.user_id = ?1 AND a.sync_id = ?2
        ORDER BY h.recorded_at_unix ASC, h.effective_installment ASC, h.event_id ASC
        LIMIT 25
        "#,
        user_id,
        account_sync_id_text,
    )
    .fetch_all(&db.pool)
    .await?;
    let mut result = Vec::with_capacity(rows.len());
    for row in rows {
        let event_id =
            Uuid::parse_str(&row.event_id).map_err(|error| sqlx::Error::Decode(Box::new(error)))?;
        result.push(EmiRateHistoryRow {
            event_id,
            effective_installment: row.effective_installment,
            annual_rate_bps: row.annual_rate_bps,
            event_kind: row.event_kind,
            recorded_at_unix: row.recorded_at_unix,
        });
    }
    Ok(result)
}

pub async fn list_installments(
    db: &LocalDbContext,
    user_id: i64,
    account_sync_id: Uuid,
    after_installment: i64,
    page_size: i64,
) -> Result<Vec<EmiInstallmentRow>, sqlx::Error> {
    let limit = page_size.clamp(1, MAX_EMI_INSTALLMENTS_PER_PAGE);
    let account_sync_id_text = account_sync_id.to_string();
    let rows = sqlx::query!(
        r#"SELECT i.id AS "id!",i.sync_id AS "sync_id!",i.revision AS "revision!",
                  i.schedule_revision AS "schedule_revision!",i.installment_number AS "installment_number!",
                  i.due_epoch_day AS "due_epoch_day!",i.annual_rate_bps AS "annual_rate_bps!",
                  i.principal_due_minor AS "principal_due_minor!",i.interest_due_minor AS "interest_due_minor!",
                  i.fees_due_minor AS "fees_due_minor!",i.total_due_minor AS "total_due_minor!",
                  i.remaining_principal_minor AS "remaining_principal_minor!",
                  (COALESCE((SELECT SUM(a.amount_minor) FROM emi_payment_allocations a
                    WHERE a.user_id=i.user_id AND a.installment_id=i.id),0)
                   - COALESCE((SELECT SUM(r.amount_minor) FROM emi_payment_allocation_reversals r
                    JOIN emi_payment_allocations a USING(allocation_id)
                    WHERE a.user_id=i.user_id AND a.installment_id=i.id),0)) AS "paid_minor!: i64",
                  (COALESCE((SELECT SUM(a.principal_paid_minor) FROM emi_payment_allocations a WHERE a.user_id=i.user_id AND a.installment_id=i.id),0)
                   - COALESCE((SELECT SUM(r.principal_reversed_minor) FROM emi_payment_allocation_reversals r JOIN emi_payment_allocations a USING(allocation_id) WHERE a.user_id=i.user_id AND a.installment_id=i.id),0)) AS "principal_paid_minor!: i64",
                  (COALESCE((SELECT SUM(a.interest_paid_minor) FROM emi_payment_allocations a WHERE a.user_id=i.user_id AND a.installment_id=i.id),0)
                   - COALESCE((SELECT SUM(r.interest_reversed_minor) FROM emi_payment_allocation_reversals r JOIN emi_payment_allocations a USING(allocation_id) WHERE a.user_id=i.user_id AND a.installment_id=i.id),0)) AS "interest_paid_minor!: i64",
                  (COALESCE((SELECT SUM(a.fees_paid_minor) FROM emi_payment_allocations a WHERE a.user_id=i.user_id AND a.installment_id=i.id),0)
                   - COALESCE((SELECT SUM(r.fees_reversed_minor) FROM emi_payment_allocation_reversals r JOIN emi_payment_allocations a USING(allocation_id) WHERE a.user_id=i.user_id AND a.installment_id=i.id),0)) AS "fees_paid_minor!: i64",
                  MAX(i.total_due_minor - (
                    COALESCE((SELECT SUM(a.amount_minor) FROM emi_payment_allocations a
                      WHERE a.user_id=i.user_id AND a.installment_id=i.id),0)
                    - COALESCE((SELECT SUM(r.amount_minor) FROM emi_payment_allocation_reversals r
                      JOIN emi_payment_allocations a USING(allocation_id)
                      WHERE a.user_id=i.user_id AND a.installment_id=i.id),0)
                  ),0) AS "outstanding_minor!: i64",
                  (i.is_active != 0) AS "is_active!: bool"
           FROM emi_installments i JOIN emi_accounts a ON a.id=i.account_id AND a.user_id=i.user_id
           WHERE i.user_id=?1 AND a.sync_id=?2 AND i.is_active=1 AND i.installment_number>?3
           ORDER BY i.installment_number LIMIT ?4"#,
        user_id, account_sync_id_text, after_installment, limit
    ).fetch_all(&db.pool).await?;
    rows.into_iter()
        .map(|row| {
            let sync_id = Uuid::parse_str(&row.sync_id).map_err(|_| {
                sqlx::Error::Protocol("stored EMI installment UUID is malformed".into())
            })?;
            if sync_id.is_nil() || row.id <= 0 || row.revision <= 0 || row.schedule_revision <= 0 {
                return Err(sqlx::Error::Protocol(
                    "stored EMI installment identity or revision is invalid".into(),
                ));
            }
            Ok(EmiInstallmentRow {
                id: row.id,
                sync_id,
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
        })
        .collect()
}

pub async fn confirm_payment_source(
    db: &LocalDbContext,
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
    let transaction_sync_id_text = transaction_sync_id.to_string();
    let minor_unit_exponent_i64 = minor_unit_exponent as u8 as i64;
    sqlx::query!(
        r#"INSERT INTO emi_payment_sources
           (user_id,transaction_sync_id,currency_code,minor_unit_exponent,source_amount_minor,confirmed_at_unix)
           VALUES (?1,?2,?3,?4,?5,?6) ON CONFLICT(user_id,transaction_sync_id) DO NOTHING"#,
        user_id, transaction_sync_id_text, currency_code,
        minor_unit_exponent_i64, source_amount_minor, confirmed_at_unix
    ).execute(&db.pool).await?;
    let row = sqlx::query!(
        r#"SELECT currency_code AS "currency_code!",minor_unit_exponent AS "minor_unit_exponent!",
                  source_amount_minor AS "source_amount_minor!"
           FROM emi_payment_sources WHERE user_id=?1 AND transaction_sync_id=?2"#,
        user_id,
        transaction_sync_id_text
    )
    .fetch_one(&db.pool)
    .await?;
    if row.currency_code != currency_code
        || row.minor_unit_exponent != minor_unit_exponent as i64
        || row.source_amount_minor != source_amount_minor
    {
        return Err(sqlx::Error::Protocol(
            "EMI payment source identity was reused with different values".into(),
        ));
    }
    Ok(())
}

pub async fn allocate_payment(
    db: &LocalDbContext,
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
    let account_sync_id_text = account_sync_id.to_string();
    let allocation_id_text = allocation_id.to_string();
    let transaction_sync_id_text = transaction_sync_id.to_string();
    let effective_installment_i64 = effective_installment as u16 as i64;

    // Exact retries must be recognized before checking whether the original
    // installment is still active: a successful recast deliberately deactivates
    // that row, but must not turn a lost-response retry into a false failure.
    let existing = sqlx::query!(
        r#"SELECT a.user_id AS "user_id!", owner.sync_id AS "account_sync_id!",
                  installment.sync_id AS "installment_sync_id?",
                  a.transaction_sync_id AS "transaction_sync_id!",
                  a.allocation_kind AS "allocation_kind!",
                  a.effective_installment AS "effective_installment!",
                  a.amount_minor AS "amount_minor!",
                  a.principal_paid_minor AS "principal_paid_minor!",
                  a.interest_paid_minor AS "interest_paid_minor!",
                  a.fees_paid_minor AS "fees_paid_minor!",
                  a.created_at_unix AS "created_at_unix!"
           FROM emi_payment_allocations a
           JOIN emi_accounts owner ON owner.user_id=a.user_id AND owner.id=a.account_id
           LEFT JOIN emi_installments installment
             ON installment.user_id=a.user_id AND installment.id=a.installment_id
           WHERE a.allocation_id=?1"#,
        allocation_id_text
    )
    .fetch_optional(&db.pool)
    .await?;
    if let Some(existing) = existing {
        let expected_installment = installment_sync_id.map(|id| id.to_string());
        if existing.user_id != user_id
            || existing.account_sync_id != account_sync_id_text
            || existing.installment_sync_id != expected_installment
            || existing.transaction_sync_id != transaction_sync_id_text
            || existing.allocation_kind != kind_text
            || existing.effective_installment != effective_installment_i64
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
        return Ok(());
    }

    let account_id = sqlx::query!(
        r#"SELECT id AS "id!" FROM emi_accounts WHERE user_id=?1 AND sync_id=?2 AND is_active=1"#,
        user_id,
        account_sync_id_text
    )
    .fetch_optional(&db.pool)
    .await?;
    let Some(account) = account_id else {
        return Err(sqlx::Error::Protocol("EMI account was not found".into()));
    };
    let installment_id = if let Some(installment_sync_id) = installment_sync_id {
        let installment_sync_id_text = installment_sync_id.to_string();
        sqlx::query!(
            r#"SELECT id AS "id!" FROM emi_installments
               WHERE user_id=?1 AND account_id=?2 AND sync_id=?3 AND is_active=1"#,
            user_id,
            account.id,
            installment_sync_id_text
        )
        .fetch_optional(&db.pool)
        .await?
        .map(|row| row.id)
    } else {
        None
    };
    if kind == AllocationKind::Installment && installment_id.is_none() {
        return Err(sqlx::Error::Protocol(
            "EMI installment was not found".into(),
        ));
    }
    sqlx::query!(
        r#"INSERT INTO emi_payment_allocations
           (allocation_id,user_id,account_id,installment_id,transaction_sync_id,allocation_kind,effective_installment,
            amount_minor,principal_paid_minor,interest_paid_minor,fees_paid_minor,created_at_unix)
           VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12)"#,
        allocation_id_text, user_id, account.id, installment_id,
        transaction_sync_id_text, kind_text, effective_installment_i64,
        amount_minor, principal_paid_minor, interest_paid_minor, fees_paid_minor, created_at_unix
    ).execute(&db.pool).await?;
    // The SQLite BEFORE INSERT trigger recognizes a concurrent exact replay
    // (RAISE(IGNORE)) and rejects key reuse with a different payload. The write
    // statement itself is atomic, so no second read is needed here.
    Ok(())
}

pub async fn reverse_payment_allocation(
    db: &LocalDbContext,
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
    let reversal_id_text = reversal_id.to_string();
    let allocation_id_text = allocation_id.to_string();
    let row = sqlx::query!(
        r#"INSERT INTO emi_payment_allocation_reversals
           (reversal_id,user_id,allocation_id,amount_minor,principal_reversed_minor,interest_reversed_minor,fees_reversed_minor,"reason",created_at_unix)
           SELECT ?1,?2,a.allocation_id,?4,?5,?6,?7,?8,?9
           FROM emi_payment_allocations a WHERE a.user_id=?2 AND a.allocation_id=?3
           RETURNING reversal_id AS "reversal_id!""#,
        reversal_id_text, user_id, allocation_id_text, amount_minor,
        principal_reversed_minor, interest_reversed_minor, fees_reversed_minor, reason, created_at_unix
    ).fetch_optional(&db.pool).await?;
    if row.is_none() {
        let existing = sqlx::query!(
            r#"SELECT user_id AS "user_id!", allocation_id AS "allocation_id!",
                      amount_minor AS "amount_minor!", principal_reversed_minor AS "principal_reversed_minor!",
                      interest_reversed_minor AS "interest_reversed_minor!", fees_reversed_minor AS "fees_reversed_minor!",
                      "reason" AS "reason!", created_at_unix AS "created_at_unix!"
               FROM emi_payment_allocation_reversals WHERE reversal_id=?1"#,
            reversal_id_text
        ).fetch_optional(&db.pool).await?;
        let Some(existing) = existing else {
            return Err(sqlx::Error::Protocol("EMI allocation was not found".into()));
        };
        if existing.user_id != user_id
            || existing.allocation_id != allocation_id_text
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
    db: &LocalDbContext,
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
    // Account validation, commitment mutation, and replay detection share one
    // transaction. SQLite serializes writers; a conflicting stale snapshot
    // fails closed instead of leaving a commitment on a replaced installment.
    let mut tx = db.pool.begin().await?;
    let account_sync_id_text = account_sync_id.to_string();
    let account = sqlx::query!(
        r#"SELECT id AS "id!" FROM emi_accounts
           WHERE user_id=?1 AND sync_id=?2 AND is_active=1"#,
        user_id,
        account_sync_id_text,
    )
    .fetch_optional(&mut *tx)
    .await?;
    if account.is_none() {
        return Err(sqlx::Error::RowNotFound);
    }
    let installment_sync_id_text = installment_sync_id.to_string();
    let minor_unit_exponent_i64 = confirmed_minor_unit_exponent as i64;
    let row = sqlx::query!(
        r#"INSERT INTO emi_budget_commitments
           (user_id,account_id,installment_id,budget_id,currency_code,minor_unit_exponent,amount_minor,updated_at_unix)
           SELECT ?1,a.id,i.id,?4,?5,?6,i.total_due_minor,?8
           FROM emi_accounts a
           JOIN emi_installments i ON i.user_id=a.user_id AND i.account_id=a.id
           JOIN budget_allocations b ON b.user_id=a.user_id AND b.id=?4 AND b.is_active=1
           WHERE a.user_id=?1 AND a.sync_id=?2 AND i.sync_id=?3 AND i.is_active=1
             AND a.currency_code=?5 AND a.minor_unit_exponent=?6 AND ?6=2
           ON CONFLICT(installment_id) DO UPDATE SET
             budget_id=excluded.budget_id,currency_code=excluded.currency_code,
             minor_unit_exponent=excluded.minor_unit_exponent,amount_minor=excluded.amount_minor,
             is_active=1,revision=emi_budget_commitments.revision+1,
             updated_at_unix=excluded.updated_at_unix
           WHERE ?7 IS NOT NULL AND emi_budget_commitments.revision=?7
           RETURNING installment_id AS "installment_id!""#,
        user_id, account_sync_id_text, installment_sync_id_text,
        budget_id, confirmed_currency_code, minor_unit_exponent_i64,
        expected_revision, now_unix
    ).fetch_optional(&mut *tx).await?;
    if row.is_none() {
        // An exact retry can occur when the first commit succeeded but its IPC
        // response was lost. Accept only the same payload at the exact revision
        // produced by that operation; never increment the revision on replay.
        let existing = sqlx::query!(
            r#"SELECT c.budget_id, c.currency_code, c.minor_unit_exponent,
                      c.amount_minor, i.total_due_minor AS "expected_amount_minor!",
                      c.revision, c.updated_at_unix, c.is_active
               FROM emi_budget_commitments c
               JOIN emi_accounts a ON a.user_id=c.user_id AND a.id=c.account_id
               JOIN emi_installments i ON i.user_id=c.user_id AND i.id=c.installment_id
               WHERE c.user_id=?1 AND a.sync_id=?2 AND i.sync_id=?3"#,
            user_id,
            account_sync_id_text,
            installment_sync_id_text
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
                && value.minor_unit_exponent == minor_unit_exponent_i64
                && value.amount_minor == value.expected_amount_minor
                && value.updated_at_unix == now_unix
                && value.is_active == 1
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

pub async fn planned_commitments_for_budget(
    db: &LocalDbContext,
    user_id: i64,
    budget_id: i64,
    period_start_unix: i64,
    period_end_unix: Option<i64>,
) -> Result<(i64, Option<String>, Option<u8>), sqlx::Error> {
    let row = sqlx::query!(
        r#"SELECT COALESCE(SUM(MAX(c.amount_minor - (
             COALESCE((SELECT SUM(a.amount_minor) FROM emi_payment_allocations a
               WHERE a.user_id=c.user_id AND a.installment_id=i.id),0)
             - COALESCE((SELECT SUM(r.amount_minor) FROM emi_payment_allocation_reversals r
               JOIN emi_payment_allocations a USING(allocation_id)
               WHERE a.user_id=c.user_id AND a.installment_id=i.id),0)
           ),0)),0) AS "planned_minor!",
           MAX(c.currency_code) AS "currency_code?: String",
           MAX(c.minor_unit_exponent) AS "minor_unit_exponent?: i64"
           FROM emi_budget_commitments c
           JOIN emi_installments i ON i.user_id=c.user_id AND i.id=c.installment_id
           WHERE c.user_id=?1 AND c.budget_id=?2 AND c.is_active=1 AND i.is_active=1
             AND i.due_epoch_day * 86400 >= ?3
             AND (?4 IS NULL OR i.due_epoch_day * 86400 <= ?4)"#,
        user_id,
        budget_id,
        period_start_unix,
        period_end_unix
    )
    .fetch_one(&db.pool)
    .await?;
    Ok((
        row.planned_minor,
        row.currency_code,
        row.minor_unit_exponent.map(|value| value as u8),
    ))
}
