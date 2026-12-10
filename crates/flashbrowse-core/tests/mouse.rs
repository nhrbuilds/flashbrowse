//! Coordinate mouse input, on Chrome (CDP) and Firefox (BiDi).
//!
//! The page records every pointer event it sees, so the test can assert what
//! the browser actually received rather than what the code intended: which
//! element was hit, whether a button was held across calls, and whether the
//! coordinates are viewport pixels.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use flashbrowse_core::actions::mouse::{MouseButton, MouseCommand};
use flashbrowse_core::{
    BrowserEngine, EngineSession, EngineSessionConfig, ResourcePolicy, SessionConfig,
};

/// A page with two targets at known positions and an event recorder.
///
/// The first button sits at the top left of the document. The second sits
/// 2000px down, so it only enters the viewport after a scroll.
const PAGE: &str = r##"<!doctype html>
<html><body style="margin:0">
<div id="log" style="position:fixed;left:0;top:0;z-index:9"></div>
<button id="top" style="position:absolute;left:40px;top:60px;width:200px;height:60px"
  onclick="this.textContent='TOP HIT'">Top Target</button>
<div style="height:6000px"></div>
<button id="deep" style="position:absolute;left:40px;top:5100px;width:200px;height:60px"
  onclick="this.textContent='DEEP HIT'">Deep Target</button>
<iframe src="/frame.html" style="position:absolute;left:40px;top:300px;width:320px;height:120px;border:0"></iframe>
<script>
window.__events = [];
for (const type of ['mousedown','mouseup','mousemove','click','dblclick','contextmenu','auxclick','wheel']) {
  document.addEventListener(type, function (e) {
    window.__events.push({
      type: type,
      x: e.clientX,
      y: e.clientY,
      buttons: e.buttons,
      button: e.button,
      target: e.target && e.target.id
    });
  }, true);
}
</script>
</body></html>"##;

/// A same-origin frame with its own button, so a coordinate click inside a
/// frame can be told apart from a click on the parent page.
const FRAME: &str = r##"<!doctype html>
<html><body style="margin:0">
<button id="inner" style="position:absolute;left:20px;top:20px;width:120px;height:40px"
  onclick="this.textContent='INNER HIT'; parent.__frameHit = true">Inner</button>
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
    let body = if req.contains("/frame.html") {
        FRAME
    } else {
        PAGE
    };
    let head = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    let _ = stream.write_all(head.as_bytes());
    let _ = stream.write_all(body.as_bytes());
}

fn chrome_available() -> bool {
    !flashbrowse_cdp::test_support::skip_no_chrome()
}

fn firefox_available() -> bool {
    let available = flashbrowse_bidi::find_firefox(None).is_ok();
    if !available
        && matches!(
            std::env::var("FLASHBROWSE_REQUIRE_FIREFOX").as_deref(),
            Ok("1")
        )
    {
        panic!("FLASHBROWSE_REQUIRE_FIREFOX=1 but Firefox could not be discovered");
    }
    available
}

/// Firefox launches a full browser plus the BiDi handshake, so only one
/// Firefox session runs at a time.
static FIREFOX_SESSION_LOCK: std::sync::LazyLock<tokio::sync::Mutex<()>> =
    std::sync::LazyLock::new(|| tokio::sync::Mutex::new(()));

fn launch_config(engine: BrowserEngine) -> EngineSessionConfig {
    EngineSessionConfig {
        base: SessionConfig {
            engine,
            resource_policy: ResourcePolicy::FullRender,
            ..SessionConfig::default()
        },
        ..EngineSessionConfig::default()
    }
}

async fn launch(engine: BrowserEngine) -> EngineSession {
    match EngineSession::launch(launch_config(engine)).await {
        Ok(session) => session,
        Err(err) => {
            // Firefox can discard the browsing context it has just created
            // while it is still starting, and a loaded runner makes that race
            // more likely. One retry covers it; any other error fails here.
            let text = err.to_string();
            let discarded_context = text.contains("browsingContext.create")
                && text.contains("DiscardedBrowsingContext");
            if !discarded_context {
                panic!("launch: {err}");
            }
            eprintln!("launch: {err}; retrying the Firefox launch once");
            EngineSession::launch(launch_config(engine))
                .await
                .unwrap_or_else(|err| panic!("launch: {err}"))
        }
    }
}

