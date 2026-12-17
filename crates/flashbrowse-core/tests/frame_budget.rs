//! The frame budget belongs to the page, not to the session.
//!
//! A page with many cross-site frames used to spend a session-wide budget of
//! 32, and the next page read no frame content at all: the frames the session
//! still knew about from the page it left came first in the candidate list, so
//! the cap cut off every frame of the page it was on now.

use std::io::{BufRead, BufReader, Write};
use std::net::{Ipv6Addr, Shutdown, SocketAddrV6, TcpListener};
use std::sync::Arc;
use std::time::Duration;

use flashbrowse_cdp::protocol::target;
use flashbrowse_core::{
    BrowserEngine, EngineSession, EngineSessionConfig, SessionConfig, Target, VerifyCheck,
    WaitCondition,
};

/// Above the cap of 32, so the frames of this page spend the whole budget of
/// the session while it is on it. The browser drops about half of them when
/// the session leaves the page, so the next page is walked with a candidate
/// list that still holds frames of the page before it: the case the fix has
/// to survive. It stays at this size because a larger page does not settle
/// within the deadline on a loaded machine.
const MANY_FRAMES: usize = 33;
const FEW_FRAMES: usize = 4;

fn not_found() -> String {
    "<!doctype html><html><body><p>not found</p></body></html>".to_string()
}

/// A frame that names itself and carries a button of its own.
fn child_html(index: usize) -> String {
    format!(
        "<!doctype html><html><body><p>CHILD-FRAME-{index}</p><button id=\"inner-{index}\">Inner {index}</button></body></html>"
    )
}

/// A frame that carries a frame of its own, from the same other site.
fn outer_child_html(child_port: u16) -> String {
    format!(
        "<!doctype html><html><body><p>OUTER-FRAME</p><iframe style=\"width:100px;height:40px;border:0\" src=\"http://127.0.0.1:{child_port}/child/inner\"></iframe></body></html>"
    )
}

fn inner_child_html() -> String {
    "<!doctype html><html><body><p>GRANDCHILD-FRAME</p><button id=\"deep\">Deep button</button></body></html>"
        .to_string()
}

/// The page with the frames.
fn parent_html(child_port: u16, frames: usize) -> String {
    let mut body = String::from("<!doctype html><html><body style=\"margin:0\">");
    for index in 0..frames {
        body.push_str(&format!(
            "<iframe style=\"width:120px;height:40px;border:0\" src=\"http://127.0.0.1:{child_port}/child/{index}\"></iframe>"
        ));
    }
    body.push_str("</body></html>");
    body
}

/// Serve one request from a body the caller computes from the port and path.
///
/// A connection that never sends a request is closed without an answer: a
/// browser that preconnected would read the answer as the response to the
/// request it has not sent yet.
fn spawn_server<F>(body_for: F) -> u16
where
    F: Fn(u16, &str) -> String + Send + Sync + 'static,
{
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = listener.local_addr().expect("addr").port();
    let body_for = Arc::new(body_for);
    // `localhost` resolves to `::1` first on Windows and on this host, and
    // these pages are cross-site on purpose, so the browser must reach the
    // same server whichever family it picks. A v4-only listener leaves the
    // v6 attempt to a fallback nobody guarantees.
    if let Ok(v6) = TcpListener::bind(SocketAddrV6::new(Ipv6Addr::LOCALHOST, port, 0, 0)) {
        let body_for = Arc::clone(&body_for);
        std::thread::spawn(move || serve_on(v6, port, body_for));
    }
    std::thread::spawn(move || serve_on(listener, port, body_for));
    port
}

/// Accept every connection and answer it on its own thread.
fn serve_on<F>(listener: TcpListener, port: u16, body_for: Arc<F>)
where
    F: Fn(u16, &str) -> String + Send + Sync + 'static,
{
    for stream in listener.incoming().flatten() {
        let body_for = Arc::clone(&body_for);
        std::thread::spawn(move || serve_connection(stream, port, body_for.as_ref()));
    }
}

fn serve_connection<F>(mut stream: std::net::TcpStream, port: u16, body_for: &F)
where
    F: Fn(u16, &str) -> String,
{
    let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
    let mut request_line = String::new();
    if let Ok(cloned) = stream.try_clone() {
        let mut reader = BufReader::new(cloned);
        let mut line = String::new();
        while reader.read_line(&mut line).unwrap_or(0) > 0 {
            if line == "\r\n" || line == "\n" {
                break;
            }
            if request_line.is_empty() {
                request_line = line.trim().to_string();
            }
        }
    }
    if request_line.is_empty() {
        return;
    }
    let path = request_line
        .split_whitespace()
        .nth(1)
        .unwrap_or("/")
        .to_string();
    let body = body_for(port, &path);
    let head = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    let _ = stream.write_all(head.as_bytes());
    let _ = stream.write_all(body.as_bytes());
    let _ = stream.flush();
    let _ = stream.shutdown(Shutdown::Write);
}

