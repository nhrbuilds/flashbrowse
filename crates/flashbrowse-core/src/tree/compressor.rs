//! Recursive pruning and token minimization engine.
//!
//! Input: Chromium `Accessibility.getFullAXTree` output (`Vec<AXNode>`).
//! Output: flat `Vec<SemanticNode>` + `ActionMap` (ID -> `BackendNodeId`).
//!
//! Pruning rules:
//! - Drop `ignored == true` nodes.
//! - Drop `InlineTextBox` (pure layout noise, always).
//! - Drop `generic`/`none`/`presentation`/`paragraph` shells with no text.
//! - Drop `StaticText` whose text is already carried by its parent
//!   (heading/button/link text is duplicated in the AX tree).
//! - Emit one line per table row (`a | b | c`) instead of one line per
//!   cell: fewer tokens, and the row/column relationship survives.
//! - Assign `[1..]` IDs depth-first to actionable roles that carry a
//!   `backendDOMNodeId` (without one they cannot be clicked).
//!
//! Accuracy rule: **no visible text may be dropped**. Every pruning
//! decision below removes a *duplicate*, never the only copy of the
//! content.

mod full;
mod pruned;

use std::sync::OnceLock;

use full::compress_full;
use pruned::compress_pruned;

#[cfg(test)]
#[path = "compressor/tests.rs"]
mod tests;

use std::collections::{HashMap, HashSet};

use flashbrowse_cdp::protocol::accessibility::{AXNode, AXValue};

use super::node::{ActionMap, SemanticNode};

/// Roles that get a sequential action ID when they carry a backend node.
const ACTIONABLE_ROLES: &[&str] = &[
    "button",
    "link",
    "menuitem",
    "menuitemcheckbox",
    "menuitemradio",
    "tab",
    "checkbox",
    "radio",
    "switch",
    "textbox",
    "searchbox",
    "combobox",
    "listbox",
    "spinbutton",
    "slider",
    // A colour input is a control the user opens and changes, so it has
    // to carry an action id like every other control.
    "color",
    // A file input is a control the user opens and changes, so it has to
    // carry an action id like every other control.
    "fileinput",
    // A draggable element is a drag source, so it has to carry an action
    // id like every other element that can be acted on.
    "draggable",
    // A `<summary>` opens and closes its `<details>`. Chromium reports
    // it as a disclosure triangle and the Firefox walk as a button, so
    // without this the same element is actionable on one engine only.
    "disclosuretriangle",
];

/// Structural roles dropped unless they bear text.
const STRUCTURAL_ROLES: &[&str] = &[
    "generic",
    "none",
    "presentation",
    "paragraph",
    "rootwebarea",
    "genericcontainer",
];

/// Content roles kept without an ID (their text is the payload).
const CONTENT_ROLES: &[&str] = &[
    "heading",
    "table",
    "row",
    "cell",
    "gridcell",
    "list",
    "listitem",
    "article",
    "main",
    "navigation",
    "banner",
    "contentinfo",
];

/// Landmark roles: their accessible name duplicates their subtree.
const LANDMARK_ROLES: &[&str] = &[
    "main",
    "banner",
    "navigation",
    "contentinfo",
    "complementary",
    "region",
    "article",
    "section",
    "form",
];

/// Structural roles: emitted neither as label nor name.
/// `row`/`cell` are handled separately (rows become one line each).
const STRUCTURE_ONLY_ROLES: &[&str] = &["list", "table"];

/// Chromium internal layout containers (table scaffolding).
const LAYOUT_CONTAINER_ROLES: &[&str] = &[
    "layouttable",
    "layouttablerow",
    "layouttablecell",
    "genericcontainer",
    "row",
];

/// Roles whose accessible name is rendered by a child `StaticText` node,
/// so the child's text must be suppressed to avoid double-emitting it.
const NAME_FROM_CHILDREN_ROLES: &[&str] = &[
    "heading",
    "button",
    "link",
    "menuitem",
    "menuitemcheckbox",
    "menuitemradio",
    "tab",
    "checkbox",
    "radio",
    "switch",
    "cell",
    "gridcell",
    "columnheader",
    "rowheader",
    "listitem",
    "paragraph",
    "textbox",
    "searchbox",
    "combobox",
    "spinbutton",
    "slider",
    "option",
    "draggable",
    "disclosuretriangle",
];

