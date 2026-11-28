//! PostgreSQL integration coverage for Phase 5.4.
//!
//! Set KINETIB_PHASE54_TEST_DATABASE_URL to the disposable PostgreSQL 17
//! database on 127.0.0.1:55432. The test intentionally refuses any other host
//! or port. It creates one synthetic user and deletes it on successful exit.

use kinetib_cloud_domain::CloudDeviceId;
use kinetib_db::sync::{operations::process_sync_operation, SyncOperationRepositoryError};
use kinetib_sync_domain::{
    ChangeCursor, ConflictReason, OperationId, OperationKind, OperationRejectionCode, RecordId,
    RecordKey, RecordKind, Revision, SyncOperation, SyncOperationOutcome, SyncPayload,
};
use sqlx::postgres::PgPoolOptions;
use uuid::Uuid;

fn operation(
    operation_id: OperationId,
    record: RecordKey,
    device_id: Uuid,
    kind: OperationKind,
    expected_revision: Option<Revision>,
    payload: &[u8],
) -> SyncOperation {
    SyncOperation::new(
        operation_id,
        record,
        CloudDeviceId::from_uuid(device_id),
        kind,
        expected_revision,
        1_800_000_000,
        SyncPayload::new(payload.to_vec()).expect("bounded payload"),
    )
    .expect("valid operation shape")
}

fn transaction_payload(name: &str) -> Vec<u8> {
    serde_json::to_vec(&serde_json::json!({
        "name": name,
        "price": 42.5,
        "description": "Phase 5.4 integration test",
        "datetime_unix_seconds": 1_800_000_000_i64,
        "category": "test",
        "is_recurring": false,
        "recurring_frequency": null
    }))
    .expect("encode transaction payload")
}

fn applied(result: &SyncOperationOutcome) -> (u64, u64) {
    match result {
        SyncOperationOutcome::Applied { revision, cursor } => (revision.get(), cursor.get()),
        other => panic!("expected Applied, got {other:?}"),
    }
}

