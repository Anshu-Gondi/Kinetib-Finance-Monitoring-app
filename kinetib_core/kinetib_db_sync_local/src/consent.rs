use crate::{
    validate_account_id, CloudSyncLocalDbContext, CloudSyncLocalDbError, CLOUD_SCOPE_SUPPORTED_MASK,
};

const MAX_CONSENT_HISTORY_ROWS: i64 = 128;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConsentStatus {
    Granted,
    Revoked,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConsentChange {
    Granted,
    ScopeUpdated,
    Reaffirmed,
    Revoked,
    Unchanged,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CloudSyncConsent {
    pub cloud_user_id: i64,
    pub device_id: uuid::Uuid,
    pub status: ConsentStatus,
    pub policy_version: String,
    pub data_scope_mask: u64,
    pub granted_at_unix: i64,
    pub revoked_at_unix: Option<i64>,
    pub updated_at_unix: i64,
}

/// Bounded, user-visible local consent audit record. It deliberately contains
/// no financial payload, account credential, access token or provider subject.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConsentAuditEvent {
    pub event_id: i64,
    pub event_kind: String,
    pub policy_version: String,
    pub data_scope_mask: u64,
    pub recorded_at_unix: i64,
}

/// Audit record for the user's separate authorization to release previously
/// paused uploads. It contains counts and policy scope, never financial data.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueueAuthorizationEvent {
    pub event_id: i64,
    pub policy_version: String,
    pub data_scope_mask: u64,
    pub released_operation_count: i64,
    pub authorized_at_unix: i64,
}

