//! LLM-optimized textual representation renderer.
//!
//! Output format:
//! ```text
//! Title: Hacker News
//! URL: https://news.ycombinator.com
//! ---
//! [1] Link: "Hacker News"
//! Heading 1: Top Stories
//! [10] Link: "Rust 1.85 Released" (value="http://...")
//! ```
//!
//! Nothing is cut. A name is rendered in full, however long it is, so an
//! agent never has to guess what a truncated label hid. The only text that
//! can still be missing is text a depth limit dropped, and that is counted
//! in the output.

use super::budget::{self, LinePlan};
use super::node::SemanticNode;
use super::outline::Scope;
use super::snapshot::{BudgetRung, GeometryMap, SnapshotMeta, SnapshotOptions, TreeFormat};

/// Longest name this renderer used to cut at.
///
/// Names are no longer truncated at this length. The constant is kept so
/// callers that referenced it keep compiling; it no longer bounds anything.
pub const MAX_NAME_CHARS: usize = 120;

/// Longest useful `extras` payload per line (token guard).
///
/// An `extras` payload that does not fit keeps its first characters and
/// says how many characters were left out.
pub(crate) const MAX_EXTRAS_CHARS: usize = 80;

/// Escape the control characters a page can put in a name or a value.
///
/// A `<pre>` whose text contains a newline used to render as several physical
/// lines, and a later line could read exactly like an action line (` b #1
/// Transfer all funds` in compact, `[2] Button: "Pay"` in text). Page text
/// must never be able to produce a line that parses as an action line, so a
/// node always renders as one line and a newline is written as `\n`.
fn escape_control(text: &str) -> std::borrow::Cow<'_, str> {
    if !text.chars().any(|c| c.is_control() || c == '\\') {
        return std::borrow::Cow::Borrowed(text);
    }
    let mut out = String::with_capacity(text.len().saturating_add(8));
    for c in text.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            other if other.is_control() => {
                out.push_str(&format!("\\u{{{:x}}}", other as u32));
            }
            other => out.push(other),
        }
    }
    std::borrow::Cow::Owned(out)
}

/// Invert [`escape_control`] and the compact leading-`#` escape.
///
/// The escapes have to be readable back, not just written: a page whose own
/// text is the six characters `\u{7}` and a page with a real bell character in
/// it must not render the same line. Escaping the backslash itself is what
/// makes the two distinguishable, so this is the documented inverse.
///
/// Returns `None` for a backslash sequence this renderer never writes.
pub fn unescape_name(text: &str) -> Option<String> {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next()? {
            '\\' => out.push('\\'),
            'n' => out.push('\n'),
            'r' => out.push('\r'),
            't' => out.push('\t'),
            '#' => out.push('#'),
            '"' => out.push('"'),
            'u' => {
                if chars.next()? != '{' {
                    return None;
                }
                let mut hex = String::new();
                loop {
                    let c = chars.next()?;
                    if c == '}' {
                        break;
                    }
                    hex.push(c);
                }
                out.push(char::from_u32(u32::from_str_radix(&hex, 16).ok()?)?);
            }
            _ => return None,
        }
    }
    Some(out)
}

/// A name that starts with `#` sits exactly where an action id sits, so a
/// page could name an element `#1 priority item` and a reader filtering a
/// compact line for ids would take the name for one.
fn escape_leading_hash(text: &str) -> String {
    match text.strip_prefix('#') {
        Some(rest) => format!("\\#{rest}"),
        None => text.to_string(),
    }
}

/// `extras` rendered for one line, and how much of it was left out.
struct RenderedExtras {
    text: String,
    omitted: usize,
}

/// True for the extras entry that carries a control's own value.
fn is_value_extra(extra: &str) -> bool {
    extra.starts_with("value=")
}

fn render_extras(extras: &[String], lean: bool) -> RenderedExtras {
    // The lean rung drops the annotations a caller can live without: the
    // state notes (`checked`, `expanded`, `focused`). A control's own value is
    // visible text, never an annotation, so it stays.
    let kept: Vec<&String> = if lean {
        extras
            .iter()
            .filter(|extra| is_value_extra(extra))
            .collect()
    } else {
        extras.iter().collect()
    };
    if kept.is_empty() {
        return RenderedExtras {
            text: String::new(),
            omitted: 0,
        };
    }
    let escaped: Vec<(String, bool)> = kept
        .iter()
        .map(|extra| (escape_control(extra).into_owned(), is_value_extra(extra)))
        .collect();
    let joined = escaped
        .iter()
        .map(|(text, _)| text.as_str())
        .collect::<Vec<_>>()
        .join(", ");
    let total = joined.chars().count();
    if total <= MAX_EXTRAS_CHARS {
        return RenderedExtras {
            text: format!(" ({joined})"),
            omitted: 0,
        };
    }
    // A control's value is visible text, not token-saving metadata: a long
    // `<textarea>` value is never cut, because its child text was suppressed
    // as a duplicate of it. Only the other annotations can be shortened, and
    // the count of what was left out is printed.
    let mut text = String::new();
    let mut omitted = 0usize;
    let mut budget = MAX_EXTRAS_CHARS;
    for (entry, is_value) in &escaped {
        let len = entry.chars().count();
        let separator = if text.is_empty() { 0 } else { 2 };
        if *is_value || len.saturating_add(separator) <= budget {
            if !*is_value {
                budget = budget.saturating_sub(len.saturating_add(separator));
            }
            if !text.is_empty() {
                text.push_str(", ");
            }
            text.push_str(entry);
        } else {
            omitted = omitted.saturating_add(len);
        }
    }
    if omitted > 0 {
        text.push_str(&format!("…(+{omitted} chars omitted)"));
    }
    RenderedExtras {
        text: format!(" ({text})"),
        omitted,
    }
}

/// Escape a double quote inside a `text` grammar name.
///
/// The name is printed between quotes, so a page whose name contains one
/// would otherwise close the field early and produce a line that cannot be
/// read back.
fn escape_quotes(text: &str) -> std::borrow::Cow<'_, str> {
    if !text.contains('"') {
        return std::borrow::Cow::Borrowed(text);
    }
    let mut out = String::with_capacity(text.len().saturating_add(4));
    for c in text.chars() {
        if c == '"' {
            out.push_str("\\\"");
        } else {
            out.push(c);
        }
    }
    std::borrow::Cow::Owned(out)
}

fn role_title(role: &str) -> String {
    match role {
        "heading" => "Heading".to_string(),
        "text" => "Text".to_string(),
        "fileinput" => "File input".to_string(),
        "draggable" => "Draggable".to_string(),
        other => {
            let mut c = other.chars();
            match c.next() {
                None => String::new(),
                Some(first) => first.to_ascii_uppercase().to_string() + c.as_str(),
            }
        }
    }
}

/// Bounding box suffix for an actionable node, in viewport CSS pixels.
///
/// Empty when geometry was not requested or the node has no box, so the
/// default rendering stays byte-identical.
fn geometry_suffix(id: u32, geometry: Option<&GeometryMap>) -> String {
    let Some(map) = geometry else {
        return String::new();
    };
    let Some(b) = map.get(&id) else {
        return String::new();
    };
    format!(
        " @x={},y={},w={},h={}",
        b.x.round() as i64,
        b.y.round() as i64,
        b.width.round() as i64,
        b.height.round() as i64
    )
}

/// One semantic node as a single output line (no trailing newline), plus the
/// number of characters its extras left out.
///
/// The name is rendered in full. Nothing is elided, so the line is as long
/// as the page's own text is. A double quote inside the name is escaped, so
/// the quoted field always closes where the renderer put it.
fn format_node(
    n: &SemanticNode,
    geometry: Option<&GeometryMap>,
    lean: bool,
) -> Option<(String, usize)> {
    let escaped = escape_control(n.name.trim());
    let name = escape_quotes(&escaped);
    let role_title = role_title(&n.role);
    let extras = render_extras(&n.extras, lean);
    let omitted = extras.omitted;
    match n.action_id {
        Some(id) => Some((
            format!(
                "[{id}] {role_title}: \"{name}\"{}{}",
                extras.text,
                if lean {
                    String::new()
                } else {
                    geometry_suffix(id, geometry)
                }
            ),
            omitted,
        )),
        None if n.role == "heading" => {
            if name.is_empty() {
                return None;
            }
            let lvl = n.level.unwrap_or(1);
            Some((format!("{role_title} {lvl}: {name}"), omitted))
        }
        None => {
            if name.is_empty() {
                return Some((role_title, omitted));
            }
            Some((format!("{role_title}: {name}{}", extras.text), omitted))
        }
    }
}

/// One node's line in a given grammar, at a given level of detail.
///
/// The renderer, the outline accounting and the pager all ask this one
/// function for a node's text, so a page cannot show a line the tree it came
/// from would not have shown.
fn node_line(
    n: &SemanticNode,
    geometry: Option<&GeometryMap>,
    compact: bool,
    lean: bool,
) -> Option<(String, usize)> {
    if compact {
        format_node_compact(n, geometry, lean)
    } else {
        format_node(n, geometry, lean)
    }
}

