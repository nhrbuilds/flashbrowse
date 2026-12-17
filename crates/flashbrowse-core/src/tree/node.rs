//! Actionable semantic node representation.
//!
//! The compressor converts Chromium `AXNode`s into `SemanticNode`s - one
//! flat output line per node. `action_id` is `Some` only for elements that
//! can be clicked/filled (they carry a `backend_node_id` in the `ActionMap`).

use std::collections::HashMap;

/// Action handle: interactive element ID → CDP `BackendNodeId`.
pub type ActionMap = HashMap<u32, i64>;

/// An `[N]` action reference printed inside a node's own text.
///
/// A table row is rendered as one line that refers to each actionable cell by
/// its number (`Row: Ana | [173]`), so the number is part of the row's name.
/// The reference is kept structurally rather than as plain text: the session
/// shifts every ID onto its per-document block, and a literal `[1]` that the
/// page itself prints must not move with it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InlineActionRef {
    /// Byte offset of the `[` in [`SemanticNode::name`].
    pub offset: usize,
    /// The compressor's local action ID the reference prints.
    pub id: u32,
}

/// One line of the compressed action graph.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SemanticNode {
    /// Sequential `[n]` ID when `actionable`, else `None`.
    pub action_id: Option<u32>,
    /// `[N]` references embedded in [`SemanticNode::name`], in offset order.
    ///
    /// Empty for every node whose name carries no action reference.
    pub inline_refs: Vec<InlineActionRef>,
    /// Normalized role, e.g. `link`, `button`, `textbox`, `heading`.
    pub role: String,
    /// Accessible name (may be empty for decorative content).
    pub name: String,
    /// Extra annotations: `disabled`, `checked`, `value=…` (sorted, deduped).
    pub extras: Vec<String>,
    /// Heading level (`Some(1..=6)`) when `role == "heading"`.
    pub level: Option<u32>,
    /// Original AXTree `nodeId` (diagnostics).
    pub node_id: String,
    /// Depth among the rendered lines (root = 0): the number of ancestors
    /// that produced a line. Used by nested render mode.
    pub depth: usize,
}

impl SemanticNode {
    /// `true` when this node consumes an action ID.
    pub fn actionable(&self) -> bool {
        self.action_id.is_some()
    }
}