impl CloudSyncLocalDbContext {
    /// Records an affirmative user action. The UI must show the exact policy
    /// version and selected data scopes before invoking this method. Missing
    /// consent is always treated as disabled; opening the database does not
    /// grant consent. The supported scope bits are defined by this crate.
    pub async fn grant_cloud_sync_consent(
        &self,
        cloud_user_id: i64,
        policy_version: &str,
        data_scope_mask: u64,
        now_unix: i64,
    ) -> Result<ConsentChange, CloudSyncLocalDbError> {
        validate_account_id(cloud_user_id)?;
        if policy_version.is_empty()
            || policy_version.len() > 64
            || policy_version.bytes().any(|byte| byte.is_ascii_control())
            || data_scope_mask == 0
            || data_scope_mask & !CLOUD_SCOPE_SUPPORTED_MASK != 0
            || now_unix < 0
        {
            return Err(CloudSyncLocalDbError::InvalidConsent);
        }

        let device_id = self.device_id.to_string();
        let scope_i64 =
            i64::try_from(data_scope_mask).map_err(|_| CloudSyncLocalDbError::NumericOverflow)?;
        let mut transaction = self
            .pool
            .begin()
            .await
            .map_err(CloudSyncLocalDbError::Database)?;
        let previous = sqlx::query!(
            "SELECT consent_status, policy_version, data_scope_mask, updated_at_unix \
             FROM cloud_sync_consent WHERE cloud_user_id = ?1 AND device_id = ?2",
            cloud_user_id,
            device_id
        )
        .fetch_optional(&mut *transaction)
        .await
        .map_err(CloudSyncLocalDbError::Database)?;

        let change = match previous {
            None => ConsentChange::Granted,
            Some(row) => {
                let status: String = row.consent_status;
                let previous_policy: String = row.policy_version;
                let previous_scope: i64 = row.data_scope_mask;
                let previous_updated: i64 = row.updated_at_unix;
                if now_unix < previous_updated {
                    return Err(CloudSyncLocalDbError::InvalidConsent);
                }
                if status == "revoked" {
                    ConsentChange::Granted
                } else if previous_policy != policy_version || previous_scope != scope_i64 {
                    ConsentChange::ScopeUpdated
                } else {
                    ConsentChange::Reaffirmed
                }
            }
        };

        sqlx::query!(
            "INSERT INTO cloud_sync_consent \
             (cloud_user_id, device_id, consent_status, policy_version, data_scope_mask, \
              granted_at_unix, revoked_at_unix, updated_at_unix) \
             VALUES (?1, ?2, 'granted', ?3, ?4, ?5, NULL, ?5) \
             ON CONFLICT(cloud_user_id, device_id) DO UPDATE SET \
                consent_status = 'granted', \
                policy_version = excluded.policy_version, \
                data_scope_mask = excluded.data_scope_mask, \
                granted_at_unix = CASE \
                    WHEN cloud_sync_consent.consent_status = 'revoked' \
                    THEN excluded.granted_at_unix \
                    ELSE cloud_sync_consent.granted_at_unix END, \
                revoked_at_unix = NULL, \
                updated_at_unix = excluded.updated_at_unix",
            cloud_user_id,
            device_id,
            policy_version,
            scope_i64,
            now_unix
        )
        .execute(&mut *transaction)
        .await
        .map_err(CloudSyncLocalDbError::Database)?;

        // Consent grants never release work that was paused by a prior
        // revocation or scope reduction. That requires a separate, explicit
        // "send previously queued changes" action. A scope reduction only
        // pauses currently pending/leased operations that are now excluded.
        sqlx::query!("UPDATE cloud_sync_outbox SET \
                status = 'paused_consent', \
                lease_token = NULL, lease_until_unix = NULL, \
                last_error_code = 'consent_scope_excluded', \
                updated_at_unix = MAX(updated_at_unix, ?4) \
             WHERE cloud_user_id = ?1 AND device_id = ?2 \
               AND status IN ('pending', 'leased') \
               AND NOT ( \
                    (record_kind = 'transaction' AND (?3 & 1) != 0) \
                    OR (record_kind IN ('budget_allocation', 'budget_reminder_schedule', 'budget_threshold_rule') AND (?3 & 2) != 0) \
               )", cloud_user_id, device_id, scope_i64, now_unix)
        .execute(&mut *transaction)
        .await
        .map_err(CloudSyncLocalDbError::Database)?;

        sqlx::query!(
            "INSERT INTO cloud_sync_state \
             (cloud_user_id, device_id, created_at_unix, updated_at_unix) \
             VALUES (?1, ?2, ?3, ?3) \
             ON CONFLICT(cloud_user_id, device_id) DO NOTHING",
            cloud_user_id,
            device_id,
            now_unix
        )
        .execute(&mut *transaction)
        .await
        .map_err(CloudSyncLocalDbError::Database)?;

        transaction
            .commit()
            .await
            .map_err(CloudSyncLocalDbError::Database)?;
        Ok(change)
    }

