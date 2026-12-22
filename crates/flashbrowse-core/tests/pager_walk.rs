//! The pager's contract, proved by walking every recorded page at every
//! budget in a sweep.
//!
//! The pager used to stop in the middle of a walk: when the one coarse block a
//! plan delivered overflowed the footer reserve, it was popped, the body came
//! out empty, and the payload answered with the header and `next_page: 1`,
//! which is the page the caller had just read. A client following that cursor
//! looped forever, and one that stopped at `next_page <= cursor` believed it
//! had the whole tree. The same tree at a larger budget also sometimes
//! delivered fewer lines, so a bigger ceiling lost content.
//!
//! What is asserted here, for every fixture and every budget in the sweep:
//!
//! - the payload is inside its ceiling, measured by the same estimator the
//!   renderer compares against (and therefore by `cl100k_base`, which the
//!   estimator is calibrated never to under-count);
//! - every page that reports a cursor makes progress: the next line is
//!   strictly after the cursor;
//! - each page's body is exactly its slice of the full tree, and the slices
//!   tile the tree from line 1, so every line is reachable once;
//! - a walk stops either at the last line or with a terminal note that names
//!   the budget the rest of the tree needs, and never with a cursor pointing
//!   backwards;
//! - a larger budget never delivers fewer lines than a smaller one.
//!
//! No browser: the trees are the recorded fixtures under `tests/fixtures/ax/`.

use std::path::{Path, PathBuf};

use flashbrowse_cdp::protocol::accessibility::AXNode;
use flashbrowse_core::tree::{
    compress, estimate_tokens, render_with_options, SemanticNode, SnapshotOptions, TreeFormat,
};

struct Recorded {
    name: String,
    source: String,
    nodes: Vec<SemanticNode>,
}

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
        let (nodes, _map) = compress(&raw);
        out.push(Recorded {
            name: path.file_stem().unwrap().to_string_lossy().to_string(),
            source,
            nodes,
        });
    }
    assert!(out.len() >= 10, "the recorded corpus shrank: {}", out.len());
    out
}

/// The full tree as a page renders it: the compact grammar, one line per
/// element, no header.
fn full_lines(page: &Recorded) -> Vec<String> {
    let options = SnapshotOptions {
        format: TreeFormat::Compact,
        ..SnapshotOptions::default()
    };
    let text = render_with_options("fixture", &page.source, &page.nodes, &options, None).text;
    text.lines().skip(1).map(|line| line.to_string()).collect()
}

/// One page as a client reads it.
struct Page {
    body: Vec<String>,
    first_line: usize,
    claimed_total: usize,
    note: String,
    next_page: Option<usize>,
}

#[derive(Debug, PartialEq, Eq)]
enum Parsed {
    /// `... paged: n of m lines from line first; continue with page=next.`
    Paged {
        delivered: usize,
        total: usize,
        first: usize,
        next: Option<usize>,
    },
    /// `... paged: n of m lines from line first; no further page fits: ...`
    Stopped {
        delivered: usize,
        total: usize,
        first: usize,
    },
    /// `... paged: page p is past the last line (m); nothing was rendered.`
    Past,
    /// `... budget b cannot render line c of m: ...`
    Refused { total: usize },
}