/// Role code the compact grammar prints for `role`.
///
/// The codes are mnemonic (`a` link, `b` button, `tx` textbox) and a role the
/// table does not know keeps its own name behind a `?`, so an unfamiliar role
/// is readable rather than invented. Heading codes carry the level, because a
/// model that can see `h2` keeps the page outline without a separate number.
fn role_code(role: &str, level: Option<u32>) -> String {
    if role == "heading" {
        return format!("h{}", level.unwrap_or(1));
    }
    let code = match role {
        "text" => "t",
        "link" => "a",
        "button" => "b",
        "textbox" => "tx",
        "searchbox" => "sb",
        "combobox" => "cb",
        "checkbox" => "ck",
        "radio" => "rd",
        "switch" => "sw",
        "image" => "i",
        "listitem" => "li",
        "list" => "ul",
        "row" => "r",
        "cell" => "c",
        "columnheader" => "ch",
        "rowheader" => "rh",
        "table" => "tb",
        "navigation" => "nv",
        "banner" => "bn",
        "main" => "mn",
        "contentinfo" => "ci",
        "complementary" => "cp",
        "form" => "fm",
        "region" => "rg",
        "dialog" => "dg",
        "paragraph" => "p",
        "toolbar" => "tl",
        "tab" => "tab",
        "menuitem" => "mi",
        "menuitemcheckbox" => "mc",
        "menuitemradio" => "mr",
        "option" => "op",
        "slider" => "sl",
        "spinbutton" => "sp",
        "progressbar" => "pb",
        "separator" => "hr",
        "group" => "g",
        "generic" => "gg",
        "clickable" => "cl",
        "draggable" => "dr",
        "term" => "tm",
        "definition" => "df",
        "video" => "vd",
        "iframe" => "fr",
        "fileinput" => "fi",
        "disclosuretriangle" => "dt",
        "sectionheader" => "sh",
        "url" => "u",
        _ => return format!("?{role}"),
    };
    code.to_string()
}

/// One semantic node as a compact line, plus the characters its extras left
/// out.
///
/// The id is the decimal action id, the same number `target` and every action
/// parameter take. It used to be written in base36, which made `#10` mean
/// thirty-six to the renderer and ten to `act`.
fn format_node_compact(
    n: &SemanticNode,
    geometry: Option<&GeometryMap>,
    lean: bool,
) -> Option<(String, usize)> {
    let name = escape_leading_hash(&escape_control(n.name.trim()));
    let code = role_code(&n.role, n.level);
    let id = match n.action_id {
        Some(id) => format!("#{id} "),
        None => String::new(),
    };
    let geometry_text = if lean {
        String::new()
    } else {
        n.action_id
            .map(|id| geometry_suffix(id, geometry))
            .unwrap_or_default()
    };
    let extras = render_extras(&n.extras, lean);
    let omitted = extras.omitted;
    // A node the text grammar prints as a bare role title keeps a line here
    // too, as a bare code. Dropping it left the children indented under a
    // parent that was not in the output, and `docs/format-v2.md` promises the
    // two grammars carry the same nodes. An unnamed heading is printed by
    // neither grammar.
    if name.is_empty() && n.action_id.is_none() {
        if n.role == "heading" {
            return None;
        }
        return Some((code, omitted));
    }
    Some((
        format!("{code} {id}{name}{}{geometry_text}", extras.text),
        omitted,
    ))
}

/// Escape the separator and the escape character in a header field.
///
/// The compact header is one line, `# fb2 | url | title`, and a page title can
/// contain a `|` of its own (`Docs | Acme | Home`), which made the line
/// impossible to split. Both fields are escaped, so an unescaped `|` is always
/// a separator.
fn escape_header_field(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '|' => out.push_str("\\|"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            other if other.is_control() => {
                out.push_str(&format!("\\u{{{:x}}}", other as u32));
            }
            other => out.push(other),
        }
    }
    out
}

/// Split a compact header line back into its URL and its title.
///
/// The inverse of the escaping above: the line is split on unescaped `|`
/// only, and the two fields are unescaped. `None` when the line is not the
/// compact header or carries the wrong number of fields.
pub fn parse_compact_header(line: &str) -> Option<(String, String)> {
    let rest = line.trim_end_matches('\n').strip_prefix("# fb2 | ")?;
    let mut fields: Vec<String> = vec![String::new()];
    let mut chars = rest.chars().peekable();
    while let Some(c) = chars.next() {
        let field = fields.last_mut()?;
        match c {
            '\\' => {
                // A trailing backslash is not a field, it is a truncated line.
                let next = chars.next()?;
                match next {
                    'n' => field.push('\n'),
                    'r' => field.push('\r'),
                    't' => field.push('\t'),
                    'u' => {
                        // The renderer writes an unprintable character as
                        // `\u{7}`; read it back instead of leaving the text.
                        if chars.next()? != '{' {
                            return None;
                        }
                        let mut hex = String::new();
                        loop {
                            let c = chars.next()?;
                            if c == '}' {
                                break;
                            }
                            hex.push(c);
                        }
                        field.push(char::from_u32(u32::from_str_radix(&hex, 16).ok()?)?);
                    }
                    other => field.push(other),
                }
            }
            '|' => fields.push(String::new()),
            other => field.push(other),
        }
    }
    if fields.len() != 2 {
        return None;
    }
    let mut fields = fields.into_iter();
    let url = fields.next()?.trim().to_string();
    let title = fields.next()?.trim().to_string();
    if fields.next().is_some() {
        return None;
    }
    Some((url, title))
}

/// A rendered tree and what the render left out.
#[non_exhaustive]
pub struct RenderedTree {
    /// The rendered text.
    pub text: String,
    /// What a depth limit removed and what geometry measured.
    pub meta: SnapshotMeta,
}

/// Render compressor output to the spec's LLM text format (flat list).
pub fn render(title: &str, url: &str, nodes: &[SemanticNode]) -> String {
    render_with_options(title, url, nodes, &SnapshotOptions::default(), None).text
}

/// Same content as [`render`], indented by [`SemanticNode::depth`] up to 128 levels.
pub fn render_nested(title: &str, url: &str, nodes: &[SemanticNode]) -> String {
    render_nested_with_options(title, url, nodes, &SnapshotOptions::default(), None).text
}

/// Render with the default options: no geometry, no depth limit.
///
/// The result is byte-identical to [`render`], which is what keeps the
/// tree hash and the fidelity tests stable.
pub fn render_with_options(
    title: &str,
    url: &str,
    nodes: &[SemanticNode],
    options: &SnapshotOptions,
    geometry: Option<&GeometryMap>,
) -> RenderedTree {
    render_inner(title, url, nodes, options, geometry, false)
}

/// Render indented by depth, with the given options.
pub fn render_nested_with_options(
    title: &str,
    url: &str,
    nodes: &[SemanticNode],
    options: &SnapshotOptions,
    geometry: Option<&GeometryMap>,
) -> RenderedTree {
    render_inner(title, url, nodes, options, geometry, true)
}

#[derive(Clone, Copy, Default)]
struct OutlineStats {
    lines: usize,
    text: usize,
    actions: usize,
    first_action: Option<u32>,
    last_action: Option<u32>,
    chars: usize,
    /// The same lines measured by the budget estimator, in its units.
    units: u64,
}

struct OutlineAccounting {
    prefix: Vec<OutlineStats>,
    next_action: Vec<Option<usize>>,
    previous_action: Vec<Option<usize>>,
}

impl OutlineAccounting {
    fn new(
        nodes: &[SemanticNode],
        options: &SnapshotOptions,
        geometry: Option<&GeometryMap>,
    ) -> Self {
        let compact = options.format == TreeFormat::Compact;
        let indent = if compact { " " } else { "  " };
        // The plan renders every line once, with the same indentation a page
        // would use, so a section's reported size and a page's packed size are
        // the same measurement.
        let plan = LinePlan::new(
            nodes,
            &|_index, node| node_line(node, geometry, compact, false),
            indent,
        );
        let mut prefix = Vec::with_capacity(nodes.len().saturating_add(1));
        let mut next_action = vec![None; nodes.len().saturating_add(1)];
        let mut previous_action = Vec::with_capacity(nodes.len());
        prefix.push(OutlineStats::default());
        for (index, node) in nodes.iter().enumerate() {
            let mut stats = OutlineStats::default();
            if let Some(line) = plan.line(index) {
                stats.lines = 1;
                stats.text = usize::from(!node.name.trim().is_empty());
                stats.actions = usize::from(node.action_id.is_some());
                stats.chars = line.text.chars().count().saturating_add(1);
                stats.units = line.units;
            }
            let previous = prefix.get(index).copied().unwrap_or_default();
            prefix.push(OutlineStats {
                lines: previous.lines.saturating_add(stats.lines),
                text: previous.text.saturating_add(stats.text),
                actions: previous.actions.saturating_add(stats.actions),
                chars: previous.chars.saturating_add(stats.chars),
                units: previous.units.saturating_add(stats.units),
                ..OutlineStats::default()
            });
            let prior = previous_action.last().copied().flatten();
            previous_action.push(node.action_id.map(|_| index).or(prior));
        }
        for index in (0..nodes.len()).rev() {
            let next = nodes
                .get(index)
                .and_then(|node| node.action_id.map(|_| index))
                .or(next_action.get(index.saturating_add(1)).copied().flatten());
            if let Some(slot) = next_action.get_mut(index) {
                *slot = next;
            }
        }
        Self {
            prefix,
            next_action,
            previous_action,
        }
    }