    /// Locally disables transmission immediately and preserves queued bytes and
    /// local financial records. Remote device-session revocation is a separate
    /// authenticated kernel/server action and must also be completed by caller.
    pub async fn revoke_cloud_sync_consent(
        &self,
        cloud_user_id: i64,
        now_unix: i64,
    ) -> Result<ConsentChange, CloudSyncLocalDbError> {
        validate_account_id(cloud_user_id)?;
        if now_unix < 0 {
            return Err(CloudSyncLocalDbError::InvalidConsent);
        }
        let device_id = self.device_id.to_string();
        let mut transaction = self
            .pool
            .begin()
            .await
            .map_err(CloudSyncLocalDbError::Database)?;
        let previous = sqlx::query!(
            "SELECT consent_status, updated_at_unix \
             FROM cloud_sync_consent WHERE cloud_user_id = ?1 AND device_id = ?2",
            cloud_user_id,
            device_id
        )
        .fetch_optional(&mut *transaction)
        .await
        .map_err(CloudSyncLocalDbError::Database)?;
        let Some(row) = previous else {
            transaction
                .commit()
                .await
                .map_err(CloudSyncLocalDbError::Database)?;
            return Ok(ConsentChange::Unchanged);
        };
        let status: String = row.consent_status;
        let previous_updated: i64 = row.updated_at_unix;
        if now_unix < previous_updated {
            return Err(CloudSyncLocalDbError::InvalidConsent);
        }
        if status == "revoked" {
            transaction
                .commit()
                .await
                .map_err(CloudSyncLocalDbError::Database)?;
            return Ok(ConsentChange::Unchanged);
        }

        // The consent update trigger records the immutable audit event.
        sqlx::query!(
            "UPDATE cloud_sync_consent SET consent_status = 'revoked', \
             revoked_at_unix = ?3, updated_at_unix = ?3 \
             WHERE cloud_user_id = ?1 AND device_id = ?2 AND consent_status = 'granted'",
            cloud_user_id,
            device_id,
            now_unix
        )
        .execute(&mut *transaction)
        .await
        .map_err(CloudSyncLocalDbError::Database)?;

        sqlx::query!(
            "UPDATE cloud_sync_outbox SET status = 'paused_consent', \
             lease_token = NULL, lease_until_unix = NULL, \
             last_error_code = 'consent_revoked', updated_at_unix = MAX(updated_at_unix, ?3) \
             WHERE cloud_user_id = ?1 AND device_id = ?2 \
             AND status IN ('pending', 'leased')",
            cloud_user_id,
            device_id,
            now_unix
        )
        .execute(&mut *transaction)
        .await
        .map_err(CloudSyncLocalDbError::Database)?;

        transaction
            .commit()
            .await
            .map_err(CloudSyncLocalDbError::Database)?;
        Ok(ConsentChange::Revoked)
    }

    /// Returns how many paused operations are currently inside the granted
    /// data scope. The privacy UI should show this number before presenting a
    /// distinct affirmative "send previously queued changes" action.
    pub async fn paused_upload_count(
        &self,
        cloud_user_id: i64,
    ) -> Result<i64, CloudSyncLocalDbError> {
        validate_account_id(cloud_user_id)?;
        let device_id = self.device_id.to_string();
        let mut transaction = self
            .pool
            .begin()
            .await
            .map_err(CloudSyncLocalDbError::Database)?;
        let scope =
            crate::active_consent_scope(&mut transaction, cloud_user_id, &device_id).await?;
        let __sqlx_bind_224_3 =
            i64::try_from(scope).map_err(|_| CloudSyncLocalDbError::NumericOverflow)?;
        let count: i64 = sqlx::query_scalar!("SELECT COUNT(*) FROM cloud_sync_outbox \
             WHERE cloud_user_id = ?1 AND device_id = ?2 AND status = 'paused_consent' \
               AND ((record_kind = 'transaction' AND (?3 & 1) != 0) \
                 OR (record_kind IN ('budget_allocation', 'budget_reminder_schedule', 'budget_threshold_rule') AND (?3 & 2) != 0))", cloud_user_id, device_id, __sqlx_bind_224_3)
        .fetch_one(&mut *transaction)
        .await
        .map_err(CloudSyncLocalDbError::Database)?;
        transaction
            .commit()
            .await
            .map_err(CloudSyncLocalDbError::Database)?;
        Ok(count)
    }

