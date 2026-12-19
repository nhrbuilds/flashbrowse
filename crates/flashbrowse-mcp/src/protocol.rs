//! MCP wire types (JSON-RPC 2.0 + MCP 2025-06-18).

use serde::{Deserialize, Serialize};
use serde_json::Value;

const LATEST_VERSION: &str = "2025-06-18";

/// Supported protocol versions (highest first).
pub const SUPPORTED_VERSIONS: &[&str] = &[LATEST_VERSION, "2025-03-26", "2024-11-05"];

/// Negotiate the highest mutually supported version.
///
/// A client that names a version we do not speak is answered with the
/// latest version we do speak, which is what the MCP handshake says. A
/// client that names something that is not a version at all gets an
/// explicit error instead: a silent downgrade would hide a broken client.
pub fn negotiate(client_version: Option<&str>) -> Result<String, String> {
    match client_version {
        None => Ok(LATEST_VERSION.to_string()),
        Some(version) => {
            if SUPPORTED_VERSIONS.contains(&version) {
                return Ok(version.to_string());
            }
            if !is_protocol_version(version) {
                return Err(format!(
                    "'{version}' is not an MCP protocol version (expected a date like {LATEST_VERSION})"
                ));
            }
            // A well formed version we do not know yet: the client is newer
            // than the server, so the server answers with what it speaks.
            Ok(LATEST_VERSION.to_string())
        }
    }
}

/// Whether a string has the shape of an MCP protocol version.
///
/// The MCP versions are dates, so a value that is not a date was never a
/// version and must not be negotiated with.
pub fn is_protocol_version(value: &str) -> bool {
    let bytes = value.as_bytes();
    bytes.len() == 10
        && bytes.get(4) == Some(&b'-')
        && bytes.get(7) == Some(&b'-')
        && bytes.iter().enumerate().all(|(index, byte)| match index {
            4 | 7 => true,
            _ => byte.is_ascii_digit(),
        })
}

/// Incoming JSON-RPC request/notification (`id` absent = notification).
#[derive(Debug, Deserialize)]
pub struct JsonRpcRequest {
    #[serde(default)]
    pub jsonrpc: Option<String>,
    #[serde(default)]
    pub id: Option<Value>,
    pub method: String,
    #[serde(default)]
    pub params: Option<Value>,
}

impl JsonRpcRequest {
    /// `true` when this is a notification (no `id` → never respond).
    pub(crate) fn is_notification(&self) -> bool {
        self.id.is_none()
    }
}

/// Outgoing JSON-RPC success response.
#[derive(Debug, Serialize)]
pub struct JsonRpcResult {
    pub jsonrpc: String,
    pub id: Value,
    pub result: Value,
}

/// Outgoing JSON-RPC error response.
#[derive(Debug, Serialize)]
pub struct JsonRpcErrorResponse {
    pub jsonrpc: String,
    pub id: Value,
    pub error: JsonRpcError,
}

/// JSON-RPC error object.
#[derive(Debug, Serialize)]
pub struct JsonRpcError {
    pub code: i64,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
}

impl JsonRpcError {
    pub fn new(code: i64, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            data: None,
        }
    }
}

/// Tool result payload (`{content, isError?}`). Content items are JSON:
/// `{"type":"text","text":...}` or `{"type":"image","data":...,"mimeType":"image/png"}`.
#[derive(Debug, Serialize)]
pub struct ToolResult {
    pub content: Vec<Value>,
    #[serde(skip_serializing_if = "Option::is_none", rename = "isError")]
    pub is_error: Option<bool>,
}

impl ToolResult {
    pub fn text(text: String) -> Self {
        Self {
            content: vec![serde_json::json!({"type": "text", "text": text})],
            is_error: None,
        }
    }

    pub fn error(message: String) -> Self {
        Self {
            content: vec![serde_json::json!({"type": "text", "text": message})],
            is_error: Some(true),
        }
    }

    pub fn image(data: String) -> Self {
        Self {
            content: vec![serde_json::json!({
                "type": "image",
                "data": data,
                "mimeType": "image/png"
            })],
            is_error: None,
        }
    }

    /// An image plus a text block describing it.
    ///
    /// Used by set-of-marks captures, where the picture carries numbered tags
    /// and the text block says what each number is.
    pub fn image_with_text(data: String, text: String) -> Self {
        Self {
            content: vec![
                serde_json::json!({
                    "type": "image",
                    "data": data,
                    "mimeType": "image/png"
                }),
                serde_json::json!({"type": "text", "text": text}),
            ],
            is_error: None,
        }
    }
}

/// MCP error type for transport/dispatch failures.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum McpError {
    #[error("parse error: {0}")]
    Parse(#[from] serde_json::Error),
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("invalid params: {0}")]
    InvalidParams(String),
    #[error("internal error: {0}")]
    Internal(String),
}

#[cfg(test)]
mod tests {
    use super::negotiate;

    #[test]
    fn negotiates_highest_mutual() {
        assert_eq!(
            negotiate(Some("2024-11-05")).expect("a supported version"),
            "2024-11-05"
        );
        assert_eq!(
            negotiate(Some("2025-06-18")).expect("a supported version"),
            "2025-06-18"
        );
        assert_eq!(
            negotiate(Some("2099-01-01")).expect("a newer version"),
            "2025-06-18"
        );
        assert_eq!(negotiate(None).expect("no version"), "2025-06-18");
    }

    #[test]
    fn a_value_that_is_not_a_version_is_refused() {
        let error = negotiate(Some("not-a-version")).expect_err("a bogus version");
        assert!(
            error.contains("not-a-version"),
            "the error must name the value, got {error}"
        );
    }

    #[test]
    fn a_version_of_the_wrong_shape_is_refused() {
        assert!(negotiate(Some("2025-6-18")).is_err());
        assert!(negotiate(Some("20250618")).is_err());
        assert!(negotiate(Some("")).is_err());
    }
}
