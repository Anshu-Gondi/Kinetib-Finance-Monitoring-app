//! Persistent cloud identities, devices and rotating device sessions.
//!
//! Only token SHA-256 hashes are stored. All write methods are transactional;
//! callers must use the trusted backend database role and never expose its
//! credentials to native/browser clients.

use sha2::{Digest, Sha256};
use sqlx::PgPool;
use thiserror::Error;
use uuid::Uuid;

#[derive(Debug, Error)]
pub enum CloudAuthRepositoryError {
    #[error("cloud authentication database operation failed")]
    Database(#[source] sqlx::Error),
    #[error("cloud account or identity already exists")]
    Conflict,
    #[error("cloud device has been revoked")]
    DeviceRevoked,
    #[error("cloud session or token is invalid or expired")]
    InvalidSession,
    #[error("refresh-token reuse detected; session was revoked")]
    RefreshTokenReuse,
    #[error("cloud authentication input is invalid")]
    InvalidInput,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PersistedCloudSession {
    pub user_id: i64,
    pub device_id: Uuid,
    pub provider: String,
    pub access_expires_at_unix: i64,
    pub refresh_expires_at_unix: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DeviceRevocation {
    pub revoked: bool,
    pub sessions_revoked: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PersistedCloudDevice {
    pub device_id: Uuid,
    pub device_class: String,
    pub display_name: String,
    pub created_at_unix: i64,
    pub last_seen_at_unix: i64,
}

fn token_hash(token: &str) -> Result<[u8; 32], CloudAuthRepositoryError> {
    if token.len() != 64 || !token.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(CloudAuthRepositoryError::InvalidSession);
    }
    let digest = Sha256::digest(token.as_bytes());
    let mut hash = [0_u8; 32];
    hash.copy_from_slice(&digest);
    Ok(hash)
}

fn unique_violation(error: &sqlx::Error) -> bool {
    matches!(error, sqlx::Error::Database(db) if db.code().as_deref() == Some("23505"))
}

pub async fn register_cloud_device(
    pool: &PgPool,
    user_id: i64,
    device_id: Uuid,
    device_class: &str,
    display_name: &str,
    now_unix: i64,
) -> Result<PersistedCloudDevice, CloudAuthRepositoryError> {
    register_cloud_device_inner(
        pool,
        user_id,
        device_id,
        device_class,
        display_name,
        now_unix,
        false,
    )
    .await
}

/// Re-enable a previously revoked installation only after the caller has
/// completed fresh account authentication (password or verified Google OIDC).
/// A stale access/refresh token cannot reach this function.
pub async fn reestablish_cloud_device_after_fresh_auth(
    pool: &PgPool,
    user_id: i64,
    device_id: Uuid,
    now_unix: i64,
) -> Result<PersistedCloudDevice, CloudAuthRepositoryError> {
    register_cloud_device_inner(
        pool,
        user_id,
        device_id,
        "unknown",
        "Kinetib device",
        now_unix,
        true,
    )
    .await
}

async fn register_cloud_device_inner(
    pool: &PgPool,
    user_id: i64,
    device_id: Uuid,
    device_class: &str,
    display_name: &str,
    now_unix: i64,
    allow_reactivation: bool,
) -> Result<PersistedCloudDevice, CloudAuthRepositoryError> {
    if user_id <= 0
        || device_id.is_nil()
        || now_unix < 0
        || !matches!(
            device_class,
            "desktop"
                | "laptop"
                | "tablet"
                | "phone"
                | "watch"
                | "embedded"
                | "browser"
                | "unknown"
        )
        || display_name.trim().is_empty()
        || display_name.trim().len() > 128
        || display_name.chars().any(char::is_control)
    {
        return Err(CloudAuthRepositoryError::InvalidInput);
    }
    let result = sqlx::query!(
        r#"
        INSERT INTO cloud_devices (
            user_id, device_id, device_class, display_name,
            created_at_unix, last_seen_at_unix
        ) VALUES ($1, $2, $3, $4, $5, $5)
        ON CONFLICT (user_id, device_id) DO UPDATE
        SET device_class = CASE WHEN $6 THEN cloud_devices.device_class ELSE EXCLUDED.device_class END,
            display_name = CASE WHEN $6 THEN cloud_devices.display_name ELSE EXCLUDED.display_name END,
            last_seen_at_unix = GREATEST(cloud_devices.last_seen_at_unix, EXCLUDED.last_seen_at_unix),
            revoked_at_unix = CASE WHEN $6 THEN NULL ELSE cloud_devices.revoked_at_unix END
        WHERE cloud_devices.revoked_at_unix IS NULL OR $6
        RETURNING device_id, device_class, display_name, created_at_unix, last_seen_at_unix
        "#,
        user_id,
        device_id,
        device_class,
        display_name.trim(),
        now_unix,
        allow_reactivation,
    )
    .fetch_optional(pool)
    .await
    .map_err(CloudAuthRepositoryError::Database)?;

    result
        .map(|row| PersistedCloudDevice {
            device_id: row.device_id,
            device_class: row.device_class,
            display_name: row.display_name,
            created_at_unix: row.created_at_unix,
            last_seen_at_unix: row.last_seen_at_unix,
        })
        .ok_or(CloudAuthRepositoryError::DeviceRevoked)
}

pub async fn create_cloud_session(
    pool: &PgPool,
    user_id: i64,
    device_id: Uuid,
    provider: &str,
    access_token: &str,
    refresh_token: &str,
    access_expires_at_unix: i64,
    refresh_expires_at_unix: i64,
    now_unix: i64,
) -> Result<PersistedCloudSession, CloudAuthRepositoryError> {
    if user_id <= 0
        || device_id.is_nil()
        || !matches!(provider, "local" | "google")
        || access_expires_at_unix <= now_unix
        || refresh_expires_at_unix <= access_expires_at_unix
        || now_unix < 0
        || access_token == refresh_token
    {
        return Err(CloudAuthRepositoryError::InvalidInput);
    }
    let access_hash = token_hash(access_token)?;
    let refresh_hash = token_hash(refresh_token)?;
    let session_id = Uuid::new_v4();

    let mut tx = pool
        .begin()
        .await
        .map_err(CloudAuthRepositoryError::Database)?;
    let device = sqlx::query!(
        r#"
        INSERT INTO cloud_devices (
            user_id, device_id, device_class, display_name,
            created_at_unix, last_seen_at_unix
        ) VALUES ($1, $2, 'unknown', 'Kinetib device', $3, $3)
        ON CONFLICT (user_id, device_id) DO UPDATE
        SET last_seen_at_unix = GREATEST(cloud_devices.last_seen_at_unix, EXCLUDED.last_seen_at_unix)
        WHERE cloud_devices.revoked_at_unix IS NULL
        RETURNING device_id
        "#,
        user_id,
        device_id,
        now_unix,
    )
    .fetch_optional(&mut *tx)
    .await
    .map_err(CloudAuthRepositoryError::Database)?;
    if device.is_none() {
        return Err(CloudAuthRepositoryError::DeviceRevoked);
    }

    // One active session per kernel installation. A sign-in replaces older
    // sessions for this same device but never affects other devices belonging
    // to the account. The partial unique index also closes concurrent-login races.
    sqlx::query!(
        "UPDATE cloud_sessions SET revoked_at_unix = COALESCE(revoked_at_unix, GREATEST(created_at_unix, $3)) WHERE user_id = $1 AND device_id = $2 AND revoked_at_unix IS NULL",
        user_id,
        device_id,
        now_unix,
    )
    .execute(&mut *tx)
    .await
    .map_err(CloudAuthRepositoryError::Database)?;

    sqlx::query!(
        r#"
        INSERT INTO cloud_sessions (
            session_id, user_id, device_id, provider, access_token_hash,
            access_expires_at_unix, refresh_expires_at_unix,
            created_at_unix, last_rotated_at_unix
        ) VALUES ($1, $2, $3, $4::auth_provider_enum, $5, $6, $7, $8, $8)
        "#,
        session_id,
        user_id,
        device_id,
        provider as _,
        &access_hash[..],
        access_expires_at_unix,
        refresh_expires_at_unix,
        now_unix,
    )
    .execute(&mut *tx)
    .await
    .map_err(|error| {
        if unique_violation(&error) {
            CloudAuthRepositoryError::Conflict
        } else {
            CloudAuthRepositoryError::Database(error)
        }
    })?;

    sqlx::query!(
        r#"
        INSERT INTO cloud_session_refresh_tokens (
            token_hash, session_id, generation, issued_at_unix, expires_at_unix
        ) VALUES ($1, $2, 0, $3, $4)
        "#,
        &refresh_hash[..],
        session_id,
        now_unix,
        refresh_expires_at_unix,
    )
    .execute(&mut *tx)
    .await
    .map_err(CloudAuthRepositoryError::Database)?;

    tx.commit()
        .await
        .map_err(CloudAuthRepositoryError::Database)?;
    Ok(PersistedCloudSession {
        user_id,
        device_id,
        provider: provider.to_owned(),
        access_expires_at_unix,
        refresh_expires_at_unix,
    })
}

pub async fn authenticate_access_token(
    pool: &PgPool,
    access_token: &str,
    now_unix: i64,
) -> Result<Option<PersistedCloudSession>, CloudAuthRepositoryError> {
    if now_unix < 0 {
        return Err(CloudAuthRepositoryError::InvalidInput);
    }
    let access_hash = token_hash(access_token)?;
    let row = sqlx::query!(
        r#"
        SELECT s.user_id, s.device_id, s.provider::text AS "provider!",
               s.access_expires_at_unix, s.refresh_expires_at_unix
        FROM cloud_sessions AS s
        INNER JOIN cloud_devices AS d
            ON d.user_id = s.user_id AND d.device_id = s.device_id
        WHERE s.access_token_hash = $1
          AND s.revoked_at_unix IS NULL
          AND d.revoked_at_unix IS NULL
          AND s.access_expires_at_unix > $2
          AND s.refresh_expires_at_unix > $2
        "#,
        &access_hash[..],
        now_unix,
    )
    .fetch_optional(pool)
    .await
    .map_err(CloudAuthRepositoryError::Database)?;

    Ok(row.map(|row| PersistedCloudSession {
        user_id: row.user_id,
        device_id: row.device_id,
        provider: row.provider,
        access_expires_at_unix: row.access_expires_at_unix,
        refresh_expires_at_unix: row.refresh_expires_at_unix,
    }))
}

/// Atomically consumes the presented refresh token, rotates both bearer
/// secrets, and records the replacement token hash. Reuse of any consumed
/// generation revokes the session and is reported distinctly.
pub async fn rotate_refresh_token(
    pool: &PgPool,
    old_refresh_token: &str,
    new_access_token: &str,
    new_refresh_token: &str,
    new_access_expires_at_unix: i64,
    expected_device_id: Uuid,
    now_unix: i64,
) -> Result<PersistedCloudSession, CloudAuthRepositoryError> {
    if expected_device_id.is_nil()
        || now_unix < 0
        || new_access_expires_at_unix <= now_unix
        || old_refresh_token == new_access_token
        || old_refresh_token == new_refresh_token
        || new_access_token == new_refresh_token
    {
        return Err(CloudAuthRepositoryError::InvalidInput);
    }
    let old_hash = token_hash(old_refresh_token)?;
    let access_hash = token_hash(new_access_token)?;
    let new_refresh_hash = token_hash(new_refresh_token)?;
    let mut tx = pool
        .begin()
        .await
        .map_err(CloudAuthRepositoryError::Database)?;

    let row = sqlx::query!(
        r#"
        SELECT t.session_id, t.generation, t.used_at_unix, t.expires_at_unix,
               s.user_id, s.device_id, s.provider::text AS "provider!",
               s.refresh_expires_at_unix, s.revoked_at_unix,
               s.last_rotated_at_unix,
               d.revoked_at_unix AS device_revoked_at_unix
        FROM cloud_session_refresh_tokens AS t
        INNER JOIN cloud_sessions AS s ON s.session_id = t.session_id
        INNER JOIN cloud_devices AS d
            ON d.user_id = s.user_id AND d.device_id = s.device_id
        WHERE t.token_hash = $1
        FOR UPDATE OF t, s, d
        "#,
        &old_hash[..],
    )
    .fetch_optional(&mut *tx)
    .await
    .map_err(CloudAuthRepositoryError::Database)?
    .ok_or(CloudAuthRepositoryError::InvalidSession)?;

    // Check installation binding before consuming the refresh token. A token
    // copied to a different device must not rotate or invalidate the owner's
    // legitimate session.
    if row.device_id != expected_device_id {
        tx.rollback()
            .await
            .map_err(CloudAuthRepositoryError::Database)?;
        return Err(CloudAuthRepositoryError::InvalidSession);
    }

    if row.used_at_unix.is_some() {
        sqlx::query!(
            "UPDATE cloud_sessions SET revoked_at_unix = COALESCE(revoked_at_unix, GREATEST(created_at_unix, $2)) WHERE session_id = $1",
            row.session_id,
            now_unix,
        )
        .execute(&mut *tx)
        .await
        .map_err(CloudAuthRepositoryError::Database)?;
        tx.commit()
            .await
            .map_err(CloudAuthRepositoryError::Database)?;
        return Err(CloudAuthRepositoryError::RefreshTokenReuse);
    }

    // The session's rotation timestamp equals the issue time of its current
    // refresh token. Reject a backwards server-clock jump before consuming
    // the token so the refresh-history CHECK constraints remain true.
    if now_unix < row.last_rotated_at_unix {
        tx.rollback()
            .await
            .map_err(CloudAuthRepositoryError::Database)?;
        return Err(CloudAuthRepositoryError::InvalidSession);
    }

    if row.revoked_at_unix.is_some()
        || row.device_revoked_at_unix.is_some()
        || row.expires_at_unix <= now_unix
        || row.refresh_expires_at_unix <= now_unix
        || new_access_expires_at_unix <= now_unix
        || new_access_expires_at_unix >= row.refresh_expires_at_unix
    {
        tx.rollback()
            .await
            .map_err(CloudAuthRepositoryError::Database)?;
        return Err(CloudAuthRepositoryError::InvalidSession);
    }

    sqlx::query!(
        "UPDATE cloud_session_refresh_tokens SET used_at_unix = $2 WHERE token_hash = $1 AND used_at_unix IS NULL",
        &old_hash[..],
        now_unix,
    )
    .execute(&mut *tx)
    .await
    .map_err(CloudAuthRepositoryError::Database)?;

    sqlx::query!(
        r#"
        UPDATE cloud_sessions
        SET access_token_hash = $2,
            access_expires_at_unix = $3,
            last_rotated_at_unix = $4
        WHERE session_id = $1 AND revoked_at_unix IS NULL
        "#,
        row.session_id,
        &access_hash[..],
        new_access_expires_at_unix,
        now_unix,
    )
    .execute(&mut *tx)
    .await
    .map_err(CloudAuthRepositoryError::Database)?;

    let next_generation = row
        .generation
        .checked_add(1)
        .ok_or(CloudAuthRepositoryError::InvalidInput)?;
    sqlx::query!(
        r#"
        INSERT INTO cloud_session_refresh_tokens (
            token_hash, session_id, generation, issued_at_unix, expires_at_unix
        ) VALUES ($1, $2, $3, $4, $5)
        "#,
        &new_refresh_hash[..],
        row.session_id,
        next_generation,
        now_unix,
        row.refresh_expires_at_unix,
    )
    .execute(&mut *tx)
    .await
    .map_err(|error| {
        if unique_violation(&error) {
            CloudAuthRepositoryError::Conflict
        } else {
            CloudAuthRepositoryError::Database(error)
        }
    })?;

    tx.commit()
        .await
        .map_err(CloudAuthRepositoryError::Database)?;
    Ok(PersistedCloudSession {
        user_id: row.user_id,
        device_id: row.device_id,
        provider: row.provider,
        access_expires_at_unix: new_access_expires_at_unix,
        refresh_expires_at_unix: row.refresh_expires_at_unix,
    })
}

pub async fn revoke_access_token(
    pool: &PgPool,
    access_token: &str,
    now_unix: i64,
) -> Result<bool, CloudAuthRepositoryError> {
    if now_unix < 0 {
        return Err(CloudAuthRepositoryError::InvalidInput);
    }
    let access_hash = token_hash(access_token)?;
    let result = sqlx::query!(
        "UPDATE cloud_sessions SET revoked_at_unix = COALESCE(revoked_at_unix, GREATEST(created_at_unix, $2)) WHERE access_token_hash = $1 AND revoked_at_unix IS NULL",
        &access_hash[..],
        now_unix,
    )
    .execute(pool)
    .await
    .map_err(CloudAuthRepositoryError::Database)?;
    Ok(result.rows_affected() > 0)
}

pub async fn revoke_device(
    pool: &PgPool,
    user_id: i64,
    device_id: Uuid,
    now_unix: i64,
) -> Result<DeviceRevocation, CloudAuthRepositoryError> {
    if user_id <= 0 || device_id.is_nil() || now_unix < 0 {
        return Err(CloudAuthRepositoryError::InvalidInput);
    }
    let mut tx = pool
        .begin()
        .await
        .map_err(CloudAuthRepositoryError::Database)?;
    let device = sqlx::query!(
        "UPDATE cloud_devices SET revoked_at_unix = COALESCE(revoked_at_unix, GREATEST(last_seen_at_unix, $3)) WHERE user_id = $1 AND device_id = $2 AND revoked_at_unix IS NULL RETURNING device_id",
        user_id,
        device_id,
        now_unix,
    )
    .fetch_optional(&mut *tx)
    .await
    .map_err(CloudAuthRepositoryError::Database)?;
    let Some(_) = device else {
        tx.commit()
            .await
            .map_err(CloudAuthRepositoryError::Database)?;
        return Ok(DeviceRevocation {
            revoked: false,
            sessions_revoked: 0,
        });
    };
    let sessions = sqlx::query!(
        "UPDATE cloud_sessions SET revoked_at_unix = COALESCE(revoked_at_unix, GREATEST(created_at_unix, $3)) WHERE user_id = $1 AND device_id = $2 AND revoked_at_unix IS NULL",
        user_id,
        device_id,
        now_unix,
    )
    .execute(&mut *tx)
    .await
    .map_err(CloudAuthRepositoryError::Database)?;
    tx.commit()
        .await
        .map_err(CloudAuthRepositoryError::Database)?;
    Ok(DeviceRevocation {
        revoked: true,
        sessions_revoked: sessions.rows_affected(),
    })
}

pub async fn find_google_user(
    pool: &PgPool,
    provider_subject: &str,
) -> Result<Option<i64>, CloudAuthRepositoryError> {
    if provider_subject.is_empty()
        || provider_subject.len() > 255
        || !provider_subject
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric())
    {
        return Err(CloudAuthRepositoryError::InvalidInput);
    }
    let row = sqlx::query!(
        "SELECT user_id FROM user_identities WHERE provider = 'google' AND provider_subject = $1",
        provider_subject,
    )
    .fetch_optional(pool)
    .await
    .map_err(CloudAuthRepositoryError::Database)?;
    Ok(row.map(|row| row.user_id))
}

pub async fn create_google_user(
    pool: &PgPool,
    display_name: &str,
    email: &str,
    provider_subject: &str,
    now_unix: i64,
) -> Result<i64, CloudAuthRepositoryError> {
    if display_name.trim().is_empty()
        || display_name.trim().len() > 255
        || display_name.chars().any(char::is_control)
        || email.trim().len() > 255
        || email.trim().is_empty()
        || !email.contains('@')
        || email
            .chars()
            .any(|character| character.is_whitespace() || character.is_control())
        || provider_subject.is_empty()
        || provider_subject.len() > 255
        || !provider_subject
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric())
        || now_unix < 0
    {
        return Err(CloudAuthRepositoryError::InvalidInput);
    }
    let normalized_email = email.trim().to_ascii_lowercase();
    let mut tx = pool
        .begin()
        .await
        .map_err(CloudAuthRepositoryError::Database)?;
    // `password` is required by the legacy schema. This non-bcrypt sentinel is
    // never accepted by the local-password query (`auth_provider = 'local'`).
    let user = sqlx::query!(
        "INSERT INTO users (name, email, password, auth_provider) VALUES ($1, $2, '!google-oauth-only!', 'google') RETURNING id",
        display_name.trim(),
        normalized_email,
    )
    .fetch_one(&mut *tx)
    .await
    .map_err(|error| {
        if unique_violation(&error) {
            CloudAuthRepositoryError::Conflict
        } else {
            CloudAuthRepositoryError::Database(error)
        }
    })?;

    sqlx::query!(
        "INSERT INTO user_identities (user_id, provider, provider_subject, email, email_verified, created_at_unix, updated_at_unix) VALUES ($1, 'google', $2, $3, TRUE, $4, $4)",
        user.id,
        provider_subject,
        normalized_email,
        now_unix,
    )
    .execute(&mut *tx)
    .await
    .map_err(|error| {
        if unique_violation(&error) {
            CloudAuthRepositoryError::Conflict
        } else {
            CloudAuthRepositoryError::Database(error)
        }
    })?;
    tx.commit()
        .await
        .map_err(CloudAuthRepositoryError::Database)?;
    Ok(user.id)
}

pub async fn link_google_identity(
    pool: &PgPool,
    user_id: i64,
    provider_subject: &str,
    email: &str,
    now_unix: i64,
) -> Result<(), CloudAuthRepositoryError> {
    if user_id <= 0
        || provider_subject.is_empty()
        || provider_subject.len() > 255
        || !provider_subject
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric())
        || email.trim().len() > 255
        || email.trim().is_empty()
        || !email.contains('@')
        || email
            .chars()
            .any(|character| character.is_whitespace() || character.is_control())
        || now_unix < 0
    {
        return Err(CloudAuthRepositoryError::InvalidInput);
    }
    let normalized_email = email.trim().to_ascii_lowercase();
    let result = sqlx::query!(
        r#"
        INSERT INTO user_identities (
            user_id, provider, provider_subject, email, email_verified,
            created_at_unix, updated_at_unix
        ) VALUES ($1, 'google', $2, $3, TRUE, $4, $4)
        ON CONFLICT (provider, provider_subject) DO UPDATE
            SET email = EXCLUDED.email,
                email_verified = TRUE,
                updated_at_unix = GREATEST(user_identities.created_at_unix, EXCLUDED.updated_at_unix)
            WHERE user_identities.user_id = EXCLUDED.user_id
        RETURNING user_id
        "#,
        user_id,
        provider_subject,
        normalized_email,
        now_unix,
    )
    .fetch_optional(pool)
    .await
    .map_err(|error| {
        if unique_violation(&error) {
            CloudAuthRepositoryError::Conflict
        } else {
            CloudAuthRepositoryError::Database(error)
        }
    })?;

    match result {
        Some(row) if row.user_id == user_id => Ok(()),
        _ => Err(CloudAuthRepositoryError::Conflict),
    }
}
