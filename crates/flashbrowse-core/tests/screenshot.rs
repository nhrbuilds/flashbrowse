//! Screenshot regression tests.
//!
//! These cover the failure modes found in the screenshot rework:
//!   * a screenshot must NOT burn the full prepare timeout on a page whose
//!     images are blocked (the readiness check used to require
//!     `naturalWidth > 0`, which a permanently broken image never reaches);
//!   * lifting the blocklist must actually make the image load (Chrome does
//!     not retry a blocked request on its own - the request has to be
//!     re-issued);
//!   * the agent's scroll position must survive the lazy-content prepare.

use std::path::PathBuf;

use flashbrowse_core::{
    BrowserSession, ResourcePolicy, ScreenshotOptions, SessionConfig, SCREENSHOT_PREPARE_MS_MAX,
};

/// A 32x20 solid blue PNG (small, but unmistakably not white, and not the
/// ~14x16 broken-image glyph a blocked `<img>` renders as).
const BLUE_PNG: &[u8] = &[
    0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44, 0x52,
    0x00, 0x00, 0x00, 0x20, 0x00, 0x00, 0x00, 0x14, 0x08, 0x02, 0x00, 0x00, 0x00, 0x63, 0xF3, 0xA8,
    0x18, 0x00, 0x00, 0x00, 0x1F, 0x49, 0x44, 0x41, 0x54, 0x78, 0xDA, 0x63, 0x60, 0x60, 0xF8, 0x4F,
    0x63, 0x34, 0x6A, 0xC1, 0xA8, 0x05, 0xA3, 0x16, 0x8C, 0x5A, 0x30, 0x6A, 0xC1, 0xA8, 0x05, 0xA3,
    0x16, 0x10, 0x81, 0x00, 0x9E, 0x77, 0x7D, 0x9F, 0xD9, 0x55, 0xDF, 0x6F, 0x00, 0x00, 0x00, 0x00,
    0x49, 0x45, 0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82,
];

/// The fixture image's true pixel dimensions. A blocked or broken image reports
/// `naturalWidth == 0`, so these distinguish "decoded" from "not decoded"
/// without comparing PNG bytes across browser instances.
const IMG_W: u32 = 32;
const IMG_H: u32 = 20;

/// Minimal HTTP server that serves one HTML page and the PNG above.
fn spawn_server() -> u16 {
    spawn_server_with(
        "<html><body><h1>Shot</h1><img src=\"/p.png\" alt=\"p\"><p>below</p></body></html>",
    )
}

/// HTTP server that serves `html` on `/` and the blue PNG on `/p.png`.
fn spawn_server_with(html: &str) -> u16 {
    use std::io::{BufRead, BufReader, Write};
    use std::net::{Shutdown, TcpListener};
    use std::time::Duration;

    let html = html.to_string();
    let png = BLUE_PNG.to_vec();

    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = listener.local_addr().expect("addr").port();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(stream) = stream else { continue };
            let html = html.clone();
            let png = png.clone();
            std::thread::spawn(move || {
                let mut stream = stream;
                let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                let mut path = String::from("/");
                if let Ok(cloned) = stream.try_clone() {
                    let mut reader = BufReader::new(cloned);
                    let mut line = String::new();
                    if reader.read_line(&mut line).unwrap_or(0) == 0 {
                        return;
                    }
                    if let Some(rest) = line.strip_prefix("GET ") {
                        path = rest.split_whitespace().next().unwrap_or("/").to_string();
                    }
                    while line != "\r\n" && line != "\n" {
                        line.clear();
                        if reader.read_line(&mut line).unwrap_or(0) == 0 {
                            break;
                        }
                    }
                }
                let (body, ctype): (Vec<u8>, &str) = if path.starts_with("/p.png") {
                    (png, "image/png")
                } else {
                    (html.into_bytes(), "text/html")
                };
                let head = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(head.as_bytes());
                let _ = stream.write_all(&body);
                let _ = stream.flush();
                let _ = stream.shutdown(Shutdown::Write);
            });
        }
    });
    port
}

/// The fixture pages are local files, so the session needs the explicit
/// local-file opt-in.
fn local_fixture_config() -> SessionConfig {
    SessionConfig {
        allow_file: true,
        ..Default::default()
    }
}

fn fixture_file_url() -> String {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
    format!("file://{}", dir.join("index.html").display())
}