fn parse_note(note: &str) -> Parsed {
    if note.starts_with("... paged: page ") {
        return Parsed::Past;
    }
    if note.starts_with("... budget ") {
        let total = note
            .split(" of ")
            .nth(1)
            .and_then(|rest| rest.split(':').next())
            .and_then(|n| n.trim().parse().ok())
            .unwrap_or(0);
        return Parsed::Refused { total };
    }
    let rest = note
        .strip_prefix("... paged: ")
        .unwrap_or_else(|| panic!("unrecognised page note: {note}"));
    let mut fields = rest.split(' ');
    let delivered: usize = fields.next().unwrap().parse().unwrap();
    assert_eq!(fields.next(), Some("of"));
    let total: usize = fields.next().unwrap().parse().unwrap();
    assert_eq!(fields.next(), Some("lines"));
    assert_eq!(fields.next(), Some("from"));
    assert_eq!(fields.next(), Some("line"));
    let first_word = fields.next().unwrap();
    let first: usize = first_word
        .trim_end_matches(|c: char| !c.is_ascii_digit())
        .parse()
        .unwrap();
    let tail: String = rest.split("; ").nth(1).unwrap_or_default().to_string();
    if let Some(next) = tail.strip_prefix("continue with page=") {
        return Parsed::Paged {
            delivered,
            total,
            first,
            next: Some(next.trim_end_matches('.').parse().unwrap()),
        };
    }
    if tail.is_empty() {
        // The page reached the last line: no continuation to name.
        return Parsed::Paged {
            delivered,
            total,
            first,
            next: None,
        };
    }
    if tail.starts_with("no further page fits") {
        return Parsed::Stopped {
            delivered,
            total,
            first,
        };
    }
    panic!("unrecognised page tail: {note}");
}

/// The budget a note tells the caller to raise to, whichever form it used.
fn claimed_budget(note: &str) -> Option<usize> {
    for marker in ["at least ", "needs "] {
        if let Some(rest) = note.rsplit(marker).next() {
            if let Some(number) = rest.split(' ').next() {
                if let Ok(value) = number.trim_end_matches('.').parse() {
                    return Some(value);
                }
            }
        }
    }
    None
}

fn draw(page: &Recorded, budget: usize, cursor: Option<usize>) -> Option<Page> {
    let options = SnapshotOptions {
        format: TreeFormat::Compact,
        auto_outline_tokens: Some(budget),
        page: cursor,
        ..SnapshotOptions::default()
    };
    let rendered = render_with_options("fixture", &page.source, &page.nodes, &options, None);
    let lines: Vec<&str> = rendered.text.lines().collect();
    assert!(
        lines
            .first()
            .is_some_and(|line| line.starts_with("# fb2 |")),
        "{}: a page lost its header: {:?}",
        page.name,
        rendered.text
    );
    let mut shown: Vec<String> = Vec::new();
    let mut note = String::new();
    for line in lines.iter().skip(1) {
        if line.starts_with("... ") {
            note.push_str(line);
            note.push('\n');
        } else {
            shown.push((*line).to_string());
        }
    }
    let note = note.trim_end().to_string();
    if note.is_empty() {
        // No note means the payload is the whole tree in one piece: there is
        // nothing to page and no cursor to follow.
        assert_eq!(
            shown.len(),
            full_lines(page).len(),
            "{}: a payload with no note dropped lines",
            page.name
        );
        return None;
    }
    let parsed = parse_note(&note);
    // The lines above the body are the containers the page repeats for
    // context, and the note counts only the body.
    let delivered = match parsed {
        Parsed::Paged { delivered, .. } | Parsed::Stopped { delivered, .. } => delivered,
        Parsed::Past | Parsed::Refused { .. } => 0,
    };
    assert!(
        delivered <= shown.len(),
        "{}: the note claims {delivered} lines and the page shows {}",
        page.name,
        shown.len()
    );
    let body: Vec<String> = shown[shown.len() - delivered..].to_vec();
    let (first_line, claimed_total) = match parsed {
        Parsed::Paged { first, total, .. } | Parsed::Stopped { first, total, .. } => (first, total),
        Parsed::Past => (0, 0),
        Parsed::Refused { total } => (0, total),
    };
    let estimated = estimate_tokens(&rendered.text);
    assert!(
        estimated <= budget,
        "{}: the payload is {estimated} estimated tokens against a budget of {budget}",
        page.name
    );
    Some(Page {
        body,
        first_line,
        claimed_total,
        note,
        next_page: rendered.meta.next_page,
    })
}

