//! The targeting tools and the target alternatives of `browser_act`.
//!
//! The interesting part is the failure modes: an ambiguous target and two
//! targets at once have to fail loudly, because a silent first pick is how
//! an agent ends up acting on the wrong element.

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
<button id="one" style="position:absolute;left:10px;top:10px;width:120px;height:40px"
  onclick="this.textContent='ONE HIT'">One</button>
<button class="dup" style="position:absolute;left:10px;top:60px;width:120px;height:40px">Save</button>
<button class="dup" style="position:absolute;left:10px;top:110px;width:120px;height:40px">Save</button>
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

/// A selector is a target, and it has to reach the right element.
#[tokio::test]
async fn a_selector_can_be_acted_on() {
    if flashbrowse_cdp::test_support::skip_no_chrome() {
        return;
    }
    let (url, _stop) = start_server();
    let handle = handle();
    let opened = call(&handle, "browser_open", serde_json::json!({ "url": url })).await;
    assert!(!failed(&opened), "{}", text_of(&opened));

    let clicked = call(
        &handle,
        "browser_act",
        serde_json::json!({ "action": "click", "selector": "#one" }),
    )
    .await;
    assert!(!failed(&clicked), "{}", text_of(&clicked));
    assert!(
        text_of(&clicked).contains("ONE HIT"),
        "the selector must reach the button: {}",
        text_of(&clicked)
    );
}

/// A role and a name are a target too.
#[tokio::test]
async fn a_role_and_a_name_can_be_acted_on() {
    if flashbrowse_cdp::test_support::skip_no_chrome() {
        return;
    }
    let (url, _stop) = start_server();
    let handle = handle();
    let opened = call(&handle, "browser_open", serde_json::json!({ "url": url })).await;
    assert!(!failed(&opened), "{}", text_of(&opened));

    let clicked = call(
        &handle,
        "browser_act",
        serde_json::json!({ "action": "click", "role": "button", "name": "One" }),
    )
    .await;
    assert!(!failed(&clicked), "{}", text_of(&clicked));
    assert!(
        text_of(&clicked).contains("ONE HIT"),
        "the role and name must reach the button: {}",
        text_of(&clicked)
    );
}

/// An ambiguous target is an error, never a silent first pick.
#[tokio::test]
async fn an_ambiguous_target_is_an_error() {
    if flashbrowse_cdp::test_support::skip_no_chrome() {
        return;
    }
    let (url, _stop) = start_server();
    let handle = handle();
    let opened = call(&handle, "browser_open", serde_json::json!({ "url": url })).await;
    assert!(!failed(&opened), "{}", text_of(&opened));

    let clicked = call(
        &handle,
        "browser_act",
        serde_json::json!({ "action": "click", "selector": ".dup" }),
    )
    .await;
    assert!(failed(&clicked), "an ambiguous selector must fail");
    assert!(
        text_of(&clicked).contains("ambiguous"),
        "the error must say why: {}",
        text_of(&clicked)
    );
}

/// Two targets at once are a mistake, not a preference.
#[tokio::test]
async fn two_targets_at_once_are_refused() {
    if flashbrowse_cdp::test_support::skip_no_chrome() {
        return;
    }
    let (url, _stop) = start_server();
    let handle = handle();
    let opened = call(&handle, "browser_open", serde_json::json!({ "url": url })).await;
    assert!(!failed(&opened), "{}", text_of(&opened));

    let outcome = call_tool(
        "browser_act",
        &serde_json::json!({ "action": "click", "action_id": 1, "selector": "#one" }),
        &handle,
        &SessionConfig::default(),
    )
    .await;
    let error = outcome.expect_err("two targets must be refused");
    assert!(
        error.to_string().contains("mutually exclusive"),
        "the error must say why: {error}"
    );
}

/// The tree can be searched without reading all of it.
#[tokio::test]
async fn the_tree_can_be_searched() {
    if flashbrowse_cdp::test_support::skip_no_chrome() {
        return;
    }
    let (url, _stop) = start_server();
    let handle = handle();
    let opened = call(&handle, "browser_open", serde_json::json!({ "url": url })).await;
    assert!(!failed(&opened), "{}", text_of(&opened));

    let found = call(
        &handle,
        "browser_find",
        serde_json::json!({ "query": "Save", "limit": 1 }),
    )
    .await;
    assert!(!failed(&found), "{}", text_of(&found));
    let report: Value = serde_json::from_str(text_of(&found).trim()).expect("a report");
    assert_eq!(report.get("total_matches").and_then(Value::as_u64), Some(2));
    assert_eq!(report.get("truncated").and_then(Value::as_bool), Some(true));
    let hits = report.get("hits").and_then(Value::as_array).expect("hits");
    assert_eq!(hits.len(), 1);

    // An invalid pattern is an error.
    let broken = call(
        &handle,
        "browser_find",
        serde_json::json!({ "query": "(", "regex": true }),
    )
    .await;
    assert!(failed(&broken), "an invalid pattern must fail");
}

/// An element can produce a locator for a later call.
#[tokio::test]
async fn an_element_produces_a_locator() {
    if flashbrowse_cdp::test_support::skip_no_chrome() {
        return;
    }
    let (url, _stop) = start_server();
    let handle = handle();
    let opened = call(&handle, "browser_open", serde_json::json!({ "url": url })).await;
    assert!(!failed(&opened), "{}", text_of(&opened));

    let located = call(
        &handle,
        "browser_locator",
        serde_json::json!({ "action_id": 1 }),
    )
    .await;
    assert!(!failed(&located), "{}", text_of(&located));
    let report: Value = serde_json::from_str(text_of(&located).trim()).expect("a report");
    assert_eq!(report.get("unique").and_then(Value::as_bool), Some(true));
    assert_eq!(report.get("match_count").and_then(Value::as_u64), Some(1));
    let locator = report
        .get("locator")
        .and_then(Value::as_str)
        .expect("a locator");
    assert!(!locator.is_empty(), "the locator must not be empty");
}
