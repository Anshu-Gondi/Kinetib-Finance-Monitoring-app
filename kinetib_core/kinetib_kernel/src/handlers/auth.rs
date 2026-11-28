//! Authentication orchestration: storage scope, Google OIDC and persistent
//! device-bound CloudSync sessions. LocalOnly sessions never touch PostgreSQL.

use crate::oidc::GoogleOidcError;
use crate::sessions::token::generate_token;
use crate::sessions::{SessionIdentity, SessionLookupError, SessionStoreError};
use crate::state::KernelState;
use kinetib_app::auth::{
    authenticate_password, authenticate_password_local, authenticate_persisted_cloud_session,
    find_google_principal, link_google_identity, register_google_principal,
    register_password_cloud_with_name, register_password_local_with_name, AuthError,
    AuthenticatedPrincipal,
};
use kinetib_cloud_domain::{CloudDeviceClass, CloudDeviceId};
use kinetib_ipc_protocol::{
    AuthSession, CloudDeviceRevocationResult, ErrorCode, GoogleAuthChallenge, IdentityProvider,
    LoginResult, RegisterCloudDeviceRequest, RegisterCloudDeviceResponse, StorageMode,
};
use std::sync::atomic::Ordering;
use std::time::{SystemTime, UNIX_EPOCH};
use zeroize::Zeroizing;

const REFRESH_TTL_SECS: i64 = 30 * 24 * 60 * 60;

fn now_unix() -> Result<i64, ErrorCode> {
    let seconds = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| ErrorCode::Internal)?
        .as_secs();
    i64::try_from(seconds).map_err(|_| ErrorCode::Internal)
}

fn map_auth_error(error: AuthError) -> ErrorCode {
    match error {
        AuthError::InvalidCredentials | AuthError::InvalidCloudSession => {
            ErrorCode::Unauthenticated
        }
        AuthError::AccountExists | AuthError::IdentityConflict => ErrorCode::Conflict,
        AuthError::Busy => ErrorCode::Busy,
        AuthError::DeviceRevoked => ErrorCode::Forbidden,
        AuthError::InvalidDisplayName => ErrorCode::InvalidRequest,
        AuthError::Database | AuthError::PasswordWorker => ErrorCode::Internal,
        AuthError::RefreshTokenReuse => ErrorCode::Unauthenticated,
    }
}

fn map_session_store_error(error: SessionStoreError) -> ErrorCode {
    match error {
        SessionStoreError::AtCapacity => ErrorCode::Busy,
        SessionStoreError::InvalidConfiguration
        | SessionStoreError::TokenGeneration(_)
        | SessionStoreError::AllocationFailed => ErrorCode::Internal,
    }
}

fn provider_db_value(provider: IdentityProvider) -> &'static str {
    match provider {
        IdentityProvider::EmailPassword => "local",
        IdentityProvider::Google => "google",
    }
}

fn provider_from_db(value: &str) -> Result<IdentityProvider, SessionLookupError> {
    match value {
        "local" => Ok(IdentityProvider::EmailPassword),
        "google" => Ok(IdentityProvider::Google),
        _ => Err(SessionLookupError::InvalidOrExpired),
    }
}

fn device_class_db_value(class: CloudDeviceClass) -> &'static str {
    match class {
        CloudDeviceClass::Desktop => "desktop",
        CloudDeviceClass::Laptop => "laptop",
        CloudDeviceClass::Tablet => "tablet",
        CloudDeviceClass::Phone => "phone",
        CloudDeviceClass::Watch => "watch",
        CloudDeviceClass::Embedded => "embedded",
        CloudDeviceClass::Browser => "browser",
        CloudDeviceClass::Unknown => "unknown",
    }
}

fn generated_secret() -> Result<Zeroizing<String>, ErrorCode> {
    generate_token()
        .map(|generated| Zeroizing::new(generated.token))
        .map_err(|_| ErrorCode::Internal)
}

fn cloud_db_if_ready(state: &KernelState) -> Result<&kinetib_db::DbContext, ErrorCode> {
    // Distinguish a deliberately disabled cloud account from migrations that
    // are still running. LocalOnly remains independent of either condition.
    let db = state.db.as_ref().ok_or(ErrorCode::Forbidden)?;
    if !state.cloud_schema_ready.load(Ordering::Acquire) {
        return Err(ErrorCode::Busy);
    }
    Ok(db)
}

