//! Physically separate, opt-in CloudSync SQLite storage.
//!
//! This crate has no dependency on `kinetib_db_local` and never opens, attaches,
//! or reads the LocalOnly database. CloudSync data is local-first in this
//! database: the current local record and its durable outbox operation commit
//! in the same SQLite transaction. Consent is absent by default.

mod consent;
mod inbox;
mod outbox;

use kinetib_sync_domain::RecordKind;
use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions, SqliteSynchronous};
use sqlx::SqlitePool;
use std::path::Path;
use std::time::Duration;
use thiserror::Error;
use uuid::Uuid;

pub use consent::{
    CloudSyncConsent, ConsentAuditEvent, ConsentChange, ConsentStatus, QueueAuthorizationEvent,
};
pub use inbox::{InboxApplyResult, InboxState};
pub use outbox::{EnqueueDisposition, LeasedOperation, LocalSyncRecord};

/// The only resource budget enforced directly by this database crate.
/// Payloads sent through the current protocol are further limited to 6 KiB.
pub const MAX_OUTBOX_OPERATION_PAYLOAD_BYTES: usize = 6 * 1024;
pub const SQLITE_PAGE_CACHE_KIB: i64 = 64;
pub const SQLITE_STATEMENT_CACHE_CAPACITY: usize = 32;
pub const SQLITE_COMMAND_BUFFER_CAPACITY: usize = 8;
pub const SQLITE_ROW_BUFFER_CAPACITY: usize = 2;
pub const MAX_LEASE_SECONDS: i64 = 15 * 60;
/// A single operation is never retried indefinitely. Exhausted rows are blocked
/// and require an explicit recovery/reconciliation action.
pub const MAX_OUTBOX_ATTEMPTS: i64 = 32;
/// Durable backlog cap per account/device. At 6 KiB per operation this bounds
/// queued payload bytes to approximately 3 MiB, excluding SQLite row overhead.
pub const MAX_OUTBOX_OPERATIONS: i64 = 512;
/// The staging side is deliberately small because each change may contain up
/// to 16 KiB. The caller must apply before requesting more pages.
pub const MAX_INBOX_STAGED_CHANGES: i64 = 16;

/// Consent scope bit 0: transactions.
pub const CLOUD_SCOPE_TRANSACTIONS: u64 = 1 << 0;
/// Consent scope bit 1: budgets, reminders and threshold rules.
pub const CLOUD_SCOPE_BUDGETS: u64 = 1 << 1;
/// Consent scope bit 2: EMI records (reserved for Phase 6).
pub const CLOUD_SCOPE_EMI: u64 = 1 << 2;
/// EMI is deliberately not grantable until its Phase 6 domain and repositories exist.
pub const CLOUD_SCOPE_SUPPORTED_MASK: u64 = CLOUD_SCOPE_TRANSACTIONS | CLOUD_SCOPE_BUDGETS;

