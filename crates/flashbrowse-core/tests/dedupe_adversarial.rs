//! Adversarial tests for the 1.9.0 duplicate-removal passes, written for a
//! hostile/careless caller rather than a careful one.
//!
//! Accuracy rule 1 (AGENTS.md): every pruning rule must remove a duplicate,
//! never the only copy of visible text. These tests pin that the default-on
//! dedupe cannot drop a distinct visible string, keeps every action id
//! resolvable, and survives unicode that breaks naive byte slicing.

use flashbrowse_cdp::protocol::accessibility::AXNode;
use flashbrowse_core::tree::{compress, compress_with_options, CompressOptions, SemanticNode};
use flashbrowse_core::{render_with_options, SnapshotOptions};

/// Build one AX node. `backend` gives it an action id; `children` wires the
/// tree. Everything else is the minimal shape the compressor reads.
fn node(id: &str, role: &str, name: &str, backend: Option<i64>, children: &[&str]) -> AXNode {
    let mut value = serde_json::json!({
        "nodeId": id,
        "ignored": false,
        "role": {"value": role},
        "name": {"value": name},
        "childIds": children,
    });
    if let Some(b) = backend {
        value["backendDOMNodeId"] = serde_json::json!(b);
    }
    serde_json::from_value(value).expect("valid AXNode")
}

fn run(nodes: &[AXNode]) -> (Vec<SemanticNode>, std::collections::HashMap<u32, i64>) {
    compress(nodes)
}

/// How many output lines render exactly this visible string.
fn count_exact(out: &[SemanticNode], text: &str) -> usize {
    out.iter().filter(|n| n.name.trim() == text).count()
}

/// Every non-empty name in the output, joined, for inclusion checks.
fn all_text(out: &[SemanticNode]) -> String {
    out.iter()
        .map(|n| n.name.as_str())
        .collect::<Vec<_>>()
        .join(" \u{1} ")
}

// --------------------------------------------------------------- dedupe cases

/// Two identical paragraphs under different parents are two visible strings;
/// neither is an ancestor of the other, so both must survive.
#[test]
fn identical_paragraphs_under_different_parents_both_survive() {
    let nodes = vec![
        node("1", "rootwebarea", "page", None, &["2", "5"]),
        node("2", "section", "", None, &["3"]),
        node("3", "paragraph", "", None, &["4"]),
        node("4", "statictext", "Same text", None, &[]),
        node("5", "section", "", None, &["6"]),
        node("6", "paragraph", "", None, &["7"]),
        node("7", "statictext", "Same text", None, &[]),
    ];
    let (out, _) = run(&nodes);
    assert_eq!(
        count_exact(&out, "Same text"),
        2,
        "both paragraphs are distinct visible text: {out:#?}"
    );
}

/// A list item whose derivable text equals the list's context must still
/// print its text exactly once.
#[test]
fn list_item_text_equal_to_surroundings_survives_once() {
    let nodes = vec![
        node("1", "rootwebarea", "page", None, &["2"]),
        node("2", "list", "", None, &["3"]),
        node("3", "listitem", "Apple", None, &["4"]),
        node("4", "statictext", "Apple", None, &[]),
    ];
    let (out, _) = run(&nodes);
    assert_eq!(
        count_exact(&out, "Apple"),
        1,
        "the item prints Apple exactly once: {out:#?}"
    );
    assert!(all_text(&out).contains("Apple"), "{out:#?}");
}

/// A table row folds its cells into one line; a cell that repeats the header
/// text must not crash or vanish entirely.
#[test]
fn table_rows_survive_with_repeated_cell_text() {
    let nodes = vec![
        node("1", "rootwebarea", "page", None, &["2"]),
        node("2", "table", "", None, &["3", "7"]),
        node("3", "row", "", None, &["4", "5"]),
        node("4", "columnheader", "Name", None, &["6"]),
        node("6", "statictext", "Name", None, &[]),
        node("5", "columnheader", "Age", None, &[]),
        node("7", "row", "", None, &["8", "9"]),
        node("8", "cell", "Name", None, &["10"]),
        node("10", "statictext", "Name", None, &[]),
        node("9", "cell", "42", None, &[]),
    ];
    let (out, _) = run(&nodes);
    let text = all_text(&out);
    assert!(
        text.contains("Name"),
        "header and cell text survive: {out:#?}"
    );
    assert!(text.contains("Age"), "{out:#?}");
    assert!(text.contains("42"), "{out:#?}");
}