/// The recorded events, as a JSON array.
async fn events(session: &EngineSession) -> Vec<serde_json::Value> {
    let value = session
        .evaluate("JSON.stringify(window.__events || [])")
        .await
        .expect("read events");
    let text = value.as_str().unwrap_or("[]").to_string();
    serde_json::from_str(&text).unwrap_or_default()
}

fn find<'a>(events: &'a [serde_json::Value], kind: &str) -> Option<&'a serde_json::Value> {
    events
        .iter()
        .find(|e| e.get("type").and_then(|t| t.as_str()) == Some(kind))
}

/// Clicking at viewport coordinates must hit the element that is visible
/// there, on both engines.
async fn coordinate_click_hits_the_visible_target(engine: BrowserEngine) {
    let (url, _stop) = start_server();
    let mut session = launch(engine).await;
    session.open(&url).await.expect("open");

    // The top button occupies x 40..240, y 60..120 of the viewport.
    session
        .mouse(&MouseCommand::Click {
            x: 100.0,
            y: 90.0,
            button: MouseButton::Left,
            click_count: 1,
        })
        .await
        .expect("coordinate click");

    let events = events(&session).await;
    let down = find(&events, "mousedown").expect("a mousedown was recorded");
    assert_eq!(
        down.get("target").and_then(|t| t.as_str()),
        Some("top"),
        "the click at (100, 90) must land on the top button: {events:?}"
    );

    let tree = session.last_tree().to_string();
    assert!(
        tree.contains("TOP HIT"),
        "the button handler must have run: {tree}"
    );

    session.shutdown().await;
}

#[tokio::test]
async fn chrome_coordinate_click_hits_the_visible_target() {
    if !chrome_available() {
        return;
    }
    coordinate_click_hits_the_visible_target(BrowserEngine::Chrome).await;
}

#[tokio::test]
async fn firefox_coordinate_click_hits_the_visible_target() {
    if !firefox_available() {
        return;
    }
    let _guard = FIREFOX_SESSION_LOCK.lock().await;
    coordinate_click_hits_the_visible_target(BrowserEngine::Firefox).await;
}

/// The coordinates are viewport pixels: after a scroll, the same number
/// points at whatever is visible now, not at the document origin.
async fn coordinates_follow_the_scrolled_viewport(engine: BrowserEngine) {
    let (url, _stop) = start_server();
    let mut session = launch(engine).await;
    session.open(&url).await.expect("open");

    session
        .evaluate("window.scrollTo(0, 5000)")
        .await
        .expect("scroll");
    // The scroll is applied by the page; give it a moment to settle.
    tokio::time::sleep(Duration::from_millis(200)).await;
    let scrolled = session.evaluate_scroll_y().await;
    assert!(
        (scrolled - 5000.0).abs() < 1.0,
        "the page must be scrolled to exactly 5000, scrollY was {scrolled}"
    );

    // The deep button spans document y 5100..5160, so after the scroll it
    // sits at viewport y 100..160. The top button spans document y 60..120,
    // which is the document-space reading of viewport y 100: an engine that
    // treated the coordinate as a document offset would hit "top" here.
    session
        .mouse(&MouseCommand::Click {
            x: 100.0,
            y: 130.0,
            button: MouseButton::Left,
            click_count: 1,
        })
        .await
        .expect("coordinate click after scroll");

    let events = events(&session).await;
    let down = find(&events, "mousedown").expect("a mousedown was recorded");
    assert_eq!(
        down.get("target").and_then(|t| t.as_str()),
        Some("deep"),
        "after a scroll, viewport (100, 130) must be the deep button: {events:?}"
    );

    session.shutdown().await;
}

#[tokio::test]
async fn chrome_coordinates_follow_the_scrolled_viewport() {
    if !chrome_available() {
        return;
    }
    coordinates_follow_the_scrolled_viewport(BrowserEngine::Chrome).await;
}

#[tokio::test]
async fn firefox_coordinates_follow_the_scrolled_viewport() {
    if !firefox_available() {
        return;
    }
    let _guard = FIREFOX_SESSION_LOCK.lock().await;
    coordinates_follow_the_scrolled_viewport(BrowserEngine::Firefox).await;
}

