//! The v1.8 tools on Firefox.
//!
//! The targeting tools, the verification tools and the cookies have to work
//! on Firefox as well, and the emulation knobs that Firefox cannot carry
//! have to say so instead of doing nothing.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};
use std::time::Duration;

use flashbrowse_core::{BrowserEngine, SessionConfig};
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

fn firefox_available(test_name: &str) -> bool {
    match flashbrowse_bidi::find_firefox(None) {
        Ok(_) => true,
        Err(error) if std::env::var("FLASHBROWSE_REQUIRE_FIREFOX").as_deref() == Ok("1") => {
            panic!("{test_name} requires Firefox, but discovery failed: {error:?}");
        }
        Err(error) => {
            eprintln!("skipping {test_name}: Firefox not found ({error:?})");
            false
        }
    }
}

fn start_page_server() -> (String, Arc<AtomicBool>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    listener.set_nonblocking(true).expect("nonblocking");
    let port = listener.local_addr().unwrap().port();
    let stop = Arc::new(AtomicBool::new(false));
    let flag = stop.clone();

    std::thread::spawn(move || {
        while !flag.load(Ordering::Relaxed) {
            match listener.accept() {
                Ok((stream, _)) => {
                    std::thread::spawn(move || serve_page(stream));
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(_) => break,
            }
        }
    });
    (format!("http://127.0.0.1:{port}"), stop)
}

fn serve_page(mut stream: std::net::TcpStream) {
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_read_timeout(Some(Duration::from_secs(10)));
    let mut buf = [0u8; 2048];
    let mut req = String::new();
    loop {
        match stream.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                req.push_str(&String::from_utf8_lossy(&buf[..n]));
                if req.contains("\r\n\r\n") || req.contains("\n\n") {
                    break;
                }
            }
            Err(_) => break,
        }
    }
    if req.is_empty() {
        return;
    }
    let body = br#"<!doctype html><title>MCP FF v18</title><h1>Firefox Tools</h1>
    <button id="b">Run Action</button>
    <label>Name <input id="name" aria-label="Your name"></label>"#;
    let hdr = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    let _ = stream.write_all(hdr.as_bytes());
    let _ = stream.write_all(body);
}

async fn rpc(
    writer: &mut (impl AsyncWriteExt + Unpin),
    reader: &mut BufReader<impl tokio::io::AsyncRead + Unpin>,
    id: u64,
    method: &str,
    params: Value,
) -> Value {
    let frame = json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params });
    writer
        .write_all(format!("{frame}\n").as_bytes())
        .await
        .expect("write rpc");
    writer.flush().await.expect("flush rpc");
    let mut line = String::new();
    reader.read_line(&mut line).await.expect("read rpc");
    serde_json::from_str(&line).expect("parse rpc response")
}

/// The text of a tool result.
fn tool_text(resp: &Value) -> String {
    resp["result"]["content"][0]["text"]
        .as_str()
        .unwrap_or("")
        .to_string()
}

/// Whether the tool reported an error.
fn is_error(resp: &Value) -> bool {
    resp["result"]["isError"].as_bool().unwrap_or(false)
}

#[tokio::test]
async fn the_v18_tools_work_on_firefox() {
    if !firefox_available("the_v18_tools_work_on_firefox") {
        return;
    }
    let (base, stop) = start_page_server();
    let (client_in, server_in) = tokio::io::duplex(64 * 1024);
    let (server_out, client_out) = tokio::io::duplex(64 * 1024);

    let config = SessionConfig {
        engine: BrowserEngine::Firefox,
        ..SessionConfig::default()
    };
    let server =
        tokio::spawn(async move { flashbrowse_mcp::serve(server_in, server_out, config).await });

    let mut writer = client_in;
    let mut reader = BufReader::new(client_out);

    rpc(
        &mut writer,
        &mut reader,
        1,
        "initialize",
        json!({"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "test", "version": "1.0"}}),
    )
    .await;

    let open = rpc(
        &mut writer,
        &mut reader,
        2,
        "tools/call",
        json!({"name": "browser_open", "arguments": {"url": base}}),
    )
    .await;
    assert!(!is_error(&open), "the page must open: {open}");
    assert!(tool_text(&open).contains("Firefox Tools"));

    // The tree search returns the action id of the button.
    let found = rpc(
        &mut writer,
        &mut reader,
        3,
        "tools/call",
        json!({"name": "browser_find", "arguments": {"query": "Run Action"}}),
    )
    .await;
    assert!(!is_error(&found), "the search must work: {found}");
    let hits: Value = serde_json::from_str(&tool_text(&found)).expect("find result JSON");
    let action_id = hits["hits"][0]["action_id"]
        .as_u64()
        .expect("the button must have an action id");
    assert_eq!(hits["hits"][0]["role"].as_str(), Some("button"));

    // The locator of that element is verified against the page.
    let locator = rpc(
        &mut writer,
        &mut reader,
        4,
        "tools/call",
        json!({"name": "browser_locator", "arguments": {"action_id": action_id}}),
    )
    .await;
    assert!(!is_error(&locator), "the locator must work: {locator}");
    let locator_json: Value = serde_json::from_str(&tool_text(&locator)).expect("locator JSON");
    assert_eq!(
        locator_json["unique"].as_bool(),
        Some(true),
        "the locator must be unique: {locator}"
    );

    // The verification re-reads the page and reports the element visible.
    let verified = rpc(
        &mut writer,
        &mut reader,
        5,
        "tools/call",
        json!({"name": "browser_verify", "arguments": {"checks": [{"kind": "visible", "action_id": action_id}]}}),
    )
    .await;
    assert!(!is_error(&verified), "the check must run: {verified}");
    let verdict: Value = serde_json::from_str(&tool_text(&verified)).expect("verify result JSON");
    assert_eq!(
        verdict["all_ok"].as_bool(),
        Some(true),
        "the button must be visible: {verified}"
    );
    assert_eq!(
        verdict["checks"][0]["ok"].as_bool(),
        Some(true),
        "the button must be visible: {verified}"
    );

    // The cookies are readable on Firefox.
    let cookies = rpc(
        &mut writer,
        &mut reader,
        6,
        "tools/call",
        json!({"name": "browser_cookies", "arguments": {"action": "list"}}),
    )
    .await;
    assert!(
        !is_error(&cookies),
        "the cookies must be readable: {cookies}"
    );

    // The emulation knobs Firefox cannot carry say so, and they do not
    // pretend they worked.
    let emulate = rpc(
        &mut writer,
        &mut reader,
        7,
        "tools/call",
        json!({"name": "browser_emulate", "arguments": {"touch": true}}),
    )
    .await;
    assert!(
        is_error(&emulate),
        "the touch emulation must be refused on Firefox: {emulate}"
    );
    assert!(
        tool_text(&emulate).contains("not supported on this engine"),
        "the refusal must name the reason: {emulate}"
    );

    rpc(
        &mut writer,
        &mut reader,
        8,
        "tools/call",
        json!({"name": "browser_close", "arguments": {}}),
    )
    .await;
    drop(writer);
    let _ = server.await;
    stop.store(true, Ordering::Relaxed);
}
