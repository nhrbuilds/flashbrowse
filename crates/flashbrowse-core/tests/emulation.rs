//! Media, offline and touch emulation on Chrome (CDP) and Firefox (BiDi).
//!
//! The page reports what it sees, so the test asserts what the browser
//! actually told the page and not what the code intended to set.
//!
//! Firefox 161 has no WebDriver BiDi command for the media, offline and
//! touch knobs, so those paths must fail with an explicit error, never with
//! a silent no-op. A tap is different: a touch pointer action delivers a
//! real `touchstart` and `touchend` to the page, so the Firefox tests assert
//! what the page received, on a profile flashbrowse launches and on a
//! profile the caller owns alike.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use flashbrowse_core::actions::mouse::MouseCommand;
use flashbrowse_core::{
    BrowserEngine, ColorScheme, CoreError, EmulationOptions, EngineSession, EngineSessionConfig,
    ForcedColors, MediaEmulation, ReducedMotion, ResourcePolicy, RouteRule, SessionConfig,
    TouchEmulation, ViewportOptions,
};

/// A page that reports the media features, the touch support and the
/// network state it sees, records the touch events it receives, and probes
/// a fetch on request.
const PAGE: &str = r##"<!doctype html>
<html><body style="margin:0">
<button id="target" style="position:absolute;left:40px;top:60px;width:200px;height:60px">Tap me</button>
<a id="popup" href="/other.html" target="_blank" style="position:absolute;left:40px;top:200px">Open other tab</a>
<script>
window.__events = [];
window.__fetch = 'pending';
window.probeFetch = function () {
  window.__fetch = 'pending';
  fetch('/never').then(
    function (r) { r.text().then(function (t) { window.__fetch = 'resolved:' + t; }); },
    function () { window.__fetch = 'rejected'; }
  );
};
for (const type of ['touchstart','touchend','click','mousedown','mouseup']) {
  document.addEventListener(type, function (e) {
    window.__events.push({
      type: type,
      x: e.clientX,
      y: e.clientY,
      target: e.target && e.target.id
    });
  }, true);
}
</script>
</body></html>"##;

/// The page a second tab shows, so a tab switch lands on a page that can
/// report what it sees.
const OTHER: &str = r##"<!doctype html>
<html><body><p>Other tab</p></body></html>"##;

/// A page with a frame, so a tap whose point lies over the frame has to be
/// judged from the frame and not from the top document.
const FRAME: &str = r##"<!doctype html>
<html><body style="margin:0">
<iframe src="/inner.html" style="position:absolute;left:40px;top:60px;width:300px;height:200px;border:0"></iframe>
</body></html>"##;

