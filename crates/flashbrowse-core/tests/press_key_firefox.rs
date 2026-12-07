//! `press_key` sends punctuation and function keys on Firefox too.
//!
//! Before the fix every symbol and every function key was refused as an
//! unsupported key, and the error blamed the scroll direction.

use flashbrowse_core::{BrowserEngine, EngineSession, EngineSessionConfig, SessionConfig};

/// One Firefox at a time: the browser needs a lot of threads and the
/// machine cannot carry two of them at once.
static FIREFOX_SESSION_LOCK: std::sync::LazyLock<tokio::sync::Mutex<()>> =
    std::sync::LazyLock::new(|| tokio::sync::Mutex::new(()));

/// The Firefox session, or nothing when Firefox is not installed.
async fn firefox_session() -> Option<EngineSession> {
    let config = EngineSessionConfig {
        base: SessionConfig {
            engine: BrowserEngine::Firefox,
            ..SessionConfig::default()
        },
        ..EngineSessionConfig::default()
    };
    match EngineSession::launch(config).await {
        Ok(session) => Some(session),
        Err(error) => {
            if std::env::var("FLASHBROWSE_REQUIRE_FIREFOX").as_deref() == Ok("1") {
                panic!("Firefox is required but could not be launched: {error}");
            }
            eprintln!("skipping: Firefox could not be launched ({error})");
            None
        }
    }
}

/// The page has exactly one actionable element; return its action id.
fn only_action_id(session: &EngineSession, tree: &str) -> u32 {
    let ids: Vec<u32> = session.action_map().keys().copied().collect();
    assert_eq!(ids.len(), 1, "expected one action, tree:\n{tree}");
    ids[0]
}

#[tokio::test]
async fn firefox_press_key_types_a_punctuation_character() {
    let _guard = FIREFOX_SESSION_LOCK.lock().await;
    let Some(mut session) = firefox_session().await else {
        return;
    };
    let tree = session
        .open("data:text/html,<html><body><input type='text' aria-label='Name'></body></html>")
        .await
        .expect("open");
    let id = only_action_id(&session, &tree);
    session.click(id).await.expect("click");

    session.press_key("!").await.expect("press !");

    let value = session
        .evaluate("document.querySelector('input').value")
        .await
        .expect("evaluate");
    assert_eq!(
        value.as_str(),
        Some("!"),
        "the punctuation character must reach the field"
    );
    session.shutdown().await;
}

#[tokio::test]
async fn firefox_press_key_sends_a_function_key() {
    let _guard = FIREFOX_SESSION_LOCK.lock().await;
    let Some(mut session) = firefox_session().await else {
        return;
    };
    let tree = session
        .open(
        "data:text/html,<html><body><input type='text' aria-label='Name'><script>window.__keys=[];document.addEventListener('keydown',function(e){window.__keys.push(e.key);});</script></body></html>"
    )
        .await
        .expect("open");
    let id = only_action_id(&session, &tree);
    session.click(id).await.expect("click");

    session.press_key("F2").await.expect("press F2");

    let keys = session
        .evaluate("window.__keys.join(',')")
        .await
        .expect("evaluate");
    assert_eq!(
        keys.as_str(),
        Some("F2"),
        "the function key must reach the page"
    );
    session.shutdown().await;
}
