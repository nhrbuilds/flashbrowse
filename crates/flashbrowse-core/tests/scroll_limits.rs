//! A scroll with nowhere left to go is a no-op, not a failure.
//!
//! The viewport and an element scroll container both report how far they can
//! still move. A surface already at its limit in the requested direction has
//! nothing to do, which is what a page that cannot scroll does, while a
//! surface with room that refuses to move is still an error.

use std::time::Duration;

use flashbrowse_core::actions::ScrollDirection;
use flashbrowse_core::{
    BrowserEngine, EngineSession, EngineSessionConfig, ResourcePolicy, SessionConfig,
};

/// A tall page, so the viewport has room to scroll.
const TALL: &str = "data:text/html,<html><body style='margin:0;height:4000px'><button id='top'>top</button></body></html>";

/// A scroll container whose own offset is pinned to 0: it reports room it can
/// never use. The button sits at the top of its content, already in view.
const PINNED: &str = "data:text/html,<html><body style='margin:0'><div id='c' style='width:240px;height:100px;overflow:auto'><button id='inner'>inner</button><div style='height:1000px'></div></div><script>var c=document.getElementById('c');Object.defineProperty(c,'scrollTop',{get:function(){return 0},set:function(){}});</script></body></html>";

/// The same container with the button at the bottom of its content, so the
/// container can be parked at its limit with the button still in view.
const AT_BOTTOM: &str = "data:text/html,<html><body style='margin:0'><div id='c' style='width:240px;height:100px;overflow:auto'><div style='height:1000px'></div><button id='inner'>inner</button></div></body></html>";

async fn launch() -> EngineSession {
    EngineSession::launch(EngineSessionConfig {
        base: SessionConfig {
            engine: BrowserEngine::Chrome,
            resource_policy: ResourcePolicy::FullRender,
            ..SessionConfig::default()
        },
        ..EngineSessionConfig::default()
    })
    .await
    .expect("launch")
}

/// The action id of the first element with the given role in a tree.
///
/// The ids are session scoped, so the test reads the one it needs from the
/// tree it just got instead of assuming a number.
fn action_id_of(tree: &str, role: &str) -> Option<u32> {
    for line in tree.lines() {
        let trimmed = line.trim_start();
        let Some(rest) = trimmed.strip_prefix('[') else {
            continue;
        };
        let Some(close) = rest.find(']') else {
            continue;
        };
        let digits = &rest[..close];
        if digits.is_empty() || !digits.chars().all(|c| c.is_ascii_digit()) {
            continue;
        }
        if rest[close + 1..].trim_start().starts_with(role) {
            return digits.parse::<u32>().ok();
        }
    }
    None
}

/// The page's vertical offset, read until `wanted` accepts it or the wait runs out.
async fn scroll_y_until(session: &EngineSession, wanted: impl Fn(f64) -> bool) -> f64 {
    let mut y = session.evaluate_scroll_y().await;
    for _ in 0..40 {
        if wanted(y) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
        y = session.evaluate_scroll_y().await;
    }
    y
}

/// The container's own offset and the furthest it can move.
async fn container_scroll(session: &EngineSession) -> (f64, f64) {
    let value = session
        .evaluate(
            "(() => { const c = document.getElementById('c'); return JSON.stringify({ top: c.scrollTop, max: c.scrollHeight - c.clientHeight }); })()",
        )
        .await
        .expect("read the container");
    let text = value.as_str().unwrap_or("{}").to_string();
    let parsed: serde_json::Value = serde_json::from_str(&text).unwrap_or_default();
    (
        parsed.get("top").and_then(|v| v.as_f64()).unwrap_or(0.0),
        parsed.get("max").and_then(|v| v.as_f64()).unwrap_or(0.0),
    )
}

#[tokio::test]
async fn chrome_a_viewport_scroll_at_the_bottom_is_a_no_op() {
    if flashbrowse_cdp::test_support::skip_no_chrome() {
        return;
    }
    let mut session = launch().await;
    session.open(TALL).await.expect("open");
    session
        .evaluate("window.scrollTo(0, document.documentElement.scrollHeight)")
        .await
        .expect("scroll to the bottom");
    let bottom = scroll_y_until(&session, |y| y > 0.0).await;
    assert!(bottom > 0.0, "the page must be parked at its bottom");

    session
        .scroll(ScrollDirection::Down, 400.0)
        .await
        .expect("a scroll at the limit is a no-op, not a failure");

    let after = session.evaluate_scroll_y().await;
    assert!(
        (after - bottom).abs() < 1.0,
        "a no-op must leave the offset alone (bottom={bottom}, after={after})"
    );

    session.shutdown().await;
}

#[tokio::test]
async fn chrome_a_viewport_scroll_at_the_top_is_a_no_op() {
    if flashbrowse_cdp::test_support::skip_no_chrome() {
        return;
    }
    let mut session = launch().await;
    session.open(TALL).await.expect("open");

    session
        .scroll(ScrollDirection::Up, 400.0)
        .await
        .expect("a scroll at the limit is a no-op, not a failure");

    let after = session.evaluate_scroll_y().await;
    assert!(
        after.abs() < 1.0,
        "the page was already at its top, so the offset must stay 0, was {after}"
    );

    session.shutdown().await;
}

#[tokio::test]
async fn chrome_a_viewport_scroll_with_room_still_scrolls() {
    if flashbrowse_cdp::test_support::skip_no_chrome() {
        return;
    }
    let mut session = launch().await;
    session.open(TALL).await.expect("open");

    session
        .scroll(ScrollDirection::Down, 400.0)
        .await
        .expect("scroll");

    let after = scroll_y_until(&session, |y| y > 1.0).await;
    assert!(
        after > 1.0,
        "a scroll with room must move the page, scrollY was {after}"
    );

    session.shutdown().await;
}

#[tokio::test]
async fn chrome_a_container_at_its_limit_is_a_no_op() {
    if flashbrowse_cdp::test_support::skip_no_chrome() {
        return;
    }
    let mut session = launch().await;
    let tree = session.open(AT_BOTTOM).await.expect("open");
    let button = action_id_of(&tree, "Button").expect("the button inside the container");
    session
        .evaluate("document.getElementById('c').scrollTop = 99999")
        .await
        .expect("park the container at its bottom");
    let (top, max) = container_scroll(&session).await;
    assert!(
        max > 0.0 && (max - top).abs() < 1.0,
        "the container must be parked at its limit (top={top}, max={max})"
    );

    session
        .scroll_at(Some(button), ScrollDirection::Down, 120.0)
        .await
        .expect("a scroll at the limit is a no-op, not a failure");

    let (after, _) = container_scroll(&session).await;
    assert!(
        (after - top).abs() < 1.0,
        "a no-op must leave the container alone (before={top}, after={after})"
    );

    session.shutdown().await;
}

#[tokio::test]
async fn chrome_a_container_with_room_that_refuses_to_move_still_fails() {
    if flashbrowse_cdp::test_support::skip_no_chrome() {
        return;
    }
    let mut session = launch().await;
    let tree = session.open(PINNED).await.expect("open");
    let button = action_id_of(&tree, "Button").expect("the button inside the container");
    let (top, max) = container_scroll(&session).await;
    assert!(
        max > 1.0 && top.abs() < 1.0,
        "the container must report room it cannot use (top={top}, max={max})"
    );

    let error = session
        .scroll_at(Some(button), ScrollDirection::Down, 120.0)
        .await
        .expect_err("a surface with room that does not move is still a failure");
    let text = error.to_string();
    assert!(
        text.contains("did not move"),
        "the failure must say the scroll did not move: {text}"
    );

    session.shutdown().await;
}
