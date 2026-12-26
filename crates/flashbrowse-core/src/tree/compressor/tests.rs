use flashbrowse_cdp::protocol::accessibility::{AXNode, AXProperty, AXValue};

use super::{compress, compress_with_options, CompressOptions};

fn val(s: &str) -> AXValue {
    AXValue {
        type_: Some("ComputedString".to_string()),
        value: Some(serde_json::Value::String(s.to_string())),
    }
}
fn role(s: &str) -> AXValue {
    AXValue {
        type_: Some("RoleValue".to_string()),
        value: Some(serde_json::Value::String(s.to_string())),
    }
}
fn node(id: &str, role_s: &str, name: &str, backend: Option<i64>) -> AXNode {
    AXNode {
        node_id: id.to_string(),
        ignored: false,
        role: Some(role(role_s)),
        name: Some(val(name)),
        value: None,
        backend_node_id: backend,
        child_ids: vec![],
        ignored_reasons: None,
        properties: None,
    }
}
fn with_children(mut n: AXNode, children: &[&str]) -> AXNode {
    n.child_ids = children.iter().map(|s| s.to_string()).collect();
    n
}

/// An unnamed form is a landmark in some Chromium builds and not in others,
/// so the tree must not depend on which build ran.
#[test]
fn an_unnamed_form_landmark_is_dropped_and_its_text_survives() {
    let nodes = vec![
        with_children(node("1", "rootwebarea", "page", None), &["2", "3"]),
        with_children(node("2", "form", "", Some(11)), &["4"]),
        node("4", "statictext", "Name", None),
        with_children(node("3", "form", "Search", Some(12)), &["5"]),
        node("5", "statictext", "Query", None),
    ];
    let (out, _map) = compress(&nodes);
    let forms = out.iter().filter(|n| n.role == "form").count();
    assert_eq!(forms, 1, "only the named form survives: {out:?}");
    assert!(
        out.iter().any(|n| n.name == "Name"),
        "the text inside the dropped form must survive: {out:?}"
    );
}

#[test]
fn cyclic_or_duplicate_links_preserve_non_ignored_text() {
    let input = serde_json::json!([
        {"nodeId":"1","ignored":false,"role":{"value":"button"},"name":{"value":"First"},"childIds":["2"],"backendDOMNodeId":3},
        {"nodeId":"2","ignored":false,"role":{"value":"button"},"name":{"value":"Second"},"childIds":["1"],"backendDOMNodeId":4}
    ]);
    let mut input: Vec<AXNode> = serde_json::from_value(input).unwrap();
    let (out, actions) = compress(&input);
    assert_eq!(
        out.iter()
            .skip(1)
            .map(|node| node.name.as_str())
            .collect::<Vec<_>>(),
        ["First", "Second"]
    );
    assert!(
        out[0].name.contains("no action ids"),
        "a cyclic tree falls back and must warn"
    );
    assert!(actions.is_empty());
    input[1].node_id = input[0].node_id.clone();
    let (out, actions) = compress(&input);
    assert_eq!(out.len(), 3, "fallback adds an informational note node");
    assert!(
        out[0].name.contains("no action ids"),
        "fallback must warn that the tree is not actionable"
    );
    assert!(actions.is_empty());
}

/// A duplicate `nodeId` on layout noise must not drop every action ID.
///
/// Chromium repeats `nodeId` values for `InlineTextBox` nodes, which carry no
/// `backendDOMNodeId`, no children, and are dropped by the pruned renderer
/// anyway. The old check treated any repeat as a corrupt tree and fell back to
/// `render_unlinked_nodes`, which emits no action IDs at all, so a real page
/// (`the-internet.herokuapp.com/dropdown`) rendered with zero numbered
/// elements and `browser_act` could not run. This locks the narrow behaviour:
/// duplicates among nodes that cannot render are tolerated.
#[test]
fn duplicate_inlinetextbox_ids_do_not_discard_action_ids() {
    let button = node("1", "button", "Press", Some(7));
    // Two InlineTextBox nodes sharing one id, exactly as Chromium sends them.
    let noise_a = node("2", "inlinetextbox", "Press", None);
    let noise_b = node("2", "inlinetextbox", "Press", None);
    let (out, actions) = compress(&[button, noise_a, noise_b]);

    assert!(
        !actions.is_empty(),
        "the actionable button must still receive an action id"
    );
    assert_eq!(
        out.iter()
            .filter(|n| n.action_id.is_some())
            .map(|n| n.name.as_str())
            .collect::<Vec<_>>(),
        ["Press"],
        "only the button is actionable; InlineTextBox never renders"
    );
    assert!(
        out.iter().all(|n| n.role != "inlinetextbox"),
        "InlineTextBox is layout noise and must not render"
    );
}

/// A duplicate id between two nodes that CAN render is still fatal.
///
/// This is the guard that the fix is narrow. Two buttons sharing an id make
/// ownership genuinely ambiguous, so the tree must still fall back rather than
/// guess which node an id would address.
#[test]
fn duplicate_ids_between_rendering_nodes_still_fall_back() {
    let a = node("1", "button", "First", Some(3));
    let b = node("1", "button", "Second", Some(4));
    let (out, actions) = compress(&[a, b]);
    assert_eq!(out.len(), 3, "fallback adds an informational note node");
    assert!(
        actions.is_empty(),
        "an ambiguous duplicate must not invent action ids"
    );
}

/// Full mode renders `InlineTextBox`, so a duplicate there IS fatal.
///
/// The tolerance is intentionally scoped to pruned mode, where `InlineTextBox`
/// is dropped unconditionally. `--no-prune` emits every non-ignored node, so
/// two of them sharing an id make output ownership ambiguous and the fallback
/// must still apply. This is the guard that the fix did not widen the tolerance
/// beyond the mode where it is safe.
#[test]
fn full_mode_still_bails_on_duplicate_inlinetextbox() {
    let button = node("1", "button", "Press", Some(7));
    let noise_a = node("2", "inlinetextbox", "Press", None);
    let noise_b = node("2", "inlinetextbox", "Press", None);
    let input = vec![button, noise_a, noise_b];

    let (_, pruned_actions) = compress_with_options(
        &input,
        CompressOptions {
            prune: true,
            dedupe: true,
        },
    );
    assert!(
        !pruned_actions.is_empty(),
        "pruned mode drops InlineTextBox, so the duplicate is harmless"
    );

    let (_, full_actions) = compress_with_options(
        &input,
        CompressOptions {
            prune: false,
            dedupe: true,
        },
    );
    assert!(
        full_actions.is_empty(),
        "full mode renders InlineTextBox, so the duplicate must still bail"
    );
}

