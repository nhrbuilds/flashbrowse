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
pub enum TreeFormat {
    /// `Title:`/`URL:` header and `Role: "name"` lines.
    #[default]
    Text,
    /// `# fb2 | url | title` header and `<code> [#id] name` lines.
    Compact,
}

impl TreeFormat {
    /// Parse a caller's spelling; `v1`/`v2` are accepted aliases.
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "text" | "v1" => Some(Self::Text),
            "compact" | "v2" => Some(Self::Compact),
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

/// What a snapshot measured, and what it left out.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SnapshotMeta {
    /// True when a depth limit removed nodes from the tree.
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
}