/// Roles whose accessible name may be empty while their visible text lives
/// in descendant nodes. Only these derive a name from their subtree:
/// deriving one for a container would repeat every descendant and blow up
/// the token count (and duplicate text that is emitted on its own).
fn derives_name_from_children(role: &str) -> bool {
    ACTIONABLE_ROLES.contains(&role)
        || matches!(
            role,
            "paragraph"
                | "listitem"
                | "cell"
                | "gridcell"
                | "columnheader"
                | "rowheader"
                | "heading"
                | "option"
                | "caption"
                | "legend"
                | "draggable"
        )
}

/// Roles that make up a table row.
const ROW_CELL_ROLES: &[&str] = &["cell", "gridcell", "columnheader", "rowheader"];

/// Extract the string payload of an `AXValue` (`{type, value}`).
fn ax_string(opt: Option<&AXValue>) -> String {
    opt.map(|v| v.as_text()).unwrap_or_default()
}

/// Role string from `AXValue` (`role.value` is a JSON string).
fn ax_role(node: &AXNode) -> String {
    let role = ax_string(node.role.as_ref()).trim().to_ascii_lowercase();
    normalize_role(node, &role)
}

/// Map a browser role onto the role the tree reports.
///
/// Chromium reports some controls with an internal role that says nothing
/// to an agent: a colour input is a `ColorWell`, and a file input is an
/// ordinary `button`. The tree names the control after what it does, so
/// the caller can tell a file input from a button that runs code.
fn normalize_role(node: &AXNode, role: &str) -> String {
    match role {
        "colorwell" => "color".to_string(),
        // A file input reads as an ordinary button. The page knows it is a
        // file input, so the tree says so.
        "button" if node.prop_bool("fileInput") => "fileinput".to_string(),
        other => other.to_string(),
    }
}

/// Accessible name, trimmed.
fn ax_name(node: &AXNode) -> String {
    collapse_repeated_name(ax_string(node.name.as_ref()).trim().to_string())
}

/// Collapse a name that repeats the same word.
///
/// Chromium computes the accessible name of the day, month and year parts
/// of a date input from the field label and from the part itself, so the
/// three parts read "Month Month", "Day Day" and "Year Year" once the
/// field carries a label. The name still says which part it is, but the
/// repeated word is noise, so it is dropped.
fn collapse_repeated_name(name: String) -> String {
    let parts: Vec<&str> = name.split_whitespace().collect();
    if parts.len() < 2 || !parts.len().is_multiple_of(2) {
        return name;
    }
    let half = parts.len() / 2;
    let Some(first) = parts.get(..half) else {
        return name;
    };
    let Some(second) = parts.get(half..) else {
        return name;
    };
    if first != second {
        return name;
    }
    first.join(" ")
}

/// Heading level from `properties` (`level`), default 1.
fn ax_level(node: &AXNode) -> Option<u32> {
    if ax_role(node) != "heading" {
        return None;
    }
    Some(node.prop_i64("level").unwrap_or(1).clamp(1, 6) as u32)
}

/// Build sorted `extras` (disabled, checked, expanded, selected, value).
fn ax_extras(node: &AXNode, role: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    if node.prop_bool("disabled") {
        out.push("disabled".to_string());
    }
    if node.prop_bool("checked") {
        out.push("checked".to_string());
    }
    if node.prop_bool("expanded") {
        out.push("expanded".to_string());
    }
    if node.prop_bool("readonly") {
        out.push("readonly".to_string());
    }
    if node.prop_bool("required") {
        out.push("required".to_string());
    }
    if node.prop_bool("selected") {
        out.push("selected".to_string());
    }
    // Node value: input value, selected option text, combobox value, slider
    // position. Geometry is not available, so a slider's value is the only
    // way an agent can reason about where it sits.
    if let Some(v) = node.value.as_ref() {
        let t = v.as_text();
        let t = t.trim();
        if !t.is_empty()
            && matches!(
                role,
                "textbox" | "searchbox" | "combobox" | "slider" | "spinbutton" | "color"
            )
        {
            out.push(format!("value={t:?}"));
        }
    }
    out.sort();
    out.dedup();
    out
}