/// A duplicate id where only one side is ignored is still fatal.
///
/// An `ignored` node is not rendered, but a visible node sharing its id means
/// the parent/child links cannot be trusted, so the fallback still applies.
#[test]
fn duplicate_id_with_a_visible_node_still_falls_back() {
    let visible = node("1", "button", "Press", Some(3));
    let mut hidden = node("1", "generic", "X", None);
    hidden.ignored = true;
    let (out, actions) = compress(&[visible, hidden]);
    assert_eq!(out.len(), 2, "fallback adds an informational note node");
    assert!(
        actions.is_empty(),
        "a collision with a rendered node must still bail"
    );
}

#[test]
fn text_inside_a_dropped_layout_cell_survives() {
    // Hacker News footer: the LayoutTableCell's name is the concatenation
    // of its children and the cell itself is dropped, so its StaticText
    // child is NOT a duplicate. Treating it as one lost "Search:".
    let cell = with_children(
        node("1", "layouttablecell", "Guidelines | Search:", Some(1)),
        &["2", "3"],
    );
    let link = with_children(node("2", "link", "Guidelines", Some(2)), &["4"]);
    let label = node("3", "statictext", "Search:", None);
    let link_text = node("4", "statictext", "Guidelines", None);
    let (out, _) = compress(&[cell, link, label, link_text]);
    let names: Vec<&str> = out.iter().map(|n| n.name.as_str()).collect();
    assert!(names.contains(&"Search:"), "label dropped: {names:?}");
    assert_eq!(
        names.iter().filter(|n| **n == "Guidelines").count(),
        1,
        "link text duplicated: {names:?}"
    );
}

#[test]
fn full_tree_is_a_superset_of_pruned_nodes() {
    let cell = with_children(
        node("1", "layouttablecell", "Guidelines | Search:", Some(1)),
        &["2", "3"],
    );
    let link = with_children(node("2", "link", "Guidelines", Some(2)), &["4"]);
    let label = node("3", "statictext", "Search:", None);
    let link_text = node("4", "statictext", "Guidelines", None);
    let nodes = [cell, link, label, link_text];
    let (pruned, _) = super::compress_pruned(&nodes, true);
    let (full, _) = super::compress_full(&nodes);
    assert!(
        full.len() >= pruned.len(),
        "full={} pruned={}",
        full.len(),
        pruned.len()
    );
}

#[test]
fn slider_and_spinbutton_render_their_value() {
    let mut slider = node("1", "slider", "Zoom", Some(1));
    slider.value = Some(val("50"));
    let mut spin = node("2", "spinbutton", "Quantity", Some(2));
    spin.value = Some(val("3"));
    let (out, map) = compress(&[slider, spin]);
    assert_eq!(map.len(), 2, "both controls are actionable");
    assert!(out[0].extras.contains(&"value=\"50\"".to_string()));
    assert!(out[1].extras.contains(&"value=\"3\"".to_string()));
}

#[test]
fn prune_ignored_and_empty_structural() {
    let nodes = vec![
        AXNode {
            node_id: "1".to_string(),
            ignored: true,
            role: Some(role("button")),
            name: Some(val("X")),
            value: None,
            backend_node_id: Some(1),
            child_ids: vec![],
            ignored_reasons: None,
            properties: None,
        },
        node("2", "generic", "", None),
        node("3", "button", "Submit", Some(10)),
    ];
    let (out, map) = compress(&nodes);
    assert_eq!(out.len(), 1);
    assert_eq!(out[0].action_id, Some(1));
    assert_eq!(map.get(&1), Some(&10));
}

#[test]
fn assigns_sequential_ids_depth_first() {
    let nodes = vec![
        node("1", "link", "Home", Some(1)),
        node("2", "button", "Go", Some(2)),
        node("3", "heading", "Hi", None),
    ];
    let (out, map) = compress(&nodes);
    assert_eq!(out[0].action_id, Some(1));
    assert_eq!(out[1].action_id, Some(2));
    assert_eq!(out[2].action_id, None);
    assert_eq!(out[2].role, "heading");
    assert_eq!(map.len(), 2);
}

#[test]
fn unnumbered_without_backend() {
    let nodes = vec![node("1", "button", "Orphan", None)];
    let (out, map) = compress(&nodes);
    assert!(out[0].action_id.is_none());
    assert!(map.is_empty());
}

#[test]
fn heading_level_read_from_properties() {
    let mut h3 = node("1", "heading", "Three", None);
    h3.properties = Some(vec![AXProperty {
        name: "level".to_string(),
        value: Some(AXValue {
            type_: Some("integer".to_string()),
            value: Some(serde_json::Value::from(3)),
        }),
    }]);
    let (out, _) = compress(&[h3]);
    assert_eq!(out[0].level, Some(3));
}

#[test]
fn heading_text_not_duplicated_by_statictext() {
    let nodes = vec![
        with_children(node("1", "heading", "Three", None), &["2"]),
        node("2", "statictext", "Three", Some(5)),
    ];
    let (out, _) = compress(&nodes);
    assert_eq!(out.len(), 1, "statictext dupe must be dropped");
    assert_eq!(out[0].role, "heading");
    assert_eq!(out[0].name, "Three");
}

#[test]
fn input_value_is_reported() {
    let mut tb = node("1", "textbox", "Name", Some(9));
    tb.value = Some(val("oldv"));
    let (out, _) = compress(&[tb]);
    assert!(out[0].extras.iter().any(|e| e == "value=\"oldv\""));
}

#[test]
fn input_value_still_suppresses_duplicate_statictext() {
    let mut tb = node("1", "textbox", "Name", Some(9));
    tb.value = Some(val("Ada"));
    let nodes = vec![
        with_children(tb, &["2"]),
        node("2", "statictext", "Ada", None),
    ];
    let (out, _) = compress(&nodes);
    let names: Vec<&str> = out.iter().map(|n| n.name.as_str()).collect();
    assert_eq!(names, ["Name"], "no duplicate text line: {names:?}");
    assert!(out[0].extras.iter().any(|e| e == "value=\"Ada\""));
    assert!(
        !out.iter()
            .any(|n| n.role == "text" && n.name.contains("Ada")),
        "the value line already carries the text: {names:?}"
    );
}