/// Create an account-scoped session. CloudSync sessions persist hashes in
/// PostgreSQL and return a refresh token once; LocalOnly remains memory-only.
async fn issue_scoped_session(
    state: &KernelState,
    principal: AuthenticatedPrincipal,
    storage_mode: StorageMode,
    provider: IdentityProvider,
) -> Result<AuthSession, ErrorCode> {
    let now = now_unix()?;
    let access_ttl =
        i64::try_from(state.sessions.ttl_seconds()).map_err(|_| ErrorCode::Internal)?;
    let access_expiry = now.checked_add(access_ttl).ok_or(ErrorCode::Internal)?;

    match storage_mode {
        StorageMode::LocalOnly => {
            let token = state
                .sessions
                .issue_scoped(principal, storage_mode, provider)
                .await
                .map_err(map_session_store_error)?;
            Ok(AuthSession {
                session_token: token,
                storage_mode,
                device_id: None,
                provider,
                expires_at_unix_seconds: Some(
                    u64::try_from(access_expiry).map_err(|_| ErrorCode::Internal)?,
                ),
                refresh_token: None,
                refresh_expires_at_unix_seconds: None,
            })
        }
        StorageMode::CloudSync => {
            let db = cloud_db_if_ready(state)?;
            let refresh_expiry = now
                .checked_add(REFRESH_TTL_SECS)
                .ok_or(ErrorCode::Internal)?;
            if access_expiry >= refresh_expiry {
                return Err(ErrorCode::Internal);
            }
            kinetib_db::cloud_auth::reestablish_cloud_device_after_fresh_auth(
                &db.pool,
                principal.user_id(),
                state.device_id.as_uuid(),
                now,
            )
            .await
            .map_err(|error| {
                tracing::warn!(error = %error, "persistent cloud device registration failed");
                match error {
                    kinetib_db::cloud_auth::CloudAuthRepositoryError::DeviceRevoked => {
                        ErrorCode::Forbidden
                    }
                    kinetib_db::cloud_auth::CloudAuthRepositoryError::InvalidInput => {
                        ErrorCode::InvalidRequest
                    }
                    _ => ErrorCode::Internal,
                }
            })?;
            let access_token = generated_secret()?;
            let refresh_token = generated_secret()?;
            kinetib_db::cloud_auth::create_cloud_session(
                &db.pool,
                principal.user_id(),
                state.device_id.as_uuid(),
                provider_db_value(provider),
                access_token.as_str(),
                refresh_token.as_str(),
                access_expiry,
                refresh_expiry,
                now,
            )
            .await
            .map_err(|error| {
                tracing::warn!(error = %error, "persistent cloud session creation failed");
                match error {
                    kinetib_db::cloud_auth::CloudAuthRepositoryError::DeviceRevoked => {
                        ErrorCode::Forbidden
                    }
                    kinetib_db::cloud_auth::CloudAuthRepositoryError::Conflict => {
                        ErrorCode::Conflict
                    }
                    kinetib_db::cloud_auth::CloudAuthRepositoryError::InvalidInput => {
                        ErrorCode::InvalidRequest
                    }
                    _ => ErrorCode::Internal,
                }
            })?;
            Ok(AuthSession {
                session_token: access_token.to_string(),
                storage_mode,
                device_id: Some(state.device_id),
                provider,
                expires_at_unix_seconds: Some(
                    u64::try_from(access_expiry).map_err(|_| ErrorCode::Internal)?,
                ),
                refresh_token: Some(refresh_token.to_string()),
                refresh_expires_at_unix_seconds: Some(
                    u64::try_from(refresh_expiry).map_err(|_| ErrorCode::Internal)?,
                ),
            })
        }
    }
}

/// Legacy login is deliberately kept on the in-memory session API because its
/// v1 response has no refresh-token field. New clients must use LoginWithStorage.
/// The v6 protocol no longer accepts the legacy login command because it has
/// no explicit storage-mode choice and cannot return refresh-token material.
/// Callers must use `LoginWithStorage`.
pub async fn handle_legacy_login(
    state: &KernelState,
    _email: &str,
    _password: &str,
) -> Result<LoginResult, ErrorCode> {
    state.metrics.authentication_failed();
    Err(ErrorCode::NotImplemented)
}