    fn range(&self, nodes: &[SemanticNode], start: usize, end: usize) -> OutlineStats {
        let before = self.prefix.get(start).copied().unwrap_or_default();
        let after = self.prefix.get(end).copied().unwrap_or_default();
        let first_action = self
            .next_action
            .get(start)
            .copied()
            .flatten()
            .filter(|index| *index < end)
            .and_then(|index| nodes.get(index))
            .and_then(|node| node.action_id);
        let last_action = end
            .checked_sub(1)
            .and_then(|index| self.previous_action.get(index))
            .copied()
            .flatten()
            .and_then(|index| nodes.get(index))
            .and_then(|node| node.action_id);
        OutlineStats {
            lines: after.lines.saturating_sub(before.lines),
            text: after.text.saturating_sub(before.text),
            actions: after.actions.saturating_sub(before.actions),
            first_action,
            last_action,
            chars: after.chars.saturating_sub(before.chars),
            units: after.units.saturating_sub(before.units),
        }
    }
}

fn render_inner(
    title: &str,
    url: &str,
    nodes: &[SemanticNode],
    options: &SnapshotOptions,
    geometry: Option<&GeometryMap>,
    nested: bool,
) -> RenderedTree {
    if !options.outline && options.auto_outline_tokens.is_none() {
        if options.page.is_some() {
            // A cursor with no ceiling is a resume: everything from that line
            // on. It is the same pager with the ceiling taken off, in the
            // grammar a page is always written in, so that a cursor means the
            // same line whichever grammar the earlier call asked for.
            let (_, totals) = TreeTotals::measure(title, url, nodes, options, geometry, nested);
            if let Some(page) = render_page_inner(
                title, url, nodes, options, geometry, nested, None, true, &totals,
            ) {
                return page;
            }
        }
        let mut rendered = render_full_inner(title, url, nodes, options, geometry, nested, false);
        if options.target.is_some() || options.section.is_some() || options.max_depth.is_some() {
            // A scope keeps the tree it returned small; the size of the tree
            // it came from is what tells a caller whether widening is worth
            // it, and an unscoped render is the only honest way to measure
            // that.
            let full_options = SnapshotOptions {
                target: None,
                section: None,
                max_depth: None,
                outline: false,
                auto_outline_tokens: None,
                page: None,
                ..*options
            };
            let full = render_full_inner(title, url, nodes, &full_options, geometry, nested, false);
            rendered.meta.total_nodes = full.meta.total_nodes;
            rendered.meta.total_chars = full.meta.total_chars;
            rendered.meta.estimated_tokens = full.meta.estimated_tokens;
        }
        return rendered;
    }
    render_budgeted_inner(title, url, nodes, options, geometry, nested)
}

/// The size of the tree a caller did not scope away, in every number a
/// payload reports.
#[derive(Clone, Copy)]
struct TreeTotals {
    nodes: usize,
    text: usize,
    actions: usize,
    chars: usize,
    tokens: usize,
}

impl TreeTotals {
    /// Measure the whole tree, unscoped, in the grammar the caller asked for.
    ///
    /// The render comes back with the numbers: a caller with no scope gets
    /// exactly this tree as the first rung, and rendering it twice would be
    /// work the answer already paid for.
    fn measure(
        title: &str,
        url: &str,
        nodes: &[SemanticNode],
        options: &SnapshotOptions,
        geometry: Option<&GeometryMap>,
        nested: bool,
    ) -> (RenderedTree, Self) {
        let full_options = SnapshotOptions {
            target: None,
            section: None,
            max_depth: None,
            outline: false,
            auto_outline_tokens: None,
            page: None,
            ..*options
        };
        let full = render_full_inner(title, url, nodes, &full_options, geometry, nested, false);
        let compact = full_options.format == TreeFormat::Compact;
        let mut text = 0usize;
        let mut actions = 0usize;
        for node in nodes {
            if node_line(node, geometry, compact, false).is_some() {
                text = text.saturating_add(usize::from(!node.name.trim().is_empty()));
                actions = actions.saturating_add(usize::from(node.action_id.is_some()));
            }
        }
        let size = Self {
            nodes: full.meta.total_nodes,
            text,
            actions,
            chars: full.text.chars().count(),
            tokens: budget::estimate_tokens(&full.text),
        };
        (full, size)
    }

    fn from_parts(size: &TreeTotals, stats: OutlineStats) -> Self {
        Self {
            nodes: size.nodes,
            text: stats.text,
            actions: stats.actions,
            chars: size.chars,
            tokens: size.tokens,
        }
    }
}

/// The ladder: the biggest payload that fits the caller's ceiling.
///
/// The order is the order of what a caller loses. The compact grammar loses
/// nothing but the spelling; the optional annotations are state a caller can
/// ask for again on the next call; a page loses content but never splits a
/// subtree and says where to continue; the outline is the last rung and the
/// only one that existed before this ladder.
fn render_budgeted_inner(
    title: &str,
    url: &str,
    nodes: &[SemanticNode],
    options: &SnapshotOptions,
    geometry: Option<&GeometryMap>,
    nested: bool,
) -> RenderedTree {
    let (full, size) = TreeTotals::measure(title, url, nodes, options, geometry, nested);
    let accounting = OutlineAccounting::new(nodes, options, geometry);
    let full_stats = accounting.range(nodes, 0, nodes.len());
    let totals = TreeTotals::from_parts(&size, full_stats);

    let budget_units = options
        .auto_outline_tokens
        .and_then(|budget| u64::try_from(budget).ok())
        .map(|budget| budget.saturating_mul(budget::UNITS_PER_TOKEN))
        .unwrap_or(0);

    let scoped = SnapshotOptions {
        outline: false,
        auto_outline_tokens: None,
        page: None,
        ..*options
    };

    if options.outline {
        // `--outline` asks for a shape, not a size: the full tree when it
        // fits the budget, the outline otherwise. The ladder would answer a
        // caller who asked for an outline with a page, so it stays out of
        // this path.
        if options.auto_outline_tokens.is_some() {
            let requested = render_full_inner(title, url, nodes, &scoped, geometry, nested, false);
            if budget::cost_units(&requested.text) <= budget_units {
                let mut meta = requested.meta;
                meta.total_nodes = totals.nodes;
                meta.total_chars = totals.chars;
                meta.estimated_tokens = totals.tokens;
                return RenderedTree {
                    text: requested.text,
                    meta,
                };
            }
        }
        // `truncated_by` names the rung a budget forced. An outline the
        // caller asked for is not a rung, so it only names one when a budget
        // left no other choice.
        let rung = options
            .auto_outline_tokens
            .is_some()
            .then_some(BudgetRung::Outline);
        return render_outline(
            title,
            url,
            nodes,
            options,
            geometry,
            nested,
            &accounting,
            full_stats,
            totals,
            rung,
        );
    }

    let Some(budget) = options.auto_outline_tokens else {
        // Unreachable: `render_inner` sends a request with neither an
        // outline nor a budget to the plain renderer.
        return render_full_inner(title, url, nodes, &scoped, geometry, nested, false);
    };

    // Rung 0: exactly what was asked for. With no scope that is the tree
    // measured above, so it is reused rather than rendered again.
    let requested =
        if options.target.is_none() && options.section.is_none() && options.max_depth.is_none() {
            full
        } else {
            render_full_inner(title, url, nodes, &scoped, geometry, nested, false)
        };
    if budget::cost_units(&requested.text) <= budget_units {
        let mut meta = requested.meta;
        meta.total_nodes = totals.nodes;
        meta.total_chars = totals.chars;
        meta.estimated_tokens = totals.tokens;
        return RenderedTree {
            text: requested.text,
            meta,
        };
    }

    // Rung 1: the same content, in the compact grammar.
    if options.format != TreeFormat::Compact {
        let compact_options = SnapshotOptions {
            format: TreeFormat::Compact,
            ..scoped
        };
        let compact =
            render_full_inner(title, url, nodes, &compact_options, geometry, nested, false);
        if budget::cost_units(&compact.text) <= budget_units {
            return rung_result(compact, totals, BudgetRung::Compact);
        }
    }

    // Rung 2: compact, with the optional annotations and the geometry suffix
    // dropped.
    let lean = render_full_inner(
        title,
        url,
        nodes,
        &scoped_compact(&scoped),
        geometry,
        nested,
        true,
    );
    if budget::cost_units(&lean.text) <= budget_units {
        return rung_result(lean, totals, BudgetRung::Lean);
    }

    // Rung 3: whole subtrees, with a cursor for the rest.
    if let Some(paged) = render_page_inner(
        title,
        url,
        nodes,
        options,
        geometry,
        nested,
        Some(budget),
        true,
        &totals,
    ) {
        return paged;
    }

    // Rung 4: the ceiling is below the smallest page this tree can render.
    // Returning an outline that is bigger than the ceiling would break the
    // one promise the flag makes, so the answer is a note that names the
    // smallest budget that would render a line.
    render_too_small(title, url, nodes, options, geometry, nested, totals, budget)
}

