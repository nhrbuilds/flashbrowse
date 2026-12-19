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
/// The cap is the size of the decoded value. The MCP transport carries a
/// larger frame, so a value of this size normally reaches the session and
/// is judged here. A value whose JSON encoding is longer than the frame
/// the transport carries is refused there instead, and that refusal names
/// the request it belongs to, so the caller is answered either way.
pub const MAX_REQUEST_BYTES: usize = 1024 * 1024;

/// The largest value one web storage entry may carry.
///
/// A browser holds far more than the one mebibyte an arbitrary expression is
/// held to, and a storage value is data rather than a script, so it gets a
/// limit of its own. The MCP transport still caps a request line at one
/// mebibyte, so a caller that goes through the server is bounded there and
/// is told so by the transport.
pub(crate) const MAX_STORAGE_VALUE_BYTES: usize = 8 * 1024 * 1024;

/// Refuse a web storage value that is larger than [`MAX_STORAGE_VALUE_BYTES`].
pub(crate) fn check_storage_value_size(size: usize) -> Result<(), CoreError> {
    if size > MAX_STORAGE_VALUE_BYTES {
        return Err(CoreError::RequestTooLarge {
            kind: "web storage value".to_string(),
            size,
            limit: MAX_STORAGE_VALUE_BYTES,
        });
    }
    Ok(())
}

/// Refuse a value that is larger than [`MAX_REQUEST_BYTES`].
pub(crate) fn check_request_size(kind: &str, size: usize) -> Result<(), CoreError> {
    if size > MAX_REQUEST_BYTES {
        return Err(CoreError::RequestTooLarge {
            kind: kind.to_string(),
            size,
            limit: MAX_REQUEST_BYTES,
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{
        check_request_size, check_storage_value_size, MAX_REQUEST_BYTES, MAX_STORAGE_VALUE_BYTES,
    };

    #[test]
    fn a_value_at_the_limit_is_accepted() {
        // The limit is the largest value that still fits, so the value
        // that is exactly the limit must pass.
        assert_eq!(MAX_REQUEST_BYTES, 1_048_576);
        assert!(check_request_size("fill text", MAX_REQUEST_BYTES).is_ok());
    }

    #[test]
    fn a_value_one_byte_over_the_limit_is_refused() {
        // One byte over the limit is one byte too large, and the error
        // names both the size and the limit.
        let size = MAX_REQUEST_BYTES.saturating_add(1);
        match check_request_size("fill text", size) {
            Err(crate::session::CoreError::RequestTooLarge { kind, size, limit }) => {
                assert_eq!(kind, "fill text");
                assert_eq!(size, 1_048_577);
                assert_eq!(limit, MAX_REQUEST_BYTES);
            }
            other => panic!("a value over the limit must be refused, got {other:?}"),
        }
    }

    #[test]
    fn a_storage_value_is_held_to_its_own_larger_limit() {
        // The limit an arbitrary expression is held to is smaller than what a
        // browser can store, so a storage value that fits the browser must
        // not be refused for the size of the mechanism it travels in. The
        // storage limit is the larger of the two by construction.
        assert!(check_storage_value_size(MAX_REQUEST_BYTES + 1).is_ok());
        match check_storage_value_size(MAX_STORAGE_VALUE_BYTES + 1) {
            Err(crate::session::CoreError::RequestTooLarge { kind, size, limit }) => {
                assert_eq!(kind, "web storage value");
                assert_eq!(size, MAX_STORAGE_VALUE_BYTES + 1);
                assert_eq!(limit, MAX_STORAGE_VALUE_BYTES);
            }
            other => panic!("a storage value over the limit must be refused, got {other:?}"),
        }
    }
}
