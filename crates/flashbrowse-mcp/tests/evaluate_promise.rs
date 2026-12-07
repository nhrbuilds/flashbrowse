//! `browser_evaluate` and the promises an expression returns.
//!
//! A promise that resolves has to come back as its resolved value, and a
//! promise that rejects has to come back as an error that names the
//! rejection. A pending promise object is neither.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use flashbrowse_core::SessionConfig;
use flashbrowse_mcp::{call_tool, SessionHandle, ToolResult};
use serde_json::Value;

const PAGE: &str = r##"<!doctype html>
<html><body><h1>promise page</h1></body></html>"##;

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

/// A promise that resolves comes back as its resolved value.
#[tokio::test]
async fn a_resolved_promise_comes_back_resolved() {
    if flashbrowse_cdp::test_support::skip_no_chrome() {
        return;
    }
    let (url, _stop) = start_server();
    let handle = handle();
    let opened = call(&handle, "browser_open", serde_json::json!({ "url": url })).await;
    assert!(!failed(&opened), "{}", text_of(&opened));

    let evaluated = call(
        &handle,
        "browser_evaluate",
        serde_json::json!({ "expression": "Promise.resolve(42)" }),
    )
    .await;
    assert!(!failed(&evaluated), "{}", text_of(&evaluated));
    assert_eq!(
        text_of(&evaluated).trim(),
        "42",
        "a resolved promise must come back as its value: {}",
        text_of(&evaluated)
    );
}

/// A promise that settles later still comes back settled.
#[tokio::test]
async fn a_late_promise_comes_back_settled() {
    if flashbrowse_cdp::test_support::skip_no_chrome() {
        return;
    }
    let (url, _stop) = start_server();
    let handle = handle();
    let opened = call(&handle, "browser_open", serde_json::json!({ "url": url })).await;
    assert!(!failed(&opened), "{}", text_of(&opened));

    let evaluated = call(
        &handle,
        "browser_evaluate",
        serde_json::json!({
            "expression": "new Promise((resolve) => setTimeout(() => resolve('late'), 150)).then((v) => v.toUpperCase())"
        }),
    )
    .await;
    assert!(!failed(&evaluated), "{}", text_of(&evaluated));
    assert_eq!(
        text_of(&evaluated).trim(),
        "\"LATE\"",
        "a late promise must come back settled: {}",
        text_of(&evaluated)
    );
}

/// A rejected promise is an error that carries the rejection.
#[tokio::test]
async fn a_rejected_promise_is_an_error() {
    if flashbrowse_cdp::test_support::skip_no_chrome() {
        return;
    }
    let (url, _stop) = start_server();
    let handle = handle();
    let opened = call(&handle, "browser_open", serde_json::json!({ "url": url })).await;
    assert!(!failed(&opened), "{}", text_of(&opened));

    let evaluated = call(
        &handle,
        "browser_evaluate",
        serde_json::json!({ "expression": "Promise.reject(new Error('boom'))" }),
    )
    .await;
    assert!(
        failed(&evaluated),
        "a rejected promise must fail: {}",
        text_of(&evaluated)
    );
    assert!(
        text_of(&evaluated).contains("boom"),
        "the error must carry the rejection: {}",
        text_of(&evaluated)
    );
}
