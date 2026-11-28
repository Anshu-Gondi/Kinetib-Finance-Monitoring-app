//! Cloud feedback application service.
//!
//! The service accepts the shared domain request, validates it, and delegates
//! persistence to the PostgreSQL repository. It is intentionally independent
//! of Axum, Slint, IPC and platform transports.

use crate::auth::AuthenticatedPrincipal;
use kinetib_db::feedback::{FeedbackRepository, FeedbackRepositoryError};
use kinetib_db::DbContext;
use kinetib_feedback_domain::{
    FeedbackReceipt, FeedbackStatus, FeedbackSubmissionRequest, FeedbackValidationError,
};
use thiserror::Error;
use uuid::Uuid;

#[derive(Clone)]
pub struct FeedbackService {
    repository: FeedbackRepository,
}

#[derive(Debug, Error)]
pub enum FeedbackServiceError {
    #[error(transparent)]
    Validation(#[from] FeedbackValidationError),
    #[error(transparent)]
    Persistence(#[from] FeedbackRepositoryError),
}

impl FeedbackService {
    pub fn new(db: &DbContext) -> Self {
        Self {
            repository: FeedbackRepository::new(db.pool.clone()),
        }
    }

    pub async fn submit(
        &self,
        principal: &AuthenticatedPrincipal,
        request: &FeedbackSubmissionRequest,
    ) -> Result<FeedbackReceipt, FeedbackServiceError> {
        let validated = request.validate()?;
        Ok(self
            .repository
            .submit(principal.user_id(), &validated)
            .await?)
    }

    /// Retrieves feedback status for the authenticated account.

    pub async fn get_status(
        &self,

        principal: &AuthenticatedPrincipal,

        submission_id: Uuid,
    ) -> Result<FeedbackStatus, FeedbackServiceError> {
        Ok(self
            .repository
            .get_status(principal.user_id(), submission_id)
            .await?)
    }
}
