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

use flashbrowse_cdp::protocol::{dom, runtime};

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
    async fn geometry_for(
        &self,
        action_id: u32,
        map: &ActionMap,
        offsets: &HashMap<i64, (f64, f64)>,
    ) -> Option<(u32, NodeBox)> {
        let backend = *map.get(&action_id)?;
        let (dom_sid, owner, out_of_process) = self.frame_for_action(action_id);
        // A CSS transform is not part of the box model: a rotated element
        // keeps its untransformed quad, so a box taken from it is not where
        // the element is, and a click at that box misses. The page's own rect
        // accounts for the transform.
        if let Some(node_box) = self.transformed_box(&dom_sid, owner, backend).await {
            return Some((action_id, node_box));
        }
        let response = dom::get_box_model(&self.client, &dom_sid, backend)
            .await
            .ok()?;
        let quad = response.model.border.as_slice();
        let [x1, y1, x2, .., y4] = quad else {
            return None;
        };
        let width = x2 - x1;
        let height = y4 - y1;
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
                x: x1 + ox,
                y: y1 + oy,
                width,
                height,
            },
        ))
    }

    /// The box of an element that carries a CSS transform, or `None` when it
    /// carries none.
    ///
    /// `getBoundingClientRect` reports the axis-aligned box of the element as
    /// it is drawn, which is what a coordinate click needs. The rect is in
    /// the coordinates of the frame the element lives in, so the offset of
    /// that frame is added.
    async fn transformed_box(
        &self,
        dom_sid: &str,
        owner: Option<i64>,
        backend: i64,
    ) -> Option<NodeBox> {
        let resolved = dom::resolve_node(&self.client, dom_sid, backend)
            .await
            .ok()?;
        let object_id = resolved.object.object_id?;
        let script = "function() { const view = this.ownerDocument && this.ownerDocument.defaultView; const style = view ? view.getComputedStyle(this) : null; if (!style || !style.transform || style.transform === 'none') return null; const r = this.getBoundingClientRect(); return JSON.stringify([r.left, r.top, r.width, r.height]); }";
        let response =
            runtime::call_function_on(&self.client, dom_sid, &object_id, script, Vec::new())
                .await
                .ok()?;
        let text = response.result.value.as_ref()?.as_str()?;
        let rect: [f64; 4] = serde_json::from_str(text).ok()?;
        if !(rect[2] > 0.0 && rect[3] > 0.0) {
            return None;
        }
        let (ox, oy) = self.frame_offset(owner).await;
        Some(NodeBox {
            x: rect[0] + ox,
            y: rect[1] + oy,
            width: rect[2],
            height: rect[3],
        })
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
        let mut out = GeometryMap::new();
        for &id in ids.iter().take(capped) {
            let Some(&backend) = map.get(&id) else {
                missing = missing.saturating_add(1);
                continue;
            };
            match self
                .driver
                .resolve_backend_rect_without_scrolling(backend)
                .await
            {
                Ok((_center_x, _center_y, left, top, width, height)) => {
                    if width.is_finite() && height.is_finite() && width > 0.0 && height > 0.0 {
                        out.insert(
                            id,
                            NodeBox {
                                x: left,
                                y: top,
                                width,
                                height,
                            },
                        );
                    } else {
                        missing = missing.saturating_add(1);
                    }
                }
                Err(_) => {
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
