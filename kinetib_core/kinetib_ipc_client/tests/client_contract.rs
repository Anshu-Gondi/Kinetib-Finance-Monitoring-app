use kinetib_ipc_client::{ClientConfig, ClientError, IpcClient, PayloadTransport, TransportError};
use kinetib_ipc_protocol::{
    decode_payload, encode_payload, AuthSession, BudgetPage, BudgetRecord, ChangeCursor,
    CloudStatusResponse, Command, ErrorCode, FeedbackCategory, FeedbackPlatform, FeedbackReceipt,
    FeedbackSubmissionRequest, IdentityProvider, IpcError, LoginResult, RecurringFrequency,
    RequestEnvelope, ResponseEnvelope, ResponsePayload, StorageMode, TransactionPage,
    TransactionRecord, IPC_PROTOCOL_VERSION,
};
use std::collections::VecDeque;
use std::future::Future;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use uuid::Uuid;

#[derive(Clone)]
struct MockTransport {
    replies: VecDeque<Vec<u8>>,
    sent: Arc<Mutex<Vec<Vec<u8>>>>,
    delay: Duration,
}

impl MockTransport {
    fn new(replies: Vec<Vec<u8>>) -> (Self, Arc<Mutex<Vec<Vec<u8>>>>) {
        let sent = Arc::new(Mutex::new(Vec::new()));
        (
            Self {
                replies: replies.into(),
                sent: Arc::clone(&sent),
                delay: Duration::ZERO,
            },
            sent,
        )
    }

    fn delayed(mut self, delay: Duration) -> Self {
        self.delay = delay;
        self
    }
}

impl PayloadTransport for MockTransport {
    // Keep the returned future's `Send` bound explicit for native clients.
    #[allow(clippy::manual_async_fn)]
    fn exchange_payload<'a>(
        &'a mut self,
        payload: &'a [u8],
    ) -> impl Future<Output = Result<Vec<u8>, TransportError>> + Send + 'a {
        async move {
            {
                self.sent
                    .lock()
                    .expect("request recorder mutex")
                    .push(payload.to_vec());
            }
            if !self.delay.is_zero() {
                tokio::time::sleep(self.delay).await;
            }
            self.replies.pop_front().ok_or(TransportError::Closed)
        }
    }
}

fn response_bytes(
    protocol_version: u16,
    request_id: u64,
    result: Result<ResponsePayload, IpcError>,
) -> Vec<u8> {
    encode_payload(&ResponseEnvelope {
        protocol_version,
        request_id,
        result,
    })
    .expect("encode test response")
}

fn login_response(request_id: u64, token: &str) -> Vec<u8> {
    response_bytes(
        IPC_PROTOCOL_VERSION,
        request_id,
        Ok(ResponsePayload::Login(LoginResult {
            session_token: token.to_owned(),
        })),
    )
}

#[tokio::test]
async fn login_and_transactions_preserve_request_correlation_and_session() {
    let valid_test_session_token = "a".repeat(64);
    let replies = vec![
        login_response(1, &valid_test_session_token),
        response_bytes(
            IPC_PROTOCOL_VERSION,
            2,
            Ok(ResponsePayload::Transactions(TransactionPage {
                page: 1,
                page_size: 10,
                has_more: false,
                items: Vec::new(),
            })),
        ),
    ];
    let (transport, sent) = MockTransport::new(replies);
    let mut client = IpcClient::new(transport, ClientConfig::default());

    client
        .login("user@example.test", "correct-test-password")
        .await
        .expect("login response");
    assert!(client.has_session());

    let page = client
        .list_transactions(1, 10)
        .await
        .expect("transaction page");
    assert_eq!(page.page, 1);
    assert!(page.items.is_empty());

    let captured = sent.lock().expect("captured requests");
    assert_eq!(captured.len(), 2);
    let login: RequestEnvelope = decode_payload(&captured[0]).expect("decode login request");
    let list: RequestEnvelope = decode_payload(&captured[1]).expect("decode listing request");
    assert_eq!(login.request_id, 1);
    assert_eq!(list.request_id, 2);
    assert!(matches!(login.command, Command::Login { .. }));
    assert!(matches!(
        list.command,
        Command::ListTransactions {
            page: 1,
            page_size: 10
        }
    ));
    assert_eq!(
        list.session_token.as_deref(),
        Some(valid_test_session_token.as_str())
    );
}