/// A screenshot of a page whose image is blocked must not wait for the
/// full timeout.
///
/// The image is blocked at the network layer, so it can never load; a
/// readiness check that requires `naturalWidth > 0` would spin until the
/// deadline on EVERY such page.
#[tokio::test]
async fn screenshot_does_not_burn_the_timeout_on_a_blocked_image() {
    if flashbrowse_cdp::test_support::skip_no_chrome() {
        return;
    }
    let port = spawn_server();
    let url = format!("http://127.0.0.1:{port}/");

    let mut session = BrowserSession::launch(SessionConfig {
        resource_policy: ResourcePolicy::AgentDefault,
        ..Default::default()
    })
    .await
    .expect("launch");
    session.open(&url).await.expect("open");

    let started = std::time::Instant::now();
    let png = session
        .screenshot(ScreenshotOptions {
            full_page: false,
            prepare_lazy_content: true,
            timeout_ms: 8_000,
            ..Default::default()
        })
        .await
        .expect("screenshot");
    let elapsed = started.elapsed();

    assert!(!png.is_empty(), "screenshot must return data");
    assert!(
        elapsed < std::time::Duration::from_secs(5),
        "screenshot took {elapsed:?} - it waited for an image that can never load"
    );
    session.shutdown().await;
}

/// Lifting the blocklist must make the image actually load.
///
/// `Network.setBlockedURLs` only affects future requests and Chrome never
/// retries a blocked one, so the image has to be re-requested explicitly.
///
/// The assertion is the image's own load state, not a PNG byte comparison.
/// Comparing an `agent-default` capture against a `full-render` one demanded
/// that two separate browser instances emit bit-identical PNGs, which only
/// holds when both happen to be in the same decode/paint state. On a loaded CI
/// runner one session can hit the prepare deadline and capture before the
/// re-requested image paints, so the comparison failed while the re-request
/// worked. `naturalWidth` is the contract: a broken or blocked image reports
/// `0`, and a re-requested one reports the fixture's real width.
///
/// This runs as a before/after pair on ONE session, so there is no cross-run
/// timing to race: blocked first, loaded after the capture.
#[tokio::test]
async fn blocked_image_is_rendered_after_the_lift() {
    if flashbrowse_cdp::test_support::skip_no_chrome() {
        return;
    }
    let port = spawn_server();
    let url = format!("http://127.0.0.1:{port}/");

    let mut session = BrowserSession::launch(SessionConfig {
        resource_policy: ResourcePolicy::AgentDefault,
        ..Default::default()
    })
    .await
    .expect("launch");
    session.open(&url).await.expect("open");

    // Precondition: the load was blocked, so the image never decoded.
    assert!(
        !fixture_image_loaded(&session).await,
        "agent-default must block the fixture image during page load (baseline)"
    );

    session
        .screenshot(ScreenshotOptions {
            full_page: false,
            prepare_lazy_content: false,
            timeout_ms: 8_000,
            ..Default::default()
        })
        .await
        .expect("screenshot");

    // The capture must have re-requested the blocked image, so it now decodes
    // at its true size.
    assert!(
        fixture_image_loaded(&session).await,
        "the agent-default capture did not re-request the blocked image: it is \
         still not decoded ({IMG_W}x{IMG_H} expected)"
    );

    session.shutdown().await;
}

/// Whether the page's fixture image has decoded at its true size.
///
/// `naturalWidth` is `0` for a blocked or broken image, which is exactly the
/// failure this suite guards.
async fn fixture_image_loaded(session: &BrowserSession) -> bool {
    let value = session
        .evaluate(&format!(
            "(function(){{const i=document.images[0];\
             return !!i && i.complete && i.naturalWidth === {IMG_W} && \
             i.naturalHeight === {IMG_H};}})()"
        ))
        .await
        .unwrap_or(serde_json::Value::Bool(false));
    value.as_bool().unwrap_or(false)
}

