//! Breaking-point stress and torture tests for Firefox WebDriver BiDi
//! over the full MCP -> Core -> BiDi -> Firefox stack.

use std::io::{BufRead, BufReader as StdBufReader, Write};
use std::net::{Shutdown, TcpListener};
use std::sync::Arc;
use std::time::Duration;

use flashbrowse_core::{BrowserEngine, SessionConfig};
use flashbrowse_mcp::server::serve;
use serde_json::{json, Value};
use tokio::io::{duplex, AsyncBufReadExt, AsyncWriteExt, BufReader};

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
    let mut line = String::new();
    client_lines.read_line(&mut line).await.unwrap();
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

fn assert_tool_ok(resp: &Value) {
    assert!(resp.get("error").is_none(), "JSON-RPC error: {resp}");
    let is_error = resp
        .get("result")
        .and_then(|r| r.get("isError"))
        .and_then(|v| v.as_bool());
    assert_ne!(
        is_error,
        Some(true),
        "tool returned isError (request id {:?}): {}",
        resp.get("id"),
        tool_text(resp)
    );
}

/// Value returned by `browser_evaluate`.
///
/// The tool prints the serialized JS value, so a page-side `JSON.stringify`
/// arrives as a JSON string that has to be unwrapped once more.
fn evaluated_value(resp: &Value) -> Value {
    let outer: Value =
        serde_json::from_str(&tool_text(resp)).expect("browser_evaluate result must be JSON");
    match outer {
        Value::String(inner) => serde_json::from_str(&inner).unwrap_or(Value::String(inner)),
        other => other,
    }
}

fn action_id_for(tree: &str, needle: &str) -> u32 {
    tree.lines()
        .filter(|l| l.contains(needle) && l.trim_start().starts_with('['))
        .find_map(|l| {
            let rest = l.trim_start().strip_prefix('[')?;
            let digits = rest.split(']').next()?;
            digits.parse::<u32>().ok()
        })
        .unwrap_or_else(|| panic!("missing action_id for {needle} in:\n{tree}"))
}

fn spawn_raw_http<F>(handler: F) -> u16
where
    F: Fn(&str, &str) -> (&'static str, &'static str, String) + Send + Sync + 'static,
{
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = listener.local_addr().unwrap().port();
    let handler = Arc::new(handler);
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let handler = Arc::clone(&handler);
            std::thread::spawn(move || {
                let mut stream = stream;
                let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                let mut head = String::new();
                if let Ok(cloned) = stream.try_clone() {
                    let mut reader = StdBufReader::new(cloned);
                    let mut line = String::new();
                    while reader.read_line(&mut line).unwrap_or(0) > 0 {
                        if line == "\r\n" || line == "\n" {
                            break;
                        }
                        head.push_str(&line);
                        line.clear();
                    }
                }
                if head.is_empty() {
                    return;
                }
                let path = head
                    .lines()
                    .next()
                    .and_then(|l| l.split_whitespace().nth(1))
                    .unwrap_or("/");
                let (status, content_type, body) = handler(path, &head);
                let resp = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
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

async fn init_ff_mcp() -> (
    tokio::io::WriteHalf<tokio::io::DuplexStream>,
    BufReader<tokio::io::ReadHalf<tokio::io::DuplexStream>>,
    tokio::task::JoinHandle<Result<(), flashbrowse_mcp::McpError>>,
) {
    let (client_in, server_in) = duplex(1024 * 1024);
    let (server_out, client_out) = duplex(1024 * 1024);
    let (server_in_r, _unused_w) = tokio::io::split(server_in);
    let (_unused_r, client_out_w) = tokio::io::split(client_in);
    let (client_in_r, _unused_w2) = tokio::io::split(client_out);
    let (_unused_r2, server_out_w) = tokio::io::split(server_out);
    drop(_unused_w);
    drop(_unused_r);
    drop(_unused_w2);
    drop(_unused_r2);

    let cfg = SessionConfig {
        engine: BrowserEngine::Firefox,
        ..SessionConfig::default()
    };
    let server = tokio::spawn(async move { serve(server_in_r, server_out_w, cfg).await });
    let mut out = client_out_w;
    let mut lines = BufReader::new(client_in_r);

    let init = roundtrip(
        &mut out,
        &mut lines,
        json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "torture", "version": "1.0"}}}),
    )
    .await;
    assert!(init.get("error").is_none());
    (out, lines, server)
}