/// Chromium sets `value` on a contenteditable container's generic node, but
/// only input-like roles render it. Treating the unrendered value as a
/// duplicate dropped the editor's only visible text from the tree.
#[test]
fn generic_value_does_not_hide_editable_text() {
    let mut editor = node("2", "generic", "", Some(12));
    editor.value = Some(val("seed text"));
    let nodes = vec![
        with_children(node("1", "rootwebarea", "editable", None), &["2"]),
        with_children(editor, &["3"]),
        node("3", "statictext", "seed text", None),
    ];
    let (out, _) = compress(&nodes);
    let names: Vec<&str> = out.iter().map(|n| n.name.as_str()).collect();
    assert!(
        names.contains(&"seed text"),
        "editable text must survive: {names:?}"
    );
    assert_eq!(
        names
            .iter()
            .filter(|name| name.contains("seed text"))
            .count(),
        1,
        "the text must be emitted exactly once: {names:?}"
    );
}

#[test]
fn table_row_keeps_cell_text() {
    // table > rowgroup > row > cell > statictext
    let nodes = vec![
        with_children(node("1", "table", "", None), &["2"]),
        with_children(node("2", "rowgroup", "", None), &["3"]),
        with_children(node("3", "row", "", None), &["4", "6"]),
        with_children(node("4", "cell", "alpha", None), &["5"]),
        node("5", "statictext", "alpha", None),
        with_children(node("6", "cell", "ok", None), &["7"]),
        node("7", "statictext", "ok", None),
    ];
    let (out, _) = compress(&nodes);
    let row = out
        .iter()
        .find(|n| n.role == "row")
        .expect("the row must be emitted");
    assert_eq!(row.name, "alpha | ok");
    // The cell text must NOT be dropped, and must NOT be duplicated.
    let text: Vec<&str> = out.iter().map(|n| n.name.as_str()).collect();
    assert_eq!(text.iter().filter(|t| t.contains("alpha")).count(), 1);
}

#[test]
fn table_row_keeps_text_when_cell_has_no_name() {
    // A cell whose accessible name is empty but which owns the text.
    let nodes = vec![
        with_children(node("1", "table", "", None), &["2"]),
        with_children(node("2", "row", "", None), &["3"]),
        with_children(node("3", "cell", "", None), &["4"]),
        node("4", "statictext", "gamma", None),
    ];
    let (out, _) = compress(&nodes);
    let row = out.iter().find(|n| n.role == "row").expect("row");
    assert_eq!(row.name, "gamma");
}

#[test]
fn list_item_keeps_its_text() {
    // list > listitem > statictext
    let nodes = vec![
        with_children(node("1", "list", "", None), &["2"]),
        with_children(node("2", "listitem", "", None), &["3"]),
        node("3", "statictext", "Plain item", None),
    ];
    let (out, _) = compress(&nodes);
    assert!(
        out.iter().any(|n| n.name == "Plain item"),
        "list item text must survive: {:?}",
        out.iter().map(|n| &n.name).collect::<Vec<_>>()
    );
}

#[test]
fn output_is_in_document_order() {
    // Chromium returns the AX tree breadth-first, so the raw array is
    // [parent, childA, childB, grandchildA, grandchildB]. Reading the
    // raw order would put "First" before "Second" only by accident;
    // the tree says First comes first, and so must the output.
    let nodes = vec![
        with_children(node("1", "generic", "", None), &["2", "3"]),
        with_children(node("2", "heading", "First", None), &["4"]),
        with_children(node("3", "heading", "Second", None), &["5"]),
        node("4", "statictext", "First", None),
        node("5", "statictext", "Second", None),
    ];
    let (out, _) = compress(&nodes);
    let names: Vec<&str> = out.iter().map(|n| n.name.as_str()).collect();
    let first = names.iter().position(|n| *n == "First").expect("First");
    let second = names.iter().position(|n| *n == "Second").expect("Second");
    assert!(first < second, "document order broken: {names:?}");
}

#[test]
fn actionable_descendant_is_not_duplicated_in_parent_text() {
    // A list item containing a link: the link renders itself with an
    // action ID, so the list item must not repeat its text.
    let nodes = vec![
        with_children(node("1", "list", "", None), &["2"]),
        with_children(node("2", "listitem", "", None), &["3"]),
        with_children(node("3", "link", "Linked item", Some(42)), &["4"]),
        node("4", "statictext", "Linked item", None),
    ];
    let (out, map) = compress(&nodes);
    assert_eq!(map.get(&1), Some(&42));
    let link_lines = out.iter().filter(|n| n.action_id.is_some()).count();
    assert_eq!(link_lines, 1);
    // The link text must appear exactly once in the whole output.
    let occurrences = out
        .iter()
        .filter(|n| n.name.contains("Linked item"))
        .count();
    assert_eq!(occurrences, 1, "link text duplicated: {out:?}");
}

#[test]
fn a_listbox_gets_an_action_id_so_a_custom_dropdown_can_be_opened() {
    // A page that builds its own dropdown instead of using a select: the
    // accessibility tree exposes a listbox, and the options behind it only
    // enter the tree once the control is opened. Without an action ID the
    // caller cannot open it.
    let nodes = vec![
        with_children(node("1", "generic", "", None), &["2"]),
        with_children(node("2", "listbox", "Language (English)", Some(20)), &["3"]),
        node("3", "statictext", "Language (English)", None),
    ];
    let (out, map) = compress(&nodes);
    assert_eq!(map.get(&1), Some(&20), "the listbox has no action id");
    assert_eq!(out[0].action_id, Some(1));
    assert_eq!(out[0].role, "listbox");
}

#[test]
fn clickable_non_aria_div_gets_action_id_without_duplicating_text_or_wrapping_buttons() {
    let mut clickable_div = node("2", "generic", "", Some(20));
    clickable_div.properties = Some(vec![AXProperty {
        name: "clickable".to_string(),
        value: Some(AXValue {
            type_: Some("boolean".to_string()),
            value: Some(serde_json::Value::Bool(true)),
        }),
    }]);
    let mut wrapper_div = node("4", "generic", "", Some(40));
    wrapper_div.properties = Some(vec![AXProperty {
        name: "clickable".to_string(),
        value: Some(AXValue {
            type_: Some("boolean".to_string()),
            value: Some(serde_json::Value::Bool(true)),
        }),
    }]);
    let nodes = vec![
        with_children(node("1", "generic", "", None), &["2", "4"]),
        with_children(clickable_div, &["3"]),
        node("3", "statictext", "Custom Div", None),
        with_children(wrapper_div, &["5"]),
        with_children(node("5", "button", "Real Button", Some(50)), &["6"]),
        node("6", "statictext", "Real Button", None),
    ];
    let (out, map) = compress(&nodes);
    assert_eq!(map.get(&1), Some(&20));
    assert_eq!(map.get(&2), Some(&50));
    assert_eq!(map.len(), 2, "wrapper div must not duplicate button action");
    assert_eq!(
        out.len(),
        2,
        "child statictext must not be duplicated: {out:?}"
    );
    assert_eq!(out[0].action_id, Some(1));
    assert_eq!(out[0].role, "clickable");
    assert_eq!(out[0].name, "Custom Div");
    assert_eq!(out[1].action_id, Some(2));
    assert_eq!(out[1].role, "button");
    assert_eq!(out[1].name, "Real Button");
}

