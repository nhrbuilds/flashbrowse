//! Sustained exercise of the two features the release soak never calls.
//!
//! `scripts/soak.mjs` drives the `v15` suite, which never asks for a marked
//! screenshot or a combobox selection. The 30-minute release soaks therefore
//! prove the engine survives and say nothing about these two paths. This test
//! repeats both, on both engines, and checks the things a soak would: no error,
//! no drift in the result, no growth in the round time, and no leaked browser
//! context.
//!
//! The round count comes from `FLASHBROWSE_FEATURE_SOAK_ITERATIONS` so the
//! default keeps the normal suite quick while a long run is one env var away.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use flashbrowse_cdp::protocol::target;
use flashbrowse_core::{BrowserSession, ScreenshotOptions, SessionConfig};

fn iterations() -> usize {
    std::env::var("FLASHBROWSE_FEATURE_SOAK_ITERATIONS")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(25)
}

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

fn action_id_for(tree: &str, role: &str) -> u32 {
    for line in tree.lines() {
        let trimmed = line.trim_start();
        let Some(rest) = trimmed.strip_prefix('[') else {
            continue;
        };
        let Some((id, tail)) = rest.split_once(']') else {
            continue;
        };
        if tail.trim_start().starts_with(role) {
            return id.parse().expect("numeric action id");
        }
    }
    panic!("no [{role}] line in the tree:\n{tree}");
}

/// Assert the last tenth of the rounds is not dramatically slower than the
/// first tenth. Generous on purpose: this is a leak and degradation check, not
/// a benchmark, and the machine is not guaranteed idle.
fn assert_no_round_time_blowup(round_times: &[Duration], engine: &str) {
    if round_times.len() < 20 {
        return;
    }
    let tenth = round_times.len() / 10;
    let mean = |slice: &[Duration]| {
        let total: Duration = slice.iter().sum();
        total.as_secs_f64() / slice.len().max(1) as f64
    };
    let first = mean(&round_times[..tenth]);
    let last = mean(&round_times[round_times.len() - tenth..]);
    assert!(
        last < first * 3.0,
        "{engine}: round time grew from {first:.3}s to {last:.3}s, which looks like a leak"
    );
}

#[tokio::test]
async fn chrome_marked_captures_and_selects_stay_correct_over_many_rounds() {
    if flashbrowse_cdp::test_support::skip_no_chrome() {
        return;
    }
    let rounds = iterations();
    let mut session = BrowserSession::launch(local_fixture_config())
        .await
        .expect("launch");
    let contexts_before = target::get_browser_contexts(&session.client())
        .await
        .expect("Target.getBrowserContexts")
        .browser_context_ids;

    let mut round_times = Vec::with_capacity(rounds);
    let mut expected_marks: Option<usize> = None;
    let started = Instant::now();

    for round in 0..rounds {
        let round_start = Instant::now();

        session
            .open(&fixture_url("marks.html"))
            .await
            .unwrap_or_else(|error| panic!("round {round}: open marks fixture failed: {error}"));
        let marked = session
            .screenshot_marked(ScreenshotOptions::default())
            .await
            .unwrap_or_else(|error| panic!("round {round}: marked capture failed: {error}"));
        assert!(
            !marked.marks.is_empty(),
            "round {round}: the capture must carry marks"
        );
        match expected_marks {
            None => expected_marks = Some(marked.marks.len()),
            Some(expected) => assert_eq!(
                marked.marks.len(),
                expected,
                "round {round}: the mark count drifted"
            ),
        }
        assert!(
            marked.png_base64.len() > 100,
            "round {round}: the marked capture must still be an image"
        );

        let tree = session
            .open(&fixture_url("combobox-portal.html"))
            .await
            .unwrap_or_else(|error| panic!("round {round}: open combobox fixture failed: {error}"));
        let id = action_id_for(&tree, "Combobox");
        session
            .select(id, "France")
            .await
            .unwrap_or_else(|error| panic!("round {round}: select failed: {error}"));
        let selected = session
            .evaluate("window.__selected === undefined ? '' : String(window.__selected)")
            .await
            .expect("read selection");
        assert_eq!(
            selected.as_str(),
            Some("fr"),
            "round {round}: the selection must land"
        );

        round_times.push(round_start.elapsed());
    }

    assert_no_round_time_blowup(&round_times, "chrome");
    let contexts_after = target::get_browser_contexts(&session.client())
        .await
        .expect("Target.getBrowserContexts")
        .browser_context_ids;
    assert_eq!(
        contexts_after, contexts_before,
        "the rounds must not leak a browser context"
    );
    eprintln!(
        "chrome feature soak: {rounds} rounds in {:?}, marks per capture {:?}",
        started.elapsed(),
        expected_marks
    );
    session.shutdown().await;
}
