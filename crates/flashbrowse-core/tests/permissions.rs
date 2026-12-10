//! A permission grant adds to the set instead of replacing it.
//!
//! The browser replaces the whole set of an origin on every grant, so a
//! caller that granted one permission silently turned every other permission
//! of that origin into a denial. An empty list adds nothing, and a reset
//! takes every grant away on both engines.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use flashbrowse_core::{
    BrowserEngine, EngineSession, EngineSessionConfig, ResourcePolicy, SessionConfig,
};

const PAGE: &str = "<!doctype html><html><body><p>permissions</p></body></html>";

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

/// The state the page reports for a permission.
async fn state(session: &EngineSession, name: &str) -> String {
    let expression = format!(
        "navigator.permissions.query({{name: {name:?}}}).then(function (result) {{ return result.state; }})"
    );
    let value = session
        .evaluate_awaiting_promise(&expression)
        .await
        .expect("query the permission");
    value.as_str().unwrap_or_default().to_string()
}

/// A second grant keeps the first, an empty list changes nothing, and a reset
/// takes every grant away.
///
/// The two permissions are ones no operating system gates. Geolocation and
/// notifications are answered from the OS on macOS, where a grant cannot be
/// observed at all: the first grant read back as granted and the second read
/// back as denied, which says nothing about the set this session grants. The
/// invariant is therefore measured with permissions the browser decides on its
/// own.
#[tokio::test]
async fn chrome_a_grant_adds_to_the_set_and_a_reset_clears_it() {
    if !chrome_available() {
        return;
    }
    let (url, _stop) = start_server();
    let origin = url.trim_end_matches('/').to_string();
    let mut session = launch(BrowserEngine::Chrome).await;
    session.open(&url).await.expect("open");

    session
        .grant_permissions(Some(&origin), &["midi".to_string()])
        .await
        .expect("grant midi");
    let first = state(&session, "midi").await;
    if first != "granted" {
        flashbrowse_cdp::test_support::skip_environmental(
            "the browser in use does not grant this permission, so the invariant cannot be observed",
        );
        session.shutdown().await;
        return;
    }

    session
        .grant_permissions(Some(&origin), &["durableStorage".to_string()])
        .await
        .expect("grant durable storage");
    assert_eq!(
        state(&session, "midi").await,
        "granted",
        "the first grant must survive the second"
    );
    assert_eq!(state(&session, "persistent-storage").await, "granted");

    session
        .grant_permissions(Some(&origin), &[])
        .await
        .expect("an empty list");
    assert_eq!(
        state(&session, "midi").await,
        "granted",
        "an empty list must deny nothing"
    );
    assert_eq!(state(&session, "persistent-storage").await, "granted");

    session.reset_emulation().await.expect("reset");
    // The browser words an undecided permission its own way (`prompt` for
    // one and `default` for another), so what is asserted is that the grant
    // is gone.
    for name in ["midi", "persistent-storage"] {
        let after = state(&session, name).await;
        assert_ne!(
            after, "granted",
            "a reset takes every grant away, and {name} is still {after}"
        );
    }

    session.shutdown().await;
}

/// A grant must not turn the permissions the caller never named into
/// denials.
///
/// `Browser.grantPermissions` replaces the whole set of an origin, so the
/// first grant denied everything else. The state of a permission the caller
/// never named is read before the grant and has to be the same after it.
#[tokio::test]
async fn chrome_a_grant_leaves_the_other_permissions_undecided() {
    if !chrome_available() {
        return;
    }
    let (url, _stop) = start_server();
    let origin = url.trim_end_matches('/').to_string();
    let mut session = launch(BrowserEngine::Chrome).await;
    session.open(&url).await.expect("open");

    let untouched = "persistent-storage";
    let before = state(&session, untouched).await;

    session
        .grant_permissions(Some(&origin), &["midi".to_string()])
        .await
        .expect("grant midi");
    if state(&session, "midi").await != "granted" {
        flashbrowse_cdp::test_support::skip_environmental(
            "the browser in use does not grant this permission, so the invariant cannot be observed",
        );
        session.shutdown().await;
        return;
    }

    let now = state(&session, untouched).await;
    assert_eq!(
        now, before,
        "a permission the caller never named must keep the state the browser gave it, and {untouched} went from {before} to {now}"
    );
    assert_ne!(now, "denied", "a grant must not deny {untouched}");

    session.shutdown().await;
}

/// A permission Chrome cannot set on its own is refused, and nothing is
/// granted behind the caller's back.
#[tokio::test]
async fn chrome_a_permission_without_a_descriptor_is_refused() {
    if !chrome_available() {
        return;
    }
    let (url, _stop) = start_server();
    let origin = url.trim_end_matches('/').to_string();
    let mut session = launch(BrowserEngine::Chrome).await;
    session.open(&url).await.expect("open");

    let before = state(&session, "persistent-storage").await;
    let error = session
        .grant_permissions(Some(&origin), &["accessibilityEvents".to_string()])
        .await
        .expect_err("a permission Chrome cannot set on its own");
    let message = error.to_string();
    assert!(
        message.contains("accessibilityEvents")
            && message.contains("denying every other permission"),
        "the message must name the permission and the reason: {message}"
    );
    assert_eq!(
        state(&session, "persistent-storage").await,
        before,
        "a refused grant must change nothing"
    );

    session.shutdown().await;
}

/// The same on Firefox, where a grant is one permission at a time.
#[tokio::test]
async fn firefox_a_grant_leaves_the_other_permissions_undecided() {
    if !firefox_available() {
        return;
    }
    let _guard = FIREFOX_SESSION_LOCK.lock().await;
    let (url, _stop) = start_server();
    let origin = url.trim_end_matches('/').to_string();
    let mut session = launch(BrowserEngine::Firefox).await;
    session.open(&url).await.expect("open");

    let untouched = "persistent-storage";
    let before = state(&session, untouched).await;

    session
        .grant_permissions(Some(&origin), &["geolocation".to_string()])
        .await
        .expect("grant geolocation");

    let now = state(&session, untouched).await;
    assert_eq!(
        now, before,
        "a permission the caller never named must keep the state the browser gave it, and {untouched} went from {before} to {now}"
    );
    assert_ne!(now, "denied", "a grant must not deny {untouched}");

    session.shutdown().await;
}

/// Firefox has no command that clears every grant, so the session has to name
/// the permissions it granted and put each of them back.
#[tokio::test]
async fn firefox_a_reset_clears_the_grants_of_the_session() {
    if !firefox_available() {
        return;
    }
    let _guard = FIREFOX_SESSION_LOCK.lock().await;
    let (url, _stop) = start_server();
    let origin = url.trim_end_matches('/').to_string();
    let mut session = launch(BrowserEngine::Firefox).await;
    session.open(&url).await.expect("open");

    session
        .grant_permissions(Some(&origin), &["geolocation".to_string()])
        .await
        .expect("grant geolocation");
    assert_eq!(state(&session, "geolocation").await, "granted");

    session.reset_emulation().await.expect("reset");
    let after = state(&session, "geolocation").await;
    assert_ne!(
        after, "granted",
        "a reset takes every grant away on Firefox too, and it is still {after}"
    );

    session.shutdown().await;
}
