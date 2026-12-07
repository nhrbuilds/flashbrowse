//! An out-of-process (cross-site) iframe, on the full Chrome.
//!
//! The premise is a browser with renderer process separation: the managed
//! chrome-headless-shell keeps a cross-site frame in the parent process, so
//! these assertions skip there with the name of the browser in use.
//!
//! What is asserted is what the page can actually do: the frame's content is
//! in the tree in document order, its elements carry action ids, and an
//! action inside the frame reaches the element it names. The frame reports
//! what it saw with postMessage, because the parent page cannot read into a
//! cross-site frame.

use std::io::{BufRead, BufReader, Write};
use std::net::{Shutdown, TcpListener};
use std::time::Duration;

use flashbrowse_cdp::protocol::target;
use flashbrowse_core::{BrowserSession, SessionConfig};

/// A frame with a button, a field and a combobox that reports what it saw.
const CHILD_HTML: &str = r#"<!doctype html><html><body style="margin:0">
<button id="inner" style="position:absolute;left:20px;top:20px;width:160px;height:40px"
  onclick="this.textContent='INNER HIT'; post({ hit: true })">Inner button</button>
<input id="field" type="text" style="position:absolute;left:20px;top:80px;width:160px">
<button id="combo" role="combobox" aria-haspopup="listbox" aria-expanded="false"
  aria-controls="lb" style="position:absolute;left:20px;top:140px;width:160px;height:40px">Choose a country</button>
<div id="lb" role="listbox" hidden style="position:absolute;left:20px;top:190px;width:160px">
  <div role="option" data-value="fr">France</div>
  <div role="option" data-value="jp">Japan</div>
</div>
<script>
function post(message) { try { window.parent.postMessage(message, '*'); } catch (e) {} }
const combo = document.getElementById('combo');
const lb = document.getElementById('lb');
combo.addEventListener('click', function () {
  if (lb.hasAttribute('hidden')) {
    lb.removeAttribute('hidden');
    combo.setAttribute('aria-expanded', 'true');
  } else {
    lb.setAttribute('hidden', '');
    combo.setAttribute('aria-expanded', 'false');
  }
});
for (const option of lb.querySelectorAll('[role=option]')) {
  option.addEventListener('click', function () {
    combo.textContent = option.textContent;
    lb.setAttribute('hidden', '');
    combo.setAttribute('aria-expanded', 'false');
    post({ selected: option.getAttribute('data-value') });
  });
}
document.getElementById('field').addEventListener('input', function () {
  post({ field: this.value });
});
</script>
</body></html>"#;

const PARENT_TEMPLATE: &str = "<!doctype html><html><body style=\"margin:0\"><p>Before</p>\
<iframe style=\"position:absolute;left:10px;top:60px;width:420px;height:260px;border:0\" \
title=\"Frame\" src=\"__CHILD_URL__\"></iframe><p>After</p>\
<script>window.__hit = false; window.__selected = ''; window.__field = '';\
window.addEventListener('message', function (e) {\
if (!e.data) return;\
if (e.data.hit) window.__hit = true;\
if (e.data.selected !== undefined) window.__selected = e.data.selected;\
if (e.data.field !== undefined) window.__field = e.data.field;\
});</script></body></html>";

fn spawn_server(body: String) -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = listener.local_addr().expect("addr").port();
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
                    }
                }
                let head = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(head.as_bytes());
                let _ = stream.write_all(body.as_bytes());
                let _ = stream.flush();
                let _ = stream.shutdown(Shutdown::Write);
            });
        }
    });
    port
}

/// The page and the frame, on two different sites.
fn two_sites() -> String {
    let child_port = spawn_server(CHILD_HTML.to_string());
    let child_url = format!("http://127.0.0.1:{child_port}/child");
    let parent_port = spawn_server(PARENT_TEMPLATE.replace("__CHILD_URL__", &child_url));
    format!("http://localhost:{parent_port}/")
}

