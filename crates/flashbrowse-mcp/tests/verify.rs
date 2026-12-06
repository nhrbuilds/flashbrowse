//! The verification tool: verdicts, no tree, and no change to the page.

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
<button id="one" style="position:absolute;left:10px;top:10px;width:120px;height:40px">Sign in</button>
<button class="dup" style="position:absolute;left:10px;top:60px;width:120px;height:40px">Save</button>
<button class="dup" style="position:absolute;left:10px;top:110px;width:120px;height:40px">Save</button>
<input id="field" type="text" value="hello world" style="position:absolute;left:10px;top:160px">
<div id="hidden" style="display:none">SECRET TEXT</div>
<p>VISIBLE TEXT</p>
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

/// A verification answers with verdicts and no tree.
#[tokio::test]
async fn verification_returns_verdicts_and_no_tree() {
    if flashbrowse_cdp::test_support::skip_no_chrome() {
        return;
    }
    let (url, _stop) = start_server();
    let handle = handle();
    let opened = call(&handle, "browser_open", serde_json::json!({ "url": url })).await;
    assert!(!failed(&opened), "{}", text_of(&opened));

    let verified = call(
        &handle,
        "browser_verify",
        serde_json::json!({
            "checks": [
                { "kind": "visible", "selector": "#one" },
                { "kind": "visible", "selector": "#hidden" },
                { "kind": "text_visible", "text": "VISIBLE TEXT" },
                { "kind": "text_visible", "text": "SECRET TEXT" },
                { "kind": "value", "selector": "#field", "contains": "world" }
            ]
        }),
    )
    .await;
    assert!(!failed(&verified), "{}", text_of(&verified));
    let report = report_of(&verified);

    assert_eq!(report.get("all_ok").and_then(Value::as_bool), Some(false));
    let checks = report
        .get("checks")
        .and_then(Value::as_array)
        .expect("checks");
    assert_eq!(checks.len(), 5);
    assert_eq!(checks[0].get("ok").and_then(Value::as_bool), Some(true));
    assert_eq!(checks[1].get("ok").and_then(Value::as_bool), Some(false));
    assert_eq!(checks[2].get("ok").and_then(Value::as_bool), Some(true));
    assert_eq!(checks[3].get("ok").and_then(Value::as_bool), Some(false));
    assert_eq!(checks[4].get("ok").and_then(Value::as_bool), Some(true));
    assert_eq!(
        checks[2].get("match_count").and_then(Value::as_u64),
        Some(1)
    );
    assert_eq!(
        checks[4].get("value").and_then(Value::as_str),
        Some("hello world")
    );

    // The answer holds no tree: only the verdict fields are there.
    let allowed = [
        "kind",
        "ok",
        "detail",
        "in_viewport",
        "match_count",
        "value",
    ];
    for check in checks {
        let object = check.as_object().expect("a check object");
        for key in object.keys() {
            assert!(
                allowed.contains(&key.as_str()),
                "the answer must not hold '{key}'"
            );
        }
    }
    assert!(
        report.get("tree").is_none() && report.get("snapshot").is_none(),
        "a verification must not return a tree"
    );
}

/// An ambiguous target is an error, never a silent false.
#[tokio::test]
async fn an_ambiguous_target_is_an_error() {
    if flashbrowse_cdp::test_support::skip_no_chrome() {
        return;
    }
    let (url, _stop) = start_server();
    let handle = handle();
    let opened = call(&handle, "browser_open", serde_json::json!({ "url": url })).await;
    assert!(!failed(&opened), "{}", text_of(&opened));

    let verified = call(
        &handle,
        "browser_verify",
        serde_json::json!({ "checks": [{ "kind": "visible", "selector": ".dup" }] }),
    )
    .await;
    assert!(failed(&verified), "an ambiguous selector must fail");
    assert!(
        text_of(&verified).contains("ambiguous"),
        "the error must say why: {}",
        text_of(&verified)
    );
}

/// A check without the fields it needs is refused.
#[tokio::test]
async fn a_check_without_its_fields_is_refused() {
    if flashbrowse_cdp::test_support::skip_no_chrome() {
        return;
    }
    let (url, _stop) = start_server();
    let handle = handle();
    let opened = call(&handle, "browser_open", serde_json::json!({ "url": url })).await;
    assert!(!failed(&opened), "{}", text_of(&opened));

    let outcome = call_tool(
        "browser_verify",
        &serde_json::json!({ "checks": [{ "kind": "visible" }] }),
        &handle,
        &SessionConfig::default(),
    )
    .await;
    assert!(outcome.is_err(), "a check without a target must be refused");

    let outcome = call_tool(
        "browser_verify",
        &serde_json::json!({ "checks": [] }),
        &handle,
        &SessionConfig::default(),
    )
    .await;
    assert!(outcome.is_err(), "an empty check list must be refused");
}

/// The verification never changes the page.
#[tokio::test]
async fn verification_does_not_change_the_page() {
    if flashbrowse_cdp::test_support::skip_no_chrome() {
        return;
    }
    let (url, _stop) = start_server();
    let handle = handle();
    let opened = call(&handle, "browser_open", serde_json::json!({ "url": url })).await;
    assert!(!failed(&opened), "{}", text_of(&opened));

    let state = "JSON.stringify({html: document.body.innerHTML, scroll: window.scrollY, active: document.activeElement && document.activeElement.tagName})";
    let before = call(
        &handle,
        "browser_evaluate",
        serde_json::json!({ "expression": state }),
    )
    .await;
    assert!(!failed(&before), "{}", text_of(&before));

    let verified = call(
        &handle,
        "browser_verify",
        serde_json::json!({
            "checks": [
                { "kind": "visible", "selector": "#one" },
                { "kind": "value", "selector": "#field", "non_empty": true }
            ]
        }),
    )
    .await;
    assert!(!failed(&verified), "{}", text_of(&verified));

    let after = call(
        &handle,
        "browser_evaluate",
        serde_json::json!({ "expression": state }),
    )
    .await;
    assert!(!failed(&after), "{}", text_of(&after));
    assert_eq!(
        text_of(&before),
        text_of(&after),
        "a verification must not change the page"
    );
}
