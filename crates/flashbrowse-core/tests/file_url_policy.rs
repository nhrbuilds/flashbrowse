//! The local-file policy: closed by default, one explicit opt-in.
//!
//! A `file://` URL is a way to read the machine the browser runs on, so the
//! session refuses it unless the caller opted in. The opt-in is the same
//! switch on every surface, and the refusal names it.

use flashbrowse_core::{BrowserSession, SessionConfig};

fn fixture_file_url() -> String {
    let dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
    format!("file://{}", dir.join("index.html").display())
}

#[tokio::test]
async fn a_local_file_is_refused_by_default() {
    if flashbrowse_cdp::test_support::skip_no_chrome() {
        return;
    }
    let mut session = BrowserSession::launch(SessionConfig::default())
        .await
        .expect("launch");
    let url = fixture_file_url();
    let err = session
        .open(&url)
        .await
        .expect_err("a local file must be refused without the opt-in");
    let message = err.to_string();
    assert!(message.contains("--allow-file"), "{message}");
    assert!(message.contains("FLASHBROWSE_ALLOW_FILE"), "{message}");
    session.shutdown().await;
}

#[tokio::test]
async fn the_opt_in_opens_a_local_file() {
    if flashbrowse_cdp::test_support::skip_no_chrome() {
        return;
    }
    let mut session = BrowserSession::launch(SessionConfig {
        allow_file: true,
        ..Default::default()
    })
    .await
    .expect("launch");
    let tree = session
        .open(&fixture_file_url())
        .await
        .expect("the opt-in opens a local file");
    assert!(!tree.trim().is_empty(), "the tree must carry the page");
    session.shutdown().await;
}
