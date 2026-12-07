//! The `browser_mouse` tool, end to end over the MCP protocol.
//!
//! The tool takes coordinates, so the interesting part is not the plumbing
//! but the argument handling: a bad action, a missing coordinate and a drag
//! without a destination must all fail loudly instead of being silently
//! ignored.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use flashbrowse_core::SessionConfig;
use flashbrowse_mcp::{call_tool, SessionHandle, ToolResult};
use serde_json::Value;

const PAGE: &str = r##"<!doctype html>
<html><body style="margin:0">
<button id="target" style="position:absolute;left:40px;top:60px;width:200px;height:60px"
  onclick="this.textContent='HIT'">Target</button>
<button id="pop" style="position:absolute;left:40px;top:160px;width:200px;height:60px"
  onclick="window.open('/popup.html','_blank')">Open Popup</button>
<button id="ask" style="position:absolute;left:40px;top:260px;width:200px;height:60px"
  onclick="if (confirm('Sure?')) this.textContent='CONFIRMED'">Ask</button>
</body></html>"##;

/// The page the popup button opens.
const POPUP: &str = r##"<!doctype html>
<html><body><h1>POPUP OPENED</h1></body></html>"##;

fn start_server() -> (String, Arc<AtomicBool>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    listener.set_nonblocking(true).expect("nonblocking");
    let port = listener.local_addr().expect("addr").port();
    let stop = Arc::new(AtomicBool::new(false));
    let stop_flag = stop.clone();
    std::thread::spawn(move || {
        while !stop_flag.load(Ordering::Relaxed) {
            match listener.accept() {
                Ok((stream, _)) => {
                    std::thread::spawn(move || serve(stream));
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(_) => break,
            }
        }
    });
    (format!("http://127.0.0.1:{port}/"), stop)
}

fn serve(mut stream: std::net::TcpStream) {
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_read_timeout(Some(Duration::from_secs(10)));
    let mut buf = [0u8; 4096];
    let mut req = String::new();
    loop {
        let n = match stream.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(_) => break,
        };
        req.push_str(&String::from_utf8_lossy(&buf[..n]));
        if req.contains("\r\n\r\n") || req.contains("\n\n") {
            break;
        }
    }
    if req.is_empty() {
        return;
    }
    let body = if req.contains("/popup.html") {
        POPUP
    } else {
        PAGE
    };
    let head = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    let _ = stream.write_all(head.as_bytes());
    let _ = stream.write_all(body.as_bytes());
}

fn handle() -> SessionHandle {
    std::sync::Arc::new(tokio::sync::Mutex::new(
        flashbrowse_mcp::tools::SessionManager::new(),
    ))
}

fn text_of(result: &ToolResult) -> String {
    result
        .content
        .iter()
        .filter_map(|block| block.get("text").and_then(Value::as_str))
        .collect::<Vec<_>>()
        .join("\n")
}

/// True when the tool reported an error.
fn failed(result: &ToolResult) -> bool {
    result.is_error.unwrap_or(false)
}

/// The tool must be advertised with its coordinate contract.
#[test]
fn browser_mouse_is_advertised() {
    let tools = flashbrowse_mcp::tool_definitions();
    let tool = tools
        .iter()
        .find(|tool| tool.get("name").and_then(Value::as_str) == Some("browser_mouse"))
        .expect("browser_mouse must be listed");
    let schema = tool.get("inputSchema").expect("inputSchema");
    let required = schema
        .get("required")
        .and_then(Value::as_array)
        .expect("required");
    for key in ["action", "x", "y"] {
        assert!(
            required.iter().any(|r| r.as_str() == Some(key)),
            "browser_mouse must require '{key}': {schema}"
        );
    }
    let properties = schema
        .get("properties")
        .and_then(Value::as_object)
        .expect("properties");
    for key in [
        "action", "x", "y", "to_x", "to_y", "delta_x", "delta_y", "button",
    ] {
        assert!(
            properties.contains_key(key),
            "browser_mouse lost the '{key}' argument"
        );
    }
}

/// A live click at viewport coordinates must reach the element there.
#[tokio::test]
async fn a_coordinate_click_reaches_the_element_there() {
    if flashbrowse_cdp::test_support::skip_no_chrome() {
        return;
    }
    let (url, _stop) = start_server();
    let handle = handle();
    let config = SessionConfig::default();

    let opened = call_tool(
        "browser_open",
        &serde_json::json!({"url": url}),
        &handle,
        &config,
    )
    .await
    .expect("browser_open");
    assert!(!failed(&opened), "browser_open failed: {opened:?}");

    let clicked = call_tool(
        "browser_mouse",
        &serde_json::json!({"action": "click", "x": 100, "y": 90}),
        &handle,
        &config,
    )
    .await
    .expect("browser_mouse");
    assert!(!failed(&clicked), "browser_mouse failed: {clicked:?}");
    assert!(
        text_of(&clicked).contains("HIT"),
        "the click must have hit the button: {}",
        text_of(&clicked)
    );
}