#[tokio::test]
async fn transaction_and_budget_sync_identity_survive_client_response_decoding() {
    let sync_id = Uuid::from_u128(0x1234);
    let transaction = TransactionRecord {
        id: 17,
        sync_id: Some(sync_id),
        revision: Some(8),
        name: "Cloud transaction".into(),
        price: 19.5,
        description: "identity propagation fixture".into(),
        datetime_unix_seconds: 1_800_000_000,
        category: "General".into(),
        is_recurring: false,
        recurring_frequency: Some(RecurringFrequency::Monthly),
        receipt_url: None,
    };
    let budget = BudgetRecord {
        id: 23,
        sync_id: Some(Uuid::from_u128(0x5678)),
        category: "Food".into(),
        amount_minor_units: 100_000,
        spent_minor_units: 25_000,
        planned_commitment_minor_units: 0,
        committed_minor_units: 25_000,
        remaining_minor_units: 75_000,
        utilization_percent_x100: 2_500,
        committed_utilization_percent_x100: 2_500,
        period_start_unix: 1_800_000_000,
        period_end_unix: None,
        is_active: true,
        revision: 5,
    };
    let auth = AuthSession {
        session_token: "a".repeat(64),
        storage_mode: StorageMode::CloudSync,
        device_id: Some(kinetib_ipc_protocol::CloudDeviceId::new()),
        provider: IdentityProvider::EmailPassword,
        expires_at_unix_seconds: Some(2_000_000_000),
        refresh_token: Some("b".repeat(64)),
        refresh_expires_at_unix_seconds: Some(2_100_000_000),
    };
    let replies = vec![
        response_bytes(
            IPC_PROTOCOL_VERSION,
            1,
            Ok(ResponsePayload::Authenticated(auth)),
        ),
        response_bytes(
            IPC_PROTOCOL_VERSION,
            2,
            Ok(ResponsePayload::Transactions(TransactionPage {
                page: 1,
                page_size: 10,
                has_more: false,
                items: vec![transaction.clone()],
            })),
        ),
        response_bytes(
            IPC_PROTOCOL_VERSION,
            3,
            Ok(ResponsePayload::Budgets(BudgetPage {
                items: vec![budget.clone()],
            })),
        ),
    ];
    let (transport, _) = MockTransport::new(replies);
    let mut client = IpcClient::new(transport, ClientConfig::default());
    client
        .sign_in(
            "user@example.test",
            "correct-test-password",
            StorageMode::CloudSync,
        )
        .await
        .expect("CloudSync login");

    let transactions = client.list_transactions(1, 10).await.expect("transactions");
    assert_eq!(transactions.items, vec![transaction]);
    assert_eq!(transactions.items[0].sync_id, Some(sync_id));
    assert_eq!(transactions.items[0].revision, Some(8));

    let budgets = client.list_budgets().await.expect("budgets");
    assert_eq!(budgets.items, vec![budget]);
    assert_eq!(budgets.items[0].sync_id, Some(Uuid::from_u128(0x5678)));
}

#[tokio::test]
async fn cloud_session_rejects_local_only_transaction_metadata() {
    let auth = AuthSession {
        session_token: "a".repeat(64),
        storage_mode: StorageMode::CloudSync,
        device_id: Some(kinetib_ipc_protocol::CloudDeviceId::new()),
        provider: IdentityProvider::EmailPassword,
        expires_at_unix_seconds: Some(2_000_000_000),
        refresh_token: Some("b".repeat(64)),
        refresh_expires_at_unix_seconds: Some(2_100_000_000),
    };
    let local_record = TransactionRecord {
        id: 4,
        sync_id: None,
        revision: None,
        name: "Unexpected local record".into(),
        price: 1.0,
        description: String::new(),
        datetime_unix_seconds: 1_800_000_000,
        category: "General".into(),
        is_recurring: false,
        recurring_frequency: None,
        receipt_url: None,
    };
    let replies = vec![
        response_bytes(
            IPC_PROTOCOL_VERSION,
            1,
            Ok(ResponsePayload::Authenticated(auth)),
        ),
        response_bytes(
            IPC_PROTOCOL_VERSION,
            2,
            Ok(ResponsePayload::Transactions(TransactionPage {
                page: 1,
                page_size: 10,
                has_more: false,
                items: vec![local_record],
            })),
        ),
    ];
    let (transport, _) = MockTransport::new(replies);
    let mut client = IpcClient::new(transport, ClientConfig::default());
    client
        .sign_in(
            "user@example.test",
            "correct-test-password",
            StorageMode::CloudSync,
        )
        .await
        .expect("CloudSync login");

    assert!(matches!(
        client.list_transactions(1, 10).await,
        Err(ClientError::MalformedResponse)
    ));
    assert!(matches!(
        client.list_transactions(1, 10).await,
        Err(ClientError::ConnectionUnusable)
    ));
}

