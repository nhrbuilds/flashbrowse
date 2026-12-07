//! The network log, the bodies it can hand out, and the headers a caller
//! may not set.
//!
//! The rules under test are decided from the network log alone, so most of
//! them are checked without a browser. The browser test covers the path a
//! caller actually takes: list the log, fetch a body, ask for a body that
//! does not exist.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use flashbrowse_core::observability_session::{
    body_fetch_refusal, refused_browser_owned_header, refused_header_message, status_has_body,
    NetworkEntry,
};
use flashbrowse_core::SessionConfig;
use flashbrowse_mcp::{call_tool, SessionHandle, ToolResult};
use serde_json::Value;

const PAGE: &str = r##"<!doctype html>
<html><body><h1>network page</h1></body></html>"##;
const PAYLOAD: &str = "PAYLOAD-BODY";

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
    let (body, kind) = if req.starts_with("GET /data.txt") {
        (PAYLOAD.to_string(), "text/plain; charset=utf-8")
    } else {
        (PAGE.to_string(), "text/html; charset=utf-8")
    };
    let head = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    let _ = stream.write_all(head.as_bytes());
    let _ = stream.write_all(body.as_bytes());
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

fn entry(request_id: &str, status: Option<u16>, failed_request: bool, body: bool) -> NetworkEntry {
    NetworkEntry {
        request_id: request_id.to_string(),
        url: format!("http://example.test/{request_id}"),
        method: "GET".to_string(),
        resource_type: Some("Document".to_string()),
        status,
        failed: failed_request,
        error_text: None,
        body_available: body,
    }
}

/// The headers the browser owns are refused, whatever the case.
#[test]
fn a_browser_owned_header_is_refused() {
    for name in [
        "Host",
        "Content-Length",
        "Connection",
        "Transfer-Encoding",
        "Upgrade",
    ] {
        assert_eq!(
            refused_browser_owned_header(name),
            Some(name),
            "{name} is owned by the browser and must be refused"
        );
        assert_eq!(
            refused_browser_owned_header(&name.to_ascii_lowercase()),
            Some(name),
            "{name} must be refused whatever the case"
        );
    }
}

/// A header the browser does not own is accepted.
#[test]
fn an_ordinary_header_is_accepted() {
    assert_eq!(refused_browser_owned_header("X-Test"), None);
    assert_eq!(refused_browser_owned_header("authorization"), None);
    assert_eq!(refused_browser_owned_header("X-Hosting"), None);
}

/// The refusal names the header and says what a caller can do.
#[test]
fn the_refusal_names_the_header() {
    let message = refused_header_message("Host");
    assert!(message.contains("Host"), "{message}");
    assert!(
        message.contains("browser owns this header"),
        "the refusal must say why: {message}"
    );
}

/// An id the session never saw is refused with a message that names it.
#[test]
fn an_unknown_request_id_is_refused() {
    let refusal = body_fetch_refusal(&[], "req-404").expect("an unknown id must be refused");
    assert!(refusal.contains("req-404"), "{refusal}");
    assert!(
        refusal.contains("network log"),
        "the refusal must point at the network log: {refusal}"
    );
}

/// A request whose transfer failed has no body to fetch.
#[test]
fn a_failed_transfer_has_no_body() {
    let mut failed = entry("req-failed", None, true, false);
    failed.error_text = Some("net::ERR_FAILED".to_string());
    let entries = vec![failed];
    let refusal = body_fetch_refusal(&entries, "req-failed").expect("a refusal");
    assert!(refusal.contains("req-failed"), "{refusal}");
}

/// An HTTP error status still carries a body that can be fetched.
#[test]
fn an_http_error_response_keeps_its_body() {
    let entries = vec![entry("req-404", Some(404), true, true)];
    assert!(
        body_fetch_refusal(&entries, "req-404").is_none(),
        "the body of a 404 can still be fetched"
    );
}

/// A redirect, a not modified and a no content response carry no body.
#[test]
fn a_bodiless_status_has_no_body() {
    assert!(!status_has_body(204));
    assert!(!status_has_body(304));
    assert!(!status_has_body(301));
    assert!(status_has_body(200));
    assert!(status_has_body(404));
}

/// A completed response has a body to fetch.
#[test]
fn a_completed_response_has_a_body() {
    let entries = vec![entry("req-ok", Some(200), false, true)];
    assert!(
        body_fetch_refusal(&entries, "req-ok").is_none(),
        "a completed response must be fetchable"
    );
}

