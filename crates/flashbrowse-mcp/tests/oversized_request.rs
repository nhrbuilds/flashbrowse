//! An oversized request must be answered, not swallowed.
//!
//! A request that carries more than a megabyte used to hang: the transport
//! dropped the frame and the caller waited forever for a reply. The
//! session refuses such a value with an error that names the limit, and a
//! frame that is too large for the transport is answered on the request
//! the caller sent, so the reply carries its id.

use std::io::{BufRead, BufReader as StdBufReader, Write};
use std::net::{Shutdown, TcpListener};
use std::time::Duration;

use flashbrowse_core::SessionConfig;
use flashbrowse_mcp::server::serve;
use serde_json::Value;
use tokio::io::{duplex, AsyncBufReadExt, AsyncWriteExt, BufReader};

/// Read one line, but not forever.
///
/// The whole point of the test is that the answer comes back, so a read
/// that never ends has to fail the test instead of hanging it.
async fn read_line_within<R>(reader: &mut R, limit: Duration) -> String
where
    R: AsyncBufReadExt + Unpin,
{
    let mut line = String::new();
    let read = tokio::time::timeout(limit, reader.read_line(&mut line)).await;
    let count = read.expect("the server answered within the limit").unwrap();
    assert!(
        count > 0,
        "the server closed the connection without answering"
    );
    line
}

async fn roundtrip<W, R>(client_out: &mut W, client_lines: &mut R, frame: Value) -> Value
where
    W: AsyncWriteExt + Unpin,
    R: AsyncBufReadExt + Unpin,
{
    client_out
        .write_all(frame.to_string().as_bytes())
        .await
        .unwrap();
    client_out.write_all(b"\n").await.unwrap();
    client_out.flush().await.unwrap();
    let line = read_line_within(client_lines, Duration::from_secs(30)).await;
    serde_json::from_str(line.trim()).expect("pure JSON stdout")
}

fn tool_text(resp: &Value) -> String {
    resp.get("result")
        .and_then(|r| r.get("content"))
        .and_then(|c| c.as_array())
        .and_then(|a| a.first())
        .and_then(|c| c.get("text"))
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string()
}

/// A minimal HTML server.
fn spawn_html_server(html: &'static str) -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            std::thread::spawn(move || {
                let mut stream = stream;
                let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                if let Ok(cloned) = stream.try_clone() {
                    let mut reader = StdBufReader::new(cloned);
                    let mut line = String::new();
                    while reader.read_line(&mut line).unwrap_or(0) > 0 {
                        if line == "\r\n" || line == "\n" {
                            break;
                        }
                        line.clear();
                    }
                }
                let body = html;
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(resp.as_bytes());
                let _ = stream.flush();
                let _ = stream.shutdown(Shutdown::Write);
            });
        }
    });
    port
}

#[tokio::test]
async fn an_oversized_value_is_refused_and_a_too_large_frame_is_answered() {
    if flashbrowse_cdp::test_support::skip_no_chrome() {
        return;
    }

    let port = spawn_html_server("<html><body><input aria-label='Field'></body></html>");
    let url = format!("http://127.0.0.1:{port}/");

    let (server_in, mut client_out) = duplex(4 * 1024 * 1024);
    let (server_out, client_in) = duplex(4 * 1024 * 1024);
    let mut client_lines = BufReader::new(client_in);
    let config = SessionConfig::default();
    let server = tokio::spawn(async move {
        serve(server_in, server_out, config).await.expect("serve");
    });
    let init = roundtrip(
        &mut client_out,
        &mut client_lines,
        serde_json::json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18"}}),
    )
    .await;
    assert!(init.get("error").is_none(), "init failed: {init}");

    // 1. A value that is larger than the session accepts is refused with an
    // error that names the limit. The call comes back.
    let opened = roundtrip(
        &mut client_out,
        &mut client_lines,
        serde_json::json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"browser_open","arguments":{"url":url}}}),
    )
    .await;
    assert!(opened.get("error").is_none(), "open failed: {opened}");
    let huge = "x".repeat(1024 * 1024 + 500);
    let refused = roundtrip(
        &mut client_out,
        &mut client_lines,
        serde_json::json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"browser_act","arguments":{"action":"fill","action_id":1,"value":huge}}}),
    )
    .await;
    assert_eq!(refused["id"], serde_json::json!(3));
    let text = tool_text(&refused);
    assert!(
        text.contains("too large"),
        "the oversized value was not refused with a clear error: {refused}"
    );

    // 1b. A value of exactly the limit reaches the session and is taken,
    // and one byte over the limit is refused. The boundary is where the
    // session says it is, not somewhere near it.
    let at_limit = "z".repeat(flashbrowse_core::session::limits::MAX_REQUEST_BYTES);
    let accepted = roundtrip(
        &mut client_out,
        &mut client_lines,
        serde_json::json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"browser_act","arguments":{"action":"fill","action_id":1,"value":at_limit}}}),
    )
    .await;
    assert_eq!(
        accepted["id"],
        serde_json::json!(4),
        "the request at the limit was not answered: {accepted}"
    );
    assert!(
        accepted.get("error").is_none(),
        "a value of exactly the limit must be taken: {accepted}"
    );

    let over_limit = "z".repeat(flashbrowse_core::session::limits::MAX_REQUEST_BYTES + 1);
    let refused_again = roundtrip(
        &mut client_out,
        &mut client_lines,
        serde_json::json!({"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"browser_act","arguments":{"action":"fill","action_id":1,"value":over_limit}}}),
    )
    .await;
    assert_eq!(refused_again["id"], serde_json::json!(5));
    assert!(
        tool_text(&refused_again).contains("too large"),
        "a value one byte over the limit must be refused: {refused_again}"
    );

    // 2. A frame that is larger than the transport carries is answered on
    // the request the caller sent, so the reply names its id.
    let giant = "y".repeat(4 * 1024 * 1024);
    let frame = serde_json::json!({
        "jsonrpc":"2.0",
        "id":77,
        "method":"tools/call",
        "params":{"name":"browser_act","arguments":{"action":"fill","action_id":1,"value":giant}}
    });
    let too_large = roundtrip(&mut client_out, &mut client_lines, frame).await;
    assert_eq!(
        too_large["id"],
        serde_json::json!(77),
        "the reply does not name the request: {too_large}"
    );
    assert_eq!(too_large["error"]["code"], serde_json::json!(-32700));

    // The server ends when the client closes the connection.
    drop(client_out);
    drop(client_lines);
    let _ = server.await;
}
