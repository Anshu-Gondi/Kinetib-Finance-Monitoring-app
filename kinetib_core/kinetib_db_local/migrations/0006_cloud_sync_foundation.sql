-- Kinetib Cloud Sync Phase 5.1: SQLite device-local replica and durable queues.
-- Deliberately does NOT alter `transactions`, `budget_allocations`, or
-- `local_users`: those tables are the separate LocalOnly data-residency path.
-- Cloud replica state is namespaced by the authenticated PostgreSQL user ID
-- and the installation UUID supplied by the trusted kernel.

CREATE TABLE cloud_sync_state (
    cloud_user_id INTEGER NOT NULL CHECK (cloud_user_id > 0),
    device_id TEXT NOT NULL CHECK (
        length(device_id) = 36 AND device_id = lower(device_id)
        AND device_id <> '00000000-0000-0000-0000-000000000000'
    ),
    last_received_cursor INTEGER NOT NULL DEFAULT 0 CHECK (last_received_cursor >= 0),
    last_applied_cursor INTEGER NOT NULL DEFAULT 0 CHECK (last_applied_cursor >= 0),
    last_acknowledged_cursor INTEGER NOT NULL DEFAULT 0 CHECK (last_acknowledged_cursor >= 0),
    last_server_cursor INTEGER NOT NULL DEFAULT 0 CHECK (last_server_cursor >= 0),
    sync_enabled INTEGER NOT NULL DEFAULT 1 CHECK (sync_enabled IN (0, 1)),
    bootstrap_cursor INTEGER NULL CHECK (bootstrap_cursor IS NULL OR bootstrap_cursor >= 0),
    bootstrap_complete INTEGER NOT NULL DEFAULT 0 CHECK (bootstrap_complete IN (0, 1)),
    created_at_unix INTEGER NOT NULL CHECK (created_at_unix >= 0),
    updated_at_unix INTEGER NOT NULL CHECK (updated_at_unix >= created_at_unix),
    PRIMARY KEY (cloud_user_id, device_id),
    FOREIGN KEY (device_id)
        REFERENCES local_installation_identity (device_id) ON DELETE RESTRICT,
    CHECK (last_acknowledged_cursor <= last_applied_cursor),
    CHECK (last_applied_cursor <= last_received_cursor),
    CHECK (last_received_cursor <= last_server_cursor),
    CHECK (bootstrap_complete = 0 OR bootstrap_cursor IS NOT NULL)
) WITHOUT ROWID;

-- Latest locally applied representation of a cloud record. This is separate
-- from LocalOnly finance tables and may only be changed in the same SQLite
-- transaction that advances cloud_sync_state.last_applied_cursor.
CREATE TABLE cloud_sync_records (
    cloud_user_id INTEGER NOT NULL,
    device_id TEXT NOT NULL,
    record_kind TEXT NOT NULL CHECK (record_kind IN (
        'transaction',
        'budget_allocation',
        'budget_reminder_schedule',
        'budget_threshold_rule',
        'emi_account',
        'emi_installment'
    )),
    record_id TEXT NOT NULL CHECK (
        length(record_id) = 36 AND record_id = lower(record_id)
        AND record_id <> '00000000-0000-0000-0000-000000000000'
    ),
    revision INTEGER NOT NULL CHECK (revision > 0),
    is_deleted INTEGER NOT NULL DEFAULT 0 CHECK (is_deleted IN (0, 1)),
    payload BLOB NULL,
    source_cursor INTEGER NOT NULL CHECK (source_cursor >= 0),
    updated_at_unix INTEGER NOT NULL CHECK (updated_at_unix >= 0),
    PRIMARY KEY (cloud_user_id, device_id, record_kind, record_id),
    FOREIGN KEY (cloud_user_id, device_id)
        REFERENCES cloud_sync_state (cloud_user_id, device_id) ON DELETE CASCADE,
    CHECK (
        (is_deleted = 0 AND payload IS NOT NULL AND length(payload) BETWEEN 1 AND 16384)
        OR
        (is_deleted = 1 AND payload IS NULL)
    )
) WITHOUT ROWID;

CREATE INDEX idx_cloud_sync_records_cursor
    ON cloud_sync_records (cloud_user_id, device_id, source_cursor);

