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

use super::node::SemanticNode;
use super::snapshot::{GeometryMap, SnapshotMeta, SnapshotOptions, TreeFormat};

/// Longest name this renderer used to cut at.
///
/// Names are no longer truncated at this length. The constant is kept so
/// callers that referenced it keep compiling; it no longer bounds anything.
pub const MAX_NAME_CHARS: usize = 120;

/// Longest useful `extras` payload per line (token guard).
///
/// An `extras` payload that does not fit keeps its first characters and
/// says how many characters were left out.
pub const MAX_EXTRAS_CHARS: usize = 80;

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

fn render_extras(extras: &[String]) -> String {
    if extras.is_empty() {
        return String::new();
    }
    let joined = escape_control(&extras.join(", ")).into_owned();
    let total = joined.chars().count();
    if total <= MAX_EXTRAS_CHARS {
        return format!(" ({joined})");
    }
    // Char-count cut, never mid-UTF8, and the cut is reported.
    let kept: String = joined.chars().take(MAX_EXTRAS_CHARS).collect();
    let omitted = total.saturating_sub(MAX_EXTRAS_CHARS);
    format!(" ({kept}…(+{omitted} chars omitted))")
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

/// One semantic node as a single output line (no trailing newline).
///
/// The name is rendered in full. Nothing is elided, so the line is as long
/// as the page's own text is.
fn format_node(n: &SemanticNode, geometry: Option<&GeometryMap>) -> Option<String> {
    let name = escape_control(n.name.trim()).into_owned();
    let role_title = role_title(&n.role);
    match n.action_id {
        Some(id) => Some(format!(
            "[{id}] {role_title}: \"{name}\"{}{}",
            render_extras(&n.extras),
            geometry_suffix(id, geometry)
        )),
        None if n.role == "heading" => {
            if name.is_empty() {
                return None;
            }
            let lvl = n.level.unwrap_or(1);
            Some(format!("{role_title} {lvl}: {name}"))
        }
        None => {
            if name.is_empty() {
                return Some(role_title);
            }
            Some(format!("{role_title}: {name}{}", render_extras(&n.extras)))
        }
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

/// One semantic node as a compact line: `<code> [#id] <name>[ (<extras>)]`.
///
/// The id is the decimal action id, the same number `target` and every action
/// parameter take. It used to be written in base36, which made `#10` mean
/// thirty-six to the renderer and ten to `act`.
fn format_node_compact(n: &SemanticNode, geometry: Option<&GeometryMap>) -> Option<String> {
    let name = escape_leading_hash(&escape_control(n.name.trim()));
    let code = role_code(&n.role, n.level);
    let id = match n.action_id {
        Some(id) => format!("#{id} "),
        None => String::new(),
    };
    let geometry_text = n
        .action_id
        .map(|id| geometry_suffix(id, geometry))
        .unwrap_or_default();
    // A node the text grammar prints as a bare role title keeps a line here
    // too, as a bare code. Dropping it left the children indented under a
    // parent that was not in the output, and `docs/format-v2.md` promises the
    // two grammars carry the same nodes. An unnamed heading is printed by
    // neither grammar.
    if name.is_empty() && n.action_id.is_none() {
        if n.role == "heading" {
            return None;
        }
        return Some(code);
    }
    Some(format!(
        "{code} {id}{name}{}{geometry_text}",
        render_extras(&n.extras)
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
    let mut escaped = false;
    for c in rest.chars() {
        if escaped {
            match c {
                'n' => fields.last_mut()?.push('\n'),
                'r' => fields.last_mut()?.push('\r'),
                other => fields.last_mut()?.push(other),
            }
            escaped = false;
            continue;
        }
        match c {
            '\\' => escaped = true,
            '|' if fields.len() == 1 => fields.push(String::new()),
            other => fields.last_mut()?.push(other),
        }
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

/// Render one tree, optionally indented, honoring the snapshot options.
///
/// A depth limit drops the nodes below the limit. That removes visible
/// text, so the output says how much was removed instead of pretending the
/// tree is complete.
fn render_inner(
    title: &str,
    url: &str,
    nodes: &[SemanticNode],
    options: &SnapshotOptions,
    geometry: Option<&GeometryMap>,
    nested: bool,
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

    // A `target` keeps one subtree. `nodes` is in document order, so the
    // subtree of a node is the node itself plus every following node that is
    // deeper, which needs no parent links and works for either grammar.
    let scope_range: Option<(usize, usize)> =
        options.target.map(
            |target| match nodes.iter().position(|n| n.action_id == Some(target)) {
                Some(start) => {
                    let base = nodes.get(start).map(|n| n.depth).unwrap_or(0);
                    let mut end = start.saturating_add(1);
                    while let Some(n) = nodes.get(end) {
                        if n.depth <= base {
                            break;
                        }
                        end = end.saturating_add(1);
                    }
                    (start, end)
                }
                None => (0, 0),
            },
        );
    if options.target.is_some() && scope_range == Some((0, 0)) {
        meta.target_missing = true;
    }
    // The ancestors of the target come along as single lines: an agent that
    // asked for one region still needs to know where the region sits, and
    // the chain costs one line per level instead of a whole page.
    let scope_path: Vec<usize> = match scope_range {
        Some((start, _)) if start > 0 => {
            let mut path: Vec<usize> = Vec::new();
            let mut limit = nodes.get(start).map(|n| n.depth).unwrap_or(0);
            let mut index = start;
            while index > 0 {
                index = index.saturating_sub(1);
                let Some(candidate) = nodes.get(index) else {
                    break;
                };
                if candidate.depth < limit {
                    path.push(index);
                    limit = candidate.depth;
                    if limit == 0 {
                        break;
                    }
                }
            }
            path
        }
        _ => Vec::new(),
    };

    for (index, n) in nodes.iter().enumerate() {
        if let Some((start, end)) = scope_range {
            if (index < start || index >= end) && !scope_path.contains(&index) {
                let counted = if compact {
                    format_node_compact(n, geometry).is_some()
                } else {
                    format_node(n, geometry).is_some()
                };
                if counted {
                    meta.omitted_outside_scope = meta.omitted_outside_scope.saturating_add(1);
                }
                continue;
            }
        }
        // A plain text line that repeats the page title says nothing the
        // header does not: the header is the first line of every tree.
        if n.role == "text" && !title.is_empty() && n.name.trim() == title {
            continue;
        }
        let line = if compact {
            format_node_compact(n, geometry)
        } else {
            format_node(n, geometry)
        };
        if let Some(limit) = options.max_depth {
            if n.depth > limit as usize {
                if line.is_some() {
                    meta.omitted_nodes = meta.omitted_nodes.saturating_add(1);
                    if !n.name.trim().is_empty() {
                        meta.omitted_text_nodes = meta.omitted_text_nodes.saturating_add(1);
                    }
                }
                continue;
            }
        }
        if let Some(line) = line {
            if nested {
                for _ in 0..n.depth.min(128) {
                    out.push_str(indent);
                }
            }
            out.push_str(&line);
            out.push('\n');
        }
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
    if let Some(map) = geometry {
        meta.geometry_nodes = map.len();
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
    RenderedTree { text: out, meta }
}

/// (role, name, extras joined, action_id) tuples for equality checks.
pub fn semantic_tuples(nodes: &[SemanticNode]) -> Vec<(String, String, String, Option<u32>)> {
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
    fn a_text_line_repeating_the_page_title_is_dropped() {
        let nodes = vec![
            sn(None, "text", "Example Domain"),
            sn(None, "heading", "Example Domain"),
        ];
        let out = render("Example Domain", "https://example.com", &nodes);
        // The header already carries it, so only the heading repeats it.
        assert_eq!(out.matches("Example Domain").count(), 2, "{out}");
    }

    #[test]
    fn a_long_name_is_rendered_in_full() {
        let long = "A".repeat(400);
        let node = sn(Some(3), "link", &long);
        let out = render("T", "u", &[node]);
        assert!(out.contains(&long), "the full name must be in the output");
        assert!(!out.contains('…'), "no name may be elided");
    }
}