#[tokio::test]
async fn postgres_operation_processing_is_idempotent_revision_checked_and_atomic() {
    let Ok(database_url) = std::env::var("KINETIB_PHASE54_TEST_DATABASE_URL") else {
        eprintln!("skipped: KINETIB_PHASE54_TEST_DATABASE_URL is not set");
        return;
    };

    assert!(database_url.starts_with("postgresql://") || database_url.starts_with("postgres://"));
    assert!(database_url.contains("@127.0.0.1:55432/"));
    assert!(database_url.contains("sslmode=disable"));

    let pool = PgPoolOptions::new()
        .max_connections(5)
        .connect(&database_url)
        .await
        .expect("connect disposable PostgreSQL 17");

    let email = format!("phase54-{}@invalid.local", Uuid::new_v4());
    let user = sqlx::query!(
        "INSERT INTO public.users (name, email, password) VALUES ($1, $2, $3) RETURNING id",
        "Kinetib Phase 5.4 Test",
        email,
        "phase54-not-a-login-password",
    )
    .fetch_one(&pool)
    .await
    .expect("insert isolated test account");
    let user_id = user.id;
    let device_id = Uuid::new_v4();

    sqlx::query!(
        r#"INSERT INTO public.cloud_devices
               (user_id, device_id, device_class, display_name, created_at_unix, last_seen_at_unix)
           VALUES ($1, $2, 'desktop', 'Phase 5.4 test device', 1800000000, 1800000000)"#,
        user_id,
        device_id,
    )
    .execute(&pool)
    .await
    .expect("register isolated test device");

    let record = RecordKey::new(RecordKind::Transaction, RecordId::new()).unwrap();
    let create = operation(
        OperationId::new(),
        record,
        device_id,
        OperationKind::Create,
        None,
        &transaction_payload("Groceries"),
    );

    let first =
        process_sync_operation(&pool, user_id, CloudDeviceId::from_uuid(device_id), &create)
            .await
            .expect("process create");
    assert_eq!(applied(&first.outcome).0, 1);

    // The successful mutation, immutable payload journal row and idempotency
    // outcome must all be visible together after the same transaction commits.
    let durable = sqlx::query!(
        r#"SELECT result.request_fingerprint, result.outcome_json,
                  change.cursor AS "cursor!", change.revision AS "revision!",
                  change.payload
           FROM public.cloud_sync_operation_results AS result
           JOIN public.cloud_sync_changes AS change
             ON change.user_id = result.user_id
            AND change.record_kind = 'transaction'
            AND change.record_id = $3
           WHERE result.user_id = $1 AND result.operation_id = $2"#,
        user_id,
        create.operation_id.as_uuid(),
        record.id.as_uuid(),
    )
    .fetch_one(&pool)
    .await
    .expect("committed operation outcome and journal row");
    assert_eq!(
        durable.request_fingerprint.as_slice(),
        first.request_fingerprint.as_bytes()
    );
    assert_eq!(durable.revision, 1);
    assert_eq!(durable.cursor, 1);
    assert_eq!(durable.outcome_json["status"], "applied");
    assert_eq!(durable.payload.as_deref(), Some(create.payload.as_bytes()));

    let replay =
        process_sync_operation(&pool, user_id, CloudDeviceId::from_uuid(device_id), &create)
            .await
            .expect("replay create");
    assert_eq!(replay, first);

    let reused_id = operation(
        create.operation_id,
        record,
        device_id,
        OperationKind::Create,
        None,
        &transaction_payload("Different payload"),
    );
    let reused = process_sync_operation(
        &pool,
        user_id,
        CloudDeviceId::from_uuid(device_id),
        &reused_id,
    )
    .await
    .expect("detect idempotency key reuse");
    assert_eq!(
        reused.outcome,
        SyncOperationOutcome::Rejected(OperationRejectionCode::IdempotencyKeyReuse)
    );

    let update = operation(
        OperationId::new(),
        record,
        device_id,
        OperationKind::Update,
        Some(Revision::new(1).unwrap()),
        &transaction_payload("Groceries updated"),
    );
    let updated =
        process_sync_operation(&pool, user_id, CloudDeviceId::from_uuid(device_id), &update)
            .await
            .expect("process revision-matched update");
    assert_eq!(applied(&updated.outcome).0, 2);

    let stale_update = operation(
        OperationId::new(),
        record,
        device_id,
        OperationKind::Update,
        Some(Revision::new(1).unwrap()),
        &transaction_payload("Stale write"),
    );
    let stale = process_sync_operation(
        &pool,
        user_id,
        CloudDeviceId::from_uuid(device_id),
        &stale_update,
    )
    .await
    .expect("return stale revision conflict");
    assert!(matches!(
        stale.outcome,
        SyncOperationOutcome::Conflict(ref conflict)
            if conflict.reason == ConflictReason::RevisionMismatch
                && conflict.current_revision == Some(Revision::new(2).unwrap())
    ));

    let delete = operation(
        OperationId::new(),
        record,
        device_id,
        OperationKind::Delete,
        Some(Revision::new(2).unwrap()),
        &[],
    );
    let deleted =
        process_sync_operation(&pool, user_id, CloudDeviceId::from_uuid(device_id), &delete)
            .await
            .expect("process delete and tombstone");
    assert_eq!(applied(&deleted.outcome).0, 3);

    let delete_replay =
        process_sync_operation(&pool, user_id, CloudDeviceId::from_uuid(device_id), &delete)
            .await
            .expect("replay delete");
    assert_eq!(delete_replay, deleted);

    let update_after_delete = operation(
        OperationId::new(),
        record,
        device_id,
        OperationKind::Update,
        Some(Revision::new(2).unwrap()),
        &transaction_payload("Must not resurrect"),
    );
    let deleted_conflict = process_sync_operation(
        &pool,
        user_id,
        CloudDeviceId::from_uuid(device_id),
        &update_after_delete,
    )
    .await
    .expect("recognize tombstone");
    assert!(matches!(
        deleted_conflict.outcome,
        SyncOperationOutcome::Conflict(ref conflict)
            if conflict.reason == ConflictReason::RecordDeleted
                && conflict.current_is_deleted
                && conflict.current_cursor > ChangeCursor::START
    ));

    let missing = operation(
        OperationId::new(),
        RecordKey::new(RecordKind::Transaction, RecordId::new()).unwrap(),
        device_id,
        OperationKind::Update,
        Some(Revision::new(1).unwrap()),
        &transaction_payload("Missing record"),
    );
    let missing_result = process_sync_operation(
        &pool,
        user_id,
        CloudDeviceId::from_uuid(device_id),
        &missing,
    )
    .await
    .expect("return missing-record conflict");
    assert!(matches!(
        missing_result.outcome,
        SyncOperationOutcome::Conflict(ref conflict)
            if conflict.reason == ConflictReason::RecordMissing
                && conflict.current_revision.is_none()
    ));

    // A legacy row can have a newer revision than its latest journal entry (or
    // no journal entry at all). Never return the account high-watermark as if
    // it were this record's cursor; fail closed until Phase 5.5 journals every writer.
    let legacy_record = RecordKey::new(RecordKind::Transaction, RecordId::new()).unwrap();
    sqlx::query!(
        r#"INSERT INTO public.transactions
               (user_id, sync_id, name, price, description, datetime, category,
                is_recurring, revision)
           VALUES ($1, $2, 'Legacy row', 1.0, '', 1800000000, 'test', FALSE, 5)"#,
        user_id,
        legacy_record.id.as_uuid(),
    )
    .execute(&pool)
    .await
    .expect("insert unjournaled legacy row");
    let legacy_update = operation(
        OperationId::new(),
        legacy_record,
        device_id,
        OperationKind::Update,
        Some(Revision::new(1).unwrap()),
        &transaction_payload("Must fail closed"),
    );
    let legacy_error = process_sync_operation(
        &pool,
        user_id,
        CloudDeviceId::from_uuid(device_id),
        &legacy_update,
    )
    .await
    .expect_err("legacy revision without journal must fail closed");
    assert!(matches!(
        legacy_error,
        SyncOperationRepositoryError::JournalHistoryUnavailable
    ));

    let unsupported = operation(
        OperationId::new(),
        RecordKey::new(RecordKind::BudgetAllocation, RecordId::new()).unwrap(),
        device_id,
        OperationKind::Create,
        None,
        b"{}",
    );
    let unsupported_result = process_sync_operation(
        &pool,
        user_id,
        CloudDeviceId::from_uuid(device_id),
        &unsupported,
    )
    .await
    .expect("durably reject not-yet-enabled budget operation");
    assert_eq!(
        unsupported_result.outcome,
        SyncOperationOutcome::Rejected(OperationRejectionCode::UnsupportedRecordKind)
    );

    let invalid_payload = operation(
        OperationId::new(),
        RecordKey::new(RecordKind::Transaction, RecordId::new()).unwrap(),
        device_id,
        OperationKind::Create,
        None,
        b"not-json",
    );
    let invalid_result = process_sync_operation(
        &pool,
        user_id,
        CloudDeviceId::from_uuid(device_id),
        &invalid_payload,
    )
    .await
    .expect("durably reject malformed transaction payload");
    assert_eq!(
        invalid_result.outcome,
        SyncOperationOutcome::Rejected(OperationRejectionCode::InvalidPayload)
    );

    // Two concurrent deliveries of one operation ID must produce one commit
    // and return the same durable outcome to both callers.
    let concurrent = operation(
        OperationId::new(),
        RecordKey::new(RecordKind::Transaction, RecordId::new()).unwrap(),
        device_id,
        OperationKind::Create,
        None,
        &transaction_payload("Concurrent create"),
    );
    let (left, right) = tokio::join!(
        process_sync_operation(
            &pool,
            user_id,
            CloudDeviceId::from_uuid(device_id),
            &concurrent
        ),
        process_sync_operation(
            &pool,
            user_id,
            CloudDeviceId::from_uuid(device_id),
            &concurrent
        ),
    );
    let left = left.expect("first concurrent delivery");
    let right = right.expect("second concurrent delivery");
    assert_eq!(left, right);
    let concurrent_record_count = sqlx::query_scalar!(
        r#"SELECT COUNT(*)::bigint AS "count!" FROM public.transactions
           WHERE user_id = $1 AND sync_id = $2"#,
        user_id,
        concurrent.record.id.as_uuid(),
    )
    .fetch_one(&pool)
    .await
    .expect("count concurrent transaction commits");
    let concurrent_change_count = sqlx::query_scalar!(
        r#"SELECT COUNT(*)::bigint AS "count!" FROM public.cloud_sync_changes
           WHERE user_id = $1 AND record_kind = 'transaction' AND record_id = $2"#,
        user_id,
        concurrent.record.id.as_uuid(),
    )
    .fetch_one(&pool)
    .await
    .expect("count concurrent journal changes");
    assert_eq!(concurrent_record_count, 1);
    assert_eq!(concurrent_change_count, 1);

    sqlx::query!(
        "UPDATE public.cloud_devices SET revoked_at_unix = 1800000001 WHERE user_id = $1 AND device_id = $2",
        user_id,
        device_id,
    )
    .execute(&pool)
    .await
    .expect("revoke test device");

    let after_revoke = operation(
        OperationId::new(),
        RecordKey::new(RecordKind::Transaction, RecordId::new()).unwrap(),
        device_id,
        OperationKind::Create,
        None,
        &transaction_payload("Revoked device must not write"),
    );
    assert!(process_sync_operation(
        &pool,
        user_id,
        CloudDeviceId::from_uuid(device_id),
        &after_revoke,
    )
    .await
    .is_err());

    sqlx::query!("DELETE FROM public.users WHERE id = $1", user_id)
        .execute(&pool)
        .await
        .expect("remove synthetic account and dependent rows");
    pool.close().await;
}
