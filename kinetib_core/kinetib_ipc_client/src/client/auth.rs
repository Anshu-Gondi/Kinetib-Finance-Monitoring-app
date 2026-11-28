//! Authentication and persistent session lifecycle methods for `IpcClient`.

use super::{zeroize_payload, IpcClient, SessionMetadata};
use crate::error::ClientError;
use crate::transport::PayloadTransport;
use kinetib_ipc_protocol::{
    AuthSession, CloudDeviceId, CloudDeviceRevocationResult, Command, ErrorCode,
    GoogleAuthChallenge, IdentityProvider, LoginResult, ResponsePayload, SessionStatus,
    StorageMode,
};
use zeroize::{Zeroize, Zeroizing};

fn display_name_from_email(email: &str) -> String {
    email
        .split_once('@')
        .map(|(local, _)| local.trim())
        .filter(|local| !local.is_empty())
        .unwrap_or("Kinetib user")
        .chars()
        .take(64)
        .collect()
}

fn valid_hex_secret(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn auth_session_is_valid(
    session: &AuthSession,
    expected_mode: StorageMode,
    now_unix_seconds: u64,
) -> bool {
    if !valid_hex_secret(&session.session_token) || session.storage_mode != expected_mode {
        return false;
    }
    match expected_mode {
        StorageMode::LocalOnly => {
            session.device_id.is_none()
                && session.refresh_token.is_none()
                && session.refresh_expires_at_unix_seconds.is_none()
                && session
                    .expires_at_unix_seconds
                    .is_some_and(|expiry| expiry > now_unix_seconds)
        }
        StorageMode::CloudSync => {
            session
                .device_id
                .is_some_and(|device_id| !device_id.is_nil())
                && session
                    .refresh_token
                    .as_deref()
                    .is_some_and(valid_hex_secret)
                && session
                    .expires_at_unix_seconds
                    .is_some_and(|expiry| expiry > now_unix_seconds)
                && session
                    .refresh_expires_at_unix_seconds
                    .is_some_and(|refresh_expiry| {
                        session
                            .expires_at_unix_seconds
                            .is_some_and(|access_expiry| {
                                refresh_expiry > access_expiry && refresh_expiry > now_unix_seconds
                            })
                    })
        }
    }
}

fn adopt_auth_session<T>(
    client: &mut IpcClient<T>,
    mut session: AuthSession,
    expected_mode: StorageMode,
    expected_provider: IdentityProvider,
) -> Result<(), ClientError> {
    if session.storage_mode != expected_mode || session.provider != expected_provider {
        session.session_token.zeroize();
        if let Some(refresh) = session.refresh_token.as_mut() {
            refresh.zeroize();
        }
        client.unusable = true;
        return Err(ClientError::SessionModeMismatch);
    }
    let now_unix_seconds = match std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)
    {
        Ok(duration) => duration.as_secs(),
        Err(_) => {
            session.session_token.zeroize();
            if let Some(refresh) = session.refresh_token.as_mut() {
                refresh.zeroize();
            }
            client.unusable = true;
            return Err(ClientError::InvalidAuthenticationResponse);
        }
    };
    if !auth_session_is_valid(&session, expected_mode, now_unix_seconds) {
        session.session_token.zeroize();
        if let Some(refresh) = session.refresh_token.as_mut() {
            refresh.zeroize();
        }
        client.unusable = true;
        return Err(ClientError::InvalidAuthenticationResponse);
    }

    client.registered_device_id = session.device_id;
    client.session_metadata = Some(SessionMetadata {
        storage_mode: session.storage_mode,
        provider: session.provider,
        expires_at_unix_seconds: session.expires_at_unix_seconds,
    });
    client.session_token = Some(Zeroizing::new(session.session_token));
    client.refresh_token = session.refresh_token.take().map(Zeroizing::new);
    Ok(())
}

impl<T: PayloadTransport> IpcClient<T> {
    /// Legacy login method retained for compatibility with older local clients.
    /// New clients should use `sign_in` so data residency is explicit.
    pub async fn login(&mut self, email: &str, password: &str) -> Result<(), ClientError> {
        self.clear_local_session();
        let response = self
            .round_trip(
                Command::Login {
                    email: email.to_owned(),
                    password: password.to_owned(),
                },
                None,
            )
            .await?;
        match response {
            ResponsePayload::Login(LoginResult { session_token }) => {
                if !valid_hex_secret(&session_token) {
                    self.unusable = true;
                    return Err(ClientError::MalformedResponse);
                }
                self.session_token = Some(Zeroizing::new(session_token));
                Ok(())
            }
            mut other => {
                zeroize_payload(&mut other);
                self.unusable = true;
                Err(ClientError::UnexpectedResponse)
            }
        }
    }