pub async fn handle_signup(
    state: &KernelState,
    display_name: &str,
    email: &str,
    password: &str,
    storage_mode: StorageMode,
) -> Result<AuthSession, ErrorCode> {
    if !state.login_rate_limiter.allow(email) {
        state.metrics.authentication_failed();
        return Err(ErrorCode::Busy);
    }
    let principal = match storage_mode {
        StorageMode::LocalOnly => {
            register_password_local_with_name(&state.local_db, display_name, email, password).await
        }
        StorageMode::CloudSync => {
            let db = cloud_db_if_ready(state)?;
            register_password_cloud_with_name(db, display_name, email, password).await
        }
    }
    .map_err(|error| {
        state.metrics.authentication_failed();
        map_auth_error(error)
    })?;
    issue_scoped_session(
        state,
        principal,
        storage_mode,
        IdentityProvider::EmailPassword,
    )
    .await
}

pub async fn handle_login_with_storage(
    state: &KernelState,
    email: &str,
    password: &str,
    storage_mode: StorageMode,
) -> Result<AuthSession, ErrorCode> {
    if !state.login_rate_limiter.allow(email) {
        state.metrics.authentication_failed();
        return Err(ErrorCode::Busy);
    }
    let principal = match storage_mode {
        StorageMode::LocalOnly => {
            authenticate_password_local(&state.local_db, email, password).await
        }
        StorageMode::CloudSync => {
            let db = cloud_db_if_ready(state)?;
            authenticate_password(db, email, password).await
        }
    }
    .map_err(|error| {
        state.metrics.authentication_failed();
        map_auth_error(error)
    })?;
    issue_scoped_session(
        state,
        principal,
        storage_mode,
        IdentityProvider::EmailPassword,
    )
    .await
}

pub fn begin_google_authentication(state: &KernelState) -> Result<GoogleAuthChallenge, ErrorCode> {
    if state.google_oidc.is_none() {
        return Err(ErrorCode::NotImplemented);
    }
    state
        .google_challenges
        .begin(state.device_id)
        .map_err(|error| match error {
            crate::oidc::GoogleChallengeError::AtCapacity => ErrorCode::Busy,
            crate::oidc::GoogleChallengeError::Randomness => ErrorCode::Internal,
            crate::oidc::GoogleChallengeError::InvalidOrExpired => ErrorCode::InvalidRequest,
        })
}

async fn verify_google_identity(
    state: &KernelState,
    id_token: &str,
    nonce: &str,
) -> Result<crate::oidc::GoogleIdentity, ErrorCode> {
    // Consume first, including for a bad token, so a failed attempt cannot replay
    // a challenge. Device binding comes from the local SQLite installation ID.
    state
        .google_challenges
        .consume(nonce, state.device_id)
        .map_err(|_| ErrorCode::Unauthenticated)?;
    let verifier = state
        .google_oidc
        .as_ref()
        .ok_or(ErrorCode::NotImplemented)?;
    verifier
        .verify(id_token, nonce)
        .await
        .map_err(|error| match error {
            GoogleOidcError::KeyServiceUnavailable => ErrorCode::Busy,
            GoogleOidcError::NotConfigured => ErrorCode::NotImplemented,
            GoogleOidcError::InvalidToken => ErrorCode::Unauthenticated,
        })
}

pub async fn handle_google_sign_in(
    state: &KernelState,
    id_token: &str,
    nonce: &str,
    sign_up: bool,
) -> Result<AuthSession, ErrorCode> {
    let db = cloud_db_if_ready(state)?;
    let identity = verify_google_identity(state, id_token, nonce).await?;
    if !state.login_rate_limiter.allow(&identity.email) {
        state.metrics.authentication_failed();
        return Err(ErrorCode::Busy);
    }
    let now = now_unix()?;
    let principal = if sign_up {
        register_google_principal(
            db,
            &identity.display_name,
            &identity.email,
            &identity.subject,
            now,
        )
        .await
    } else {
        find_google_principal(db, &identity.subject)
            .await
            .and_then(|principal| principal.ok_or(AuthError::InvalidCredentials))
    }
    .map_err(|error| {
        state.metrics.authentication_failed();
        map_auth_error(error)
    })?;
    issue_scoped_session(
        state,
        principal,
        StorageMode::CloudSync,
        IdentityProvider::Google,
    )
    .await
}

