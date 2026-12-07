//! Browser-level guard for the contenteditable pruning rule.
//!
//! Chromium sets `AXNode.value` on a contenteditable container's generic node
//! and never prints that value, so a pruning rule that treats the container's
//! value as a duplicate of the child text removes the only copy of the text.
//! That is accuracy rule 1, never drop visible text.
//!
//! The compressor unit tests cover the rule against a hand-built tree. This
//! covers it against a real Chromium AX tree, and asserts the precondition so
//! the test cannot pass for the wrong reason if Chromium or the fixture change.
//!
//! Skips gracefully when no Chromium binary is available.

use std::path::PathBuf;

use flashbrowse_core::{BrowserSession, SessionConfig};

/// The fixture pages are local files, so the session needs the explicit
/// local-file opt-in.
fn local_fixture_config() -> SessionConfig {
    SessionConfig {
        allow_file: true,
        ..Default::default()
    }
}

fn fixture_url(name: &str) -> String {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
    format!("file://{}", dir.join(name).display())
}

#[tokio::test]
async fn a_contenteditable_container_does_not_swallow_its_only_text() {
    if flashbrowse_cdp::test_support::skip_no_chrome() {
        return;
    }
    let mut session = BrowserSession::launch(local_fixture_config())
        .await
        .expect("launch");
    let (rendered, raw) = session
        .open_with_raw_snapshot(&fixture_url("contenteditable.html"))
        .await
        .expect("open the contenteditable fixture");

    // Precondition: Chromium really does put the text on a generic ancestor's
    // value as well as on the StaticText child. Without this the assertion
    // below would pass without exercising the rule at all.
    let generic_ancestor_carries_the_value = raw.iter().any(|node| {
        node.role.as_ref().map(|role| role.as_text()) == Some("generic".to_string())
            && node.value.as_ref().map(|value| value.as_text()) == Some("seed text".to_string())
    });
    assert!(
        generic_ancestor_carries_the_value,
        "expected a generic ancestor carrying value=\"seed text\"; Chromium or the fixture changed"
    );

    assert!(
        rendered.contains("seed text"),
        "the only copy of the contenteditable text must survive: {rendered}"
    );

    session.shutdown().await;
}