/// Name the browser the session would launch.
fn browser_in_use() -> String {
    match flashbrowse_cdp::find_chrome(None) {
        Ok(path) => path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| path.display().to_string()),
        Err(err) => format!("unknown browser: {err}"),
    }
}

/// Wait until the cross-site frame has its own target, or say the browser
/// cannot isolate it.
async fn out_of_process_frame(session: &BrowserSession) -> bool {
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    loop {
        let targets = target::get_targets(&session.client())
            .await
            .expect("Target.getTargets");
        if targets
            .target_infos
            .iter()
            .any(|info| info.kind == "iframe" && info.url.contains("/child"))
        {
            return true;
        }
        if std::time::Instant::now() >= deadline {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// Open the two-site page, or skip when the browser cannot isolate the frame.
async fn open_isolated() -> Option<(BrowserSession, String)> {
    if flashbrowse_cdp::test_support::skip_no_chrome() {
        return None;
    }
    let url = two_sites();
    let mut session = BrowserSession::launch(SessionConfig::default())
        .await
        .expect("launch");
    let tree = session.open(&url).await.expect("open the parent page");
    if !out_of_process_frame(&session).await {
        flashbrowse_cdp::test_support::skip_environmental(&format!(
            "the browser in use ({}) cannot put the cross-site child frame in another process, so the out-of-process premise of this assertion does not hold",
            browser_in_use()
        ));
        session.shutdown().await;
        return None;
    }
    Some((session, tree))
}

/// The action id of the first numbered line whose role matches.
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

/// postMessage delivery is a task in the parent's event loop, so the state it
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

/// The content of a cross-site frame is in the tree, in document order.
#[tokio::test]
async fn a_cross_site_frame_is_in_the_tree_in_document_order() {
    let Some((session, tree)) = open_isolated().await else {
        return;
    };

    assert!(
        tree.contains("Iframe"),
        "the iframe element itself is in the tree: {tree}"
    );
    let before = tree.find("Before").expect("the text before the frame");
    let frame = tree.find("Iframe").expect("the frame node");
    let inner = tree.find("Inner button").expect("the frame content");
    let after = tree.find("After").expect("the text after the frame");
    assert!(
        before < frame && frame < inner && inner < after,
        "document order must hold across the frame: {tree}"
    );
    assert!(
        tree.contains("Choose a country"),
        "every control of the frame must be in the tree: {tree}"
    );

    session.shutdown().await;
}

/// An element inside the frame carries an action id, and a click reaches it.
#[tokio::test]
async fn a_click_inside_a_cross_site_frame_hits_the_element() {
    let Some((mut session, tree)) = open_isolated().await else {
        return;
    };
    let id = action_id_for(&tree, "Button");

    session.click(id).await.expect("click inside the frame");
    let hit = wait_for(&session, "String(window.__hit)", "true").await;
    assert_eq!(
        hit, "true",
        "the click must reach the element inside the cross-site frame"
    );

    session.shutdown().await;
}

/// A fill inside the frame reaches the field.
#[tokio::test]
async fn a_fill_inside_a_cross_site_frame_reaches_the_field() {
    let Some((mut session, tree)) = open_isolated().await else {
        return;
    };
    let id = action_id_for(&tree, "Textbox");

    session
        .fill(id, "typed")
        .await
        .expect("fill inside the frame");
    let value = wait_for(&session, "String(window.__field)", "typed").await;
    assert_eq!(
        value, "typed",
        "the fill must reach the field inside the cross-site frame"
    );

    session.shutdown().await;
}

/// A select inside the frame chooses the option it names.
#[tokio::test]
async fn a_select_inside_a_cross_site_frame_chooses_its_option() {
    let Some((mut session, tree)) = open_isolated().await else {
        return;
    };
    let id = action_id_for(&tree, "Combobox");

    session
        .select(id, "Japan")
        .await
        .expect("select inside the frame");
    let selected = wait_for(&session, "String(window.__selected)", "jp").await;
    assert_eq!(
        selected, "jp",
        "the option click must have reached the cross-site frame"
    );

    session.shutdown().await;
}