#[tokio::test]
async fn transaction_request_without_login_never_reaches_transport() {
    let (transport, sent) = MockTransport::new(Vec::new());
    let mut client = IpcClient::new(transport, ClientConfig::default());
    assert!(matches!(
        client.list_transactions(1, 10).await,
        Err(ClientError::NotAuthenticated)
    ));
    assert!(sent.lock().expect("captured requests").is_empty());
}

#[tokio::test]
async fn rejects_a_response_with_the_wrong_request_id_and_poisons_connection() {
    let (transport, _) = MockTransport::new(vec![login_response(99, "opaque-token")]);
    let mut client = IpcClient::new(transport, ClientConfig::default());
    assert!(matches!(
        client
            .login("user@example.test", "correct-test-password")
            .await,
        Err(ClientError::RequestIdMismatch)
    ));
    assert!(matches!(
        client
            .login("user@example.test", "correct-test-password")
            .await,
        Err(ClientError::ConnectionUnusable)
    ));
}

#[tokio::test]
async fn rejects_an_incompatible_protocol_version() {
    let (transport, _) = MockTransport::new(vec![response_bytes(
        IPC_PROTOCOL_VERSION.saturating_add(1),
        1,
        Ok(ResponsePayload::Login(LoginResult {
            session_token: "opaque-token".to_owned(),
        })),
    )]);
    let mut client = IpcClient::new(transport, ClientConfig::default());
    assert!(matches!(
        client
            .login("user@example.test", "correct-test-password")
            .await,
        Err(ClientError::IncompatibleProtocolVersion)
    ));
}

#[tokio::test]
async fn malformed_response_fails_closed() {
    let (transport, _) = MockTransport::new(vec![b"not-json".to_vec()]);
    let mut client = IpcClient::new(transport, ClientConfig::default());
    assert!(matches!(
        client
            .login("user@example.test", "correct-test-password")
            .await,
        Err(ClientError::MalformedResponse)
    ));
}

#[tokio::test]
async fn request_timeout_makes_stream_unusable() {
    let (transport, _) = MockTransport::new(vec![login_response(1, "opaque-token")]);
    let transport = transport.delayed(Duration::from_millis(50));
    let config = ClientConfig::with_timeouts(Duration::from_millis(20), Duration::from_millis(5))
        .expect("valid test timeouts");
    let mut client = IpcClient::new(transport, config);

    assert!(matches!(
        client
            .login("user@example.test", "correct-test-password")
            .await,
        Err(ClientError::RequestTimeout)
    ));
    assert!(matches!(
        client
            .login("user@example.test", "correct-test-password")
            .await,
        Err(ClientError::ConnectionUnusable)
    ));
}

#[tokio::test]
async fn bcrypt_overlong_password_is_rejected_before_transport() {
    let (transport, sent) = MockTransport::new(Vec::new());
    let mut client = IpcClient::new(transport, ClientConfig::default());
    let password = "p".repeat(73);

    assert!(matches!(
        client.login("user@example.test", &password).await,
        Err(ClientError::InvalidRequest)
    ));
    assert!(sent.lock().expect("captured requests").is_empty());
}

#[tokio::test]
async fn remote_error_is_preserved_as_a_stable_code() {
    let reply = response_bytes(
        IPC_PROTOCOL_VERSION,
        1,
        Err(IpcError {
            code: ErrorCode::Unauthenticated,
        }),
    );
    let (transport, _) = MockTransport::new(vec![reply]);
    let mut client = IpcClient::new(transport, ClientConfig::default());
    assert!(matches!(
        client
            .login("user@example.test", "correct-test-password")
            .await,
        Err(ClientError::Remote(ErrorCode::Unauthenticated))
    ));
}

