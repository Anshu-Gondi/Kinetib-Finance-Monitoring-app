//! Bounded, database-independent IPC DTOs.

pub mod auth;
pub mod budget;
pub mod cloud_sync;
pub mod feedback;
pub mod transaction;

pub use auth::{
    AuthSession, CloudDeviceRevocationResult, GoogleAuthChallenge, IdentityProvider, LoginResult,
    LogoutResult, SessionStatus, StorageMode,
};
pub use budget::{
    BudgetPage, BudgetRecord, CreateBudgetRequest, DeleteBudgetRequest, DeleteBudgetResult,
    UpdateBudgetRequest,
};
pub use cloud_sync::{
    CloudDeviceSummary, CloudStatusResponse, LocalOnlyTransitionResponse,
    RegisterCloudDeviceRequest, RegisterCloudDeviceResponse, SyncChangePage,
    SyncConflictResolutionResponse, SyncCursorAcknowledgement, SyncOperationStatusResponse,
    SyncOperationsResponse, SynchronizationReadyResponse,
};
pub use feedback::FeedbackStatusResponse;
pub use transaction::{
    CreateTransactionRequest, DeleteTransactionResult, FieldChange, RecurringFrequency,
    TransactionPage, TransactionReceiptData, TransactionRecord, UpdateTransactionRequest,
};