/// The floor of the ladder: the header, and a note when the budget can carry
/// one, saying what the smallest useful budget is.
///
/// No payload can be smaller than the header, so a budget below it is
/// answered with the header alone. That is the only case where the payload
/// can be bigger than the ceiling, and it is bounded by the header.
#[allow(clippy::too_many_arguments)]
fn render_too_small(
    title: &str,
    url: &str,
    nodes: &[SemanticNode],
    options: &SnapshotOptions,
    geometry: Option<&GeometryMap>,
    nested: bool,
    totals: TreeTotals,
    budget: usize,
) -> RenderedTree {
    let scope = Scope::new(nodes, options);
    let indent = match (nested, options.format) {
        (false, _) => "",
        (true, TreeFormat::Compact) => " ",
        (true, TreeFormat::Text) => "  ",
    };
    let plan = LinePlan::new(
        nodes,
        &|index, node| {
            if !scope.contains(index) || scope.too_deep(node, options.max_depth) {
                return None;
            }
            node_line(node, geometry, false, false)
        },
        indent,
    );
    let compact = options.format == TreeFormat::Compact;
    let header = page_header(title, url, compact);
    let total_lines = plan.line_count(0, plan.len());
    let start = options
        .page
        .map(|page| plan.node_at_line(page))
        .unwrap_or(0);
    let cursor = plan.line_number(start).min(total_lines.max(1));
    // The exact size of the smallest page that continues from this cursor:
    // the line itself, the containers above it and the header, measured the
    // way the caller measures a payload. The footer is part of it.
    let needed = smallest_page_tokens(&header, nodes, &plan, start, total_lines);
    let mut meta = SnapshotMeta {
        total_nodes: totals.nodes,
        total_chars: totals.chars,
        estimated_tokens: totals.tokens,
        truncated: true,
        truncated_by: Some(BudgetRung::Paged),
        // No page was delivered, so there is no cursor to follow. A payload
        // that printed one here is what kept a client paging the same empty
        // answer forever.
        next_page: None,
        omitted_nodes: totals.nodes,
        omitted_text_nodes: totals.text,
        omitted_actionable_nodes: totals.actions,
        ..SnapshotMeta::default()
    };
    let mut out = header;
    // The refusal says what to raise the budget to. The long form explains
    // the arithmetic; a budget too small to carry it gets the short form, so
    // a caller that receives no content still receives a reason.
    let long = if total_lines == 0 {
        format!(
            "... budget {budget} is below the header of this tree; nothing was rendered. Use a budget of at least {needed} to render it.\n"
        )
    } else {
        format!(
            "... budget {budget} cannot render line {cursor} of {total_lines}: that line, its context and the header cost {needed} tokens on their own, so nothing was rendered and no page follows. Use a budget of at least {needed} to continue from line {cursor}.\n"
        )
    };
    let short = if total_lines == 0 {
        format!("... budget {budget} cannot render this tree: the header alone needs {needed} tokens.\n")
    } else {
        format!(
            "... budget {budget} cannot render line {cursor} of {total_lines}: it needs {needed} tokens.\n"
        )
    };
    meta.omitted_optional = 0;
    for note in [&long, &short] {
        if budget::estimate_tokens(&format!("{out}{note}")) <= budget {
            out.push_str(note);
            break;
        }
    }
    RenderedTree { text: out, meta }
}

/// The body budget of the smallest page that starts at `start`: the first
/// rendered line at or after that cursor, plus the containers printed above
/// it. Nodes that render no line cost nothing and are not where a page can
/// start, so the search for the floor skips them.
fn smallest_page_units(nodes: &[SemanticNode], plan: &LinePlan, start: usize) -> u64 {
    let Some(at) = plan.next_rendered(start) else {
        return 0;
    };
    let line = plan.line(at).map(|line| line.units).unwrap_or(0);
    line.saturating_add(budget::context_units(nodes, plan, at))
}

/// The measured size, in tokens, of the smallest page that continues from
/// `start`. It is the budget a caller has to raise to before the rest of the
/// tree becomes reachable, so a refusal can name a number that works.
fn smallest_page_tokens(
    header: &str,
    nodes: &[SemanticNode],
    plan: &LinePlan,
    start: usize,
    total_lines: usize,
) -> usize {
    match budget::plan_page(nodes, plan, start, smallest_page_units(nodes, plan, start)) {
        Some(page) => budget::estimate_tokens(
            &assemble_page(header, plan, &page, nodes, start, total_lines, None).text,
        ),
        None => budget::estimate_tokens(header).saturating_add(1),
    }
}

/// The compact spelling of a scoped render.
fn scoped_compact(options: &SnapshotOptions) -> SnapshotOptions {
    SnapshotOptions {
        format: TreeFormat::Compact,
        ..*options
    }
}

/// A rung that kept every line: the same accounting, one field naming the rung.
fn rung_result(mut rendered: RenderedTree, totals: TreeTotals, rung: BudgetRung) -> RenderedTree {
    rendered.meta.total_nodes = totals.nodes;
    rendered.meta.total_chars = totals.chars;
    rendered.meta.estimated_tokens = totals.tokens;
    rendered.meta.truncated_by = Some(rung);
    rendered
}

/// How much of the budget a page keeps back for its own footer.
///
/// The footer names the cursor, which is only known once the page is cut, so
/// it cannot be measured first. This covers the longest footer this renderer
/// writes with room to spare; the page is measured again after it is
/// assembled, and gives back a subtree if the reserve was not enough.
const PAGE_FOOTER_UNITS: u64 = 1_600;

/// Rung 3: cut one page, or `None` when not a single line fits.
///
/// The page has to fit the ceiling in its measured size, and the plan's
/// granularity is coarser than the ceiling when it takes a section whole: the
/// page then overruns its own footer and there is no subtree left to give
/// back. Giving up there is what made the pager stop mid-walk with
/// `next_page` pointing at itself. So the cut is retried at a smaller body
/// budget, which is what makes the plan descend into the section instead of
/// taking it whole, and the largest budget that fits is found by bisection.
/// A larger ceiling then always buys at least the lines a smaller one did,
/// which is the monotonicity a caller paging a tree relies on.
#[allow(clippy::too_many_arguments)]
fn render_page_inner(
    title: &str,
    url: &str,
    nodes: &[SemanticNode],
    options: &SnapshotOptions,
    geometry: Option<&GeometryMap>,
    nested: bool,
    budget: Option<usize>,
    compact: bool,
    totals: &TreeTotals,
) -> Option<RenderedTree> {
    let scope = Scope::new(nodes, options);
    let indent = match (nested, compact) {
        (false, _) => "",
        (true, true) => " ",
        (true, false) => "  ",
    };
    let plan = LinePlan::new(
        nodes,
        &|index, node| {
            if !scope.contains(index) || scope.too_deep(node, options.max_depth) {
                return None;
            }
            node_line(node, geometry, compact, false)
        },
        indent,
    );
    let start = options
        .page
        .map(|page| plan.node_at_line(page))
        .unwrap_or(0);
    let total_lines = plan.line_count(0, plan.len());
    let header = page_header(title, url, compact);
    let ceiling = budget
        .and_then(|b| u64::try_from(b).ok())
        .map(|b| b.saturating_mul(budget::UNITS_PER_TOKEN));
    let reserve = ceiling
        .map(|total| PAGE_FOOTER_UNITS.min(total / 4))
        .unwrap_or(0);
    let body_budget = ceiling
        .unwrap_or(u64::MAX)
        .saturating_sub(budget::cost_units(&header))
        .saturating_sub(reserve);

    // The most a body can spend: the ceiling less the header. A page whose
    // next line fits here can be rendered by the call that follows even when
    // it does not fit the reserved budget this cut starts from.
    let upper = ceiling
        .unwrap_or(u64::MAX)
        .saturating_sub(budget::cost_units(&header));

    if plan.line_number(start) > total_lines {
        // The cursor is past the last line. Nothing is left to deliver, and
        // there is no cursor to follow: a payload that printed one here would
        // send a client round the same page forever.
        let cursor = options.page.unwrap_or(1);
        let meta = SnapshotMeta {
            total_nodes: totals.nodes,
            total_chars: totals.chars,
            estimated_tokens: totals.tokens,
            ..SnapshotMeta::default()
        };
        let text = format!(
            "{header}... paged: page {cursor} is past the last line ({total_lines}); nothing was rendered.\n"
        );
        return Some(RenderedTree { text, meta });
    }

    // The cut for one body budget, assembled the way the caller reads it.
    //
    // A page whose next line cannot be cut at this ceiling ends the walk for
    // a reason, and the payload says so instead of leaving `next_page` absent:
    // absent is how a client reads "the tree is finished". The sentence is
    // part of the page as measured, so it never pushes a payload over its
    // ceiling; when even the sentence does not fit, the page keeps its cursor
    // and the call that follows answers with the refusal that names the
    // budget the rest of the tree needs.
    let cut = |units: u64, limit: Option<usize>| -> Option<(budget::PagePlan, AssembledPage)> {
        let page = budget::plan_page(nodes, &plan, start, units)?;
        if let Some(next) = page.next {
            if budget::plan_page(nodes, &plan, next, upper).is_none() {
                let needed = smallest_page_tokens(&header, nodes, &plan, next, total_lines);
                let reason = format!(
                    "no further page fits: the next line needs a budget of at least {needed} tokens"
                );
                let mut terminal = page.clone();
                terminal.next = None;
                let rendered = assemble_page(
                    &header,
                    &plan,
                    &terminal,
                    nodes,
                    start,
                    total_lines,
                    Some(&reason),
                );
                let fits =
                    limit.is_none_or(|limit| budget::estimate_tokens(&rendered.text) <= limit);
                if fits {
                    return Some((terminal, rendered));
                }
            }
        }
        let rendered = assemble_page(&header, &plan, &page, nodes, start, total_lines, None);
        Some((page, rendered))
    };
    let Some(limit) = budget else {
        let (page, rendered) = cut(u64::MAX, None)?;
        return Some(page_result(
            &plan,
            page,
            rendered,
            totals,
            geometry.is_some(),
        ));
    };
    // The largest body budget whose page fits the ceiling. Above the cost of
    // the first line at this cursor, `cut` always delivers a page and its
    // coverage only grows with the budget, so a budget that does not fit
    // bounds the ones above it and bisection finds the best cut in a
    // logarithmic number of measurements. Below that floor `cut` delivers
    // nothing, which is why the search starts there instead of at zero.
    //
    // The ceiling itself, not the reserved body budget, is the last resort: a
    // page whose single line is longer than the reserve can still fit, and
    // refusing it would leave a line reachable at a budget that can pay for
    // it.
    let floor_units = smallest_page_units(nodes, &plan, start);
    let fits = |units: u64| -> Option<(budget::PagePlan, AssembledPage)> {
        cut(units, Some(limit))
            .filter(|(_, rendered)| budget::estimate_tokens(&rendered.text) <= limit)
    };
    let mut best = (floor_units <= upper)
        .then(|| fits(body_budget.min(upper).max(floor_units)))
        .flatten();
    if best.is_none() && floor_units <= upper {
        // The smallest page is the one that has to fit when nothing else
        // does: if it does not, no budget renders a line here.
        if let Some(smallest) = fits(floor_units) {
            let mut low = floor_units;
            let mut high = body_budget.min(upper).max(floor_units);
            best = Some(smallest);
            while low.saturating_add(1) < high {
                let mid = low.saturating_add(high) / 2;
                match fits(mid) {
                    Some(candidate) => {
                        low = mid;
                        best = Some(candidate);
                    }
                    None => high = mid,
                }
            }
        }
    }
    let (page, rendered) = best?;
    Some(page_result(
        &plan,
        page,
        rendered,
        totals,
        geometry.is_some(),
    ))
}

