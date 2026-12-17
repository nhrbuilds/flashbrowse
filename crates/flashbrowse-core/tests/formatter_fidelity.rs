//! Long names must reach the agent whole.
//!
//! The renderer used to cut a name at 120 characters and put an ellipsis
//! where the rest of it had been. That hid text from the agent without
//! saying how much was hidden, so the cut is gone: a name is rendered in
//! full, however long it is, and the tree keeps one line per node.

use flashbrowse_core::tree::{render, render_with_options, SemanticNode, SnapshotOptions};

fn node(action_id: Option<u32>, role: &str, name: &str) -> SemanticNode {
    SemanticNode {
        action_id,
        inline_refs: Vec::new(),
        role: role.to_string(),
        name: name.to_string(),
        extras: Vec::new(),
        level: None,
        node_id: "1".to_string(),
        depth: 0,
    }
}

/// A long single word must appear in full.
#[test]
fn a_long_single_word_name_is_rendered_in_full() {
    let long = "A".repeat(400);
    let out = render("T", "http://example.com", &[node(Some(1), "link", &long)]);
    assert!(
        out.contains(&long),
        "the whole name must be in the tree, got {out:?}"
    );
    assert!(
        !out.contains('\u{2026}'),
        "no part of the name may be elided, got {out:?}"
    );
}

/// A long multi word name must appear in full, spaces and all.
#[test]
fn a_long_multi_word_name_is_rendered_in_full() {
    let long = format!("{}end", "flashbrowse ".repeat(40));
    let out = render("T", "http://example.com", &[node(Some(1), "button", &long)]);
    assert!(
        out.contains(&long),
        "the whole name must be in the tree, got {out:?}"
    );
    assert!(
        !out.contains('\u{2026}'),
        "no part of the name may be elided, got {out:?}"
    );
}

/// A long name must not swallow the lines around it.
///
/// The tree is one line per node, so a name that runs long stays on its own
/// line and the next node keeps its own line too. The output is not one cut
/// line.
#[test]
fn a_long_name_keeps_one_line_per_node() {
    let long = "word ".repeat(100);
    let out = render(
        "T",
        "http://example.com",
        &[
            node(Some(1), "link", &long),
            node(Some(2), "button", "Tap me"),
        ],
    );
    let lines: Vec<&str> = out.lines().collect();
    assert_eq!(
        lines.len(),
        5,
        "the tree must have a title, a url, a separator and one line per node, got {out:?}"
    );
    assert!(
        lines[3].contains(long.trim()),
        "the long name must be whole on its line, got {:?}",
        lines[3]
    );
    assert!(
        lines[4].contains("Tap me"),
        "the next node must keep its own line, got {:?}",
        lines[4]
    );
    assert!(
        !out.trim_end().ends_with('\u{2026}'),
        "the output must not end in an ellipsis, got {out:?}"
    );
}

/// An ordinary tree is not truncated, so the metadata says so.
#[test]
fn an_ordinary_tree_is_not_marked_truncated() {
    let rendered = render_with_options(
        "T",
        "http://example.com",
        &[node(Some(1), "link", &"A".repeat(400))],
        &SnapshotOptions::default(),
        None,
    );
    assert!(
        !rendered.meta.truncated,
        "a tree without a depth limit is not truncated"
    );
    assert_eq!(rendered.meta.omitted_nodes, 0);
    assert_eq!(rendered.meta.omitted_text_nodes, 0);
}
