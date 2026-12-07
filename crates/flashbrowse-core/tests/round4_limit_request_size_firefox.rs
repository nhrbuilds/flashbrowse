//! An oversized route body must fail fast on Firefox too.
//!
//! The Chrome suite covers the refusal on the CDP path. Firefox runs the
//! same rule through WebDriver BiDi, and the refusal has to happen there
//! as well: the transport cannot carry a body that large, so a request
//! that reaches it is dropped without an answer and the caller waits
//! forever for a reply that never comes.
//!
//! One Firefox at a time: the browser needs a lot of threads and the
//! machine cannot carry two of them at once.

use std::time::Duration;

use flashbrowse_core::session::limits::MAX_REQUEST_BYTES;
use flashbrowse_core::{
    BrowserEngine, CoreError, EngineSession, EngineSessionConfig, RouteRule, SessionConfig,
};

/// Firefox launches must not race each other.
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

/// An oversized route body is refused at once, and the session stays usable.
#[tokio::test]
async fn firefox_refuses_an_oversized_route_body_instead_of_hanging() {
    let _guard = FIREFOX_SESSION_LOCK.lock().await;
    let Some(session) = firefox_session().await else {
        return;
    };

    let oversized = "x".repeat(2 * 1024 * 1024);
    let rule = RouteRule {
        url_pattern: "**/mocked".to_string(),
        status: 200,
        content_type: "text/plain".to_string(),
        body: oversized.clone(),
        abort: false,
    };
    let outcome = tokio::time::timeout(Duration::from_secs(20), session.add_route(rule))
        .await
        .expect("an oversized route body must not hang");
    match outcome {
        Err(CoreError::RequestTooLarge { kind, size, limit }) => {
            assert_eq!(kind, "route body");
            assert_eq!(size, oversized.len());
            assert_eq!(limit, MAX_REQUEST_BYTES);
        }
        other => panic!("an oversized route body must be refused, got {other:?}"),
    }

    // A rule that fits is still accepted, so the refusal did not break
    // the routing of the session.
    let rule = RouteRule {
        url_pattern: "**/mocked".to_string(),
        status: 200,
        content_type: "text/plain".to_string(),
        body: "small".to_string(),
        abort: false,
    };
    session
        .add_route(rule)
        .await
        .expect("a rule that fits must be accepted");

    session.shutdown().await;
}