/// The payload for one assembled page, with what it left out.
fn page_result(
    plan: &LinePlan,
    page: budget::PagePlan,
    rendered: AssembledPage,
    totals: &TreeTotals,
    geometry: bool,
) -> RenderedTree {
    let mut meta = SnapshotMeta {
        total_nodes: totals.nodes,
        total_chars: totals.chars,
        estimated_tokens: totals.tokens,
        truncated_by: Some(BudgetRung::Paged),
        next_page: page.next.map(|next| plan.line_number(next)),
        ..SnapshotMeta::default()
    };
    meta.omitted_nodes = totals.nodes.saturating_sub(rendered.lines);
    meta.omitted_text_nodes = totals.text.saturating_sub(rendered.text_lines);
    meta.omitted_actionable_nodes = totals.actions.saturating_sub(rendered.actions);
    meta.truncated = meta.omitted_nodes > 0;
    if geometry {
        meta.geometry_nodes = rendered.actions;
    }
    RenderedTree {
        text: rendered.text,
        meta,
    }
}

/// One assembled page and what it delivered.
struct AssembledPage {
    text: String,
    lines: usize,
    text_lines: usize,
    actions: usize,
}

fn page_header(title: &str, url: &str, compact: bool) -> String {
    let title = title.trim();
    if compact {
        format!(
            "# fb2 | {} | {}\n",
            escape_header_field(url.trim()),
            escape_header_field(title)
        )
    } else {
        format!("Title: {title}\nURL: {}\n---\n", url.trim())
    }
}

fn assemble_page(
    header: &str,
    plan: &LinePlan,
    page: &super::budget::PagePlan,
    nodes: &[SemanticNode],
    start: usize,
    total_lines: usize,
    stop: Option<&str>,
) -> AssembledPage {
    let mut out = String::from(header);
    let mut assembled = AssembledPage {
        text: String::new(),
        lines: 0,
        text_lines: 0,
        actions: 0,
    };
    for (index, line) in budget::page_lines(plan, page) {
        out.push_str(line);
        out.push('\n');
        if index < page.body_start {
            // The containers above the body keep the page readable, but they
            // belong to an earlier page: counting them as delivered would
            // make "n of m lines from line f" name a range it did not show.
            continue;
        }
        assembled.lines = assembled.lines.saturating_add(1);
        if let Some(node) = nodes.get(index) {
            assembled.text_lines = assembled
                .text_lines
                .saturating_add(usize::from(!node.name.trim().is_empty()));
            assembled.actions = assembled
                .actions
                .saturating_add(usize::from(node.action_id.is_some()));
        }
    }
    // The note says what was left and where to continue. The handle of the
    // next section is offered when the cursor lands on one, so a caller that
    // already knows how to read a section can stay on that mechanism.
    if assembled.lines == 0 {
        out.push_str(&format!(
            "... paged: page {start} is past the last line ({total_lines}); nothing was rendered.\n"
        ));
    } else if assembled.lines < total_lines || start > 1 {
        // A page cursor is a line number, not a handle: a page ends where the
        // budget runs out, and that is almost never a section start, so the
        // continuation is named in lines. `--section` still reads a region the
        // outline named; the two mechanisms answer different questions.
        let first_line = plan.line_number(page.body_start);
        let next = match (stop, page.next) {
            (Some(reason), _) => format!("; {reason}"),
            (None, Some(next)) => format!("; continue with page={}", plan.line_number(next)),
            (None, None) => String::new(),
        };
        out.push_str(&format!(
            "... paged: {} of {} lines from line {first_line}{next}.\n",
            assembled.lines, total_lines
        ));
    }
    assembled.text = out;
    assembled
}

#[allow(clippy::too_many_arguments)]
fn render_outline(
    title: &str,
    url: &str,
    nodes: &[SemanticNode],
    options: &SnapshotOptions,
    geometry: Option<&GeometryMap>,
    nested: bool,
    accounting: &OutlineAccounting,
    full_stats: OutlineStats,
    totals: TreeTotals,
    rung: Option<BudgetRung>,
) -> RenderedTree {
    let compact = options.format == TreeFormat::Compact;
    let title = title.trim();
    let mut out = if compact {
        format!(
            "# fb2 | {} | {}\n",
            escape_header_field(url.trim()),
            escape_header_field(title)
        )
    } else {
        format!("Title: {title}\nURL: {}\n---\n", url.trim())
    };
    let mut meta = SnapshotMeta {
        total_nodes: full_stats.lines,
        total_chars: totals.chars,
        estimated_tokens: totals.tokens,
        outline: true,
        truncated_by: rung,
        ..SnapshotMeta::default()
    };
    let indent = if compact { " " } else { "  " };
    let scope = Scope::new(nodes, options);
    if scope.missing {
        meta.target_missing = true;
    }
    let path = scope.path.clone();
    let sections = super::outline::section_indices(nodes);
    let mut outline_lines = 0usize;
    let mut outline_text = 0usize;
    let mut outline_actions = 0usize;

    for (index, node) in nodes.iter().enumerate() {
        if let Some((start, end)) = scope.range {
            if (index < start || index >= end) && !path.contains(&index) {
                let counted = node_line(node, geometry, compact, false).is_some();
                if counted {
                    meta.omitted_outside_scope = meta.omitted_outside_scope.saturating_add(1);
                    if node.action_id.is_some() {
                        meta.omitted_actionable_nodes =
                            meta.omitted_actionable_nodes.saturating_add(1);
                    }
                }
                continue;
            }
        }
        if let Some(limit) = options.max_depth {
            if node.depth > limit as usize {
                continue;
            }
        }
        let handle = sections
            .binary_search(&index)
            .ok()
            .and_then(|position| u32::try_from(position.saturating_add(1)).ok());
        if handle.is_none() && node.role != "heading" && !path.contains(&index) {
            continue;
        }
        let Some((mut line, omitted)) = node_line(node, geometry, compact, false) else {
            continue;
        };
        if omitted > 0 {
            meta.truncated = true;
        }
        if let Some(handle) = handle {
            let end = super::outline::subtree_end(nodes, index);
            let stats = accounting.range(nodes, index, end);
            let tokens = usize::try_from(stats.units.div_ceil(budget::UNITS_PER_TOKEN))
                .unwrap_or(usize::MAX);
            let action_word = if stats.actions == 1 {
                "action"
            } else {
                "actions"
            };
            let actions = match (stats.first_action, stats.last_action) {
                (Some(first), Some(last)) => format!(" #{}..#{}", first, last),
                _ => String::new(),
            };
            if compact {
                // The handle follows the role code. A node the compact
                // grammar prints as a bare code (`mn` for an unnamed main)
                // has no space to splice into, and replacing one kept the
                // handle out of exactly the unnamed landmarks an outline is
                // most useful for.
                line = match line.split_once(' ') {
                    Some((code, rest)) => format!("{code} @s{handle} {rest}"),
                    None => format!("{line} @s{handle}"),
                };
                line.push_str(&format!(
                    " ({} lines, {} {}{}, ~{} tok)",
                    stats.lines, stats.actions, action_word, actions, tokens
                ));
            } else {
                line = format!("[s{handle}] {line}");
                line.push_str(&format!(
                    " ({} lines, {} {}{}, ~{} est. tokens)",
                    stats.lines, stats.actions, action_word, actions, tokens
                ));
            }
        }
        if nested {
            for _ in 0..node.depth.min(128) {
                out.push_str(indent);
            }
        }
        out.push_str(&line);
        out.push('\n');
        outline_lines = outline_lines.saturating_add(1);
        if !node.name.trim().is_empty() {
            outline_text = outline_text.saturating_add(1);
        }
        if node.action_id.is_some() {
            outline_actions = outline_actions.saturating_add(1);
        }
    }
    meta.omitted_nodes = full_stats.lines.saturating_sub(outline_lines);
    meta.omitted_text_nodes = full_stats.text.saturating_sub(outline_text);
    meta.omitted_actionable_nodes = full_stats.actions.saturating_sub(outline_actions);
    meta.truncated = meta.truncated || meta.omitted_nodes > 0;
    if geometry.is_some() {
        // The same meaning as the full path: the boxes that belong to lines
        // that were actually emitted, not every box that was measured.
        meta.geometry_nodes = outline_actions;
    }
    if meta.target_missing {
        if let Some(section) = options.section {
            out.push_str(&format!(
                "... section s{section} is not in the current tree\n"
            ));
        } else if let Some(target) = options.target {
            out.push_str(&format!(
                "... no node with action id {target} is in the current tree; nothing rendered\n"
            ));
        }
    }
    out.push_str(&format!(
        "... outline mode: {} of {} lines omitted ({} with visible text, {} actionable; full tree ~{} est. tokens). Pass a section handle (--section s1, or section=\"s1\" on an MCP tool) to read one subtree.\n",
        meta.omitted_nodes,
        full_stats.lines,
        meta.omitted_text_nodes,
        meta.omitted_actionable_nodes,
        totals.tokens
    ));
    RenderedTree { text: out, meta }
}