/// A press in one call must still be held in the next call, so that
/// `down` then `move` then `up` is a drag and not three loose events.
async fn a_pressed_button_stays_held_across_calls(engine: BrowserEngine) {
    let (url, _stop) = start_server();
    let mut session = launch(engine).await;
    session.open(&url).await.expect("open");

    session
        .mouse(&MouseCommand::Down {
            x: 100.0,
            y: 90.0,
            button: MouseButton::Left,
        })
        .await
        .expect("mouse down");
    session
        .mouse(&MouseCommand::Move { x: 140.0, y: 110.0 })
        .await
        .expect("mouse move");
    session
        .mouse(&MouseCommand::Up {
            x: 140.0,
            y: 110.0,
            button: MouseButton::Left,
        })
        .await
        .expect("mouse up");

    let events = events(&session).await;
    let moved = events
        .iter()
        .find(|e| {
            e.get("type").and_then(|t| t.as_str()) == Some("mousemove")
                && e.get("buttons").and_then(|b| b.as_i64()) == Some(1)
        })
        .unwrap_or_else(|| panic!("a move with the left button held was never seen: {events:?}"));

    assert_eq!(
        moved.get("x").and_then(|x| x.as_i64()),
        Some(140),
        "the held move must be reported at the new point: {events:?}"
    );
    let up = find(&events, "mouseup").expect("a mouseup was recorded");
    assert_eq!(up.get("buttons").and_then(|b| b.as_i64()), Some(0));

    session.shutdown().await;
}

#[tokio::test]
async fn chrome_a_pressed_button_stays_held_across_calls() {
    if !chrome_available() {
        return;
    }
    a_pressed_button_stays_held_across_calls(BrowserEngine::Chrome).await;
}

#[tokio::test]
async fn firefox_a_pressed_button_stays_held_across_calls() {
    if !firefox_available() {
        return;
    }
    let _guard = FIREFOX_SESSION_LOCK.lock().await;
    a_pressed_button_stays_held_across_calls(BrowserEngine::Firefox).await;
}

/// A drag must produce a press, a move with the button held, and a release.
async fn a_drag_presses_moves_and_releases(engine: BrowserEngine) {
    let (url, _stop) = start_server();
    let mut session = launch(engine).await;
    session.open(&url).await.expect("open");

    session
        .mouse(&MouseCommand::Drag {
            from_x: 100.0,
            from_y: 90.0,
            to_x: 160.0,
            to_y: 100.0,
        })
        .await
        .expect("drag");

    let events = events(&session).await;
    assert!(
        find(&events, "mousedown").is_some(),
        "a drag presses the button: {events:?}"
    );
    assert!(
        events.iter().any(|e| {
            e.get("type").and_then(|t| t.as_str()) == Some("mousemove")
                && e.get("buttons").and_then(|b| b.as_i64()) == Some(1)
        }),
        "a drag moves with the button held: {events:?}"
    );
    let up = find(&events, "mouseup").expect("a drag releases the button");
    assert_eq!(up.get("buttons").and_then(|b| b.as_i64()), Some(0));

    session.shutdown().await;
}

#[tokio::test]
async fn chrome_a_drag_presses_moves_and_releases() {
    if !chrome_available() {
        return;
    }
    a_drag_presses_moves_and_releases(BrowserEngine::Chrome).await;
}

#[tokio::test]
async fn firefox_a_drag_presses_moves_and_releases() {
    if !firefox_available() {
        return;
    }
    let _guard = FIREFOX_SESSION_LOCK.lock().await;
    a_drag_presses_moves_and_releases(BrowserEngine::Firefox).await;
}

/// The secondary button must arrive as a right click.
async fn a_right_click_uses_the_secondary_button(engine: BrowserEngine) {
    let (url, _stop) = start_server();
    let mut session = launch(engine).await;
    session.open(&url).await.expect("open");

    session
        .mouse(&MouseCommand::Click {
            x: 100.0,
            y: 90.0,
            button: MouseButton::Right,
            click_count: 1,
        })
        .await
        .expect("right click");

    let events = events(&session).await;
    let down = find(&events, "mousedown").expect("a mousedown was recorded");
    assert_eq!(
        down.get("button").and_then(|b| b.as_i64()),
        Some(2),
        "the secondary button must be reported as button 2: {events:?}"
    );

    session.shutdown().await;
}

#[tokio::test]
async fn chrome_a_right_click_uses_the_secondary_button() {
    if !chrome_available() {
        return;
    }
    a_right_click_uses_the_secondary_button(BrowserEngine::Chrome).await;
}