    /// Backward-compatible signup API. The local part of the email is used as
    /// a provisional display name; new UI flows should call `sign_up_with_name`.
    pub async fn sign_up(
        &mut self,
        email: &str,
        password: &str,
        storage_mode: StorageMode,
    ) -> Result<(), ClientError> {
        self.sign_up_with_name(
            &display_name_from_email(email),
            email,
            password,
            storage_mode,
        )
        .await
    }

    pub async fn sign_up_with_name(
        &mut self,
        display_name: &str,
        email: &str,
        password: &str,
        storage_mode: StorageMode,
    ) -> Result<(), ClientError> {
        self.authenticate(
            Command::SignUp {
                display_name: display_name.to_owned(),
                email: email.to_owned(),
                password: password.to_owned(),
                storage_mode,
            },
            storage_mode,
            IdentityProvider::EmailPassword,
        )
        .await
    }

    pub async fn sign_in(
        &mut self,
        email: &str,
        password: &str,
        storage_mode: StorageMode,
    ) -> Result<(), ClientError> {
        self.authenticate(
            Command::LoginWithStorage {
                email: email.to_owned(),
                password: password.to_owned(),
                storage_mode,
            },
            storage_mode,
            IdentityProvider::EmailPassword,
        )
        .await
    }

    /// Start the one-time nonce flow before opening the platform Google sign-in
    /// UI. The returned nonce must be included in the authorization request.
    pub async fn begin_google_authentication(
        &mut self,
    ) -> Result<GoogleAuthChallenge, ClientError> {
        let response = self
            .round_trip(Command::BeginGoogleAuthentication, None)
            .await?;
        match response {
            ResponsePayload::GoogleAuthChallenge(challenge)
                if challenge.is_well_formed()
                    && challenge.expires_at_unix_seconds
                        > std::time::SystemTime::now()
                            .duration_since(std::time::UNIX_EPOCH)
                            .map_err(|_| ClientError::MalformedResponse)?
                            .as_secs() =>
            {
                Ok(challenge)
            }
            mut other => {
                zeroize_payload(&mut other);
                self.unusable = true;
                Err(ClientError::MalformedResponse)
            }
        }
    }

    pub async fn sign_up_with_google(
        &mut self,
        id_token: &str,
        nonce: &str,
        storage_mode: StorageMode,
    ) -> Result<(), ClientError> {
        self.authenticate(
            Command::GoogleSignUp {
                id_token: id_token.to_owned(),
                nonce: nonce.to_owned(),
                storage_mode,
            },
            storage_mode,
            IdentityProvider::Google,
        )
        .await
    }

    pub async fn sign_in_with_google(
        &mut self,
        id_token: &str,
        nonce: &str,
        storage_mode: StorageMode,
    ) -> Result<(), ClientError> {
        self.authenticate(
            Command::GoogleSignIn {
                id_token: id_token.to_owned(),
                nonce: nonce.to_owned(),
                storage_mode,
            },
            storage_mode,
            IdentityProvider::Google,
        )
        .await
    }

    async fn authenticate(
        &mut self,
        command: Command,
        expected_mode: StorageMode,
        expected_provider: IdentityProvider,
    ) -> Result<(), ClientError> {
        self.clear_local_session();
        let response = self.round_trip(command, None).await?;
        match response {
            ResponsePayload::Authenticated(session) => {
                adopt_auth_session(self, session, expected_mode, expected_provider)
            }
            mut other => {
                zeroize_payload(&mut other);
                self.unusable = true;
                Err(ClientError::UnexpectedResponse)
            }
        }
    }

    pub async fn link_google_identity(
        &mut self,
        id_token: &str,
        nonce: &str,
    ) -> Result<(), ClientError> {
        if self.session_metadata().map_or(true, |metadata| {
            metadata.storage_mode != StorageMode::CloudSync
        }) {
            return Err(ClientError::NotAuthenticated);
        }
        let token = self
            .session_token
            .as_ref()
            .ok_or(ClientError::NotAuthenticated)?
            .as_str()
            .to_owned();
        match self
            .round_trip(
                Command::LinkGoogleIdentity {
                    id_token: id_token.to_owned(),
                    nonce: nonce.to_owned(),
                },
                Some(token),
            )
            .await?
        {
            ResponsePayload::GoogleIdentityLinked => Ok(()),
            mut other => {
                zeroize_payload(&mut other);
                self.unusable = true;
                Err(ClientError::UnexpectedResponse)
            }
        }
    }

