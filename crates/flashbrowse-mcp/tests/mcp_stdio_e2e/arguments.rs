//! The two keys a handler used to read without declaring them, driven end to
//! end: `http_auth` on `browser_open` and `filename` on both tree tools.

use super::*;

/// The base64 of "user:pass", which is what a basic auth header carries.
const CREDENTIALS: &str = "Basic dXNlcjpwYXNz";

#[tokio::test]
async fn http_auth_and_filename_work_and_refuse_a_wrong_type() {
    if flashbrowse_cdp::test_support::skip_no_chrome() {
        return;
    }
    let port = spawn_raw_http(|_path, head| {
        if head.contains(CREDENTIALS) {
            (
                "200 OK",
                "text/html; charset=utf-8",
                "<!doctype html><html><body><p>PROTECTED PAGE</p><button>Go</button></body></html>"
                    .to_string(),
            )
        } else {
            (
                "401 Unauthorized\r\nWWW-Authenticate: Basic realm=\"flashbrowse\"",
                "text/html; charset=utf-8",
                "<!doctype html><html><body><p>denied</p></body></html>".to_string(),
            )
        }
    });
    let url = format!("http://127.0.0.1:{port}/");
    let root = std::env::temp_dir().join(format!("fb-mcp-arguments-{}", std::process::id()));
    std::fs::create_dir_all(&root).unwrap();
    let config = SessionConfig {
        mcp_file_root: Some(root.clone()),
        ..SessionConfig::default()
    };

    let (server_in, mut client_out) = duplex(64 * 1024);
    let (server_out, client_in) = duplex(64 * 1024);
    let mut client_lines = BufReader::new(client_in);
    let server =
        tokio::spawn(async move { serve(server_in, server_out, config).await.expect("serve") });
    let resp = roundtrip(
        &mut client_out,
        &mut client_lines,
        serde_json::json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "e2e"}} }),
    )
    .await;
    assert!(resp.get("error").is_none(), "init error: {resp}");

    // Both keys are in the schema a caller reads.
    let resp = roundtrip(
        &mut client_out,
        &mut client_lines,
        serde_json::json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list", "params": {}}),
    )
    .await;
    let tools = resp["result"]["tools"].as_array().expect("tools");
    let schema_of = |name: &str| {
        tools
            .iter()
            .find(|tool| tool["name"] == name)
            .map(|tool| tool["inputSchema"].clone())
            .expect("tool")
    };
    assert_eq!(
        schema_of("browser_open")["properties"]["http_auth"]["type"],
        "object"
    );
    assert_eq!(
        schema_of("browser_open")["properties"]["filename"]["type"],
        "string"
    );
    assert_eq!(
        schema_of("browser_snapshot")["properties"]["filename"]["type"],
        "string"
    );

    // A wrong-typed password is refused by name, and never echoed.
    let resp = roundtrip(
        &mut client_out,
        &mut client_lines,
        serde_json::json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"browser_open","arguments":{"url": url, "http_auth": {"username": "user", "password": 31337}}}}),
    )
    .await;
    assert_eq!(resp["error"]["code"], -32602, "{resp}");
    let message = resp["error"]["message"].as_str().unwrap_or_default();
    assert!(message.contains("'http_auth.password'"), "{message}");
    assert!(
        !message.contains("31337"),
        "the password must not be echoed: {message}"
    );

    // The right credentials open the page, and the tree goes to the file.
    let resp = roundtrip(
        &mut client_out,
        &mut client_lines,
        serde_json::json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"browser_open","arguments":{"url": url, "http_auth": {"username": "user", "password": "pass"}, "filename": "opened.txt"}}}),
    )
    .await;
    assert_tool_ok(&resp);
    let summary = tool_text(&resp);
    assert!(summary.starts_with("tree written to"), "{summary}");
    let written = std::fs::read_to_string(root.join("trees").join("opened.txt"))
        .expect("browser_open wrote the tree");
    assert!(written.contains("PROTECTED PAGE"), "{written}");
    assert!(
        !summary.contains("PROTECTED PAGE"),
        "the tree went to the file: {summary}"
    );

    // browser_snapshot writes the same page the same way.
    let resp = roundtrip(
        &mut client_out,
        &mut client_lines,
        serde_json::json!({"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"browser_snapshot","arguments":{"filename": "again.txt"}}}),
    )
    .await;
    assert_tool_ok(&resp);
    let again = std::fs::read_to_string(root.join("trees").join("again.txt"))
        .expect("browser_snapshot wrote the tree");
    assert!(again.contains("PROTECTED PAGE"), "{again}");

    // A wrong-typed filename is refused by name, not dropped.
    let resp = roundtrip(
        &mut client_out,
        &mut client_lines,
        serde_json::json!({"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"name":"browser_snapshot","arguments":{"filename": 5}}}),
    )
    .await;
    assert_eq!(resp["error"]["code"], -32602, "{resp}");
    let message = resp["error"]["message"].as_str().unwrap_or_default();
    assert!(
        message.contains("'filename' must be a string, got a number 5"),
        "{message}"
    );

    drop(client_out);
    drop(client_lines);
    server.await.unwrap();
    let _ = std::fs::remove_dir_all(&root);
}

/// A section handle on the very first `browser_open` names a region of the
/// page about to load, so there is no earlier tree to check it against.
///
/// It used to be refused before the navigation because the session had no
/// tree yet, which made the first call on a fresh server impossible while the
/// CLI accepted the same flag.
#[tokio::test]
async fn a_first_open_accepts_a_section_handle() {
    if flashbrowse_cdp::test_support::skip_no_chrome() {
        return;
    }
    let page = "data:text/html,<html><body><nav><a href=%23top>Nav link</a></nav><main><p>MAIN-SECTION-TEXT</p></main></body></html>";
    let (server_in, mut client_out) = duplex(64 * 1024);
    let (server_out, client_in) = duplex(64 * 1024);
    let mut client_lines = BufReader::new(client_in);
    let server = tokio::spawn(async move {
        serve(server_in, server_out, SessionConfig::default())
            .await
            .expect("serve")
    });
    let resp = roundtrip(
        &mut client_out,
        &mut client_lines,
        serde_json::json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "e2e"}} }),
    )
    .await;
    assert!(resp.get("error").is_none(), "init error: {resp}");
    let resp = roundtrip(
        &mut client_out,
        &mut client_lines,
        serde_json::json!({"jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": {"name": "browser_open", "arguments": {"url": page, "section": "s2"}}}),
    )
    .await;
    assert_tool_ok(&resp);
    let text = tool_text(&resp);
    assert!(
        text.contains("MAIN-SECTION-TEXT"),
        "the first open must render the section it was given: {text}"
    );
    assert!(
        // The header line carries the URL, and the URL is the page source,
        // so the check is per tree line rather than against the whole text.
        !text
            .lines()
            .any(|line| line.trim_start().starts_with('[') && line.contains("Nav link")),
        "the section scope has to keep the other landmark out: {text}"
    );
    drop(client_out);
    let _ = server.await;
}
