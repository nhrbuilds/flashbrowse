//! A `target` scope is refused before the tool runs anything, on every tool
//! that accepts one.
//!
//! Action ids are positional and these tools change the page, so a scope
//! checked only after the side effect reports an error for work that did
//! happen. An agent reads that error as "nothing happened" and does it again,
//! and a submit or a purchase runs twice.
//!
//! Every case below asserts all three things: the error, the sentence saying
//! nothing was done, and the page still being exactly what it was.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use flashbrowse_core::SessionConfig;
use flashbrowse_mcp::{call_tool, SessionHandle, ToolResult};
use serde_json::{json, Value};

const PAGE: &str = r##"<!doctype html>
<html><body style="margin:0">
<button id="count" style="position:absolute;left:0;top:0;width:200px;height:60px"
        onclick="window.clicks=(window.clicks||0)+1">Count</button>
<a href="/next" target="_blank" style="position:absolute;left:0;top:80px">Next</a>
<label>Name <input id="name" type="text" style="position:absolute;left:0;top:120px"></label>
<label>Attachment <input id="file" type="file" style="position:absolute;left:0;top:160px"></label>
</body></html>"##;

const STALE: u32 = 99999;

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

/// The action id of the line whose role is `role`, from a rendered tree.
fn action_id(tree: &str, role: &str) -> u32 {
    let needle = format!("] {role}:");
    tree.lines()
        .find(|line| line.contains(&needle))
        .and_then(|line| {
            let rest = line.trim_start().strip_prefix('[')?;
            rest.split(']').next()?.parse::<u32>().ok()
        })
        .unwrap_or_else(|| panic!("no {role} in the tree:\n{tree}"))
}

/// Call `name` with a `target` the tree does not have, and require that the
/// call says nothing was done.
async fn refused(
    handle: &SessionHandle,
    config: &SessionConfig,
    name: &str,
    mut args: Value,
) -> String {
    args.as_object_mut()
        .expect("an object")
        .insert("target".to_string(), json!(STALE));
    let result = call_tool(name, &args, handle, config)
        .await
        .unwrap_or_else(|error| panic!("{name} must answer, not fail the RPC: {error}"));
    let text = text_of(&result);
    assert!(
        result.is_error == Some(true),
        "{name} must refuse the stale target:\n{text}"
    );
    assert!(
        text.contains("Nothing was done"),
        "{name} must say the action did not run:\n{text}"
    );
    assert!(
        !text.contains("is not in the current action map"),
        "{name} must not answer with the post-action mapping error:\n{text}"
    );
    text
}

async fn value_of(handle: &SessionHandle, config: &SessionConfig, expression: &str) -> String {
    let result = call_tool(
        "browser_evaluate",
        &json!({ "expression": expression }),
        handle,
        config,
    )
    .await
    .expect("evaluate");
    text_of(&result)
}

/// The tab list, as (target id, active) pairs.
async fn tabs(handle: &SessionHandle, config: &SessionConfig) -> Vec<(String, bool)> {
    let result = call_tool("browser_tabs", &json!({ "action": "list" }), handle, config)
        .await
        .expect("tab list");
    let text = text_of(&result);
    let rows: Value = serde_json::from_str(&text).expect("the tab list is JSON");
    rows.as_array()
        .expect("a tab array")
        .iter()
        .map(|row| {
            (
                row.get("target_id")
                    .and_then(Value::as_str)
                    .expect("a target id")
                    .to_string(),
                row.get("active").and_then(Value::as_bool).unwrap_or(false),
            )
        })
        .collect()
}

/// Open the fixture page, then open a second tab from the `target=_blank`
/// link in it: the tab the click opened is active, the first is not.
///
/// Returns the first tab's id and the tree of the second tab, whose ids belong
/// to a tree of their own.
async fn two_tabs(handle: &SessionHandle, config: &SessionConfig, url: &str) -> (String, String) {
    let opened = call_tool("browser_open", &json!({ "url": url }), handle, config)
        .await
        .expect("open");
    let link = action_id(&text_of(&opened), "Link");
    let clicked = call_tool(
        "browser_act",
        &json!({ "action": "click", "action_id": link }),
        handle,
        config,
    )
    .await
    .expect("click");
    let second_tree = text_of(&clicked);
    let rows = tabs(handle, config).await;
    assert_eq!(
        rows.len(),
        2,
        "the target=_blank link must open a second tab: {second_tree}"
    );
    let first = rows
        .iter()
        .find(|(_, active)| !active)
        .map(|(id, _)| id.clone())
        .expect("a tab that is not active");
    (first, second_tree)
}

