//! The text-recall gate: a compressed tree must carry every visible text.
//!
//! Accuracy rule 1 of this project is that no visible text may be dropped.
//! `tests/fidelity.rs` checks it against the *local* fixture pages, but it
//! needs a browser, and the pages it reads are synthetic. A compressor change
//! that loses text on a *real* page therefore had no gate: the local corpus
//! does not contain the shapes that break (a link whose name is a word of a
//! neighbour's, a layout table, a paragraph whose name repeats a word of its
//! own text), and the real-site scripts (`scripts/fidelity.mjs`,
//! `eval/token-gate.mjs`) need a browser and a live site.
//!
//! This test closes that gap with recorded trees. Every fixture under
//! `tests/fixtures/ax/` holds the accessibility tree a real page produced, so
//! the compressor runs against it offline: no browser, no network, and the
//! same tree every run.
//!
//! What it asserts, per fixture:
//!
//! - every visible `StaticText` of the raw tree is still carried by the
//!   compressed tree. A text is carried when the node itself was emitted, or
//!   when an ancestor that *was* emitted prints it (in its name or in an
//!   extra such as `value="..."`). An ancestor that was not emitted (a table,
//!   a list, a layout container, a cell the row line stands in for) carries
//!   nothing, so a text only it held is lost.
//!
//! - the texts that are *not* required are named as such: punctuation only
//!   (decoration) and the text of a node that concatenates its children
//!   (the children carry it).
//!
//! The fixtures are recorded with `scripts/record-ax-fixtures.mjs`.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use flashbrowse_cdp::protocol::accessibility::AXNode;
use flashbrowse_core::tree::{compress, SemanticNode};

/// A recorded page: the tree a browser produced, and where it came from.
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
        assert!(
            !raw.is_empty(),
            "{}: the fixture holds no tree",
            path.display()
        );
        out.push(Recorded {
            name: path.file_stem().unwrap().to_string_lossy().to_string(),
            source,
            raw,
        });
    }
    out
}

fn role_of(node: &AXNode) -> String {
    node.role
        .as_ref()
        .and_then(|role| role.value.as_ref())
        .and_then(|value| value.as_str())
        .unwrap_or("")
        .to_lowercase()
}

fn text_of(node: &AXNode) -> String {
    node.name
        .as_ref()
        .and_then(|name| name.value.as_ref())
        .and_then(|value| value.as_str())
        .unwrap_or("")
        .to_string()
}

