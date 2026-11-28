use super::*;
use kinetib_cloud_domain::CloudDeviceId;
use kinetib_sync_domain::{
    ChangeContent, ChangeCursor, OperationId, OperationKind, RecordId, RecordKey, RecordKind,
    Revision, SyncChange, SyncOperation, SyncOperationOutcome, SyncOperationResult, SyncPayload,
};
use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
use std::time::{SystemTime, UNIX_EPOCH};

fn temp_path(label: &str) -> std::path::PathBuf {
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("system clock after epoch")
        .as_nanos();
    std::env::temp_dir().join(format!("kinetib-cloudsync-{label}-{nonce}.sqlite3"))
}

fn cleanup(path: &std::path::Path) {
    let _ = std::fs::remove_file(path);
    let _ = std::fs::remove_file(path.with_extension("sqlite3-wal"));
    let _ = std::fs::remove_file(path.with_extension("sqlite3-shm"));
}

fn operation(
    device: uuid::Uuid,
    operation_id: OperationId,
    kind: OperationKind,
    expected: Option<Revision>,
    payload: &[u8],
) -> SyncOperation {
    SyncOperation::new(
        operation_id,
        RecordKey::new(RecordKind::Transaction, RecordId::new()).expect("record key"),
        CloudDeviceId::from_uuid(device),
        kind,
        expected,
        1_800_000_000,
        SyncPayload::new(payload.to_vec()).expect("bounded payload"),
    )
    .expect("valid operation")
}

fn operation_for_record(
    device: uuid::Uuid,
    operation_id: OperationId,
    record: RecordKey,
    kind: OperationKind,
    expected: Option<Revision>,
    payload: &[u8],
) -> SyncOperation {
    SyncOperation::new(
        operation_id,
        record,
        CloudDeviceId::from_uuid(device),
        kind,
        expected,
        1_800_000_000,
        SyncPayload::new(payload.to_vec()).expect("bounded payload"),
    )
    .expect("valid operation")
}

async fn open(path: &std::path::Path, device: uuid::Uuid) -> CloudSyncLocalDbContext {
    CloudSyncLocalDbContext::connect(path, device)
        .await
        .expect("open CloudSync database")
}

async fn grant(db: &CloudSyncLocalDbContext, account: i64, now: i64) {
    assert_eq!(
        db.grant_cloud_sync_consent(account, "policy-v1", 0b011, now)
            .await
            .expect("grant consent"),
        ConsentChange::Granted
    );
}

#[tokio::test]
async fn cloudsync_database_is_physically_independent_and_consent_is_absent_by_default() {
    let path = temp_path("isolated");
    let device = uuid::Uuid::new_v4();
    let db = open(&path, device).await;

    assert!(!db
        .has_active_cloud_sync_consent(41)
        .await
        .expect("consent query"));
    assert!(db.foreign_key_check().await.expect("foreign key check"));
    let local_only_tables: i64 = sqlx::query_scalar!(
        "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' \
         AND name IN ('local_users', 'transactions', 'budget_allocations')"
    )
    .fetch_one(&db.pool)
    .await
    .expect("inspect CloudSync schema");
    assert_eq!(local_only_tables, 0);

    let record = RecordKey::new(RecordKind::Transaction, RecordId::new()).unwrap();
    let new_operation = operation_for_record(
        device,
        OperationId::new(),
        record,
        OperationKind::Create,
        None,
        b"transaction-payload",
    );
    assert!(matches!(
        db.enqueue_operation(41, &new_operation, 100).await,
        Err(CloudSyncLocalDbError::ConsentRequired)
    ));

    drop(db);
    cleanup(&path);
}

#[tokio::test]
async fn cloudsync_context_rejects_relative_and_ephemeral_paths() {
    let device = uuid::Uuid::new_v4();
    assert!(matches!(
        CloudSyncLocalDbContext::connect("relative-cloud-sync.sqlite3", device).await,
        Err(CloudSyncLocalDbError::InvalidPath)
    ));
    assert!(matches!(
        CloudSyncLocalDbContext::connect(std::path::Path::new(":memory:"), device).await,
        Err(CloudSyncLocalDbError::InvalidPath)
    ));
}

