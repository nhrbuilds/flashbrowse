//! Verification of a delivered touch.
//!
//! A tap is only done when the page received a touch event. The page is the
//! only witness, so the tap installs a probe, sends the touch, and reads the
//! probe back.
//!
//! Two cases cannot be verified from the context the tap was sent to:
//!
//! - a tap that navigated the page took the probe with it;
//! - a tap whose point lies over a frame delivers its event inside that
//!   frame, and events do not cross a frame boundary.
//!
//! Neither is a failure, and both are inconclusive.

use serde_json::Value;

/// Install the touch probe in the page.
///
/// The probe listens on the window in the capture phase, so it sees the
/// events even when the page stops their propagation.
pub(crate) const INSTALL_TOUCH_PROBE: &str = r#"(() => {
  if (window.__flashbrowseTouchProbe) return true;
  const state = { starts: 0, ends: 0 };
  window.__flashbrowseTouchProbe = state;
  window.addEventListener("touchstart", () => { state.starts += 1; }, true);
  window.addEventListener("touchend", () => { state.ends += 1; }, true);
  return true;
})()"#;

/// The expression that reads the probe back at a point.
///
/// The point says whether the tap could have landed inside a frame, which a
/// probe in this context cannot see.
pub(crate) fn read_probe_expression(x: i64, y: i64) -> String {
    format!(
        r#"(() => {{
  const state = window.__flashbrowseTouchProbe;
  if (!state) return null;
  let overFrame = false;
  try {{
    const el = document.elementFromPoint({x}, {y});
    overFrame = !!el && /^(IFRAME|FRAME|OBJECT|EMBED)$/.test(el.tagName);
  }} catch (_) {{}}
  return {{ starts: state.starts, ends: state.ends, overFrame }};
}})()"#
    )
}

/// What the page saw during a tap.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct TouchOutcome {
    /// `touchstart` events the page received.
    pub starts: usize,
    /// `touchend` events the page received.
    pub ends: usize,
    /// Whether the tapped point lies over a frame, so the event may have
    /// been delivered inside that frame.
    pub over_frame: bool,
}

impl TouchOutcome {
    /// Read the outcome out of the evaluated probe value.
    pub fn from_value(value: &Value) -> Option<Self> {
        let starts = value.get("starts").and_then(Value::as_u64)?;
        let ends = value.get("ends").and_then(Value::as_u64)?;
        let over_frame = value
            .get("overFrame")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        Some(Self {
            starts: usize::try_from(starts).unwrap_or(usize::MAX),
            ends: usize::try_from(ends).unwrap_or(usize::MAX),
            over_frame,
        })
    }

    /// Whether the page received a touch.
    pub fn delivered(&self) -> bool {
        self.starts > 0
    }

    /// Whether the tap cannot be judged from this context.
    ///
    /// A point over a frame delivers its event inside that frame, so a probe
    /// that saw nothing says nothing about the tap.
    pub(crate) fn inconclusive(&self) -> bool {
        !self.delivered() && self.over_frame
    }
}

#[cfg(test)]
mod tests {
    use super::TouchOutcome;
    use serde_json::json;

    #[test]
    fn a_touchstart_is_a_delivered_touch() {
        let outcome =
            TouchOutcome::from_value(&json!({ "starts": 1, "ends": 1, "overFrame": false }))
                .unwrap();
        assert!(outcome.delivered());
        assert!(!outcome.inconclusive());
    }

    #[test]
    fn a_pointer_only_action_is_not_a_touch() {
        let outcome =
            TouchOutcome::from_value(&json!({ "starts": 0, "ends": 0, "overFrame": false }))
                .unwrap();
        assert!(!outcome.delivered());
        assert!(!outcome.inconclusive());
    }

    #[test]
    fn a_point_over_a_frame_cannot_be_judged() {
        let outcome =
            TouchOutcome::from_value(&json!({ "starts": 0, "ends": 0, "overFrame": true }))
                .unwrap();
        assert!(!outcome.delivered());
        assert!(outcome.inconclusive());
    }

    #[test]
    fn a_missing_probe_reads_as_none() {
        assert!(TouchOutcome::from_value(&json!(null)).is_none());
        assert!(TouchOutcome::from_value(&json!({ "starts": 1 })).is_none());
    }
}