/// The AX tree must not change because of the screenshot's blocklist lift.
#[tokio::test]
async fn screenshot_does_not_change_the_tree() {
    if flashbrowse_cdp::test_support::skip_no_chrome() {
        return;
    }
    let port = spawn_server();
    let url = format!("http://127.0.0.1:{port}/");

    let mut session = BrowserSession::launch(SessionConfig {
        resource_policy: ResourcePolicy::AgentDefault,
        ..Default::default()
    })
    .await
    .expect("launch");
    let before = session.open(&url).await.expect("open");
    session
        .screenshot(ScreenshotOptions::default())
        .await
        .expect("screenshot");
    let after = session.open(&url).await.expect("re-open");
    assert_eq!(before, after, "the screenshot changed the compressed tree");
    session.shutdown().await;
}

/// The agent's scroll position must survive the lazy-content prepare.
#[tokio::test]
async fn screenshot_preserves_the_scroll_position() {
    if flashbrowse_cdp::test_support::skip_no_chrome() {
        return;
    }
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
    let url = format!("file://{}", dir.join("index.html").display());

    let mut session = BrowserSession::launch(local_fixture_config())
        .await
        .expect("launch");
    session.open(&url).await.expect("open");

    // Set a known scroll position directly. This test covers screenshot
    // position preservation; synthetic wheel input is covered by the action
    // tests and can vary with platform/browser viewport behavior.
    session
        .evaluate("window.scrollTo(0, 2000); true")
        .await
        .expect("set initial scroll position");

    let pos_before = session.evaluate_scroll_y().await;
    assert!(pos_before > 0.0, "scroll did not move the page");

    session
        .screenshot(ScreenshotOptions {
            full_page: false,
            prepare_lazy_content: true,
            timeout_ms: 3_000,
            ..Default::default()
        })
        .await
        .expect("screenshot");

    let pos_after = session.evaluate_scroll_y().await;
    assert!(
        (pos_after - pos_before).abs() < 5.0,
        "the screenshot moved the viewport: {pos_before} -> {pos_after}"
    );
    session.shutdown().await;
}

/// The lazy-content prepare has to bring a lazy image into view.
///
/// An IntersectionObserver callback and the native `loading="lazy"` loader
/// both run on a rendering opportunity, so a scroll that never yields leaves
/// the source of a below-the-fold image unset and the capture shows the
/// placeholder.
#[tokio::test]
async fn the_lazy_prepare_assigns_the_sources_of_lazy_images() {
    if flashbrowse_cdp::test_support::skip_no_chrome() {
        return;
    }
    let html = r#"<html><body style="margin:0">
<h1>Lazy</h1>
<div style="height:200vh"></div>
<img id="observer" width="32" height="20" alt="observer lazy" data-src="/p.png">
<img id="native" loading="lazy" width="32" height="20" alt="native lazy" src="/p.png">
<script>
const img = document.getElementById('observer');
const io = new IntersectionObserver(function (entries) {
  for (const entry of entries) {
    if (entry.isIntersecting) {
      img.src = img.dataset.src;
      io.disconnect();
    }
  }
});
io.observe(img);
</script>
</body></html>"#;
    let port = spawn_server_with(html);
    let url = format!("http://127.0.0.1:{port}/");

    let mut session = BrowserSession::launch(SessionConfig {
        resource_policy: ResourcePolicy::FullRender,
        ..Default::default()
    })
    .await
    .expect("launch");
    session.open(&url).await.expect("open");

    let before = session
        .evaluate("document.getElementById('observer').getAttribute('src')")
        .await
        .expect("read the source before the capture");
    assert!(
        before.is_null(),
        "the observer image is below the fold and has no source yet: {before:?}"
    );

    session
        .screenshot(ScreenshotOptions {
            full_page: false,
            prepare_lazy_content: true,
            timeout_ms: 8_000,
            ..Default::default()
        })
        .await
        .expect("screenshot");

    for id in ["observer", "native"] {
        let width = session
            .evaluate(&format!("document.getElementById('{id}').naturalWidth"))
            .await
            .expect("read the decoded width");
        assert_eq!(
            width.as_u64(),
            Some(u64::from(IMG_W)),
            "the {id} image must have loaded after the prepare: {width:?}"
        );
    }

    let scroll = session.evaluate_scroll_y().await;
    assert!(
        scroll.abs() < 5.0,
        "the scroll position must be restored: {scroll}"
    );

    session.shutdown().await;
}