/// Substring match at word boundaries.
///
/// `"cat"` inside `"concatenate"` is not the word looking for a home, so a
/// text run only counts as carried when both ends of the match fall on a
/// boundary: the start or end of the name, or a character that is not
/// alphanumeric.
fn word_contains(haystack: &str, needle: &str) -> bool {
    if needle.is_empty() || needle.len() > haystack.len() {
        return false;
    }
    let mut from = 0usize;
    while let Some(offset) = haystack.get(from..).and_then(|rest| rest.find(needle)) {
        let start = from.saturating_add(offset);
        let end = start.saturating_add(needle.len());
        let before_ok = haystack
            .get(..start)
            .and_then(|s| s.chars().next_back())
            .is_none_or(|c| !c.is_alphanumeric());
        let after_ok = haystack
            .get(end..)
            .and_then(|s| s.chars().next())
            .is_none_or(|c| !c.is_alphanumeric());
        if before_ok && after_ok {
            return true;
        }
        from = start.saturating_add(1);
        if from >= haystack.len() {
            return false;
        }
        while !haystack.is_char_boundary(from) {
            from = from.saturating_add(1);
        }
    }
    false
}

/// True when any ancestor's rendered name contains `text`.
///
/// `ancestor_contains` stops after three levels because that is where a
/// control's own label lives. A browser also inserts ignored `none` wrappers
/// between a control and its label (a button with four presentational spans
/// around its text is five levels deep in the AX tree), and those wrappers
/// have no name, so a depth limit either misses the label or has to be large
/// enough to reach the page root. This walk goes to the root instead: the
/// name-bearing ancestor is the one that prints the words, whatever sits
/// between them.
fn ancestor_renders_text(
    parent_of: &HashMap<&str, &str>,
    index: &HashMap<&str, &AXNode>,
    role_of: &HashMap<&str, String>,
    covering_row_text: &HashMap<&str, String>,
    start: &str,
    text: &str,
) -> bool {
    if text.len() < 3 {
        return false;
    }
    let mut cur = start;
    while let Some(parent) = parent_of.get(cur) {
        let Some(node) = index.get(parent) else {
            return false;
        };
        let prole = role_of.get(parent).map(String::as_str).unwrap_or("");
        // A row-covered cell prints nothing of its own; the row line stands in
        // for it. Ask what that line prints, not what the cell's derived name
        // would have been, or deep text the row line never reached is marked
        // carried and disappears.
        let pname = match covering_row_text.get(parent) {
            Some(row_line) => row_line.clone(),
            None => ax_name(node),
        };
        // A word, never a substring: `Info` inside `Information` and `120`
        // inside `1200` are different strings to a reader, so removing the
        // shorter one loses text that nothing else prints. And the carrier's
        // name has to be assembled from its children, not merely non-empty:
        // sharing a word with a `figure`'s `aria-label` is a coincidence.
        if !pname.is_empty()
            && word_contains(&pname, text)
            && ancestor_name_is_rendered(prole)
            && name_is_concatenated_from_children(prole)
        {
            return true;
        }
        cur = parent;
    }
    false
}

/// Whether an ancestor within `depth` levels has a name containing `text`.
fn ancestor_contains(
    parent_of: &HashMap<&str, &str>,
    index: &HashMap<&str, &AXNode>,
    role_of: &HashMap<&str, String>,
    covering_row_text: &HashMap<&str, String>,
    start: &str,
    text: &str,
    depth: usize,
) -> bool {
    if text.len() < 3 {
        return false;
    }
    let mut cur = start;
    for _ in 0..depth {
        let Some(parent) = parent_of.get(cur) else {
            return false;
        };
        let Some(node) = index.get(parent) else {
            return false;
        };
        let prole = role_of.get(parent).map(String::as_str).unwrap_or("");
        // A row-covered cell prints nothing of its own; see
        // `ancestor_renders_text`.
        let pname = match covering_row_text.get(parent) {
            Some(row_line) => row_line.clone(),
            None => ax_name(node),
        };
        // Word match and a concatenating carrier: see `ancestor_renders_text`.
        if !pname.is_empty()
            && word_contains(&pname, text)
            && ancestor_name_is_rendered(prole)
            && name_is_concatenated_from_children(prole)
        {
            return true;
        }
        cur = parent;
    }
    false
}

/// True when a node with this role renders its own accessible name, so a
/// child's identical text is a real duplicate.
///
/// Layout containers, landmarks and structure-only roles do not: their name is
/// a concatenation of their subtree that is dropped, so treating it as a
/// duplicate would lose the only copy of the text. This is the Hacker News
/// footer case: a `LayoutTableCell` named `Guidelines | Search:` owns the
/// "Search:" label, and the cell itself is never emitted.
fn ancestor_name_is_rendered(role: &str) -> bool {
    !LAYOUT_CONTAINER_ROLES.contains(&role)
        && !LANDMARK_ROLES.contains(&role)
        && !STRUCTURE_ONLY_ROLES.contains(&role)
        && !matches!(role, "rowgroup" | "none" | "presentation" | "rootwebarea")
}

