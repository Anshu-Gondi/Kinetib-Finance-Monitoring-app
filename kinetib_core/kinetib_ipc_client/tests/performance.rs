//! Informational in-process client benchmark.
//! This does not measure OS transport latency.

use kinetib_ipc_client::{ClientConfig, IpcClient, PayloadTransport, TransportError};
use kinetib_ipc_protocol::{
    decode_payload, encode_payload, AuthSession, Command, ErrorCode, IdentityProvider, IpcError,
    LoginResult, LogoutResult, RequestEnvelope, ResponseEnvelope, ResponsePayload, SessionStatus,
    StorageMode, TransactionPage, IPC_PROTOCOL_VERSION,
};
use std::time::{Duration, Instant};

struct Loopback;

impl PayloadTransport for Loopback {
    async fn exchange_payload<'a>(
        &'a mut self,
        payload: &'a [u8],
    ) -> Result<Vec<u8>, TransportError> {
        let request: RequestEnvelope =
            decode_payload(payload).map_err(|_| TransportError::InvalidFrameLength)?;

        let result = match request.command {
            Command::Login { .. } => Ok(ResponsePayload::Login(LoginResult {
                session_token: "a".repeat(64),
            })),

            Command::SignUp { storage_mode, .. }
            | Command::LoginWithStorage { storage_mode, .. } => {
                Ok(ResponsePayload::Authenticated(AuthSession {
                    session_token: "a".repeat(64),
                    storage_mode,
                    device_id: (storage_mode == StorageMode::CloudSync)
                        .then(kinetib_ipc_protocol::CloudDeviceId::new),
                    provider: IdentityProvider::EmailPassword,
                    expires_at_unix_seconds: Some(2_000_000_000),
                    refresh_token: (storage_mode == StorageMode::CloudSync).then(|| "b".repeat(64)),
                    refresh_expires_at_unix_seconds: (storage_mode == StorageMode::CloudSync).then_some(2_100_000_000),
                }))
            }

            Command::GoogleSignIn { storage_mode, .. }
            | Command::GoogleSignUp { storage_mode, .. } => {
                Ok(ResponsePayload::Authenticated(AuthSession {
                    session_token: "a".repeat(64),
                    storage_mode,
                    device_id: (storage_mode == StorageMode::CloudSync)
                        .then(kinetib_ipc_protocol::CloudDeviceId::new),
                    provider: IdentityProvider::Google,
                    expires_at_unix_seconds: Some(2_000_000_000),
                    refresh_token: (storage_mode == StorageMode::CloudSync).then(|| "b".repeat(64)),
                    refresh_expires_at_unix_seconds: (storage_mode == StorageMode::CloudSync).then_some(2_100_000_000),
                }))
            }

            Command::Logout => Ok(ResponsePayload::LoggedOut(LogoutResult { revoked: true })),

            Command::CheckSession => Ok(ResponsePayload::SessionStatus(SessionStatus {
                authenticated: true,
                storage_mode: Some(StorageMode::LocalOnly),
                provider: Some(IdentityProvider::EmailPassword),
                expires_at_unix_seconds: None,
            })),

            Command::ListTransactions { page, page_size } => {
                Ok(ResponsePayload::Transactions(TransactionPage {
                    page,
                    page_size,
                    has_more: false,
                    items: Vec::new(),
                }))
            }

            // This benchmark only implements login and list operations.
            // Reject operations outside this benchmark instead of fabricating results.
            Command::CreateTransaction { .. }
            | Command::UpdateTransaction { .. }
            | Command::DeleteTransaction { .. }
            | Command::GetTransactionReceipt { .. }
            | Command::ListBudgets
            | Command::CreateBudget { .. }
            | Command::UpdateBudget { .. }
            | Command::DeleteBudget { .. }
            | Command::SubmitFeedback { .. }
            // Phase 2 / IPC v5 operations are intentionally outside this
            // in-process login/list benchmark. Reject them explicitly rather
            // than pretending the loopback transport implements cloud sync.
            | Command::GetFeedbackStatus { .. }
            | Command::GetCloudStatus
            | Command::RegisterCloudDevice { .. }
            | Command::BeginSynchronization { .. }
            | Command::PushSyncOperations { .. }
            | Command::PullSyncChanges { .. }
            | Command::AcknowledgeSyncCursor { .. }
            | Command::GetSyncOperationResult { .. }
            | Command::ResolveSyncConflict { .. }
            | Command::SwitchToLocalOnly
            // Phase 3 / IPC v6 authentication commands remain outside this
            // benchmark's deliberately small command surface.
            | Command::BeginGoogleAuthentication
            | Command::LinkGoogleIdentity { .. }
            | Command::RefreshSession { .. }
            | Command::RevokeCloudDevice { .. } => Err(IpcError {
                code: ErrorCode::InvalidRequest,
            }),
        };

        encode_payload(&ResponseEnvelope {
            protocol_version: IPC_PROTOCOL_VERSION,
            request_id: request.request_id,
            result,
        })
        .map_err(|_| TransportError::PayloadTooLarge)
    }
}

#[tokio::test]
#[ignore = "run explicitly in release mode; measures client code with an in-process loopback transport"]
async fn reports_client_request_latency() {
    const SAMPLES: usize = 2_000;

    let mut client = IpcClient::new(Loopback, ClientConfig::default());

    client
        .login("benchmark@example.test", "benchmark-password")
        .await
        .expect("loopback login");

    let mut samples = Vec::with_capacity(SAMPLES);

    for _ in 0..SAMPLES {
        let start = Instant::now();

        client
            .list_transactions(1, 10)
            .await
            .expect("loopback list transactions");

        samples.push(start.elapsed());
    }

    samples.sort_unstable();

    let percentile = |p: usize| samples[(samples.len() - 1) * p / 100];
    let micros = |duration: Duration| duration.as_secs_f64() * 1_000_000.0;

    eprintln!(
        "IPC client loopback (no OS transport): n={SAMPLES}, \
        p50={:.2} us, p95={:.2} us, max={:.2} us",
        micros(percentile(50)),
        micros(percentile(95)),
        micros(*samples.last().expect("samples are nonempty")),
    );
}