/// The log keeps the newest entry for a request id.
#[test]
fn the_latest_hop_wins() {
    let mut entries = vec![entry("req-1", Some(200), false, false)];
    entries.push(entry("req-1", Some(200), false, true));
    assert!(
        body_fetch_refusal(&entries, "req-1").is_none(),
        "the latest hop is the one a caller means"
    );
}

/// A body that cannot be fetched is an error that names the request id.
#[tokio::test]
async fn an_unknown_request_id_is_an_error_in_the_tool() {
    if flashbrowse_cdp::test_support::skip_no_chrome() {
        return;
    }
    let (url, _stop) = start_server();
    let handle = handle();
    let opened = call(&handle, "browser_open", serde_json::json!({ "url": url })).await;
    assert!(!failed(&opened), "{}", text_of(&opened));

    let outcome = call(
        &handle,
        "browser_network",
        serde_json::json!({ "action": "body", "request_id": "no-such-request" }),
    )
    .await;
    assert!(
        failed(&outcome),
        "an unknown request id must fail: {}",
        text_of(&outcome)
    );
    assert!(
        text_of(&outcome).contains("no-such-request"),
        "the error must name the id: {}",
        text_of(&outcome)
    );
    assert!(
        text_of(&outcome).contains("network log"),
        "the error must point at the network log: {}",
        text_of(&outcome)
    );
}

/// A header the browser owns is refused by the tool, not silently dropped.
#[tokio::test]
async fn a_browser_owned_header_is_refused_by_the_tool() {
    if flashbrowse_cdp::test_support::skip_no_chrome() {
        return;
    }
    let (url, _stop) = start_server();
    let handle = handle();
    let opened = call(&handle, "browser_open", serde_json::json!({ "url": url })).await;
    assert!(!failed(&opened), "{}", text_of(&opened));

    let outcome = call(
        &handle,
        "browser_network",
        serde_json::json!({ "action": "set_headers", "headers": { "Host": "example.test" } }),
    )
    .await;
    assert!(
        failed(&outcome),
        "a browser owned header must be refused: {}",
        text_of(&outcome)
    );
    assert!(
        text_of(&outcome).contains("Host"),
        "the error must name the header: {}",
        text_of(&outcome)
    );

    let accepted = call(
        &handle,
        "browser_network",
        serde_json::json!({ "action": "set_headers", "headers": { "X-Test": "1" } }),
    )
    .await;
    assert!(
        !failed(&accepted),
        "an ordinary header must be accepted: {}",
        text_of(&accepted)
    );
}

/// The log says which bodies can be fetched, and those bodies come back.
#[tokio::test]
async fn a_listed_body_can_be_fetched() {
    if flashbrowse_cdp::test_support::skip_no_chrome() {
        return;
    }
    let (url, _stop) = start_server();
    let handle = handle();
    let opened = call(&handle, "browser_open", serde_json::json!({ "url": url })).await;
    assert!(!failed(&opened), "{}", text_of(&opened));

    let fetched = call(
        &handle,
        "browser_evaluate",
        serde_json::json!({ "expression": "fetch('/data.txt').then((r) => r.text())" }),
    )
    .await;
    assert!(!failed(&fetched), "{}", text_of(&fetched));

    // The entry shows up once the transfer finished, so the list is polled
    // until the entry that carries the body is there.
    let mut request_id = String::new();
    for _ in 0..50 {
        let listed = call(
            &handle,
            "browser_network",
            serde_json::json!({ "action": "list" }),
        )
        .await;
        assert!(!failed(&listed), "{}", text_of(&listed));
        let entries: Vec<Value> =
            serde_json::from_str(text_of(&listed).trim()).expect("a list of entries");
        let hit = entries
            .iter()
            .find(|entry| {
                entry
                    .get("url")
                    .and_then(Value::as_str)
                    .is_some_and(|url| url.contains("data.txt"))
                    && entry.get("body_available").and_then(Value::as_bool) == Some(true)
            })
            .cloned();
        if let Some(hit) = hit {
            request_id = hit
                .get("request_id")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(
        !request_id.is_empty(),
        "the fetched request must show up in the log with a fetchable body"
    );

    let body = call(
        &handle,
        "browser_network",
        serde_json::json!({ "action": "body", "request_id": request_id }),
    )
    .await;
    assert!(!failed(&body), "{}", text_of(&body));
    assert!(
        text_of(&body).contains(PAYLOAD),
        "the body must come back: {}",
        text_of(&body)
    );
}
