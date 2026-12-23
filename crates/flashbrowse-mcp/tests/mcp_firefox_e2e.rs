//! MCP stdio end-to-end integration test backed by Firefox WebDriver BiDi.
//!
//! Skips cleanly when no Firefox binary is installed.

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
    // One worker per connection, and the accepted socket is put back into
    // blocking mode: on macOS accept() inherits O_NONBLOCK from the listening
    // socket, so a read there would return WouldBlock before the browser sent
    // its request.
    flashbrowse_bidi::test_support::spawn_fixture_server(
        listener,
        stop.clone(),
        "mcp firefox e2e",
        serve_page,
    );
    (format!("http://127.0.0.1:{port}"), stop)
}
/// Answer one request with the fixture page.
fn serve_page(mut stream: std::net::TcpStream) {
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_read_timeout(Some(Duration::from_secs(10)));
    let mut buf = [0u8; 2048];
    let mut req = String::new();
    // Read until the header terminator: a request can arrive in more than
    // one segment.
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
        // A preconnected socket that never sent a request must not be
        // answered: a response written into it can sit in the browser
        // buffer and later be matched to an unrelated navigation.
        return;
    }
    let body = br#"<!doctype html><title>MCP FF</title><h1>MCP BiDi Test</h1>
    <button id="b" onclick="console.log('mcp-btn-clicked'); window.__cnt=(window.__cnt||0)+1; this.textContent='Done-' + window.__cnt">Run Action</button>"#;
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

#[tokio::test]
async fn mcp_server_runs_tools_on_firefox_bidi() {
    if !firefox_available("mcp_server_runs_tools_on_firefox_bidi") {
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

    let init = rpc(
        &mut writer,
        &mut reader,
        1,
        "initialize",
        json!({"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "test", "version": "1.0"}}),
    )
    .await;
    assert_eq!(init["result"]["protocolVersion"], "2025-06-18");

    let open = rpc(
        &mut writer,
        &mut reader,
        2,
        "tools/call",
        json!({"name": "browser_open", "arguments": {"url": base}}),
    )
    .await;
    let tree_text = open["result"]["content"][0]["text"].as_str().expect("tree");
    assert!(tree_text.contains("MCP BiDi Test"));
    assert!(tree_text.contains("[1] Button: \"Run Action\""));

    let act = rpc(
        &mut writer,
        &mut reader,
        3,
        "tools/call",
        json!({"name": "browser_act", "arguments": {"action": "click", "action_id": 1}}),
    )
    .await;
    assert!(act["result"]["content"][0]["text"]
        .as_str()
        .unwrap()
        .contains("Done-1"));

    let eval = rpc(
        &mut writer,
        &mut reader,
        4,
        "tools/call",
        json!({"name": "browser_evaluate", "arguments": {"expression": "window.__cnt"}}),
    )
    .await;
    assert_eq!(eval["result"]["content"][0]["text"].as_str().unwrap(), "1");

    let shot = rpc(
        &mut writer,
        &mut reader,
        5,
        "tools/call",
        json!({"name": "browser_screenshot", "arguments": {}}),
    )
    .await;
    assert_eq!(shot["result"]["content"][0]["type"], "image");
    assert_eq!(shot["result"]["content"][0]["mimeType"], "image/png");

    let console = rpc(
        &mut writer,
        &mut reader,
        6,
        "tools/call",
        json!({"name": "browser_console", "arguments": {}}),
    )
    .await;
    assert!(console["result"]["content"][0]["text"]
        .as_str()
        .unwrap()
        .contains("mcp-btn-clicked"));

    let tabs = rpc(
        &mut writer,
        &mut reader,
        7,
        "tools/call",
        json!({"name": "browser_tabs", "arguments": {"action": "list"}}),
    )
    .await;
    assert!(tabs["result"]["isError"] != json!(true));

    let closed = rpc(
        &mut writer,
        &mut reader,
        8,
        "tools/call",
        json!({"name": "browser_close", "arguments": {}}),
    )
    .await;
    assert!(closed["result"]["isError"] != json!(true));

    drop(writer);
    let _ = server.await.expect("server join");
    stop.store(true, Ordering::Relaxed);
}
