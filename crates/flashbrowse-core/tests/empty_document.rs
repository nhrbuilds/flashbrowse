//! `about:blank` is empty on purpose.
//!
//! The empty document has no accessible content, so its tree is empty.
//! The session used to wait out the whole settle deadline and then report
//! the page as broken. It settles right away and says in the tree that the
//! document has no content.

use flashbrowse_core::{
    BrowserEngine, BrowserSession, EngineSession, EngineSessionConfig, SessionConfig,
};

#[tokio::test]
async fn about_blank_settles_as_an_empty_tree_with_a_note() {
    if flashbrowse_cdp::test_support::skip_no_chrome() {
        return;
    }

    let mut session = BrowserSession::launch(SessionConfig::default())
        .await
        .expect("launch");
    let tree = session.open("about:blank").await.expect("open about:blank");
    assert!(
        tree.contains("about:blank"),
        "the tree does not name the document: {tree}"
    );
    assert!(
        tree.contains("no accessible content"),
        "the tree does not say that the document is empty: {tree}"
    );
    session.shutdown().await;
}

#[tokio::test]
async fn about_blank_settles_the_same_way_in_firefox() {
    let config = EngineSessionConfig {
        base: SessionConfig {
            engine: BrowserEngine::Firefox,
            ..SessionConfig::default()
        },
        ..EngineSessionConfig::default()
    };
    let mut session = match EngineSession::launch(config).await {
        Ok(session) => session,
        Err(error) => {
            if std::env::var("FLASHBROWSE_REQUIRE_FIREFOX").as_deref() == Ok("1") {
                panic!("Firefox is required but could not be launched: {error}");
            }
            return;
        }
    };
    let tree = session.open("about:blank").await.expect("open about:blank");
    // Firefox reports the empty document with a text node, so the tree is
    // not empty here. What matters is that the document settles instead of
    // waiting out the deadline and being reported as broken.
    assert!(
        tree.contains("about:blank"),
        "the tree does not name the document: {tree}"
    );
    session.shutdown().await;
}
