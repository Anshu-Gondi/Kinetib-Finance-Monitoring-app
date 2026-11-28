//! Resource bounds for one WebSocket application message. This is a separate
//! accounting boundary from the existing IPC frame and request-payload limits.

/// Maximum serialized WebSocket message body, excluding WebSocket framing.
pub const MAX_CLOUD_MESSAGE_BYTES: usize = 64 * 1024;
/// Maximum operations in one push batch. Encoded byte limits still apply.
pub const MAX_SYNC_OPERATIONS_PER_BATCH: usize = 8;
/// Maximum changes in one pull page. Encoded byte limits still apply.
pub const MAX_SYNC_CHANGES_PER_PAGE: usize = 32;
/// Maximum client build label.
pub const MAX_CLIENT_BUILD_BYTES: usize = 64;
/// Maximum transient bearer-token string accepted in an authentication message.
pub const MAX_BEARER_TOKEN_BYTES: usize = 4_096;

const _: () = {
    assert!(MAX_CLOUD_MESSAGE_BYTES >= 16 * 1024);
    assert!(MAX_SYNC_OPERATIONS_PER_BATCH > 0);
    assert!(MAX_SYNC_CHANGES_PER_PAGE > 0);
    assert!(MAX_BEARER_TOKEN_BYTES > 0);
};
