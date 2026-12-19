//! Verification of a delivered drag and drop.
//!
//! A drag is only done when the page received it. The page is the only
//! witness, so the drag installs a probe in the page, performs the drag, and
//! then reads the probe back.
//!
//! The probe counts three things:
//!
//! - `drops`: a `drop` event reached the page. That is an HTML5 drop.
//! - `mouseUps`: a `mouseup` or `pointerup` reached the page. That is a
//!   pointer drag, the kind a page handles with its own mouse handlers.
//! - `dragStarts`: the page started an HTML5 drag.
//!
//! A page whose source element is HTML5 draggable but that never received a
//! `drop` did not get its drop. That is an explicit error, not a success.

use serde_json::Value;

/// Install the drag probe in the page.
///
/// The probe listens on the document in the capture phase, so it sees the
/// events even when the page stops their propagation.
pub(crate) const INSTALL_DRAG_PROBE: &str = r#"(() => {
  if (window.__flashbrowseDragProbe) return true;
  const state = { drops: 0, dragStarts: 0, mouseUps: 0 };
  window.__flashbrowseDragProbe = state;
  document.addEventListener("drop", () => { state.drops += 1; }, true);
  document.addEventListener("dragstart", () => { state.dragStarts += 1; }, true);
  document.addEventListener("mouseup", () => { state.mouseUps += 1; }, true);
  document.addEventListener("pointerup", () => { state.mouseUps += 1; }, true);
  return true;
})()"#;

/// Read the drag probe back.
pub(crate) const READ_DRAG_PROBE: &str = r#"(() => {
  const state = window.__flashbrowseDragProbe;
  if (!state) return null;
  return { drops: state.drops, dragStarts: state.dragStarts, mouseUps: state.mouseUps };
})()"#;

/// Whether the element at a point is HTML5 draggable.
///
/// A draggable source means the page expects an HTML5 drop. A pointer drag
/// that ends without a `drop` event did not give the page its drop.
pub(crate) const SOURCE_IS_DRAGGABLE: &str = r#"(() => {
  const el = document.elementFromPoint(Number(window.__flashbrowseDragX), Number(window.__flashbrowseDragY));
  if (!el) return false;
  return el.draggable === true || el.getAttribute("draggable") === "true";
})()"#;

/// What the page saw during a drag.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct DragOutcome {
    /// `drop` events the page received.
    pub drops: usize,
    /// `dragstart` events the page received.
    pub drag_starts: usize,
    /// `mouseup` or `pointerup` events the page received.
    pub mouse_ups: usize,
}

impl DragOutcome {
    /// Read the outcome out of the evaluated probe value.
    pub fn from_value(value: &Value) -> Option<Self> {
        let drops = value.get("drops").and_then(Value::as_u64)?;
        let drag_starts = value.get("dragStarts").and_then(Value::as_u64)?;
        let mouse_ups = value.get("mouseUps").and_then(Value::as_u64)?;
        Some(Self {
            drops: usize::try_from(drops).unwrap_or(usize::MAX),
            drag_starts: usize::try_from(drag_starts).unwrap_or(usize::MAX),
            mouse_ups: usize::try_from(mouse_ups).unwrap_or(usize::MAX),
        })
    }

    /// Whether the page received an HTML5 drop.
    pub(crate) fn delivered_drop(&self) -> bool {
        self.drops > 0
    }

    /// Whether the page received the pointer release.
    pub(crate) fn delivered_pointer_release(&self) -> bool {
        self.mouse_ups > 0
    }

    /// Why the drag did not deliver a drop, or `None` when it did.
    ///
    /// `source_draggable` says whether the source element expects an HTML5
    /// drop. A draggable source that never received a `drop` did not get its
    /// drop, whatever else the page saw.
    pub fn refusal(&self, source_draggable: bool) -> Option<String> {
        if self.delivered_drop() {
            return None;
        }
        if source_draggable {
            return Some(
                "the source element is HTML5 draggable but the page never received a drop event; this engine delivered a pointer drag only".to_string(),
            );
        }
        if !self.delivered_pointer_release() {
            return Some(
                "the page received neither a drop nor a pointer release; the drag never reached it"
                    .to_string(),
            );
        }
        None
    }
}
