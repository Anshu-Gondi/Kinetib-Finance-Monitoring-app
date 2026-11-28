//! PostgreSQL CloudSync repositories.
//!
//! Each repository derives account ownership from its trusted caller and uses
//! compile-time checked SQLx macros. Transport code must authenticate a cloud
//! session before calling into this module.

mod conflicts;
mod journal;
pub mod operations;
mod payload;

use kinetib_sync_domain::OperationValidationError;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum SyncOperationRepositoryError {
    #[error("synchronization database operation failed")]
    Database(#[from] sqlx::Error),
    #[error("authenticated cloud principal is invalid")]
    InvalidPrincipal,
    #[error("synchronization operation is invalid")]
    InvalidOperation(#[from] OperationValidationError),
    #[error("cloud device is missing or revoked")]
    DeviceNotAuthorized,
    #[error("database synchronization cursor or revision overflowed")]
    NumericOverflow,
    #[error("stored synchronization outcome is invalid")]
    InvalidStoredOutcome,
    #[error("stored synchronized record is invalid")]
    InvalidStoredRecord,
    #[error("synchronization conflict invariant failed")]
    InvalidConflict,
    #[error("current record revision has no usable committed cursor")]
    JournalHistoryUnavailable,
    #[error("synchronized record changed outside the locked operation transaction")]
    ConcurrentMutationInvariant,
}
