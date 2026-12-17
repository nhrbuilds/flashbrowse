//! Opt-in geometry: one bounding box per actionable node.
//!
//! Both engines measure in viewport CSS pixels, the space
//! `getBoundingClientRect` reports and the space the coordinate mouse tool
//! takes its coordinates in, so a box and a mouse coordinate can be compared
//! directly.
//!
//! A node without a measurable box is not an error: a hidden element, a
//! zero-size element and a node past the box cap are all reported as
//! missing, never silently dropped.

use std::collections::HashMap;

use flashbrowse_cdp::protocol::dom;

use crate::tree::formatter::{render_nested_with_options, render_with_options};
use crate::tree::snapshot::{GeometryMap, NodeBox, SnapshotMeta, SnapshotOptions};
use crate::tree::{ActionMap, SemanticNode};

use super::{BidiSession, CdpSession};

/// How many `DOM.getBoxModel` calls may be in flight at once.
const BOX_CONCURRENCY: usize = 8;

/// Boxes collected for one snapshot, and what could not be measured.
pub(super) struct Geometry {
    /// Measured boxes by action ID.
    pub(super) map: GeometryMap,
    /// Actionable nodes without a box: hidden, zero-size, or past the cap.
    pub(super) missing: usize,
}

impl CdpSession {
    /// Measure every actionable node in `map`.
    ///
    /// The box model quads of the main session are already main-frame
    /// relative, so only an out-of-process frame needs the owner offset
    /// added. The offset is measured once per frame, not once per node.
    pub(super) async fn collect_geometry(&self, map: &ActionMap) -> Geometry {
        let mut ids: Vec<u32> = map.keys().copied().collect();
        ids.sort_unstable();
        let total = ids.len();
        let capped = total.min(crate::tree::snapshot::MAX_GEOMETRY_BOXES);
        let mut missing = total.saturating_sub(capped);
        let offsets = self.frame_offsets(&ids, capped).await;
        let mut out = GeometryMap::new();
        let measured: Vec<u32> = ids.iter().copied().take(capped).collect();
        for chunk in measured.chunks(BOX_CONCURRENCY) {
            let mut pending = Vec::with_capacity(chunk.len());
            for &id in chunk {
                pending.push(self.geometry_for(id, map, &offsets));
            }
            for outcome in futures_util::future::join_all(pending).await {
                match outcome {
                    Some((id, node_box)) => {
                        out.insert(id, node_box);
                    }
                    None => {
                        missing = missing.saturating_add(1);
                    }
                }
            }
        }
        Geometry { map: out, missing }
    }

    /// Frame offsets for the out-of-process frames among the measured nodes.
    async fn frame_offsets(&self, ids: &[u32], capped: usize) -> HashMap<i64, (f64, f64)> {
        let mut owners: Vec<i64> = Vec::new();
        for &id in ids.iter().take(capped) {
            let Some(frame) = self.action_sessions.get(&id) else {
                continue;
            };
            if !frame.out_of_process {
                continue;
            }
            let Some(owner) = frame.owner_backend else {
                continue;
            };
            if !owners.contains(&owner) {
                owners.push(owner);
            }
        }
        let mut offsets = HashMap::new();
        for owner in owners {
            let (ox, oy) = self.frame_offset(Some(owner)).await;
            offsets.insert(owner, (ox, oy));
        }
        offsets
    }

    /// Measure one actionable node.
    ///
    /// The box is the axis-aligned box of all four corners of the border
    /// quad. Two corners would be enough for an upright element, but a
    /// parent's `transform: scale` or `rotate` turns the quad, and the two
    /// corners then describe a box that is not where the element is drawn.
    /// Chrome's quad is already in the coordinates of the page, transformed
    /// like the drawing, so min/max over the corners is the box the page
    /// shows.
    async fn geometry_for(
        &self,
        action_id: u32,
        map: &ActionMap,
        offsets: &HashMap<i64, (f64, f64)>,
    ) -> Option<(u32, NodeBox)> {
        let backend = *map.get(&action_id)?;
        let (dom_sid, owner, out_of_process) = self.frame_for_action(action_id);
        let response = dom::get_box_model(&self.client, &dom_sid, backend)
            .await
            .ok()?;
        let quad = if response.model.border.len() >= 8 {
            &response.model.border
        } else {
            &response.model.content
        };
        let [x1, y1, x2, y2, x3, y3, x4, y4, ..] = quad.as_slice() else {
            return None;
        };
        let xs = [*x1, *x2, *x3, *x4];
        let ys = [*y1, *y2, *y3, *y4];
        let min_x = xs.into_iter().fold(f64::INFINITY, f64::min);
        let max_x = xs.into_iter().fold(f64::NEG_INFINITY, f64::max);
        let min_y = ys.into_iter().fold(f64::INFINITY, f64::min);
        let max_y = ys.into_iter().fold(f64::NEG_INFINITY, f64::max);
        let width = max_x - min_x;
        let height = max_y - min_y;
        if !width.is_finite() || !height.is_finite() || width <= 0.0 || height <= 0.0 {
            return None;
        }
        let (ox, oy) = if out_of_process {
            owner
                .and_then(|owner| offsets.get(&owner).copied())
                .unwrap_or((0.0, 0.0))
        } else {
            (0.0, 0.0)
        };
        Some((
            action_id,
            NodeBox {
                x: min_x + ox,
                y: min_y + oy,
                width,
                height,
            },
        ))
    }
}

