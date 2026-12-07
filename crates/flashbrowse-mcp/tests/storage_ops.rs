//! The cookie and web storage tools.
//!
//! The tools answer with the storage state as data, never with a tree, and
//! a bad argument is refused rather than guessed.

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
<p id="note">hello</p>
</body></html>"##;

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
    let head = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        PAGE.len()
    );
    let _ = stream.write_all(head.as_bytes());
    let _ = stream.write_all(PAGE.as_bytes());
}

fn handle() -> SessionHandle {
    Arc::new(tokio::sync::Mutex::new(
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

fn failed(result: &ToolResult) -> bool {
    result.is_error.unwrap_or(false)
}

async fn call(handle: &SessionHandle, name: &str, arguments: Value) -> ToolResult {
    call_tool(name, &arguments, handle, &SessionConfig::default())
        .await
        .expect("tool call")
}

fn report_of(result: &ToolResult) -> Value {
    serde_json::from_str(text_of(result).trim()).expect("a report")
}

/// A cookie can be set, read, deleted and cleared through the tool.
#[tokio::test]
async fn the_cookie_tool_covers_every_operation() {
    if flashbrowse_cdp::test_support::skip_no_chrome() {
        return;
    }
    let (url, _stop) = start_server();
    let handle = handle();
    let opened = call(&handle, "browser_open", serde_json::json!({ "url": url })).await;
    assert!(!failed(&opened), "{}", text_of(&opened));

    let set = call(
        &handle,
        "browser_cookies",
        serde_json::json!({ "action": "set", "name": "fb_mcp", "value": "one" }),
    )
    .await;
    assert!(!failed(&set), "{}", text_of(&set));

    let got = call(
        &handle,
        "browser_cookies",
        serde_json::json!({ "action": "get", "name": "fb_mcp" }),
    )
    .await;
    assert!(!failed(&got), "{}", text_of(&got));
    let report = report_of(&got);
    let cookie = report.get("cookie").expect("a cookie");
    assert_eq!(cookie.get("value").and_then(Value::as_str), Some("one"));
    assert!(
        cookie.get("domain").is_some(),
        "the domain must be reported"
    );

    let listed = call(
        &handle,
        "browser_cookies",
        serde_json::json!({ "action": "list" }),
    )
    .await;
    assert!(!failed(&listed), "{}", text_of(&listed));
    let report = report_of(&listed);
    let cookies = report
        .get("cookies")
        .and_then(Value::as_array)
        .expect("cookies");
    assert!(
        cookies
            .iter()
            .any(|cookie| cookie.get("name").and_then(Value::as_str) == Some("fb_mcp")),
        "the cookie must be listed: {cookies:?}"
    );

    let deleted = call(
        &handle,
        "browser_cookies",
        serde_json::json!({ "action": "delete", "name": "fb_mcp" }),
    )
    .await;
    assert!(!failed(&deleted), "{}", text_of(&deleted));

    let cleared = call(
        &handle,
        "browser_cookies",
        serde_json::json!({ "action": "clear" }),
    )
    .await;
    assert!(!failed(&cleared), "{}", text_of(&cleared));
}

/// The web storage tool covers both areas and every operation.
#[tokio::test]
async fn the_web_storage_tool_covers_every_operation() {
    if flashbrowse_cdp::test_support::skip_no_chrome() {
        return;
    }
    let (url, _stop) = start_server();
    let handle = handle();
    let opened = call(&handle, "browser_open", serde_json::json!({ "url": url })).await;
    assert!(!failed(&opened), "{}", text_of(&opened));

    let set = call(
        &handle,
        "browser_web_storage",
        serde_json::json!({ "area": "local", "action": "set", "key": "k", "value": "v" }),
    )
    .await;
    assert!(!failed(&set), "{}", text_of(&set));

    let got = call(
        &handle,
        "browser_web_storage",
        serde_json::json!({ "area": "local", "action": "get", "key": "k" }),
    )
    .await;
    assert!(!failed(&got), "{}", text_of(&got));
    assert_eq!(
        report_of(&got).get("value").and_then(Value::as_str),
        Some("v")
    );

    let listed = call(
        &handle,
        "browser_web_storage",
        serde_json::json!({ "area": "local", "action": "list" }),
    )
    .await;
    assert!(!failed(&listed), "{}", text_of(&listed));
    let listed_report = report_of(&listed);
    let entries = listed_report
        .get("entries")
        .and_then(Value::as_array)
        .expect("entries");
    assert_eq!(entries.len(), 1);

    let session_set = call(
        &handle,
        "browser_web_storage",
        serde_json::json!({ "area": "session", "action": "set", "key": "k", "value": "s" }),
    )
    .await;
    assert!(!failed(&session_set), "{}", text_of(&session_set));

    let deleted = call(
        &handle,
        "browser_web_storage",
        serde_json::json!({ "area": "local", "action": "delete", "key": "k" }),
    )
    .await;
    assert!(!failed(&deleted), "{}", text_of(&deleted));

    let cleared = call(
        &handle,
        "browser_web_storage",
        serde_json::json!({ "area": "local", "action": "clear" }),
    )
    .await;
    assert!(!failed(&cleared), "{}", text_of(&cleared));
}

/// A bad argument is refused, never guessed.
#[tokio::test]
async fn a_bad_storage_argument_is_refused() {
    if flashbrowse_cdp::test_support::skip_no_chrome() {
        return;
    }
    let (url, _stop) = start_server();
    let handle = handle();
    let opened = call(&handle, "browser_open", serde_json::json!({ "url": url })).await;
    assert!(!failed(&opened), "{}", text_of(&opened));

    let outcome = call_tool(
        "browser_cookies",
        &serde_json::json!({ "action": "set", "name": "x", "value": "y", "same_site": "sideways" }),
        &handle,
        &SessionConfig::default(),
    )
    .await;
    assert!(outcome.is_err(), "a bad same_site must be refused");

    let outcome = call_tool(
        "browser_cookies",
        &serde_json::json!({ "action": "dance" }),
        &handle,
        &SessionConfig::default(),
    )
    .await;
    assert!(outcome.is_err(), "an unknown action must be refused");

    let outcome = call_tool(
        "browser_web_storage",
        &serde_json::json!({ "area": "cookies", "action": "list" }),
        &handle,
        &SessionConfig::default(),
    )
    .await;
    assert!(outcome.is_err(), "an unknown area must be refused");
}

/// A cookie value never reaches the metrics trail.
#[tokio::test]
async fn a_cookie_value_stays_out_of_the_metrics_trail() {
    if flashbrowse_cdp::test_support::skip_no_chrome() {
        return;
    }
    let (url, _stop) = start_server();
    let handle = handle();
    let opened = call(&handle, "browser_open", serde_json::json!({ "url": url })).await;
    assert!(!failed(&opened), "{}", text_of(&opened));

    let secret = "fb_secret_value_9f3c";
    let set = call(
        &handle,
        "browser_cookies",
        serde_json::json!({
            "action": "set",
            "name": "fb_secret",
            "value": secret
        }),
    )
    .await;
    assert!(!failed(&set), "{}", text_of(&set));

    let trail = flashbrowse_core::observability::metrics_path();
    let Ok(text) = std::fs::read_to_string(&trail) else {
        return;
    };
    assert!(
        !text.contains(secret),
        "the cookie value must not reach the metrics trail"
    );
}
