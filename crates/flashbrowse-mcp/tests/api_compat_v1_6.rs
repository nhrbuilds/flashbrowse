//! v1.6 API compatibility for the MCP surface.
//!
//! These assertions are behavioural, not just shape checks: a future change that
//! renames a tool, drops an argument, or changes a default has to break this
//! test. The compile-time checks at the bottom stay because they pin the
//! signatures the v1.6 callers were written against.

use std::future::Future;

use flashbrowse_core::{BrowserEngine, ResourcePolicy, SessionConfig};
use flashbrowse_mcp::{call_tool, serve, serve_stdio, McpError, SessionHandle, ToolResult};
use serde_json::Value;
use tokio::io::{duplex, AsyncBufReadExt, AsyncWriteExt, BufReader};

/// Every tool name the v1.6 MCP surface exposed.
const V1_6_TOOLS: &[&str] = &[
    "browser_act",
    "browser_console",
    "browser_contexts",
    "browser_downloads",
    "browser_emulate",
    "browser_evaluate",
    "browser_extract_markdown",
    "browser_fill_form",
    "browser_navigate",
    "browser_network",
    "browser_open",
    "browser_pdf",
    "browser_route",
    "browser_screenshot",
    "browser_storage_state",
    "browser_tabs",
    "browser_upload",
    "browser_wait_for",
];

fn assert_serve_future<F>(_: F)
where
    F: Future<Output = Result<(), McpError>>,
{
}

fn assert_tool_future<F>(_: F)
where
    F: Future<Output = Result<ToolResult, McpError>>,
{
}

fn tool_names(tools: &[Value]) -> Vec<String> {
    let mut names: Vec<String> = tools
        .iter()
        .filter_map(|tool| tool.get("name").and_then(Value::as_str))
        .map(str::to_string)
        .collect();
    names.sort();
    names
}

#[test]
fn tool_definitions_keep_the_v1_6_tool_set() {
    let tools = flashbrowse_mcp::tool_definitions();
    // The v1.6 tools must all still be there. Later releases may add tools,
    // so this is a subset check: a new tool is allowed, a renamed or dropped
    // one is a breaking change.
    let names = tool_names(&tools);
    for expected in V1_6_TOOLS {
        assert!(
            names.iter().any(|name| name == expected),
            "the v1.6 tool '{expected}' is gone; renaming or dropping a tool is a breaking change"
        );
    }

    let open = tools
        .iter()
        .find(|tool| tool.get("name").and_then(Value::as_str) == Some("browser_open"))
        .expect("browser_open must exist");
    let schema = open.get("inputSchema").expect("browser_open inputSchema");
    assert_eq!(
        schema
            .get("required")
            .and_then(Value::as_array)
            .map(Vec::len),
        Some(1),
        "browser_open must require exactly one argument: {schema}"
    );
    assert_eq!(
        schema
            .get("required")
            .and_then(Value::as_array)
            .and_then(|r| r.first())
            .and_then(Value::as_str),
        Some("url")
    );
    let properties = schema
        .get("properties")
        .and_then(Value::as_object)
        .expect("browser_open properties");
    for key in ["url", "text_only", "resource_policy"] {
        assert!(
            properties.contains_key(key),
            "browser_open lost the '{key}' argument"
        );
    }
}

#[test]
fn v1_6_defaults_are_unchanged() {
    let config = SessionConfig::default();
    assert_eq!(
        config.engine,
        BrowserEngine::Chrome,
        "Chrome CDP must stay the default engine"
    );
    assert_eq!(
        config.resource_policy,
        ResourcePolicy::AgentDefault,
        "agent-default must stay the default resource policy"
    );
    assert!(config.cdp_url.is_none());
    assert!(config.chrome_path.is_none());
}

/// Send one JSON-RPC line and await the next response line as JSON.
async fn roundtrip<W, R>(client_out: &mut W, client_lines: &mut R, frame: Value) -> Value
where
    W: AsyncWriteExt + Unpin,
    R: AsyncBufReadExt + Unpin,
{
    client_out
        .write_all(frame.to_string().as_bytes())
        .await
        .expect("write frame");
    client_out.write_all(b"\n").await.expect("write newline");
    client_out.flush().await.expect("flush");
    let mut line = String::new();
    client_lines
        .read_line(&mut line)
        .await
        .expect("read response");
    assert!(!line.is_empty(), "empty response (EOF?)");
    let value: Value = serde_json::from_str(line.trim()).expect("stdout must be JSON");
    assert_eq!(value.get("jsonrpc").and_then(Value::as_str), Some("2.0"));
    value
}

/// Drive the real server over in-memory pipes: `initialize` and `tools/list`
/// need no browser, so this proves the protocol surface without one.
#[tokio::test]
async fn served_tool_list_matches_v1_6() {
    let (server_in, mut client_out) = duplex(64 * 1024);
    let (server_out, client_in) = duplex(64 * 1024);
    let mut client_lines = BufReader::new(client_in);

    let server = tokio::spawn(async move {
        serve(server_in, server_out, SessionConfig::default())
            .await
            .expect("serve");
    });

    let init = roundtrip(
        &mut client_out,
        &mut client_lines,
        serde_json::json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": "2025-06-18",
                "capabilities": {},
                "clientInfo": {"name": "api-compat"}
            }
        }),
    )
    .await;
    assert!(init.get("error").is_none(), "initialize failed: {init}");
    assert_eq!(
        init.pointer("/result/serverInfo/name")
            .and_then(Value::as_str),
        Some("flashbrowse")
    );

    let listed = roundtrip(
        &mut client_out,
        &mut client_lines,
        serde_json::json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/list",
            "params": {}
        }),
    )
    .await;
    assert!(listed.get("error").is_none(), "tools/list failed: {listed}");
    let tools = listed
        .pointer("/result/tools")
        .and_then(Value::as_array)
        .expect("tools array");
    let names = tool_names(tools);
    for expected in V1_6_TOOLS {
        assert!(
            names.iter().any(|name| name == expected),
            "the served tool '{expected}' is gone; the v1.6 tool set changed"
        );
    }

    server.abort();
}

#[tokio::test]
async fn legacy_mcp_entry_points_compile() {
    let config = SessionConfig::default();
    assert_serve_future(serve(tokio::io::empty(), tokio::io::sink(), config.clone()));
    assert_serve_future(serve_stdio(config.clone()));

    let handle: SessionHandle = std::sync::Arc::new(tokio::sync::Mutex::new(
        flashbrowse_mcp::tools::SessionManager::new(),
    ));
    assert_tool_future(call_tool(
        "browser_open",
        &serde_json::Value::Null,
        &handle,
        &config,
    ));
}
