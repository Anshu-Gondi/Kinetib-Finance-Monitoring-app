-- Option A: LocalOnly owns this database. The old Phase 5.1 CloudSync tables
-- are retained only as a quarantined upgrade archive so no pre-existing local
-- state or pending operations are silently discarded or uploaded.
-- CloudSync now has its own SQLite file, context and Rust crate.
--
-- Do not delete these legacy tables in this migration. A future, explicitly
-- consented migration may import selected state into the CloudSync database.

ALTER TABLE cloud_sync_state RENAME TO legacy_cloud_sync_state;
ALTER TABLE cloud_sync_records RENAME TO legacy_cloud_sync_records;
ALTER TABLE cloud_sync_outbox RENAME TO legacy_cloud_sync_outbox;
ALTER TABLE cloud_sync_inbox RENAME TO legacy_cloud_sync_inbox;

-- Fail closed: legacy rows may have been created when the old schema defaulted
-- sync_enabled to 1. They are never eligible for automatic dispatch again.
UPDATE legacy_cloud_sync_state
SET sync_enabled = 0;

-- Preserve the exact pending operation bytes and IDs, but revoke all leases
-- and quarantine every operation until a future explicit migration/consent.
UPDATE legacy_cloud_sync_outbox
SET status = 'blocked',
    lease_token = NULL,
    lease_until_unix = NULL,
    last_error_code = 'legacy_store_quarantined',
    updated_at_unix = MAX(updated_at_unix, created_at_unix);