    /// Releases only previously paused operations in the currently granted
    /// scope. The caller must invoke this only after a separate affirmative UI
    /// action; a consent grant alone never resumes old uploads. The action is
    /// recorded without storing payloads or financial values.
    pub async fn authorize_paused_uploads(
        &self,
        cloud_user_id: i64,
        now_unix: i64,
    ) -> Result<i64, CloudSyncLocalDbError> {
        validate_account_id(cloud_user_id)?;
        if now_unix < 0 {
            return Err(CloudSyncLocalDbError::InvalidConsent);
        }
        let device_id = self.device_id.to_string();
        let mut transaction = self
            .pool
            .begin()
            .await
            .map_err(CloudSyncLocalDbError::Database)?;
        let scope =
            crate::active_consent_scope(&mut transaction, cloud_user_id, &device_id).await?;
        let scope_i64 = i64::try_from(scope).map_err(|_| CloudSyncLocalDbError::NumericOverflow)?;
        let consent = sqlx::query!(
            "SELECT policy_version, updated_at_unix FROM cloud_sync_consent \
             WHERE cloud_user_id = ?1 AND device_id = ?2 AND consent_status = 'granted'",
            cloud_user_id,
            device_id
        )
        .fetch_one(&mut *transaction)
        .await
        .map_err(CloudSyncLocalDbError::Database)?;
        let policy_version: String = consent.policy_version;
        let consent_updated_at: i64 = consent.updated_at_unix;
        if now_unix < consent_updated_at {
            return Err(CloudSyncLocalDbError::InvalidConsent);
        }

        let released = sqlx::query!("UPDATE cloud_sync_outbox SET status = 'pending', \
                available_at_unix = MAX(available_at_unix, ?4), \
                last_error_code = NULL, updated_at_unix = MAX(updated_at_unix, ?4) \
             WHERE cloud_user_id = ?1 AND device_id = ?2 AND status = 'paused_consent' \
               AND ((record_kind = 'transaction' AND (?3 & 1) != 0) \
                 OR (record_kind IN ('budget_allocation', 'budget_reminder_schedule', 'budget_threshold_rule') AND (?3 & 2) != 0))", cloud_user_id, device_id, scope_i64, now_unix)
        .execute(&mut *transaction)
        .await
        .map_err(CloudSyncLocalDbError::Database)?
        .rows_affected();
        let released =
            i64::try_from(released).map_err(|_| CloudSyncLocalDbError::NumericOverflow)?;

        sqlx::query!(
            "INSERT INTO cloud_sync_queue_authorizations \
             (cloud_user_id, device_id, policy_version, data_scope_mask, \
              released_operation_count, authorized_at_unix) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            cloud_user_id,
            device_id,
            policy_version,
            scope_i64,
            released,
            now_unix
        )
        .execute(&mut *transaction)
        .await
        .map_err(CloudSyncLocalDbError::Database)?;

        transaction
            .commit()
            .await
            .map_err(CloudSyncLocalDbError::Database)?;
        Ok(released)
    }

    /// Returns a bounded history of the user's explicit authorization to
    /// release previously paused uploads, newest first.
    pub async fn cloud_sync_queue_authorization_history(
        &self,
        cloud_user_id: i64,
    ) -> Result<Vec<QueueAuthorizationEvent>, CloudSyncLocalDbError> {
        validate_account_id(cloud_user_id)?;
        let __sqlx_bind_295_2 = self.device_id.to_string();
        let rows = sqlx::query!(
            "SELECT event_id AS \"event_id!\", policy_version, data_scope_mask, \
             released_operation_count, authorized_at_unix \
             FROM cloud_sync_queue_authorizations \
             WHERE cloud_user_id = ?1 AND device_id = ?2 \
             ORDER BY authorized_at_unix DESC, event_id DESC LIMIT ?3",
            cloud_user_id,
            __sqlx_bind_295_2,
            MAX_CONSENT_HISTORY_ROWS
        )
        .fetch_all(&self.pool)
        .await
        .map_err(CloudSyncLocalDbError::Database)?;
        rows.into_iter()
            .map(|row| {
                let scope: i64 = row.data_scope_mask;
                Ok(QueueAuthorizationEvent {
                    event_id: row.event_id,
                    policy_version: row.policy_version,
                    data_scope_mask: u64::try_from(scope)
                        .map_err(|_| CloudSyncLocalDbError::InvalidConsent)?,
                    released_operation_count: row.released_operation_count,
                    authorized_at_unix: row.authorized_at_unix,
                })
            })
            .collect()
    }