/// A link whose visible text equals its aria-derived name prints once, keeps
/// its action id, and the id resolves to the backend node.
#[test]
fn link_text_equal_to_name_keeps_one_line_and_a_working_id() {
    let nodes = vec![
        node("1", "rootwebarea", "page", None, &["2"]),
        node("2", "link", "Read more", Some(20), &["3"]),
        node("3", "statictext", "Read more", None, &[]),
    ];
    let (out, map) = run(&nodes);
    let links: Vec<&SemanticNode> = out.iter().filter(|n| n.role == "link").collect();
    assert_eq!(links.len(), 1, "exactly one link line: {out:#?}");
    let id = links[0].action_id.expect("link keeps an action id");
    assert_eq!(map.get(&id), Some(&20), "the id resolves to backend 20");
    assert_eq!(
        count_exact(&out, "Read more"),
        1,
        "the label prints once: {out:#?}"
    );
}

/// A button label beside a paragraph with the same text: both are visible and
/// distinct, so both survive (the button actionable, the paragraph as text).
#[test]
fn button_label_and_adjacent_paragraph_both_survive() {
    let nodes = vec![
        node("1", "rootwebarea", "page", None, &["2", "4"]),
        node("2", "button", "Submit", Some(7), &["3"]),
        node("3", "statictext", "Submit", None, &[]),
        node("4", "paragraph", "", None, &["5"]),
        node("5", "statictext", "Submit", None, &[]),
    ];
    let (out, map) = run(&nodes);
    let buttons: Vec<&SemanticNode> = out.iter().filter(|n| n.role == "button").collect();
    assert_eq!(buttons.len(), 1, "one button: {out:#?}");
    assert_eq!(
        buttons[0].action_id.and_then(|id| map.get(&id)),
        Some(&7),
        "button id resolves"
    );
    assert!(
        out.iter()
            .any(|n| n.role == "text" && n.name.trim() == "Submit"),
        "the paragraph text survives beside the button: {out:#?}"
    );
}

/// Two nested frames carrying the same text: separate subtrees, both survive.
#[test]
fn nested_frames_with_same_text_both_survive() {
    let nodes = vec![
        node("1", "rootwebarea", "page", None, &["2", "5"]),
        node("2", "iframe", "", None, &["3"]),
        node("3", "paragraph", "", None, &["4"]),
        node("4", "statictext", "Frame words", None, &[]),
        node("5", "iframe", "", None, &["6"]),
        node("6", "paragraph", "", None, &["7"]),
        node("7", "statictext", "Frame words", None, &[]),
    ];
    let (out, _) = run(&nodes);
    assert_eq!(
        count_exact(&out, "Frame words"),
        2,
        "each frame's text is distinct visible text: {out:#?}"
    );
}

/// Unicode the dedupe must not corrupt: RTL, emoji with a ZWJ, combining
/// marks, and CJK. Each must appear intact in the output.
#[test]
fn unicode_text_survives_intact() {
    let cases = [
        ("rtl", "مرحبا بالعالم"),
        (
            "emoji",
            "family \u{1F468}\u{200D}\u{1F469}\u{200D}\u{1F467}",
        ),
        ("combining", "e\u{0301}te\u{0301}"),
        ("cjk", "你好，世界"),
        ("zwj", "a\u{200D}b"),
    ];
    for (label, text) in cases {
        let nodes = vec![
            node("1", "rootwebarea", "page", None, &["2"]),
            node("2", "paragraph", "", None, &["3"]),
            node("3", "statictext", text, None, &[]),
        ];
        let (out, _) = run(&nodes);
        assert!(
            out.iter().any(|n| n.name.contains(text)),
            "{label} text {text:?} must survive intact: {out:#?}"
        );
    }
}

