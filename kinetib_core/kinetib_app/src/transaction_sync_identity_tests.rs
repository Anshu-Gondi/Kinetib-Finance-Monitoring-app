#[test]
fn map_record_preserves_valid_cloud_sync_identity_and_revision() {
    let sync_id = Uuid::from_u128(1);
    let mut row = raw_transaction(7);
    row.sync_id = Some(sync_id);
    row.revision = Some(3);
    let record = map_record(row).unwrap();
    assert_eq!(record.sync_id, Some(sync_id));
    assert_eq!(record.revision, Some(3));
}

#[test]
fn map_record_rejects_partial_nil_or_non_positive_sync_metadata() {
    let mut row = raw_transaction(7);
    row.sync_id = Some(Uuid::nil());
    row.revision = Some(1);
    assert!(matches!(map_record(row), Err(TransactionError::InvalidStoredRecord)));

    let mut row = raw_transaction(7);
    row.sync_id = Some(Uuid::from_u128(1));
    row.revision = None;
    assert!(matches!(map_record(row), Err(TransactionError::InvalidStoredRecord)));

    let mut row = raw_transaction(7);
    row.sync_id = Some(Uuid::from_u128(1));
    row.revision = Some(0);
    assert!(matches!(map_record(row), Err(TransactionError::InvalidStoredRecord)));
}

#[test]
fn local_only_record_preserves_profile_local_identity_and_revision() {
    let mut row = raw_transaction(7);
    let sync_id = Uuid::from_u128(7);
    row.sync_id = Some(sync_id);
    row.revision = Some(2);
    let record = map_record(row).unwrap();
    assert_eq!(record.sync_id, Some(sync_id));
    assert_eq!(record.revision, Some(2));
}