    pub async fn cloud_sync_consent(
        &self,
        cloud_user_id: i64,
    ) -> Result<Option<CloudSyncConsent>, CloudSyncLocalDbError> {
        validate_account_id(cloud_user_id)?;
        let __sqlx_bind_322_2 = self.device_id.to_string();
        let row = sqlx::query!(
            "SELECT cloud_user_id, device_id, consent_status, policy_version, \
             data_scope_mask, granted_at_unix, revoked_at_unix, updated_at_unix \
             FROM cloud_sync_consent WHERE cloud_user_id = ?1 AND device_id = ?2",
            cloud_user_id,
            __sqlx_bind_322_2
        )
        .fetch_optional(&self.pool)
        .await
        .map_err(CloudSyncLocalDbError::Database)?;
        row.map(|row| {
            let status: String = row.consent_status;
            let device: String = row.device_id;
            let scope: i64 = row.data_scope_mask;
            Ok(CloudSyncConsent {
                cloud_user_id: row.cloud_user_id,
                device_id: uuid::Uuid::parse_str(&device)
                    .map_err(|_| CloudSyncLocalDbError::InvalidDeviceIdentity)?,
                status: match status.as_str() {
                    "granted" => ConsentStatus::Granted,
                    "revoked" => ConsentStatus::Revoked,
                    _ => return Err(CloudSyncLocalDbError::InvalidConsent),
                },
                policy_version: row.policy_version,
                data_scope_mask: u64::try_from(scope)
                    .map_err(|_| CloudSyncLocalDbError::InvalidConsent)?,
                granted_at_unix: row.granted_at_unix,
                revoked_at_unix: row.revoked_at_unix,
                updated_at_unix: row.updated_at_unix,
            })
        })
        .transpose()
    }

    /// Returns the most recent bounded set of consent events in chronological
    /// order for a transparent settings/privacy screen.
    pub async fn cloud_sync_consent_history(
        &self,
        cloud_user_id: i64,
    ) -> Result<Vec<ConsentAuditEvent>, CloudSyncLocalDbError> {
        validate_account_id(cloud_user_id)?;
        let __sqlx_bind_356_2 = self.device_id.to_string();
        let rows = sqlx::query!("SELECT event_id AS \"event_id!\", event_kind, policy_version, data_scope_mask, recorded_at_unix \
             FROM ( \
                SELECT event_id, event_kind, policy_version, data_scope_mask, recorded_at_unix \
                FROM cloud_sync_consent_events WHERE cloud_user_id = ?1 AND device_id = ?2 \
                ORDER BY recorded_at_unix DESC, event_id DESC LIMIT ?3 \
             ) ORDER BY recorded_at_unix ASC, event_id ASC", cloud_user_id, __sqlx_bind_356_2, MAX_CONSENT_HISTORY_ROWS)
        .fetch_all(&self.pool)
        .await
        .map_err(CloudSyncLocalDbError::Database)?;
        rows.into_iter()
            .map(|row| {
                let scope: i64 = row.data_scope_mask;
                Ok(ConsentAuditEvent {
                    event_id: row.event_id,
                    event_kind: row.event_kind,
                    policy_version: row.policy_version,
                    data_scope_mask: u64::try_from(scope)
                        .map_err(|_| CloudSyncLocalDbError::InvalidConsent)?,
                    recorded_at_unix: row.recorded_at_unix,
                })
            })
            .collect()
    }

    pub async fn has_active_cloud_sync_consent(
        &self,
        cloud_user_id: i64,
    ) -> Result<bool, CloudSyncLocalDbError> {
        validate_account_id(cloud_user_id)?;
        let __sqlx_bind_384_2 = self.device_id.to_string();
        let active: i64 = sqlx::query_scalar!(
            "SELECT EXISTS(SELECT 1 FROM cloud_sync_consent \
             WHERE cloud_user_id = ?1 AND device_id = ?2 AND consent_status = 'granted')",
            cloud_user_id,
            __sqlx_bind_384_2
        )
        .fetch_one(&self.pool)
        .await
        .map_err(CloudSyncLocalDbError::Database)?;
        Ok(active == 1)
    }
}