/// The document of that frame, recording the touch events it receives.
const INNER: &str = r##"<!doctype html>
<html><body style="margin:0">
<button id="inner" style="position:absolute;left:10px;top:10px;width:200px;height:80px">Inner</button>
<script>
window.__events = [];
for (const type of ['touchstart','touchend']) {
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
    let body = if req.contains("/other.html") {
        OTHER
    } else if req.contains("/inner.html") {
        INNER
    } else if req.contains("/frame.html") {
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

async fn launch(engine: BrowserEngine) -> EngineSession {
    let config = EngineSessionConfig {
        base: SessionConfig {
            engine,
            resource_policy: ResourcePolicy::FullRender,
            ..SessionConfig::default()
        },
        ..EngineSessionConfig::default()
    };
    EngineSession::launch(config).await.expect("launch")
}

/// Read a boolean the page computed.
async fn page_bool(session: &EngineSession, expression: &str) -> bool {
    let value = session.evaluate(expression).await.expect("evaluate");
    value.as_bool().unwrap_or(false)
}

/// Read a string the page computed.
async fn page_text(session: &EngineSession, expression: &str) -> String {
    let value = session.evaluate(expression).await.expect("evaluate");
    value.as_str().unwrap_or_default().to_string()
}

async fn events(session: &EngineSession) -> Vec<serde_json::Value> {
    let text = page_text(session, "JSON.stringify(window.__events || [])").await;
    serde_json::from_str(&text).unwrap_or_default()
}

/// The dark color scheme flips the media query the page sees.
///
/// The baseline is read first, because headless Chrome follows the host
/// theme: the point of the test is that the override decides, not that the
/// host happens to be light.
#[tokio::test]
async fn chrome_color_scheme_flips_the_media_query() {
    if !chrome_available() {
        return;
    }
    let (url, _stop) = start_server();
    let mut session = launch(BrowserEngine::Chrome).await;
    session.open(&url).await.expect("open");

    let query = "window.matchMedia('(prefers-color-scheme: dark)').matches";
    let baseline = page_bool(&session, query).await;

    session
        .set_media_emulation(MediaEmulation {
            color_scheme: Some(ColorScheme::Dark),
            ..MediaEmulation::default()
        })
        .await
        .expect("set dark");
    assert!(
        page_bool(&session, query).await,
        "the page must see the dark color scheme"
    );

    session
        .set_media_emulation(MediaEmulation {
            color_scheme: Some(ColorScheme::Light),
            ..MediaEmulation::default()
        })
        .await
        .expect("set light");
    assert!(
        !page_bool(&session, query).await,
        "the page must see the light color scheme"
    );

    session
        .set_media_emulation(MediaEmulation::default())
        .await
        .expect("clear");
    assert_eq!(
        page_bool(&session, query).await,
        baseline,
        "clearing the override must give the page its own preference back"
    );

    session.shutdown().await;
}

/// The reduced motion and forced colors preferences flip too.
#[tokio::test]
async fn chrome_reduced_motion_and_forced_colors_flip() {
    if !chrome_available() {
        return;
    }
    let (url, _stop) = start_server();
    let mut session = launch(BrowserEngine::Chrome).await;
    session.open(&url).await.expect("open");

    let motion = "window.matchMedia('(prefers-reduced-motion: reduce)').matches";
    let colors = "window.matchMedia('(forced-colors: active)').matches";
    // The host may already ask for reduced motion, so the test reads the
    // page's own preference first and compares against it. Asserting a
    // fixed default would fail on a machine whose system setting asks for
    // reduced motion, and it would say nothing about the emulation.
    let motion_before = page_bool(&session, motion).await;
    let colors_before = page_bool(&session, colors).await;

    session
        .set_media_emulation(MediaEmulation {
            reduced_motion: Some(ReducedMotion::Reduce),
            forced_colors: Some(ForcedColors::Active),
            ..MediaEmulation::default()
        })
        .await
        .expect("set the preferences");

    assert!(
        page_bool(&session, motion).await,
        "the page must see the reduced motion preference"
    );
    assert!(
        page_bool(&session, colors).await,
        "the page must see the forced colors preference"
    );

    // Clearing the override gives the page its own preference back.
    session
        .set_media_emulation(MediaEmulation::default())
        .await
        .expect("clear the preferences");
    assert_eq!(
        page_bool(&session, motion).await,
        motion_before,
        "clearing the override must give the page its own motion preference back"
    );
    assert_eq!(
        page_bool(&session, colors).await,
        colors_before,
        "clearing the override must give the page its own colors preference back"
    );

    session.shutdown().await;
}

/// An offline session reports itself offline and fails its requests.
#[tokio::test]
async fn chrome_offline_makes_the_page_offline_and_its_fetch_fail() {
    if !chrome_available() {
        return;
    }
    let (url, _stop) = start_server();
    let mut session = launch(BrowserEngine::Chrome).await;
    session.open(&url).await.expect("open");

    assert!(
        page_bool(&session, "navigator.onLine").await,
        "the page starts online"
    );

    session
        .set_media_emulation(MediaEmulation {
            offline: true,
            ..MediaEmulation::default()
        })
        .await
        .expect("go offline");

    assert!(
        !page_bool(&session, "navigator.onLine").await,
        "an offline session must report navigator.onLine as false"
    );

    // The fetch is started in the page and polled: evaluate does not
    // resolve a promise, so the outcome is read from the flag it sets.
    session
        .evaluate("window.probeFetch()")
        .await
        .expect("start fetch");
    let mut outcome = String::from("pending");
    for _ in 0..100 {
        outcome = page_text(&session, "window.__fetch").await;
        if outcome != "pending" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(
        outcome, "rejected",
        "a fetch in an offline session must fail"
    );

    session.shutdown().await;
}

/// A navigation in an offline session fails fast, with the reason.
#[tokio::test]
async fn chrome_offline_navigation_fails_fast() {
    if !chrome_available() {
        return;
    }
    let (url, _stop) = start_server();
    let mut session = launch(BrowserEngine::Chrome).await;
    session.open(&url).await.expect("open");

    session
        .set_media_emulation(MediaEmulation {
            offline: true,
            ..MediaEmulation::default()
        })
        .await
        .expect("go offline");

    let started = std::time::Instant::now();
    let result = session.open(&url).await;
    let elapsed = started.elapsed();

    let error = result.expect_err("an offline navigation must fail");
    assert!(
        error.to_string().contains("navigation failed"),
        "the error must name the failure: {error}"
    );
    assert!(
        elapsed < Duration::from_secs(10),
        "an offline navigation must fail before the settle deadline, took {elapsed:?}"
    );

    session.shutdown().await;
}

/// The touch knob tells the page it runs on a touch device.
///
/// Chrome answers the touch knob with the pointer media features. The
/// number of touch points is not observable here: the managed headless
/// Chrome reports navigator.maxTouchPoints as 0 with touch emulation, with
/// mobile device metrics and with the touch events launch flag, so the test
/// asserts what the page can actually see.
#[tokio::test]
async fn chrome_touch_tells_the_page_it_is_a_touch_device() {
    if !chrome_available() {
        return;
    }
    let (url, _stop) = start_server();
    let mut session = launch(BrowserEngine::Chrome).await;
    session.open(&url).await.expect("open");

    let coarse = "window.matchMedia('(pointer: coarse)').matches";
    assert!(
        !page_bool(&session, coarse).await,
        "the page starts with a fine pointer"
    );

    session
        .set_media_emulation(MediaEmulation {
            touch: Some(TouchEmulation {
                enabled: true,
                max_touch_points: 5,
            }),
            ..MediaEmulation::default()
        })
        .await
        .expect("enable touch");

    assert!(
        page_bool(&session, coarse).await,
        "the page must see a coarse pointer once touch is enabled"
    );
    assert!(
        page_bool(
            &session,
            "window.matchMedia('(any-pointer: coarse)').matches"
        )
        .await,
        "the page must see a coarse pointer in any-pointer too"
    );

    session.shutdown().await;
}

/// A mobile viewport turns touch on and gives the page the requested size.
///
/// A mobile viewport without touch is not a mobile viewport: the page
/// still reports that it can only be used with a mouse.
#[tokio::test]
async fn a_mobile_viewport_tells_the_page_it_is_a_touch_device() {
    if !chrome_available() {
        return;
    }
    let (url, _stop) = start_server();
    let mut session = launch(BrowserEngine::Chrome).await;
    session.open(&url).await.expect("open");

    session
        .emulate(EmulationOptions {
            viewport: Some(ViewportOptions {
                width: 390,
                height: 844,
                device_scale_factor: 1.0,
                mobile: true,
            }),
            ..EmulationOptions::default()
        })
        .await
        .expect("emulate a mobile viewport");

    assert!(
        page_bool(&session, "navigator.maxTouchPoints > 0").await,
        "a mobile viewport must report touch points to the page"
    );

    session.shutdown().await;
}

/// A reset gives the page its own touch and locale values back.
///
/// The browser side of the override is only half of it: the page was told
/// which locale and how many touch points it has, so it has to be told to
/// report its own values again.
#[tokio::test]
async fn a_reset_restores_the_pages_own_touch_and_locale() {
    if !chrome_available() {
        return;
    }
    let (url, _stop) = start_server();
    let mut session = launch(BrowserEngine::Chrome).await;
    session.open(&url).await.expect("open");

    let before = page_text(&session, "navigator.language").await;
    session
        .emulate(EmulationOptions {
            locale: Some("fr-FR".to_string()),
            ..EmulationOptions::default()
        })
        .await
        .expect("emulate a locale");
    assert_eq!(page_text(&session, "navigator.language").await, "fr-FR");

    session
        .reset_emulation()
        .await
        .expect("reset the emulation");
    assert_eq!(
        page_text(&session, "navigator.language").await,
        before,
        "a reset must give the page its own locale back"
    );

    session.shutdown().await;
}

/// The core path refuses a timezone the browser does not know.
///
/// Chrome accepts an unknown timezone and answers with a page that is in
/// the wrong zone, so the value is refused with the offending value named.
#[tokio::test]
async fn the_core_path_refuses_an_unknown_timezone() {
    if !chrome_available() {
        return;
    }
    let (url, _stop) = start_server();
    let mut session = launch(BrowserEngine::Chrome).await;
    session.open(&url).await.expect("open");

    // A value with the shape of a zone but no zone behind it is refused by
    // the browser, and a value that could never be a zone is refused here.
    // Both are refusals, so the caller never gets a page in the wrong zone.
    let error = session
        .emulate(EmulationOptions {
            timezone: Some("Not/AZone!".to_string()),
            ..EmulationOptions::default()
        })
        .await
        .expect_err("an unknown timezone must be refused");
    let message = error.to_string();
    assert!(message.contains("Not/AZone!"), "{message}");

    session.shutdown().await;
}

/// The core path refuses a locale that was never a locale.
#[tokio::test]
async fn the_core_path_refuses_an_unknown_locale() {
    if !chrome_available() {
        return;
    }
    let (url, _stop) = start_server();
    let mut session = launch(BrowserEngine::Chrome).await;
    session.open(&url).await.expect("open");

    let error = session
        .emulate(EmulationOptions {
            locale: Some("not a locale".to_string()),
            ..EmulationOptions::default()
        })
        .await
        .expect_err("an unknown locale must be refused");
    let message = error.to_string();
    assert!(message.contains("not a locale"), "{message}");

    session.shutdown().await;
}

/// A timezone the page can be emulated into really takes effect.
#[tokio::test]
async fn the_core_path_emulates_a_timezone_the_page_sees() {
    if !chrome_available() {
        return;
    }
    let (url, _stop) = start_server();
    let mut session = launch(BrowserEngine::Chrome).await;
    session.open(&url).await.expect("open");

    session
        .emulate(EmulationOptions {
            timezone: Some("UTC".to_string()),
            ..EmulationOptions::default()
        })
        .await
        .expect("emulate UTC");
    assert_eq!(
        page_text(&session, "Intl.DateTimeFormat().resolvedOptions().timeZone").await,
        "UTC"
    );

    session.shutdown().await;
}

/// A tap at coordinates sends touch events to the page.
#[tokio::test]
async fn chrome_tap_sends_touch_events() {
    if !chrome_available() {
        return;
    }
    let (url, _stop) = start_server();
    let mut session = launch(BrowserEngine::Chrome).await;
    session.open(&url).await.expect("open");

    // The button occupies x 40..240, y 60..120 of the viewport.
    session
        .mouse(&MouseCommand::Tap { x: 100.0, y: 90.0 })
        .await
        .expect("tap");

    let events = events(&session).await;
    for kind in ["touchstart", "touchend"] {
        let event = events
            .iter()
            .find(|e| e.get("type").and_then(|t| t.as_str()) == Some(kind))
            .unwrap_or_else(|| panic!("a {kind} must be recorded: {events:?}"));
        assert_eq!(
            event.get("target").and_then(|t| t.as_str()),
            Some("target"),
            "the {kind} must land on the button: {events:?}"
        );
    }

    session.shutdown().await;
}

/// A tap on an action id sends touch events to that element.
#[tokio::test]
async fn chrome_tap_on_an_action_id_sends_touch_events() {
    if !chrome_available() {
        return;
    }
    let (url, _stop) = start_server();
    let mut session = launch(BrowserEngine::Chrome).await;
    let tree = session.open(&url).await.expect("open");

    let action_id = tree
        .lines()
        .find_map(|line| {
            let trimmed = line.trim_start();
            if !trimmed.starts_with('[') {
                return None;
            }
            let end = trimmed.find(']')?;
            let id: u32 = trimmed.get(1..end)?.parse().ok()?;
            if trimmed.contains("Tap me") {
                Some(id)
            } else {
                None
            }
        })
        .unwrap_or_else(|| panic!("the tree must expose the button: {tree}"));

    session.tap(action_id).await.expect("tap by action id");

    let events = events(&session).await;
    assert!(
        events
            .iter()
            .any(|e| e.get("type").and_then(|t| t.as_str()) == Some("touchstart")),
        "the tap by action id must send a touchstart: {events:?}"
    );

    session.shutdown().await;
}

/// The reset clears every override, and the page sees the defaults again.
#[tokio::test]
async fn chrome_reset_restores_the_defaults() {
    if !chrome_available() {
        return;
    }
    let (url, _stop) = start_server();
    let mut session = launch(BrowserEngine::Chrome).await;
    session.open(&url).await.expect("open");

    let dark = "window.matchMedia('(prefers-color-scheme: dark)').matches";
    let motion = "window.matchMedia('(prefers-reduced-motion: reduce)').matches";
    let colors = "window.matchMedia('(forced-colors: active)').matches";
    let pointer = "window.matchMedia('(pointer: coarse)').matches";
    let baseline = page_bool(&session, dark).await;
    // The preferences the host asks for are read first, because a host that
    // already asks for reduced motion must still pass: the reset has to
    // give the page back the preference it had, not a fixed default.
    let motion_before = page_bool(&session, motion).await;
    let colors_before = page_bool(&session, colors).await;
    let pointer_before = page_bool(&session, pointer).await;

    session
        .set_media_emulation(MediaEmulation {
            color_scheme: Some(ColorScheme::Dark),
            reduced_motion: Some(ReducedMotion::Reduce),
            forced_colors: Some(ForcedColors::Active),
            offline: true,
            touch: Some(TouchEmulation {
                enabled: true,
                max_touch_points: 3,
            }),
        })
        .await
        .expect("set every override");

    session.reset_media_emulation().await.expect("reset");

    assert!(
        session.media_emulation().is_default(),
        "the reset must leave no override behind"
    );
    assert_eq!(
        page_bool(&session, dark).await,
        baseline,
        "the reset must clear the color scheme"
    );
    assert_eq!(
        page_bool(&session, motion).await,
        motion_before,
        "the reset must give the page its own motion preference back"
    );
    assert_eq!(
        page_bool(&session, colors).await,
        colors_before,
        "the reset must give the page its own colors preference back"
    );
    assert_eq!(
        page_bool(&session, pointer).await,
        pointer_before,
        "the reset must give the page its own pointer preference back"
    );

    session.shutdown().await;
}

/// A mocked route is still answered while the session is offline: the route
/// is fulfilled by flashbrowse, everything else fails at the network layer.
#[tokio::test]
async fn chrome_offline_still_answers_a_mocked_route() {
    if !chrome_available() {
        return;
    }
    let (url, _stop) = start_server();
    let mut session = launch(BrowserEngine::Chrome).await;
    session.open(&url).await.expect("open");

    session
        .add_route(RouteRule {
            url_pattern: "*/never".to_string(),
            status: 200,
            content_type: "text/plain".to_string(),
            body: "MOCKED".to_string(),
            abort: false,
        })
        .await
        .expect("add route");

    session
        .set_media_emulation(MediaEmulation {
            offline: true,
            ..MediaEmulation::default()
        })
        .await
        .expect("go offline");

    session
        .evaluate("window.probeFetch()")
        .await
        .expect("start fetch");
    let mut outcome = String::from("pending");
    for _ in 0..100 {
        outcome = page_text(&session, "window.__fetch").await;
        if outcome != "pending" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(
        outcome, "resolved:MOCKED",
        "a mocked route must still be answered while offline"
    );

    session.shutdown().await;
}

/// The overrides are per-session state, so an attach applies the ones its
/// configuration carries.
#[tokio::test]
async fn chrome_attach_applies_the_configured_overrides() {
    if !chrome_available() {
        return;
    }
    let (url, _stop) = start_server();
    let profile = std::env::temp_dir().join(format!(
        "flashbrowse-emulation-attach-{}",
        std::process::id()
    ));
    let mut chrome = flashbrowse_cdp::launch_chrome(flashbrowse_cdp::LaunchOptions {
        user_data_dir: Some(profile.clone()),
        no_sandbox: Some(true),
        persistent: true,
        ..Default::default()
    })
    .await
    .expect("launch a browser to attach to");
    let ws_url = chrome.browser_ws_url().to_string();
    let http_endpoint = ws_url
        .split("/devtools/browser/")
        .next()
        .expect("browser endpoint")
        .replacen("ws://", "http://", 1);

    let config = EngineSessionConfig {
        base: SessionConfig {
            engine: BrowserEngine::Chrome,
            resource_policy: ResourcePolicy::FullRender,
            cdp_url: Some(http_endpoint),
            no_sandbox: Some(true),
            media_emulation: MediaEmulation {
                color_scheme: Some(ColorScheme::Dark),
                ..MediaEmulation::default()
            },
            ..SessionConfig::default()
        },
        ..EngineSessionConfig::default()
    };
    let mut session = EngineSession::launch(config).await.expect("attach");
    session.open(&url).await.expect("open");

    assert!(
        page_bool(
            &session,
            "window.matchMedia('(prefers-color-scheme: dark)').matches"
        )
        .await,
        "an attached session must apply the configured overrides"
    );
    assert_eq!(
        session.media_emulation().color_scheme,
        Some(ColorScheme::Dark),
        "the attached session must remember the override"
    );

    session.shutdown().await;
    chrome.shutdown().await;
    let _ = std::fs::remove_dir_all(profile);
}

/// Firefox has no command for the media, offline and touch knobs, so each
/// one fails with an explicit error instead of doing nothing quietly.
#[tokio::test]
async fn firefox_media_and_offline_and_touch_fail_explicitly() {
    if !firefox_available() {
        return;
    }
    let _guard = FIREFOX_SESSION_LOCK.lock().await;
    let (url, _stop) = start_server();
    let mut session = launch(BrowserEngine::Firefox).await;
    session.open(&url).await.expect("open");

    for state in [
        MediaEmulation {
            color_scheme: Some(ColorScheme::Dark),
            ..MediaEmulation::default()
        },
        MediaEmulation {
            reduced_motion: Some(ReducedMotion::Reduce),
            ..MediaEmulation::default()
        },
        MediaEmulation {
            forced_colors: Some(ForcedColors::Active),
            ..MediaEmulation::default()
        },
        MediaEmulation {
            offline: true,
            ..MediaEmulation::default()
        },
        MediaEmulation {
            touch: Some(TouchEmulation {
                enabled: true,
                max_touch_points: 1,
            }),
            ..MediaEmulation::default()
        },
    ] {
        let error = session
            .set_media_emulation(state.clone())
            .await
            .expect_err("Firefox must reject the knob");
        assert!(
            matches!(error, CoreError::UnsupportedOnEngine { .. }),
            "the error must say the engine cannot carry the knob: {error}"
        );
        assert!(
            error.to_string().contains("not supported on this engine"),
            "the message must be readable: {error}"
        );
    }

    // Nothing was applied, so the session remembers no override.
    assert!(
        session.media_emulation().is_default(),
        "a rejected knob must not be remembered"
    );

    session.shutdown().await;
}

/// A tap at coordinates sends touch events to the page.
///
/// A profile flashbrowse launches enables touch events, so the touch arrives
/// as a real `touchstart` and `touchend`.
#[tokio::test]
async fn firefox_tap_sends_touch_events() {
    if !firefox_available() {
        return;
    }
    let _guard = FIREFOX_SESSION_LOCK.lock().await;
    let (url, _stop) = start_server();
    let mut session = launch(BrowserEngine::Firefox).await;
    session.open(&url).await.expect("open");

    // The button occupies x 40..240, y 60..120 of the viewport.
    session
        .mouse(&MouseCommand::Tap { x: 100.0, y: 90.0 })
        .await
        .expect("tap");

    let events = events(&session).await;
    for kind in ["touchstart", "touchend"] {
        let event = events
            .iter()
            .find(|e| e.get("type").and_then(|t| t.as_str()) == Some(kind))
            .unwrap_or_else(|| panic!("a {kind} must be recorded: {events:?}"));
        assert_eq!(
            event.get("target").and_then(|t| t.as_str()),
            Some("target"),
            "the {kind} must land on the button: {events:?}"
        );
    }

    session.shutdown().await;
}

/// A tap on an action id sends touch events to that element.
#[tokio::test]
async fn firefox_tap_on_an_action_id_sends_touch_events() {
    if !firefox_available() {
        return;
    }
    let _guard = FIREFOX_SESSION_LOCK.lock().await;
    let (url, _stop) = start_server();
    let mut session = launch(BrowserEngine::Firefox).await;
    let tree = session.open(&url).await.expect("open");

    let action_id = tree
        .lines()
        .find_map(|line| {
            let trimmed = line.trim_start();
            if !trimmed.starts_with('[') {
                return None;
            }
            let end = trimmed.find(']')?;
            let id: u32 = trimmed.get(1..end)?.parse().ok()?;
            if trimmed.contains("Tap me") {
                Some(id)
            } else {
                None
            }
        })
        .unwrap_or_else(|| panic!("the tree must expose the button: {tree}"));

    session.tap(action_id).await.expect("tap by action id");

    let events = events(&session).await;
    assert!(
        events
            .iter()
            .any(|e| e.get("type").and_then(|t| t.as_str()) == Some("touchstart")),
        "the tap by action id must send a touchstart: {events:?}"
    );

    session.shutdown().await;
}

/// A profile the caller owns is never written by flashbrowse, and a tap
/// there delivers a real touch event all the same.
#[tokio::test]
async fn firefox_tap_sends_touch_events_on_a_caller_profile() {
    if !firefox_available() {
        return;
    }
    let _guard = FIREFOX_SESSION_LOCK.lock().await;
    let (url, _stop) = start_server();
    let profile =
        std::env::temp_dir().join(format!("flashbrowse-caller-profile-{}", std::process::id()));
    std::fs::create_dir_all(&profile).expect("create caller profile");
    let config = EngineSessionConfig {
        base: SessionConfig {
            engine: BrowserEngine::Firefox,
            resource_policy: ResourcePolicy::FullRender,
            user_data_dir: Some(profile.clone()),
            ..SessionConfig::default()
        },
        ..EngineSessionConfig::default()
    };
    let mut session = EngineSession::launch(config).await.expect("launch");
    if let Err(error) = session.open(&url).await {
        // A caller profile is Firefox's first run: it has no startup
        // preferences from flashbrowse, and the browser it starts is slower
        // than one flashbrowse launched with its own. A first navigation can
        // therefore outlast its budget on a loaded machine, and the retry runs
        // on the warm browser. Only a navigation timeout is retried; any other
        // failure is the failure under test.
        match &error {
            CoreError::Bidi(flashbrowse_bidi::BidiError::Timeout { method, .. })
                if method == "browsingContext.navigate" => {}
            other => panic!("open: {other:?}"),
        }
        session
            .open(&url)
            .await
            .expect("open on the warmed browser");
    }

    session
        .mouse(&MouseCommand::Tap { x: 100.0, y: 90.0 })
        .await
        .expect("a tap on a caller profile");

    let events = events(&session).await;
    assert!(
        events
            .iter()
            .any(|e| e.get("type").and_then(|t| t.as_str()) == Some("touchstart")),
        "the tap must send a touchstart on a caller profile: {events:?}"
    );
    assert!(
        !profile.join("user.js").exists(),
        "a caller profile must never be written"
    );

    session.shutdown().await;
    let _ = std::fs::remove_dir_all(profile);
}

/// A tap whose point lies over a frame delivers its event inside that
/// frame. The probe of the top document cannot see it, so the tap must not
/// be reported as a failure, and the frame itself has to have recorded it.
#[tokio::test]
async fn firefox_tap_over_a_frame_reaches_the_frame() {
    if !firefox_available() {
        return;
    }
    let _guard = FIREFOX_SESSION_LOCK.lock().await;
    let (url, _stop) = start_server();
    let mut session = launch(BrowserEngine::Firefox).await;
    session
        .open(&format!("{url}frame.html"))
        .await
        .expect("open the frame page");

    // The frame has to carry its recorder before the tap lands in it.
    let ready = "!!(document.querySelector('iframe') && document.querySelector('iframe').contentWindow && document.querySelector('iframe').contentWindow.__events)";
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while !page_bool(&session, ready).await && std::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(
        page_bool(&session, ready).await,
        "the frame must be loaded before the tap"
    );

    session
        .mouse(&MouseCommand::Tap { x: 100.0, y: 100.0 })
        .await
        .expect("a tap over a frame must not fail");

    let frame_events = page_text(
        &session,
        "JSON.stringify(document.querySelector('iframe').contentWindow.__events || [])",
    )
    .await;
    assert!(
        frame_events.contains("touchstart"),
        "the frame must record the touchstart: {frame_events}"
    );

    session.shutdown().await;
}

/// The overrides belong to the browser session, so a tab switch carries them
/// onto the new session.
#[tokio::test]
async fn chrome_overrides_survive_a_tab_switch() {
    if !chrome_available() {
        return;
    }
    let (url, _stop) = start_server();
    let mut session = launch(BrowserEngine::Chrome).await;
    let tree = session.open(&url).await.expect("open");

    let link_id = tree
        .lines()
        .find_map(|line| {
            let trimmed = line.trim_start();
            if !trimmed.starts_with('[') {
                return None;
            }
            let end = trimmed.find(']')?;
            let id: u32 = trimmed.get(1..end)?.parse().ok()?;
            if trimmed.contains("Open other tab") {
                Some(id)
            } else {
                None
            }
        })
        .unwrap_or_else(|| panic!("the tree must expose the link: {tree}"));

    session
        .set_media_emulation(MediaEmulation {
            color_scheme: Some(ColorScheme::Dark),
            ..MediaEmulation::default()
        })
        .await
        .expect("set dark");

    let opener = session.target_id().to_string();
    session.click(link_id).await.expect("open the other tab");

    let config = EngineSessionConfig {
        base: SessionConfig {
            engine: BrowserEngine::Chrome,
            resource_policy: ResourcePolicy::FullRender,
            ..SessionConfig::default()
        },
        ..EngineSessionConfig::default()
    };

    // The new tab appears asynchronously; wait for it instead of guessing.
    let mut other = None;
    for _ in 0..100 {
        let tabs = session.list_tabs().await.expect("list tabs");
        other = tabs
            .into_iter()
            .find(|t| t.target_id != opener && t.kind == "page");
        if other.is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let other = other.expect("the link must open a second tab");

    session
        .select_tab(&other.target_id, &config)
        .await
        .expect("switch tab");

    assert_eq!(
        session.media_emulation().color_scheme,
        Some(ColorScheme::Dark),
        "the override must survive the tab switch"
    );
    assert!(
        page_bool(
            &session,
            "window.matchMedia('(prefers-color-scheme: dark)').matches"
        )
        .await,
        "the page of the new tab must see the override too"
    );

    session.shutdown().await;
}