#[test]
fn paragraph_text_after_many_links_survives() {
    // <p>Visit <a>L1</a>, ... <a>L6</a> and TAILWORD here.</p>
    // The paragraph's StaticText children are suppressed as duplicates of
    // the paragraph's derived name, so that name must hold ALL of them.
    // A cap on the derived text dropped everything after the sixth run.
    let mut nodes = Vec::new();
    let mut kids: Vec<String> = Vec::new();
    let mut rest = Vec::new();
    let mut next = 2;
    let text = |t: &str, kids: &mut Vec<String>, rest: &mut Vec<AXNode>, next: &mut i32| {
        let id = next.to_string();
        *next += 1;
        kids.push(id.clone());
        rest.push(node(&id, "statictext", t, None));
    };
    text("Visit ", &mut kids, &mut rest, &mut next);
    for i in 1..=6 {
        let link_id = next.to_string();
        let text_id = (next + 1).to_string();
        next += 2;
        kids.push(link_id.clone());
        let label = format!("L{i}");
        rest.push(with_children(
            node(&link_id, "link", &label, Some(i64::from(i))),
            &[text_id.as_str()],
        ));
        rest.push(node(&text_id, "statictext", &label, None));
        let sep = if i < 6 { ", " } else { " and TAILWORD here." };
        text(sep, &mut kids, &mut rest, &mut next);
    }
    let kid_refs: Vec<&str> = kids.iter().map(String::as_str).collect();
    nodes.push(with_children(node("1", "paragraph", "", None), &kid_refs));
    nodes.extend(rest);

    let (out, map) = compress(&nodes);
    assert_eq!(map.len(), 6);
    let para = out
        .iter()
        .find(|n| n.node_id == "1")
        .unwrap_or_else(|| panic!("paragraph missing: {out:?}"));
    assert!(
        para.name.contains("and TAILWORD here."),
        "tail text dropped: {:?}",
        para.name
    );
    assert!(para.name.starts_with("Visit"), "{:?}", para.name);
}

#[test]
fn a_node_with_many_direct_text_runs_keeps_every_run() {
    // A node with thousands of direct `StaticText` children must keep all of
    // them: the compressor suppresses those children as duplicates of the
    // name it derives for the node, so the name is their only copy. The
    // membership lookup during the walk has to stay constant time, or such a
    // node turns the walk into a quadratic scan.
    const RUNS: usize = 5000;
    let mut nodes = Vec::with_capacity(RUNS + 1);
    let mut kids: Vec<String> = Vec::with_capacity(RUNS);
    for i in 0..RUNS {
        let id = (i + 2).to_string();
        kids.push(id.clone());
        nodes.push(node(&id, "statictext", &format!("run{i}"), None));
    }
    let kid_refs: Vec<&str> = kids.iter().map(String::as_str).collect();
    nodes.push(with_children(node("1", "paragraph", "", None), &kid_refs));

    let (out, _map) = compress(&nodes);
    let para = out
        .iter()
        .find(|n| n.node_id == "1")
        .unwrap_or_else(|| panic!("paragraph missing: {out:?}"));
    assert!(
        para.name.contains("run0 ") && para.name.contains(&format!("run{}", RUNS - 1)),
        "direct text runs dropped: {:?}",
        para.name
    );
}

#[test]
fn text_deeper_than_the_name_limit_is_kept_as_its_own_node() {
    // The name of a node carries at most a few runs of text that is not a
    // direct child. The rest must not disappear: a `StaticText` child is
    // only suppressed when the name of an ancestor already holds its text,
    // so a run the name does not hold is rendered on its own.
    const RUNS: usize = 10;
    let mut nodes = Vec::with_capacity(RUNS + 3);
    let mut runs: Vec<String> = Vec::with_capacity(RUNS);
    let mut inner: Vec<String> = Vec::with_capacity(RUNS);
    for i in 0..RUNS {
        let id = (i + 3).to_string();
        inner.push(id.clone());
        runs.push(format!("deep{i}"));
        nodes.push(node(&id, "statictext", &format!("deep{i}"), None));
    }
    let inner_refs: Vec<&str> = inner.iter().map(String::as_str).collect();
    // A container holds the runs, the container is the child of the node
    // whose name is derived, so the runs are text of a descendant.
    nodes.push(with_children(node("2", "generic", "", None), &inner_refs));
    nodes.push(with_children(node("1", "paragraph", "", None), &["2"]));

    let (out, _map) = compress(&nodes);
    let rendered: String = out
        .iter()
        .map(|n| format!("{} {}\n", n.role, n.name))
        .collect();
    for run in &runs {
        assert!(
            rendered.contains(run.as_str()),
            "text {run} dropped:\n{rendered}"
        );
    }
}

#[test]
fn a_color_input_gets_an_action_id() {
    // Chromium reports a colour input with the internal role ColorWell.
    let input = node("1", "ColorWell", "", Some(10));
    let (out, map) = compress(&[input]);
    assert_eq!(map.len(), 1, "the colour input must be actionable");
    assert_eq!(out.len(), 1);
    assert_eq!(out[0].role, "color");
    assert!(out[0].action_id.is_some());
}

#[test]
fn a_file_input_is_told_apart_from_an_ordinary_button() {
    // The tree cannot tell a file input from a button, so the page is
    // asked and the answer is carried on the node.
    let mut file = node("1", "button", "Choose File", Some(10));
    file.properties = Some(vec![AXProperty {
        name: "fileInput".to_string(),
        value: Some(AXValue {
            type_: Some("boolean".to_string()),
            value: Some(serde_json::Value::Bool(true)),
        }),
    }]);
    let (out, _map) = compress(&[file]);
    assert_eq!(out[0].role, "fileinput", "the file input must say so");
    assert_eq!(out[0].name, "Choose File");
}