#[tokio::test]
async fn cancelled_screenshot_preserves_session_and_restores_scroll() {
    if flashbrowse_cdp::test_support::skip_no_chrome() {
        return;
    }
    let port = spawn_server_with(
        "<html><body><h1>Cancel</h1><div style='height:8000px'></div></body></html>",
    );
    let mut session = BrowserSession::launch(SessionConfig::default())
        .await
        .unwrap();
    session
        .open(&format!("http://127.0.0.1:{port}/"))
        .await
        .unwrap();
    session
        .evaluate("window.scrollTo(0, 120); true")
        .await
        .unwrap();
    let before = session.evaluate_scroll_y().await;
    {
        let screenshot = session.screenshot(ScreenshotOptions::default());
        let wait_for_scroll = async {
            tokio::time::timeout(std::time::Duration::from_secs(5), async {
                loop {
                    if session.evaluate_scroll_y().await > before + 100.0 {
                        break;
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
                }
            })
            .await
            .expect("screenshot did not scroll the page");
        };
        tokio::select! {
            _ = wait_for_scroll => {},
            result = screenshot => panic!("screenshot finished before cancellation: {result:?}"),
        }
    }
    assert!(
        session.client().is_connected(),
        "cancelling screenshot preparation must preserve the browser session"
    );
    session
        .wait_for_capture_restoration()
        .await
        .expect("cancellation cleanup should restore the resource policy");
    session
        .evaluate(&format!(
            "(() => {{ const img = new Image(); img.src = 'http://127.0.0.1:{port}/p.png?after-cancel=1'; document.body.append(img); return true; }})()"
        ))
        .await
        .expect("request a new image after cancellation");
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    assert_eq!(
        session
            .evaluate("document.images[document.images.length - 1].naturalWidth")
            .await
            .unwrap(),
        serde_json::json!(0),
        "agent-default must block a fresh image request after cancellation"
    );
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    let after = session.evaluate_scroll_y().await;
    assert!(
        (before - after).abs() < 5.0,
        "scroll changed from {before} to {after}"
    );
    assert!(
        session
            .screenshot(ScreenshotOptions {
                prepare_lazy_content: false,
                ..ScreenshotOptions::default()
            })
            .await
            .is_ok(),
        "same browser session should remain usable after cancelling capture"
    );
    session.shutdown().await;
}

/// The prepare timeout is capped, whatever the caller asks for.
#[tokio::test]
async fn screenshot_timeout_is_capped() {
    if flashbrowse_cdp::test_support::skip_no_chrome() {
        return;
    }
    let mut session = BrowserSession::launch(local_fixture_config())
        .await
        .expect("launch");
    session.open(&fixture_file_url()).await.expect("open");
    let started = std::time::Instant::now();
    let _ = session
        .screenshot(ScreenshotOptions {
            full_page: false,
            prepare_lazy_content: true,
            timeout_ms: u64::MAX,
            ..Default::default()
        })
        .await;
    assert!(
        started.elapsed() < std::time::Duration::from_millis(SCREENSHOT_PREPARE_MS_MAX + 5_000),
        "the prepare timeout was not capped"
    );
    session.shutdown().await;
}

/// In shadow mode, the legacy decision remains authoritative until the
/// candidate clears the accuracy and latency gates. Both decisions must
/// settle without hitting the 15 second deadline.
///
/// The settle loop used to require `nodes.len() >= 3` before accepting a
/// tree, so a minimal page ("<h1>Hi</h1>") never satisfied the exit
/// condition and every open waited out the whole settle deadline (15 s).
#[tokio::test]
async fn minimal_page_settles_quickly() {
    if flashbrowse_cdp::test_support::skip_no_chrome() {
        return;
    }
    let port = spawn_server_with("<html><body><h1>Hi</h1></body></html>");
    let url = format!("http://127.0.0.1:{port}/");

    let mut session = BrowserSession::launch(SessionConfig::default())
        .await
        .expect("launch");
    let started = std::time::Instant::now();
    let tree = session.open(&url).await.expect("open");
    let elapsed = started.elapsed();

    assert!(!tree.is_empty(), "the tree must not be empty");

    // The regression this guards is a 15 s stall: the loop once required
    // `nodes.len() >= 3`, so a one heading page never satisfied the exit
    // condition and every open waited out the whole settle deadline. Assert
    // that directly, via the settle outcome, rather than a wall clock bound.
    //
    // A `< 3 s` bound collided with the loop's own 3000 ms `commit_fallback`:
    // when the runner was slow enough that no `Page.lifecycleEvent` arrived
    // within 3 s (seen on a loaded Windows CI box), the designed fallback
    // engaged, added the small-tree quiet window, and the open took ~4.3 s
    // with a correct tree. That is the safety net working, not a failure. The
    // backstop below is generous on purpose; a real stall still fails it.
    assert_eq!(
        session
            .last_settle()
            .map(|settle| settle.exit_reason.as_str()),
        Some("settled"),
        "a minimal page must settle from a stable AX snapshot, not the deadline \
         (took {elapsed:?})"
    );
    assert!(
        elapsed < std::time::Duration::from_secs(10),
        "a minimal page took {elapsed:?} to settle, far past the expected ~0.5 s"
    );
    session.shutdown().await;
}

#[tokio::test]
async fn sparse_complete_ax_tree_does_not_hit_settle_deadline() {
    if flashbrowse_cdp::test_support::skip_no_chrome() {
        return;
    }
    let html = "<html><body><div id='root'></div><script>let el=document.getElementById('root');for(let i=0;i<80;i++){const next=document.createElement('el-'+i);el.appendChild(next);el=next;}el.textContent='deep-leaf-token';</script></body></html>";
    let port = spawn_server_with(html);
    let url = format!("http://127.0.0.1:{port}/");

    let mut session = BrowserSession::launch(SessionConfig::default())
        .await
        .expect("launch");
    let started = std::time::Instant::now();
    let tree = session.open(&url).await.expect("open");
    let elapsed = started.elapsed();

    assert!(
        tree.contains("deep-leaf-token"),
        "the only page text must survive"
    );
    // `exit_reason` is the real guard (a stall would report `deadline`); the
    // wall-clock backstop is generous so a slow runner hitting the loop's own
    // 3000 ms `commit_fallback` does not fail a correct open.
    assert_eq!(
        session
            .last_settle()
            .map(|settle| settle.exit_reason.as_str()),
        Some("settled"),
        "the open must settle from a stable AX snapshot, not the deadline \
         (took {elapsed:?})"
    );
    assert!(
        elapsed < std::time::Duration::from_secs(10),
        "a complete sparse AX tree took {elapsed:?} to settle"
    );
    session.shutdown().await;
}

/// Content added by a hydration timer shortly after `readyState` becomes
/// "complete" must appear in the tree.
///
/// The settle loop used to exit on the quiet window that starts when the
/// document finishes loading - which is *before* a `setTimeout(..., 1200)`
/// fires. The small-tree quiet window must cover that range, otherwise the
/// late content is truncated (the worst kind of wrong answer: a confident
/// tree that is missing the very thing the agent is looking for).
#[tokio::test]
async fn late_hydration_is_captured() {
    if flashbrowse_cdp::test_support::skip_no_chrome() {
        return;
    }
    let html = "<html><body><h1>Slow page</h1><div id=\"t\">placeholder</div>\
<script>setTimeout(function(){\
document.getElementById('t').innerHTML = '<a href=\"/late\">late link</a>';\
}, 1200);</script></body></html>";
    let port = spawn_server_with(html);
    let url = format!("http://127.0.0.1:{port}/");

    let mut session = BrowserSession::launch(SessionConfig::default())
        .await
        .expect("launch");
    let tree = session.open(&url).await.expect("open");

    assert!(
        tree.contains("late link"),
        "content hydrated 1.2 s after load was truncated:\n{tree}"
    );
    session.shutdown().await;
}

/// Same-length text and ARIA changes must reset settling through mutations.
#[tokio::test]
async fn same_length_aria_change_is_captured() {
    if flashbrowse_cdp::test_support::skip_no_chrome() {
        return;
    }
    let html = "<html><body><button id='b' aria-label='Before'>Click</button>\
<script>setTimeout(() => document.getElementById('b').setAttribute('aria-label', 'After!'), 500)</script>\
</body></html>";
    let port = spawn_server_with(html);
    let url = format!("http://127.0.0.1:{port}/");
    let mut session = BrowserSession::launch(SessionConfig::default())
        .await
        .expect("launch");
    let tree = session.open(&url).await.expect("open");
    assert!(
        tree.contains("After!"),
        "same-length aria-label update was missed: {tree}"
    );
    assert!(
        !tree.contains("Before"),
        "stale aria-label remained in tree: {tree}"
    );
    session.shutdown().await;
}