/// True when this role's accessible name is a *concatenation of its subtree*,
/// so a descendant's text appearing in it is a genuine duplicate.
///
/// This is stricter than [`ancestor_name_is_rendered`], and the difference is
/// the point: a `figure`, `group` or `dialog` carries a name it was *given*
/// (an `aria-label`, a `figcaption`), not one assembled from its children. A
/// word shared with that label is a coincidence, not a second copy, so a text
/// line under it must never be suppressed on that basis. A `paragraph` or
/// `heading` is the opposite case: its name is exactly its children's text
/// joined, which is why the shallower rule exists at all.
fn name_is_concatenated_from_children(role: &str) -> bool {
    NAME_FROM_CHILDREN_ROLES.contains(&role) || derives_name_from_children(role)
}

/// Roles whose `AXNode.value` is rendered by [`ax_extras`] as `value="..."`.
fn role_renders_value(role: &str) -> bool {
    matches!(
        role,
        "textbox" | "searchbox" | "combobox" | "slider" | "spinbutton" | "color"
    )
}

/// True when an ancestor within `depth` has a node value equal to `text`.
///
/// Chromium exposes an input's value both as `AXNode.value` and as a
/// `StaticText` child, so the text would be emitted twice (`value="Ada"` and
/// `Text: Ada`).
///
/// Only ancestors whose role actually renders its value count. Chromium also
/// sets `value` on a contenteditable container's generic node, which is never
/// printed; treating that as a duplicate dropped the only copy of the text.
fn ancestor_value_matches(
    parent_of: &HashMap<&str, &str>,
    index: &HashMap<&str, &AXNode>,
    role_of: &HashMap<&str, String>,
    start: &str,
    text: &str,
    depth: usize,
) -> bool {
    if text.is_empty() {
        return false;
    }
    let mut cur = start;
    for _ in 0..depth {
        let Some(parent) = parent_of.get(cur) else {
            return false;
        };
        let Some(node) = index.get(parent) else {
            return false;
        };
        let prole = role_of.get(parent).map(String::as_str).unwrap_or("");
        if role_renders_value(prole) {
            if let Some(value) = node.value.as_ref() {
                if value.as_text().trim() == text {
                    return true;
                }
            }
        }
        cur = parent;
    }
    false
}

fn is_clickable_non_aria_role(role: &str) -> bool {
    matches!(
        role,
        "generic"
            | "genericcontainer"
            | "none"
            | "presentation"
            | "group"
            | "section"
            | "paragraph"
            | "image"
    )
}

/// How many text runs of a descendant (a node that is not a direct child)
/// may join the name of a node. Deeper text is bounded because the name
/// never uses more than this many of them.
const DEEP_PART_LIMIT: usize = 6;

/// How many descendant nodes the name walk may visit. The walk stops after
/// this many, so a huge subtree cannot make the walk expensive. Direct
/// children are never affected by this limit.
const DEEP_VISIT_LIMIT: usize = 64;