#[tokio::test]
async fn ff_torture_large_dom_2000_rows_and_deep_shadow_4_iframes() {
    if !firefox_available("ff_torture_large_dom_2000_rows_and_deep_shadow_4_iframes") {
        return;
    }
    let port = spawn_raw_http(|path, _| {
        match path {
        "/large" => {
            let mut rows = String::with_capacity(128 * 1024);
            for i in 0..2000 {
                rows.push_str(&format!(
                    "<tr><td>Row-{i}</td><td><a href=\"#r{i}\">Link-{i}</a></td></tr>"
                ));
            }
            (
                "200 OK",
                "text/html; charset=utf-8",
                format!("<!doctype html><title>Large2000</title><table>{rows}</table>"),
            )
        }
        "/frame" => (
            "200 OK",
            "text/html; charset=utf-8",
            "<!doctype html><p>SubFrameText</p><button onclick=\"this.textContent='SubHit'\">SubBtn</button>".to_string(),
        ),
        "/shadow" => {
            let mut divs = String::new();
            for i in 0..40 {
                divs.push_str(&format!(
                    "<div onclick=\"this.textContent='Hit-{i}'\">Div-{i}</div>"
                ));
            }
            (
                "200 OK",
                "text/html; charset=utf-8",
                format!(
                    "<!doctype html><title>ShadowFrames</title>
                    {divs}
                    <div id=\"sh\"></div>
                    <script>
                      const sr = document.getElementById('sh').attachShadow({{mode:'open'}});
                      sr.innerHTML = '<div id=\"in\"><slot></slot></div><button onclick=\"this.textContent=\\'ShadowHit\\'\">SBtn</button>';
                      const sr2 = sr.getElementById('in').attachShadow({{mode:'open'}});
                      sr2.innerHTML = '<p>DeepShadowText</p>';
                    </script>
                    <iframe src=\"/frame\" width=\"200\" height=\"60\"></iframe>
                    <iframe src=\"/frame\" width=\"200\" height=\"60\"></iframe>
                    <iframe src=\"/frame\" width=\"200\" height=\"60\"></iframe>
                    <iframe src=\"/frame\" width=\"200\" height=\"60\"></iframe>"
                ),
            )
        }
        _ => ("404 Not Found", "text/plain", "nf".to_string()),
    }
    });

    let (mut out, mut lines, server) = init_ff_mcp().await;

    // 1. 2000-row table
    let r_large = roundtrip(
        &mut out,
        &mut lines,
        json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"browser_open","arguments":{"url":format!("http://127.0.0.1:{port}/large")}}}),
    )
    .await;
    assert_tool_ok(&r_large);
    let t_large = tool_text(&r_large);
    assert!(t_large.contains("Row-0"));
    assert!(t_large.contains("Row-1999"));
    assert!(t_large.contains("Link-1999"));

    // 2. 40 clickable divs + nested shadow roots + 4 iframes
    let r_sh = roundtrip(
        &mut out,
        &mut lines,
        json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"browser_open","arguments":{"url":format!("http://127.0.0.1:{port}/shadow")}}}),
    )
    .await;
    assert_tool_ok(&r_sh);
    let t_sh = tool_text(&r_sh);
    assert!(t_sh.contains("Div-0") && t_sh.contains("Div-39"));
    assert!(t_sh.contains("DeepShadowText"));
    assert!(t_sh.contains("SubFrameText"));

    let sbtn = action_id_for(&t_sh, "SBtn");
    let r_click = roundtrip(
        &mut out,
        &mut lines,
        json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"browser_act","arguments":{"action":"click","action_id":sbtn}}}),
    )
    .await;
    assert_tool_ok(&r_click);
    assert!(tool_text(&r_click).contains("ShadowHit"));

    let sub_btn = action_id_for(&tool_text(&r_click), "SubBtn");
    let r_sub = roundtrip(
        &mut out,
        &mut lines,
        json!({"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"browser_act","arguments":{"action":"click","action_id":sub_btn}}}),
    )
    .await;
    assert_tool_ok(&r_sub);
    assert!(tool_text(&r_sub).contains("SubHit"));

    let _ = roundtrip(
        &mut out,
        &mut lines,
        json!({"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"name":"browser_close","arguments":{}}}),
    )
    .await;
    drop(out);
    let _ = server.await;
}

#[tokio::test]
async fn ff_torture_50_field_fill_form_policy_thrash_and_popups() {
    if !firefox_available("ff_torture_50_field_fill_form_policy_thrash_and_popups") {
        return;
    }
    let port = spawn_raw_http(|path, _| {
        match path {
        "/form50" => {
            let mut inputs = String::new();
            for i in 0..50 {
                let extra = if i == 25 {
                    "oninput=\"const n=document.getElementById('f26'); if(n) n.remove();\""
                } else {
                    ""
                };
                inputs.push_str(&format!(
                    "<input id=\"f{i}\" aria-label=\"Field-{i}\" {extra}>"
                ));
            }
            (
                "200 OK",
                "text/html; charset=utf-8",
                format!("<!doctype html><title>Form50</title><form>{inputs}</form>"),
            )
        }
        "/popup_parent" => (
            "200 OK",
            "text/html; charset=utf-8",
            "<!doctype html><title>Parent</title><button onclick=\"window.open('/popup_child','_blank')\">Spawn</button>".to_string(),
        ),
        "/popup_child" => (
            "200 OK",
            "text/html; charset=utf-8",
            "<!doctype html><title>Child</title><h1>ChildTab</h1>".to_string(),
        ),
        _ => ("404 Not Found", "text/plain", "nf".to_string()),
    }
    });

    let (mut out, mut lines, server) = init_ff_mcp().await;

    // 1. 50-field fill_form with mid-batch DOM removal on field 26
    let r_open = roundtrip(
        &mut out,
        &mut lines,
        json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"browser_open","arguments":{"url":format!("http://127.0.0.1:{port}/form50")}}}),
    )
    .await;
    assert_tool_ok(&r_open);
    let tree = tool_text(&r_open);
    let mut fields = Vec::new();
    for i in 0..50 {
        let id = action_id_for(&tree, &format!("Field-{i}\""));
        fields.push(json!({"action_id": id, "value": format!("val-{i}")}));
    }
    let r_fill = roundtrip(
        &mut out,
        &mut lines,
        json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"browser_fill_form","arguments":{"fields": fields}}}),
    )
    .await;
    assert_eq!(r_fill["result"]["isError"], json!(true));
    let fill_txt = tool_text(&r_fill);
    assert!(
        fill_txt.contains("stopped at field"),
        "expected partial stop on removed f26:\n{fill_txt}"
    );
    assert!(
        !fill_txt.contains("Field-26"),
        "removed Field-26 still in tree:\n{fill_txt}"
    );

    // 2. Live policy thrash x15 interleaved with screenshots
    for (idx, pol) in ["full-render", "text-only", "agent-default"]
        .iter()
        .cycle()
        .take(15)
        .enumerate()
    {
        let id = 10 + idx as u64 * 2;
        let rp = roundtrip(
            &mut out,
            &mut lines,
            json!({"jsonrpc":"2.0","id":id,"method":"tools/call","params":{"name":"browser_open","arguments":{"url":format!("http://127.0.0.1:{port}/popup_parent"),"resource_policy": pol}}}),
        )
        .await;
        assert_tool_ok(&rp);
        if idx % 3 == 0 {
            let rs = roundtrip(
                &mut out,
                &mut lines,
                json!({"jsonrpc":"2.0","id":id + 1,"method":"tools/call","params":{"name":"browser_screenshot","arguments":{}}}),
            )
            .await;
            assert_tool_ok(&rs);
        }
    }

    // 3. Popup storm x6 (open, list, switch, close)
    let r_pop = roundtrip(
        &mut out,
        &mut lines,
        json!({"jsonrpc":"2.0","id":100,"method":"tools/call","params":{"name":"browser_open","arguments":{"url":format!("http://127.0.0.1:{port}/popup_parent")}}}),
    )
    .await;
    assert_tool_ok(&r_pop);
    let spawn_id = action_id_for(&tool_text(&r_pop), "Spawn");
    for round in 0..6u64 {
        let base_id = 200 + round * 10;
        let rc = roundtrip(
            &mut out,
            &mut lines,
            json!({"jsonrpc":"2.0","id":base_id,"method":"tools/call","params":{"name":"browser_act","arguments":{"action":"click","action_id":spawn_id}}}),
        )
        .await;
        assert_tool_ok(&rc);
        let rt = roundtrip(
            &mut out,
            &mut lines,
            json!({"jsonrpc":"2.0","id":base_id + 1,"method":"tools/call","params":{"name":"browser_tabs","arguments":{"action":"list"}}}),
        )
        .await;
        assert_tool_ok(&rt);
        let tabs_json: Value = serde_json::from_str(&tool_text(&rt)).unwrap();
        let child_id = tabs_json
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["url"].as_str().unwrap_or("").contains("popup_child"))
            .expect("child tab")["target_id"]
            .as_str()
            .unwrap()
            .to_string();
        let r_sel = roundtrip(
            &mut out,
            &mut lines,
            json!({"jsonrpc":"2.0","id":base_id + 2,"method":"tools/call","params":{"name":"browser_tabs","arguments":{"action":"select","target_id":child_id}}}),
        )
        .await;
        assert_tool_ok(&r_sel);
        assert!(tool_text(&r_sel).contains("ChildTab"));
        let r_cls = roundtrip(
            &mut out,
            &mut lines,
            json!({"jsonrpc":"2.0","id":base_id + 3,"method":"tools/call","params":{"name":"browser_tabs","arguments":{"action":"close","target_id":child_id}}}),
        )
        .await;
        assert_tool_ok(&r_cls);
    }

    let _ = roundtrip(
        &mut out,
        &mut lines,
        json!({"jsonrpc":"2.0","id":999,"method":"tools/call","params":{"name":"browser_close","arguments":{}}}),
    )
    .await;
    drop(out);
    let _ = server.await;
}

