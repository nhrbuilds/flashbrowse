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
mod pruned_dense;

use std::sync::OnceLock;

use full::compress_full;
use pruned::compress_pruned;

#[cfg(test)]
#[path = "compressor/tests.rs"]
mod tests;

use std::collections::HashMap;
use std::hash::{BuildHasherDefault, Hasher};

use flashbrowse_cdp::protocol::accessibility::{AXNode, AXValue};

/// A small, fast hasher for the compressor's string-keyed maps.
///
/// Compression walks the same node ids many times, and SipHash spends most of
/// the profile hashing them. This is a multiplicative hasher over 8-byte
/// chunks: the maps are internal and keyed by ids this build produced, so
/// collision resistance against an attacker is not a property they need.
#[derive(Default, Clone, Copy)]
pub(crate) struct FastHasher(u64);

impl FastHasher {
    const SEED: u64 = 0x51_7c_c1_b7_27_22_0a_95;

    fn add(&mut self, word: u64) {
        self.0 = (self.0.rotate_left(5) ^ word).wrapping_mul(Self::SEED);
    }
}

impl Hasher for FastHasher {
    fn finish(&self) -> u64 {
        self.0
    }

    fn write(&mut self, bytes: &[u8]) {
        let (chunks, remainder) = bytes.as_chunks::<8>();
        for chunk in chunks {
            self.add(u64::from_le_bytes(*chunk));
        }
        let mut tail = 0u64;
        for (shift, byte) in remainder.iter().enumerate() {
            let shift = u32::try_from(shift).unwrap_or(0).wrapping_mul(8);
            tail |= u64::from(*byte).wrapping_shl(shift);
        }
        self.add(tail);
        self.add(bytes.len() as u64);
    }

    fn write_u8(&mut self, value: u8) {
        self.add(u64::from(value));
    }

    fn write_u32(&mut self, value: u32) {
        self.add(u64::from(value));
    }

    fn write_u64(&mut self, value: u64) {
        self.add(value);
    }

    fn write_usize(&mut self, value: usize) {
        self.add(value as u64);
    }
}

pub(crate) type FastMap<K, V> = std::collections::HashMap<K, V, BuildHasherDefault<FastHasher>>;
pub(crate) type FastSet<T> = std::collections::HashSet<T, BuildHasherDefault<FastHasher>>;

/// An empty [`FastMap`] with room for `capacity` entries.
pub(crate) fn fast_map<K, V>(capacity: usize) -> FastMap<K, V> {
    FastMap::with_capacity_and_hasher(capacity, BuildHasherDefault::default())
}

/// An empty [`FastSet`] with room for `capacity` entries.
pub(crate) fn fast_set<T>(capacity: usize) -> FastSet<T> {
    FastSet::with_capacity_and_hasher(capacity, BuildHasherDefault::default())
}

use super::node::{ActionMap, InlineActionRef, SemanticNode};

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
    ax_role_cow(node).into_owned()
}

fn ax_role_cow(node: &AXNode) -> std::borrow::Cow<'_, str> {
    use std::borrow::Cow;

    fn known(role: &str) -> Option<&'static str> {
        match role {
            "StaticText" => Some("statictext"),
            "RootWebArea" => Some("rootwebarea"),
            "InlineTextBox" => Some("inlinetextbox"),
            "ListMarker" => Some("listmarker"),
            "LayoutTable" => Some("layouttable"),
            "LayoutTableCell" => Some("layouttablecell"),
            "LayoutTableRow" => Some("layouttablerow"),
            "ColorWell" => Some("color"),
            _ => None,
        }
    }

    let raw: Cow<'_, str> = match node.role.as_ref().and_then(|value| value.value.as_ref()) {
        Some(serde_json::Value::String(role)) => Cow::Borrowed(role.as_str()),
        _ => Cow::Owned(ax_string(node.role.as_ref())),
    };
    if raw.bytes().any(|byte| byte.is_ascii_uppercase()) {
        if let Some(role) = known(raw.trim()) {
            return Cow::Borrowed(role);
        }
    }
    let lowered: Cow<'_, str> = match raw {
        Cow::Borrowed(role) => {
            let role = role.trim();
            if role.bytes().any(|byte| byte.is_ascii_uppercase()) {
                Cow::Owned(role.to_ascii_lowercase())
            } else {
                Cow::Borrowed(role)
            }
        }
        Cow::Owned(role) => {
            let role = role.trim();
            if role.bytes().any(|byte| byte.is_ascii_uppercase()) {
                Cow::Owned(role.to_ascii_lowercase())
            } else {
                Cow::Owned(role.to_string())
            }
        }
    };
    match lowered.as_ref() {
        "colorwell" => Cow::Owned("color".to_string()),
        "button" if node.prop_bool("fileInput") => Cow::Owned("fileinput".to_string()),
        _ => lowered,
    }
}

