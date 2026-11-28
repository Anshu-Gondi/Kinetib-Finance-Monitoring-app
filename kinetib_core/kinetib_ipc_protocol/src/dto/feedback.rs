//! Feedback status DTOs exposed over the versioned IPC boundary.

use kinetib_feedback_domain::FeedbackStatus;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// Owner-scoped status lookup result. The server must return NotFound for an
/// unknown submission or one owned by another account to prevent enumeration.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FeedbackStatusResponse {
    pub submission_id: Uuid,
    pub status: FeedbackStatus,
}

impl FeedbackStatusResponse {
    pub fn is_well_formed(&self) -> bool {
        !self.submission_id.is_nil()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_wire_names_match_the_feedback_database_contract() {
        let cases = [
            (FeedbackStatus::New, "new"),
            (FeedbackStatus::Triaged, "triaged"),
            (FeedbackStatus::InProgress, "in_progress"),
            (FeedbackStatus::Resolved, "resolved"),
            (FeedbackStatus::Closed, "closed"),
        ];
        for (status, expected) in cases {
            assert_eq!(
                serde_json::to_string(&status).unwrap(),
                format!("\"{expected}\"")
            );
            assert_eq!(status.as_str(), expected);
        }
    }

    #[test]
    fn feedback_status_response_rejects_nil_submission_id() {
        let response = FeedbackStatusResponse {
            submission_id: Uuid::nil(),
            status: FeedbackStatus::New,
        };
        assert!(!response.is_well_formed());
    }
}