    /// Rotate the current CloudSync refresh token. Any ambiguous transport
    /// failure clears local credentials because the server may have committed
    /// rotation before the response was lost; the user must authenticate again.
    pub async fn refresh_session(&mut self) -> Result<(), ClientError> {
        let expected_provider = self
            .session_metadata
            .filter(|metadata| metadata.storage_mode == StorageMode::CloudSync)
            .map(|metadata| metadata.provider)
            .ok_or(ClientError::NotAuthenticated)?;
        let refresh = self
            .refresh_token
            .as_ref()
            .ok_or(ClientError::NotAuthenticated)?
            .as_str()
            .to_owned();
        let response = self
            .round_trip(
                Command::RefreshSession {
                    refresh_token: refresh,
                },
                None,
            )
            .await;
        let payload = match response {
            Ok(payload) => payload,
            Err(error) => {
                // Busy/Forbidden/InvalidRequest/NotImplemented are definitive
                // server rejections before a successful rotation; retain the
                // still-current refresh token so the user can retry. Transport,
                // protocol, authentication and internal errors may have an
                // uncertain commit outcome, so discard credentials fail-closed.
                let definitive_preflight_rejection = matches!(
                    error,
                    ClientError::Remote(
                        ErrorCode::Busy
                            | ErrorCode::Forbidden
                            | ErrorCode::InvalidRequest
                            | ErrorCode::NotImplemented
                            | ErrorCode::Conflict
                    )
                );
                if !definitive_preflight_rejection {
                    self.clear_local_session();
                }
                return Err(error);
            }
        };
        match payload {
            ResponsePayload::Authenticated(session) => {
                adopt_auth_session(self, session, StorageMode::CloudSync, expected_provider)
            }
            mut other => {
                zeroize_payload(&mut other);
                self.clear_local_session();
                self.unusable = true;
                Err(ClientError::UnexpectedResponse)
            }
        }
    }

    pub async fn revoke_cloud_device(
        &mut self,
        device_id: CloudDeviceId,
    ) -> Result<CloudDeviceRevocationResult, ClientError> {
        if self.session_metadata.map_or(true, |metadata| {
            metadata.storage_mode != StorageMode::CloudSync
        }) {
            return Err(ClientError::NotAuthenticated);
        }
        let token = self
            .session_token
            .as_ref()
            .ok_or(ClientError::NotAuthenticated)?
            .as_str()
            .to_owned();
        let result = self
            .round_trip(Command::RevokeCloudDevice { device_id }, Some(token))
            .await;
        let payload = match result {
            Ok(payload) => payload,
            Err(error) => {
                if matches!(error, ClientError::Remote(ErrorCode::Unauthenticated)) {
                    self.clear_local_session();
                }
                return Err(error);
            }
        };
        match payload {
            ResponsePayload::CloudDeviceRevoked(result) if result.device_id == device_id => {
                // Revoking another device must not sign this device out. Clear
                // local credentials only when this client knows the target is itself.
                if self.registered_device_id == Some(device_id) {
                    self.clear_local_session();
                }
                Ok(result)
            }
            mut other => {
                zeroize_payload(&mut other);
                self.unusable = true;
                Err(ClientError::MalformedResponse)
            }
        }
    }

    pub async fn check_session(&mut self) -> Result<SessionStatus, ClientError> {
        let token = self
            .session_token
            .as_ref()
            .ok_or(ClientError::NotAuthenticated)?
            .as_str()
            .to_owned();
        let response = self.round_trip(Command::CheckSession, Some(token)).await;
        let payload = match response {
            Ok(payload) => payload,
            Err(error) => {
                if matches!(error, ClientError::Remote(ErrorCode::Unauthenticated)) {
                    self.clear_local_session();
                }
                return Err(error);
            }
        };
        match payload {
            ResponsePayload::SessionStatus(status) if status.is_well_formed() => {
                if status.authenticated {
                    if let (Some(storage_mode), Some(provider)) =
                        (status.storage_mode, status.provider)
                    {
                        self.session_metadata = Some(SessionMetadata {
                            storage_mode,
                            provider,
                            expires_at_unix_seconds: status.expires_at_unix_seconds,
                        });
                    } else {
                        self.clear_local_session();
                        self.unusable = true;
                        return Err(ClientError::MalformedResponse);
                    }
                } else {
                    self.clear_local_session();
                }
                Ok(status)
            }
            mut other => {
                zeroize_payload(&mut other);
                self.clear_local_session();
                self.unusable = true;
                Err(ClientError::MalformedResponse)
            }
        }
    }

    /// Revoke the server-side session and erase local access and refresh tokens.
    pub async fn logout(&mut self) -> Result<bool, ClientError> {
        let token = self
            .session_token
            .as_ref()
            .ok_or(ClientError::NotAuthenticated)?
            .as_str()
            .to_owned();
        let response = self.round_trip(Command::Logout, Some(token)).await;
        self.clear_local_session();
        match response? {
            ResponsePayload::LoggedOut(result) => Ok(result.revoked),
            mut other => {
                zeroize_payload(&mut other);
                self.unusable = true;
                Err(ClientError::UnexpectedResponse)
            }
        }
    }
}