impl BidiSession {
    /// Measure every actionable node in `map`.
    ///
    /// Firefox reports the rectangle of the element in its own frame, so the
    /// child context offsets are added on the way up to the top-level
    /// viewport. The measurement never scrolls: a snapshot must describe the
    /// page as it is right now.
    pub(super) async fn collect_geometry(&self, map: &ActionMap) -> Geometry {
        let mut ids: Vec<u32> = map.keys().copied().collect();
        ids.sort_unstable();
        let total = ids.len();
        let capped = total.min(crate::tree::snapshot::MAX_GEOMETRY_BOXES);
        let mut missing = total.saturating_sub(capped);
        ids.truncate(capped);
        let mut backends: Vec<i64> = Vec::with_capacity(ids.len());
        for &id in &ids {
            match map.get(&id) {
                Some(&backend) => backends.push(backend),
                None => missing = missing.saturating_add(1),
            }
        }
        // One round trip per browsing context instead of one per element:
        // a page with 500 actionable nodes paid 500 sequential calls.
        let rects = self.driver.resolve_backend_rects_batch(&backends).await;
        let mut out = GeometryMap::new();
        for &id in &ids {
            let Some(&backend) = map.get(&id) else {
                continue;
            };
            match rects.get(&backend) {
                Some(&(left, top, width, height))
                    if left.is_finite()
                        && top.is_finite()
                        && width.is_finite()
                        && height.is_finite()
                        && width > 0.0
                        && height > 0.0 =>
                {
                    out.insert(
                        id,
                        NodeBox {
                            x: left,
                            y: top,
                            width,
                            height,
                        },
                    );
                }
                _ => {
                    missing = missing.saturating_add(1);
                }
            }
        }
        Geometry { map: out, missing }
    }
}

impl CdpSession {
    /// Render this session's tree with the requested options.
    pub(super) async fn render_snapshot(
        &self,
        nodes: &[SemanticNode],
        map: &ActionMap,
        options: &SnapshotOptions,
        nested: bool,
    ) -> (String, SnapshotMeta) {
        let (geometry, missing) = if options.geometry {
            let collected = self.collect_geometry(map).await;
            (Some(collected.map), collected.missing)
        } else {
            (None, 0)
        };
        render_snapshot_text(
            &self.title,
            &self.url,
            nodes,
            options,
            geometry.as_ref(),
            missing,
            nested,
        )
    }
}

impl BidiSession {
    /// Render this session's tree with the requested options.
    pub(super) async fn render_snapshot(
        &self,
        nodes: &[SemanticNode],
        map: &ActionMap,
        options: &SnapshotOptions,
        nested: bool,
    ) -> (String, SnapshotMeta) {
        let (geometry, missing) = if options.geometry {
            let collected = self.collect_geometry(map).await;
            (Some(collected.map), collected.missing)
        } else {
            (None, 0)
        };
        let (mut text, mut meta) = render_snapshot_text(
            &self.title,
            &self.url,
            nodes,
            options,
            geometry.as_ref(),
            missing,
            nested,
        );
        // Content the in-page walk could not read is part of what this render
        // left out, so the meta counts it and the text says it. Chromium reads
        // its whole tree, so these counts are always zero there.
        let (omitted, omitted_text) = self.depth_omitted;
        if omitted > 0 || omitted_text > 0 {
            meta.truncated = true;
            meta.omitted_nodes = meta.omitted_nodes.saturating_add(omitted);
            meta.omitted_text_nodes = meta.omitted_text_nodes.saturating_add(omitted_text);
            text.push_str(&crate::session::bidi::depth_note(self.depth_omitted));
        }
        (text, meta)
    }
}

/// Render a tree with the requested options and report what it left out.
///
/// `nested` selects the indented rendering. With the default options the
/// text is byte-identical to the plain rendering, so a caller that asks for
/// nothing extra pays nothing and sees nothing different.
pub(super) fn render_snapshot_text(
    title: &str,
    url: &str,
    nodes: &[crate::tree::SemanticNode],
    options: &SnapshotOptions,
    geometry: Option<&GeometryMap>,
    missing: usize,
    nested: bool,
) -> (String, SnapshotMeta) {
    let rendered = if nested {
        render_nested_with_options(title, url, nodes, options, geometry)
    } else {
        render_with_options(title, url, nodes, options, geometry)
    };
    let mut meta = rendered.meta;
    meta.geometry_missing = missing;
    (rendered.text, meta)
}