#[derive(Debug, Error)]
pub enum CloudSyncLocalDbError {
    #[error("CloudSync database path is invalid")]
    InvalidPath,
    #[error("CloudSync device identity is invalid")]
    InvalidDeviceIdentity,
    #[error("CloudSync database belongs to another installation")]
    DeviceIdentityMismatch,
    #[error("refusing to open a LocalOnly database as CloudSync storage")]
    LocalOnlyDatabaseRejected,
    #[error("CloudSync database operation failed")]
    Database(#[source] sqlx::Error),
    #[error("CloudSync database directory could not be created")]
    Directory(#[source] std::io::Error),
    #[error("CloudSync database migration failed")]
    Migration(String),
    #[error("explicit CloudSync consent is required")]
    ConsentRequired,
    #[error("requested record type is outside the user's CloudSync consent scope")]
    ConsentScopeDenied,
    #[error("CloudSync consent or policy input is invalid")]
    InvalidConsent,
    #[error("operation identity was reused with different immutable content")]
    IdempotencyKeyReuse,
    #[error("operation or record state is invalid")]
    InvalidOperation,
    #[error("the record already exists or does not exist")]
    RecordStateConflict,
    #[error("an earlier operation for this record must complete first")]
    RecordHasPendingOperation,
    #[error("the operation lease is no longer owned by this worker")]
    LeaseLost,
    #[error("no eligible operation is ready")]
    NoReadyOperation,
    #[error("durable synchronization queue is at its configured capacity")]
    QueueAtCapacity,
    #[error("cursor sequence is invalid or contains a gap")]
    CursorOutOfOrder,
    #[error("a replayed cursor contains different change data")]
    CursorReplayMismatch,
    #[error("incoming record revision did not advance")]
    RevisionDidNotAdvance,
    #[error("requested acknowledgement exceeds the locally applied cursor")]
    AcknowledgementBeyondApplied,
    #[error("numeric value exceeds the SQLite storage range")]
    NumericOverflow,
}

#[derive(Clone)]
pub struct CloudSyncLocalDbContext {
    pub(crate) pool: SqlitePool,
    device_id: Uuid,
}

impl CloudSyncLocalDbContext {
    /// Opens the CloudSync-only SQLite file.
    ///
    /// `device_id` must come from the trusted kernel's stable installation
    /// identity. It is injected rather than loaded from `kinetib_db_local`, so
    /// this crate has no compile-time or runtime dependency on LocalOnly.
    pub async fn connect(
        path: impl AsRef<Path>,
        device_id: Uuid,
    ) -> Result<Self, CloudSyncLocalDbError> {
        let path = path.as_ref();
        if path.as_os_str().is_empty() || !path.is_absolute() || device_id.is_nil() {
            return Err(if device_id.is_nil() {
                CloudSyncLocalDbError::InvalidDeviceIdentity
            } else {
                CloudSyncLocalDbError::InvalidPath
            });
        }
        if matches!(path.to_str(), Some(":memory:" | "sqlite::memory:")) {
            return Err(CloudSyncLocalDbError::InvalidPath);
        }
        match std::fs::symlink_metadata(path) {
            Ok(metadata) if metadata.file_type().is_symlink() || !metadata.is_file() => {
                return Err(CloudSyncLocalDbError::InvalidPath);
            }
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(CloudSyncLocalDbError::Directory(error)),
        }
        if let Some(parent) = path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
        {
            tokio::fs::create_dir_all(parent)
                .await
                .map_err(CloudSyncLocalDbError::Directory)?;
        }

        #[cfg(unix)]
        {
            use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
            let file = std::fs::OpenOptions::new()
                .create(true)
                .write(true)
                .truncate(false)
                .mode(0o600)
                .open(path)
                .map_err(CloudSyncLocalDbError::Directory)?;
            drop(file);
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
                .map_err(CloudSyncLocalDbError::Directory)?;
        }

        // SQLite serializes writers regardless of pool size. A single
        // connection and a 64 KiB SQLite page-cache target bound this database
        // layer's page cache. This is NOT a claim that the whole process, SQLx,
        // SQLite WAL buffers or Rust heap fit inside a 64 KiB CPU cache.
        let options = SqliteConnectOptions::new()
            .filename(path)
            .create_if_missing(true)
            .foreign_keys(true)
            .journal_mode(SqliteJournalMode::Wal)
            .synchronous(SqliteSynchronous::Full)
            .busy_timeout(Duration::from_secs(5))
            .pragma("cache_size", "-64")
            .statement_cache_capacity(SQLITE_STATEMENT_CACHE_CAPACITY)
            .command_buffer_size(SQLITE_COMMAND_BUFFER_CAPACITY)
            .row_buffer_size(SQLITE_ROW_BUFFER_CAPACITY);

        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .min_connections(1)
            .connect_with(options)
            .await
            .map_err(CloudSyncLocalDbError::Database)?;

        // A caller must not be able to accidentally point this context at the
        // LocalOnly file. Check before applying even the CloudSync migration.
        let local_only_tables: i64 = sqlx::query_scalar!(
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' \
             AND name IN ('local_users', 'transactions', 'budget_allocations', \
                          'budget_reminder_schedules', 'budget_threshold_rules', \
                          'local_installation_identity')"
        )
        .fetch_one(&pool)
        .await
        .map_err(CloudSyncLocalDbError::Database)?;
        if local_only_tables != 0 {
            return Err(CloudSyncLocalDbError::LocalOnlyDatabaseRejected);
        }

        sqlx::migrate!("./migrations")
            .run(&pool)
            .await
            .map_err(|error| CloudSyncLocalDbError::Migration(error.to_string()))?;

        let device_id_text = device_id.to_string();
        let created_at_unix = unix_now()?;
        sqlx::query!(
            "INSERT INTO cloud_sync_device_identity (singleton_id, device_id, created_at_unix) \
             VALUES (1, ?1, ?2) ON CONFLICT(singleton_id) DO NOTHING",
            device_id_text,
            created_at_unix
        )
        .execute(&pool)
        .await
        .map_err(CloudSyncLocalDbError::Database)?;

        let persisted: String = sqlx::query_scalar!(
            "SELECT device_id FROM cloud_sync_device_identity WHERE singleton_id = 1"
        )
        .fetch_one(&pool)
        .await
        .map_err(CloudSyncLocalDbError::Database)?;
        let persisted = Uuid::parse_str(&persisted)
            .map_err(|_| CloudSyncLocalDbError::InvalidDeviceIdentity)?;
        if persisted != device_id {
            return Err(CloudSyncLocalDbError::DeviceIdentityMismatch);
        }

        let cache_size: Option<i64> = sqlx::query_scalar!("PRAGMA cache_size")
            .fetch_one(&pool)
            .await
            .map_err(CloudSyncLocalDbError::Database)?;
        if cache_size != Some(-(SQLITE_PAGE_CACHE_KIB)) {
            return Err(CloudSyncLocalDbError::InvalidPath);
        }

        Ok(Self { pool, device_id })
    }

    pub fn device_id(&self) -> Uuid {
        self.device_id
    }

    pub async fn foreign_key_check(&self) -> Result<bool, CloudSyncLocalDbError> {
        let violations: i64 = sqlx::query_scalar!("SELECT COUNT(*) FROM pragma_foreign_key_check")
            .fetch_one(&self.pool)
            .await
            .map_err(CloudSyncLocalDbError::Database)?;
        Ok(violations == 0)
    }
}

pub(crate) const fn required_scope_mask(kind: RecordKind) -> u64 {
    match kind {
        RecordKind::Transaction => CLOUD_SCOPE_TRANSACTIONS,
        RecordKind::BudgetAllocation
        | RecordKind::BudgetReminderSchedule
        | RecordKind::BudgetThresholdRule => CLOUD_SCOPE_BUDGETS,
        RecordKind::EmiAccount | RecordKind::EmiInstallment => CLOUD_SCOPE_EMI,
    }
}

pub(crate) async fn active_consent_scope(
    transaction: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    cloud_user_id: i64,
    device_id: &str,
) -> Result<u64, CloudSyncLocalDbError> {
    let scope: Option<i64> = sqlx::query_scalar!(
        "SELECT data_scope_mask FROM cloud_sync_consent \
         WHERE cloud_user_id = ?1 AND device_id = ?2 AND consent_status = 'granted'",
        cloud_user_id,
        device_id
    )
    .fetch_optional(&mut **transaction)
    .await
    .map_err(CloudSyncLocalDbError::Database)?;
    let scope = scope.ok_or(CloudSyncLocalDbError::ConsentRequired)?;
    u64::try_from(scope).map_err(|_| CloudSyncLocalDbError::InvalidConsent)
}

pub(crate) async fn ensure_record_scope(
    transaction: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    cloud_user_id: i64,
    device_id: &str,
    kind: RecordKind,
) -> Result<(), CloudSyncLocalDbError> {
    let scope = active_consent_scope(transaction, cloud_user_id, device_id).await?;
    let required = required_scope_mask(kind);
    if scope & required == 0 {
        return Err(CloudSyncLocalDbError::ConsentScopeDenied);
    }
    Ok(())
}

pub(crate) fn validate_account_id(cloud_user_id: i64) -> Result<(), CloudSyncLocalDbError> {
    if cloud_user_id <= 0 {
        return Err(CloudSyncLocalDbError::InvalidOperation);
    }
    Ok(())
}

pub(crate) fn unix_now() -> Result<i64, CloudSyncLocalDbError> {
    let value = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(|_| CloudSyncLocalDbError::InvalidPath)?
        .as_secs();
    i64::try_from(value).map_err(|_| CloudSyncLocalDbError::NumericOverflow)
}

#[cfg(test)]
mod tests;
