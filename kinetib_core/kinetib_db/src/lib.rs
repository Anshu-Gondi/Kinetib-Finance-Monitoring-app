pub mod budgets;
pub mod chat_service;
pub mod cloud_auth;
pub mod emi;
pub mod feedback;
pub mod models;
pub mod sync;
pub mod transactions;

use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use sqlx::PgPool;
use std::env;
use std::str::FromStr;

#[derive(Clone)]
pub struct DbContext {
    pub pool: PgPool,
}

impl DbContext {
    pub async fn init() -> Result<Self, Box<dyn std::error::Error>> {
        // Load the .env file if it exists (fails silently if file is missing in prod)
        let _ = dotenvy::dotenv();

        // Safely extract the connection string
        let database_url = env::var("DATABASE_URL")
            .map_err(|_| "DATABASE_URL environment variable is not set in your .env file")?;

        // Parse connection options and strictly disable cached prepared statements
        // to make it 100% compatible with Supabase's transaction pooler.
        let connection_options =
            PgConnectOptions::from_str(&database_url)?.statement_cache_capacity(0);

        // Tailor the connection pool boundaries specifically for your N4020 CPU profile
        let pool = PgPoolOptions::new()
            .max_connections(5) // Low limit prevents context-switching thrashing on 2 cores
            .min_connections(1) // Avoids keeping idle memory allocated
            .connect_with(connection_options)
            .await?;

        Ok(Self { pool })
    }
}

