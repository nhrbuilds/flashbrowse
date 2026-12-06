//! `select` and `click` inside iframes whose origin differs from the page.
//!
//! These need two origins, so they run over HTTP rather than `file://`
//! fixtures. Two frame kinds matter and they behave differently:
//!
//! - same host, different port: cross-origin but the same site, so Chromium
//!   keeps the frame in-process. The page script cannot walk its own frame
//!   chain (`window.frameElement` is null), so the frame offset has to come
//!   from the owner element on our side.
//!
//! A different host makes the frame cross-site, which Chromium puts out of
//! process; that case is covered by `oopif.rs`, which reads the frame from
//! its own session.
//!
//! The in-process case used to fail. `DOM.getBoxModel` on the main session reports
//! main-frame relative quads for an in-process frame and frame-local quads for
//! an out-of-process one, while an in-page `getBoundingClientRect` is always
//! frame-local, so the offset has to be applied per coordinate source.

use std::io::{BufRead, BufReader, Write};
use std::net::{Shutdown, TcpListener};
use std::time::Duration;

use flashbrowse_core::{BrowserSession, SessionConfig};

const CHILD_HTML: &str = r#"<!doctype html><html><body>
<button id="t" role="combobox" aria-haspopup="listbox" aria-expanded="false" aria-controls="lb">Choose a country</button>
<div id="lb" role="listbox" hidden>
  <div role="option" data-value="fr">France</div>
  <div role="option" data-value="jp">Japan</div>
</div>
<button id="probe">Probe</button>
<script>
const t = document.getElementById('t');
const lb = document.getElementById('lb');
function post(message) { try { window.parent.postMessage(message, '*'); } catch (e) {} }
t.addEventListener('click', function () {
  if (lb.hasAttribute('hidden')) { lb.removeAttribute('hidden'); t.setAttribute('aria-expanded','true'); }
  else { lb.setAttribute('hidden',''); t.setAttribute('aria-expanded','false'); }
});
for (const option of lb.querySelectorAll('[role=option]')) {
  option.addEventListener('click', function () {
    window.__selected = option.getAttribute('data-value');
    t.textContent = option.textContent;
    lb.setAttribute('hidden','');
    t.setAttribute('aria-expanded','false');
    post({ selected: window.__selected });
  });
}
document.getElementById('probe').addEventListener('click', function () { post({ clicked: true }); });
</script>
</body></html>"#;

const PARENT_TEMPLATE: &str = "<!doctype html><html><body><p>Before</p>\
<iframe style=\"width:420px;height:220px;border:0\" title=\"Frame\" src=\"__CHILD_URL__\"></iframe>\
<p>After</p>\
<script>window.__selected = ''; window.__clicked = false;\
window.addEventListener('message', function (e) {\
if (!e.data) return;\
if (e.data.selected !== undefined) window.__selected = e.data.selected;\
if (e.data.clicked) window.__clicked = true;\
});</script></body></html>";

/// Serves one body for any path. Drains the request head before responding,
/// matching the other integration tests.
fn spawn_server(body: String) -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let body = body.clone();
            std::thread::spawn(move || {
                let mut stream = stream;
                let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                if let Ok(cloned) = stream.try_clone() {
                    let mut reader = BufReader::new(cloned);
                    let mut line = String::new();
                    while reader.read_line(&mut line).unwrap_or(0) > 0 {
                        if line == "\r\n" || line == "\n" {
                            break;
                        }
                        line.clear();
                    }
                }
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(response.as_bytes());
                let _ = stream.flush();
                let _ = stream.shutdown(Shutdown::Write);
            });
        }
    });
    port
}

/// The action ID of the first numbered line whose role matches.
fn action_id_for(tree: &str, role: &str) -> u32 {
    for line in tree.lines() {
        let trimmed = line.trim_start();
        let Some(rest) = trimmed.strip_prefix('[') else {
            continue;
        };
        let Some((id, tail)) = rest.split_once(']') else {
            continue;
        };
        if tail.trim_start().starts_with(role) {
            return id.parse().expect("numeric action id");
        }
    }
    panic!("no [{role}] line in the tree:\n{tree}");
}

/// `postMessage` delivery is a task in the parent's event loop, so the state it
/// sets is polled rather than read once.
async fn wait_for(session: &BrowserSession, expression: &str, expected: &str) -> String {
    let mut last = String::new();
    for _ in 0..40 {
        last = session
            .evaluate(expression)
            .await
            .ok()
            .and_then(|value| value.as_str().map(str::to_string))
            .unwrap_or_default();
        if last == expected {
            return last;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    last
}

async fn open_parent(parent_host: &str) -> (BrowserSession, String) {
    let child_port = spawn_server(CHILD_HTML.to_string());
    let child_url = format!("http://127.0.0.1:{child_port}/child");
    let parent_port = spawn_server(PARENT_TEMPLATE.replace("__CHILD_URL__", &child_url));
    let url = format!("http://{parent_host}:{parent_port}/");
    let mut session = BrowserSession::launch(SessionConfig::default())
        .await
        .expect("launch");
    let tree = session.open(&url).await.expect("open the parent page");
    (session, tree)
}

/// Same host, different port: cross-origin, same site, in-process frame.
#[tokio::test]
async fn a_cross_origin_in_process_iframe_combobox_selects_its_own_option() {
    if flashbrowse_cdp::test_support::skip_no_chrome() {
        return;
    }
    let (mut session, tree) = open_parent("127.0.0.1").await;
    let id = action_id_for(&tree, "Combobox");

    session
        .select(id, "France")
        .await
        .expect("selecting inside a cross-origin in-process iframe must click the option");

    let selected = wait_for(&session, "String(window.__selected)", "fr").await;
    assert_eq!(
        selected, "fr",
        "the option click must have reached the cross-origin frame"
    );
    session.shutdown().await;
}

/// A plain element click inside a cross-origin in-process frame, which is the
/// `DOM.getBoxModel` path rather than the in-page rect path.
#[tokio::test]
async fn a_click_inside_a_cross_origin_iframe_hits_the_element() {
    if flashbrowse_cdp::test_support::skip_no_chrome() {
        return;
    }
    let (mut session, tree) = open_parent("127.0.0.1").await;
    let id = action_id_for(&tree, "Button");

    session
        .click(id)
        .await
        .expect("clicking an element inside a cross-origin iframe must land");

    let clicked = wait_for(&session, "String(window.__clicked)", "true").await;
    assert_eq!(
        clicked, "true",
        "the click must have reached the element inside the frame"
    );
    session.shutdown().await;
}
