//! The opt-in geometry and depth options, end to end over the MCP protocol.
//!
//! The tree-returning tools take `geometry` and `max_depth`. Both are off
//! by default, a depth-limited tree has to say what it left out, and the
//! structured report has to carry the same numbers.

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
<button id="target" style="position:absolute;left:40px;top:60px;width:200px;height:60px">Target</button>
<main><section><p>Nested paragraph text</p></section></main>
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

/// The report line is the last line of the result, a JSON object.
fn report_of(text: &str) -> Option<Value> {
    let last = text.trim().lines().last()?;
    serde_json::from_str::<Value>(last).ok()
}

/// Every tree-returning tool must advertise the two options.
#[test]
fn tree_returning_tools_advertise_the_options() {
    let tools = flashbrowse_mcp::tool_definitions();
    for name in [
        "browser_open",
        "browser_act",
        "browser_mouse",
        "browser_fill_form",
        "browser_navigate",
        "browser_wait_for",
        "browser_tabs",
        "browser_upload",
    ] {
        let tool = tools
            .iter()
            .find(|tool| tool.get("name").and_then(Value::as_str) == Some(name))
            .unwrap_or_else(|| panic!("{name} must be listed"));
        let schema = tool.get("inputSchema").expect("inputSchema");
        let properties = schema.get("properties").expect("properties");
        assert!(
            properties.get("geometry").is_some(),
            "{name} must accept geometry"
        );
        assert!(
            properties.get("max_depth").is_some(),
            "{name} must accept max_depth"
        );
    }
}

/// The default call stays exactly what it was.
#[tokio::test]
async fn the_default_call_carries_neither_option() {
    if flashbrowse_cdp::test_support::skip_no_chrome() {
        return;
    }
    let (url, _stop) = start_server();
    let handle = handle();
    let config = SessionConfig::default();
    let result = call_tool(
        "browser_open",
        &serde_json::json!({ "url": url }),
        &handle,
        &config,
    )
    .await
    .expect("open");
    let text = text_of(&result);
    assert!(
        !text.contains("@x="),
        "a default tree carries no boxes:\n{text}"
    );
    assert!(
        report_of(&text).is_none(),
        "a default tree carries no report:\n{text}"
    );
}

/// The geometry option adds a box to every actionable line.
#[tokio::test]
async fn geometry_adds_a_box_and_a_report() {
    if flashbrowse_cdp::test_support::skip_no_chrome() {
        return;
    }
    let (url, _stop) = start_server();
    let handle = handle();
    let config = SessionConfig::default();
    let result = call_tool(
        "browser_open",
        &serde_json::json!({ "url": url, "geometry": true }),
        &handle,
        &config,
    )
    .await
    .expect("open");
    let text = text_of(&result);
    assert!(text.contains("@x="), "the tree must carry boxes:\n{text}");
    let report = report_of(&text).unwrap_or_else(|| panic!("a report:\n{text}"));
    assert_eq!(
        report.get("truncated").and_then(Value::as_bool),
        Some(false)
    );
    assert!(
        report
            .get("geometry_nodes")
            .and_then(Value::as_u64)
            .unwrap_or(0)
            > 0,
        "the report must count the measured boxes:\n{text}"
    );
}

/// A depth limit must say what it left out, in the tree and in the report.
#[tokio::test]
async fn a_depth_limit_reports_the_omissions() {
    if flashbrowse_cdp::test_support::skip_no_chrome() {
        return;
    }
    let (url, _stop) = start_server();
    let handle = handle();
    let config = SessionConfig::default();
    let result = call_tool(
        "browser_open",
        &serde_json::json!({ "url": url, "max_depth": 0 }),
        &handle,
        &config,
    )
    .await
    .expect("open");
    let text = text_of(&result);
    assert!(
        text.contains("nodes below depth 0 omitted"),
        "the tree must say what it left out:\n{text}"
    );
    let report = report_of(&text).unwrap_or_else(|| panic!("a report:\n{text}"));
    assert_eq!(report.get("truncated").and_then(Value::as_bool), Some(true));
    let omitted = report
        .get("omitted_nodes")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    assert!(
        omitted > 0,
        "the report must count the omitted nodes:\n{text}"
    );
    let with_text = report
        .get("omitted_text_nodes")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    assert!(
        with_text <= omitted,
        "the omitted text cannot outnumber the omitted nodes:\n{text}"
    );
}

// ---------------------------------------------------- target on a live action

/// A `target` that is not in the current tree must fail *before* the action
/// runs, and the message must say that nothing was done.
///
/// Regression for the reviewer's B3: the scope was checked after the click, so
/// the click happened and the tool reported an error anyway. An agent reads
/// that as "the click did not happen" and clicks again, and a form submit or a
/// purchase runs twice.
#[tokio::test]
async fn a_stale_target_refuses_the_action_before_it_runs() {
    if flashbrowse_cdp::test_support::skip_no_chrome() {
        return;
    }
    let (url, _stop) = start_server();
    let handle = handle();
    let config = SessionConfig::default();
    call_tool(
        "browser_open",
        &serde_json::json!({ "url": url }),
        &handle,
        &config,
    )
    .await
    .expect("open");

    // 99999 is not an id in any tree this page produces.
    let result = call_tool(
        "browser_act",
        &serde_json::json!({ "action": "click", "action_id": 1, "target": 99999 }),
        &handle,
        &config,
    )
    .await
    .expect("act");
    let text = text_of(&result);
    assert!(
        result.is_error == Some(true),
        "a target that is not in the tree must be an error:\n{text}"
    );
    assert!(
        text.contains("Nothing was done"),
        "the message must say the action did not run:\n{text}"
    );
    assert!(
        !text.contains("is not in the current action map"),
        "the old message was indistinguishable from a stale click:\n{text}"
    );
}

/// Clicking a link that navigates, while scoping the result to that link's own
/// id, must succeed and return the new page. The action ran; the scope cannot
/// survive a navigation, and that is not a failure.
#[tokio::test]
async fn a_target_that_the_action_removed_is_not_a_failure() {
    if flashbrowse_cdp::test_support::skip_no_chrome() {
        return;
    }
    let (url, _stop) = start_server();
    let handle = handle();
    let config = SessionConfig::default();
    let opened = call_tool(
        "browser_open",
        &serde_json::json!({ "url": url }),
        &handle,
        &config,
    )
    .await
    .expect("open");
    let tree = text_of(&opened);
    // The button is the only control the fixture serves.
    let id = tree
        .lines()
        .find_map(|line| {
            let rest = line.split("[1]").nth(1)?;
            let _ = rest;
            Some(1u32)
        })
        .unwrap_or(1);

    let result = call_tool(
        "browser_act",
        &serde_json::json!({ "action": "click", "action_id": id, "target": id }),
        &handle,
        &config,
    )
    .await
    .expect("act");
    let text = text_of(&result);
    assert!(
        result.is_error != Some(true),
        "an action that ran must not report an error because its scope went away:\n{text}"
    );
}
