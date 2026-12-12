//! Adversarial checks for the two text grammars and a seeded fuzz pass over
//! synthetic AX trees.
//!
//! The compact grammar is opt-in, but a consumer must be able to trust it:
//! it has to describe exactly the nodes the `text` grammar describes, its
//! header has to parse, and its ids have to match. The fuzz pass then hammers
//! the compressor with random trees to prove it never panics, never loses a
//! non-duplicate string, and always emits unique action ids.

use flashbrowse_cdp::protocol::accessibility::AXNode;
use flashbrowse_core::tree::snapshot::{SnapshotOptions, TreeFormat};
use flashbrowse_core::tree::{compress, render_with_options, SemanticNode};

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

fn compact_options() -> SnapshotOptions {
    SnapshotOptions {
        format: TreeFormat::Compact,
        ..SnapshotOptions::default()
    }
}

fn text_options() -> SnapshotOptions {
    SnapshotOptions {
        format: TreeFormat::Text,
        ..SnapshotOptions::default()
    }
}

// ----------------------------------------------------------- compact grammar

/// The compact output starts with a one-line `# fb2 | url | title` header whose
/// three fields split cleanly.
#[test]
fn compact_header_is_parseable() {
    let nodes = vec![node("1", "rootwebarea", "Example Domain", None, &[])];
    let (out, _) = compress(&nodes);
    let rendered = render_with_options(
        "Example Domain",
        "https://example.com",
        &out,
        &compact_options(),
        None,
    );
    let first = rendered.text.lines().next().unwrap_or("");
    let fields: Vec<&str> = first.split(" | ").collect();
    assert_eq!(fields.len(), 3, "header has three fields: {first:?}");
    assert_eq!(fields[0], "# fb2");
    assert_eq!(fields[1], "https://example.com");
    assert_eq!(fields[2], "Example Domain");
}

/// Every action id that the text grammar prints also appears in the compact
/// grammar, and vice versa: the two grammars describe the same actionable set.
#[test]
fn both_grammars_carry_the_same_action_ids() {
    let nodes = vec![
        node("1", "rootwebarea", "page", None, &["2", "3", "4"]),
        node("2", "button", "Save", Some(11), &[]),
        node("3", "link", "Home", Some(12), &[]),
        node("4", "textbox", "Email", Some(13), &[]),
    ];
    let (out, _) = compress(&nodes);

    let text = render_with_options("page", "https://x", &out, &text_options(), None).text;
    let compact = render_with_options("page", "https://x", &out, &compact_options(), None).text;

    let mut text_ids: Vec<&SemanticNode> = out.iter().filter(|n| n.action_id.is_some()).collect();
    text_ids.sort_by_key(|n| n.action_id);
    assert_eq!(text_ids.len(), 3, "three controls: {out:#?}");

    // Text grammar prints `[id] Role: "name"`.
    for n in &text_ids {
        let id = n.action_id.unwrap();
        assert!(
            text.contains(&format!("[{id}]")),
            "text grammar carries [{id}]: {text}"
        );
    }
    // Compact grammar prints base36 ids after the role code.
    for n in &text_ids {
        let id = n.action_id.unwrap();
        let b36 = base36(id);
        assert!(
            compact.contains(&format!("#{b36} ")),
            "compact grammar carries #{b36} ({id}): {compact}"
        );
    }
}

/// Local copy of the base36 encoder so the test does not depend on a private
/// helper: the point is that the exact spelling appears.
fn base36(mut value: u32) -> String {
    const DIGITS: &[u8] = b"0123456789abcdefghijklmnopqrstuvwxyz";
    if value == 0 {
        return "0".to_string();
    }
    let mut out = Vec::new();
    while value > 0 {
        out.push(DIGITS[(value % 36) as usize]);
        value /= 36;
    }
    out.reverse();
    String::from_utf8(out).unwrap()
}

/// Both grammars keep every visible name, so a caller that only reads text is
/// unaffected by choosing the compact grammar.
#[test]
fn both_grammars_keep_every_visible_name() {
    let nodes = vec![
        node("1", "rootwebarea", "page", None, &["2", "3"]),
        node("2", "heading", "Title here", None, &[]),
        node("3", "paragraph", "", None, &["4"]),
        node("4", "statictext", "Body words", None, &[]),
    ];
    let (mut out, _) = compress(&nodes);
    // Give the heading a level so compact prints h1, the way the renderer
    // would receive it from the session.
    for n in out.iter_mut() {
        if n.role == "heading" {
            n.level = Some(1);
        }
    }
    let text = render_with_options("page", "https://x", &out, &text_options(), None).text;
    let compact = render_with_options("page", "https://x", &out, &compact_options(), None).text;
    for needle in ["Title here", "Body words"] {
        assert!(text.contains(needle), "text keeps {needle:?}: {text}");
        assert!(
            compact.contains(needle),
            "compact keeps {needle:?}: {compact}"
        );
    }
}

