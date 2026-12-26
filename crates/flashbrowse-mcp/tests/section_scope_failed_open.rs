//! After a failed navigation the session must not honour a section handle from
//! the previous tree.

use flashbrowse_core::SessionConfig;
use flashbrowse_mcp::{call_tool, SessionHandle, ToolResult};
use serde_json::json;

fn handle() -> SessionHandle {
    std::sync::Arc::new(tokio::sync::Mutex::new(
        flashbrowse_mcp::tools::SessionManager::new(),
    ))
}

fn text_of(result: &ToolResult) -> String {
    result
        .content
        .iter()
        .filter_map(|block| block.get("text").and_then(serde_json::Value::as_str))
        .collect::<Vec<_>>()
        .join("\n")
}

#[tokio::test]
async fn a_stale_section_is_refused_after_a_failed_open() {
    if flashbrowse_cdp::test_support::skip_no_chrome() {
        return;
    }
    let handle = handle();
    let config = SessionConfig::default();
    let good = "data:text/html,<html><body><nav aria-label='Primary'><a href='https://example.com'>Docs</a></nav><main><h1>Content</h1></main></body></html>";

    let opened = call_tool(
        "browser_open",
        &json!({ "url": good, "outline": true }),
        &handle,
        &config,
    )
    .await
    .expect("open");
    let text = text_of(&opened);
    assert!(
        text.contains("[s1]"),
        "expected an outline section handle:\n{text}"
    );

    let failed = call_tool(
        "browser_open",
        &json!({ "url": "http://127.0.0.1:1/not-listening" }),
        &handle,
        &config,
    )
    .await
    .expect("failed open rpc");
    assert_eq!(
        failed.is_error,
        Some(true),
        "failed navigation must be a tool error"
    );

    let refused = call_tool(
        "browser_snapshot",
        &json!({ "section": "s1" }),
        &handle,
        &config,
    )
    .await
    .expect("snapshot rpc");
    let refused_text = text_of(&refused);
    assert_eq!(refused.is_error, Some(true), "{refused_text}");
    assert!(
        refused_text.contains("no page tree"),
        "must refuse the stale section before acting:\n{refused_text}"
    );
}