#[test]
fn a_draggable_element_gets_an_action_id() {
    // The page reported that the element is draggable, and the text of the
    // element is what names it.
    let mut draggable = with_children(node("1", "generic", "", Some(10)), &["2"]);
    draggable.properties = Some(vec![AXProperty {
        name: "draggable".to_string(),
        value: Some(AXValue {
            type_: Some("boolean".to_string()),
            value: Some(serde_json::Value::Bool(true)),
        }),
    }]);
    let text = node("2", "statictext", "drag me", None);
    let (out, map) = compress(&[draggable, text]);
    assert_eq!(map.len(), 1, "a draggable element must be actionable");
    assert_eq!(out[0].role, "draggable");
    assert_eq!(out[0].name, "drag me");
}

#[test]
fn a_repeated_name_word_is_collapsed() {
    // Chromium computes the name of a date input's parts from the field
    // label and from the part itself, so the name repeats the word.
    let month = node("1", "spinbutton", "Month Month", Some(10));
    let (out, _map) = compress(&[month]);
    assert_eq!(out[0].name, "Month");
}

#[test]
fn a_repeated_phrase_outside_a_date_part_is_page_text() {
    // Only a date input's parts repeat themselves. "New York New York" and a
    // button labelled "Save changes Save changes" are the page's own words,
    // and halving them loses text.
    let label = node("1", "button", "Save changes Save changes", Some(10));
    let (out, _map) = compress(&[label]);
    assert_eq!(out[0].name, "Save changes Save changes");

    let place = node("1", "statictext", "New York New York", None);
    let (out, _map) = compress(&[place]);
    assert_eq!(out[0].name, "New York New York");

    let year = node("1", "statictext", "2026 2026", None);
    let (out, _map) = compress(&[year]);
    assert_eq!(out[0].name, "2026 2026");
}

#[test]
fn a_name_that_repeats_nothing_is_left_alone() {
    let label = node("1", "button", "Save changes", Some(10));
    let (out, _map) = compress(&[label]);
    assert_eq!(out[0].name, "Save changes");
}

#[test]
fn inline_code_inside_a_paragraph_is_not_rendered_twice() {
    // paragraph "Install with --flag now" owns the text through a nested
    // inline element, so the StaticText run inside that element used to be
    // emitted a second time as its own line. The paragraph line carries the
    // words in document order; the repeat is what must go.
    let nodes = vec![
        with_children(node("1", "rootwebarea", "page", None), &["2"]),
        with_children(node("2", "paragraph", "", None), &["3", "4"]),
        node("3", "statictext", "Install with", None),
        with_children(node("4", "generic", "", None), &["5"]),
        node("5", "statictext", "--flag", None),
    ];
    let (out, _) = compress(&nodes);
    let joined: Vec<&str> = out.iter().map(|n| n.name.as_str()).collect();
    assert!(
        joined
            .iter()
            .any(|name| name.contains("Install with --flag")),
        "the paragraph line must carry the whole run: {joined:?}"
    );
    let occurrences = out.iter().filter(|n| n.name.contains("--flag")).count();
    assert_eq!(occurrences, 1, "inline code rendered twice: {joined:?}");
}

#[test]
fn a_control_label_inside_a_nested_span_is_not_rendered_twice() {
    // A button whose accessible name already says what it does, with its
    // visible label one level deeper than a direct StaticText child.
    let nodes = vec![
        with_children(node("1", "rootwebarea", "page", None), &["2"]),
        with_children(
            node(
                "2",
                "button",
                "Search or jump to, type / to search",
                Some(7),
            ),
            &["3"],
        ),
        with_children(node("3", "generic", "", None), &["4"]),
        node("4", "statictext", "Search", None),
    ];
    let (out, _) = compress(&nodes);
    let names: Vec<&str> = out.iter().map(|n| n.name.as_str()).collect();
    let occurrences = out.iter().filter(|n| n.name == "Search").count();
    assert_eq!(occurrences, 0, "button label rendered twice: {names:?}");
    assert!(
        out.iter().any(|n| n.name.contains("Search or jump to")),
        "the button keeps its own name: {names:?}"
    );
}
/// `FLASHBROWSE_NO_DEDUPE` is case insensitive, and a value this build does
/// not know is refused instead of quietly leaving dedupe on.
///
/// The old check was an exact match on four spellings in one call site, so
/// `TRUE` kept dedupe on and an MCP server never read the variable at all.
#[test]
fn the_no_dedupe_value_is_case_insensitive_and_refuses_what_it_does_not_know() {
    use super::{dedupe_from_value, CompressOptions};
    for value in [
        "1", "true", "TRUE", "True", "yes", "YES", "on", "On", " true ",
    ] {
        assert_eq!(
            dedupe_from_value(value),
            Ok(false),
            "{value:?} must turn duplicate removal off"
        );
    }
    for value in ["0", "false", "FALSE", "no", "No", "off", "OFF", ""] {
        assert_eq!(
            dedupe_from_value(value),
            Ok(true),
            "{value:?} must keep duplicate removal on"
        );
    }
    for value in ["maybe", "2", "auto", "enable"] {
        let error = dedupe_from_value(value).expect_err("an unknown value is refused");
        assert!(
            error.contains("FLASHBROWSE_NO_DEDUPE") && error.contains(value),
            "{error}"
        );
    }
    // The compiled default follows the process setting, which is on unless a
    // caller turned it off.
    assert_eq!(CompressOptions::default().dedupe, super::default_dedupe());
}

/// A landmark keeps the label its author gave it.
///
/// `section aria-label="Alpha section"` used to print a bare `Region` line:
/// the landmark branch replaced the accessible name with an empty string on
/// the theory that a landmark's name is its subtree. It is not; an
/// `aria-label` is not in the children, so dropping it lost the only copy.
#[test]
fn a_labelled_landmark_keeps_its_label_and_its_children() {
    let nodes = vec![
        with_children(node("1", "rootwebarea", "page", None), &["2"]),
        with_children(node("2", "region", "Alpha section", None), &["3"]),
        node("3", "statictext", "inside A", None),
        with_children(node("4", "list", "Fruit list", None), &["5"]),
        with_children(node("5", "listitem", "", None), &["6"]),
        node("6", "statictext", "apple", None),
    ];
    let (out, _map) = compress(&nodes);
    let region = out
        .iter()
        .find(|n| n.role == "region")
        .unwrap_or_else(|| panic!("the region must keep a line: {out:?}"));
    assert_eq!(region.name, "Alpha section", "{out:?}");
    assert!(
        out.iter().any(|n| n.name == "inside A"),
        "the region's text must survive: {out:?}"
    );
    let list = out
        .iter()
        .find(|n| n.role == "list")
        .unwrap_or_else(|| panic!("the labelled list must keep a line: {out:?}"));
    assert_eq!(list.name, "Fruit list", "{out:?}");
}