#[tokio::test]
async fn cloudsync_context_refuses_a_localonly_database_file() {
    let path = temp_path("wrong-store");
    let options = SqliteConnectOptions::new()
        .filename(&path)
        .create_if_missing(true);
    let local_pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(options)
        .await
        .expect("open collision fixture");
    sqlx::query!("CREATE TABLE transactions (id INTEGER PRIMARY KEY)")
        .execute(&local_pool)
        .await
        .expect("create LocalOnly marker table");
    drop(local_pool);

    let result = CloudSyncLocalDbContext::connect(&path, uuid::Uuid::new_v4()).await;
    assert!(matches!(
        result,
        Err(CloudSyncLocalDbError::LocalOnlyDatabaseRejected)
    ));

    let verify = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(
            SqliteConnectOptions::new()
                .filename(&path)
                .create_if_missing(false),
        )
        .await
        .expect("reopen LocalOnly fixture");
    let cloud_tables: i64 = sqlx::query_scalar!(
        "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' \
         AND name = 'cloud_sync_device_identity'"
    )
    .fetch_one(&verify)
    .await
    .expect("check no CloudSync schema was applied");
    assert_eq!(cloud_tables, 0);
    drop(verify);
    cleanup(&path);
}

#[tokio::test]
async fn consent_scope_blocks_excluded_operations_and_pauses_existing_queue_rows() {
    let path = temp_path("scope");
    let device = uuid::Uuid::new_v4();
    let db = open(&path, device).await;
    assert_eq!(
        db.grant_cloud_sync_consent(
            91,
            "policy-v1",
            crate::CLOUD_SCOPE_TRANSACTIONS | crate::CLOUD_SCOPE_BUDGETS,
            100
        )
        .await
        .expect("initial scope"),
        ConsentChange::Granted
    );

    let transaction_record = RecordKey::new(RecordKind::Transaction, RecordId::new()).unwrap();
    let budget_record = RecordKey::new(RecordKind::BudgetAllocation, RecordId::new()).unwrap();
    let transaction_op = operation_for_record(
        device,
        OperationId::new(),
        transaction_record,
        OperationKind::Create,
        None,
        b"transaction",
    );
    let budget_op = operation_for_record(
        device,
        OperationId::new(),
        budget_record,
        OperationKind::Create,
        None,
        b"budget",
    );
    db.enqueue_operation(91, &transaction_op, 101)
        .await
        .expect("transaction in scope");
    db.enqueue_operation(91, &budget_op, 102)
        .await
        .expect("budget in scope");

    assert_eq!(
        db.grant_cloud_sync_consent(91, "policy-v2", crate::CLOUD_SCOPE_TRANSACTIONS, 110)
            .await
            .expect("narrow consent"),
        ConsentChange::ScopeUpdated
    );

    let __sqlx_bind_190_1 = budget_op.operation_id.as_uuid().to_string();
    let budget_status: String = sqlx::query_scalar!(
        "SELECT status FROM cloud_sync_outbox WHERE cloud_user_id = 91 AND operation_id = ?1",
        __sqlx_bind_190_1
    )
    .fetch_one(&db.pool)
    .await
    .expect("read paused budget operation");
    assert_eq!(budget_status, "paused_consent");
    assert_eq!(
        db.paused_upload_count(91)
            .await
            .expect("no paused in-scope operations"),
        0
    );

    let lease = db
        .claim_next_operation(91, 120, 10)
        .await
        .expect("claim in-scope operation")
        .expect("transaction lease");
    assert_eq!(lease.operation_id, transaction_op.operation_id);
    assert!(db
        .claim_next_operation(91, 121, 10)
        .await
        .expect("no out-of-scope work")
        .is_none());

    // Re-expanding consent does not silently release a record that was paused
    // by the earlier scope reduction. A separate user action is required.
    assert_eq!(
        db.grant_cloud_sync_consent(91, "policy-v3", 0b011, 130)
            .await
            .expect("re-expand consent"),
        ConsentChange::ScopeUpdated
    );
    assert_eq!(
        db.paused_upload_count(91)
            .await
            .expect("preview paused budget upload"),
        1
    );
    assert_eq!(
        db.authorize_paused_uploads(91, 131)
            .await
            .expect("explicit upload authorization"),
        1
    );

    let history = db
        .cloud_sync_consent_history(91)
        .await
        .expect("consent audit history");
    assert_eq!(history.len(), 3);
    assert_eq!(history[0].event_kind, "granted");
    assert_eq!(history[1].event_kind, "scope_updated");
    assert_eq!(history[2].event_kind, "scope_updated");
    drop(db);
    cleanup(&path);
}