#[tokio::test]
async fn firefox_a_right_click_uses_the_secondary_button() {
    if !firefox_available() {
        return;
    }
    let _guard = FIREFOX_SESSION_LOCK.lock().await;
    a_right_click_uses_the_secondary_button(BrowserEngine::Firefox).await;
}

/// The wheel must scroll the page at the point it was turned.
async fn the_wheel_scrolls_the_page(engine: BrowserEngine) {
    let (url, _stop) = start_server();
    let mut session = launch(engine).await;
    session.open(&url).await.expect("open");

    session
        .mouse(&MouseCommand::Wheel {
            x: 100.0,
            y: 90.0,
            delta_x: 0.0,
            delta_y: 400.0,
        })
        .await
        .expect("wheel");

    // A wheel scroll can be animated: Chrome animates it on macOS, so the
    // page is read again for a moment instead of once. The scroll still has
    // to happen.
    let mut scrolled = session.evaluate_scroll_y().await;
    for _ in 0..40 {
        if scrolled > 0.0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
        scrolled = session.evaluate_scroll_y().await;
    }
    assert!(
        scrolled > 0.0,
        "the wheel must have scrolled the page down, scrollY was {scrolled}"
    );

    session.shutdown().await;
}

#[tokio::test]
async fn chrome_the_wheel_scrolls_the_page() {
    if !chrome_available() {
        return;
    }
    the_wheel_scrolls_the_page(BrowserEngine::Chrome).await;
}

#[tokio::test]
async fn firefox_the_wheel_scrolls_the_page() {
    if !firefox_available() {
        return;
    }
    let _guard = FIREFOX_SESSION_LOCK.lock().await;
    the_wheel_scrolls_the_page(BrowserEngine::Firefox).await;
}

/// A double click must reach the page as a double click, not as two single
/// clicks.
async fn a_double_click_reaches_the_page_as_one(engine: BrowserEngine) {
    let (url, _stop) = start_server();
    let mut session = launch(engine).await;
    session.open(&url).await.expect("open");

    session
        .mouse(&MouseCommand::Click {
            x: 100.0,
            y: 90.0,
            button: MouseButton::Left,
            click_count: 2,
        })
        .await
        .expect("double click");

    let events = events(&session).await;
    assert!(
        find(&events, "dblclick").is_some(),
        "the page must have seen a dblclick: {events:?}"
    );

    session.shutdown().await;
}

#[tokio::test]
async fn chrome_a_double_click_reaches_the_page_as_one() {
    if !chrome_available() {
        return;
    }
    a_double_click_reaches_the_page_as_one(BrowserEngine::Chrome).await;
}

#[tokio::test]
async fn firefox_a_double_click_reaches_the_page_as_one() {
    if !firefox_available() {
        return;
    }
    let _guard = FIREFOX_SESSION_LOCK.lock().await;
    a_double_click_reaches_the_page_as_one(BrowserEngine::Firefox).await;
}

/// The middle button is the third button on both engines.
async fn the_middle_button_reaches_the_page(engine: BrowserEngine) {
    let (url, _stop) = start_server();
    let mut session = launch(engine).await;
    session.open(&url).await.expect("open");

    session
        .mouse(&MouseCommand::Click {
            x: 100.0,
            y: 90.0,
            button: MouseButton::Middle,
            click_count: 1,
        })
        .await
        .expect("middle click");

    let events = events(&session).await;
    let down = find(&events, "mousedown").expect("a mousedown was recorded");
    assert_eq!(
        down.get("button").and_then(|b| b.as_i64()),
        Some(1),
        "the middle button must be reported as button 1: {events:?}"
    );

    session.shutdown().await;
}

#[tokio::test]
async fn chrome_the_middle_button_reaches_the_page() {
    if !chrome_available() {
        return;
    }
    the_middle_button_reaches_the_page(BrowserEngine::Chrome).await;
}

#[tokio::test]
async fn firefox_the_middle_button_reaches_the_page() {
    if !firefox_available() {
        return;
    }
    let _guard = FIREFOX_SESSION_LOCK.lock().await;
    the_middle_button_reaches_the_page(BrowserEngine::Firefox).await;
}

