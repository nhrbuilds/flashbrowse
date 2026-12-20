//! Opt-in snapshot options: per-node geometry and a depth limit.
//!
//! Both are off by default, so the tree and the latency of a default call
//! stay exactly what they were. A caller turns them on per call, because
//! geometry costs one round trip per actionable node, and a depth limit
//! removes visible text (so it has to report how much).

use std::collections::HashMap;

/// Maximum number of bounding boxes collected for one snapshot.
///
/// A tree with more actionable nodes than this is measured partially, and
/// the omission is reported in [`SnapshotMeta::geometry_missing`].
pub const MAX_GEOMETRY_BOXES: usize = 512;

/// Text grammar the renderer writes a tree in.
///
/// [`TreeFormat::Text`] is the format every release before 1.9.0 wrote, and it
/// stays the default so a consumer parsing keyed lines (`Text: ...`,
/// `[3] Link: "..."`) keeps working untouched. [`TreeFormat::Compact`] spells
/// the same nodes with role codes, decimal identifiers and a one-space indent,
/// which measures 13 percent fewer tokens for the same content.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
#[non_exhaustive]
pub enum TreeFormat {
    /// `Title:`/`URL:` header and `Role: "name"` lines.
    #[default]
    Text,
    /// `# fb2 | url | title` header and `<code> [#id] name` lines.
    Compact,
}

impl TreeFormat {
    /// Parse a caller's spelling. The only two names are `text` and
    /// `compact`, on every surface: the CLI and the MCP server accept the
    /// same set, so a value that works on one works on the other.
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "text" => Some(Self::Text),
            "compact" => Some(Self::Compact),
            _ => None,
        }
    }

    /// The spelling a report and the documentation use.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Text => "text",
            Self::Compact => "compact",
        }
    }
}

/// Options that shape one tree snapshot.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SnapshotOptions {
    /// Collect a bounding box for every actionable node and render it.
    pub geometry: bool,
    /// Drop nodes deeper than this level when rendering.
    pub max_depth: Option<u32>,
    /// Text grammar the tree is written in.
    pub format: TreeFormat,
    /// Render only this node and its descendants, addressed by action ID.
    ///
    /// A page-wide tree of an article site costs tens of thousands of tokens
    /// when the caller needs one region. The scope is an action ID from the
    /// tree being read, so it is only useful after the page has been seen
    /// once, and the output states how many lines fell outside it.
    pub target: Option<u32>,
    /// Render structural sections and headings, with exact omission counts.
    pub outline: bool,
    /// Render the full tree within this token budget, otherwise the largest
    /// payload from the budget ladder that fits.
    pub auto_outline_tokens: Option<usize>,
    /// Render the structural section identified by its one-based `sN` handle.
    pub section: Option<u32>,
    /// Start at this one-based line of the untruncated tree.
    ///
    /// This is the cursor a paged render reports as
    /// [`SnapshotMeta::next_page`]: it names where the next page begins, and
    /// it is read from the page before it, the way an `sN` handle is read from
    /// an outline. A cursor past the last line renders the header and the note
    /// that says so, never the whole tree.
    ///
    /// A page is always written in the compact grammar and counts its lines
    /// there, so a cursor names the same line whatever grammar the call that
    /// produced it asked for.
    pub page: Option<usize>,
}

/// Parse a structural section handle such as `s2` into its one-based index.
pub fn parse_section_handle(value: &str) -> Option<u32> {
    let digits = value.strip_prefix('s')?;
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    // `s01` names the same section as `s1` to a human and a different string
    // to a schema, and the MCP schema refuses it. One value that works on one
    // surface and fails on the other is the drift this parser exists to stop,
    // so the leading zero is refused here too.
    if digits.len() > 1 && digits.starts_with('0') {
        return None;
    }
    digits.parse::<u32>().ok().filter(|section| *section > 0)
}

impl SnapshotOptions {
    /// True when nothing beyond the default tree was requested.
    ///
    /// The default rendering is byte-identical to the rendering without
    /// options, so the tree hash and the fidelity tests do not move.
    pub fn is_default(&self) -> bool {
        !self.geometry
            && self.max_depth.is_none()
            && self.format == TreeFormat::Text
            && self.target.is_none()
            && !self.outline
            && self.auto_outline_tokens.is_none()
            && self.section.is_none()
            && self.page.is_none()
    }
}

/// Bounding box of one node, in viewport CSS pixels.
///
/// The origin is the top left of the visible viewport, the same space the
/// browser evaluates getBoundingClientRect in, and the same space the
/// coordinate mouse tool takes its coordinates in.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct NodeBox {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