/// Collect `derive_name` parts and the `StaticText` node IDs they came from.
fn derive_name_with_sources<'a>(
    node_id: &str,
    children_of: &HashMap<&str, Vec<&'a str>>,
    index: &HashMap<&str, &'a AXNode>,
) -> (String, Vec<&'a str>) {
    let mut parts: Vec<String> = Vec::with_capacity(4);
    let mut sources: Vec<&'a str> = Vec::with_capacity(4);
    let direct: &[&'a str] = children_of.get(node_id).map(Vec::as_slice).unwrap_or(&[]);
    // Membership is looked up for every node the walk touches, so it has to
    // be constant time: a page with many children under one node would
    // otherwise turn the walk into a quadratic scan.
    let direct_set: HashSet<&'a str> = direct.iter().copied().collect();
    let mut stack: Vec<&'a str> = direct.to_vec();
    stack.reverse();
    let mut deep_parts: usize = 0;
    let mut deep_visited: usize = 0;
    let mut deep_done = false;
    while let Some(id) = stack.pop() {
        let is_direct = direct_set.contains(&id);
        if !is_direct {
            if deep_done {
                continue;
            }
            deep_visited = deep_visited.saturating_add(1);
            if deep_visited > DEEP_VISIT_LIMIT {
                deep_done = true;
                continue;
            }
        }
        let Some(child) = index.get(id) else { continue };
        if child.ignored {
            continue;
        }
        let role = ax_role(child);
        if ACTIONABLE_ROLES.contains(&role.as_str()) {
            continue;
        }
        if role == "statictext" {
            let text = ax_name(child);
            if !text.is_empty() {
                if is_direct {
                    parts.push(text);
                    sources.push(id);
                } else if deep_parts < DEEP_PART_LIMIT {
                    deep_parts = deep_parts.saturating_add(1);
                    parts.push(text);
                    sources.push(id);
                    if deep_parts >= DEEP_PART_LIMIT {
                        // Deeper text is never used, so the walk stops there
                        // instead of walking the whole subtree.
                        deep_done = true;
                    }
                }
            }
        } else if role != "inlinetextbox" {
            if let Some(kids) = children_of.get(id) {
                for k in kids.iter().rev() {
                    stack.push(k);
                }
            }
        }
    }
    (parts.join(" ").trim().to_string(), sources)
}

/// Derive a node's text from its descendants (Chromium leaves `name` empty
/// when the text is owned by child nodes).
///
/// Descendants that are themselves actionable (a link inside a list item,
/// a button inside a table cell) are SKIPPED: they are emitted on their
/// own with an action ID, so including their text here would duplicate it.
///
/// Direct `StaticText` children are always kept in full: the compressor
/// suppresses them as duplicates of this name, so this name is their only
/// copy (a paragraph whose text runs alternate with many links). The caps
/// only bound how much deeper descendant text is pulled in.
fn derive_name(
    node_id: &str,
    children_of: &HashMap<&str, Vec<&str>>,
    index: &HashMap<&str, &AXNode>,
) -> String {
    let mut parts: Vec<String> = Vec::with_capacity(4);
    let direct: &[&str] = children_of.get(node_id).map(Vec::as_slice).unwrap_or(&[]);
    // Constant time membership: see `derive_name_with_sources`.
    let direct_set: HashSet<&str> = direct.iter().copied().collect();
    let mut stack: Vec<&str> = direct.to_vec();
    stack.reverse();
    let mut deep_parts: usize = 0;
    let mut deep_visited: usize = 0;
    let mut deep_done = false;
    while let Some(id) = stack.pop() {
        let is_direct = direct_set.contains(&id);
        if !is_direct {
            if deep_done {
                continue;
            }
            deep_visited = deep_visited.saturating_add(1);
            if deep_visited > DEEP_VISIT_LIMIT {
                deep_done = true;
                continue;
            }
        }
        let Some(child) = index.get(id) else { continue };
        let role = ax_role(child);
        // An actionable descendant renders itself with an action ID.
        if ACTIONABLE_ROLES.contains(&role.as_str()) {
            continue;
        }
        if role == "statictext" {
            let text = ax_name(child);
            if !text.is_empty() {
                if is_direct {
                    parts.push(text);
                } else if deep_parts < DEEP_PART_LIMIT {
                    deep_parts = deep_parts.saturating_add(1);
                    parts.push(text);
                    if deep_parts >= DEEP_PART_LIMIT {
                        deep_done = true;
                    }
                }
            }
        } else if role != "inlinetextbox" {
            if let Some(kids) = children_of.get(id) {
                for k in kids.iter().rev() {
                    stack.push(k);
                }
            }
        }
    }
    parts.join(" ").trim().to_string()
}

/// Text of a table cell: its accessible name, or the text it owns.
fn cell_text(
    cell_id: &str,
    index: &HashMap<&str, &AXNode>,
    children_of: &HashMap<&str, Vec<&str>>,
) -> String {
    match index.get(cell_id) {
        Some(node) => {
            let own = ax_name(node);
            if own.is_empty() {
                derive_name(cell_id, children_of, index)
            } else {
                own
            }
        }
        None => String::new(),
    }
}

/// Text of a table cell, with actionable content rendered as `[N]`.
///
/// A table cell usually holds exactly one link. Rendering the link's text
/// inside the row AND as its own numbered line duplicates the text (the
/// single biggest token cost on table-heavy pages). Replacing it with the
/// action ID keeps both views: the row shows the structure, the numbered
/// line shows the label.
///
/// Returns `None` when the cell holds no actionable content (the plain
/// text is then used as-is).
fn cell_text_with_refs(
    cell_id: &str,
    role_of: &HashMap<&str, String>,
    index: &HashMap<&str, &AXNode>,
    children_of: &HashMap<&str, Vec<&str>>,
    id_of_node: &HashMap<&str, u32>,
) -> Option<String> {
    let mut parts: Vec<String> = Vec::new();
    let mut refs = 0usize;
    collect_refs(
        cell_id,
        role_of,
        index,
        children_of,
        id_of_node,
        &mut parts,
        &mut refs,
        0,
    );
    if refs == 0 {
        return None;
    }
    Some(parts.join(" ").trim().to_string())
}

/// Walk a cell's descendants, collecting text and `[N]` action references.
#[allow(clippy::too_many_arguments)]
fn collect_refs(
    node_id: &str,
    role_of: &HashMap<&str, String>,
    index: &HashMap<&str, &AXNode>,
    children_of: &HashMap<&str, Vec<&str>>,
    id_of_node: &HashMap<&str, u32>,
    parts: &mut Vec<String>,
    refs: &mut usize,
    depth: usize,
) {
    if depth > 8 {
        return;
    }
    let Some(kids) = children_of.get(node_id) else {
        return;
    };
    for kid in kids {
        let role = role_of.get(*kid).map(String::as_str).unwrap_or("");
        if role == "inlinetextbox" {
            continue;
        }
        if ACTIONABLE_ROLES.contains(&role) {
            if let Some(id) = id_of_node.get(*kid) {
                parts.push(format!("[{id}]"));
                *refs = refs.saturating_add(1);
            }
            // Do not descend: the link's own label is on its numbered line.
            continue;
        }
        if role == "statictext" {
            let text = index.get(*kid).map(|n| ax_name(n)).unwrap_or_default();
            if !text.is_empty() {
                parts.push(text);
            }
            continue;
        }
        collect_refs(
            kid,
            role_of,
            index,
            children_of,
            id_of_node,
            parts,
            refs,
            depth.saturating_add(1),
        );
    }
}

/// Render a table row as one line: `a | b | c`.
///
/// One line per row (instead of one per cell) is both cheaper and closer
/// to how a human reads a table. `None` when the row has no cells.
fn row_text(
    node: &AXNode,
    role_of: &HashMap<&str, String>,
    index: &HashMap<&str, &AXNode>,
    children_of: &HashMap<&str, Vec<&str>>,
    id_of_node: &HashMap<&str, u32>,
) -> Option<String> {
    let mut parts: Vec<String> = Vec::new();
    let mut any_cell = false;
    for cid in &node.child_ids {
        let role = role_of.get(cid.as_str()).map(String::as_str).unwrap_or("");
        if !ROW_CELL_ROLES.contains(&role) {
            continue;
        }
        any_cell = true;
        // Prefer the `[N]` form when the cell holds an action; fall back to
        // the plain text otherwise.
        let text = cell_text_with_refs(cid.as_str(), role_of, index, children_of, id_of_node)
            .filter(|t| !t.trim().is_empty())
            .unwrap_or_else(|| cell_text(cid.as_str(), index, children_of));
        parts.push(text);
    }
    if !any_cell {
        return None;
    }
    Some(parts.join(" | "))
}

/// True when a node has a child that carries content (not layout noise).
///
/// `InlineTextBox` is pure layout scaffolding: Chromium gives EVERY
/// `StaticText` one, so counting it as "has children" would drop all text.
fn has_meaningful_child(node: &AXNode, role_of: &HashMap<&str, String>) -> bool {
    node.child_ids.iter().any(|cid| {
        let role = role_of.get(cid.as_str()).map(String::as_str).unwrap_or("");
        role != "inlinetextbox" && role != "none"
    })
}

/// Reorder nodes into document order (depth-first).
///
/// Chromium's `Accessibility.getFullAXTree` returns nodes **breadth-first**,
/// so the raw array interleaves siblings with their descendants: a table's
/// header row can arrive after its body rows. An agent reading that output
/// sees a scrambled page.
///
/// This rebuilds the tree from the parent/child links and walks it depth
/// first, which is the order the page is actually laid out. Nodes that are
/// unreachable from a root (orphans) are appended in their original order.
fn document_order<'a>(
    nodes: &'a [AXNode],
    children_of: &HashMap<&str, Vec<&'a str>>,
    parent_of: &HashMap<&str, &str>,
) -> Vec<&'a AXNode> {
    let index: HashMap<&str, &AXNode> = nodes.iter().map(|n| (n.node_id.as_str(), n)).collect();
    let mut visited: HashSet<&str> = HashSet::with_capacity(nodes.len());
    let mut ordered: Vec<&AXNode> = Vec::with_capacity(nodes.len());

    // Roots: nodes that are nobody's child.
    let mut stack: Vec<&str> = nodes
        .iter()
        .filter(|n| !parent_of.contains_key(n.node_id.as_str()))
        .map(|n| n.node_id.as_str())
        .collect();
    // Reverse so the first root is processed first (LIFO stack).
    stack.reverse();

    while let Some(id) = stack.pop() {
        if !visited.insert(id) {
            continue;
        }
        let Some(node) = index.get(id) else { continue };
        ordered.push(node);
        if let Some(kids) = children_of.get(id) {
            for k in kids.iter().rev() {
                if !visited.contains(*k) {
                    stack.push(k);
                }
            }
        }
    }

    // Orphans (parent link points at a node we never saw): keep them, in
    // their original order, so no content is lost.
    for n in nodes {
        if visited.insert(n.node_id.as_str()) {
            ordered.push(n);
        }
    }
    ordered
}

