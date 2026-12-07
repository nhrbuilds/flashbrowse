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

/// Options that shape one tree snapshot.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SnapshotOptions {
    /// Collect a bounding box for every actionable node and render it.
    pub geometry: bool,
    /// Drop nodes deeper than this level when rendering.
    pub max_depth: Option<u32>,
}

impl SnapshotOptions {
    /// True when neither geometry nor a depth limit is requested.
    ///
    /// The default rendering is byte-identical to the rendering without
    /// options, so the tree hash and the fidelity tests do not move.
    pub fn is_default(&self) -> bool {
        !self.geometry && self.max_depth.is_none()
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
}