#[tokio::test]
async fn consent_revocation_and_reaffirmation_are_audited_and_clock_regression_fails_closed() {
    let path = temp_path("consent-audit");
    let device = uuid::Uuid::new_v4();
    let db = open(&path, device).await;
    grant(&db, 92, 100).await;
    assert!(matches!(
        db.revoke_cloud_sync_consent(92, 99).await,
        Err(CloudSyncLocalDbError::InvalidConsent)
    ));
    assert_eq!(
        db.revoke_cloud_sync_consent(92, 110).await.expect("revoke"),
        ConsentChange::Revoked
    );
    assert_eq!(
        db.grant_cloud_sync_consent(92, "policy-v1", 0b011, 120)
            .await
            .expect("reaffirm"),
        ConsentChange::Granted
    );
    let history = db.cloud_sync_consent_history(92).await.expect("history");
    let kinds: Vec<&str> = history
        .iter()
        .map(|event| event.event_kind.as_str())
        .collect();
    assert_eq!(kinds, vec!["granted", "revoked", "granted"]);
    drop(db);
    cleanup(&path);
}

#[tokio::test]
async fn phase53_does_not_allow_emi_scope_before_phase6() {
    let path = temp_path("emi-scope-reserved");
    let db = open(&path, uuid::Uuid::new_v4()).await;
    assert!(matches!(
        db.grant_cloud_sync_consent(94, "policy-v1", crate::CLOUD_SCOPE_EMI, 100)
            .await,
        Err(CloudSyncLocalDbError::InvalidConsent)
    ));
    assert!(!db
        .has_active_cloud_sync_consent(94)
        .await
        .expect("no consent created"));
    drop(db);
    cleanup(&path);
}

#[tokio::test]
async fn outbox_retry_budget_is_bounded() {
    let path = temp_path("retry-limit");
    let device = uuid::Uuid::new_v4();
    let db = open(&path, device).await;
    grant(&db, 93, 100).await;
    let op = operation(
        device,
        OperationId::new(),
        OperationKind::Create,
        None,
        b"bounded-retry",
    );
    db.enqueue_operation(93, &op, 101).await.expect("enqueue");

    let mut now = 110_i64;
    for attempt in 1..=crate::MAX_OUTBOX_ATTEMPTS {
        let lease = db
            .claim_next_operation(93, now, 1)
            .await
            .expect("claim")
            .expect("lease");
        assert_eq!(lease.attempt_count, attempt);
        db.release_operation_for_retry(
            93,
            op.operation_id,
            lease.lease_token,
            now + 1,
            "temporary_network_error",
            now,
        )
        .await
        .expect("release for retry");
        now += 1;
    }

    assert!(db
        .claim_next_operation(93, now, 1)
        .await
        .expect("retry limit claim")
        .is_none());
    let __sqlx_bind_278_1 = op.operation_id.as_uuid().to_string();
    let status: String = sqlx::query_scalar!(
        "SELECT status FROM cloud_sync_outbox WHERE cloud_user_id = 93 AND operation_id = ?1",
        __sqlx_bind_278_1
    )
    .fetch_one(&db.pool)
    .await
    .expect("read terminal status");
    assert_eq!(status, "blocked");
    drop(db);
    cleanup(&path);
}

#[tokio::test]
async fn outbox_is_atomic_idempotent_leased_and_recoverable_after_reopen() {
    let path = temp_path("outbox");
    let device = uuid::Uuid::new_v4();
    let db = open(&path, device).await;
    grant(&db, 51, 100).await;

    let record = RecordKey::new(RecordKind::Transaction, RecordId::new()).unwrap();
    let operation_id = OperationId::new();
    let create = operation_for_record(
        device,
        operation_id,
        record,
        OperationKind::Create,
        None,
        b"local-first-transaction",
    );
    let queued = db
        .enqueue_operation(51, &create, 101)
        .await
        .expect("enqueue");
    assert!(matches!(queued, EnqueueDisposition::Queued { .. }));
    assert!(matches!(
        db.enqueue_operation(51, &create, 102)
            .await
            .expect("idempotent retry"),
        EnqueueDisposition::AlreadyQueued { .. }
    ));

    let changed_payload = operation_for_record(
        device,
        operation_id,
        record,
        OperationKind::Create,
        None,
        b"different-request",
    );
    assert!(matches!(
        db.enqueue_operation(51, &changed_payload, 103).await,
        Err(CloudSyncLocalDbError::IdempotencyKeyReuse)
    ));

    let first_lease = db
        .claim_next_operation(51, 110, 10)
        .await
        .expect("claim")
        .expect("operation ready");
    assert_eq!(first_lease.attempt_count, 1);
    assert_eq!(first_lease.payload, b"local-first-transaction");
    let old_lease_token = first_lease.lease_token;
    drop(db);

    // A process restart cannot lose the operation. An expired lease can be
    // recovered with the same operation ID and fingerprint but a new token.
    let reopened = open(&path, device).await;
    let second_lease = reopened
        .claim_next_operation(51, 121, 10)
        .await
        .expect("recover lease")
        .expect("expired lease ready");
    assert_eq!(second_lease.operation_id, operation_id);
    assert_ne!(second_lease.lease_token, old_lease_token);
    assert_eq!(second_lease.attempt_count, 2);
    assert_eq!(
        second_lease.request_fingerprint,
        *create.request_fingerprint().as_bytes()
    );

    let result = SyncOperationResult {
        operation_id,
        request_fingerprint: create.request_fingerprint(),
        outcome: SyncOperationOutcome::Applied {
            revision: Revision::INITIAL,
            cursor: ChangeCursor::new(1),
        },
    };
    reopened
        .complete_operation(51, &result, second_lease.lease_token, 130)
        .await
        .expect("complete leased operation");
    assert!(matches!(
        reopened
            .enqueue_operation(51, &create, 131)
            .await
            .expect("completed retry"),
        EnqueueDisposition::AlreadyCompleted
    ));

    let local = reopened
        .local_sync_record(51, record)
        .await
        .expect("read local record")
        .expect("record exists");
    assert_eq!(local.cloud_revision, Some(Revision::INITIAL));
    assert_eq!(
        local.payload.as_deref(),
        Some(b"local-first-transaction".as_slice())
    );

    drop(reopened);
    cleanup(&path);
}