/// The coordinates stay CSS pixels under a device pixel ratio of 2: the same
/// number must reach the same element, because a ratio never changes the CSS
/// pixel grid.
async fn the_coordinates_survive_a_device_pixel_ratio(engine: BrowserEngine) {
    let (url, _stop) = start_server();
    let mut session = launch(engine).await;
    session.open(&url).await.expect("open");

    session
        .emulate(flashbrowse_core::EmulationOptions {
            viewport: Some(flashbrowse_core::ViewportOptions {
                width: 1280,
                height: 800,
                device_scale_factor: 2.0,
                mobile: false,
            }),
            ..Default::default()
        })
        .await
        .expect("emulate");

    session
        .mouse(&MouseCommand::Click {
            x: 100.0,
            y: 90.0,
            button: MouseButton::Left,
            click_count: 1,
        })
        .await
        .expect("coordinate click under a 2x ratio");

    let events = events(&session).await;
    let down = find(&events, "mousedown").expect("a mousedown was recorded");
    assert_eq!(
        down.get("target").and_then(|t| t.as_str()),
        Some("top"),
        "CSS coordinates must not change with the device pixel ratio: {events:?}"
    );

    session.shutdown().await;
}

#[tokio::test]
async fn chrome_the_coordinates_survive_a_device_pixel_ratio() {
    if !chrome_available() {
        return;
    }
    the_coordinates_survive_a_device_pixel_ratio(BrowserEngine::Chrome).await;
}

#[tokio::test]
async fn firefox_the_coordinates_survive_a_device_pixel_ratio() {
    if !firefox_available() {
        return;
    }
    let _guard = FIREFOX_SESSION_LOCK.lock().await;
    the_coordinates_survive_a_device_pixel_ratio(BrowserEngine::Firefox).await;
}

/// A click inside a same-origin frame must reach the frame's own element.
async fn a_click_inside_a_frame_reaches_the_frame(engine: BrowserEngine) {
    let (url, _stop) = start_server();
    let mut session = launch(engine).await;
    session.open(&url).await.expect("open");
    // The frame is at viewport 40..360, 300..420; its button is 20px inside
    // the frame, so it sits at viewport (60, 320).
    tokio::time::sleep(Duration::from_millis(300)).await;

    session
        .mouse(&MouseCommand::Click {
            x: 60.0,
            y: 320.0,
            button: MouseButton::Left,
            click_count: 1,
        })
        .await
        .expect("coordinate click inside the frame");

    let hit = session
        .evaluate("String(window.__frameHit === true)")
        .await
        .expect("read the frame flag");
    assert_eq!(
        hit.as_str(),
        Some("true"),
        "the click must have reached the button inside the frame"
    );

    session.shutdown().await;
}

#[tokio::test]
async fn chrome_a_click_inside_a_frame_reaches_the_frame() {
    if !chrome_available() {
        return;
    }
    a_click_inside_a_frame_reaches_the_frame(BrowserEngine::Chrome).await;
}

#[tokio::test]
async fn firefox_a_click_inside_a_frame_reaches_the_frame() {
    if !firefox_available() {
        return;
    }
    let _guard = FIREFOX_SESSION_LOCK.lock().await;
    a_click_inside_a_frame_reaches_the_frame(BrowserEngine::Firefox).await;
}

/// Releasing a button that was never pressed must not crash the session. It
/// may be reported as an error, but the session stays usable.
async fn releasing_a_button_that_was_never_pressed_is_harmless(engine: BrowserEngine) {
    let (url, _stop) = start_server();
    let mut session = launch(engine).await;
    session.open(&url).await.expect("open");

    let _ = session
        .mouse(&MouseCommand::Up {
            x: 100.0,
            y: 90.0,
            button: MouseButton::Left,
        })
        .await;

    // The session must still work.
    let tree = session
        .mouse(&MouseCommand::Click {
            x: 100.0,
            y: 90.0,
            button: MouseButton::Left,
            click_count: 1,
        })
        .await
        .expect("the session must still be usable");
    assert!(
        tree.contains("TOP HIT"),
        "the click after the stray release must still work: {tree}"
    );

    session.shutdown().await;
}

#[tokio::test]
async fn chrome_releasing_a_button_that_was_never_pressed_is_harmless() {
    if !chrome_available() {
        return;
    }
    releasing_a_button_that_was_never_pressed_is_harmless(BrowserEngine::Chrome).await;
}

#[tokio::test]
async fn firefox_releasing_a_button_that_was_never_pressed_is_harmless() {
    if !firefox_available() {
        return;
    }
    let _guard = FIREFOX_SESSION_LOCK.lock().await;
    releasing_a_button_that_was_never_pressed_is_harmless(BrowserEngine::Firefox).await;
}