/// A name the page gave a node is not a substitute for the text inside it.
#[test]
fn a_named_paragraph_keeps_the_text_inside_it() {
    let nodes = vec![
        with_children(node("1", "rootwebarea", "page", None), &["2", "5"]),
        with_children(node("2", "paragraph", "Sum label", None), &["3"]),
        with_children(node("3", "statictext", "child text", None), &["4"]),
        node("4", "inlinetextbox", "child text", None),
        with_children(node("5", "paragraph", "plain paragraph text", None), &["6"]),
        with_children(
            node("6", "statictext", "plain paragraph text", None),
            &["7"],
        ),
        node("7", "inlinetextbox", "plain paragraph text", None),
    ];
    let (out, _map) = compress(&nodes);
    let lines: Vec<&str> = out.iter().map(|n| n.name.as_str()).collect();
    assert!(
        lines.contains(&"Sum label"),
        "the name the page gave the node is printed: {lines:?}"
    );
    assert!(
        lines.contains(&"child text"),
        "the text inside the named paragraph must survive: {lines:?}"
    );
    assert_eq!(
        lines
            .iter()
            .filter(|n| **n == "plain paragraph text")
            .count(),
        1,
        "a paragraph whose name is its own text is still printed once: {lines:?}"
    );
}

fn ignored(mut n: AXNode) -> AXNode {
    n.ignored = true;
    n
}

fn with_string_property(mut n: AXNode, name: &str, value: &str) -> AXNode {
    let prop = AXProperty {
        name: name.to_string(),
        value: Some(val(value)),
    };
    n.properties.get_or_insert_with(Vec::new).push(prop);
    n
}

fn with_value(mut n: AXNode, value: &str) -> AXNode {
    n.value = Some(val(value));
    n
}

/// A row prints each actionable cell as `[N]`. The number belongs to the
/// document's block, so shifting the tree must move it; a literal `[1]` the
/// page prints is not a reference and must not move.
#[test]
fn a_row_reference_is_shifted_but_literal_cell_text_is_not() {
    use crate::tree::action_ids::shift_action_ids;

    let nodes = vec![
        with_children(node("1", "table", "", None), &["2"]),
        with_children(node("2", "row", "", None), &["3", "4"]),
        with_children(node("3", "cell", "Ana", None), &["5"]),
        node("5", "link", "Ana", Some(42)),
        node("4", "cell", "Joined [1]", None),
    ];
    let (mut out, mut map) = compress(&nodes);
    let row = out
        .iter()
        .find(|n| n.role == "row")
        .expect("the row is rendered");
    assert_eq!(row.name, "[1] | Joined [1]", "{row:?}");
    assert_eq!(
        row.inline_refs,
        vec![crate::tree::InlineActionRef { offset: 0, id: 1 }],
        "the reference is recorded structurally"
    );

    shift_action_ids(&mut out, &mut map, 100).expect("shift");
    let row = out
        .iter()
        .find(|n| n.role == "row")
        .expect("the row is rendered");
    assert_eq!(row.name, "[101] | Joined [1]", "{row:?}");
    assert_eq!(
        row.inline_refs,
        vec![crate::tree::InlineActionRef { offset: 0, id: 101 }]
    );
    let link = out
        .iter()
        .find(|n| n.role == "link")
        .expect("the link is rendered");
    assert_eq!(link.action_id, Some(101));
    assert_eq!(map.get(&101), Some(&42));
    assert!(!map.contains_key(&1));
}

/// A contenteditable host is a control an agent types into; Chromium reports
/// it as a `generic` node, so a role-only check left it unaddressable.
#[test]
fn a_contenteditable_div_is_an_addressable_textbox() {
    let host = with_string_property(
        with_children(node("1", "generic", "", Some(10)), &["2"]),
        "editable",
        "richtext",
    );
    let text = node("2", "statictext", "Draft notes", None);
    let (out, map) = compress(&[host, text]);

    let textbox = out
        .iter()
        .find(|n| n.role == "textbox")
        .unwrap_or_else(|| panic!("the editable host is a textbox: {out:?}"));
    assert_eq!(textbox.action_id, Some(1));
    assert_eq!(textbox.name, "Draft notes");
    assert_eq!(map.len(), 1);
    assert_eq!(
        out.iter().filter(|n| n.name == "Draft notes").count(),
        1,
        "the host's own text child must not print twice: {out:?}"
    );
}

/// A long `<textarea>` value is visible text: its child text is suppressed as
/// a duplicate of `value="..."`, so cutting the value at 80 characters loses
/// the tail. Control characters are escaped once, not twice.
#[test]
fn a_long_control_value_is_rendered_in_full_and_escaped_once() {
    use crate::tree::formatter::render;

    let long = format!("line one\nline two TAIL {}", "x".repeat(160));
    let control = with_value(
        with_children(node("1", "textbox", "Notes", Some(5)), &["2"]),
        &long,
    );
    let child = node("2", "statictext", &long, None);
    let (out, _map) = compress(&[control, child]);
    let rendered = render("T", "u", &out);

    assert!(rendered.contains("TAIL"), "{rendered}");
    assert!(
        rendered.contains("line one\\nline two"),
        "a newline is escaped once: {rendered}"
    );
    assert!(
        !rendered.contains("\\\\n"),
        "a value must not be escaped twice: {rendered}"
    );
    assert!(
        rendered.contains(&"x".repeat(160)),
        "the whole value is rendered: {rendered}"
    );
    assert_eq!(
        rendered.matches("line one").count(),
        1,
        "the child text is a duplicate of the value: {rendered}"
    );
}

/// Text under an `ignored: true` node is hidden; a derived name must not pull
/// it into a visible line.
#[test]
fn a_derived_name_skips_ignored_descendant_text() {
    let nodes = vec![
        with_children(node("1", "paragraph", "", None), &["2", "3"]),
        ignored(node("2", "statictext", "SECRET_ARIA_HIDDEN", None)),
        node("3", "statictext", "Visible", None),
    ];
    let (out, _map) = compress(&nodes);
    let names: Vec<&str> = out.iter().map(|n| n.name.as_str()).collect();
    assert!(names.iter().any(|n| n.contains("Visible")), "{names:?}");
    assert!(
        names.iter().all(|n| !n.contains("SECRET_ARIA_HIDDEN")),
        "hidden text leaked into a visible name: {names:?}"
    );
}

