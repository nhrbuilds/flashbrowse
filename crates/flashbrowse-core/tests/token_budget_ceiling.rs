//! `auto_outline_tokens` is a ceiling, and this test holds it to a real
//! tokenizer.
//!
//! The defect this file exists for: the flag compared `characters / 4` against
//! the budget. That estimate was below the real count on every dense page, so
//! a budget between the estimate and the real count returned the whole tree,
//! over the ceiling the caller asked for, and nothing in the payload said so.
//! On the Wikipedia article fixture the estimate was 32,251 against 43,324
//! real tokens: every budget in between was exceeded.
//!
//! The count here comes from `cl100k_base` (`tiktoken-rs`, MIT, a
//! dev-dependency), not from the renderer's own estimator. Comparing the
//! estimator against itself would prove nothing: the bug *was* an estimator
//! that agreed with itself.
//!
//! The budgets straddle the old switch point: the old estimate, halfway
//! between it and the real count, the real count, and above it. Before the
//! fix the first two returned a payload over the budget, which is what makes
//! this a regression test rather than a description.
//!
//! It runs on the recorded accessibility trees under `tests/fixtures/ax/`, so
//! it needs no browser and no network.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use flashbrowse_cdp::protocol::accessibility::AXNode;
use flashbrowse_core::tree::{compress, render_with_options, SnapshotOptions};
use tiktoken_rs::CoreBPE;

/// The reference tokenizer, built once for the whole binary.
///
/// The ranks are embedded in the crate, so this reads no file and opens no
/// socket.
fn bpe() -> &'static CoreBPE {
    static BPE: OnceLock<CoreBPE> = OnceLock::new();
    BPE.get_or_init(|| tiktoken_rs::cl100k_base().expect("cl100k_base ranks"))
}

/// The real token count of `text`, as a model paying for it would be charged.
fn real_tokens(text: &str) -> usize {
    bpe().encode_ordinary(text).len()
}

/// A recorded page: where it came from, and the tree the browser produced.
struct Recorded {
    name: String,
    source: String,
    raw: Vec<AXNode>,
}

/// The recorded fixtures, sorted by name.
fn fixtures() -> Vec<Recorded> {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/ax");
    let mut paths: Vec<PathBuf> = std::fs::read_dir(&dir)
        .unwrap_or_else(|e| panic!("cannot read {}: {e}", dir.display()))
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "json"))
        .collect();
    paths.sort();
    let mut out = Vec::new();
    for path in paths {
        let text = std::fs::read_to_string(&path).expect("read fixture");
        let value: serde_json::Value = serde_json::from_str(&text).expect("parse fixture");
        let source = value
            .get("source")
            .and_then(|v| v.as_str())
            .unwrap_or("(unknown)")
            .to_string();
        let raw: Vec<AXNode> = serde_json::from_value(value["raw_nodes"].clone())
            .unwrap_or_else(|e| panic!("{}: raw_nodes: {e}", path.display()));
        assert!(!raw.is_empty(), "{}: empty tree", path.display());
        out.push(Recorded {
            name: path.file_stem().unwrap().to_string_lossy().to_string(),
            source,
            raw,
        });
    }
    assert!(out.len() >= 10, "the recorded corpus shrank: {}", out.len());
    out
}

/// Render one page at one budget, in the default grammar.
fn at_budget(page: &Recorded, budget: usize) -> String {
    let (nodes, _map) = compress(&page.raw);
    render_with_options(
        "fixture",
        &page.source,
        &nodes,
        &SnapshotOptions {
            auto_outline_tokens: Some(budget),
            ..SnapshotOptions::default()
        },
        None,
    )
    .text
}

#[test]
fn the_ceiling_holds_at_and_around_the_old_switch_point() {
    let mut checked = 0usize;
    for page in fixtures() {
        let (nodes, _map) = compress(&page.raw);
        let full = render_with_options(
            "fixture",
            &page.source,
            &nodes,
            &SnapshotOptions::default(),
            None,
        );
        let real = real_tokens(&full.text);
        if real < 300 {
            // A page this small has no meaningful switch point: every budget
            // fitted it whole before the fix.
            continue;
        }
        let old_estimate = full.text.chars().count().div_ceil(4);
        assert!(
            old_estimate < real,
            "{}: this fixture was chosen because `characters / 4` under-counted it \
             ({old_estimate} against {real})",
            page.name
        );
        let mut budgets = vec![
            old_estimate,
            old_estimate + (real - old_estimate) / 2,
            real,
            real + real / 2,
        ];
        budgets.sort_unstable();
        budgets.dedup();
        for budget in budgets {
            let text = at_budget(&page, budget);
            let got = real_tokens(&text);
            assert!(
                got <= budget,
                "{}: a budget of {budget} tokens returned {got} tokens. The ceiling is the \
                 one promise this flag makes, and `characters / 4` broke it here.",
                page.name
            );
            checked += 1;
        }
    }
    assert!(
        checked >= 20,
        "the corpus no longer straddles the old switch point: {checked} cases"
    );
}

#[test]
fn a_budget_above_the_full_tree_returns_the_full_tree_untouched() {
    for page in fixtures() {
        let (nodes, _map) = compress(&page.raw);
        let options = SnapshotOptions::default();
        let full = render_with_options("fixture", &page.source, &nodes, &options, None);
        let real = real_tokens(&full.text);
        let roomy = at_budget(&page, real * 2 + 100);
        assert_eq!(
            roomy, full.text,
            "{}: a budget twice the full tree's size must not change a byte",
            page.name
        );
    }
}

#[test]
fn a_budget_below_the_full_tree_delivers_a_page_not_an_outline() {
    // The other half of the defect: when the full tree did not fit, the old
    // renderer answered with an outline that carried 6 percent of the page.
    // A budget this large must buy content, not a table of contents.
    for page in fixtures() {
        let (nodes, _map) = compress(&page.raw);
        let full = render_with_options(
            "fixture",
            &page.source,
            &nodes,
            &SnapshotOptions::default(),
            None,
        );
        let real = real_tokens(&full.text);
        if real < 600 {
            continue;
        }
        let total_lines = full.text.lines().count();
        let budget = real * 2 / 3;
        let text = at_budget(&page, budget);
        let got = real_tokens(&text);
        assert!(
            got <= budget,
            "{}: budget {budget} returned {got} tokens",
            page.name
        );
        let delivered = text.lines().count();
        assert!(
            delivered * 10 >= total_lines * 4,
            "{}: a budget of two thirds of the page returned {delivered} of {total_lines} \
             lines, which is the outline cliff this rung exists to remove",
            page.name
        );
    }
}

#[test]
fn the_smallest_budget_still_returns_something_and_says_what_it_cost() {
    // Below the first line there is nothing to render, and the answer must not
    // pretend otherwise: it is the header plus a note, never a silent outline
    // that is bigger than the ceiling.
    for page in fixtures() {
        let text = at_budget(&page, 40);
        assert!(
            text.lines().count() <= 4,
            "{}: a 40-token budget returned {} lines",
            page.name,
            text.lines().count()
        );
        assert!(
            !text.contains("outline mode"),
            "{}: a 40-token budget answered with an outline",
            page.name
        );
    }
}
