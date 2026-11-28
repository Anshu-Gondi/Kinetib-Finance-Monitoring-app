//! Shared synchronization identities, revision rules and bounded change data.
//!
//! The domain is storage- and transport-independent. Cloud ownership is always
//! derived from the authenticated server session; a client operation carries a
//! device identity, never a caller-selected account ID.

mod change;
mod conflict;
mod cursor;
mod operation;
mod record;
mod revision;

pub use change::{ChangeContent, SyncChange, SyncChangeError};
pub use conflict::{
    ConflictId, ConflictReason, ConflictResolution, SyncConflict, SyncConflictError,
};
pub use cursor::{ChangeCursor, CursorError};
pub use operation::{
    OperationFingerprint, OperationId, OperationKind, OperationRejectionCode,
    OperationValidationError, SyncOperation, SyncOperationOutcome, SyncOperationResult,
};
pub use record::{
    RecordId, RecordKey, RecordKeyError, RecordKind, SyncPayload, SyncPayloadError,
    MAX_SYNC_PAYLOAD_BYTES,
};
pub use revision::{Revision, RevisionError};