#[test]
fn every_page_is_its_slice_and_the_slices_tile_the_tree() {
    let mut walked = 0usize;
    let mut stopped_early = 0usize;
    let mut completed = 0usize;
    for page in fixtures() {
        let full = full_lines(&page);
        if full.len() < 20 {
            continue;
        }
        let full_text = render_with_options(
            "f",
            &page.source,
            &page.nodes,
            &TreeFormat::Compact.into_options(),
            None,
        )
        .text;
        let full_estimate = estimate_tokens(&full_text);
        let header_tokens = full_text.lines().next().map(estimate_tokens).unwrap_or(0);
        let longest_line = full
            .iter()
            .map(|line| estimate_tokens(line))
            .max()
            .unwrap_or(0);
        // A page keeps a quarter of its ceiling back for its footer, so the
        // smallest budget that can render the longest line of this tree is
        // about a third above the line's own cost.
        let reachable = (header_tokens + longest_line + 40) * 4 / 3;
        for budget in [
            60usize, 80, 100, 132, 160, 200, 260, 340, 450, 600, 800, 1000, 1400, 1900, 2400, 3200,
            4200, 5600,
        ] {
            if budget >= full_estimate {
                break;
            }
            let mut cursor: Option<usize> = None;
            let mut next_expected_line = 1usize;
            let mut seen = 0usize;
            let mut pages = 0usize;
            loop {
                let Some(drawn) = draw(&page, budget, cursor) else {
                    // The whole tree fits this budget: every line is in one
                    // payload and the walk is over.
                    assert_eq!(
                        seen, 0,
                        "{}: the tree stopped fitting mid-walk at budget {budget}",
                        page.name
                    );
                    completed += 1;
                    break;
                };
                pages += 1;
                assert!(
                    pages <= full.len().saturating_add(2),
                    "{}: budget {budget} did not terminate in {} pages",
                    page.name,
                    full.len()
                );
                if drawn.first_line > 0 {
                    assert_eq!(
                        drawn.first_line, next_expected_line,
                        "{}: budget {budget} page {pages} starts at line {} instead of {}: {}",
                        page.name, drawn.first_line, next_expected_line, drawn.note
                    );
                    assert_eq!(
                        drawn.claimed_total,
                        full.len(),
                        "{}: budget {budget} claimed {} lines for a {}-line tree",
                        page.name,
                        drawn.claimed_total,
                        full.len()
                    );
                    assert_eq!(
                        drawn.body,
                        full[next_expected_line - 1..next_expected_line - 1 + drawn.body.len()],
                        "{}: budget {budget} page {pages} is not its slice of the tree",
                        page.name
                    );
                }
                seen = seen.saturating_add(drawn.body.len());
                next_expected_line = next_expected_line.saturating_add(drawn.body.len());
                if drawn.body.is_empty() {
                    // Nothing could be rendered at this budget: the payload
                    // has to say what budget would work, and the walk stops
                    // there rather than reporting a cursor.
                    assert_eq!(
                        drawn.next_page, None,
                        "{}: budget {budget} reported a cursor with no body",
                        page.name
                    );
                    assert!(
                        drawn.note.contains("cannot render"),
                        "{}: budget {budget} rendered nothing without a reason: {}",
                        page.name,
                        drawn.note
                    );
                    let claimed = claimed_budget(&drawn.note).unwrap_or_else(|| {
                        panic!("{}: the refusal names no budget: {}", page.name, drawn.note)
                    });
                    assert!(
                        claimed > budget,
                        "{}: budget {budget} refused a line it could pay {claimed} for",
                        page.name
                    );
                    assert!(
                        budget < reachable,
                        "{}: budget {budget} cannot reach a line this tree renders at {reachable}",
                        page.name
                    );
                    stopped_early += 1;
                    break;
                }
                match drawn.next_page {
                    Some(next) => {
                        assert!(
                            !drawn.body.is_empty(),
                            "{}: budget {budget} page {pages} reported a cursor with no body: {}",
                            page.name,
                            drawn.note
                        );
                        let current = cursor.unwrap_or(1);
                        assert!(
                            next > current,
                            "{}: budget {budget} page {pages} did not advance past line {current}",
                            page.name
                        );
                        assert_eq!(
                            next, next_expected_line,
                            "{}: budget {budget} reported cursor {next} after {} lines",
                            page.name, next_expected_line
                        );
                        cursor = Some(next);
                    }
                    None => {
                        // A terminal page either reached the last line or
                        // said why it could not, and the reason names a
                        // budget above the one that failed.
                        if next_expected_line <= full.len() {
                            assert!(
                                budget < reachable,
                                "{}: budget {budget} stopped at line {} of {}, below the {reachable} this tree needs",
                                page.name,
                                next_expected_line,
                                full.len()
                            );
                            assert!(
                                drawn.note.contains("no further page fits"),
                                "{}: budget {budget} ended at line {} of {} without a reason: {}",
                                page.name,
                                next_expected_line,
                                full.len(),
                                drawn.note
                            );
                            let claimed = claimed_budget(&drawn.note).unwrap_or_else(|| {
                                panic!("{}: the note names no budget: {}", page.name, drawn.note)
                            });
                            assert!(
                                claimed > budget,
                                "{}: budget {budget} stopped for a budget of {claimed}",
                                page.name
                            );
                            stopped_early += 1;
                        } else {
                            assert_eq!(
                                next_expected_line,
                                full.len().saturating_add(1),
                                "{}: budget {budget} walked past the last line",
                                page.name
                            );
                            completed += 1;
                        }
                        break;
                    }
                }
            }
            walked += 1;
        }
    }
    assert!(walked >= 80, "too few (page, budget) walks: {walked}");
    // A stop is only allowed below the budget the tree's longest line needs,
    // which the assertions above check one by one; trees that page cleanly
    // must still be the common case.
    assert!(
        completed * 2 >= walked,
        "{completed} of {walked} walks reached the last line ({stopped_early} stopped early)"
    );
    assert!(completed > 0, "no walk reached the last line");
}