/// A page that is nothing but one duplicated line must not crash or empty out;
/// two sibling copies are two visible lines and both survive.
#[test]
fn page_of_one_duplicated_line_survives() {
    let nodes = vec![
        node("1", "rootwebarea", "page", None, &["2", "4"]),
        node("2", "paragraph", "", None, &["3"]),
        node("3", "statictext", "Only line", None, &[]),
        node("4", "paragraph", "", None, &["5"]),
        node("5", "statictext", "Only line", None, &[]),
    ];
    let (out, _) = run(&nodes);
    assert!(
        all_text(&out).contains("Only line"),
        "the line must not vanish: {out:#?}"
    );
    assert_eq!(count_exact(&out, "Only line"), 2, "{out:#?}");
}

/// Deeply nested lists where each level repeats the same word: the word must
/// remain present in the output, at least once, and never crash.
#[test]
fn deeply_nested_lists_repeating_a_word_keep_the_word() {
    let nodes = vec![
        node("1", "rootwebarea", "page", None, &["2"]),
        node("2", "list", "", None, &["3"]),
        node("3", "listitem", "word", None, &["4", "5"]),
        node("4", "statictext", "word", None, &[]),
        node("5", "list", "", None, &["6"]),
        node("6", "listitem", "word", None, &["7"]),
        node("7", "statictext", "word", None, &[]),
    ];
    let (out, _) = run(&nodes);
    assert!(
        all_text(&out).contains("word"),
        "the repeated word must survive: {out:#?}"
    );
}

// -------------------------------------------------- actionability under dedupe

/// Every actionable node that survives must keep an id, and every emitted id
/// must resolve in the action map. A dedupe that touched an action's own
/// label would break this.
#[test]
fn every_emitted_action_id_resolves() {
    let nodes = vec![
        node("1", "rootwebarea", "page", None, &["2", "3", "4"]),
        node("2", "button", "Save", Some(101), &["5"]),
        node("5", "statictext", "Save", None, &[]),
        node("3", "link", "Home", Some(102), &["6"]),
        node("6", "statictext", "Home", None, &[]),
        node("4", "textbox", "Email", Some(103), &[]),
    ];
    let (out, map) = run(&nodes);
    let mut ids = Vec::new();
    for n in &out {
        if let Some(id) = n.action_id {
            ids.push(id);
            assert!(
                map.contains_key(&id),
                "emitted id {id} must be in the action map: {out:#?}"
            );
            assert_ne!(
                map.get(&id),
                Some(&0),
                "id {id} must point at a real backend node"
            );
        }
    }
    assert!(ids.len() >= 3, "all three controls keep an id: {out:#?}");
}

/// With pruning off (the eval arm), the compressor emits every non-ignored
/// node; the dedupe must not run in that mode, so nothing is removed.
#[test]
fn no_prune_keeps_every_non_ignored_node() {
    let nodes = vec![
        node("1", "rootwebarea", "page", None, &["2"]),
        node("2", "paragraph", "", None, &["3"]),
        node("3", "statictext", "Alpha", None, &[]),
    ];
    let (out, _) = compress_with_options(
        &nodes,
        CompressOptions {
            prune: false,
            dedupe: true,
        },
    );
    assert!(
        all_text(&out).contains("Alpha"),
        "no-prune keeps the text: {out:#?}"
    );
}

/// The depth-based ancestor stack in the post-pass must attribute a text line
/// to its real parent, not to an earlier sibling's ancestor whose name happens
/// to contain the same words. Here section B's own container is dropped, so if
/// the stack mistakes section A's line for B's ancestor, B's distinct "Alpha"
/// disappears.
#[test]
fn a_dropped_container_does_not_steal_a_siblings_text() {
    let nodes = vec![
        node("root", "rootwebarea", "page", None, &["a", "b"]),
        // Section A prints a combined name.
        node("a", "paragraph", "", None, &["a1"]),
        node("a1", "statictext", "Alpha Beta", None, &[]),
        // Section B is a generic container that the renderer drops, but its
        // child text is real and distinct.
        node("b", "generic", "", None, &["b1"]),
        node("b1", "statictext", "Alpha", None, &[]),
    ];
    let (out, _) = run(&nodes);
    // The bug: section B's standalone "Alpha" was dropped because section A's
    // unrelated line "Alpha Beta" was mistaken for its ancestor. The distinct
    // line must survive on its own.
    assert!(
        out.iter().any(|n| n.name.trim() == "Alpha"),
        "section B's own 'Alpha' line must survive, not be folded into section A's \
         'Alpha Beta': {out:#?}"
    );
}