/// Collapse every run of whitespace into one space.
///
/// The browser writes a non-breaking space inside a link name and a plain
/// space inside the text run next to it. Comparing the two without this step
/// invents a loss the tree does not have.
fn normalize_space(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// True when `haystack` carries `needle` as a whole word.
///
/// A word, never a substring: `Info` inside `Information` and `120` inside
/// `1200` are different strings to a reader, so treating the shorter one as
/// carried loses text nothing else prints.
fn word_contains(haystack: &str, needle: &str) -> bool {
    let haystack = normalize_space(haystack);
    let needle = normalize_space(needle);
    if needle.is_empty() || needle.len() > haystack.len() {
        return false;
    }
    let mut from = 0usize;
    while let Some(offset) = haystack
        .get(from..)
        .and_then(|rest| rest.find(needle.as_str()))
    {
        let start = from + offset;
        let end = start + needle.len();
        let before_ok = haystack[..start]
            .chars()
            .next_back()
            .is_none_or(|c| !c.is_alphanumeric());
        let after_ok = haystack[end..]
            .chars()
            .next()
            .is_none_or(|c| !c.is_alphanumeric());
        if before_ok && after_ok {
            return true;
        }
        from = start + 1;
        if from >= haystack.len() {
            return false;
        }
        while !haystack.is_char_boundary(from) {
            from += 1;
        }
    }
    false
}

/// Punctuation-only text is decoration, not content: the compressor drops it
/// on purpose and no rule requires it to survive.
fn is_punctuation_only(text: &str) -> bool {
    text.chars()
        .all(|c| c.is_ascii_punctuation() || c.is_whitespace())
        && text.chars().any(|c| c.is_ascii_punctuation())
}

/// The visible texts the tree has to carry, and the ones it lost.
///
/// A text is carried when the node itself was emitted, or when an ancestor
/// that *was* emitted prints it (in its name, or in an extra such as
/// `value="..."`, which is how a control's value survives).
fn lost_texts(raw: &[AXNode], nodes: &[SemanticNode]) -> Vec<(String, String)> {
    let index: HashMap<&str, &AXNode> = raw.iter().map(|n| (n.node_id.as_str(), n)).collect();
    let mut parent: HashMap<&str, &str> = HashMap::new();
    for node in raw {
        for child in &node.child_ids {
            parent.insert(child.as_str(), node.node_id.as_str());
        }
    }
    let emitted: HashMap<&str, &SemanticNode> =
        nodes.iter().map(|n| (n.node_id.as_str(), n)).collect();

    let mut lost = Vec::new();
    for node in raw {
        if node.ignored || role_of(node) != "statictext" {
            continue;
        }
        let text = normalize_space(&text_of(node));
        if text.is_empty() || is_punctuation_only(&text) {
            continue;
        }
        if let Some(line) = emitted.get(node.node_id.as_str()) {
            if word_contains(&line.name, &text) {
                continue;
            }
        }
        let mut cursor = node.node_id.as_str();
        let mut carried = false;
        while let Some(parent_id) = parent.get(cursor) {
            if let Some(line) = emitted.get(*parent_id) {
                if word_contains(&line.name, &text) {
                    carried = true;
                    break;
                }
                if line.extras.iter().any(|extra| word_contains(extra, &text)) {
                    carried = true;
                    break;
                }
            }
            cursor = *parent_id;
        }
        if !carried {
            let chain: Vec<String> = {
                let mut chain = Vec::new();
                let mut cursor = node.node_id.as_str();
                while let Some(parent_id) = parent.get(cursor) {
                    let ancestor = index.get(*parent_id);
                    chain.push(format!(
                        "{}{}: {:?}",
                        ancestor.map(|a| role_of(a)).unwrap_or_default(),
                        if ancestor.is_some_and(|a| a.ignored) {
                            "(ignored)"
                        } else {
                            ""
                        },
                        ancestor.map(|a| text_of(a)).unwrap_or_default()
                    ));
                    cursor = *parent_id;
                }
                chain
            };
            lost.push((text, chain.join(" < ")));
        }
    }
    lost
}

/// Every visible text of a raw tree, for the coverage number.
fn visible_texts(raw: &[AXNode]) -> Vec<String> {
    raw.iter()
        .filter(|n| !n.ignored && role_of(n) == "statictext")
        .map(|n| normalize_space(&text_of(n)))
        .filter(|t| !t.is_empty() && !is_punctuation_only(t))
        .collect()
}

#[test]
fn every_recorded_page_keeps_its_visible_text() {
    let fixtures = fixtures();
    assert!(
        fixtures.len() >= 10,
        "the recorded corpus must keep at least ten pages, found {}",
        fixtures.len()
    );
    let mut total_visible = 0usize;
    let mut failures: Vec<String> = Vec::new();
    for fixture in &fixtures {
        let (nodes, _) = compress(&fixture.raw);
        let visible = visible_texts(&fixture.raw);
        let lost = lost_texts(&fixture.raw, &nodes);
        total_visible += visible.len();
        if lost.is_empty() {
            continue;
        }
        failures.push(format!(
            "{} ({}): {} of {} visible texts are lost",
            fixture.name,
            fixture.source,
            lost.len(),
            visible.len()
        ));
        for (text, chain) in lost.iter().take(10) {
            failures.push(format!("    lost: {text:?}\n      chain: {chain}"));
        }
    }
    assert!(
        failures.is_empty(),
        "the compressed tree must carry every visible text:\n{}",
        failures.join("\n")
    );
    assert!(
        total_visible >= 1000,
        "the corpus must hold a thousand visible texts, found {total_visible}"
    );
    println!(
        "text recall: {} recorded pages, {} visible texts, none lost",
        fixtures.len(),
        total_visible
    );
}
