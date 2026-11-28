//! Versioned, transport-independent IPC message contract.
//!
//! Keep this crate limited to wire DTOs, envelopes, validation, and codecs.
//! It must not depend on application services, databases, UI frameworks, or
//! native compute engines.

pub mod codec;
pub mod command;
pub mod dto;
pub mod envelope;
pub mod error;
pub mod limits;
pub mod response;
pub mod validation;
pub mod version;

pub use codec::{decode_payload, encode_payload, CodecError};
pub use command::Command;
pub use dto::{
    BudgetPage, BudgetRecord, CloudDeviceRevocationResult, CloudDeviceSummary, CloudStatusResponse,
    CreateBudgetRequest, CreateTransactionRequest, DeleteBudgetRequest, DeleteBudgetResult,
    DeleteTransactionResult, FeedbackStatusResponse, FieldChange, GoogleAuthChallenge,
    LocalOnlyTransitionResponse, LoginResult, RecurringFrequency, RegisterCloudDeviceRequest,
    RegisterCloudDeviceResponse, SyncChangePage, SyncConflictResolutionResponse,
    SyncCursorAcknowledgement, SyncOperationStatusResponse, SyncOperationsResponse,
    SynchronizationReadyResponse, TransactionPage, TransactionReceiptData, TransactionRecord,
    UpdateBudgetRequest, UpdateTransactionRequest,
};
pub use envelope::{RequestEnvelope, ResponseEnvelope};
pub use error::{ErrorCode, IpcError};
pub use limits::*;
pub use response::ResponsePayload;
pub use validation::RequestValidationError;
pub use version::*;
pub mod frame;

pub use frame::{
    decode_frame_header, encode_frame_header, FrameHeaderError, FRAME_FORMAT_VERSION, FRAME_MAGIC,
};

pub mod auth_limits;

pub use dto::auth::{AuthSession, IdentityProvider, LogoutResult, SessionStatus, StorageMode};

pub use kinetib_feedback_domain::{
    DeviceClass, FeedbackCategory, FeedbackDiagnostics, FeedbackFeature, FeedbackPlatform,
    FeedbackReceipt, FeedbackStatus, FeedbackSubmissionRequest, FeedbackValidationError,
};

// Shared domain types carried by the IPC cloud-sync commands.
pub use kinetib_cloud_domain::{CloudDeviceClass, CloudDeviceId};
pub use kinetib_sync_domain::{
    ChangeCursor, ConflictId, ConflictResolution, OperationFingerprint, OperationId, SyncChange,
    SyncOperation, SyncOperationResult,
};