/// Bad arguments must fail loudly.
#[tokio::test]
async fn bad_mouse_arguments_fail_loudly() {
    let handle = handle();
    let config = SessionConfig::default();

    // An unknown action. The schema pins the action names, so this is
    // rejected before the handler ever runs.
    let bad_action = call_tool(
        "browser_mouse",
        &serde_json::json!({"action": "wiggle", "x": 1, "y": 1}),
        &handle,
        &config,
    )
    .await;
    assert!(
        bad_action.is_err(),
        "an unknown mouse action must be rejected: {bad_action:?}"
    );

    // A missing coordinate is rejected by the schema.
    let missing_y = call_tool(
        "browser_mouse",
        &serde_json::json!({"action": "click", "x": 1}),
        &handle,
        &config,
    )
    .await;
    assert!(
        missing_y.is_err(),
        "a missing 'y' must be rejected: {missing_y:?}"
    );

    // A drag without a destination.
    let no_destination = call_tool(
        "browser_mouse",
        &serde_json::json!({"action": "drag", "x": 1, "y": 1}),
        &handle,
        &config,
    )
    .await;
    assert!(
        no_destination.is_err(),
        "a drag without 'to_x' must be rejected: {no_destination:?}"
    );

    // A coordinate that is not a number.
    let not_a_number = call_tool(
        "browser_mouse",
        &serde_json::json!({"action": "click", "x": "left", "y": 1}),
        &handle,
        &config,
    )
    .await;
    assert!(
        not_a_number.is_err(),
        "a non-numeric coordinate must be rejected: {not_a_number:?}"
    );
}

/// Without a session the tool must say so instead of launching one.
#[tokio::test]
async fn mouse_without_a_session_says_so() {
    let handle = handle();
    let config = SessionConfig::default();
    let result = call_tool(
        "browser_mouse",
        &serde_json::json!({"action": "click", "x": 1, "y": 1}),
        &handle,
        &config,
    )
    .await
    .expect("browser_mouse");
    assert!(failed(&result), "expected an error: {result:?}");
    assert!(
        text_of(&result).contains("browser_open"),
        "the error must point at browser_open: {}",
        text_of(&result)
    );
}

/// A coordinate click that opens a popup must focus the popup, exactly like
/// a click on an action id does.
#[tokio::test]
async fn a_coordinate_click_that_opens_a_popup_focuses_the_popup() {
    if flashbrowse_cdp::test_support::skip_no_chrome() {
        return;
    }
    let (url, _stop) = start_server();
    let handle = handle();
    let config = SessionConfig::default();

    call_tool(
        "browser_open",
        &serde_json::json!({"url": url}),
        &handle,
        &config,
    )
    .await
    .expect("browser_open");

    let clicked = call_tool(
        "browser_mouse",
        &serde_json::json!({"action": "click", "x": 100, "y": 190}),
        &handle,
        &config,
    )
    .await
    .expect("browser_mouse");
    assert!(!failed(&clicked), "browser_mouse failed: {clicked:?}");
    assert!(
        text_of(&clicked).contains("POPUP OPENED"),
        "the popup must be the active page: {}",
        text_of(&clicked)
    );
}

/// A coordinate click that raises a dialog must report how the dialog was
/// handled.
#[tokio::test]
async fn a_coordinate_click_that_raises_a_dialog_reports_it() {
    if flashbrowse_cdp::test_support::skip_no_chrome() {
        return;
    }
    let (url, _stop) = start_server();
    let handle = handle();
    let config = SessionConfig::default();

    call_tool(
        "browser_open",
        &serde_json::json!({"url": url}),
        &handle,
        &config,
    )
    .await
    .expect("browser_open");

    let clicked = call_tool(
        "browser_mouse",
        &serde_json::json!({
            "action": "click",
            "x": 100,
            "y": 290,
            "dialog_action": "accept"
        }),
        &handle,
        &config,
    )
    .await
    .expect("browser_mouse");
    assert!(!failed(&clicked), "browser_mouse failed: {clicked:?}");
    assert!(
        text_of(&clicked).contains("handled JavaScript confirm dialog"),
        "the dialog must be reported: {}",
        text_of(&clicked)
    );
    assert!(
        text_of(&clicked).contains("CONFIRMED"),
        "the accepted dialog must let the handler run: {}",
        text_of(&clicked)
    );
}