#[tokio::test]
async fn revocation_pauses_queues_and_reconsent_resumes_only_after_new_affirmative_action() {
    let path = temp_path("consent");
    let device = uuid::Uuid::new_v4();
    let db = open(&path, device).await;
    grant(&db, 61, 100).await;
    let create = operation(
        device,
        OperationId::new(),
        OperationKind::Create,
        None,
        b"payload",
    );
    db.enqueue_operation(61, &create, 101)
        .await
        .expect("queue operation");

    assert_eq!(
        db.revoke_cloud_sync_consent(61, 110).await.expect("revoke"),
        ConsentChange::Revoked
    );
    assert!(!db
        .has_active_cloud_sync_consent(61)
        .await
        .expect("consent disabled"));
    assert!(db
        .claim_next_operation(61, 120, 10)
        .await
        .expect("no send while revoked")
        .is_none());
    assert!(matches!(
        db.enqueue_operation(
            61,
            &operation(
                device,
                OperationId::new(),
                OperationKind::Create,
                None,
                b"new"
            ),
            121
        )
        .await,
        Err(CloudSyncLocalDbError::ConsentRequired)
    ));

    assert_eq!(
        db.grant_cloud_sync_consent(61, "policy-v2", 0b001, 130)
            .await
            .expect("re-consent"),
        ConsentChange::Granted
    );
    assert!(db
        .claim_next_operation(61, 131, 10)
        .await
        .expect("old queue remains paused")
        .is_none());
    assert_eq!(
        db.paused_upload_count(61)
            .await
            .expect("preview pending uploads"),
        1
    );
    assert_eq!(
        db.authorize_paused_uploads(61, 132)
            .await
            .expect("explicitly authorize old uploads"),
        1
    );
    assert!(db
        .claim_next_operation(61, 133, 10)
        .await
        .expect("resumed queue")
        .is_some());
    let audit_count: i64 = sqlx::query_scalar!(
        "SELECT COUNT(*) FROM cloud_sync_queue_authorizations WHERE cloud_user_id = 61"
    )
    .fetch_one(&db.pool)
    .await
    .expect("queue authorization audit");
    assert_eq!(audit_count, 1);
    let queue_history = db
        .cloud_sync_queue_authorization_history(61)
        .await
        .expect("queue authorization history");
    assert_eq!(queue_history.len(), 1);
    assert_eq!(queue_history[0].released_operation_count, 1);
    drop(db);
    cleanup(&path);
}