/// The `dedupe` A/B switch must change the output only by removing duplicate
/// lines: switching it off keeps every line that dedupe-on kept, and adds
/// nothing but repeats of an ancestor's text.
#[test]
fn the_dedupe_switch_only_removes_duplicates() {
    let nodes = vec![
        node("1", "rootwebarea", "page", None, &["2", "5"]),
        node("2", "paragraph", "", None, &["3"]),
        node("3", "statictext", "Hello world", None, &[]),
        // A button whose label repeats the paragraph, plus its own text child.
        node("5", "button", "Hello world", Some(9), &["6"]),
        node("6", "statictext", "Hello world", None, &[]),
    ];
    let off = compress_with_options(
        &nodes,
        CompressOptions {
            prune: true,
            dedupe: false,
        },
    )
    .0;
    let on = compress_with_options(
        &nodes,
        CompressOptions {
            prune: true,
            dedupe: true,
        },
    )
    .0;
    // Every line dedupe-on keeps must also be present with dedupe off.
    for kept in &on {
        assert!(
            off.iter()
                .any(|n| n.role == kept.role && n.name == kept.name),
            "dedupe-on kept {:?} {:?} that dedupe-off dropped",
            kept.role,
            kept.name
        );
    }
    // Dedupe-off has at least as many lines, and the extra ones are text that
    // an on-line already carries.
    assert!(off.len() >= on.len(), "off={} on={}", off.len(), on.len());
    for extra in off.iter().filter(|n| {
        n.action_id.is_none()
            && n.role == "text"
            && !on.iter().any(|k| k.role == n.role && k.name == n.name)
    }) {
        assert!(
            on.iter()
                .any(|k| !k.name.is_empty() && k.name.contains(extra.name.trim())),
            "the line dedupe removed ({:?}) is not carried by any kept line",
            extra.name
        );
    }
}

/// Pass 1.5 marks a StaticText as carried by an ancestor that derives its name
/// from it. If that ancestor is then dropped (a paragraph behind `none`
/// wrappers that never emits a line), the text is lost. This is the
/// github.com/torvalds/linux About-description shape.
#[test]
fn a_deriving_ancestor_that_is_dropped_does_not_lose_the_text() {
    let nodes = vec![
        node(
            "root",
            "rootwebarea",
            "GitHub - torvalds/linux: Linux kernel source tree",
            None,
            &["w"],
        ),
        node("w", "none", "", None, &["p"]),
        node("p", "paragraph", "", None, &["s"]),
        node("s", "statictext", "Linux kernel source tree", None, &[]),
    ];
    let (out, _) = run(&nodes);
    assert!(
        out.iter()
            .any(|n| n.name.contains("Linux kernel source tree")),
        "the description must survive even though its paragraph derives and drops: {out:#?}"
    );
}

// ------------------------------------------------- dedupe meets the targeting

/// Render with a `target`, the way `dump --target` and the MCP tree tools do.
fn render_targeted(nodes: &[AXNode], target: u32) -> String {
    let (out, _) = compress_with_options(
        nodes,
        CompressOptions {
            prune: true,
            dedupe: true,
        },
    );
    let options = SnapshotOptions {
        target: Some(target),
        ..SnapshotOptions::default()
    };
    render_with_options("page", "http://example.test/", &out, &options, None).text
}