fn config() -> EngineSessionConfig {
    EngineSessionConfig {
        base: SessionConfig {
            engine: BrowserEngine::Chrome,
            ..SessionConfig::default()
        },
        ..EngineSessionConfig::default()
    }
}

async fn launch() -> EngineSession {
    EngineSession::launch(config()).await.expect("launch")
}

/// Wait until a cross-site frame of the page has a target of its own.
async fn frames_are_out_of_process(session: &EngineSession) -> bool {
    let Some(client) = session.client() else {
        return false;
    };
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    loop {
        if let Ok(targets) = target::get_targets(&client).await {
            if targets
                .target_infos
                .iter()
                .any(|info| info.kind == "iframe" && info.url.contains("/child/"))
            {
                return true;
            }
        }
        if std::time::Instant::now() >= deadline {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

fn child_body(port: u16, path: &str) -> String {
    match path.strip_prefix("/child/") {
        Some("outer") => outer_child_html(port),
        Some("inner") => inner_child_html(),
        Some(index) => child_html(index.parse().unwrap_or(0)),
        None => not_found(),
    }
}

/// The frames of the page this session left must not spend the budget of the
/// page it is on now.
#[tokio::test]
async fn the_frames_of_a_page_this_session_left_do_not_spend_this_pages_budget() {
    if flashbrowse_cdp::test_support::skip_no_chrome() {
        return;
    }
    let child_port = spawn_server(child_body);
    let parent_port = spawn_server(move |_port, path| match path {
        "/many" => parent_html(child_port, MANY_FRAMES),
        "/few" => parent_html(child_port, FEW_FRAMES),
        _ => not_found(),
    });
    let many_url = format!("http://localhost:{parent_port}/many");
    let few_url = format!("http://localhost:{parent_port}/few");

    let mut session = launch().await;
    session
        .open(&many_url)
        .await
        .expect("open the many-frame page");
    if !frames_are_out_of_process(&session).await {
        flashbrowse_cdp::test_support::skip_without_process_isolation(
            "the browser in use cannot put a cross-site frame in another process, so the budget premise does not hold",
        );
        session.shutdown().await;
        return;
    }

    // The same session now opens the page with a few frames. What the session
    // still knows about the frames of the page it left is not content of this
    // page, so it must not spend the budget of this page.
    let mut few_tree = session
        .open(&few_url)
        .await
        .expect("open the few-frame page");
    for _ in 0..10 {
        if (0..FEW_FRAMES).all(|index| few_tree.contains(&format!("CHILD-FRAME-{index}"))) {
            break;
        }
        // Reading the tree again does not navigate, so the frames of the page
        // this session left are still in play.
        tokio::time::sleep(Duration::from_millis(300)).await;
        few_tree = session.rebuild_tree().await.expect("read the tree again");
    }

    for index in 0..FEW_FRAMES {
        let marker = format!("CHILD-FRAME-{index}");
        assert!(
            few_tree.contains(&marker),
            "frame {index} of this page must be in the tree: {few_tree}"
        );
    }
    assert!(
        !few_tree.contains("not in this tree"),
        "the frames of the page this session left are not content of this tree: {few_tree}"
    );

    session.shutdown().await;
}

/// A selector has to reach into a cross-site frame, for a check and for a wait.
#[tokio::test]
async fn a_selector_reaches_into_a_cross_site_frame() {
    if flashbrowse_cdp::test_support::skip_no_chrome() {
        return;
    }
    let child_port = spawn_server(child_body);
    let parent_port = spawn_server(move |_port, path| match path {
        "/one" => parent_html(child_port, 1),
        _ => not_found(),
    });
    let url = format!("http://localhost:{parent_port}/one");

    let mut session = launch().await;
    session.open(&url).await.expect("open the page");
    if !frames_are_out_of_process(&session).await {
        flashbrowse_cdp::test_support::skip_without_process_isolation(
            "the browser in use cannot put a cross-site frame in another process, so the selector premise does not hold",
        );
        session.shutdown().await;
        return;
    }

    let check = VerifyCheck::visible(Target::Selector("#inner-0".to_string()));
    let report = session.verify(&[check]).await.expect("verify");
    assert!(
        report.checks[0].ok,
        "a selector must reach into a cross-site frame, exactly as an action id does: {:?}",
        report.checks[0]
    );

    let tree = session
        .wait_for(WaitCondition::Selector("#inner-0".to_string()), 3_000)
        .await
        .expect("a wait for an element inside a cross-site frame");
    assert!(tree.contains("Inner 0"), "{tree}");

    session.shutdown().await;
}

/// A frame nested in a cross-site frame is read, and cannot be acted on.
#[tokio::test]
async fn a_frame_nested_in_a_cross_site_frame_is_read_but_not_actionable() {
    if flashbrowse_cdp::test_support::skip_no_chrome() {
        return;
    }
    let child_port = spawn_server(child_body);
    let parent_port = spawn_server(move |_port, path| {
        match path {
        "/nested" => format!(
            "<!doctype html><html><body><p>PARENT</p><iframe style=\"width:200px;height:120px;border:0\" src=\"http://127.0.0.1:{child_port}/child/outer\"></iframe></body></html>"
        ),
        _ => not_found(),
    }
    });
    let url = format!("http://localhost:{parent_port}/nested");

    let mut session = launch().await;
    let opened = session.open(&url).await.expect("open the page");
    if !frames_are_out_of_process(&session).await {
        flashbrowse_cdp::test_support::skip_without_process_isolation(
            "the browser in use cannot put a cross-site frame in another process, so the nesting premise does not hold",
        );
        session.shutdown().await;
        return;
    }

    assert!(
        opened.contains("OUTER-FRAME"),
        "the outer frame is read: {opened}"
    );
    // A frame inside a cross-site frame commits its document after the parent
    // page has loaded, so the first snapshot can legitimately report it as
    // empty. Waiting for its text is the premise of this test, not a way
    // around it: a frame that is never read still fails, on the wait.
    let tree = session
        .wait_for(WaitCondition::Text("GRANDCHILD-FRAME".to_string()), 5_000)
        .await
        .unwrap_or_else(|error| {
            panic!("the frame inside the cross-site frame is never read: {error}\n\n{opened}")
        });
    assert!(
        tree.contains("GRANDCHILD-FRAME"),
        "the frame inside it is read as well, so no visible text is dropped: {tree}"
    );
    assert!(
        !tree
            .lines()
            .any(|line| line.trim_start().starts_with('[') && line.contains("Deep button")),
        "a frame inside another frame carries no action id: {tree}"
    );
    assert!(
        tree.contains("read but cannot be acted on"),
        "the note must say the frame is read but not actionable: {tree}"
    );

    // The element is in the tree and the page has it, so a read-only check
    // answers for it.
    let deep = Target::RoleName {
        role: "button".to_string(),
        name: "Deep button".to_string(),
        exact: true,
    };
    let report = session
        .verify(&[VerifyCheck::visible(deep.clone())])
        .await
        .expect("verify");
    assert!(
        report.checks[0].ok,
        "a check must answer for an element inside a frame nested in another frame: {:?}",
        report.checks[0]
    );

    // A selector reaches into the frame as well: the probe runs in an isolated
    // world of the frame, because a script evaluated in the parent document
    // does not see into it.
    let report = session
        .verify(&[VerifyCheck::visible(Target::Selector("#deep".to_string()))])
        .await
        .expect("verify by selector");
    assert!(
        report.checks[0].ok,
        "a selector must reach into a frame nested in another frame: {:?}",
        report.checks[0]
    );

    // An action is refused, and the refusal names the reason. A selector that
    // matches only inside the nested frame must not be answered with "no
    // element matches the selector".
    let refused = session
        .resolve_target(&deep)
        .await
        .expect_err("an action inside a nested frame is refused");
    assert!(
        matches!(
            refused,
            flashbrowse_core::CoreError::TargetNotActionable { .. }
        ),
        "the refusal must name the reason: {refused}"
    );
    let refused = session
        .resolve_target(&Target::Selector("#deep".to_string()))
        .await
        .expect_err("an action by selector inside a nested frame is refused");
    assert!(
        !matches!(
            refused,
            flashbrowse_core::CoreError::TargetNotFound { .. }
        ),
        "a selector that matches inside a nested frame must not claim that nothing matches: {refused}"
    );

    session.shutdown().await;
}

/// A frame that carries a frame of its own, from a third site.
fn outer_cross_html(inner_port: u16) -> String {
    format!(
        "<!doctype html><html><body><p>OUTER-FRAME</p><iframe style=\"width:100px;height:40px;border:0\" src=\"http://127.0.0.1:{inner_port}/deep\"></iframe></body></html>"
    )
}

fn deep_cross_html() -> String {
    "<!doctype html><html><body><p>DEEP-CROSS-FRAME</p><button id=\"deep\">Deep button</button></body></html>"
        .to_string()
}

/// Wait until a frame of the page has a target of its own.
async fn a_frame_is_out_of_process(session: &EngineSession, path: &str) -> bool {
    let Some(client) = session.client() else {
        return false;
    };
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    loop {
        if let Ok(targets) = target::get_targets(&client).await {
            if targets
                .target_infos
                .iter()
                .any(|info| info.kind == "iframe" && info.url.contains(path))
            {
                return true;
            }
        }
        if std::time::Instant::now() >= deadline {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// A frame that is cross-site to the frame it lives in, which is itself
/// cross-site to the page, is read or counted. It is never dropped in
/// silence: the main session cannot name its owner, so the first pass leaves
/// it alone, and the second pass has to judge it.
#[tokio::test]
async fn a_doubly_cross_site_nested_frame_is_never_dropped_in_silence() {
    if flashbrowse_cdp::test_support::skip_no_chrome() {
        return;
    }
    let inner_port = spawn_server(|_port, path| match path {
        "/deep" => deep_cross_html(),
        _ => not_found(),
    });
    let outer_port = spawn_server(move |_port, path| match path {
        "/outer" => outer_cross_html(inner_port),
        _ => not_found(),
    });
    let parent_port = spawn_server(move |_port, path| {
        match path {
        "/nested" => format!(
            "<!doctype html><html><body><p>PARENT</p><iframe style=\"width:200px;height:120px;border:0\" src=\"http://127.0.0.1:{outer_port}/outer\"></iframe></body></html>"
        ),
        _ => not_found(),
    }
    });
    let url = format!("http://localhost:{parent_port}/nested");

    let mut session = launch().await;
    let mut tree = session.open(&url).await.expect("open the page");
    if !a_frame_is_out_of_process(&session, "/outer").await {
        flashbrowse_cdp::test_support::skip_without_process_isolation(
            "the browser in use cannot put a cross-site frame in another process, so the nesting premise does not hold",
        );
        session.shutdown().await;
        return;
    }
    // The frames commit after the page does, so the tree is read again until
    // the outer frame is in it.
    for _ in 0..10 {
        if tree.contains("OUTER-FRAME") {
            break;
        }
        tokio::time::sleep(Duration::from_millis(300)).await;
        tree = session.rebuild_tree().await.expect("read the tree again");
    }
    assert!(
        tree.contains("OUTER-FRAME"),
        "the outer frame is read: {tree}"
    );

    let read = tree.contains("DEEP-CROSS-FRAME");
    let counted = tree.contains("of this page's child frame(s) are not in this tree");
    assert!(
        read || counted,
        "a frame cross-site to the frame it lives in must be read or counted, never dropped in silence: {tree}"
    );
    if read {
        assert!(
            tree.contains("read but cannot be acted on"),
            "a frame read inside another frame carries no action id, and the note says so: {tree}"
        );
    }

    session.shutdown().await;
}

/// Waiting for text reaches into a cross-site frame, exactly as a check and
/// a search do.
#[tokio::test]
async fn a_wait_for_text_reaches_into_a_cross_site_frame() {
    if flashbrowse_cdp::test_support::skip_no_chrome() {
        return;
    }
    let child_port = spawn_server(child_body);
    let parent_port = spawn_server(move |_port, path| match path {
        "/one" => parent_html(child_port, 1),
        _ => not_found(),
    });
    let url = format!("http://localhost:{parent_port}/one");

    let mut session = launch().await;
    session.open(&url).await.expect("open the page");
    if !frames_are_out_of_process(&session).await {
        flashbrowse_cdp::test_support::skip_without_process_isolation(
            "the browser in use cannot put a cross-site frame in another process, so the text premise does not hold",
        );
        session.shutdown().await;
        return;
    }

    let tree = session
        .wait_for(WaitCondition::Text("CHILD-FRAME-0".to_string()), 5_000)
        .await
        .expect("a wait for text inside a cross-site frame");
    assert!(tree.contains("CHILD-FRAME-0"), "{tree}");

    // Text that is nowhere on the page still times out, and says what it
    // waited for.
    let error = session
        .wait_for(WaitCondition::Text("NOT-ON-THIS-PAGE".to_string()), 1_000)
        .await
        .expect_err("text that never appears");
    assert!(
        error.to_string().contains("did not appear"),
        "the timeout must name what was waited for: {error}"
    );

    session.shutdown().await;
}

/// A frame the page names but that carries no content is counted, and the
/// note says which bucket it fell in: the note is the only thing that tells a
/// caller an iframe it can see was read and found empty rather than dropped.
#[tokio::test]
async fn a_frame_with_no_content_is_counted_in_the_coverage_note() {
    if flashbrowse_cdp::test_support::skip_no_chrome() {
        return;
    }
    let port = spawn_server(|_port, path| {
        match path {
        "/page" => "<!doctype html><html><body><p>HOST-PAGE</p><iframe title=\"widget-frame\" style=\"width:120px;height:60px;border:0\" src=\"/blank\"></iframe><p>AFTER</p></body></html>".to_string(),
        "/blank" => "<!doctype html><html><body></body></html>".to_string(),
        _ => not_found(),
    }
    });
    let url = format!("http://localhost:{port}/page");

    let mut session = launch().await;
    let mut tree = session.open(&url).await.expect("open the page");
    assert!(tree.contains("HOST-PAGE"), "the page is read: {tree}");
    // The frame commits after the page does, so the tree is read again until
    // the walk has judged it. A frame that is still loading is counted as
    // loading, not as empty, so the loop waits for the settled bucket.
    let note = "1 of this page's child frame(s) are not in this tree: 0 could not be read, 0 beyond the 32 frame cap, 0 still loading, 1 empty";
    for _ in 0..10 {
        if tree.contains(note) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(300)).await;
        tree = session.rebuild_tree().await.expect("read the tree again");
    }
    assert!(
        tree.contains(note),
        "a frame with no content is counted in the empty bucket: {tree}"
    );

    session.shutdown().await;
}

/// A frame with no document of its own is empty by construction.
///
/// An `about:blank` iframe has no target and never one of its own, so the
/// walk used to hold it as "still loading" for its two second window, and the
/// settle cannot accept while a frame is pending. The note also told the
/// caller that part of the page was missing when nothing was.
#[tokio::test]
async fn a_blank_frame_is_not_a_gap_and_does_not_hold_the_settle() {
    if flashbrowse_cdp::test_support::skip_no_chrome() {
        return;
    }
    let port = spawn_server(|_port, path| {
        match path {
        "/page" => "<!doctype html><html><body><p>HOST-PAGE</p><iframe title=\"slot\" style=\"width:120px;height:60px;border:0\"></iframe><p>AFTER</p></body></html>".to_string(),
        _ => not_found(),
    }
    });
    let url = format!("http://localhost:{port}/page");

    let mut session = launch().await;
    let tree = session.open(&url).await.expect("open the page");
    assert!(tree.contains("HOST-PAGE"), "the page is read: {tree}");
    assert!(
        !tree.contains("are not in this tree"),
        "a frame that holds nothing is not a gap in the tree: {tree}"
    );
    let settle = session
        .last_settle()
        .cloned()
        .expect("the open must record its settle breakdown");
    assert!(
        settle.sleep_ms < 1900,
        "a blank frame must not spend the two second pending window: {}",
        settle.sleep_ms
    );

    session.shutdown().await;
}

/// Content the parent writes into a blank frame is still read.
#[tokio::test]
async fn content_written_into_a_blank_frame_is_read() {
    if flashbrowse_cdp::test_support::skip_no_chrome() {
        return;
    }
    let port = spawn_server(|_port, path| {
        match path {
        "/page" => "<!doctype html><html><body><p>HOST-PAGE</p><iframe title=\"slot\" style=\"width:120px;height:60px;border:0\"></iframe><p>AFTER</p><script>setTimeout(function () { var f = document.querySelector('iframe'); f.contentDocument.body.innerHTML = '<p>LATE-CONTENT</p>'; }, 200);</script></body></html>".to_string(),
        _ => not_found(),
    }
    });
    let url = format!("http://localhost:{port}/page");

    let mut session = launch().await;
    let mut tree = session.open(&url).await.expect("open the page");
    for _ in 0..10 {
        if tree.contains("LATE-CONTENT") {
            break;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
        tree = session.rebuild_tree().await.expect("read the tree again");
    }
    assert!(
        tree.contains("LATE-CONTENT"),
        "content the parent writes into a blank frame belongs in the tree: {tree}"
    );

    session.shutdown().await;
}