-- Durable outbound operations. A leased operation is retried after its lease
-- expires; the same operation UUID and exact bytes/fingerprint are retained.
-- Successful outcomes are applied locally before the outbox row is deleted.
CREATE TABLE cloud_sync_outbox (
    outbox_id INTEGER PRIMARY KEY AUTOINCREMENT,
    cloud_user_id INTEGER NOT NULL CHECK (cloud_user_id > 0),
    device_id TEXT NOT NULL,
    operation_id TEXT NOT NULL CHECK (
        length(operation_id) = 36 AND operation_id = lower(operation_id)
        AND operation_id <> '00000000-0000-0000-0000-000000000000'
    ),
    record_kind TEXT NOT NULL CHECK (record_kind IN (
        'transaction',
        'budget_allocation',
        'budget_reminder_schedule',
        'budget_threshold_rule',
        'emi_account',
        'emi_installment'
    )),
    record_id TEXT NOT NULL CHECK (
        length(record_id) = 36 AND record_id = lower(record_id)
        AND record_id <> '00000000-0000-0000-0000-000000000000'
    ),
    operation_kind TEXT NOT NULL CHECK (operation_kind IN ('create', 'update', 'delete')),
    expected_revision INTEGER NULL CHECK (expected_revision IS NULL OR expected_revision > 0),
    origin_device_id TEXT NOT NULL CHECK (
        length(origin_device_id) = 36 AND origin_device_id = lower(origin_device_id)
        AND origin_device_id <> '00000000-0000-0000-0000-000000000000'
    ),
    client_created_at_unix INTEGER NOT NULL CHECK (client_created_at_unix >= 0),
    payload BLOB NOT NULL CHECK (length(payload) <= 16384),
    request_fingerprint BLOB NOT NULL CHECK (length(request_fingerprint) = 32),
    status TEXT NOT NULL DEFAULT 'pending'
        CHECK (status IN ('pending', 'leased', 'blocked')),
    attempt_count INTEGER NOT NULL DEFAULT 0 CHECK (attempt_count >= 0),
    available_at_unix INTEGER NOT NULL CHECK (available_at_unix >= 0),
    lease_token TEXT NULL CHECK (lease_token IS NULL OR length(lease_token) = 36),
    lease_until_unix INTEGER NULL CHECK (lease_until_unix IS NULL OR lease_until_unix >= 0),
    last_error_code TEXT NULL CHECK (
        last_error_code IS NULL OR length(CAST(last_error_code AS BLOB)) <= 64
    ),
    created_at_unix INTEGER NOT NULL CHECK (created_at_unix >= 0),
    updated_at_unix INTEGER NOT NULL CHECK (updated_at_unix >= created_at_unix),
    UNIQUE (cloud_user_id, operation_id),
    CHECK (origin_device_id = device_id),
    FOREIGN KEY (cloud_user_id, device_id)
        REFERENCES cloud_sync_state (cloud_user_id, device_id) ON DELETE CASCADE,
    CHECK (
        (operation_kind = 'create' AND expected_revision IS NULL AND length(payload) > 0)
        OR
        (operation_kind = 'update' AND expected_revision IS NOT NULL AND length(payload) > 0)
        OR
        (operation_kind = 'delete' AND expected_revision IS NOT NULL AND length(payload) = 0)
    ),
    CHECK (
        (status = 'leased' AND lease_token IS NOT NULL AND lease_until_unix IS NOT NULL)
        OR
        (status <> 'leased' AND lease_token IS NULL AND lease_until_unix IS NULL)
    )
);

CREATE INDEX idx_cloud_sync_outbox_ready
    ON cloud_sync_outbox
       (cloud_user_id, device_id, status, available_at_unix, outbox_id);

CREATE INDEX idx_cloud_sync_outbox_record_order
    ON cloud_sync_outbox
       (cloud_user_id, device_id, record_kind, record_id, outbox_id);

-- Durable inbound page staging. Applying an inbox row, upserting its replica
-- record, advancing last_applied_cursor and deleting the inbox row must happen
-- in one SQLite transaction. Replayed pages are deduplicated by cursor.
CREATE TABLE cloud_sync_inbox (
    cloud_user_id INTEGER NOT NULL CHECK (cloud_user_id > 0),
    device_id TEXT NOT NULL,
    cursor INTEGER NOT NULL CHECK (cursor > 0),
    record_kind TEXT NOT NULL CHECK (record_kind IN (
        'transaction',
        'budget_allocation',
        'budget_reminder_schedule',
        'budget_threshold_rule',
        'emi_account',
        'emi_installment'
    )),
    record_id TEXT NOT NULL CHECK (
        length(record_id) = 36 AND record_id = lower(record_id)
        AND record_id <> '00000000-0000-0000-0000-000000000000'
    ),
    revision INTEGER NOT NULL CHECK (revision > 0),
    changed_at_unix INTEGER NOT NULL CHECK (changed_at_unix >= 0),
    origin_device_id TEXT NOT NULL CHECK (
        length(origin_device_id) = 36 AND origin_device_id = lower(origin_device_id)
        AND origin_device_id <> '00000000-0000-0000-0000-000000000000'
    ),
    content_kind TEXT NOT NULL CHECK (content_kind IN ('upsert', 'tombstone')),
    payload BLOB NULL,
    received_at_unix INTEGER NOT NULL CHECK (received_at_unix >= 0),
    PRIMARY KEY (cloud_user_id, device_id, cursor),
    FOREIGN KEY (cloud_user_id, device_id)
        REFERENCES cloud_sync_state (cloud_user_id, device_id) ON DELETE CASCADE,
    CHECK (
        (content_kind = 'upsert'
            AND payload IS NOT NULL
            AND length(payload) BETWEEN 1 AND 16384)
        OR
        (content_kind = 'tombstone' AND payload IS NULL)
    )
) WITHOUT ROWID;

CREATE INDEX idx_cloud_sync_inbox_record
    ON cloud_sync_inbox
       (cloud_user_id, device_id, record_kind, record_id, cursor);