pub async fn handle_link_google_identity(
    state: &KernelState,
    session_token: &str,
    id_token: &str,
    nonce: &str,
) -> Result<(), ErrorCode> {
    let session = authenticate_session(state, session_token)
        .await
        .map_err(|_| ErrorCode::Unauthenticated)?;
    if session.storage_mode != StorageMode::CloudSync {
        return Err(ErrorCode::Forbidden);
    }
    let db = cloud_db_if_ready(state)?;
    let identity = verify_google_identity(state, id_token, nonce).await?;
    link_google_identity(
        db,
        &session.principal,
        &identity.subject,
        &identity.email,
        now_unix()?,
    )
    .await
    .map_err(map_auth_error)
}

pub async fn refresh_session(
    state: &KernelState,
    refresh_token: Zeroizing<String>,
) -> Result<AuthSession, ErrorCode> {
    let db = cloud_db_if_ready(state)?;
    let access_token = generated_secret()?;
    let replacement_refresh_token = generated_secret()?;
    let now = now_unix()?;
    let access_ttl =
        i64::try_from(state.sessions.ttl_seconds()).map_err(|_| ErrorCode::Internal)?;
    let access_expiry = now.checked_add(access_ttl).ok_or(ErrorCode::Internal)?;
    let result = kinetib_db::cloud_auth::rotate_refresh_token(
        &db.pool,
        refresh_token.as_str(),
        access_token.as_str(),
        replacement_refresh_token.as_str(),
        access_expiry,
        state.device_id.as_uuid(),
        now,
    )
    .await;
    let persisted = result.map_err(|error| match error {
        kinetib_db::cloud_auth::CloudAuthRepositoryError::InvalidSession => {
            ErrorCode::Unauthenticated
        }
        kinetib_db::cloud_auth::CloudAuthRepositoryError::RefreshTokenReuse => {
            ErrorCode::Unauthenticated
        }
        kinetib_db::cloud_auth::CloudAuthRepositoryError::DeviceRevoked => ErrorCode::Forbidden,
        kinetib_db::cloud_auth::CloudAuthRepositoryError::Conflict => ErrorCode::Conflict,
        kinetib_db::cloud_auth::CloudAuthRepositoryError::InvalidInput => ErrorCode::InvalidRequest,
        kinetib_db::cloud_auth::CloudAuthRepositoryError::Database(_) => ErrorCode::Internal,
    })?;
    let provider = provider_from_db(&persisted.provider).map_err(|_| ErrorCode::Internal)?;
    Ok(AuthSession {
        session_token: access_token.to_string(),
        storage_mode: StorageMode::CloudSync,
        device_id: Some(state.device_id),
        provider,
        expires_at_unix_seconds: Some(
            u64::try_from(persisted.access_expires_at_unix).map_err(|_| ErrorCode::Internal)?,
        ),
        refresh_token: Some(replacement_refresh_token.to_string()),
        refresh_expires_at_unix_seconds: Some(
            u64::try_from(persisted.refresh_expires_at_unix).map_err(|_| ErrorCode::Internal)?,
        ),
    })
}

pub async fn register_cloud_device(
    state: &KernelState,
    session_token: &str,
    registration: RegisterCloudDeviceRequest,
) -> Result<RegisterCloudDeviceResponse, ErrorCode> {
    let identity = authenticate_session(state, session_token)
        .await
        .map_err(|_| ErrorCode::Unauthenticated)?;
    if identity.storage_mode != StorageMode::CloudSync {
        return Err(ErrorCode::Forbidden);
    }
    // The installation identity is generated and persisted by the kernel's
    // local SQLite profile. A UI-supplied UUID is only a claim and must match it.
    if registration.device_id != state.device_id {
        return Err(ErrorCode::Forbidden);
    }
    let db = cloud_db_if_ready(state)?;
    let persisted = kinetib_db::cloud_auth::register_cloud_device(
        &db.pool,
        identity.principal.user_id(),
        registration.device_id.as_uuid(),
        device_class_db_value(registration.class),
        &registration.display_name,
        now_unix()?,
    )
    .await
    .map_err(|error| match error {
        kinetib_db::cloud_auth::CloudAuthRepositoryError::DeviceRevoked => ErrorCode::Forbidden,
        kinetib_db::cloud_auth::CloudAuthRepositoryError::Conflict => ErrorCode::Conflict,
        kinetib_db::cloud_auth::CloudAuthRepositoryError::InvalidInput => ErrorCode::InvalidRequest,
        _ => ErrorCode::Internal,
    })?;

    Ok(RegisterCloudDeviceResponse {
        device_id: CloudDeviceId::from_uuid(persisted.device_id),
        registered_at_unix: persisted.created_at_unix,
        last_seen_at_unix: persisted.last_seen_at_unix,
    })
}

