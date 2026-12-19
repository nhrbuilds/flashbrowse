//! Framing and parameter validation of the MCP server.
//!
//! These three tests used to live in `flashbrowse-core` and made core depend on
//! this crate as a dev-dependency, which is a dependency cycle for publishing
//! (neither crate can be prepared for upload before the other exists). They
//! test the server in this crate, so they live here.

use serde_json::{json, Value};

#[tokio::test]
async fn malformed_tools_call_does_not_kill_the_server() {
    use flashbrowse_mcp::server::serve;
    use tokio::io::{duplex, AsyncBufReadExt, AsyncWriteExt, BufReader};

    let (server_in, mut client_out) = duplex(64 * 1024);
    let (server_out, client_in) = duplex(64 * 1024);
    let mut client_lines = BufReader::new(client_in);

    let server = tokio::spawn(async move {
        serve(
            server_in,
            server_out,
            flashbrowse_core::SessionConfig::default(),
        )
        .await
    });

    let mut send = async |frame: Value| -> Value {
        client_out
            .write_all(frame.to_string().as_bytes())
            .await
            .unwrap();
        client_out.write_all(b"\n").await.unwrap();
        client_out.flush().await.unwrap();
        let mut line = String::new();
        client_lines.read_line(&mut line).await.unwrap();
        serde_json::from_str(line.trim()).expect("valid JSON frame")
    };

    // initialize
    let r = send(json!({
        "jsonrpc": "2.0", "id": 1, "method": "initialize",
        "params": {"protocolVersion": "2025-06-18", "capabilities": {}}
    }))
    .await;
    assert!(r.get("result").is_some(), "init must succeed");

    // malformed tools/call (no params) -> JSON-RPC error, server survives
    let r = send(json!({"jsonrpc": "2.0", "id": 2, "method": "tools/call"})).await;
    assert_eq!(
        r.get("error")
            .and_then(|e| e.get("code"))
            .and_then(|c| c.as_i64()),
        Some(-32602),
        "malformed tools/call must return -32602"
    );

    // malformed tools/call (no name) -> JSON-RPC error
    let r = send(json!({
        "jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": {"arguments": {}}
    }))
    .await;
    assert_eq!(
        r.get("error")
            .and_then(|e| e.get("code"))
            .and_then(|c| c.as_i64()),
        Some(-32602)
    );

    // server is still alive
    let r = send(json!({"jsonrpc": "2.0", "id": 4, "method": "ping"})).await;
    assert!(
        r.get("error").is_none(),
        "server must survive malformed frames"
    );

    drop(client_out);
    drop(client_lines);
    let _ = server.await.expect("server task");
}

#[tokio::test]
async fn unknown_method_returns_method_not_found() {
    use flashbrowse_mcp::server::serve;
    use tokio::io::{duplex, AsyncBufReadExt, AsyncWriteExt, BufReader};

    let (server_in, mut client_out) = duplex(64 * 1024);
    let (server_out, client_in) = duplex(64 * 1024);
    let mut client_lines = BufReader::new(client_in);
    let server = tokio::spawn(async move {
        serve(
            server_in,
            server_out,
            flashbrowse_core::SessionConfig::default(),
        )
        .await
    });

    client_out
        .write_all(br#"{"jsonrpc":"2.0","id":1,"method":"does/not/exist","params":{}}"#)
        .await
        .unwrap();
    client_out.write_all(b"\n").await.unwrap();
    client_out.flush().await.unwrap();
    let mut line = String::new();
    client_lines.read_line(&mut line).await.unwrap();
    let v: Value = serde_json::from_str(line.trim()).unwrap();
    assert_eq!(
        v.get("error")
            .and_then(|e| e.get("code"))
            .and_then(|c| c.as_i64()),
        Some(-32601)
    );

    drop(client_out);
    drop(client_lines);
    let _ = server.await.expect("server task");
}

/// An invalid `resource_policy` must be rejected, not silently ignored.
///
/// The agent asked for a specific network policy; falling back to the
/// default would give it a different policy with no indication.
#[tokio::test]
async fn invalid_resource_policy_is_rejected() {
    use flashbrowse_mcp::server::serve;
    use tokio::io::{duplex, AsyncBufReadExt, AsyncWriteExt, BufReader};

    let (server_in, mut client_out) = duplex(64 * 1024);
    let (server_out, client_in) = duplex(64 * 1024);
    let mut client_lines = BufReader::new(client_in);
    let server = tokio::spawn(async move {
        serve(
            server_in,
            server_out,
            flashbrowse_core::SessionConfig::default(),
        )
        .await
    });

    // Handshake first - the server rejects tools/call before initialize.
    client_out
        .write_all(
            br#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"t","version":"1"}}}"#,
        )
        .await
        .unwrap();
    client_out.write_all(b"\n").await.unwrap();
    client_out.flush().await.unwrap();
    let mut line = String::new();
    client_lines.read_line(&mut line).await.unwrap();
    let _: Value = serde_json::from_str(line.trim()).unwrap();

    client_out
        .write_all(
            br#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"browser_open","arguments":{"url":"https://example.com","resource_policy":"bogus"}}}"#,
        )
        .await
        .unwrap();
    client_out.write_all(b"\n").await.unwrap();
    client_out.flush().await.unwrap();

    let mut line = String::new();
    client_lines.read_line(&mut line).await.unwrap();
    let v: Value = serde_json::from_str(line.trim()).unwrap();
    assert_eq!(
        v.get("error")
            .and_then(|e| e.get("code"))
            .and_then(|c| c.as_i64()),
        Some(-32602),
        "an invalid resource_policy must be an InvalidParams error: {v}"
    );

    drop(client_out);
    drop(client_lines);
    let _ = server.await.expect("server task");
}