/// Compression mode for eval arms (default pruning vs full AX tree).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CompressOptions {
    /// When `false`, emit every non-ignored node with no dedupe or layout folding.
    pub prune: bool,
    /// When `false`, prune as usual but keep duplicate text an ancestor also
    /// prints. This is the A/B switch for the 1.9.0 duplicate-removal passes:
    /// it isolates them so a sweep can diff dedupe-on against dedupe-off and
    /// prove that only real duplicates disappear.
    pub dedupe: bool,
}

impl Default for CompressOptions {
    fn default() -> Self {
        Self {
            prune: true,
            dedupe: default_dedupe(),
        }
    }
}

/// The session-wide dedupe default, set once at startup from
/// `FLASHBROWSE_NO_DEDUPE`.
///
/// The switch exists so the same page can be rendered with and without the
/// duplicate-removal passes. It used to be read in one place, by the CLI
/// `dump` path, with an exact-match list, so `FLASHBROWSE_NO_DEDUPE=TRUE`
/// silently kept dedupe on and the MCP server ignored the variable entirely.
static DEDUPE_DEFAULT: OnceLock<bool> = OnceLock::new();

/// Set the session-wide dedupe default. The first call wins.
pub fn set_default_dedupe(dedupe: bool) {
    let _ = DEDUPE_DEFAULT.set(dedupe);
}