/// The dedupe drops a text line because an ancestor's line carries those
/// words. `--target` renders one subtree plus one line per ancestor above it,
/// so the carrier has to still be in the payload: the target scope must never
/// inherit the dedupe's deletion without the line that justified it.
#[test]
fn a_target_keeps_the_text_its_ancestor_outside_the_target_carries() {
    let nodes = vec![
        node("1", "rootwebarea", "Shop page", None, &["2", "7"]),
        node("2", "list", "", None, &["3"]),
        // The list item derives its name from the text inside it, so the text
        // line is removed as a duplicate of this one.
        node("3", "listitem", "Apple", None, &["4", "5"]),
        node("4", "statictext", "Apple", None, &[]),
        node("5", "button", "Add", Some(1), &["6"]),
        node("6", "statictext", "Add", None, &[]),
        node("7", "paragraph", "", None, &["8"]),
        node("8", "statictext", "Something else entirely", None, &[]),
    ];
    let (full, _) = run(&nodes);
    assert!(
        !full
            .iter()
            .any(|n| n.role == "text" && n.name.trim() == "Apple"),
        "the fixture has to actually exercise the dedupe: {full:#?}"
    );
    let targeted = render_targeted(&nodes, 1);
    assert!(
        targeted.contains("Apple"),
        "the targeted subtree keeps the words its ancestor line carries: {targeted}"
    );
    assert!(
        targeted.contains("[1] Button") || targeted.contains("Button: \"Add\""),
        "the target's own line is rendered: {targeted}"
    );
    assert!(
        !targeted.contains("Something else entirely"),
        "the sibling outside the scope stays out: {targeted}"
    );
}

/// The same shape two levels up, with a dropped container in between: the
/// carrier is still an ancestor, so the targeted payload still carries it.
#[test]
fn a_target_keeps_text_carried_two_levels_up() {
    let nodes = vec![
        node("1", "rootwebarea", "page", None, &["2"]),
        node("2", "button", "Save the draft", Some(1), &["3"]),
        node("3", "generic", "", None, &["4"]),
        node("4", "none", "", None, &["5"]),
        node("5", "statictext", "draft", None, &[]),
        node("6", "paragraph", "", None, &["7"]),
        node("7", "statictext", "Unrelated footer", None, &[]),
    ];
    let targeted = render_targeted(&nodes, 1);
    assert!(
        targeted.contains("Save the draft"),
        "the carrier line is above the target and stays in scope: {targeted}"
    );
    assert!(
        !targeted.contains("Unrelated footer"),
        "the target scope excludes a sibling subtree: {targeted}"
    );
}

/// Dedupe inside two frames: each frame's own list item carries its own text,
/// and neither frame's line may be used to delete the other's.
#[test]
fn dedupe_across_frames_keeps_each_frames_text_once() {
    let nodes = vec![
        node("1", "rootwebarea", "page", None, &["2", "6"]),
        node("2", "iframe", "", None, &["3"]),
        node("3", "list", "", None, &["4"]),
        node("4", "listitem", "Apple", None, &["5"]),
        node("5", "statictext", "Apple", None, &[]),
        // Second frame, same shape, separate subtree.
        node("6", "iframe", "", None, &["7"]),
        node("7", "list", "", None, &["8"]),
        node("8", "listitem", "Apple", None, &["9"]),
        node("9", "statictext", "Apple", None, &[]),
    ];
    let (out, _) = run(&nodes);
    let carried = out.iter().filter(|n| n.name.contains("Apple")).count();
    assert_eq!(
        carried, 2,
        "one line per frame, and no frame's text folded into another: {out:#?}"
    );
    // And neither frame's content may disappear when the tree is deduped
    // against a title that happens to repeat it.
    let titled = vec![
        node("1", "rootwebarea", "Apple", None, &["2"]),
        node("2", "iframe", "", None, &["3"]),
        node("3", "statictext", "Apple", None, &[]),
    ];
    let (out, _) = run(&titled);
    assert!(
        out.iter().any(|n| n.name.contains("Apple")),
        "the title rule may drop its own line, not the frame's: {out:#?}"
    );
}

// ------------------------------------------- B1: a row-covered cell's text

/// A grid cell that holds an action never emits a line of its own: the row
/// line stands in for it, and that line is built with a bounded walk. Text
/// nested deeper than that walk reached was still marked carried by the
/// cell's *unbounded* derived name, so it vanished from the output entirely.
///
/// Regression for the reviewer's B1: `grid-d9` lost `Team lead since 2019`.
#[test]
fn deep_cell_text_behind_an_action_survives_the_row_line() {
    // Nine nested wrappers between the cell and the text, so the row line's
    // walk stops before reaching it.
    let mut tree = vec![node("1", "rootwebarea", "page", None, &["20"])];
    tree.push(node("20", "row", "", None, &["2"]));
    tree.push(node("2", "gridcell", "", None, &["3", "4"]));
    tree.push(node("3", "link", "Ana", Some(1), &[]));
    tree.push(node("4", "generic", "", None, &["5"]));
    for depth in 5..=13 {
        tree.push(node(
            &depth.to_string(),
            "generic",
            "",
            None,
            &[&(depth + 1).to_string()],
        ));
    }
    tree.push(node("14", "statictext", "Team lead since 2019", None, &[]));

    let (out, _) = run(&tree);
    assert_eq!(
        count_exact(&out, "Team lead since 2019"),
        1,
        "cell text nested past the row line's walk must still be emitted: {out:#?}"
    );
}

