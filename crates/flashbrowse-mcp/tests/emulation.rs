//! The emulation knobs and tap through the MCP tools.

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
<button id="target" style="position:absolute;left:40px;top:60px;width:200px;height:60px">Tap me</button>
<script>
window.__events = [];
for (const type of ['touchstart','touchend','click']) {
  document.addEventListener(type, function (e) {
    window.__events.push({ type: type, target: e.target && e.target.id });
  }, true);
}
</script>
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

/// Read a boolean from the page through the evaluate tool.
async fn page_bool(handle: &SessionHandle, expression: &str) -> bool {
    let result = call(
        handle,
        "browser_evaluate",
        serde_json::json!({ "expression": expression }),
    )
    .await;
    assert!(!failed(&result), "{}", text_of(&result));
    text_of(&result).trim() == "true"
}

/// The knobs reach the page, a knob the call does not mention keeps its
/// value, and reset clears all of them.
#[tokio::test]
async fn emulate_knobs_reach_the_page_and_reset_clears_them() {
    if flashbrowse_cdp::test_support::skip_no_chrome() {
        return;
    }
    let (url, _stop) = start_server();
    let handle = handle();
    let opened = call(&handle, "browser_open", serde_json::json!({ "url": url })).await;
    assert!(!failed(&opened), "{}", text_of(&opened));

    let dark = "window.matchMedia('(prefers-color-scheme: dark)').matches";
    let motion = "window.matchMedia('(prefers-reduced-motion: reduce)').matches";
    // The host may already ask for reduced motion, so the test reads the
    // preference the page has and compares against it. Asserting a fixed
    // default would fail on a machine whose system setting asks for reduced
    // motion, and it would say nothing about the emulation.
    let motion_before = page_bool(&handle, motion).await;

    let emulated = call(
        &handle,
        "browser_emulate",
        serde_json::json!({
            "color_scheme": "dark",
            "reduced_motion": "reduce"
        }),
    )
    .await;
    assert!(!failed(&emulated), "{}", text_of(&emulated));
    assert!(page_bool(&handle, dark).await, "the page must see dark");
    assert!(
        page_bool(&handle, motion).await,
        "the page must see the reduced motion preference"
    );

    // A knob the call does not mention keeps its value.
    let emulated = call(
        &handle,
        "browser_emulate",
        serde_json::json!({ "color_scheme": "light" }),
    )
    .await;
    assert!(!failed(&emulated), "{}", text_of(&emulated));
    assert!(!page_bool(&handle, dark).await, "the page must see light");
    assert!(
        page_bool(&handle, motion).await,
        "the reduced motion preference must survive a call that does not mention it"
    );

    // The reset clears every override.
    let emulated = call(
        &handle,
        "browser_emulate",
        serde_json::json!({ "reset": true }),
    )
    .await;
    assert!(!failed(&emulated), "{}", text_of(&emulated));
    assert_eq!(
        page_bool(&handle, motion).await,
        motion_before,
        "the reset must give the page its own motion preference back"
    );
}

/// An unknown value for a knob is rejected, not guessed.
#[tokio::test]
async fn an_unknown_knob_value_is_rejected() {
    if flashbrowse_cdp::test_support::skip_no_chrome() {
        return;
    }
    let (url, _stop) = start_server();
    let handle = handle();
    let opened = call(&handle, "browser_open", serde_json::json!({ "url": url })).await;
    assert!(!failed(&opened), "{}", text_of(&opened));

    let result = call_tool(
        "browser_emulate",
        &serde_json::json!({ "color_scheme": "sepia" }),
        &handle,
        &SessionConfig::default(),
    )
    .await;
    assert!(
        result.is_err(),
        "an unknown color scheme must be an invalid-params error"
    );
}

/// A tap through browser_mouse sends touch events to the page.
#[tokio::test]
async fn mouse_tap_sends_touch_events() {
    if flashbrowse_cdp::test_support::skip_no_chrome() {
        return;
    }
    let (url, _stop) = start_server();
    let handle = handle();
    let opened = call(&handle, "browser_open", serde_json::json!({ "url": url })).await;
    assert!(!failed(&opened), "{}", text_of(&opened));

    let tapped = call(
        &handle,
        "browser_mouse",
        serde_json::json!({ "action": "tap", "x": 100, "y": 90 }),
    )
    .await;
    assert!(!failed(&tapped), "{}", text_of(&tapped));

    let events = call(
        &handle,
        "browser_evaluate",
        serde_json::json!({ "expression": "JSON.stringify(window.__events)" }),
    )
    .await;
    let text = text_of(&events);
    assert!(
        text.contains("touchstart") && text.contains("touchend"),
        "the tap must send touch events: {text}"
    );
}

/// A tap through browser_act sends touch events to the element.
#[tokio::test]
async fn act_tap_sends_touch_events() {
    if flashbrowse_cdp::test_support::skip_no_chrome() {
        return;
    }
    let (url, _stop) = start_server();
    let handle = handle();
    let opened = call(&handle, "browser_open", serde_json::json!({ "url": url })).await;
    assert!(!failed(&opened), "{}", text_of(&opened));

    let tapped = call(
        &handle,
        "browser_act",
        serde_json::json!({ "action": "tap", "selector": "#target" }),
    )
    .await;
    assert!(!failed(&tapped), "{}", text_of(&tapped));

    let events = call(
        &handle,
        "browser_evaluate",
        serde_json::json!({ "expression": "JSON.stringify(window.__events)" }),
    )
    .await;
    let text = text_of(&events);
    assert!(
        text.contains("touchstart"),
        "the tap must send a touch event: {text}"
    );
}

/// The touch knob reports the number of touch points the page actually
/// sees, so a caller is never told a number the page does not report.
#[tokio::test]
async fn the_touch_knob_reports_what_the_page_sees() {
    if flashbrowse_cdp::test_support::skip_no_chrome() {
        return;
    }
    let (url, _stop) = start_server();
    let handle = handle();
    let opened = call(&handle, "browser_open", serde_json::json!({ "url": url })).await;
    assert!(!failed(&opened), "{}", text_of(&opened));

    let emulated = call(
        &handle,
        "browser_emulate",
        serde_json::json!({ "touch": true, "max_touch_points": 5 }),
    )
    .await;
    assert!(!failed(&emulated), "{}", text_of(&emulated));
    let text = text_of(&emulated);

    let reported = call(
        &handle,
        "browser_evaluate",
        serde_json::json!({ "expression": "navigator.maxTouchPoints" }),
    )
    .await;
    let reported = text_of(&reported).trim().to_string();
    if reported == "5" {
        assert!(
            !text.contains("note:"),
            "the tool must not warn when the page reports the requested count"
        );
    } else {
        assert!(
            text.contains("note:") && text.contains("maxTouchPoints"),
            "the tool must say what the page reports instead of claiming the count: {text}"
        );
    }
}