#[tokio::test]
async fn revoked_profile_keeps_local_edits_and_blocks_stale_paused_upload_bytes() {
    let path = temp_path("local-after-revoke");
    let device = uuid::Uuid::new_v4();
    let db = open(&path, device).await;
    grant(&db, 701, 100).await;

    let record = RecordKey::new(RecordKind::Transaction, RecordId::new()).unwrap();
    let create = operation_for_record(
        device,
        OperationId::new(),
        record,
        OperationKind::Create,
        None,
        b"first-consented-value",
    );
    db.enqueue_operation(701, &create, 101)
        .await
        .expect("queue first value");
    db.revoke_cloud_sync_consent(701, 110)
        .await
        .expect("revoke consent");

    let local = db
        .save_local_only_record(701, record, Some(b"new-local-only-value"), false, 120)
        .await
        .expect("save locally after cloud revocation");
    assert_eq!(local.local_revision, 2);
    assert_eq!(
        local.payload.as_deref(),
        Some(b"new-local-only-value".as_slice())
    );

    let __sqlx_bind_438_1 = create.operation_id.as_uuid().to_string();
    let stale_status: String = sqlx::query_scalar!(
        "SELECT status FROM cloud_sync_outbox WHERE cloud_user_id = 701 AND operation_id = ?1",
        __sqlx_bind_438_1
    )
    .fetch_one(&db.pool)
    .await
    .expect("read stale operation status");
    assert_eq!(stale_status, "blocked");

    db.grant_cloud_sync_consent(701, "policy-v2", 0b011, 130)
        .await
        .expect("re-consent");
    assert_eq!(
        db.paused_upload_count(701)
            .await
            .expect("no stale paused upload"),
        0
    );
    assert!(db
        .claim_next_operation(701, 131, 10)
        .await
        .expect("stale op cannot be sent")
        .is_none());

    drop(db);
    cleanup(&path);
}

#[tokio::test]
async fn inbox_staging_application_and_acknowledgement_are_ordered_and_durable() {
    let path = temp_path("inbox");
    let device = uuid::Uuid::new_v4();
    let db = open(&path, device).await;
    grant(&db, 71, 100).await;

    let record = RecordKey::new(RecordKind::BudgetAllocation, RecordId::new()).unwrap();
    let change = SyncChange {
        cursor: ChangeCursor::new(1),
        record,
        revision: Revision::INITIAL,
        changed_at_unix: 120,
        origin_device_id: CloudDeviceId::new(),
        content: ChangeContent::Upsert(SyncPayload::new(b"budget-payload".to_vec()).unwrap()),
    };
    assert_eq!(
        db.stage_inbox_changes(71, ChangeCursor::new(1), &[change.clone()], 121)
            .await
            .expect("stage page"),
        ChangeCursor::new(1)
    );
    // Replaying the same un-applied page is accepted; changing the bytes for
    // an already received cursor is rejected.
    db.stage_inbox_changes(71, ChangeCursor::new(1), &[change.clone()], 122)
        .await
        .expect("identical page replay");
    let mut altered = change.clone();
    altered.changed_at_unix += 1;
    assert!(matches!(
        db.stage_inbox_changes(71, ChangeCursor::new(1), &[altered], 123)
            .await,
        Err(CloudSyncLocalDbError::CursorReplayMismatch)
    ));

    let applied = db
        .apply_next_inbox_batch(71, 2, 124)
        .await
        .expect("apply inbox");
    assert_eq!(applied.applied_count, 1);
    assert_eq!(applied.applied_through, ChangeCursor::new(1));
    assert_eq!(
        db.acknowledge_applied_cursor(71, ChangeCursor::new(1), 125)
            .await
            .expect("ack cursor"),
        ChangeCursor::new(1)
    );
    let state = db.inbox_state(71).await.expect("read cursors");
    assert_eq!(state.last_received_cursor, ChangeCursor::new(1));
    assert_eq!(state.last_applied_cursor, ChangeCursor::new(1));
    assert_eq!(state.last_acknowledged_cursor, ChangeCursor::new(1));
    assert_eq!(state.last_server_cursor, ChangeCursor::new(1));
    assert!(db.foreign_key_check().await.expect("foreign key check"));

    drop(db);
    cleanup(&path);
}

#[tokio::test]
async fn inbox_rejects_cursor_gaps_and_acknowledgement_before_application() {
    let path = temp_path("cursor-gap");
    let device = uuid::Uuid::new_v4();
    let db = open(&path, device).await;
    grant(&db, 81, 100).await;

    let record = RecordKey::new(RecordKind::Transaction, RecordId::new()).unwrap();
    let gap = SyncChange {
        cursor: ChangeCursor::new(2),
        record,
        revision: Revision::INITIAL,
        changed_at_unix: 120,
        origin_device_id: CloudDeviceId::new(),
        content: ChangeContent::Tombstone,
    };
    assert!(matches!(
        db.stage_inbox_changes(81, ChangeCursor::new(2), &[gap], 121)
            .await,
        Err(CloudSyncLocalDbError::CursorOutOfOrder)
    ));
    assert!(matches!(
        db.acknowledge_applied_cursor(81, ChangeCursor::new(1), 122)
            .await,
        Err(CloudSyncLocalDbError::AcknowledgementBeyondApplied)
    ));
    let state = db.inbox_state(81).await.expect("read cursors");
    assert_eq!(state.last_received_cursor, ChangeCursor::START);
    assert_eq!(state.last_applied_cursor, ChangeCursor::START);

    drop(db);
    cleanup(&path);
}