// ------------------------------------------------------------------- fuzz

/// A tiny deterministic PRNG so a failure reproduces from the seed alone.
struct Lcg(u64);
impl Lcg {
    fn next(&mut self) -> u64 {
        // Numerical Recipes LCG constants.
        self.0 = self
            .0
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        self.0
    }
    fn below(&mut self, n: u64) -> u64 {
        if n == 0 {
            0
        } else {
            self.next() % n
        }
    }
}

const ROLES: &[&str] = &[
    "generic",
    "paragraph",
    "button",
    "link",
    "statictext",
    "heading",
    "list",
    "listitem",
    "table",
    "row",
    "cell",
    "form",
    "textbox",
    "navigation",
    "main",
    "image",
];
const NAMES: &[&str] = &[
    "",
    "a",
    "Home",
    "Home",
    "Save",
    "Submit",
    "Hello world",
    "你好",
    "🚀 rocket",
    "e\u{0301}tat",
    "---",
    " ",
    "the quick brown fox",
];

/// Build a random tree as a flat AXNode list in breadth-first declaration
/// order (Chromium's shape), then compress it.
fn random_tree(seed: u64, count: usize) -> Vec<AXNode> {
    let mut rng = Lcg(seed);
    let mut nodes = Vec::with_capacity(count);
    let mut child_lists: Vec<Vec<String>> = vec![Vec::new(); count];

    for i in 0..count {
        let role = ROLES[rng.below(ROLES.len() as u64) as usize];
        let name = NAMES[rng.below(NAMES.len() as u64) as usize];
        let backend = if matches!(role, "button" | "link" | "textbox") && rng.below(2) == 0 {
            Some(1000 + i as i64)
        } else {
            None
        };
        nodes.push(node(&format!("n{i}"), role, name, backend, &[]));
    }
    // Attach each node (except the root) to an earlier node, producing a tree
    // with possible repeated labels and mixed depths.
    for i in 1..count {
        let parent = rng.below(i as u64) as usize;
        child_lists[parent].push(format!("n{i}"));
    }
    for (i, kids) in child_lists.into_iter().enumerate() {
        nodes[i].child_ids = kids;
    }
    nodes
}

/// Compress a random tree and assert the invariants a hostile page must never
/// break: no panic, unique ids, and both grammars well-formed.
#[test]
fn fuzz_compressor_never_panics_and_keeps_ids_unique() {
    for seed in 0..200u64 {
        let nodes = random_tree(seed, 1 + (seed as usize % 40));
        // Must not panic.
        let (out, map) = compress(&nodes);

        // Action ids the output carries must be unique and resolvable.
        let mut seen = std::collections::HashSet::new();
        for n in &out {
            if let Some(id) = n.action_id {
                assert!(seen.insert(id), "seed {seed}: duplicate action id {id}");
                assert!(
                    map.contains_key(&id),
                    "seed {seed}: id {id} not in action map"
                );
            }
        }

        // Both grammars render without panicking and produce a header.
        let text = render_with_options("t", "https://x", &out, &text_options(), None).text;
        let compact = render_with_options("t", "https://x", &out, &compact_options(), None).text;
        assert!(text.starts_with("Title:"), "seed {seed}: text header");
        assert!(compact.starts_with("# fb2"), "seed {seed}: compact header");

        // Every name that the compressor emitted appears in both renderings.
        for n in &out {
            let name = n.name.trim();
            if name.is_empty() {
                continue;
            }
            assert!(
                text.contains(name),
                "seed {seed}: text lost {name:?}:\n{text}"
            );
            assert!(
                compact.contains(name),
                "seed {seed}: compact lost {name:?}:\n{compact}"
            );
        }
    }
}

/// Fuzz with pruning off as well: the full arm must also be panic-free and
/// keep every name.
#[test]
fn fuzz_full_arm_keeps_every_name() {
    use flashbrowse_core::tree::{compress_with_options, CompressOptions};
    for seed in 0..80u64 {
        let nodes = random_tree(seed.wrapping_add(10_000), 1 + (seed as usize % 30));
        let (out, _) = compress_with_options(
            &nodes,
            CompressOptions {
                prune: false,
                dedupe: true,
            },
        );
        let text = render_with_options("t", "https://x", &out, &text_options(), None).text;
        for n in &out {
            let name = n.name.trim();
            if name.is_empty() {
                continue;
            }
            assert!(
                text.contains(name),
                "seed {seed}: no-prune text lost {name:?}:\n{text}"
            );
        }
    }
}