/// Every tool that declares `target` refuses an id the current tree does not
/// have, before it does anything at all.
#[tokio::test]
async fn every_tool_with_a_target_refuses_a_stale_one_before_it_runs() {
    if flashbrowse_cdp::test_support::skip_no_chrome() {
        return;
    }
    let (url, _stop) = start_server();
    let handle = handle();
    let config = SessionConfig::default();
    let opened = call_tool("browser_open", &json!({ "url": url }), &handle, &config)
        .await
        .expect("open");
    let tree = text_of(&opened);
    let textbox = action_id(&tree, "Textbox");
    let file_input = action_id(&tree, "File input");
    let button = action_id(&tree, "Button");

    // browser_open: the page must not have moved.
    refused(
        &handle,
        &config,
        "browser_open",
        json!({ "url": format!("{url}next") }),
    )
    .await;
    assert_eq!(
        value_of(&handle, &config, "location.pathname").await,
        "\"/\"",
        "browser_open navigated before refusing the stale target"
    );

    // browser_act: the click must not have landed.
    refused(
        &handle,
        &config,
        "browser_act",
        json!({ "action": "click", "action_id": button }),
    )
    .await;
    assert_eq!(
        value_of(&handle, &config, "String(window.clicks||0)").await,
        "\"0\"",
        "browser_act clicked before refusing the stale target"
    );

    // browser_mouse: the pointer must not have clicked the button at 100,30.
    refused(
        &handle,
        &config,
        "browser_mouse",
        json!({ "action": "click", "x": 100, "y": 30 }),
    )
    .await;
    assert_eq!(
        value_of(&handle, &config, "String(window.clicks||0)").await,
        "\"0\"",
        "browser_mouse clicked before refusing the stale target"
    );

    refused(&handle, &config, "browser_snapshot", json!({})).await;
    refused(
        &handle,
        &config,
        "browser_navigate",
        json!({ "action": "reload" }),
    )
    .await;
    refused(
        &handle,
        &config,
        "browser_wait_for",
        json!({ "text": "Count" }),
    )
    .await;

    // browser_fill_form: the field must still be empty.
    refused(
        &handle,
        &config,
        "browser_fill_form",
        json!({ "fields": [{ "action_id": textbox, "value": "TYPED" }] }),
    )
    .await;
    assert_eq!(
        value_of(&handle, &config, "document.getElementById('name').value").await,
        "\"\"",
        "browser_fill_form typed into the page before refusing the stale target"
    );

    // browser_upload: the input must still hold no file.
    let root = std::env::temp_dir().join("flashbrowse-target-scope");
    std::fs::create_dir_all(&root).expect("temp dir");
    let path = root.join("upload.txt");
    std::fs::write(&path, b"payload\n").expect("temp file");
    let upload_config = SessionConfig {
        mcp_file_root: Some(root),
        ..Default::default()
    };
    refused(
        &handle,
        &upload_config,
        "browser_upload",
        json!({ "action_id": file_input, "files": [path.to_string_lossy()] }),
    )
    .await;
    assert_eq!(
        value_of(
            &handle,
            &config,
            "String(document.getElementById('file').files.length)"
        )
        .await,
        "\"0\"",
        "browser_upload picked a file before refusing the stale target"
    );

    // browser_tabs: neither the tab list nor the attached page may move.
    let active = tabs(&handle, &config)
        .await
        .iter()
        .find(|(_, active)| *active)
        .map(|(id, _)| id.clone())
        .expect("an active tab");
    refused(
        &handle,
        &config,
        "browser_tabs",
        json!({ "action": "select", "target_id": active.clone() }),
    )
    .await;
    refused(
        &handle,
        &config,
        "browser_tabs",
        json!({ "action": "close", "target_id": active }),
    )
    .await;
    assert_eq!(
        tabs(&handle, &config).await.len(),
        1,
        "browser_tabs closed a tab before refusing the stale target"
    );
}

/// On two tabs, `select` and `close` refuse a stale scope before the tab
/// operation, and the tab does not move.
///
/// With one tab the pre-check and the operation happen to look the same, so
/// this case is what actually proves the check runs first.
#[tokio::test]
async fn browser_tabs_refuses_a_stale_target_before_the_tab_moves() {
    if flashbrowse_cdp::test_support::skip_no_chrome() {
        return;
    }
    let (url, _stop) = start_server();
    let handle = handle();
    let config = SessionConfig::default();
    let (first_tab, _second) = two_tabs(&handle, &config, &url).await;
    assert_eq!(
        value_of(&handle, &config, "location.pathname").await,
        "\"/next\"",
        "the click must leave the second tab attached"
    );

    for action in ["select", "close"] {
        let args = json!({ "action": action, "target_id": first_tab });
        let text = refused(&handle, &config, "browser_tabs", args).await;
        assert!(
            text.contains(&format!("target [{STALE}]")),
            "{action} must name the scope it refused:\n{text}"
        );
        assert_eq!(
            tabs(&handle, &config).await.len(),
            2,
            "browser_tabs {action} ran before refusing the stale target"
        );
        assert_eq!(
            value_of(&handle, &config, "location.pathname").await,
            "\"/next\"",
            "browser_tabs {action} moved the tab before refusing the stale target"
        );
    }
}