/// Whether duplicate removal is on by default: on unless it was turned off.
pub fn default_dedupe() -> bool {
    DEDUPE_DEFAULT.get().copied().unwrap_or(true)
}

/// Read `FLASHBROWSE_NO_DEDUPE` from the environment.
///
/// Returns `true` (dedupe on) when the variable is absent, empty, or set to
/// one of the false spellings, and `false` when it is set to one of the true
/// spellings. Any other value is an error that names it: a value the binary
/// does not understand must not quietly mean "leave dedupe on", because the
/// caller asked for the opposite and would compare two identical renders.
pub fn dedupe_from_env() -> Result<bool, String> {
    match std::env::var("FLASHBROWSE_NO_DEDUPE") {
        Err(_) => Ok(true),
        Ok(value) => dedupe_from_value(&value),
    }
}

/// The value rule behind [`dedupe_from_env`], with the value passed in so it
/// can be tested without touching the process environment.
pub fn dedupe_from_value(value: &str) -> Result<bool, String> {
    match value.trim().to_ascii_lowercase().as_str() {
        "" => Ok(true),
        "1" | "true" | "yes" | "on" => Ok(false),
        "0" | "false" | "no" | "off" => Ok(true),
        _ => Err(format!(
            "FLASHBROWSE_NO_DEDUPE='{value}' is not a value this build knows (expected 1|true|yes|on to turn duplicate removal off, 0|false|no|off to keep it on, or unset); refusing rather than guessing which tree you meant to compare"
        )),
    }
}