/// Bounding boxes by action ID.
pub type GeometryMap = HashMap<u32, NodeBox>;

/// Which rung of the budget ladder produced a payload.
///
/// `auto_outline_tokens` asks for the biggest payload that fits a ceiling.
/// When the full tree does not fit, the renderer steps down this ladder and
/// names the step it stopped on, so a caller can tell a complete tree from one
/// that was made smaller on purpose. [`BudgetRung::Compact`] and
/// [`BudgetRung::Lean`] lose no visible text; [`BudgetRung::Paged`] and
/// [`BudgetRung::Outline`] do, and their omission counts say how much.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
#[non_exhaustive]
pub enum BudgetRung {
    /// The same content in the compact grammar, because the requested grammar
    /// did not fit.
    Compact,
    /// The compact grammar with the optional annotations (state, values
    /// excepted) and the geometry suffix dropped.
    Lean,
    /// Whole subtrees from `page`, with the rest left for the next page.
    Paged,
    /// The structural outline: landmark, table and heading lines only.
    Outline,
}

impl BudgetRung {
    /// The spelling the wire report and the documentation use.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Compact => "compact",
            Self::Lean => "lean",
            Self::Paged => "paged",
            Self::Outline => "outline",
        }
    }
}

/// What a snapshot measured, and what it left out.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct SnapshotMeta {
    /// True when a depth limit, a page or an outline removed visible nodes
    /// from the payload.
    pub truncated: bool,
    /// Rendered lines removed by the depth limit.
    pub omitted_nodes: usize,
    /// How many of those removed lines carried visible text.
    pub omitted_text_nodes: usize,
    /// Actionable nodes a bounding box was found for.
    pub geometry_nodes: usize,
    /// Actionable nodes without a bounding box: zero size, hidden, or
    /// beyond the box cap.
    pub geometry_missing: usize,
    /// Lines a `target` scope removed from the tree.
    pub omitted_outside_scope: usize,
    /// True when `target` did not name a node in the current tree.
    pub target_missing: bool,
    /// Renderable lines in the unscoped full tree.
    pub total_nodes: usize,
    /// Characters in the unscoped full tree, including its header.
    pub total_chars: usize,
    /// The full tree's estimated token count, from
    /// [`crate::tree::estimate_tokens`]. A ceiling, never a guess below the
    /// real count.
    pub estimated_tokens: usize,
    /// Actionable lines hidden by outline mode or another scope.
    pub omitted_actionable_nodes: usize,
    /// True when this payload is an outline rather than the full tree.
    pub outline: bool,
    /// Which budget rung produced this payload, when one did.
    pub truncated_by: Option<BudgetRung>,
    /// The line a paged payload continues from, for the next call.
    pub next_page: Option<usize>,
    /// Optional annotations dropped by the lean rung: state notes, and the
    /// bounding-box suffix. Visible text is never counted here.
    pub omitted_optional: usize,
}
#[cfg(test)]
mod tests {
    use super::{parse_section_handle, SnapshotOptions, TreeFormat};

    /// The CLI and the MCP server accept exactly the same two names.
    ///
    /// `v1` and `v2` were accepted by the CLI parser and refused by the MCP
    /// enum, so the same value worked on one surface and failed on the other.
    #[test]
    fn only_text_and_compact_are_accepted() {
        assert_eq!(TreeFormat::parse("text"), Some(TreeFormat::Text));
        assert_eq!(TreeFormat::parse("compact"), Some(TreeFormat::Compact));
        assert_eq!(TreeFormat::parse(" TEXT "), Some(TreeFormat::Text));
        for rejected in ["v1", "v2", "ax", "", "compact2"] {
            assert_eq!(
                TreeFormat::parse(rejected),
                None,
                "{rejected:?} must not be accepted on any surface"
            );
        }
    }

    #[test]
    fn section_handles_are_strict_and_outline_is_opt_in() {
        assert_eq!(parse_section_handle("s1"), Some(1));
        assert_eq!(parse_section_handle("s42"), Some(42));
        for rejected in [
            "s0", "s01", "s007", "S1", "s", "s-1", "1", "section1", "s1x",
        ] {
            assert_eq!(parse_section_handle(rejected), None, "{rejected}");
        }
        assert!(SnapshotOptions::default().is_default());
        assert!(!SnapshotOptions {
            outline: true,
            ..SnapshotOptions::default()
        }
        .is_default());
    }
}