/// True when the node is a text-editing host.
///
/// A bare `<div contenteditable>` reaches the tree as `role: generic` with an
/// `editable` property, so a role-only check never numbers it and an agent
/// cannot address it even though typing into it works.
fn is_editable(node: &AXNode) -> bool {
    matches!(
        node.prop_string("editable").as_deref(),
        Some("plaintext") | Some("richtext")
    )
}

/// Accessible name, trimmed.
///
/// The only role whose repeated words are collapsed is `spinbutton`: see
/// [`collapse_repeated_name`]. Every other name is the page's own text and is
/// reported exactly as the browser computed it.
fn ax_name(node: &AXNode) -> String {
    ax_name_cow(node).into_owned()
}

/// [`ax_name`] without allocating when the name is already a string.
///
/// The pruning rules ask for an ancestor's name at every parent step, so the
/// walk must not allocate one `String` per node it passes. Only a date
/// part's duplicated name (see [`collapse_repeated_name`]) needs an owned
/// value.
fn ax_name_cow<'a>(node: &'a AXNode) -> std::borrow::Cow<'a, str> {
    use std::borrow::Cow;

    let raw: Cow<'a, str> = match node.name.as_ref().and_then(|value| value.value.as_ref()) {
        Some(serde_json::Value::String(text)) => Cow::Borrowed(text.as_str()),
        _ => Cow::Owned(ax_string(node.name.as_ref())),
    };
    let name = match raw {
        Cow::Borrowed(text) => {
            let trimmed = text.trim();
            if trimmed.len() == text.len() {
                Cow::Borrowed(trimmed)
            } else {
                Cow::Owned(trimmed.to_string())
            }
        }
        Cow::Owned(text) => Cow::Owned(text.trim().to_string()),
    };
    let spinbutton = node
        .role
        .as_ref()
        .and_then(|value| value.value.as_ref())
        .and_then(serde_json::Value::as_str)
        .is_some_and(|role| role.eq_ignore_ascii_case("spinbutton"));
    if spinbutton && repeats_halves(&name) {
        return Cow::Owned(collapse_repeated_name(name.into_owned()));
    }
    name
}

/// True when the name is two identical halves of whitespace-separated words.
fn repeats_halves(name: &str) -> bool {
    // No intermediate `Vec`: this runs for every node's name, and the split
    // itself was one of the top allocation sites in the profile.
    let count = name.split_whitespace().count();
    if count < 2 || !count.is_multiple_of(2) {
        return false;
    }
    let half = count / 2;
    let mut first = name.split_whitespace();
    let mut second = name.split_whitespace().skip(half);
    for _ in 0..half {
        if first.next() != second.next() {
            return false;
        }
    }
    true
}