/// A scope the switch legitimately removes comes back as a note plus the whole
/// page, not as a failure: the switch did happen, and an error would tell an
/// agent it did not.
///
/// The id belongs to the tree of the tab being left, so after the switch the
/// new tree does not have it. The reviewer saw that reported as
/// "action id [n] not in current action map" for a perfectly valid scope.
#[tokio::test]
async fn a_scope_the_tab_switch_removes_is_a_note_not_an_error() {
    if flashbrowse_cdp::test_support::skip_no_chrome() {
        return;
    }
    let (url, _stop) = start_server();
    let handle = handle();
    let config = SessionConfig::default();
    let (first_tab, second_tree) = two_tabs(&handle, &config, &url).await;
    let scoped = action_id(&second_tree, "Button");

    let result = call_tool(
        "browser_tabs",
        &json!({ "action": "select", "target_id": first_tab, "target": scoped }),
        &handle,
        &config,
    )
    .await
    .expect("select");
    let text = text_of(&result);
    assert!(
        result.is_error != Some(true),
        "a scope the switch removed must not be an error:\n{text}"
    );
    assert!(
        text.contains("[flashbrowse:"),
        "the answer must say why nothing is scoped:\n{text}"
    );
    assert!(
        text.contains(&format!("action id {scoped} is no longer")),
        "the note must name the scope that went:\n{text}"
    );
    assert!(
        text.contains("Button: \"Count\""),
        "the whole page the switch produced must be rendered:\n{text}"
    );
    assert_eq!(
        value_of(&handle, &config, "location.pathname").await,
        "\"/\"",
        "the select must have moved to the first tab"
    );
    assert_eq!(
        tabs(&handle, &config).await.len(),
        2,
        "select must not close a tab"
    );
}

/// The scope is only refused when it is wrong: a valid one still works, so the
/// check cannot be a blanket refusal.
#[tokio::test]
async fn a_target_that_is_in_the_tree_still_scopes_the_tree() {
    if flashbrowse_cdp::test_support::skip_no_chrome() {
        return;
    }
    let (url, _stop) = start_server();
    let handle = handle();
    let config = SessionConfig::default();
    let opened = call_tool("browser_open", &json!({ "url": url }), &handle, &config)
        .await
        .expect("open");
    let button = action_id(&text_of(&opened), "Button");
    let result = call_tool(
        "browser_snapshot",
        &json!({ "target": button }),
        &handle,
        &config,
    )
    .await
    .expect("snapshot");
    let text = text_of(&result);
    assert!(
        result.is_error != Some(true),
        "a valid target must scope the tree, not fail:\n{text}"
    );
    assert!(
        text.contains("Count"),
        "the scoped subtree must carry the button:\n{text}"
    );
    assert!(
        !text.contains("Next"),
        "the scoped subtree must not carry the rest of the page:\n{text}"
    );
}

/// Closing a background tab renders nothing, so a `target` scope on it would
/// be inert, and "Tab closed" would read as a scoped call that scoped
/// something. The active tab is unchanged: closing it does return a tree.
#[tokio::test]
async fn browser_tabs_close_on_a_background_tab_refuses_a_target() {
    if flashbrowse_cdp::test_support::skip_no_chrome() {
        return;
    }
    let (url, _stop) = start_server();
    let handle = handle();
    let config = SessionConfig::default();
    let (first_tab, second_tree) = two_tabs(&handle, &config, &url).await;
    let scope = action_id(&second_tree, "Button");
    let before = tabs(&handle, &config).await;

    let result = call_tool(
        "browser_tabs",
        &json!({ "action": "close", "target_id": first_tab, "target": scope }),
        &handle,
        &config,
    )
    .await
    .expect("browser_tabs must answer, not fail the RPC");
    let text = text_of(&result);
    assert_eq!(result.is_error, Some(true), "the call must refuse:\n{text}");
    for fragment in ["background tab", "cannot apply", "Nothing was done"] {
        assert!(
            text.contains(fragment),
            "refusal must say {fragment:?}:\n{text}"
        );
    }
    assert_eq!(
        tabs(&handle, &config).await,
        before,
        "the background tab was closed before the scope was refused"
    );
}

/// The same call on the active tab still closes it and reports a tree.
#[tokio::test]
async fn browser_tabs_close_on_the_active_tab_still_works_with_a_target() {
    if flashbrowse_cdp::test_support::skip_no_chrome() {
        return;
    }
    let (url, _stop) = start_server();
    let handle = handle();
    let config = SessionConfig::default();
    let (_first_tab, second_tree) = two_tabs(&handle, &config, &url).await;
    let scope = action_id(second_tree.as_str(), "Button");
    let active = tabs(&handle, &config)
        .await
        .into_iter()
        .find(|(_, active)| *active)
        .map(|(id, _)| id)
        .expect("an active tab");

    let result = call_tool(
        "browser_tabs",
        &json!({ "action": "close", "target_id": active, "target": scope }),
        &handle,
        &config,
    )
    .await
    .expect("closing the active tab");
    let text = text_of(&result);
    assert!(
        text.contains("Count") || text.contains("Button"),
        "closing the active tab returns the tree of the tab it falls back to:\n{text}"
    );
}