/// Verifies the deployed CloudSync schema without executing DDL.
///
/// This checks required relations and columns through PostgreSQL catalogs.
/// It intentionally does not read or modify SQLx migration history.
pub async fn verify_cloud_schema(pool: &PgPool) -> Result<bool, sqlx::Error> {
    let ready = sqlx::query_scalar!(
        r#"
        WITH required_relations(table_name) AS (
            VALUES
                ('users'::text),
                ('transactions'),
                ('budget_allocations'),
                ('budget_reminder_schedules'),
                ('budget_threshold_rules'),
                ('budget_threshold_state'),
                ('budget_notification_events'),
                ('chat_sessions'),
                ('chat_messages'),
                ('feedback_submissions'),
                ('user_identities'),
                ('cloud_devices'),
                ('cloud_sessions'),
                ('cloud_session_refresh_tokens'),
                ('cloud_sync_account_state'),
                ('cloud_sync_operation_results'),
                ('cloud_sync_changes'),
                ('cloud_sync_device_cursors'),
                ('emi_accounts'),
                ('emi_rate_resets'),
                ('emi_rate_history'),
                ('emi_installments'),
                ('emi_schedule_revisions'),
                ('emi_payment_sources'),
                ('emi_payment_allocations'),
                ('emi_payment_allocation_reversals'),
                ('emi_principal_adjustments'),
                ('emi_budget_commitments')
        ),
        required_columns(table_name, column_name) AS (
            VALUES
                ('users', 'id'),

                ('transactions', 'user_id'),
                ('transactions', 'sync_id'),
                ('transactions', 'revision'),
                ('transactions', 'name'),
                ('transactions', 'price'),
                ('transactions', 'datetime'),
                ('transactions', 'is_recurring'),
                ('transactions', 'recurring_frequency'),
                ('transactions', 'last_generated_at'),
                ('transactions', 'tenure_months'),
                ('transactions', 'schedule_anchor_at'),
                ('transactions', 'next_run_at'),
                ('transactions', 'ends_at'),
                ('transactions', 'template_id'),
                ('transactions', 'scheduled_for'),

                ('budget_allocations', 'id'),
                ('budget_allocations', 'user_id'),
                ('budget_allocations', 'amount_minor_units'),
                ('budget_allocations', 'period_start_unix'),
                ('budget_allocations', 'revision'),

                ('budget_reminder_schedules', 'id'),
                ('budget_reminder_schedules', 'user_id'),
                ('budget_reminder_schedules', 'budget_id'),
                ('budget_reminder_schedules', 'next_run_at_unix'),
                ('budget_reminder_schedules', 'is_enabled'),

                ('budget_threshold_rules', 'id'),
                ('budget_threshold_rules', 'user_id'),
                ('budget_threshold_rules', 'budget_id'),
                ('budget_threshold_rules', 'threshold_percent'),

                ('budget_threshold_state', 'threshold_rule_id'),
                ('budget_threshold_state', 'budget_period_start_unix'),

                ('budget_notification_events', 'id'),
                ('budget_notification_events', 'user_id'),
                ('budget_notification_events', 'idempotency_key'),
                ('budget_notification_events', 'delivery_state'),

                ('chat_sessions', 'user_id'),
                ('chat_sessions', 'session_id'),

                ('chat_messages', 'id'),
                ('chat_messages', 'user_id'),
                ('chat_messages', 'session_id'),
                ('chat_messages', 'role'),
                ('chat_messages', 'content'),

                ('feedback_submissions', 'id'),
                ('feedback_submissions', 'user_id'),
                ('feedback_submissions', 'submission_id'),
                ('feedback_submissions', 'request_hash'),
                ('feedback_submissions', 'status'),

                ('user_identities', 'id'),
                ('user_identities', 'user_id'),
                ('user_identities', 'provider_subject'),

                ('cloud_devices', 'user_id'),
                ('cloud_devices', 'device_id'),
                ('cloud_devices', 'revoked_at_unix'),

                ('cloud_sessions', 'session_id'),
                ('cloud_sessions', 'user_id'),
                ('cloud_sessions', 'device_id'),
                ('cloud_sessions', 'access_token_hash'),
                ('cloud_sessions', 'revoked_at_unix'),

                ('cloud_session_refresh_tokens', 'token_hash'),
                ('cloud_session_refresh_tokens', 'session_id'),
                ('cloud_session_refresh_tokens', 'generation'),

                ('cloud_sync_account_state', 'user_id'),
                ('cloud_sync_account_state', 'last_committed_cursor'),
                ('cloud_sync_account_state', 'created_at_unix'),
                ('cloud_sync_account_state', 'updated_at_unix'),
                ('cloud_sync_operation_results', 'user_id'),
                ('cloud_sync_operation_results', 'operation_id'),
                ('cloud_sync_operation_results', 'request_fingerprint'),
                ('cloud_sync_operation_results', 'outcome_json'),
                ('cloud_sync_operation_results', 'created_at_unix'),
                ('cloud_sync_changes', 'user_id'),
                ('cloud_sync_changes', 'cursor'),
                ('cloud_sync_changes', 'record_kind'),
                ('cloud_sync_changes', 'record_id'),
                ('cloud_sync_changes', 'revision'),
                ('cloud_sync_changes', 'changed_at_unix'),
                ('cloud_sync_changes', 'origin_device_id'),
                ('cloud_sync_changes', 'content_kind'),
                ('cloud_sync_changes', 'payload'),
                ('cloud_sync_device_cursors', 'user_id'),
                ('cloud_sync_device_cursors', 'device_id'),
                ('cloud_sync_device_cursors', 'bootstrap_complete'),

                ('emi_accounts', 'id'),
                ('emi_accounts', 'user_id'),
                ('emi_accounts', 'sync_id'),
                ('emi_accounts', 'create_request_hash'),
                ('emi_accounts', 'revision'),
                ('emi_accounts', 'schedule_revision'),
                ('emi_accounts', 'loan_kind'),
                ('emi_accounts', 'currency_code'),
                ('emi_accounts', 'minor_unit_exponent'),
                ('emi_accounts', 'principal_minor'),
                ('emi_accounts', 'annual_rate_bps'),
                ('emi_accounts', 'apr_bps'),
                ('emi_accounts', 'rate_behavior'),
                ('emi_accounts', 'benchmark'),
                ('emi_accounts', 'interest_method'),
                ('emi_accounts', 'compounds_per_year'),
                ('emi_accounts', 'tenure_months'),
                ('emi_accounts', 'upfront_fee_minor'),
                ('emi_accounts', 'monthly_fee_minor'),
                ('emi_accounts', 'first_due_epoch_day'),
                ('emi_accounts', 'is_active'),
                ('emi_accounts', 'created_at_unix'),
                ('emi_accounts', 'updated_at_unix'),

                ('emi_rate_resets', 'user_id'),
                ('emi_rate_resets', 'account_id'),
                ('emi_rate_resets', 'effective_installment'),
                ('emi_rate_resets', 'annual_rate_bps'),
                ('emi_rate_resets', 'updated_at_unix'),

                ('emi_rate_history', 'event_id'),
                ('emi_rate_history', 'user_id'),
                ('emi_rate_history', 'account_id'),
                ('emi_rate_history', 'effective_installment'),
                ('emi_rate_history', 'annual_rate_bps'),
                ('emi_rate_history', 'event_kind'),
                ('emi_rate_history', 'recorded_at_unix'),

                ('emi_installments', 'id'),
                ('emi_installments', 'user_id'),
                ('emi_installments', 'account_id'),
                ('emi_installments', 'sync_id'),
                ('emi_installments', 'revision'),
                ('emi_installments', 'schedule_revision'),
                ('emi_installments', 'installment_number'),
                ('emi_installments', 'due_epoch_day'),
                ('emi_installments', 'annual_rate_bps'),
                ('emi_installments', 'principal_due_minor'),
                ('emi_installments', 'interest_due_minor'),
                ('emi_installments', 'fees_due_minor'),
                ('emi_installments', 'total_due_minor'),
                ('emi_installments', 'remaining_principal_minor'),
                ('emi_installments', 'is_active'),
                ('emi_installments', 'created_at_unix'),
                ('emi_installments', 'updated_at_unix'),

                ('emi_schedule_revisions', 'revision_id'),
                ('emi_schedule_revisions', 'user_id'),
                ('emi_schedule_revisions', 'account_id'),
                ('emi_schedule_revisions', 'schedule_revision'),
                ('emi_schedule_revisions', 'request_id'),
                ('emi_schedule_revisions', 'change_kind'),
                ('emi_schedule_revisions', 'effective_installment'),
                ('emi_schedule_revisions', 'principal_basis_minor'),
                ('emi_schedule_revisions', 'tenure_months'),
                ('emi_schedule_revisions', 'first_due_epoch_day'),
                ('emi_schedule_revisions', 'recorded_at_unix'),

                ('emi_payment_sources', 'user_id'),
                ('emi_payment_sources', 'transaction_sync_id'),
                ('emi_payment_sources', 'currency_code'),
                ('emi_payment_sources', 'minor_unit_exponent'),
                ('emi_payment_sources', 'source_amount_minor'),
                ('emi_payment_sources', 'confirmed_at_unix'),

                ('emi_payment_allocations', 'allocation_id'),
                ('emi_payment_allocations', 'user_id'),
                ('emi_payment_allocations', 'account_id'),
                ('emi_payment_allocations', 'installment_id'),
                ('emi_payment_allocations', 'transaction_sync_id'),
                ('emi_payment_allocations', 'allocation_kind'),
                ('emi_payment_allocations', 'effective_installment'),
                ('emi_payment_allocations', 'amount_minor'),
                ('emi_payment_allocations', 'principal_paid_minor'),
                ('emi_payment_allocations', 'interest_paid_minor'),
                ('emi_payment_allocations', 'fees_paid_minor'),
                ('emi_payment_allocations', 'created_at_unix'),

                ('emi_payment_allocation_reversals', 'reversal_id'),
                ('emi_payment_allocation_reversals', 'user_id'),
                ('emi_payment_allocation_reversals', 'allocation_id'),
                ('emi_payment_allocation_reversals', 'amount_minor'),
                ('emi_payment_allocation_reversals', 'principal_reversed_minor'),
                ('emi_payment_allocation_reversals', 'interest_reversed_minor'),
                ('emi_payment_allocation_reversals', 'fees_reversed_minor'),
                ('emi_payment_allocation_reversals', 'reason'),
                ('emi_payment_allocation_reversals', 'created_at_unix'),

                ('emi_principal_adjustments', 'adjustment_id'),
                ('emi_principal_adjustments', 'user_id'),
                ('emi_principal_adjustments', 'account_id'),
                ('emi_principal_adjustments', 'allocation_id'),
                ('emi_principal_adjustments', 'amount_minor'),
                ('emi_principal_adjustments', 'effective_installment'),
                ('emi_principal_adjustments', 'created_at_unix'),

                ('emi_budget_commitments', 'user_id'),
                ('emi_budget_commitments', 'account_id'),
                ('emi_budget_commitments', 'installment_id'),
                ('emi_budget_commitments', 'budget_id'),
                ('emi_budget_commitments', 'currency_code'),
                ('emi_budget_commitments', 'minor_unit_exponent'),
                ('emi_budget_commitments', 'amount_minor'),
                ('emi_budget_commitments', 'revision'),
                ('emi_budget_commitments', 'is_active'),
                ('emi_budget_commitments', 'updated_at_unix')
        )
        SELECT
            NOT EXISTS (
                SELECT 1
                FROM required_relations AS required
                WHERE NOT EXISTS (
                    SELECT 1
                    FROM pg_catalog.pg_class AS rel
                    JOIN pg_catalog.pg_namespace AS nsp
                      ON nsp.oid = rel.relnamespace
                    WHERE nsp.nspname = 'public'
                      AND rel.relname = required.table_name
                      AND rel.relkind IN ('r', 'p')
                )
            )
            AND NOT EXISTS (
                SELECT 1
                FROM required_columns AS required
                WHERE NOT EXISTS (
                    SELECT 1
                    FROM pg_catalog.pg_class AS rel
                    JOIN pg_catalog.pg_namespace AS nsp
                      ON nsp.oid = rel.relnamespace
                    JOIN pg_catalog.pg_attribute AS attr
                      ON attr.attrelid = rel.oid
                    WHERE nsp.nspname = 'public'
                      AND rel.relname = required.table_name
                      AND attr.attname = required.column_name
                      AND attr.attnum > 0
                      AND NOT attr.attisdropped
                )
            ) AS "ready!"
        "#,
    )
    .fetch_one(pool)
    .await?;

    Ok(ready)
}

/// Starts a PostgreSQL transaction bound to one authenticated Kinetib user.
///
/// The transaction-local identity is consumed by PostgreSQL RLS policies.
/// It is automatically cleared when the transaction commits or rolls back.
///
/// This is defense in depth, not a replacement for application authentication
/// or mandatory owner predicates in repository queries.
pub async fn begin_user_transaction(
    pool: &PgPool,
    user_id: i64,
) -> Result<sqlx::Transaction<'_, sqlx::Postgres>, sqlx::Error> {
    if user_id <= 0 {
        return Err(sqlx::Error::Protocol(
            "authenticated user ID must be positive".to_owned(),
        ));
    }

    let mut transaction = pool.begin().await?;

    let user_id = user_id.to_string();
    sqlx::query_scalar!("SELECT set_config('kinetib.user_id', $1, TRUE)", user_id)
        .fetch_one(&mut *transaction)
        .await?;

    Ok(transaction)
}