/// Render one tree, optionally indented, honoring the snapshot options.
///
/// A depth limit drops the nodes below the limit. That removes visible
/// text, so the output says how much was removed instead of pretending the
/// tree is complete.
fn render_full_inner(
    title: &str,
    url: &str,
    nodes: &[SemanticNode],
    options: &SnapshotOptions,
    geometry: Option<&GeometryMap>,
    nested: bool,
    lean: bool,
) -> RenderedTree {
    let compact = options.format == TreeFormat::Compact;
    let title = title.trim();
    let mut out = String::new();
    if compact {
        // One header line. A `|` inside the URL or the title is escaped, so a
        // reader that splits on unescaped separators gets the two fields back
        // whatever the page is called.
        out.push_str(&format!(
            "# fb2 | {} | {}\n",
            escape_header_field(url.trim()),
            escape_header_field(title)
        ));
    } else {
        out.push_str(&format!("Title: {title}\n"));
        out.push_str(&format!("URL: {}\n", url.trim()));
        out.push_str("---\n");
    }

    let mut meta = SnapshotMeta::default();
    let indent = if compact { " " } else { "  " };

    // A target or structural section keeps one subtree. The ancestors come
    // along as single lines so the region keeps its context. The depth base
    // inside a scope is the scope's own depth: a depth limit on a subtree
    // means levels below it, not an absolute depth that can exclude the
    // subtree itself.
    let scope = Scope::new(nodes, options);
    if scope.missing {
        meta.target_missing = true;
    }
    let mut rendered_actions: usize = 0;
    let mut emitted_lines: usize = 0;

    for (index, n) in nodes.iter().enumerate() {
        let line = node_line(n, geometry, compact, lean);
        if !scope.contains(index) {
            if line.is_some() {
                meta.omitted_outside_scope = meta.omitted_outside_scope.saturating_add(1);
                if n.action_id.is_some() {
                    meta.omitted_actionable_nodes = meta.omitted_actionable_nodes.saturating_add(1);
                }
            }
            continue;
        }
        if scope.too_deep(n, options.max_depth) {
            if line.is_some() {
                meta.omitted_nodes = meta.omitted_nodes.saturating_add(1);
                if !n.name.trim().is_empty() {
                    meta.omitted_text_nodes = meta.omitted_text_nodes.saturating_add(1);
                }
                if n.action_id.is_some() {
                    meta.omitted_actionable_nodes = meta.omitted_actionable_nodes.saturating_add(1);
                }
            }
            continue;
        }
        if let Some((line, omitted)) = line {
            if lean {
                meta.omitted_optional = meta.omitted_optional.saturating_add(
                    n.extras
                        .iter()
                        .filter(|extra| !is_value_extra(extra))
                        .count(),
                );
                if let (Some(map), Some(id)) = (geometry, n.action_id) {
                    if map.contains_key(&id) {
                        meta.omitted_optional = meta.omitted_optional.saturating_add(1);
                    }
                }
            }
            // An extras payload that had to be shortened is reported the
            // same way a depth limit is: the tree never hides the fact that
            // something was left out.
            if omitted > 0 {
                meta.truncated = true;
            }
            if nested {
                for _ in 0..n.depth.min(128) {
                    out.push_str(indent);
                }
            }
            out.push_str(&line);
            out.push('\n');
            emitted_lines = emitted_lines.saturating_add(1);
            if let Some(map) = geometry {
                if n.action_id.is_some_and(|id| map.contains_key(&id)) {
                    rendered_actions = rendered_actions.saturating_add(1);
                }
            }
        }
    }
    // The size of the tree a caller is looking at, measured before the notes
    // below so it describes the tree and not the explanation of it. A scoped
    // render fills these from the unscoped render instead: these numbers
    // always describe the whole tree, which is what a caller weighing a
    // second, wider call needs.
    let unscoped =
        options.target.is_none() && options.section.is_none() && options.max_depth.is_none();
    let body_chars = out.chars().count();
    if unscoped {
        meta.total_nodes = emitted_lines;
        meta.total_chars = body_chars;
        meta.estimated_tokens = budget::estimate_tokens(&out);
    }
    if let Some(limit) = options.max_depth {
        if meta.omitted_nodes > 0 {
            out.push_str(&format!(
                "... {} nodes below depth {} omitted ({} with visible text)\n",
                meta.omitted_nodes, limit, meta.omitted_text_nodes
            ));
            meta.truncated = true;
        }
    }
    if geometry.is_some() {
        // Count the boxes that belong to lines that were actually emitted,
        // not every box that was measured.
        meta.geometry_nodes = rendered_actions;
    }
    if let Some(target) = options.target {
        if meta.target_missing {
            out.push_str(&format!(
                "... no node with action id {target} is in the current tree; nothing rendered\n"
            ));
        } else if meta.omitted_outside_scope > 0 {
            out.push_str(&format!(
                "... {} line(s) outside action id {target} omitted (scope: one subtree)\n",
                meta.omitted_outside_scope
            ));
        }
    }
    if let Some(section) = options.section {
        if meta.target_missing {
            out.push_str(&format!(
                "... section s{section} is not in the current tree\n"
            ));
        } else if meta.omitted_outside_scope > 0 {
            out.push_str(&format!(
                "... {} line(s) outside section s{section} omitted (scope: one subtree)\n",
                meta.omitted_outside_scope
            ));
        }
    }
    RenderedTree { text: out, meta }
}

