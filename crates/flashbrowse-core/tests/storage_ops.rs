//! Cookie and web storage operations on Chrome (CDP) and Firefox (BiDi).
//!
//! The promise is that the five cookie operations and the five storage
//! operations work on both engines, and that a web storage operation acts
//! on the origin of the current document.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use flashbrowse_core::{
    BrowserEngine, CookieSpec, EngineSession, EngineSessionConfig, ResourcePolicy, SessionConfig,
    StorageArea,
};

const PAGE: &str = r##"<!doctype html>
<html><body style="margin:0">
<p id="note">hello</p>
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

/// The cookies of a session follow the five operations.
async fn cookies_work(engine: BrowserEngine) {
    let (url, _stop) = start_server();
    let mut session = launch(engine).await;
    session.open(&url).await.expect("open");

    // Nothing is set yet.
    let cookies = session.cookies().await.expect("a cookie list");
    assert!(
        cookies.iter().all(|cookie| cookie.name != "fb_test"),
        "the fixture must not carry the cookie: {cookies:?}"
    );

    // Set one, then read it.
    session
        .set_cookie(&CookieSpec {
            name: "fb_test".to_string(),
            value: "one".to_string(),
            ..CookieSpec::default()
        })
        .await
        .expect("a cookie set");
    let cookie = session
        .cookie("fb_test")
        .await
        .expect("a cookie read")
        .expect("the cookie to exist");
    assert_eq!(cookie.value, "one");

    // Overwrite it.
    session
        .set_cookie(&CookieSpec {
            name: "fb_test".to_string(),
            value: "two".to_string(),
            ..CookieSpec::default()
        })
        .await
        .expect("a cookie set");
    let cookie = session
        .cookie("fb_test")
        .await
        .expect("a cookie read")
        .expect("the cookie to exist");
    assert_eq!(cookie.value, "two");

    // Delete it.
    session.delete_cookie("fb_test").await.expect("a delete");
    let cookie = session.cookie("fb_test").await.expect("a cookie read");
    assert!(cookie.is_none(), "the cookie must be gone: {cookie:?}");

    // Clear removes everything the session set.
    session
        .set_cookie(&CookieSpec {
            name: "fb_clear".to_string(),
            value: "x".to_string(),
            ..CookieSpec::default()
        })
        .await
        .expect("a cookie set");
    session.clear_cookies().await.expect("a clear");
    let cookies = session.cookies().await.expect("a cookie list");
    assert!(
        cookies.iter().all(|cookie| cookie.name != "fb_clear"),
        "the cookie must be gone: {cookies:?}"
    );

    session.shutdown().await;
}

/// The web storage of the current origin follows the five operations.
async fn web_storage_works(engine: BrowserEngine) {
    let (url, _stop) = start_server();
    let mut session = launch(engine).await;
    session.open(&url).await.expect("open");

    // localStorage round trip.
    session
        .web_storage_set(StorageArea::Local, "fb_key", "fb_value")
        .await
        .expect("a storage set");
    let value = session
        .web_storage_get(StorageArea::Local, "fb_key")
        .await
        .expect("a storage read");
    assert_eq!(value.as_deref(), Some("fb_value"));
    let entries = session
        .web_storage(StorageArea::Local)
        .await
        .expect("a storage list");
    assert!(
        entries
            .iter()
            .any(|(key, value)| key == "fb_key" && value == "fb_value"),
        "the entry must be listed: {entries:?}"
    );

    // sessionStorage is a different area.
    session
        .web_storage_set(StorageArea::Session, "fb_key", "other")
        .await
        .expect("a storage set");
    let local = session
        .web_storage_get(StorageArea::Local, "fb_key")
        .await
        .expect("a storage read");
    assert_eq!(local.as_deref(), Some("fb_value"));
    let session_value = session
        .web_storage_get(StorageArea::Session, "fb_key")
        .await
        .expect("a storage read");
    assert_eq!(session_value.as_deref(), Some("other"));

    // Delete one entry, then clear the area.
    session
        .web_storage_delete(StorageArea::Local, "fb_key")
        .await
        .expect("a storage delete");
    let value = session
        .web_storage_get(StorageArea::Local, "fb_key")
        .await
        .expect("a storage read");
    assert!(value.is_none(), "the entry must be gone: {value:?}");

    session
        .web_storage_set(StorageArea::Local, "fb_other", "x")
        .await
        .expect("a storage set");
    session
        .web_storage_clear(StorageArea::Local)
        .await
        .expect("a storage clear");
    let entries = session
        .web_storage(StorageArea::Local)
        .await
        .expect("a storage list");
    assert!(entries.is_empty(), "the area must be empty: {entries:?}");

    session.shutdown().await;
}

#[tokio::test]
async fn chrome_cookies_work() {
    if !chrome_available() {
        return;
    }
    cookies_work(BrowserEngine::Chrome).await;
}

#[tokio::test]
async fn firefox_cookies_work() {
    if !firefox_available() {
        return;
    }
    let _guard = FIREFOX_SESSION_LOCK.lock().await;
    cookies_work(BrowserEngine::Firefox).await;
}

#[tokio::test]
async fn chrome_web_storage_works() {
    if !chrome_available() {
        return;
    }
    web_storage_works(BrowserEngine::Chrome).await;
}

#[tokio::test]
async fn firefox_web_storage_works() {
    if !firefox_available() {
        return;
    }
    let _guard = FIREFOX_SESSION_LOCK.lock().await;
    web_storage_works(BrowserEngine::Firefox).await;
}
