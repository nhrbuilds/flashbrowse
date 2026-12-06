//! Read-only verification on Chrome (CDP) and Firefox (BiDi).
//!
//! The promise of the tool is that it never changes the page: no focus, no
//! typing, no scrolling. A wrong or ambiguous target is an error, never a
//! silent "no".

use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use flashbrowse_core::{
    BrowserEngine, CoreError, EngineSession, EngineSessionConfig, ResourcePolicy, SessionConfig,
    Target, ValueExpect, VerifyCheck, VerifyKind,
};

const PAGE: &str = r##"<!doctype html>
<html><body style="margin:0">
<button id="one" style="position:absolute;left:10px;top:10px;width:120px;height:40px">Sign in</button>
<button class="dup" style="position:absolute;left:10px;top:60px;width:120px;height:40px">Save</button>
<button class="dup" style="position:absolute;left:10px;top:110px;width:120px;height:40px">Save</button>
<input id="field" type="text" value="hello world" style="position:absolute;left:10px;top:160px">
<select id="choice" style="position:absolute;left:10px;top:200px">
  <option value="a">Alpha</option>
  <option value="b" selected>Beta</option>
</select>
<div id="hidden" style="display:none">SECRET TEXT</div>
<details style="position:absolute;left:10px;top:240px">
  <summary>More</summary>
  <p>COLLAPSED TEXT</p>
</details>
<p>VISIBLE TEXT</p>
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

/// The state of the page that a verification call must not change.
const STATE_JS: &str = "JSON.stringify({html: document.body.innerHTML, scroll: window.scrollY, active: document.activeElement && document.activeElement.tagName})";

async fn page_state(session: &EngineSession) -> String {
    let value = session.evaluate(STATE_JS).await.expect("a page state");
    value.as_str().unwrap_or_default().to_string()
}

/// The verdicts of a verification call.
async fn verification_works(engine: BrowserEngine) {
    let (url, _stop) = start_server();
    let mut session = launch(engine).await;
    session.open(&url).await.expect("open");

    // A visible element passes.
    let report = session
        .verify(&[VerifyCheck::visible(Target::Selector("#one".to_string()))])
        .await
        .expect("a verification");
    assert!(report.all_ok, "{report:?}");
    assert_eq!(report.checks.len(), 1);
    assert_eq!(report.checks[0].kind, VerifyKind::Visible);
    assert!(report.checks[0].ok);
    assert_eq!(report.checks[0].in_viewport, Some(true));

    // A hidden element fails, and the answer says why.
    let report = session
        .verify(&[VerifyCheck::visible(Target::Selector(
            "#hidden".to_string(),
        ))])
        .await
        .expect("a verification");
    assert!(!report.all_ok, "{report:?}");
    assert!(!report.checks[0].ok);

    // A selector that matches nothing is a failed check, not an error.
    let report = session
        .verify(&[VerifyCheck::visible(Target::Selector(
            "#nothing".to_string(),
        ))])
        .await
        .expect("a verification");
    assert!(!report.all_ok, "{report:?}");

    // Visible text is found, hidden text is not.
    let report = session
        .verify(&[VerifyCheck::text_visible("VISIBLE TEXT", false)])
        .await
        .expect("a verification");
    assert!(report.all_ok, "{report:?}");
    assert_eq!(report.checks[0].match_count, Some(1));

    let report = session
        .verify(&[VerifyCheck::text_visible("SECRET TEXT", false)])
        .await
        .expect("a verification");
    assert!(!report.all_ok, "hidden text must not count: {report:?}");

    let report = session
        .verify(&[VerifyCheck::text_visible("COLLAPSED TEXT", false)])
        .await
        .expect("a verification");
    assert!(!report.all_ok, "collapsed text must not count: {report:?}");

    // A value check reads the live value.
    let report = session
        .verify(&[VerifyCheck::value(
            Target::Selector("#field".to_string()),
            ValueExpect::Equals("hello world".to_string()),
        )])
        .await
        .expect("a verification");
    assert!(report.all_ok, "{report:?}");
    assert_eq!(
        report.checks[0].value.as_deref(),
        Some("hello world"),
        "the value must be reported"
    );

    let report = session
        .verify(&[VerifyCheck::value(
            Target::Selector("#field".to_string()),
            ValueExpect::Contains("world".to_string()),
        )])
        .await
        .expect("a verification");
    assert!(report.all_ok, "{report:?}");

    let report = session
        .verify(&[VerifyCheck::value(
            Target::Selector("#field".to_string()),
            ValueExpect::NonEmpty,
        )])
        .await
        .expect("a verification");
    assert!(report.all_ok, "{report:?}");

    // A value that does not match fails.
    let report = session
        .verify(&[VerifyCheck::value(
            Target::Selector("#field".to_string()),
            ValueExpect::Equals("goodbye".to_string()),
        )])
        .await
        .expect("a verification");
    assert!(!report.all_ok, "{report:?}");

    // A select reads the selected option.
    let report = session
        .verify(&[VerifyCheck::value(
            Target::Selector("#choice".to_string()),
            ValueExpect::Equals("b".to_string()),
        )])
        .await
        .expect("a verification");
    assert!(report.all_ok, "{report:?}");

    // An ambiguous selector is an error, not a false.
    let error = session
        .verify(&[VerifyCheck::visible(Target::Selector(".dup".to_string()))])
        .await
        .expect_err("an ambiguous selector");
    assert!(
        matches!(error, CoreError::AmbiguousTarget { .. }),
        "unexpected error: {error}"
    );

    // Two buttons with the same name are ambiguous too.
    let error = session
        .verify(&[VerifyCheck::visible(Target::RoleName {
            role: "button".to_string(),
            name: "Save".to_string(),
            exact: true,
        })])
        .await
        .expect_err("two buttons with the same name");
    assert!(
        matches!(error, CoreError::AmbiguousTarget { .. }),
        "unexpected error: {error}"
    );

    // A role and a name that are unique resolve.
    let report = session
        .verify(&[VerifyCheck::visible(Target::RoleName {
            role: "button".to_string(),
            name: "Sign in".to_string(),
            exact: true,
        })])
        .await
        .expect("a verification");
    assert!(report.all_ok, "{report:?}");

    // An invalid pattern is an error.
    let error = session
        .verify(&[VerifyCheck::text_visible("(", true)])
        .await
        .expect_err("an invalid pattern");
    assert!(
        matches!(error, CoreError::InvalidPattern { .. }),
        "unexpected error: {error}"
    );

    // The call never changes the page.
    let before = page_state(&session).await;
    let _ = session
        .verify(&[
            VerifyCheck::visible(Target::Selector("#one".to_string())),
            VerifyCheck::value(
                Target::Selector("#field".to_string()),
                ValueExpect::NonEmpty,
            ),
        ])
        .await
        .expect("a verification");
    let after = page_state(&session).await;
    assert_eq!(before, after, "a verification must not change the page");

    session.shutdown().await;
}

#[tokio::test]
async fn chrome_verification_works() {
    if !chrome_available() {
        return;
    }
    verification_works(BrowserEngine::Chrome).await;
}

#[tokio::test]
async fn firefox_verification_works() {
    if !firefox_available() {
        return;
    }
    let _guard = FIREFOX_SESSION_LOCK.lock().await;
    verification_works(BrowserEngine::Firefox).await;
}
