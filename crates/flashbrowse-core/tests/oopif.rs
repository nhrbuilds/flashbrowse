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
use std::net::{Ipv6Addr, Shutdown, SocketAddrV6, TcpListener, TcpStream};
use std::time::Duration;

use flashbrowse_cdp::protocol::target;
use flashbrowse_core::{BrowserSession, EngineSession, EngineSessionConfig, SessionConfig, Target};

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

/// Print one line of the fixture trace when `FLASHBROWSE_FIXTURE_TRACE=1`.
///
/// This is the fixture the Windows OOPIF cases talk to, so a settle failure
/// here can only be attributed after the trace says the request arrived and
/// the response was written. It is off by default and carries no sensitive
/// data (whether a request arrived, header and body byte counts, write
/// result).
fn fixture_trace(message: std::fmt::Arguments<'_>) {
    let Ok(value) = std::env::var("FLASHBROWSE_FIXTURE_TRACE") else {
        return;
    };
    if value == "1" {
        eprintln!("[oopif fixture] {message}");
        return;
    }
    if value.is_empty() {
        return;
    }
    // A path: cargo captures a test's stderr and prints it only with the
    // failure, which is how a traced run produced no lines at all. Appending
    // to a file keeps the trace whatever the harness does with the output.
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    if let Ok(_guard) = LOCK.lock() {
        if let Ok(mut file) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&value)
        {
            let _ = writeln!(file, "[oopif fixture] {message}");
        }
    }
}

fn serve_connection(mut stream: TcpStream, body: String) {
    // Long enough that a slow request is not mistaken for an idle preconnect.
    let _ = stream.set_read_timeout(Some(Duration::from_secs(10)));
    let mut saw_request = false;
    let mut header_lines = 0usize;
    if let Ok(cloned) = stream.try_clone() {
        let mut reader = BufReader::new(cloned);
        let mut line = String::new();
        while reader.read_line(&mut line).unwrap_or(0) > 0 {
            if !saw_request {
                // Only the request line is kept: it names the method and the
                // path, while the header values may carry credentials.
                fixture_trace(format_args!("request line: {}", line.trim_end()));
            }
            saw_request = true;
            if line == "\r\n" || line == "\n" {
                break;
            }
            header_lines = header_lines.saturating_add(1);
            line.clear();
        }
    }
    fixture_trace(format_args!("{header_lines} header lines received"));
    fixture_trace(format_args!(
        "connection accepted, request seen: {saw_request}"
    ));
    if !saw_request {
        // A socket that sent nothing is a Chrome preconnect, not a page
        // request. Answering it puts a response in the browser's buffer that a
        // later real request on the same socket can read instead of its own,
        // which is the stale-response hazard documented in
        // tests/common/fault_server.rs and observed there as a stopped server
        // appearing to serve a URL it never received. Closing it is what the
        // browser expects of an idle preconnect.
        fixture_trace(format_args!("closing a socket that sent no request"));
        return;
    }
    let head = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nCache-Control: no-store\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    let write = stream
        .write_all(head.as_bytes())
        .and_then(|()| stream.write_all(body.as_bytes()))
        .and_then(|()| stream.flush());
    fixture_trace(format_args!(
        "response written ({} header bytes + {} body bytes), result ok: {}",
        head.len(),
        body.len(),
        write.is_ok()
    ));
    let _ = stream.shutdown(Shutdown::Write);
}

fn spawn_listener(listener: TcpListener, body: String) {
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let body = body.clone();
            std::thread::spawn(move || serve_connection(stream, body));
        }
    });
}

/// Bind `127.0.0.1` and, when IPv6 loopback is available, `[::1]` on the same
/// port. On Windows `localhost` resolves to `[::1]` first, so listening on both
/// avoids a multi-second TCP retry before falling back to IPv4.
fn spawn_server(body: String) -> u16 {
    let v4 = TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = v4.local_addr().expect("addr").port();
    if let Ok(v6) = TcpListener::bind(SocketAddrV6::new(Ipv6Addr::LOCALHOST, port, 0, 0)) {
        spawn_listener(v6, body.clone());
    }
    spawn_listener(v4, body);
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
    // The variant is part of the answer: with FLASHBROWSE_CHROME_VARIANT=full
    // the session runs the full build even when the headless shell is also
    // installed, and a skip that named the shell would point at the wrong
    // browser.
    let variant = flashbrowse_cdp::ChromeVariant::from_env();
    let found = flashbrowse_cdp::find_chrome_for(None, variant)
        .or_else(|_| flashbrowse_cdp::find_chrome(None));
    match found {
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
    // A full Chrome that has just been provisioned separates the frame into
    // its own process on a loaded runner well after five seconds, so the probe
    // waits long enough to see it. The assertion below still fails the test
    // when the frame never gets its own target.
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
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
        flashbrowse_cdp::test_support::skip_without_process_isolation(&format!(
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

/// Poll an expression until it returns the expected value, on a dispatch
/// session: postMessage delivery is a task in the parent's event loop.
async fn wait_for_engine(session: &EngineSession, expression: &str, expected: &str) -> String {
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

/// Wait until the cross-site frame has its own target, on a dispatch session.
async fn engine_has_out_of_process_frame(session: &EngineSession) -> bool {
    let Some(client) = session.client() else {
        return false;
    };
    // A full Chrome that has just been provisioned separates the frame into
    // its own process on a loaded runner well after five seconds, so the probe
    // waits long enough to see it. The assertion below still fails the test
    // when the frame never gets its own target.
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    loop {
        let targets = target::get_targets(&client)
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

/// A selector that matches only inside the cross-site frame resolves to the
/// element of that frame, and a click on it reaches the frame.
///
/// The match is carried with the session it was found in. Without it the
/// match was a bare backend number, and a number that also exists in the
/// main frame named whichever action the map happened to offer first.
#[tokio::test]
async fn a_selector_inside_a_cross_site_frame_resolves_to_that_frame() {
    if flashbrowse_cdp::test_support::skip_no_chrome() {
        return;
    }
    let url = two_sites();
    let mut session = EngineSession::launch(EngineSessionConfig::default())
        .await
        .expect("launch");
    session.open(&url).await.expect("open the parent page");
    if !engine_has_out_of_process_frame(&session).await {
        flashbrowse_cdp::test_support::skip_without_process_isolation(&format!(
            "the browser in use ({}) cannot put the cross-site child frame in another process, so the out-of-process premise of this assertion does not hold",
            browser_in_use()
        ));
        session.shutdown().await;
        return;
    }

    let resolved = session
        .resolve_target(&Target::Selector("#inner".to_string()))
        .await
        .expect("a selector that matches only inside the frame");
    assert_eq!(
        resolved.name, "Inner button",
        "the match must name the element of the frame: {resolved:?}"
    );
    assert!(
        resolved.frame.is_some(),
        "the resolved target must say which frame the element lives in: {resolved:?}"
    );

    session
        .click(resolved.action_id)
        .await
        .expect("the click resolves to an action of the frame");
    let hit = wait_for_engine(&session, "String(window.__hit)", "true").await;
    assert_eq!(
        hit, "true",
        "the click must reach the element inside the cross-site frame"
    );

    session.shutdown().await;
}
