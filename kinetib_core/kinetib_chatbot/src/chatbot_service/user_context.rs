//! User financial context injection is disabled until a trusted application
//! service supplies an AI-context-authorized, typed financial snapshot.
//!
//! The former implementation queried transaction history and injected derived
//! financial figures into LLM prompts without a separate AI-context consent
//! check. Analytics consent and AI-provider context consent are independent.
//! Do not re-enable direct database reads here.

use sqlx::PgPool;

/// Compatibility entry point. It intentionally returns no account history.
/// A future implementation must accept a typed snapshot produced by the active
/// Kernel/application path after explicit AI-context consent is verified.
pub async fn get_user_context(_pool: &PgPool, _user_id: i64) -> String {
    String::new()
}

/// Formats an already-authorized context snapshot for the assistant prompt.
pub fn format_context_for_prompt(context: &str) -> String {
    if context.trim().is_empty() {
        return String::new();
    }
    format!(
        "\n\nHere is the user's explicitly authorized financial context. \
         Use only the supplied values when answering; do not infer missing figures:\n{}\n",
        context
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_context_is_not_injected() {
        assert!(format_context_for_prompt("  ").is_empty());
    }

    #[test]
    fn supplied_authorized_context_is_labeled_explicitly() {
        let formatted = format_context_for_prompt("Monthly income: 100000");
        assert!(formatted.contains("explicitly authorized"));
        assert!(formatted.contains("Monthly income: 100000"));
        assert!(formatted.contains("do not infer missing figures"));
    }
}
