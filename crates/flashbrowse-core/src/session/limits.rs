//! Size caps for the values a caller hands to a session.
//!
//! A value that is too large is refused before it reaches the browser
//! transport. The transport cannot carry such a value: it drops the request
//! without answering it, so the caller waits forever for a reply that never
//! comes. Refusing the value here turns that hang into an error that names
//! the limit and the refused size.

use super::CoreError;

/// The largest value the session accepts for a single request value.
///
/// The cap matches the line limit of the MCP transport (1 MiB), so a value
/// that passes this check still fits into one request frame.
pub const MAX_REQUEST_BYTES: usize = 1024 * 1024;

/// Refuse a value that is larger than [`MAX_REQUEST_BYTES`].
pub fn check_request_size(kind: &str, size: usize) -> Result<(), CoreError> {
    if size > MAX_REQUEST_BYTES {
        return Err(CoreError::RequestTooLarge {
            kind: kind.to_string(),
            size,
            limit: MAX_REQUEST_BYTES,
        });
    }
    Ok(())
}