/// The shallow case must not regress in the other direction: when the row
/// line DOES carry the cell text, it must still be printed exactly once, not
/// twice. Dedupe exists to save these tokens.
#[test]
fn shallow_cell_text_is_carried_once_by_the_row_line() {
    let tree = vec![
        node("1", "rootwebarea", "page", None, &["2"]),
        node("2", "row", "", None, &["3", "4"]),
        node("3", "gridcell", "", None, &["5"]),
        node("4", "gridcell", "x", None, &[]),
        node("5", "statictext", "Alice", None, &[]),
    ];
    let (out, _) = run(&tree);
    let occurrences = all_text(&out).matches("Alice").count();
    assert_eq!(
        occurrences, 1,
        "text the row line already prints must not print again: {out:#?}"
    );
}

// ------------------------------------ B2: substrings and word coincidence

/// `Info` inside `Information` and `120` inside `1200` are different strings
/// to a reader. Substring carriage removed the shorter one and nothing else
/// printed it.
#[test]
fn a_substring_of_an_ancestor_name_is_not_a_duplicate() {
    let tree = vec![
        node("1", "rootwebarea", "page", None, &["2", "5"]),
        node("2", "group", "Information", None, &["3"]),
        node("3", "generic", "", None, &["4"]),
        node("4", "statictext", "Info", None, &[]),
        node("5", "dialog", "Total 1200 items", None, &["6"]),
        node("6", "generic", "", None, &["7"]),
        node("7", "statictext", "120", None, &[]),
    ];
    let (out, _) = run(&tree);
    // `count_exact`, not `contains`: the ancestor line "Group: Information"
    // itself contains "Info", so an inclusion check would pass even when the
    // standalone text line was deleted. That tautology is how this class of
    // loss stayed invisible.
    assert_eq!(
        count_exact(&out, "Info"),
        1,
        "a substring of an ancestor's name is not a duplicate of it: {out:#?}"
    );
    assert_eq!(
        count_exact(&out, "120"),
        1,
        "120 inside 1200 is a different string: {out:#?}"
    );
}

/// A word that merely coincides with an ancestor's word is still a distinct
/// visible string, and must survive.
#[test]
fn coincidental_word_carriage_keeps_the_code_token() {
    let tree = vec![
        node("1", "rootwebarea", "page", None, &["2"]),
        node(
            "2",
            "figure",
            "Markup for a table with a caption",
            None,
            &["3"],
        ),
        node("3", "code", "", None, &["4", "5"]),
        node("4", "statictext", "table", None, &[]),
        node("5", "statictext", "caption", None, &[]),
    ];
    let (out, _) = run(&tree);
    // Exact-line checks again: the caption line already contains both words.
    assert_eq!(
        count_exact(&out, "table"),
        1,
        "a code token coinciding with a caption word must survive: {out:#?}"
    );
    assert_eq!(
        count_exact(&out, "caption"),
        1,
        "a code token coinciding with a caption word must survive: {out:#?}"
    );
}

/// An exact duplicate still goes: the fix must not switch dedupe off.
#[test]
fn an_exact_ancestor_duplicate_is_still_removed() {
    let tree = vec![
        node("1", "rootwebarea", "page", None, &["2"]),
        node("2", "heading", "Release notes", None, &["3"]),
        node("3", "statictext", "Release notes", None, &[]),
    ];
    let (out, _) = run(&tree);
    let occurrences = all_text(&out).matches("Release notes").count();
    assert_eq!(
        occurrences, 1,
        "an exact duplicate must still be removed: {out:#?}"
    );
}