#[tokio::test]
async fn ff_torture_route_burst_overflow_and_context_churn() {
    if !firefox_available("ff_torture_route_burst_overflow_and_context_churn") {
        return;
    }
    let port = spawn_raw_http(|path, _| match path {
        "/burst" => {
            let big = "Z".repeat(80 * 1024);
            (
                "200 OK",
                "text/html; charset=utf-8",
                format!(
                    "<!doctype html><title>Burst</title><h1>Burst</h1>
                    <script>
                      for (let i = 0; i < 250; i++) console.log('overflow-' + i);
                      window.__burstResults = null;
                      window.__runBurst = async () => {{
                        const reqs = [];
                        for (let i = 0; i < 60; i++) reqs.push(fetch('/item/' + i).then(r => r.text()).catch(() => 'ERR'));
                        const results = await Promise.all(reqs);
                        window.__burstResults = results;
                        return results;
                      }};
                    </script>
                    <div id=\"big\" style=\"display:none\">{big}</div>"
                ),
            )
        }
        "/big-api" => ("200 OK", "text/plain", "B".repeat(80 * 1024)),
        p if p.starts_with("/item/") => ("200 OK", "text/plain", format!("live:{p}")),
        _ => ("404 Not Found", "text/plain", "nf".to_string()),
    });

    let (mut out, mut lines, server) = init_ff_mcp().await;

    // Open initial blank page so session exists before browser_route.
    assert_tool_ok(
        &roundtrip(
            &mut out,
            &mut lines,
            json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"browser_open","arguments":{"url":"about:blank"}}}),
        )
        .await,
    );

    // 1. Add mock + abort route rules and invalid route check
    let bad_route = roundtrip(
        &mut out,
        &mut lines,
        json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"browser_route","arguments":{"action":"add","url_pattern":"*item/1*","status":999}}}),
    )
    .await;
    assert!(
        bad_route.get("error").is_some() || bad_route["result"]["isError"] == json!(true),
        "expected invalid route status error: {bad_route}"
    );

    assert_tool_ok(
        &roundtrip(
            &mut out,
            &mut lines,
            json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"browser_route","arguments":{"action":"add","url_pattern":"*/item/0","status":200,"content_type":"text/plain","body":"MOCKED0"}}}),
        )
        .await,
    );
    assert_tool_ok(
        &roundtrip(
            &mut out,
            &mut lines,
            json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"browser_route","arguments":{"action":"add","url_pattern":"*/item/1","abort":true}}}),
        )
        .await,
    );

    assert_tool_ok(
        &roundtrip(
            &mut out,
            &mut lines,
            json!({"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"browser_open","arguments":{"url":format!("http://127.0.0.1:{port}/burst")}}}),
        )
        .await,
    );

    let r_burst = roundtrip(
        &mut out,
        &mut lines,
        json!({"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"name":"browser_evaluate","arguments":{"expression":"window.__runBurst().then(() => true)"}}}),
    )
    .await;
    assert_tool_ok(&r_burst);
    // `browser_evaluate` does not await promises, so the resolved burst is read
    // back from `window.__burstResults` once it lands.
    let mut burst_results = Value::Null;
    for attempt in 0..40u32 {
        let probe = roundtrip(
            &mut out,
            &mut lines,
            json!({"jsonrpc":"2.0","id":100 + attempt,"method":"tools/call","params":{"name":"browser_evaluate","arguments":{"expression":"window.__burstResults ? JSON.stringify([window.__burstResults[0], window.__burstResults[1], window.__burstResults[2], window.__burstResults.length]) : null"}}}),
        )
        .await;
        assert_tool_ok(&probe);
        let value = evaluated_value(&probe);
        if !value.is_null() {
            burst_results = value;
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(
        !burst_results.is_null(),
        "the burst never stored its results"
    );
    assert_eq!(
        burst_results[0],
        json!("MOCKED0"),
        "the mock route did not serve its body: {burst_results}"
    );
    assert_eq!(
        burst_results[1],
        json!("ERR"),
        "the abort route did not fail the request: {burst_results}"
    );
    assert_eq!(
        burst_results[2],
        json!("live:/item/2"),
        "an unrouted request must still reach the server: {burst_results}"
    );
    assert_eq!(
        burst_results[3],
        json!(60),
        "all 60 burst requests must settle: {burst_results}"
    );

    let r_con = roundtrip(
        &mut out,
        &mut lines,
        json!({"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"browser_console","arguments":{}}}),
    )
    .await;
    assert_tool_ok(&r_con);
    let con_arr: Value = serde_json::from_str(&tool_text(&r_con)).unwrap();
    assert_eq!(con_arr.as_array().unwrap().len(), 200);
    assert_eq!(con_arr[0]["text"], "overflow-50");

    // 2. Large response truncation (>64 KiB)
    let _ = roundtrip(
        &mut out,
        &mut lines,
        json!({"jsonrpc":"2.0","id":8,"method":"tools/call","params":{"name":"browser_evaluate","arguments":{"expression":"fetch('/big-api').then(() => true)"}}}),
    )
    .await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    let r_net = roundtrip(
        &mut out,
        &mut lines,
        json!({"jsonrpc":"2.0","id":9,"method":"tools/call","params":{"name":"browser_network","arguments":{}}}),
    )
    .await;
    assert_tool_ok(&r_net);
    let net_arr: Value = serde_json::from_str(&tool_text(&r_net)).unwrap();
    // The entry has to be there: a missing one means the request never
    // reached the network log, which is a failure, not a skip.
    let big_entry = net_arr
        .as_array()
        .expect("network log must be an array")
        .iter()
        .find(|e| e["url"].as_str().unwrap_or("").contains("/big-api"))
        .unwrap_or_else(|| panic!("no /big-api entry in the network log: {net_arr}"));
    let req_id = big_entry["request_id"]
        .as_str()
        .expect("/big-api entry must carry a request_id");
    let r_body = roundtrip(
        &mut out,
        &mut lines,
        json!({"jsonrpc":"2.0","id":10,"method":"tools/call","params":{"name":"browser_network","arguments":{"action":"body","request_id": req_id}}}),
    )
    .await;
    assert_tool_ok(&r_body);
    assert!(
        tool_text(&r_body).contains("...(truncated)"),
        "an 80 KiB body must be reported as truncated: {}",
        tool_text(&r_body)
    );

    assert_tool_ok(
        &roundtrip(
            &mut out,
            &mut lines,
            json!({"jsonrpc":"2.0","id":11,"method":"tools/call","params":{"name":"browser_route","arguments":{"action":"clear"}}}),
        )
        .await,
    );

    // 3. Isolated context churn x8
    for i in 0..8u64 {
        let name = format!("iso-{i}");
        let rc = roundtrip(
            &mut out,
            &mut lines,
            json!({"jsonrpc":"2.0","id":20 + i * 3,"method":"tools/call","params":{"name":"browser_contexts","arguments":{"action":"create","name":name}}}),
        )
        .await;
        assert_tool_ok(&rc);
        let ro = roundtrip(
            &mut out,
            &mut lines,
            json!({"jsonrpc":"2.0","id":21 + i * 3,"method":"tools/call","params":{"name":"browser_open","arguments":{"url":format!("http://127.0.0.1:{port}/burst")}}}),
        )
        .await;
        assert_tool_ok(&ro);
        let rclose = roundtrip(
            &mut out,
            &mut lines,
            json!({"jsonrpc":"2.0","id":22 + i * 3,"method":"tools/call","params":{"name":"browser_contexts","arguments":{"action":"close","name":name}}}),
        )
        .await;
        assert_tool_ok(&rclose);
    }

    let _ = roundtrip(
        &mut out,
        &mut lines,
        json!({"jsonrpc":"2.0","id":999,"method":"tools/call","params":{"name":"browser_close","arguments":{}}}),
    )
    .await;
    drop(out);
    let _ = server.await;
}