/// The depth a reader actually sees: how many ancestors produced a line.
///
/// [`forest_depths`] counts every node in the raw tree, including the
/// wrappers the renderer drops, so a page nests deeper or shallower
/// depending on which structural nodes the engine happens to expose.
/// Chromium does not create a node for every wrapper element and the
/// Firefox walk does, so the same page was drawn at different depths on
/// the two engines. Counting only the ancestors that reach the output
/// makes the indentation a property of the rendered lines.
///
/// `ordered` is document order, so a parent is always seen before its
/// children and one pass is enough.
fn rendered_depths<'a>(
    ordered: &[&'a AXNode],
    parent_of: &HashMap<&'a str, &'a str>,
    emitted: &HashSet<&str>,
) -> HashMap<&'a str, usize> {
    let mut base: HashMap<&'a str, usize> = HashMap::with_capacity(ordered.len());
    for node in ordered {
        let id = node.node_id.as_str();
        let depth = match parent_of.get(id) {
            Some(parent) => {
                let inherited = base.get(*parent).copied().unwrap_or(0);
                inherited.saturating_add(usize::from(emitted.contains(*parent)))
            }
            None => 0,
        };
        base.insert(id, depth);
    }
    base
}

/// Memoize depths across parent walks. A path longer than the number of
/// parent links revisits a node, so the input cannot be a forest.
fn forest_depths<'a>(
    nodes: &'a [AXNode],
    parent_of: &HashMap<&'a str, &'a str>,
) -> Option<HashMap<&'a str, usize>> {
    let mut depths: HashMap<&str, usize> = HashMap::with_capacity(nodes.len());
    let mut path = Vec::new();
    for node in nodes {
        let mut current = node.node_id.as_str();
        let mut depth = loop {
            if let Some(depth) = depths.get(current) {
                break *depth;
            }
            let Some(&parent) = parent_of.get(current) else {
                depths.insert(current, 0);
                break 0;
            };
            if path.len() >= parent_of.len() {
                return None;
            }
            path.push(current);
            current = parent;
        };
        while let Some(id) = path.pop() {
            depth = depth.checked_add(1)?;
            depths.insert(id, depth);
        }
    }
    Some(depths)
}

/// Roles the pruned renderer drops unconditionally, in every context.
fn role_never_rendered_when_pruned(role: &str) -> bool {
    role == "inlinetextbox"
}

/// Whether a duplicate `nodeId` can make tree ownership ambiguous.
///
/// Chromium reuses `nodeId` values for layout noise such as `InlineTextBox`:
/// no `backendDOMNodeId`, no children, and dropped by the pruned renderer
/// whatever its parent. Treating such a repeat as a corrupt link discarded the
/// entire tree's action IDs, which silently disabled `browser_act` on ordinary
/// pages while the raw text still looked fine.
///
/// A duplicate is only fatal when at least one colliding node can reach the
/// output, so a genuinely ambiguous tree still falls back as before.
fn has_ownership_breaking_duplicate(nodes: &[AXNode], prune: bool) -> bool {
    let mut rendered_seen: HashMap<&str, bool> = HashMap::with_capacity(nodes.len());
    for node in nodes {
        let rendered = !node.ignored && !(prune && role_never_rendered_when_pruned(&ax_role(node)));
        if let Some(&previous_rendered) = rendered_seen.get(node.node_id.as_str()) {
            if previous_rendered || rendered {
                return true;
            }
        }
        rendered_seen.insert(node.node_id.as_str(), rendered);
    }
    false
}

/// Preserve the original text when invalid links make AX ownership ambiguous.
fn render_unlinked_nodes(nodes: &[AXNode]) -> (Vec<SemanticNode>, ActionMap) {
    tracing::warn!("invalid accessibility tree links; preserving nodes in input order");
    let semantic = nodes
        .iter()
        .filter(|node| !node.ignored)
        .map(|node| {
            let role = ax_role(node);
            SemanticNode {
                action_id: None,
                name: ax_name(node),
                extras: ax_extras(node, &role),
                level: ax_level(node),
                node_id: node.node_id.clone(),
                role,
                depth: 0,
            }
        })
        .collect();
    (semantic, HashMap::new())
}

/// Compress `nodes` into semantic output lines + action map.
///
/// Chromium emits the AX tree depth-first, so declaration order already
/// preserves document order.
pub fn compress(nodes: &[AXNode]) -> (Vec<SemanticNode>, ActionMap) {
    compress_with_options(nodes, CompressOptions::default())
}

pub fn compress_with_options(
    nodes: &[AXNode],
    opts: CompressOptions,
) -> (Vec<SemanticNode>, ActionMap) {
    if !opts.prune {
        return compress_full(nodes);
    }
    compress_pruned(nodes, opts.dedupe)
}