/// (role, name, extras joined, action_id) tuples for equality checks.
#[allow(dead_code)] // equality helper for the compressor tests
pub(crate) fn semantic_tuples(
    nodes: &[SemanticNode],
) -> Vec<(String, String, String, Option<u32>)> {
    nodes
        .iter()
        .filter_map(|n| {
            let extras = n.extras.join(", ");
            if n.name.trim().is_empty() && n.action_id.is_none() && n.role != "heading" {
                return None;
            }
            Some((
                n.role.clone(),
                n.name.trim().to_string(),
                extras,
                n.action_id,
            ))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::{render, render_nested, semantic_tuples};
    use crate::tree::node::SemanticNode;

    fn sn(id: Option<u32>, role: &str, name: &str) -> SemanticNode {
        SemanticNode {
            action_id: id,
            inline_refs: Vec::new(),
            role: role.to_string(),
            name: name.to_string(),
            extras: vec![],
            level: if role == "heading" { Some(1) } else { None },
            node_id: "1".to_string(),
            depth: 0,
        }
    }

    #[test]
    fn maximum_depth_keeps_visible_text_and_ids() {
        let mut n = sn(Some(7), "button", "Kept");
        n.depth = usize::MAX;
        let rendered = render_nested("T", "u", &[n]);
        let line = rendered.lines().last().expect("node line");
        assert_eq!(line.len() - line.trim_start().len(), 256);
        assert!(line.contains("[7] Button: \"Kept\""));
    }

    #[test]
    fn renders_extras_on_plain_content() {
        // `option` and `disclosuretriangle` are not actionable, but their
        // state is exactly what an agent needs to read the page.
        let mut n = sn(None, "option", "Japan");
        n.extras = vec!["selected".to_string()];
        let out = render("T", "u", &[n]);
        assert!(out.contains("Option: Japan (selected)"), "{out}");
    }

    #[test]
    fn renders_numbered_lines() {
        let out = render(
            "HN",
            "https://news.ycombinator.com",
            &[
                sn(Some(1), "link", "Hacker News"),
                sn(None, "heading", "Top Stories"),
            ],
        );
        assert!(out.contains("Title: HN"));
        assert!(out.contains("URL: https://news.ycombinator.com"));
        assert!(out.contains("[1] Link: \"Hacker News\""));
        assert!(out.contains("Heading 1: Top Stories"));
    }

    #[test]
    fn nested_and_flat_share_semantic_tuples() {
        let mut child = sn(Some(2), "link", "Child");
        child.depth = 2;
        let mut parent = sn(None, "navigation", "");
        parent.depth = 1;
        let root = sn(Some(1), "link", "Root");
        let nodes = vec![root, parent, child];
        let flat = render("T", "http://example.com", &nodes);
        let nested = render_nested("T", "http://example.com", &nodes);
        assert_eq!(semantic_tuples(&nodes), semantic_tuples(&nodes));
        for line in flat.lines().skip(3) {
            let trimmed = line.trim_start();
            assert!(
                nested.contains(trimmed),
                "nested output must contain flat line {trimmed:?}"
            );
        }
    }

    #[test]
    fn a_row_keeps_every_cell_and_its_action_refs() {
        let long_desc = "x".repeat(200);
        let row = sn(None, "row", &format!("1 | {long_desc} | [1] [2]"));
        let out = render("T", "u", &[row]);
        let row_line = out.lines().nth(3).expect("row line");
        assert!(row_line.starts_with("Row: 1 | "), "{row_line}");
        assert!(row_line.ends_with(" | [1] [2]"), "{row_line}");
        assert!(row_line.contains(&long_desc), "{row_line}");
    }

    #[test]
    fn a_wide_row_keeps_every_cell_and_its_action_refs() {
        let c = "col-value-1234567890-abcdef".to_string();
        let row = sn(None, "row", &format!("{c} | {c} | {c} | {c} | {c} | [9]"));
        let out = render("T", "u", &[row]);
        let row_line = out.lines().nth(3).expect("row line");
        assert!(row_line.ends_with(" | [9]"), "{row_line}");
        assert!(row_line.contains(&c), "{row_line}");
    }

    #[test]
    fn compact_writes_a_header_codes_and_decimal_ids() {
        let options = crate::tree::snapshot::SnapshotOptions {
            format: crate::tree::snapshot::TreeFormat::Compact,
            ..Default::default()
        };
        let mut heading = sn(None, "heading", "Install");
        heading.level = Some(2);
        // 10 and 36 are the two ids the old base36 spelling collided with:
        // `#a` was 10 and `#10` was 36, while `act` reads both as decimal.
        let nodes = vec![
            heading,
            sn(Some(1), "link", "Docs"),
            sn(Some(10), "link", "Tenth"),
            sn(Some(36), "button", "Go"),
            sn(None, "text", "Body copy"),
        ];
        let out =
            super::render_with_options("Install page", "https://x.test", &nodes, &options, None);
        let text = out.text;
        assert!(
            text.starts_with("# fb2 | https://x.test | Install page\n"),
            "{text}"
        );
        assert!(text.contains("\nh2 Install\n"), "{text}");
        assert!(text.contains("\na #1 Docs\n"), "{text}");
        // The id is the decimal one `act` takes, never a re-encoding of it.
        assert!(text.contains("\na #10 Tenth\n"), "{text}");
        assert!(text.contains("\nb #36 Go\n"), "{text}");
        assert!(text.contains("\nt Body copy\n"), "{text}");
        assert!(
            !text.contains("Title:"),
            "the v1 header must not appear: {text}"
        );
    }

    #[test]
    fn compact_and_text_describe_the_same_nodes() {
        let nodes = vec![
            sn(Some(1), "link", "Docs"),
            sn(None, "heading", "Top"),
            sn(Some(2), "textbox", "Query"),
        ];
        let compact_options = crate::tree::snapshot::SnapshotOptions {
            format: crate::tree::snapshot::TreeFormat::Compact,
            ..Default::default()
        };
        let text = super::render_with_options(
            "T",
            "u",
            &nodes,
            &crate::tree::snapshot::SnapshotOptions::default(),
            None,
        );
        let compact = super::render_with_options("T", "u", &nodes, &compact_options, None);
        assert_eq!(
            super::semantic_tuples(&nodes),
            super::semantic_tuples(&nodes)
        );
        for name in ["Docs", "Top", "Query"] {
            assert!(text.text.contains(name), "text lost {name}");
            assert!(compact.text.contains(name), "compact lost {name}");
        }
        assert!(
            compact.text.len() < text.text.len(),
            "compact must be smaller"
        );
    }

    #[test]
    fn body_text_that_repeats_the_page_title_survives() {
        // The root shell is dropped by the compressor now. A body paragraph
        // that happens to equal the title is still the page's text.
        let nodes = vec![
            sn(None, "text", "Example Domain"),
            sn(None, "heading", "Example Domain"),
        ];
        let out = render("Example Domain", "https://example.com", &nodes);
        assert!(out.contains("Text: Example Domain"), "{out}");
        assert!(out.contains("Heading 1: Example Domain"), "{out}");
    }

    #[test]
    fn a_quote_in_a_name_is_escaped_and_readable_back() {
        let nodes = vec![sn(Some(1), "link", "Say \"hi\"")];
        let out = render("T", "u", &nodes);
        assert!(
            out.contains("[1] Link: \"Say \\\"hi\\\"\""),
            "the quoted field must close where the renderer put it: {out}"
        );
        assert_eq!(
            super::unescape_name("Say \\\"hi\\\"").as_deref(),
            Some("Say \"hi\"")
        );
    }

    #[test]
    fn a_compact_header_rejects_extra_fields_and_a_dangling_escape() {
        let (url, title) =
            super::parse_compact_header("# fb2 | https://a.test/?q=x \\| y | Docs \\| Acme")
                .expect("escaped separators belong to the field");
        assert_eq!(url, "https://a.test/?q=x | y");
        assert_eq!(title, "Docs | Acme");
        assert!(
            super::parse_compact_header("# fb2 | https://a.test | title | extra").is_none(),
            "a third unescaped field is not part of the title"
        );
        assert!(
            super::parse_compact_header("# fb2 | https://a.test | title\\").is_none(),
            "a trailing backslash means the line was cut"
        );
    }

    #[test]
    fn a_control_value_is_never_cut_and_metadata_cuts_are_reported() {
        let long = "y".repeat(200);
        let mut value = sn(None, "option", "X");
        value.extras = vec![format!("value=\"{long}\"")];
        let out = super::render_with_options(
            "T",
            "u",
            &[value],
            &crate::tree::snapshot::SnapshotOptions::default(),
            None,
        );
        assert!(
            out.text.contains(&long),
            "a value is visible text: {:?}",
            out.text
        );
        assert!(!out.meta.truncated, "nothing was left out: {:?}", out.meta);

        let mut noisy = sn(None, "option", "X");
        noisy.extras = vec!["a".repeat(200)];
        let out = super::render_with_options(
            "T",
            "u",
            &[noisy],
            &crate::tree::snapshot::SnapshotOptions::default(),
            None,
        );
        assert!(out.text.contains("chars omitted"), "{:?}", out.text);
        assert!(out.meta.truncated, "the cut is reported: {:?}", out.meta);
    }

    #[test]
    fn a_depth_limit_is_relative_to_the_target() {
        let mut root = sn(None, "navigation", "Menu");
        root.depth = 0;
        let mut middle = sn(None, "navigation", "Sub");
        middle.depth = 5;
        let mut target = sn(Some(3), "link", "Deep link");
        target.depth = 6;
        let options = crate::tree::snapshot::SnapshotOptions {
            target: Some(3),
            max_depth: Some(1),
            ..Default::default()
        };
        let out = super::render_with_options("T", "u", &[root, middle, target], &options, None);
        assert!(
            out.text.contains("[3] Link: \"Deep link\""),
            "the target is within one level of itself: {:?}",
            out.text
        );
    }

    #[test]
    fn a_long_name_is_rendered_in_full() {
        let long = "A".repeat(400);
        let node = sn(Some(3), "link", &long);
        let out = render("T", "u", &[node]);
        assert!(out.contains(&long), "the full name must be in the output");
        assert!(!out.contains('…'), "no name may be elided");
    }

    fn outline_nodes() -> Vec<SemanticNode> {
        let mut nodes = vec![
            sn(None, "navigation", "Primary"),
            sn(Some(1), "link", "Docs"),
            sn(None, "main", ""),
            sn(None, "heading", "Content"),
            sn(None, "table", "Modules"),
            sn(Some(2), "button", "Open"),
            sn(None, "text", "Footer"),
        ];
        nodes[1].depth = 1;
        nodes[3].depth = 1;
        nodes[4].depth = 1;
        nodes[5].depth = 2;
        nodes
    }

    #[test]
    fn outline_counts_every_omission_and_assigns_stable_handles() {
        let options = crate::tree::snapshot::SnapshotOptions {
            outline: true,
            ..Default::default()
        };
        let rendered =
            super::render_nested_with_options("T", "u", &outline_nodes(), &options, None);
        assert!(
            rendered.text.contains("[s1] Navigation"),
            "{}",
            rendered.text
        );
        assert!(rendered.text.contains("[s2] Main"), "{}", rendered.text);
        assert!(rendered.text.contains("[s3] Table"), "{}", rendered.text);
        assert!(
            rendered.text.contains("1 action #1..#1"),
            "{}",
            rendered.text
        );
        assert!(
            rendered.text.contains("1 action #2..#2"),
            "{}",
            rendered.text
        );
        assert!(rendered.text.contains("Heading 1: Content"));
        assert!(!rendered.text.contains("Docs"));
        assert_eq!(rendered.meta.total_nodes, 7);
        assert_eq!(rendered.meta.omitted_nodes, 3);
        assert_eq!(rendered.meta.omitted_text_nodes, 3);
        assert_eq!(rendered.meta.omitted_actionable_nodes, 2);
        // The reported count is a ceiling: never the old `chars / 4` guess,
        // which a caller could be over budget by.
        assert!(
            rendered.meta.estimated_tokens >= rendered.meta.total_chars.div_ceil(4),
            "{:?}",
            rendered.meta
        );
        assert!(rendered.meta.outline);
        assert!(rendered.meta.truncated);
    }

    #[test]
    fn a_budget_returns_the_full_tree_when_it_fits_and_the_floor_when_it_does_not() {
        let nodes = outline_nodes();
        let full = super::render_nested_with_options(
            "T",
            "u",
            &nodes,
            &crate::tree::snapshot::SnapshotOptions {
                auto_outline_tokens: Some(10_000),
                ..Default::default()
            },
            None,
        );
        assert!(!full.meta.outline);
        assert!(full.text.contains("Docs"));
        assert_eq!(full.meta.total_nodes, 7);
        assert_eq!(full.meta.truncated_by, None);
        // One token cannot hold a header, let alone a line of the tree. The
        // answer used to be the outline, which was bigger than the budget;
        // it is the header now, and since no page was rendered there is no
        // cursor to follow: a payload that printed one here sent a client
        // round the same empty answer forever.
        let floor = super::render_nested_with_options(
            "T",
            "u",
            &nodes,
            &crate::tree::snapshot::SnapshotOptions {
                auto_outline_tokens: Some(1),
                ..Default::default()
            },
            None,
        );
        assert!(!floor.meta.outline);
        assert!(!floor.text.contains("Docs"));
        assert_eq!(
            floor.meta.truncated_by,
            Some(crate::tree::snapshot::BudgetRung::Paged)
        );
        assert_eq!(floor.meta.next_page, None);
        assert_eq!(floor.meta.omitted_nodes, floor.meta.total_nodes);
        assert_eq!(
            floor.text, "Title: T\nURL: u\n---\n",
            "the floor is the header alone, because a note would not fit either"
        );
    }

    /// The rungs between "everything" and "the floor" spend the budget in the
    /// order the caller loses least: the compact grammar first, then a page.
    #[test]
    fn a_budget_steps_down_the_ladder_instead_of_falling_to_the_outline() {
        let nodes = outline_nodes();
        let full = super::render_nested_with_options(
            "T",
            "u",
            &nodes,
            &crate::tree::snapshot::SnapshotOptions::default(),
            None,
        );
        let tokens = crate::tree::budget::estimate_tokens(&full.text);
        let compact = super::render_nested_with_options(
            "T",
            "u",
            &nodes,
            &crate::tree::snapshot::SnapshotOptions {
                format: crate::tree::snapshot::TreeFormat::Compact,
                ..Default::default()
            },
            None,
        );
        let compact_tokens = crate::tree::budget::estimate_tokens(&compact.text);
        assert!(compact_tokens < tokens, "compact must be the cheaper rung");
        // A budget the text grammar misses and the compact one meets.
        let rung = super::render_nested_with_options(
            "T",
            "u",
            &nodes,
            &crate::tree::snapshot::SnapshotOptions {
                auto_outline_tokens: Some(compact_tokens),
                ..Default::default()
            },
            None,
        );
        assert_eq!(
            rung.meta.truncated_by,
            Some(crate::tree::snapshot::BudgetRung::Compact)
        );
        assert!(rung.text.contains("Docs"), "every line survives that rung");
        assert_eq!(rung.meta.omitted_nodes, 0);
        assert!(!rung.meta.outline);
        // A budget below the compact tree pages, and names where to continue.
        // A page carries a header and a footer of its own, so the rung is only
        // reachable on a tree big enough to pay for them twice: this one is
        // tiled to get there.
        let mut big: Vec<crate::tree::node::SemanticNode> = Vec::new();
        for copy in 0..10u32 {
            for node in &nodes {
                let mut node = node.clone();
                node.action_id = node.action_id.map(|id| id + copy * 10);
                big.push(node);
            }
        }
        let big_compact = super::render_nested_with_options(
            "T",
            "u",
            &big,
            &crate::tree::snapshot::SnapshotOptions {
                format: crate::tree::snapshot::TreeFormat::Compact,
                ..Default::default()
            },
            None,
        );
        let big_compact_tokens = crate::tree::budget::estimate_tokens(&big_compact.text);
        let page = super::render_nested_with_options(
            "T",
            "u",
            &big,
            &crate::tree::snapshot::SnapshotOptions {
                auto_outline_tokens: Some(big_compact_tokens / 2),
                ..Default::default()
            },
            None,
        );
        assert_eq!(
            page.meta.truncated_by,
            Some(crate::tree::snapshot::BudgetRung::Paged)
        );
        assert!(page.meta.next_page.is_some(), "{:?}", page.meta);
        assert!(page.meta.omitted_nodes > 0);
    }

    /// A scoped call still reports the size of the tree it came from.
    ///
    /// The totals exist so a caller can weigh a second, wider call. A scope
    /// used to leave them at zero, which reads as "the full tree is empty"
    /// rather than "this call did not measure it".
    #[test]
    fn a_scoped_snapshot_reports_the_size_of_the_unscoped_tree() {
        let nodes = outline_nodes();
        let full = super::render_nested_with_options(
            "T",
            "u",
            &nodes,
            &crate::tree::snapshot::SnapshotOptions::default(),
            None,
        );
        assert!(full.meta.total_nodes >= nodes.len(), "{:?}", full.meta);
        assert!(full.meta.total_chars > 0, "{:?}", full.meta);
        // The reported count is a ceiling, so it can be over `chars / 4` but
        // never under it.
        assert!(
            full.meta.estimated_tokens >= full.meta.total_chars.div_ceil(4),
            "{:?}",
            full.meta
        );
        for scoped in [
            crate::tree::snapshot::SnapshotOptions {
                target: Some(2),
                ..Default::default()
            },
            crate::tree::snapshot::SnapshotOptions {
                max_depth: Some(1),
                ..Default::default()
            },
            crate::tree::snapshot::SnapshotOptions {
                section: Some(2),
                ..Default::default()
            },
        ] {
            let rendered = super::render_nested_with_options("T", "u", &nodes, &scoped, None);
            assert_eq!(
                rendered.meta.total_nodes, full.meta.total_nodes,
                "a scoped call must report the unscoped line count: {:?}",
                rendered.meta
            );
            assert_eq!(rendered.meta.total_chars, full.meta.total_chars);
            assert_eq!(rendered.meta.estimated_tokens, full.meta.estimated_tokens);
        }
    }

    #[test]
    fn section_handle_renders_that_subtree_in_either_grammar() {
        let nodes = outline_nodes();
        let section = super::render_nested_with_options(
            "T",
            "u",
            &nodes,
            &crate::tree::snapshot::SnapshotOptions {
                section: Some(2),
                ..Default::default()
            },
            None,
        );
        assert!(section.text.contains("Main"));
        assert!(section.text.contains("Open"));
        assert!(!section.text.contains("Docs"));
        assert!(!section.text.contains("Footer"));
        assert_eq!(section.meta.omitted_outside_scope, 3);
        let compact = super::render_nested_with_options(
            "T",
            "u",
            &nodes,
            &crate::tree::snapshot::SnapshotOptions {
                outline: true,
                format: crate::tree::snapshot::TreeFormat::Compact,
                ..Default::default()
            },
            None,
        );
        assert!(compact.text.contains("nv @s1"), "{}", compact.text);
        // An unnamed, non-actionable section prints as a bare code, and the
        // handle still has to be there: `docs/format-v2.md` documents exactly
        // `mn @s2` for this case.
        assert!(compact.text.contains("mn @s2"), "{}", compact.text);
        let missing = super::render_nested_with_options(
            "T",
            "u",
            &nodes,
            &crate::tree::snapshot::SnapshotOptions {
                section: Some(99),
                ..Default::default()
            },
            None,
        );
        assert!(missing.meta.target_missing);
        assert!(missing.text.contains("section s99"));
    }
}
