//! Stable targeting on Chrome (CDP) and Firefox (BiDi).
//!
//! The promise of the feature is that a target is never ambiguous and a
//! locator is never a guess: two elements with the same name are an error,
//! and a locator is only reported as unique when the page confirmed it.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use flashbrowse_core::{
    BrowserEngine, CoreError, EngineSession, EngineSessionConfig, ResourcePolicy, SearchOptions,
    SessionConfig, Target,
};

const PAGE: &str = r##"<!doctype html>
<html><body style="margin:0">
<button id="unique" style="position:absolute;left:10px;top:10px;width:120px;height:40px">Sign in</button>
<button class="dup" style="position:absolute;left:10px;top:60px;width:120px;height:40px">Save</button>
<button class="dup" style="position:absolute;left:10px;top:110px;width:120px;height:40px">Save</button>
<input id="field" type="text" value="hello" style="position:absolute;left:10px;top:160px">
<div id="host" style="position:absolute;left:10px;top:200px"></div>
<script>
  const root = document.getElementById("host").attachShadow({ mode: "open" });
  root.innerHTML = '<button class="shadow-btn">Ghost</button><button class="shadow-btn">Ghost</button>';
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

/// The action id of the node with this name.
fn action_id_of(session: &EngineSession, name: &str) -> Option<u32> {
    session
        .last_nodes()
        .iter()
        .find(|node| node.name == name)
        .and_then(|node| node.action_id)
}

async fn targeting_works(engine: BrowserEngine) {
    let (url, _stop) = start_server();
    let mut session = launch(engine).await;
    session.open(&url).await.expect("open");

    // A selector with one match resolves to that element.
    let resolved = session
        .resolve_target(&Target::Selector("#unique".to_string()))
        .await
        .expect("a unique selector");
    assert_eq!(resolved.role, "button");
    assert_eq!(resolved.name, "Sign in");

    // A selector with no match is not found.
    let error = session
        .resolve_target(&Target::Selector("#nothing".to_string()))
        .await
        .expect_err("a selector that matches nothing");
    assert!(
        matches!(error, CoreError::TargetNotFound { .. }),
        "unexpected error: {error}"
    );

    // A selector with two matches is ambiguous, even though only one of
    // them is actionable.
    let error = session
        .resolve_target(&Target::Selector(".dup".to_string()))
        .await
        .expect_err("a selector that matches twice");
    assert!(
        matches!(error, CoreError::AmbiguousTarget { .. }),
        "unexpected error: {error}"
    );

    // An invalid selector is an error, not an empty result.
    let error = session
        .resolve_target(&Target::Selector("[".to_string()))
        .await
        .expect_err("an invalid selector");
    assert!(
        matches!(error, CoreError::InvalidSelector { .. }),
        "unexpected error: {error}"
    );

    // A role and a name resolve when they are unique.
    let resolved = session
        .resolve_target(&Target::RoleName {
            role: "button".to_string(),
            name: "Sign in".to_string(),
            exact: true,
        })
        .await
        .expect("a role and a name");
    assert_eq!(resolved.name, "Sign in");

    // Two elements with the same name are ambiguous.
    let error = session
        .resolve_target(&Target::RoleName {
            role: "button".to_string(),
            name: "Save".to_string(),
            exact: true,
        })
        .await
        .expect_err("two buttons with the same name");
    assert!(
        matches!(error, CoreError::AmbiguousTarget { .. }),
        "unexpected error: {error}"
    );

    // A fuzzy name matches a substring.
    let resolved = session
        .resolve_target(&Target::RoleName {
            role: "button".to_string(),
            name: "sign".to_string(),
            exact: false,
        })
        .await
        .expect("a fuzzy role and name");
    assert_eq!(resolved.name, "Sign in");

    // A name that is not on the page is not found.
    let error = session
        .resolve_target(&Target::RoleName {
            role: "button".to_string(),
            name: "Nope".to_string(),
            exact: true,
        })
        .await
        .expect_err("a name that is not on the page");
    assert!(
        matches!(error, CoreError::TargetNotFound { .. }),
        "unexpected error: {error}"
    );

    // A stale action id is an error, not a silent no-op.
    let error = session
        .resolve_target(&Target::ActionId(9999))
        .await
        .expect_err("a stale action id");
    assert!(
        matches!(error, CoreError::ActionNotFound(9999)),
        "unexpected error: {error}"
    );

    session.shutdown().await;
}

/// The locator of an element has to be verified against the page.
async fn locators_are_verified(engine: BrowserEngine) {
    let (url, _stop) = start_server();
    let mut session = launch(engine).await;
    session.open(&url).await.expect("open");

    let action_id = action_id_of(&session, "Sign in").expect("the sign in button");
    let locator = session.locator_for(action_id).await.expect("a locator");
    assert!(locator.unique, "an id locator is unique: {locator:?}");
    assert_eq!(locator.match_count, 1);
    assert_eq!(locator.locator, "#unique");

    // Two buttons with the same name inside a shadow root have no locator
    // that identifies one of them, so the locator is not presented as
    // unique.
    if let Some(shadow_id) = action_id_of(&session, "Ghost") {
        let locator = session.locator_for(shadow_id).await.expect("a locator");
        assert!(
            !locator.unique,
            "an unverified locator must not be presented as unique: {locator:?}"
        );
    }

    session.shutdown().await;
}

/// The tree search reports the total, not just what it returned.
async fn the_tree_can_be_searched(engine: BrowserEngine) {
    let (url, _stop) = start_server();
    let mut session = launch(engine).await;
    session.open(&url).await.expect("open");

    let results = session
        .find_in_tree(&SearchOptions {
            query: "Save".to_string(),
            limit: 1,
            ..SearchOptions::default()
        })
        .expect("a search");
    assert_eq!(results.total_matches, 2);
    assert_eq!(results.hits.len(), 1);
    assert!(results.truncated);

    // An invalid pattern is an error.
    let error = session
        .find_in_tree(&SearchOptions {
            query: "(".to_string(),
            regex: true,
            ..SearchOptions::default()
        })
        .expect_err("an invalid pattern");
    assert!(
        matches!(error, CoreError::InvalidPattern { .. }),
        "unexpected error: {error}"
    );

    session.shutdown().await;
}

#[tokio::test]
async fn chrome_targeting_works() {
    if !chrome_available() {
        return;
    }
    targeting_works(BrowserEngine::Chrome).await;
}

#[tokio::test]
async fn firefox_targeting_works() {
    if !firefox_available() {
        return;
    }
    let _guard = FIREFOX_SESSION_LOCK.lock().await;
    targeting_works(BrowserEngine::Firefox).await;
}

#[tokio::test]
async fn chrome_locators_are_verified() {
    if !chrome_available() {
        return;
    }
    locators_are_verified(BrowserEngine::Chrome).await;
}

#[tokio::test]
async fn firefox_locators_are_verified() {
    if !firefox_available() {
        return;
    }
    let _guard = FIREFOX_SESSION_LOCK.lock().await;
    locators_are_verified(BrowserEngine::Firefox).await;
}

#[tokio::test]
async fn chrome_the_tree_can_be_searched() {
    if !chrome_available() {
        return;
    }
    the_tree_can_be_searched(BrowserEngine::Chrome).await;
}

#[tokio::test]
async fn firefox_the_tree_can_be_searched() {
    if !firefox_available() {
        return;
    }
    let _guard = FIREFOX_SESSION_LOCK.lock().await;
    the_tree_can_be_searched(BrowserEngine::Firefox).await;
}
