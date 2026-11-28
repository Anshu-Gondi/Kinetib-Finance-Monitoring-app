#!/usr/bin/env python3
"""SQLite-only Phase 5.3 migration/isolation regression checks.

Uses only Python's standard library. Rust repository behavior is covered by
kinetib_db_sync_local's async unit tests and must also be cargo-tested.
"""

from __future__ import annotations

import sqlite3
import tempfile
import uuid
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
LOCAL_MIGRATIONS = ROOT / "kinetib_db_local" / "migrations"
SYNC_MIGRATIONS = ROOT / "kinetib_db_sync_local" / "migrations"


def apply_migrations(connection: sqlite3.Connection, directory: Path) -> None:
    for migration in sorted(directory.glob("*.sql")):
        connection.executescript(migration.read_text(encoding="utf-8"))


def test_localonly_quarantines_without_dropping_legacy_data() -> None:
    connection = sqlite3.connect(":memory:")
    connection.execute("PRAGMA foreign_keys = ON")
    for migration in sorted(LOCAL_MIGRATIONS.glob("000[1-6]_*.sql")):
        connection.executescript(migration.read_text(encoding="utf-8"))

    device_id = str(uuid.uuid4())
    operation_id = str(uuid.uuid4())
    record_id = str(uuid.uuid4())
    lease_token = str(uuid.uuid4())
    connection.execute(
        "INSERT INTO local_installation_identity VALUES (1, ?, 100)",
        (device_id,),
    )
    connection.execute(
        """INSERT INTO cloud_sync_state
           (cloud_user_id, device_id, last_received_cursor, last_applied_cursor,
            last_acknowledged_cursor, last_server_cursor, sync_enabled,
            created_at_unix, updated_at_unix)
           VALUES (9, ?, 0, 0, 0, 0, 1, 100, 100)""",
        (device_id,),
    )
    connection.execute(
        """INSERT INTO cloud_sync_records
           (cloud_user_id, device_id, record_kind, record_id, revision,
            is_deleted, payload, source_cursor, updated_at_unix)
           VALUES (9, ?, 'transaction', ?, 1, 0, x'7b7d', 0, 100)""",
        (device_id, record_id),
    )
    connection.execute(
        """INSERT INTO cloud_sync_outbox
           (cloud_user_id, device_id, operation_id, record_kind, record_id,
            operation_kind, expected_revision, origin_device_id,
            client_created_at_unix, payload, request_fingerprint, status,
            attempt_count, available_at_unix, lease_token, lease_until_unix,
            created_at_unix, updated_at_unix)
           VALUES (9, ?, ?, 'transaction', ?, 'create', NULL, ?, 100,
                   x'7b7d', zeroblob(32), 'leased', 1, 100, ?, 200, 100, 100)""",
        (device_id, operation_id, record_id, device_id, lease_token),
    )
    connection.execute(
        """INSERT INTO cloud_sync_inbox
           (cloud_user_id, device_id, cursor, record_kind, record_id, revision,
            changed_at_unix, origin_device_id, content_kind, payload, received_at_unix)
           VALUES (9, ?, 1, 'transaction', ?, 1, 100, ?, 'upsert', x'7b7d', 100)""",
        (device_id, record_id, device_id),
    )

    migration_7 = LOCAL_MIGRATIONS / "0007_quarantine_legacy_cloud_sync.sql"
    connection.executescript(migration_7.read_text(encoding="utf-8"))

    sync_enabled = connection.execute(
        "SELECT sync_enabled FROM legacy_cloud_sync_state WHERE cloud_user_id = 9"
    ).fetchone()[0]
    outbox = connection.execute(
        """SELECT status, lease_token, lease_until_unix, last_error_code
           FROM legacy_cloud_sync_outbox WHERE operation_id = ?""",
        (operation_id,),
    ).fetchone()
    records = connection.execute(
        "SELECT COUNT(*) FROM legacy_cloud_sync_records WHERE cloud_user_id = 9"
    ).fetchone()[0]
    inbox = connection.execute(
        "SELECT COUNT(*) FROM legacy_cloud_sync_inbox WHERE cloud_user_id = 9"
    ).fetchone()[0]
    active_tables = connection.execute(
        """SELECT COUNT(*) FROM sqlite_master WHERE type = 'table'
           AND name IN ('cloud_sync_state', 'cloud_sync_records',
                        'cloud_sync_outbox', 'cloud_sync_inbox')"""
    ).fetchone()[0]

    assert sync_enabled == 0
    assert outbox == ("blocked", None, None, "legacy_store_quarantined")
    assert records == 1 and inbox == 1
    assert active_tables == 0
    assert connection.execute("PRAGMA foreign_key_check").fetchall() == []
    connection.close()