#[test]
fn a_larger_budget_never_delivers_fewer_lines() {
    let mut previous_total = 0usize;
    for page in fixtures() {
        let full = full_lines(&page);
        if full.len() < 20 {
            continue;
        }
        let mut last = 0usize;
        let mut last_budget = 0usize;
        for budget in [
            60usize, 70, 80, 90, 100, 110, 132, 160, 200, 260, 340, 450, 600, 800, 1000, 1200,
            1400, 1700, 2000, 2500, 3000, 4000, 5000, 7000,
        ] {
            let Some(drawn) = draw(&page, budget, None) else {
                break;
            };
            let delivered = drawn.body.len();
            assert!(
                delivered >= last,
                "{}: budget {budget} delivered {delivered} lines where budget {last_budget} delivered {last}",
                page.name
            );
            last = delivered;
            last_budget = budget;
            previous_total += 1;
        }
    }
    assert!(
        previous_total >= 100,
        "too few measurements: {previous_total}"
    );
}

#[test]
fn a_cursor_past_the_last_line_ends_the_walk() {
    for page in fixtures() {
        let full = full_lines(&page);
        let budget = (full.len() * 8).max(60);
        let Some(drawn) = draw(&page, budget, Some(full.len().saturating_add(5).max(2))) else {
            continue;
        };
        assert_eq!(
            drawn.next_page, None,
            "{}: a past-end page printed a cursor with no body: {}",
            page.name, drawn.note
        );
        assert!(
            drawn.note.contains("past the last line"),
            "{}: a past-end page does not say so: {}",
            page.name,
            drawn.note
        );
    }
}

trait IntoOptions {
    fn into_options(self) -> SnapshotOptions;
}

impl IntoOptions for TreeFormat {
    fn into_options(self) -> SnapshotOptions {
        SnapshotOptions {
            format: self,
            ..SnapshotOptions::default()
        }
    }
}