#[tokio::test]
async fn clearing_local_session_prevents_further_authenticated_requests() {
    let valid_test_session_token = "a".repeat(64);
    let (transport, sent) = MockTransport::new(vec![login_response(1, &valid_test_session_token)]);
    let mut client = IpcClient::new(transport, ClientConfig::default());
    client
        .login("user@example.test", "correct-test-password")
        .await
        .expect("login");
    client.clear_local_session();

    assert!(!client.has_session());
    assert!(matches!(
        client.list_transactions(1, 10).await,
        Err(ClientError::NotAuthenticated)
    ));
    assert_eq!(sent.lock().expect("captured requests").len(), 1);
}

fn valid_feedback_request() -> FeedbackSubmissionRequest {
    FeedbackSubmissionRequest::new(
        FeedbackCategory::General,
        Some("UI improvement".to_owned()),
        "Please make the budget summary easier to scan.".to_owned(),
        Some(4),
        None,
        false,
        FeedbackPlatform::Linux,
        "0.5.2".to_owned(),
        false,
        None,
    )
}

#[tokio::test]
async fn feedback_cannot_be_submitted_without_a_session() {
    let (transport, sent) = MockTransport::new(Vec::new());
    let mut client = IpcClient::new(transport, ClientConfig::default());

    assert!(matches!(
        client.submit_feedback(valid_feedback_request()).await,
        Err(ClientError::NotAuthenticated)
    ));
    assert!(sent.lock().expect("captured requests").is_empty());
}

#[tokio::test]
async fn cloudsync_feedback_submission_reuses_the_authenticated_ipc_session() {
    let feedback_request = valid_feedback_request();
    let receipt = FeedbackReceipt {
        submission_id: feedback_request.submission_id,
        duplicate: false,
    };
    let auth = AuthSession {
        session_token: "a".repeat(64),
        storage_mode: StorageMode::CloudSync,
        device_id: Some(kinetib_ipc_protocol::CloudDeviceId::new()),
        provider: IdentityProvider::EmailPassword,
        expires_at_unix_seconds: Some(2_000_000_000),
        refresh_token: Some("b".repeat(64)),
        refresh_expires_at_unix_seconds: Some(2_100_000_000),
    };
    let replies = vec![
        response_bytes(
            IPC_PROTOCOL_VERSION,
            1,
            Ok(ResponsePayload::Authenticated(auth)),
        ),
        response_bytes(
            IPC_PROTOCOL_VERSION,
            2,
            Ok(ResponsePayload::FeedbackSubmitted(receipt.clone())),
        ),
    ];
    let (transport, sent) = MockTransport::new(replies);
    let mut client = IpcClient::new(transport, ClientConfig::default());

    client
        .sign_in(
            "user@example.test",
            "correct-test-password",
            StorageMode::CloudSync,
        )
        .await
        .expect("CloudSync authentication");
    let actual = client
        .submit_feedback(feedback_request)
        .await
        .expect("authenticated feedback submission");
    assert_eq!(actual, receipt);

    let captured = sent.lock().expect("captured requests");
    assert_eq!(captured.len(), 2);
    let feedback: RequestEnvelope = decode_payload(&captured[1]).expect("decode feedback request");
    assert_eq!(
        feedback.session_token.as_deref(),
        Some("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa")
    );
    let encoded = String::from_utf8_lossy(&captured[1]);
    assert!(!encoded.contains("user_id"));
    assert!(matches!(feedback.command, Command::SubmitFeedback { .. }));
}