#[test]
fn a_derived_name_reads_through_an_uninteresting_presentational_wrapper() {
    use flashbrowse_cdp::protocol::accessibility::AXIgnoredReason;

    let mut wrapper = ignored(node("2", "none", "", None));
    wrapper.ignored_reasons = Some(vec![AXIgnoredReason {
        name: "uninteresting".to_string(),
        value: None,
    }]);
    let nodes = vec![
        with_children(node("1", "listitem", "", None), &["2"]),
        with_children(wrapper, &["3"]),
        node("3", "statictext", "Visible", None),
    ];
    let (out, _map) = compress(&nodes);
    assert!(
        out.iter()
            .any(|n| n.role == "listitem" && n.name == "Visible"),
        "the visible child was not folded into its list item: {out:?}"
    );
    assert_eq!(out.iter().filter(|n| n.name == "Visible").count(), 1);
}

#[test]
fn firefox_alt_text_is_not_repeated_below_its_image() {
    let nodes = vec![
        with_children(node("1", "image", "Badge", None), &["2"]),
        node("2", "statictext", "Badge", None),
    ];
    let (out, _map) = compress(&nodes);
    assert_eq!(out.len(), 1, "{out:?}");
    assert_eq!(out[0].role, "image");
}

/// A short word shared with a container's `aria-label` is a coincidence, not
/// a duplicate: a labelled `<dialog>` still shows its own text.
#[test]
fn a_labelled_dialog_keeps_its_own_text() {
    let nodes = vec![
        with_children(node("1", "dialog", "Step 1 of 3", None), &["2", "3"]),
        node("2", "statictext", "1", None),
        node("3", "statictext", "item remaining", None),
    ];
    let (out, _map) = compress(&nodes);
    let names: Vec<&str> = out.iter().map(|n| n.name.as_str()).collect();
    assert!(
        names.contains(&"1"),
        "the cell text is not a duplicate: {names:?}"
    );
    assert!(names.contains(&"item remaining"), "{names:?}");
    assert!(names.contains(&"Step 1 of 3"), "{names:?}");
}

/// An ignored name-bearing ancestor is never rendered, so its name cannot
/// stand in for a child's text.
#[test]
fn text_under_an_ignored_name_bearing_ancestor_survives() {
    let nodes = vec![
        with_children(
            ignored(node("1", "paragraph", "Important note", None)),
            &["2"],
        ),
        node("2", "statictext", "Important note", None),
    ];
    let (out, _map) = compress(&nodes);
    assert!(
        out.iter().any(|n| n.name.contains("Important note")),
        "the only copy of the text was dropped: {out:?}"
    );
}

/// A cell's own `aria-label` is visible text even when the cell also holds a
/// link, and the link's reference still points at its numbered line.
#[test]
fn a_cell_label_survives_next_to_a_link() {
    let nodes = vec![
        with_children(node("1", "table", "", None), &["2"]),
        with_children(node("2", "row", "", None), &["3"]),
        with_children(node("3", "cell", "Primary Contact", None), &["4"]),
        node("4", "link", "Edit", Some(42)),
    ];
    let (out, map) = compress(&nodes);
    let row = out.iter().find(|n| n.role == "row").expect("row");
    assert!(row.name.contains("Primary Contact"), "{row:?}");
    assert!(row.name.contains("[1]"), "{row:?}");
    assert_eq!(map.get(&1), Some(&42));
}

/// An unnamed link renders no line of its own, so a table row must not
/// reference it: the reference would resolve to nothing.
#[test]
fn a_row_does_not_reference_an_unnamed_link() {
    let nodes = vec![
        with_children(node("1", "table", "", None), &["2"]),
        with_children(node("2", "row", "", None), &["3"]),
        with_children(node("3", "cell", "", None), &["4", "5"]),
        node("4", "link", "", Some(42)),
        node("5", "statictext", "Ready", None),
    ];
    let (out, map) = compress(&nodes);
    let row = out.iter().find(|n| n.role == "row").expect("row");
    assert!(!row.name.contains("[1]"), "{row:?}");
    assert!(row.name.contains("Ready"), "{row:?}");
    assert!(map.is_empty(), "no action id is handed out: {map:?}");
}

/// A clickable image is a target, not decoration: it must be emitted with its
/// action id instead of being pruned as a duplicate of an ancestor's name.
#[test]
fn a_clickable_image_is_not_pruned_as_decoration() {
    let image = with_string_property(node("2", "image", "Logo", Some(99)), "clickable", "true");
    let clickable = {
        let mut prop = AXProperty {
            name: "clickable".to_string(),
            value: Some(AXValue {
                type_: Some("boolean".to_string()),
                value: Some(serde_json::Value::Bool(true)),
            }),
        };
        let mut image = image;
        image
            .properties
            .get_or_insert_with(Vec::new)
            .push(AXProperty {
                name: std::mem::take(&mut prop.name),
                value: prop.value.take(),
            });
        image
    };
    let nodes = vec![
        with_children(node("1", "listitem", "Logo", None), &["2"]),
        clickable,
    ];
    let (out, map) = compress(&nodes);
    let emitted = out
        .iter()
        .find(|n| n.role == "image")
        .unwrap_or_else(|| panic!("the clickable image is emitted: {out:?}"));
    assert_eq!(emitted.action_id, Some(1));
    assert_eq!(map.get(&1), Some(&99));
}

#[test]
fn a_cell_named_from_its_own_contents_does_not_repeat_them() {
    let nodes = vec![
        with_children(node("1", "grid", "", None), &["2"]),
        with_children(node("2", "row", "", None), &["3", "6"]),
        with_children(
            node("3", "gridcell", "Ana Team lead since 2019", None),
            &["4", "7"],
        ),
        with_children(node("4", "link", "Ana", Some(42)), &["5"]),
        node("5", "statictext", "Ana", None),
        node("6", "gridcell", "x", None),
        // The browser nests one `none` wrapper per layout div; the label
        // still belongs to the cell even when it sits ten levels down.
        with_children(node("7", "generic", "", None), &["8"]),
        with_children(node("8", "none", "", None), &["9"]),
        with_children(node("9", "none", "", None), &["10"]),
        with_children(node("10", "none", "", None), &["11"]),
        with_children(node("11", "none", "", None), &["12"]),
        with_children(node("12", "none", "", None), &["13"]),
        node("13", "statictext", "Team lead since 2019", None),
    ];
    let (out, _map) = compress(&nodes);
    let row = out.iter().find(|n| n.role == "row").expect("row");
    assert_eq!(row.name, "[1] Team lead since 2019 | x", "{row:?}");
}

