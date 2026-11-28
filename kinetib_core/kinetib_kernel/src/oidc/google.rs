use futures_util::StreamExt;
use jsonwebtoken::{decode, decode_header, jwk::JwkSet, Algorithm, DecodingKey, Validation};
use serde::Deserialize;
use std::fmt;
use std::sync::{Arc, Mutex as StdMutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use thiserror::Error;
use tokio::sync::{Mutex, RwLock};

const GOOGLE_JWKS_URL: &str = "https://www.googleapis.com/oauth2/v3/certs";
const MAX_JWKS_BYTES: usize = 64 * 1024;
const JWKS_CACHE_TTL: Duration = Duration::from_secs(30 * 60);
const JWKS_UNKNOWN_KID_REFRESH_INTERVAL: Duration = Duration::from_secs(60);
const GOOGLE_ID_TOKEN_MAX_LIFETIME_SECS: u64 = 2 * 60 * 60;

#[derive(Debug, Error)]
pub enum GoogleOidcError {
    #[error("Google OIDC verifier is not configured")]
    NotConfigured,
    #[error("Google ID token is invalid")]
    InvalidToken,
    #[error("Google signing keys are temporarily unavailable")]
    KeyServiceUnavailable,
}

#[derive(Clone, PartialEq, Eq)]
pub struct GoogleIdentity {
    pub subject: String,
    pub email: String,
    pub display_name: String,
}

impl fmt::Debug for GoogleIdentity {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("GoogleIdentity")
            .field("subject", &"[REDACTED]")
            .field("email", &"[REDACTED]")
            .field("display_name", &"[REDACTED]")
            .finish()
    }
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum Audience {
    One(String),
    Many(Vec<String>),
}

impl Audience {
    fn includes(&self, client_id: &str) -> bool {
        match self {
            Self::One(value) => value == client_id,
            Self::Many(values) => values.iter().any(|value| value == client_id),
        }
    }
    fn len(&self) -> usize {
        match self {
            Self::One(_) => 1,
            Self::Many(values) => values.len(),
        }
    }
}

#[derive(Debug, Deserialize)]
struct GoogleClaims {
    iss: String,
    sub: String,
    aud: Audience,
    exp: u64,
    iat: u64,
    nonce: String,
    email: String,
    email_verified: bool,
    name: Option<String>,
    azp: Option<String>,
}

struct CachedJwks {
    fetched_at: Instant,
    value: Arc<JwkSet>,
}

/// Verifies Google ID tokens using Google's fixed HTTPS JWKS endpoint. No
/// caller-controlled issuer, URL, algorithm or key source is accepted.
pub struct GoogleOidcVerifier {
    client_id: String,
    http: Option<reqwest::Client>,
    keys: RwLock<Option<CachedJwks>>,
    refresh_lock: Mutex<()>,
    last_refresh_attempt: StdMutex<Option<Instant>>,
}

impl GoogleOidcVerifier {
    pub fn new(client_id: String) -> Self {
        // Do not fall back to a less-restricted default client if TLS client
        // construction fails. In that case Google authentication stays closed.
        let http = reqwest::Client::builder()
            .https_only(true)
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(2))
            .timeout(Duration::from_secs(4))
            .build()
            .ok();
        Self {
            client_id,
            http,
            keys: RwLock::new(None),
            refresh_lock: Mutex::new(()),
            last_refresh_attempt: StdMutex::new(None),
        }
    }

    pub async fn verify(
        &self,
        id_token: &str,
        expected_nonce: &str,
    ) -> Result<GoogleIdentity, GoogleOidcError> {
        if self.client_id.trim().is_empty()
            || id_token.len() > 8 * 1024
            || expected_nonce.len() != 64
        {
            return Err(GoogleOidcError::InvalidToken);
        }
        let header = decode_header(id_token).map_err(|_| GoogleOidcError::InvalidToken)?;
        if header.alg != Algorithm::RS256 {
            return Err(GoogleOidcError::InvalidToken);
        }
        let kid = header.kid.ok_or(GoogleOidcError::InvalidToken)?;
        let key = self.decoding_key(&kid).await?;

        let mut validation = Validation::new(Algorithm::RS256);
        validation.set_issuer(&["https://accounts.google.com", "accounts.google.com"]);
        validation.set_audience(&[self.client_id.as_str()]);
        validation.leeway = 60;
        validation.required_spec_claims = ["exp", "iss", "aud", "sub"]
            .into_iter()
            .map(str::to_owned)
            .collect();

        let decoded = decode::<GoogleClaims>(id_token, &key, &validation)
            .map_err(|_| GoogleOidcError::InvalidToken)?;
        let claims = decoded.claims;
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|_| GoogleOidcError::InvalidToken)?
            .as_secs();

        if !matches!(
            claims.iss.as_str(),
            "https://accounts.google.com" | "accounts.google.com"
        ) || claims.sub.trim().is_empty()
            || claims.sub.len() > 255
            || !claims.sub.bytes().all(|byte| byte.is_ascii_alphanumeric())
            || !claims.aud.includes(&self.client_id)
            || claims
                .azp
                .as_deref()
                .is_some_and(|azp| azp != self.client_id)
            || (claims.aud.len() > 1 && claims.azp.as_deref() != Some(self.client_id.as_str()))
            || claims.nonce != expected_nonce
            || !claims.email_verified
            || claims.email.trim().is_empty()
            || claims.email.len() > 255
            || claims
                .email
                .chars()
                .any(|character| character.is_whitespace() || character.is_control())
            || claims.iat > now.saturating_add(60)
            || claims.exp <= claims.iat
            || claims.exp.saturating_sub(claims.iat) > GOOGLE_ID_TOKEN_MAX_LIFETIME_SECS
        {
            return Err(GoogleOidcError::InvalidToken);
        }
        let email = claims.email.trim().to_ascii_lowercase();
        if !email.contains('@') || email.starts_with('@') || email.ends_with('@') {
            return Err(GoogleOidcError::InvalidToken);
        }
        // `name` is an optional OIDC profile claim. Sign-in must still work for
        // an ID token that contains only the required verified email identity.
        let display_name = claims
            .name
            .filter(|name| !name.trim().is_empty())
            .map(|name| name.trim().to_owned())
            .unwrap_or_else(|| email.split('@').next().unwrap_or("Kinetib user").to_owned());
        if display_name.len() > 255 || display_name.chars().any(char::is_control) {
            return Err(GoogleOidcError::InvalidToken);
        }
        Ok(GoogleIdentity {
            subject: claims.sub,
            email,
            display_name,
        })
    }

    async fn decoding_key(&self, kid: &str) -> Result<DecodingKey, GoogleOidcError> {
        {
            let cache = self.keys.read().await;
            if let Some(cache) = cache.as_ref() {
                if cache.fetched_at.elapsed() < JWKS_CACHE_TTL {
                    if let Some(jwk) = cache.value.find(kid) {
                        return DecodingKey::from_jwk(jwk)
                            .map_err(|_| GoogleOidcError::InvalidToken);
                    }
                    // A random `kid` must not trigger an outbound Google fetch
                    // for every bad login attempt. Allow at most one forced
                    // refresh per interval, then fail closed for unknown IDs.
                    if cache.fetched_at.elapsed() < JWKS_UNKNOWN_KID_REFRESH_INTERVAL {
                        return Err(GoogleOidcError::InvalidToken);
                    }
                }
            }
        }

        // Serialize refreshes so concurrent cache misses cannot stampede the
        // fixed Google JWKS endpoint. Recheck after acquiring the lock.
        let _refresh_guard = self.refresh_lock.lock().await;
        {
            let cache = self.keys.read().await;
            if let Some(cache) = cache.as_ref() {
                if cache.fetched_at.elapsed() < JWKS_CACHE_TTL {
                    if let Some(jwk) = cache.value.find(kid) {
                        return DecodingKey::from_jwk(jwk)
                            .map_err(|_| GoogleOidcError::InvalidToken);
                    }
                    if cache.fetched_at.elapsed() < JWKS_UNKNOWN_KID_REFRESH_INTERVAL {
                        return Err(GoogleOidcError::InvalidToken);
                    }
                }
            }
        }

        {
            let mut last_attempt = self
                .last_refresh_attempt
                .lock()
                .map_err(|_| GoogleOidcError::KeyServiceUnavailable)?;
            if last_attempt
                .as_ref()
                .is_some_and(|at| at.elapsed() < JWKS_UNKNOWN_KID_REFRESH_INTERVAL)
            {
                return Err(GoogleOidcError::KeyServiceUnavailable);
            }
            *last_attempt = Some(Instant::now());
        }

        let keys = Arc::new(self.fetch_jwks().await?);
        // Cache the fresh document even when `kid` is unknown. Otherwise a
        // random-kid attacker can force one network refresh per request after
        // the unknown-kid interval has elapsed.
        let fetched_at = Instant::now();
        let key = keys
            .find(kid)
            .map(|jwk| DecodingKey::from_jwk(jwk).map_err(|_| GoogleOidcError::InvalidToken));
        let mut cache = self.keys.write().await;
        *cache = Some(CachedJwks {
            fetched_at,
            value: keys,
        });
        key.transpose()?.ok_or(GoogleOidcError::InvalidToken)
    }

    async fn fetch_jwks(&self) -> Result<JwkSet, GoogleOidcError> {
        let http = self
            .http
            .as_ref()
            .ok_or(GoogleOidcError::KeyServiceUnavailable)?;
        let response = http
            .get(GOOGLE_JWKS_URL)
            .send()
            .await
            .map_err(|_| GoogleOidcError::KeyServiceUnavailable)?;
        if !response.status().is_success()
            || response
                .content_length()
                .is_some_and(|length| length > MAX_JWKS_BYTES as u64)
        {
            return Err(GoogleOidcError::KeyServiceUnavailable);
        }
        let mut stream = response.bytes_stream();
        let mut bytes = Vec::with_capacity(8 * 1024);
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.map_err(|_| GoogleOidcError::KeyServiceUnavailable)?;
            if bytes.len().saturating_add(chunk.len()) > MAX_JWKS_BYTES {
                return Err(GoogleOidcError::KeyServiceUnavailable);
            }
            bytes
                .try_reserve(chunk.len())
                .map_err(|_| GoogleOidcError::KeyServiceUnavailable)?;
            bytes.extend_from_slice(&chunk);
        }
        serde_json::from_slice::<JwkSet>(&bytes).map_err(|_| GoogleOidcError::KeyServiceUnavailable)
    }
}