pub async fn revoke_cloud_device(
    state: &KernelState,
    session_token: &str,
    device_id: CloudDeviceId,
) -> Result<CloudDeviceRevocationResult, ErrorCode> {
    let identity = authenticate_session(state, session_token)
        .await
        .map_err(|_| ErrorCode::Unauthenticated)?;
    if identity.storage_mode != StorageMode::CloudSync {
        return Err(ErrorCode::Forbidden);
    }
    let db = cloud_db_if_ready(state)?;
    let revocation = kinetib_db::cloud_auth::revoke_device(
        &db.pool,
        identity.principal.user_id(),
        device_id.as_uuid(),
        now_unix()?,
    )
    .await
    .map_err(|_| ErrorCode::Internal)?;
    Ok(CloudDeviceRevocationResult {
        device_id,
        revoked: revocation.revoked,
        sessions_revoked: revocation.sessions_revoked,
    })
}

pub async fn logout(state: &KernelState, token: &str) -> Result<bool, ErrorCode> {
    // Revoke first while preserving the server-recorded scope. This also
    // recognizes expired local tokens that have not yet been purged.
    match state.sessions.revoke_with_scope(token).await {
        Some(StorageMode::LocalOnly) => return Ok(true),
        Some(StorageMode::CloudSync) => {
            // CloudSync in-memory entries are legacy-only and never authorize
            // requests. Still revoke the persisted token below.
        }
        None => {}
    }

    let db = match cloud_db_if_ready(state) {
        Ok(db) => db,
        Err(ErrorCode::Forbidden) => return Ok(false),
        Err(error) => return Err(error),
    };
    let persisted_revoked =
        kinetib_db::cloud_auth::revoke_access_token(&db.pool, token, now_unix()?)
            .await
            .map_err(|_| ErrorCode::Internal)?;
    Ok(persisted_revoked)
}

/// Authenticate LocalOnly from the in-memory store, then CloudSync from the
/// persistent device/session tables. Every cloud request observes revocation.
pub async fn authenticate_session(
    state: &KernelState,
    token: &str,
) -> Result<SessionIdentity, SessionLookupError> {
    if let Ok(identity) = state.sessions.authenticate_scoped(token).await {
        if identity.storage_mode == StorageMode::LocalOnly {
            return Ok(identity);
        }
        // CloudSync is never authorized from the in-memory compatibility
        // store. It must resolve to an active DB-backed device session below.
    }
    let db = state
        .db
        .as_ref()
        .ok_or(SessionLookupError::InvalidOrExpired)?;
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| SessionLookupError::InvalidOrExpired)?
        .as_secs();
    let now = i64::try_from(now).map_err(|_| SessionLookupError::InvalidOrExpired)?;
    let persisted = authenticate_persisted_cloud_session(db, token, now)
        .await
        .map_err(|_| SessionLookupError::InvalidOrExpired)?
        .ok_or(SessionLookupError::InvalidOrExpired)?;
    if persisted.device_id != state.device_id.as_uuid() {
        return Err(SessionLookupError::InvalidOrExpired);
    }
    let provider = provider_from_db(&persisted.provider)?;
    let expires_at_unix_seconds = u64::try_from(persisted.access_expires_at_unix)
        .map_err(|_| SessionLookupError::InvalidOrExpired)?;
    Ok(SessionIdentity {
        principal: persisted.principal,
        storage_mode: StorageMode::CloudSync,
        provider,
        expires_at_unix_seconds,
    })
}