#[tokio::test]
async fn cloud_status_uses_authenticated_cloudsync_session_and_v5_response() {
    let auth = AuthSession {
        session_token: "a".repeat(64),
        storage_mode: StorageMode::CloudSync,
        device_id: Some(kinetib_ipc_protocol::CloudDeviceId::new()),
        provider: IdentityProvider::EmailPassword,
        expires_at_unix_seconds: Some(2_000_000_000),
        refresh_token: Some("b".repeat(64)),
        refresh_expires_at_unix_seconds: Some(2_100_000_000),
    };
    let status = CloudStatusResponse {
        device: None,
        head_cursor: ChangeCursor::START,
        acknowledged_cursor: ChangeCursor::START,
        last_successful_sync_at_unix: None,
    };
    let replies = vec![
        response_bytes(
            IPC_PROTOCOL_VERSION,
            1,
            Ok(ResponsePayload::Authenticated(auth)),
        ),
        response_bytes(
            IPC_PROTOCOL_VERSION,
            2,
            Ok(ResponsePayload::CloudStatus(status.clone())),
        ),
    ];
    let (transport, sent) = MockTransport::new(replies);
    let mut client = IpcClient::new(transport, ClientConfig::default());
    client
        .sign_in(
            "user@example.test",
            "correct-test-password",
            StorageMode::CloudSync,
        )
        .await
        .expect("CloudSync authentication");

    assert_eq!(client.get_cloud_status().await.unwrap(), status);
    let captured = sent.lock().expect("captured requests");
    assert_eq!(captured.len(), 2);
    let request: RequestEnvelope = decode_payload(&captured[1]).unwrap();
    assert!(matches!(request.command, Command::GetCloudStatus));
    assert_eq!(
        request.session_token.as_deref(),
        Some("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa")
    );
}

#[tokio::test]
async fn cloud_commands_are_rejected_locally_for_localonly_sessions() {
    let auth = AuthSession {
        session_token: "c".repeat(64),
        storage_mode: StorageMode::LocalOnly,
        device_id: None,
        provider: IdentityProvider::EmailPassword,
        expires_at_unix_seconds: Some(2_000_000_000),
        refresh_token: None,
        refresh_expires_at_unix_seconds: None,
    };
    let replies = vec![response_bytes(
        IPC_PROTOCOL_VERSION,
        1,
        Ok(ResponsePayload::Authenticated(auth)),
    )];
    let (transport, sent) = MockTransport::new(replies);
    let mut client = IpcClient::new(transport, ClientConfig::default());
    client
        .sign_in(
            "user@example.test",
            "correct-test-password",
            StorageMode::LocalOnly,
        )
        .await
        .expect("LocalOnly authentication");

    assert!(matches!(
        client.get_cloud_status().await,
        Err(ClientError::Remote(ErrorCode::Forbidden))
    ));
    assert_eq!(sent.lock().expect("captured requests").len(), 1);
}

#[tokio::test]
async fn unimplemented_localonly_transition_does_not_clear_cloud_session() {
    let auth = AuthSession {
        session_token: "a".repeat(64),
        storage_mode: StorageMode::CloudSync,
        device_id: Some(kinetib_ipc_protocol::CloudDeviceId::new()),
        provider: IdentityProvider::EmailPassword,
        expires_at_unix_seconds: Some(2_000_000_000),
        refresh_token: Some("b".repeat(64)),
        refresh_expires_at_unix_seconds: Some(2_100_000_000),
    };
    let replies = vec![
        response_bytes(
            IPC_PROTOCOL_VERSION,
            1,
            Ok(ResponsePayload::Authenticated(auth)),
        ),
        response_bytes(
            IPC_PROTOCOL_VERSION,
            2,
            Err(IpcError {
                code: ErrorCode::NotImplemented,
            }),
        ),
    ];
    let (transport, sent) = MockTransport::new(replies);
    let mut client = IpcClient::new(transport, ClientConfig::default());
    client
        .sign_in(
            "user@example.test",
            "correct-test-password",
            StorageMode::CloudSync,
        )
        .await
        .expect("CloudSync authentication");

    assert!(matches!(
        client.switch_to_local_only().await,
        Err(ClientError::Remote(ErrorCode::NotImplemented))
    ));
    assert!(client.has_session());
    assert_eq!(sent.lock().expect("captured requests").len(), 2);
}

#[tokio::test]
async fn empty_sync_push_is_rejected_before_token_lookup_or_transport() {
    let (transport, sent) = MockTransport::new(Vec::new());
    let mut client = IpcClient::new(transport, ClientConfig::default());

    assert!(matches!(
        client.push_sync_operations(Vec::new()).await,
        Err(ClientError::InvalidRequest)
    ));
    assert!(sent.lock().expect("captured requests").is_empty());
}