/// Collapse a name that repeats the same word.
///
/// Chromium computes the accessible name of the day, month and year parts
/// of a date input from the field label and from the part itself, so the
/// three parts read "Month Month", "Day Day" and "Year Year" once the
/// field carries a label. The name still says which part it is, but the
/// repeated word is noise, so it is dropped.
///
/// This is a date-input quirk, not a general rule: "New York New York" and
/// "2026 2026" are legitimate page text, so only a `spinbutton` passes
/// through here.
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
            // The raw value, quoted once. `{:?}` would escape the control
            // characters itself and the renderer would escape the result
            // again, so a newline reached the reader as a literal `\\n`.
            out.push(format!("value=\"{t}\""));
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
    parent_of: &FastMap<&str, &str>,
    index: &FastMap<&str, &AXNode>,
    role_of: &FastMap<&str, String>,
    covering_row_text: &FastMap<&str, &str>,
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
        // An ignored node never renders, so a name it carries cannot be the
        // visible copy a child's text would duplicate.
        if node.ignored {
            cur = parent;
            continue;
        }
        let prole = role_of.get(parent).map(String::as_str).unwrap_or("");
        // A row-covered cell prints nothing of its own; the row line stands in
        // for it. Ask what that line prints, not what the cell's derived name
        // would have been, or deep text the row line never reached is marked
        // carried and disappears.
        let pname = match covering_row_text.get(parent) {
            Some(row_line) => std::borrow::Cow::Borrowed(*row_line),
            None => ax_name_cow(node),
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
    parent_of: &FastMap<&str, &str>,
    index: &FastMap<&str, &AXNode>,
    role_of: &FastMap<&str, String>,
    covering_row_text: &FastMap<&str, &str>,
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
        // An ignored ancestor renders nothing: see `ancestor_renders_text`.
        if node.ignored {
            cur = parent;
            continue;
        }
        let prole = role_of.get(parent).map(String::as_str).unwrap_or("");
        // A row-covered cell prints nothing of its own; see
        // `ancestor_renders_text`.
        let pname = match covering_row_text.get(parent) {
            Some(row_line) => std::borrow::Cow::Borrowed(*row_line),
            None => ax_name_cow(node),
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
    NAME_FROM_CHILDREN_ROLES.contains(&role)
        || derives_name_from_children(role)
        // Firefox exposes an image's alt text as a StaticText child. The
        // image line already carries those exact words.
        || role == "image"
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
    parent_of: &FastMap<&str, &str>,
    index: &FastMap<&str, &AXNode>,
    role_of: &FastMap<&str, String>,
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
        // An ignored node is never rendered, so its value prints nothing.
        if node.ignored {
            cur = parent;
            continue;
        }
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

/// Collect the text a node's name is derived from, and where each run came
/// from.
///
/// Descendants that are themselves actionable (a link inside a list item, a
/// button inside a table cell) are skipped: they are emitted on their own with
/// an action ID, so including their text here would duplicate it.
///
/// Direct `StaticText` children are always kept in full: the compressor
/// suppresses them as duplicates of this name, so this name is their only
/// copy (a paragraph whose text runs alternate with many links). The caps
/// only bound how much deeper descendant text is pulled in.
///
/// Hidden `ignored: true` subtrees are skipped. Chromium's `none` wrappers
/// marked `uninteresting` are different: they are presentational wrappers
/// whose children are still rendered, so the walk passes through them.
fn is_transparent_ignored_wrapper(node: &AXNode, role: &str) -> bool {
    node.ignored
        && matches!(role, "none" | "presentation")
        && node
            .ignored_reasons
            .as_ref()
            .is_some_and(|reasons| reasons.iter().any(|reason| reason.name == "uninteresting"))
}

fn derive_name_parts<'a>(
    node_id: &str,
    children_of: &FastMap<&str, Vec<&'a str>>,
    index: &FastMap<&str, &'a AXNode>,
    role_of: &FastMap<&str, String>,
) -> (String, Vec<&'a str>) {
    let mut parts: Vec<String> = Vec::with_capacity(4);
    let mut sources: Vec<&'a str> = Vec::with_capacity(4);
    let direct: &[&'a str] = children_of.get(node_id).map(Vec::as_slice).unwrap_or(&[]);
    // The stack carries whether a node is a direct child, so the walk needs
    // no set membership test per node.
    let mut stack: Vec<(&'a str, bool)> = direct.iter().rev().map(|id| (*id, true)).collect();
    let mut deep_parts: usize = 0;
    let mut deep_visited: usize = 0;
    let mut deep_done = false;
    while let Some((id, is_direct)) = stack.pop() {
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
        let role = role_of.get(id).map(String::as_str).unwrap_or("");
        if child.ignored && !is_transparent_ignored_wrapper(child, role) {
            continue;
        }
        if ACTIONABLE_ROLES.contains(&role) {
            continue;
        }
        if role == "statictext" {
            let text = ax_name_cow(child);
            if !text.is_empty() {
                if is_direct {
                    parts.push(text.into_owned());
                    sources.push(id);
                } else if deep_parts < DEEP_PART_LIMIT {
                    deep_parts = deep_parts.saturating_add(1);
                    parts.push(text.into_owned());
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
                    stack.push((k, false));
                }
            }
        }
    }
    (parts.join(" ").trim().to_string(), sources)
}

/// Derive a node's text from its descendants (Chromium leaves `name` empty
/// when the text is owned by child nodes).
fn derive_name(
    node_id: &str,
    children_of: &FastMap<&str, Vec<&str>>,
    index: &FastMap<&str, &AXNode>,
    role_of: &FastMap<&str, String>,
) -> String {
    derive_name_parts(node_id, children_of, index, role_of).0
}

/// [`derive_name`], also reporting the `StaticText` node IDs it used.
fn derive_name_with_sources<'a>(
    node_id: &str,
    children_of: &FastMap<&str, Vec<&'a str>>,
    index: &FastMap<&str, &'a AXNode>,
    role_of: &FastMap<&str, String>,
) -> (String, Vec<&'a str>) {
    derive_name_parts(node_id, children_of, index, role_of)
}

/// Text of a table cell: its accessible name, or the text it owns.
fn cell_text(
    cell_id: &str,
    index: &FastMap<&str, &AXNode>,
    children_of: &FastMap<&str, Vec<&str>>,
    role_of: &FastMap<&str, String>,
) -> String {
    match index.get(cell_id) {
        Some(node) => {
            let own = ax_name_cow(node);
            if own.is_empty() {
                derive_name(cell_id, children_of, index, role_of)
            } else {
                own.into_owned()
            }
        }
        None => String::new(),
    }
}

/// A rendered cell's text and the action references it prints.
#[derive(Debug, Default)]
struct RefText {
    text: String,
    refs: Vec<InlineActionRef>,
    sources: Vec<usize>,
}

impl RefText {
    fn push_text(&mut self, text: &str) {
        if text.is_empty() {
            return;
        }
        if !self.text.is_empty() {
            self.text.push(' ');
        }
        self.text.push_str(text);
    }

    fn push_ref(&mut self, id: u32) {
        if !self.text.is_empty() {
            self.text.push(' ');
        }
        let offset = self.text.len();
        self.text.push('[');
        self.text.push_str(&id.to_string());
        self.text.push(']');
        self.refs.push(InlineActionRef { offset, id });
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
    role_of: &FastMap<&str, String>,
    index: &FastMap<&str, &AXNode>,
    children_of: &FastMap<&str, Vec<&str>>,
    id_of_node: &FastMap<&str, u32>,
) -> Option<RefText> {
    let mut out = RefText::default();
    let mut refs = 0usize;
    collect_refs(
        cell_id,
        role_of,
        index,
        children_of,
        id_of_node,
        &mut out,
        &mut refs,
        0,
    );
    if refs == 0 {
        return None;
    }
    // An author-given label on the cell (`aria-label`, `title`) is visible
    // text that nothing else prints: the row line stands in for the covered
    // cell. A name the browser assembled from the cell's own contents is
    // already carried by those contents, so only the extra label is added.
    let own = index
        .get(cell_id)
        .map(|node| ax_name_cow(node))
        .unwrap_or_default();
    if !own.is_empty() && !cell_name_comes_from_contents(cell_id, &own, role_of, index, children_of)
    {
        let mut labelled = RefText::default();
        labelled.push_text(&own);
        labelled.text.push(' ');
        let base = labelled.text.len();
        for mut reference in out.refs {
            reference.offset = reference.offset.saturating_add(base);
            labelled.refs.push(reference);
        }
        labelled.text.push_str(&out.text);
        return Some(labelled);
    }
    Some(out)
}

/// Whether a cell's accessible name is assembled from the text it owns.
fn cell_name_comes_from_contents(
    cell_id: &str,
    own: &str,
    role_of: &FastMap<&str, String>,
    index: &FastMap<&str, &AXNode>,
    children_of: &FastMap<&str, Vec<&str>>,
) -> bool {
    let mut content = String::new();
    let mut budget = 512usize;
    for kid in children_of.get(cell_id).map(Vec::as_slice).unwrap_or(&[]) {
        collect_names(
            kid,
            role_of,
            index,
            children_of,
            &mut content,
            0,
            &mut budget,
        );
    }
    // Every word of the name has to come from the cell's own contents. A
    // whole-phrase match is too strict: the browser can repeat a word (a
    // link and its text run), and the phrase then reads differently while
    // still being the cell's own text.
    own.split_whitespace()
        .all(|word| word_contains(&content, word))
}

/// Collect the accessible names of a subtree, for name-source comparison.
#[allow(clippy::too_many_arguments)]
fn collect_names(
    node_id: &str,
    role_of: &FastMap<&str, String>,
    index: &FastMap<&str, &AXNode>,
    children_of: &FastMap<&str, Vec<&str>>,
    out: &mut String,
    depth: usize,
    budget: &mut usize,
) {
    // The wrapper chain between a cell and its text can be deep (the browser
    // nests a `none` node per layout wrapper), so the walk is bounded by the
    // number of nodes it may visit, not by depth.
    if depth > 64 || *budget == 0 {
        return;
    }
    *budget = budget.saturating_sub(1);
    let role = role_of.get(node_id).map(String::as_str).unwrap_or("");
    if role == "inlinetextbox" {
        return;
    }
    if let Some(name) = index.get(node_id).map(|node| ax_name_cow(node)) {
        if !name.is_empty() {
            if !out.is_empty() {
                out.push(' ');
            }
            out.push_str(&name);
        }
    }
    for kid in children_of.get(node_id).map(Vec::as_slice).unwrap_or(&[]) {
        collect_names(
            kid,
            role_of,
            index,
            children_of,
            out,
            depth.saturating_add(1),
            budget,
        );
    }
}

/// Walk a cell's descendants, collecting text and `[N]` action references.
#[allow(clippy::too_many_arguments)]
fn collect_refs(
    node_id: &str,
    role_of: &FastMap<&str, String>,
    index: &FastMap<&str, &AXNode>,
    children_of: &FastMap<&str, Vec<&str>>,
    id_of_node: &FastMap<&str, u32>,
    out: &mut RefText,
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
            let name = index.get(*kid).map(|n| ax_name(n)).unwrap_or_default();
            // An unnamed link renders no line of its own, so a reference to
            // it would point at an ID the action map does not carry. Its
            // subtree is still visible text, so it is walked instead.
            if role == "link" && name.is_empty() {
                collect_refs(
                    kid,
                    role_of,
                    index,
                    children_of,
                    id_of_node,
                    out,
                    refs,
                    depth.saturating_add(1),
                );
                continue;
            }
            if let Some(id) = id_of_node.get(*kid) {
                out.push_ref(*id);
                *refs = refs.saturating_add(1);
            }
            // Do not descend: the link's own label is on its numbered line.
            continue;
        }
        if role == "statictext" {
            let text = index.get(*kid).map(|n| ax_name(n)).unwrap_or_default();
            if !text.is_empty() {
                out.push_text(&text);
            }
            continue;
        }
        collect_refs(
            kid,
            role_of,
            index,
            children_of,
            id_of_node,
            out,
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
    role_of: &FastMap<&str, String>,
    index: &FastMap<&str, &AXNode>,
    children_of: &FastMap<&str, Vec<&str>>,
    id_of_node: &FastMap<&str, u32>,
) -> Option<(String, Vec<InlineActionRef>)> {
    let mut out = RefText::default();
    let mut any_cell = false;
    for cid in &node.child_ids {
        let role = role_of.get(cid.as_str()).map(String::as_str).unwrap_or("");
        if !ROW_CELL_ROLES.contains(&role) {
            continue;
        }
        if any_cell {
            out.text.push_str(" | ");
        }
        any_cell = true;
        // Prefer the `[N]` form when the cell holds an action; fall back to
        // the plain text otherwise.
        match cell_text_with_refs(cid.as_str(), role_of, index, children_of, id_of_node) {
            Some(cell) => {
                let base = out.text.len();
                for mut reference in cell.refs {
                    reference.offset = reference.offset.saturating_add(base);
                    out.refs.push(reference);
                }
                out.text.push_str(&cell.text);
            }
            None => out
                .text
                .push_str(&cell_text(cid.as_str(), index, children_of, role_of)),
        }
    }
    if !any_cell {
        return None;
    }
    Some((out.text, out.refs))
}

/// True when a node has a child that carries content (not layout noise).
///
/// `InlineTextBox` is pure layout scaffolding: Chromium gives EVERY
/// `StaticText` one, so counting it as "has children" would drop all text.
fn has_meaningful_child(node: &AXNode, role_of: &FastMap<&str, String>) -> bool {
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
    children_of: &FastMap<&str, Vec<&'a str>>,
    parent_of: &FastMap<&str, &'a str>,
    index: &FastMap<&str, &'a AXNode>,
) -> Vec<&'a AXNode> {
    let mut visited: FastSet<&str> = fast_set(nodes.len());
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
static NO_DEDUPE_WARNED: std::sync::Once = std::sync::Once::new();

pub fn set_default_dedupe(dedupe: bool) {
    if !dedupe {
        NO_DEDUPE_WARNED.call_once(|| {
            tracing::warn!(
                target: "flashbrowse_core::tree",
                "FLASHBROWSE_NO_DEDUPE is set: duplicate-removal passes are off for this process"
            );
        });
    }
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
    parent_of: &FastMap<&'a str, &'a str>,
    emitted: &FastSet<&str>,
) -> FastMap<&'a str, usize> {
    let mut base: FastMap<&'a str, usize> = fast_map(ordered.len());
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
    parent_of: &FastMap<&'a str, &'a str>,
) -> Option<FastMap<&'a str, usize>> {
    let mut depths: FastMap<&str, usize> = fast_map(nodes.len());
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
    let mut rendered_seen: FastMap<&str, bool> = fast_map(nodes.len());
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
    let mut semantic: Vec<SemanticNode> = nodes
        .iter()
        .filter(|node| !node.ignored)
        .map(|node| {
            let role = ax_role(node);
            SemanticNode {
                action_id: None,
                inline_refs: Vec::new(),
                name: ax_name(node),
                extras: ax_extras(node, &role),
                level: ax_level(node),
                node_id: node.node_id.clone(),
                role,
                depth: 0,
            }
        })
        .collect();
    semantic.insert(
        0,
        SemanticNode {
            action_id: None,
            inline_refs: Vec::new(),
            name: "[flashbrowse: accessibility parent links were invalid; this tree is informational only and has no action ids]".to_string(),
            extras: Vec::new(),
            level: None,
            node_id: "flashbrowse:unlinked-warning".to_string(),
            role: "note".to_string(),
            depth: 0,
        },
    );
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