/// Every `[N]` a row prints must name a line that exists, and every action id
/// the map carries must be rendered by some line: a reference an agent cannot
/// follow is worse than no reference.
#[test]
fn row_references_and_the_action_map_agree_with_the_rendered_lines() {
    let nodes = vec![
        with_children(node("1", "table", "", None), &["2", "7"]),
        with_children(node("2", "row", "", None), &["3", "5"]),
        with_children(node("3", "cell", "", None), &["4"]),
        node("4", "link", "Ana", Some(42)),
        with_children(node("5", "cell", "", None), &["6"]),
        node("6", "link", "", Some(43)),
        with_children(node("7", "row", "", None), &["8"]),
        with_children(node("8", "cell", "", None), &["9"]),
        node("9", "button", "Pay", Some(44)),
    ];
    let (out, map) = compress(&nodes);

    let rendered_ids: std::collections::HashSet<u32> =
        out.iter().filter_map(|n| n.action_id).collect();
    assert_eq!(
        rendered_ids,
        map.keys()
            .copied()
            .collect::<std::collections::HashSet<_>>(),
        "the action map and the rendered lines must describe the same controls"
    );
    for node in out.iter().filter(|n| n.role == "row") {
        for reference in &node.inline_refs {
            assert!(
                rendered_ids.contains(&reference.id),
                "row {:?} references [{}] but no line carries it",
                node.name,
                reference.id
            );
        }
    }
    assert_eq!(
        out.iter()
            .filter(|n| n.role == "row")
            .flat_map(|n| n.inline_refs.iter())
            .count(),
        2,
        "the named link and the button are referenced; the unnamed link is not: {out:?}"
    );
    assert!(
        !map.values().any(|backend| *backend == 43),
        "the unnamed link must not stay in the action map: {map:?}"
    );
}

/// The dense path and the sparse path must render the same tree.
///
/// Only one of the two runs for a given page, so the corpus can never see a
/// difference between them. This test runs both on the same input, which is
/// the only way a divergence shows up as a failure instead of as a page that
/// happens to pick the other path.
#[test]
fn the_dense_and_sparse_paths_render_the_same_tree() {
    let shapes: Vec<(&str, Vec<AXNode>)> = vec![
        (
            "a table whose cells carry text, a literal reference and a link",
            vec![
                with_children(node("1", "table", "", None), &["2"]),
                with_children(node("2", "row", "", None), &["3", "4"]),
                with_children(node("3", "cell", "", None), &["5", "6"]),
                node("5", "statictext", "lit [1]", None),
                node("6", "statictext", "x", None),
                node("4", "statictext", "note", None),
            ],
        ),
        (
            "a cell whose text child is hidden",
            vec![
                with_children(node("1", "table", "", None), &["2"]),
                with_children(node("2", "row", "", None), &["3"]),
                with_children(node("3", "cell", "", None), &["4", "5"]),
                ignored(node("4", "statictext", "SECRET-HIDDEN", None)),
                node("5", "statictext", "shown", None),
            ],
        ),
        (
            "a form with a value, a checkbox and a button",
            vec![
                with_children(node("1", "form", "", None), &["2", "3", "4"]),
                with_value(node("2", "textbox", "Name", Some(1)), "Ada"),
                ignored(node("5", "statictext", "Name", None)),
                with_children(node("3", "checkbox", "Subscribe", Some(2)), &[]),
                node("4", "button", "Save", Some(3)),
            ],
        ),
        (
            "a list with a nested list and a heading",
            vec![
                with_children(node("1", "list", "", None), &["2", "3"]),
                with_children(node("2", "listitem", "", None), &["4", "5"]),
                node("4", "statictext", "First", None),
                with_children(node("5", "list", "", None), &["6"]),
                with_children(node("6", "listitem", "", None), &["7"]),
                node("7", "statictext", "Nested", None),
                with_children(node("3", "heading", "Title", None), &["8"]),
                node("8", "statictext", "Title", None),
            ],
        ),
    ];
    for (name, nodes) in shapes {
        let sparse = super::pruned::compress_pruned_sparse(&nodes, true);
        if let Some((dense_nodes, dense_map)) = super::pruned_dense::compress_dense(&nodes, true) {
            assert_eq!(dense_nodes, sparse.0, "the two paths disagree on {name}");
            assert_eq!(dense_map, sparse.1, "the two paths disagree on {name}");
        }
        assert_eq!(
            super::pruned::compress_pruned(&nodes, true),
            sparse,
            "the shared entry point must equal the sparse answer on {name}"
        );
    }
    let hidden = vec![
        with_children(node("1", "table", "", None), &["2"]),
        with_children(node("2", "row", "", None), &["3"]),
        with_children(node("3", "cell", "", None), &["4", "5"]),
        ignored(node("4", "statictext", "SECRET-HIDDEN", None)),
        node("5", "statictext", "shown", None),
    ];
    let (rendered, _) = super::pruned::compress_pruned(&hidden, true);
    assert!(
        rendered.iter().all(|n| !n.name.contains("SECRET-HIDDEN")),
        "hidden text must not reach a row line: {rendered:?}"
    );
    assert!(
        rendered.iter().any(|n| n.name.contains("shown")),
        "the visible cell text must survive: {rendered:?}"
    );
}

/// A graph the dense index cannot represent falls back to the sparse path.
///
/// The module indexes its own arrays without bounds checks, so the constructor
/// is what makes that sound: an input it cannot index must return `None`
/// rather than a tree with a guessed position in it.
#[test]
fn a_malformed_graph_falls_back() {
    let missing_child = vec![with_children(node("1", "table", "", None), &["nope"])];
    assert!(
        super::pruned_dense::compress_dense(&missing_child, true).is_none(),
        "a child id with no node must not be indexed"
    );
    let duplicate_ids = vec![
        node("1", "button", "one", Some(1)),
        node("1", "button", "two", Some(2)),
    ];
    assert!(
        super::pruned_dense::compress_dense(&duplicate_ids, true).is_none(),
        "two nodes with one id must not be indexed"
    );
    let cyclic = vec![with_children(node("1", "group", "", None), &["1"])];
    assert!(
        super::pruned_dense::compress_dense(&cyclic, true).is_none(),
        "a cycle must not be indexed"
    );
    for nodes in [missing_child, duplicate_ids, cyclic] {
        assert_eq!(
            super::pruned::compress_pruned(&nodes, true),
            super::pruned::compress_pruned_sparse(&nodes, true),
            "a graph the dense path refuses must render exactly as the sparse path does"
        );
    }
}
