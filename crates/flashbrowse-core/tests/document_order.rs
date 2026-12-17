//! Document order survives compression.
//!
//! Chromium returns the AX tree breadth-first, and the compressor rebuilds the
//! order from the parent/child links. A node whose link is dropped or whose
//! children are visited out of order reaches the agent in the wrong place: on
//! a page of buttons built in a loop, the first button would print last and
//! every "click the nth button" instruction would act on the wrong one.
//!
//! The fixture appends 60 buttons in source order, with the button labelled
//! "Target" at position 37. This asserts that the rendered tree keeps that
//! order and that the action IDs increase with it.
//!
//! Skips gracefully when no Chromium binary is available.

use std::path::PathBuf;

use flashbrowse_core::{BrowserSession, SessionConfig};

fn fixture_url(name: &str) -> String {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
    format!("file://{}", dir.join(name).display())
}

#[tokio::test]
async fn a_button_loop_keeps_its_source_order() {
    if flashbrowse_cdp::test_support::skip_no_chrome() {
        return;
    }
    let config = SessionConfig {
        allow_file: true,
        ..Default::default()
    };
    let mut session = BrowserSession::launch(config).await.expect("launch");
    session
        .open(&fixture_url("many-buttons.html"))
        .await
        .expect("open the many-buttons fixture");
    let rendered = session.last_tree().to_string();

    let buttons: Vec<(u32, String)> = rendered
        .lines()
        .filter_map(|line| {
            let line = line.trim();
            let rest = line.strip_prefix('[')?;
            let (id, tail) = rest.split_once("] Button: ")?;
            Some((id.parse().ok()?, tail.trim_matches('"').to_string()))
        })
        .collect();

    assert_eq!(buttons.len(), 60, "every button must render: {rendered}");
    assert_eq!(
        buttons[36].1, "Target",
        "Target is the 37th button in source order: {rendered}"
    );
    assert!(
        buttons
            .iter()
            .enumerate()
            .all(|(i, (_, name))| (i == 36) == (name == "Target")),
        "only button 37 is labelled Target: {rendered}"
    );
    assert!(
        buttons.windows(2).all(|pair| pair[0].0 < pair[1].0),
        "action IDs increase with document order: {rendered}"
    );
}