def test_cloudsync_file_is_separate_and_requires_explicit_consent() -> None:
    connection = sqlite3.connect(":memory:")
    connection.execute("PRAGMA foreign_keys = ON")
    apply_migrations(connection, SYNC_MIGRATIONS)

    local_only_tables = connection.execute(
        """SELECT COUNT(*) FROM sqlite_master WHERE type = 'table'
           AND name IN ('local_users', 'transactions', 'budget_allocations')"""
    ).fetchone()[0]
    assert local_only_tables == 0

    device_id = str(uuid.uuid4())
    operation_id = str(uuid.uuid4())
    record_id = str(uuid.uuid4())
    connection.execute(
        "INSERT INTO cloud_sync_device_identity VALUES (1, ?, 100)",
        (device_id,),
    )

    try:
        connection.execute(
            """INSERT INTO cloud_sync_consent
               (cloud_user_id, device_id, consent_status, policy_version,
                data_scope_mask, granted_at_unix, revoked_at_unix, updated_at_unix)
               VALUES (5, ?, 'granted', 'policy-emi', 4, 100, NULL, 100)""",
            (device_id,),
        )
    except sqlite3.IntegrityError:
        pass
    else:
        raise AssertionError("Phase 6 EMI scope must not be grantable in Phase 5.3")

    try:
        connection.execute(
            """INSERT INTO cloud_sync_state
               (cloud_user_id, device_id, created_at_unix, updated_at_unix)
               VALUES (5, ?, 100, 100)""",
            (device_id,),
        )
    except sqlite3.IntegrityError as error:
        assert "cloud_sync_consent_required" in str(error)
    else:
        raise AssertionError("sync state was created without consent")

    connection.execute(
        """INSERT INTO cloud_sync_consent
           (cloud_user_id, device_id, consent_status, policy_version,
            data_scope_mask, granted_at_unix, revoked_at_unix, updated_at_unix)
           VALUES (5, ?, 'granted', 'policy-v1', 1, 100, NULL, 100)""",
        (device_id,),
    )
    assert connection.execute(
        "SELECT COUNT(*) FROM cloud_sync_consent_events WHERE cloud_user_id = 5"
    ).fetchone()[0] == 1
    connection.execute(
        """INSERT INTO cloud_sync_state
           (cloud_user_id, device_id, created_at_unix, updated_at_unix)
           VALUES (5, ?, 100, 100)""",
        (device_id,),
    )
    connection.execute(
        """INSERT INTO cloud_sync_outbox
           (cloud_user_id, device_id, operation_id, record_kind, record_id,
            operation_kind, expected_revision, origin_device_id,
            client_created_at_unix, payload, request_fingerprint,
            available_at_unix, created_at_unix, updated_at_unix)
           VALUES (5, ?, ?, 'transaction', ?, 'create', NULL, ?, 100,
                   x'7b7d', zeroblob(32), 100, 100, 100)""",
        (device_id, operation_id, record_id, device_id),
    )

    # A low-level SQL caller cannot insert a kind that the user did not select.
    try:
        connection.execute(
            """INSERT INTO cloud_sync_outbox
               (cloud_user_id, device_id, operation_id, record_kind, record_id,
                operation_kind, expected_revision, origin_device_id,
                client_created_at_unix, payload, request_fingerprint,
                available_at_unix, created_at_unix, updated_at_unix)
               VALUES (5, ?, ?, 'budget_allocation', ?, 'create', NULL, ?, 100,
                       x'7b7d', zeroblob(32), 100, 100, 100)""",
            (device_id, str(uuid.uuid4()), str(uuid.uuid4()), device_id),
        )
    except sqlite3.IntegrityError as error:
        assert "cloud_sync_consent_or_scope_required" in str(error)
    else:
        raise AssertionError("out-of-scope budget operation was inserted")

    connection.execute(
        "UPDATE cloud_sync_outbox SET status = 'paused_consent' WHERE cloud_user_id = 5 AND operation_id = ?",
        (operation_id,),
    )
    connection.execute(
        """INSERT INTO cloud_sync_queue_authorizations
           (cloud_user_id, device_id, policy_version, data_scope_mask,
            released_operation_count, authorized_at_unix)
           VALUES (5, ?, 'policy-v1', 1, 1, 105)""",
        (device_id,),
    )
    try:
        connection.execute(
            "UPDATE cloud_sync_queue_authorizations SET released_operation_count = 0 WHERE cloud_user_id = 5"
        )
    except sqlite3.IntegrityError as error:
        assert "append_only" in str(error)
    else:
        raise AssertionError("queue authorization audit must be immutable")

    connection.execute(
        "UPDATE cloud_sync_consent SET consent_status = 'revoked', revoked_at_unix = 110, updated_at_unix = 110 WHERE cloud_user_id = 5 AND device_id = ?",
        (device_id,),
    )
    status = connection.execute(
        "SELECT status FROM cloud_sync_outbox WHERE cloud_user_id = 5 AND operation_id = ?",
        (operation_id,),
    ).fetchone()[0]
    assert status == "paused_consent", "direct SQL revocation must pause outstanding uploads"
    try:
        connection.execute(
            "UPDATE cloud_sync_outbox SET status = 'leased', lease_token = ?, lease_until_unix = 200 WHERE cloud_user_id = 5 AND operation_id = ?",
            (str(uuid.uuid4()), operation_id),
        )
    except sqlite3.IntegrityError as error:
        assert "cloud_sync_consent_or_scope_required" in str(error)
    else:
        raise AssertionError("outbox lease was allowed after consent revocation")

    # A later low-level re-grant must not silently resume the quarantined row.
    connection.execute(
        "UPDATE cloud_sync_consent SET consent_status = 'granted', revoked_at_unix = NULL, updated_at_unix = 120 WHERE cloud_user_id = 5 AND device_id = ?",
        (device_id,),
    )
    status = connection.execute(
        "SELECT status FROM cloud_sync_outbox WHERE cloud_user_id = 5 AND operation_id = ?",
        (operation_id,),
    ).fetchone()[0]
    assert status == "paused_consent"

    try:
        connection.execute(
            "UPDATE cloud_sync_consent_events SET event_kind = 'revoked' WHERE event_id = 1"
        )
    except sqlite3.IntegrityError as error:
        assert "append_only" in str(error)
    else:
        raise AssertionError("consent audit event was mutable")

    assert connection.execute(
        "SELECT COUNT(*) FROM cloud_sync_consent_events WHERE cloud_user_id = 5"
    ).fetchone()[0] == 3
    assert connection.execute(
        "SELECT released_operation_count FROM cloud_sync_queue_authorizations WHERE cloud_user_id = 5"
    ).fetchone()[0] == 1

    # Persistent queues have hard per-device row limits, with DB triggers as
    # the final guard against concurrent or lower-level writers.
    for _ in range(511):
        connection.execute(
            """INSERT INTO cloud_sync_outbox
               (cloud_user_id, device_id, operation_id, record_kind, record_id,
                operation_kind, expected_revision, origin_device_id,
                client_created_at_unix, payload, request_fingerprint,
                available_at_unix, created_at_unix, updated_at_unix)
               VALUES (5, ?, ?, 'transaction', ?, 'create', NULL, ?, 130,
                       x'7b7d', zeroblob(32), 130, 130, 130)""",
            (device_id, str(uuid.uuid4()), str(uuid.uuid4()), device_id),
        )
    try:
        connection.execute(
            """INSERT INTO cloud_sync_outbox
               (cloud_user_id, device_id, operation_id, record_kind, record_id,
                operation_kind, expected_revision, origin_device_id,
                client_created_at_unix, payload, request_fingerprint,
                available_at_unix, created_at_unix, updated_at_unix)
               VALUES (5, ?, ?, 'transaction', ?, 'create', NULL, ?, 130,
                       x'7b7d', zeroblob(32), 130, 130, 130)""",
            (device_id, str(uuid.uuid4()), str(uuid.uuid4()), device_id),
        )
    except sqlite3.IntegrityError as error:
        assert "cloud_sync_queue_at_capacity" in str(error)
    else:
        raise AssertionError("outbox cap did not apply")

    for cursor in range(1, 17):
        connection.execute(
            """INSERT INTO cloud_sync_inbox
               (cloud_user_id, device_id, cursor, record_kind, record_id,
                revision, changed_at_unix, origin_device_id, content_kind,
                payload, received_at_unix)
               VALUES (5, ?, ?, 'transaction', ?, 1, 130, ?, 'upsert', x'7b7d', 130)""",
            (device_id, cursor, str(uuid.uuid4()), device_id),
        )
    try:
        connection.execute(
            """INSERT INTO cloud_sync_inbox
               (cloud_user_id, device_id, cursor, record_kind, record_id,
                revision, changed_at_unix, origin_device_id, content_kind,
                payload, received_at_unix)
               VALUES (5, ?, 17, 'transaction', ?, 1, 130, ?, 'upsert', x'7b7d', 130)""",
            (device_id, str(uuid.uuid4()), device_id),
        )
    except sqlite3.IntegrityError as error:
        assert "cloud_sync_queue_at_capacity" in str(error)
    else:
        raise AssertionError("inbox cap did not apply")

    assert connection.execute("PRAGMA foreign_key_check").fetchall() == []
    connection.close()


def main() -> None:
    test_localonly_quarantines_without_dropping_legacy_data()
    print("PASS: LocalOnly migration preserves and quarantines legacy CloudSync rows.")
    test_cloudsync_file_is_separate_and_requires_explicit_consent()
    print("PASS: CloudSync schema is isolated and rejects implicit consent.")
    print("PASS: EMI scope remains disabled until Phase 6.")
    print("PASS: explicit queued-upload authorization is append-only.")
    print("PASS: revocation/scope changes pause queued work at the SQL layer.")
    print("PASS: outbox and inbox enforce durable queue capacity limits.")
    print("PASS: SQLite foreign-key checks and append-only consent audit.")


if __name__ == "__main__":
    main()
