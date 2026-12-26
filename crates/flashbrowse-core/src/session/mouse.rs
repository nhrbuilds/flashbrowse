//! Coordinate-based mouse input for Chrome (CDP).
//!
//! The coordinates are viewport CSS pixels: the same space
//! `getBoundingClientRect` reports and the same space `Input.dispatchMouseEvent`
//! expects, where the origin is the top left of the visible viewport. A device
//! pixel ratio never changes it.

use super::*;
use crate::actions::mouse::{MouseButton, MouseCommand};
use serde_json::Value;
use std::time::Duration;

fn scroll_did_not_move_error(x: f64, y: f64, delta_x: f64, delta_y: f64) -> CoreError {
    CoreError::NavigationFailed(format!(
        "chrome scroll did not move a scrollable page: tried Input.dispatchMouseEvent mouseWheel, \
         Input.synthesizeScrollGesture, and window.scrollBy at ({x:.1}, {y:.1}) with delta ({delta_x:.1}, {delta_y:.1})"
    ))
}

/// How long to wait for one CDP scroll primitive before trying the next.
const WHEEL_CDP_BUDGET: Duration = Duration::from_millis(800);

/// Read scroll offsets from the nearest scrollable ancestor of `this`, or the viewport.
const SCROLL_OFFSET_ON_TARGET: &str = "function() {\
  let node = this;\
  while (node) {\
    const s = window.getComputedStyle(node);\
    const oy = s.overflowY;\
    if ((oy === 'auto' || oy === 'scroll') && node.scrollHeight > node.clientHeight + 1) {\
      return { x: node.scrollLeft, y: node.scrollTop };\
    }\
    node = node.parentElement;\
  }\
  return { x: window.scrollX, y: window.scrollY };\
}";

/// Scroll the nearest scrollable ancestor of `this`, or the viewport.
const SCROLL_BY_ON_TARGET: &str = "function(dx, dy) {\
  let node = this;\
  while (node) {\
    const s = window.getComputedStyle(node);\
    const oy = s.overflowY;\
    if ((oy === 'auto' || oy === 'scroll') && node.scrollHeight > node.clientHeight + 1) {\
      node.scrollLeft += dx;\
      node.scrollTop += dy;\
      return true;\
    }\
    node = node.parentElement;\
  }\
  window.scrollBy(dx, dy);\
  return true;\
}";

/// Whether `this` sits inside a scrollable surface (including the document).
const TARGET_HAS_SCROLL_SURFACE: &str = "function() {\
  let node = this;\
  while (node) {\
    const s = window.getComputedStyle(node);\
    const oy = s.overflowY;\
    if ((oy === 'auto' || oy === 'scroll') && node.scrollHeight > node.clientHeight + 1) {\
      return true;\
    }\
    node = node.parentElement;\
  }\
  const h = Math.max(\
    document.documentElement.scrollHeight,\
    document.body ? document.body.scrollHeight : 0\
  );\
  return h > window.innerHeight + 1;\
}";

/// How far the surface `this` sits in can move, per axis: the distance from
/// its origin to each limit. It reads the same surface as
/// `SCROLL_OFFSET_ON_TARGET`, so the offsets and the room describe one thing.
const SCROLL_ROOM_ON_TARGET: &str = "function() {\
  let node = this;\
  while (node) {\
    const s = window.getComputedStyle(node);\
    const oy = s.overflowY;\
    if ((oy === 'auto' || oy === 'scroll') && node.scrollHeight > node.clientHeight + 1) {\
      return {\
        max_x: Math.max(0, node.scrollWidth - node.clientWidth),\
        max_y: Math.max(0, node.scrollHeight - node.clientHeight)\
      };\
    }\
    node = node.parentElement;\
  }\
  const el = document.documentElement;\
  const w = Math.max(el.scrollWidth, document.body ? document.body.scrollWidth : 0);\
  const h = Math.max(el.scrollHeight, document.body ? document.body.scrollHeight : 0);\
  return {\
    max_x: Math.max(0, w - window.innerWidth),\
    max_y: Math.max(0, h - window.innerHeight)\
  };\
}";

/// The same room reading for the viewport.
const VIEWPORT_SCROLL_ROOM: &str = "(() => {\
  const el = document.documentElement;\
  const w = Math.max(el.scrollWidth, document.body ? document.body.scrollWidth : 0);\
  const h = Math.max(el.scrollHeight, document.body ? document.body.scrollHeight : 0);\
  return {\
    max_x: Math.max(0, w - window.innerWidth),\
    max_y: Math.max(0, h - window.innerHeight)\
  };\
})()";

/// Whether a scroll has nowhere left to go: every axis the deltas ask for is
/// already at its limit, within one pixel.
///
/// A surface at its limit is not a surface that refused to scroll. The two
/// cases look the same to a "did the offset move" check, and only the room
/// reading tells them apart.
fn scroll_is_at_limit(before: (f64, f64), room: (f64, f64), delta_x: f64, delta_y: f64) -> bool {
    let mut requested = false;
    for (offset, max, delta) in [(before.0, room.0, delta_x), (before.1, room.1, delta_y)] {
        if delta.abs() < 0.5 {
            continue;
        }
        requested = true;
        let left = if delta > 0.0 { max - offset } else { offset };
        if left > 1.0 {
            return false;
        }
    }
    requested
}

impl CdpSession {
    /// Run one mouse command at viewport coordinates and return the refreshed
    /// semantic tree.
    pub async fn mouse(&mut self, command: &MouseCommand) -> Result<String, CoreError> {
        match command {
            MouseCommand::Move { x, y } => {
                self.mouse_move(*x, *y, None, None).await?;
            }
            MouseCommand::Click {
                x,
                y,
                button,
                click_count,
            } => {
                self.mouse_move(*x, *y, None, None).await?;
                let count = if *click_count == 0 { 1 } else { *click_count };
                if count >= 2 {
                    // Chrome counts a double click as a second press with
                    // `clickCount: 2`, so the first click is dispatched with
                    // `clickCount: 1` and the second with `clickCount: 2`.
                    for step in [1, 2] {
                        self.mouse_press_release(*x, *y, *button, step).await?;
                    }
                } else {
                    self.mouse_press_release(*x, *y, *button, 1).await?;
                }
            }
            MouseCommand::Down { x, y, button } => {
                self.mouse_move(*x, *y, None, None).await?;
                self.dispatch_mouse(
                    "mousePressed",
                    *x,
                    *y,
                    Some(*button),
                    Some(button.cdp_mask()),
                    Some(1),
                    None,
                )
                .await?;
            }
            MouseCommand::Up { x, y, button } => {
                self.mouse_move(*x, *y, Some(button.cdp_mask()), None)
                    .await?;
                self.dispatch_mouse(
                    "mouseReleased",
                    *x,
                    *y,
                    Some(*button),
                    Some(0),
                    Some(1),
                    None,
                )
                .await?;
            }
            MouseCommand::Drag {
                from_x,
                from_y,
                to_x,
                to_y,
            } => {
                self.mouse_move(*from_x, *from_y, None, None).await?;
                self.dispatch_mouse(
                    "mousePressed",
                    *from_x,
                    *from_y,
                    Some(MouseButton::Left),
                    Some(MouseButton::Left.cdp_mask()),
                    Some(1),
                    None,
                )
                .await?;
                // The intermediate moves carry the pressed-button mask, so
                // the page sees a drag rather than a hover.
                const STEPS: usize = 8;
                for step in 1..=STEPS {
                    let t = step as f64 / STEPS as f64;
                    let x = from_x + (to_x - from_x) * t;
                    let y = from_y + (to_y - from_y) * t;
                    self.mouse_move(x, y, Some(MouseButton::Left.cdp_mask()), None)
                        .await?;
                }
                self.dispatch_mouse(
                    "mouseReleased",
                    *to_x,
                    *to_y,
                    Some(MouseButton::Left),
                    Some(0),
                    Some(1),
                    None,
                )
                .await?;
            }
            MouseCommand::Tap { x, y } => {
                self.touch_tap_verified(*x, *y).await?;
            }
            MouseCommand::Wheel {
                x,
                y,
                delta_x,
                delta_y,
            } => {
                self.wheel_scroll_at(&self.session_id, *x, *y, *delta_x, *delta_y, None)
                    .await?;
            }
        }
        self.post_action_settle(Duration::from_millis(300)).await?;
        self.refresh_title_url().await;
        self.rebuild_tree().await
    }

    /// One `mouseMoved` event. `buttons` carries the pressed-button mask
    /// while a button is held, and is absent for a plain hover.
    async fn mouse_move(
        &self,
        x: f64,
        y: f64,
        buttons: Option<i32>,
        delta: Option<(f64, f64)>,
    ) -> Result<(), CoreError> {
        self.dispatch_mouse("mouseMoved", x, y, None, buttons, None, delta)
            .await
    }

    /// A press and its matching release at one point.
    async fn mouse_press_release(
        &self,
        x: f64,
        y: f64,
        button: MouseButton,
        click_count: i32,
    ) -> Result<(), CoreError> {
        self.dispatch_mouse(
            "mousePressed",
            x,
            y,
            Some(button),
            Some(button.cdp_mask()),
            Some(click_count),
            None,
        )
        .await?;
        self.dispatch_mouse(
            "mouseReleased",
            x,
            y,
            Some(button),
            Some(0),
            Some(click_count),
            None,
        )
        .await
    }

    /// One tap: a touch that starts at a point and ends there.
    ///
    /// The `touchEnd` event carries no touch point, because the point is
    /// gone: CDP expects the points that are still down, and a released
    /// point is not one of them.
    pub(super) async fn touch_tap(&self, x: f64, y: f64) -> Result<(), CoreError> {
        input::dispatch_touch_event(
            &self.client,
            &self.session_id,
            &input::DispatchTouchEventParams {
                type_: "touchStart".to_string(),
                touch_points: vec![input::TouchPoint { x, y }],
            },
        )
        .await?;
        input::dispatch_touch_event(
            &self.client,
            &self.session_id,
            &input::DispatchTouchEventParams {
                type_: "touchEnd".to_string(),
                touch_points: Vec::new(),
            },
        )
        .await?;
        Ok(())
    }

    /// One tap the page has to confirm.
    ///
    /// The page is the witness: the probe counts `touchstart`, and a tap the
    /// page never received is an error instead of a success that changed
    /// nothing. Two cases cannot be judged from here and are not failures: a
    /// tap that navigated the page took the probe with it, and a tap whose
    /// point lies over a frame delivers its event inside that frame.
    pub(super) async fn touch_tap_verified(&self, x: f64, y: f64) -> Result<(), CoreError> {
        flashbrowse_cdp::protocol::runtime::evaluate(
            &self.client,
            &self.session_id,
            crate::actions::touch::INSTALL_TOUCH_PROBE,
        )
        .await?;
        self.touch_tap(x, y).await?;
        let value = flashbrowse_cdp::protocol::runtime::evaluate(
            &self.client,
            &self.session_id,
            &crate::actions::touch::read_probe_expression(x.round() as i64, y.round() as i64),
        )
        .await
        .ok()
        .and_then(|response| response.result.value)
        .unwrap_or(serde_json::Value::Null);
        let Some(outcome) = crate::actions::touch::TouchOutcome::from_value(&value) else {
            return Ok(());
        };
        if outcome.delivered() || outcome.inconclusive() {
            return Ok(());
        }
        Err(CoreError::NavigationFailed(
            "the tap did not reach the page: it recorded no touchstart".to_string(),
        ))
    }

    /// Viewport center in CSS pixels (same space as `dispatchMouseEvent`).
    pub(super) async fn viewport_center(&self) -> Result<(f64, f64), CoreError> {
        let vp = self.effective_viewport().await?;
        Ok((f64::from(vp.width) / 2.0, f64::from(vp.height) / 2.0))
    }

    /// Scroll the page (or an element) by wheel deltas, with CDP fallbacks.
    ///
    /// Chrome on macOS can hang on `mouseWheel` without a preceding `mouseMoved`;
    /// when wheel or gesture calls stall, the helper falls back to `window.scrollBy`.
    /// If the document is scrollable and nothing moved, the call fails.
    ///
    /// A surface with no room left in the requested direction is a no-op, like
    /// a page that cannot scroll: the scroll into view that precedes an
    /// element-targeted scroll can consume the last of the room, and a scroll
    /// with nowhere to go has nothing to prove.
    pub(super) async fn wheel_scroll_at(
        &self,
        dom_sid: &str,
        x: f64,
        y: f64,
        delta_x: f64,
        delta_y: f64,
        element_backend: Option<i64>,
    ) -> Result<bool, CoreError> {
        let scrollable = self
            .scroll_surface_is_scrollable(dom_sid, element_backend)
            .await;
        if !scrollable {
            return Ok(false);
        }

        let before = self
            .scroll_offset_for_target(dom_sid, element_backend)
            .await;

        let at_limit = match self.scroll_room_for_target(dom_sid, element_backend).await {
            Some(room) => scroll_is_at_limit(before, room, delta_x, delta_y),
            None => false,
        };
        if at_limit {
            return Ok(false);
        }

        self.mouse_move(x, y, None, None).await?;

        self.scroll_by_fallback(dom_sid, element_backend, delta_x, delta_y)
            .await?;
        if self
            .scroll_moved(dom_sid, before, element_backend, delta_x, delta_y)
            .await
        {
            return Ok(true);
        }

        let wheel = tokio::time::timeout(
            WHEEL_CDP_BUDGET,
            self.dispatch_mouse(
                "mouseWheel",
                x,
                y,
                None,
                None,
                None,
                Some((delta_x, delta_y)),
            ),
        )
        .await;
        match wheel {
            Ok(Ok(())) => {}
            Ok(Err(error)) => {
                tracing::warn!(
                    target: "flashbrowse_core::session",
                    %x, %y, %delta_x, %delta_y,
                    "Input.dispatchMouseEvent mouseWheel failed (chrome): {error}"
                );
            }
            Err(_) => {
                tracing::warn!(
                    target: "flashbrowse_core::session",
                    %x, %y, %delta_x, %delta_y,
                    "Input.dispatchMouseEvent mouseWheel timed out after {:?} (chrome)",
                    WHEEL_CDP_BUDGET
                );
            }
        }

        if !self
            .scroll_moved(dom_sid, before, element_backend, delta_x, delta_y)
            .await
        {
            self.scroll_by_fallback(dom_sid, element_backend, delta_x, delta_y)
                .await?;
        }

        if !self
            .scroll_moved(dom_sid, before, element_backend, delta_x, delta_y)
            .await
        {
            let gesture = tokio::time::timeout(
                WHEEL_CDP_BUDGET,
                input::synthesize_scroll_gesture(
                    &self.client,
                    &self.session_id,
                    &input::SynthesizeScrollGestureParams {
                        x,
                        y,
                        x_distance: delta_x,
                        y_distance: delta_y,
                    },
                ),
            )
            .await;
            if let Ok(Err(error)) = gesture {
                tracing::warn!(
                    target: "flashbrowse_core::session",
                    %x, %y, %delta_x, %delta_y,
                    "Input.synthesizeScrollGesture failed (chrome): {error}"
                );
            } else if gesture.is_err() {
                tracing::warn!(
                    target: "flashbrowse_core::session",
                    %x, %y, %delta_x, %delta_y,
                    "Input.synthesizeScrollGesture timed out after {:?} (chrome)",
                    WHEEL_CDP_BUDGET
                );
            }
        }

        if scrollable
            && !self
                .scroll_moved(dom_sid, before, element_backend, delta_x, delta_y)
                .await
        {
            return Err(scroll_did_not_move_error(x, y, delta_x, delta_y));
        }
        Ok(true)
    }

    async fn scroll_surface_is_scrollable(
        &self,
        dom_sid: &str,
        element_backend: Option<i64>,
    ) -> bool {
        if let Some(backend) = element_backend {
            let probe = tokio::time::timeout(
                Duration::from_millis(500),
                self.call_on_backend(dom_sid, backend, TARGET_HAS_SCROLL_SURFACE, Vec::new()),
            )
            .await;
            if let Ok(Ok(Value::Bool(b))) = probe {
                return b;
            }
        }
        self.page_is_scrollable().await
    }

    pub(super) async fn page_is_scrollable(&self) -> bool {
        match self
            .evaluate(
                "(() => {\n\
                 const h = Math.max(\n\
                   document.documentElement.scrollHeight,\n\
                   document.body ? document.body.scrollHeight : 0\n\
                 );\n\
                 return h > window.innerHeight + 1;\n\
               })()",
            )
            .await
        {
            Ok(serde_json::Value::Bool(b)) => b,
            _ => false,
        }
    }

    async fn scroll_offset_for_target(
        &self,
        dom_sid: &str,
        element_backend: Option<i64>,
    ) -> (f64, f64) {
        if let Some(backend) = element_backend {
            if let Ok(value) = self
                .call_on_backend(dom_sid, backend, SCROLL_OFFSET_ON_TARGET, Vec::new())
                .await
            {
                let x = value.get("x").and_then(Value::as_f64).unwrap_or(0.0);
                let y = value.get("y").and_then(Value::as_f64).unwrap_or(0.0);
                return (x, y);
            }
        }
        (
            self.evaluate_scroll_x().await,
            self.evaluate_scroll_y().await,
        )
    }

    /// How far the scroll surface can still move on each axis, or `None` when
    /// the page cannot answer.
    async fn scroll_room_for_target(
        &self,
        dom_sid: &str,
        element_backend: Option<i64>,
    ) -> Option<(f64, f64)> {
        let value = match element_backend {
            Some(backend) => self
                .call_on_backend(dom_sid, backend, SCROLL_ROOM_ON_TARGET, Vec::new())
                .await
                .ok()?,
            None => self.evaluate(VIEWPORT_SCROLL_ROOM).await.ok()?,
        };
        Some((
            value.get("max_x").and_then(Value::as_f64)?,
            value.get("max_y").and_then(Value::as_f64)?,
        ))
    }

    /// True when the scroll offset moved in the requested direction.
    async fn scroll_moved(
        &self,
        dom_sid: &str,
        before: (f64, f64),
        element_backend: Option<i64>,
        delta_x: f64,
        delta_y: f64,
    ) -> bool {
        for _ in 0..40 {
            let after = self
                .scroll_offset_for_target(dom_sid, element_backend)
                .await;
            let moved_x = (after.0 - before.0).abs() >= 1.0;
            let moved_y = (after.1 - before.1).abs() >= 1.0;
            let right_direction = (delta_x.abs() < 0.5
                || (after.0 - before.0).signum() == delta_x.signum())
                && (delta_y.abs() < 0.5 || (after.1 - before.1).signum() == delta_y.signum());
            if (delta_x.abs() >= 0.5 && moved_x || delta_y.abs() >= 0.5 && moved_y)
                && right_direction
            {
                return true;
            }
            if delta_x.abs() < 0.5 && delta_y.abs() < 0.5 {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        false
    }

    async fn scroll_by_fallback(
        &self,
        dom_sid: &str,
        element_backend: Option<i64>,
        delta_x: f64,
        delta_y: f64,
    ) -> Result<(), CoreError> {
        if let Some(backend) = element_backend {
            self.call_on_backend(
                dom_sid,
                backend,
                SCROLL_BY_ON_TARGET,
                vec![Value::from(delta_x), Value::from(delta_y)],
            )
            .await?;
            return Ok(());
        }
        let expr = format!("window.scrollBy({delta_x}, {delta_y})");
        self.evaluate(&expr).await?;
        Ok(())
    }

    async fn call_on_backend(
        &self,
        dom_sid: &str,
        backend: i64,
        function_declaration: &str,
        args: Vec<Value>,
    ) -> Result<Value, CoreError> {
        let resolved = dom::resolve_node(&self.client, dom_sid, backend).await?;
        let object_id = resolved.object.object_id.ok_or_else(|| {
            CoreError::NavigationFailed("could not resolve the scroll target element".to_string())
        })?;
        let response = runtime::call_function_on(
            &self.client,
            dom_sid,
            &object_id,
            function_declaration,
            args,
        )
        .await?;
        if let Some(details) = response.exception_details {
            return Err(CoreError::EvaluationFailed(format!(
                "scroll helper threw in the page: {:?}",
                details
            )));
        }
        Ok(response.result.value.unwrap_or(Value::Null))
    }

    /// Current horizontal scroll offset of the page.
    pub async fn evaluate_scroll_x(&self) -> f64 {
        match self.evaluate("window.scrollX").await {
            Ok(serde_json::Value::Number(n)) => n.as_f64().unwrap_or(0.0),
            _ => 0.0,
        }
    }

    /// `Input.dispatchMouseEvent` with the fields that are always present.
    #[allow(clippy::too_many_arguments)]
    async fn dispatch_mouse(
        &self,
        type_: &str,
        x: f64,
        y: f64,
        button: Option<MouseButton>,
        buttons: Option<i32>,
        click_count: Option<i32>,
        delta: Option<(f64, f64)>,
    ) -> Result<(), CoreError> {
        let (delta_x, delta_y) = delta.unwrap_or((0.0, 0.0));
        let params = input::DispatchMouseEventParams {
            type_: type_.to_string(),
            x,
            y,
            button: button.map(|b| b.cdp_name().to_string()),
            buttons,
            click_count,
            delta_x: Some(delta_x),
            delta_y: Some(delta_y),
            modifiers: None,
        };
        input::dispatch_mouse_event(&self.client, &self.session_id, &params).await?;
        Ok(())
    }
}

#[cfg(test)]
mod scroll_limit_tests {
    use super::scroll_is_at_limit;

    #[test]
    fn a_surface_at_its_bottom_has_no_room_to_scroll_down() {
        assert!(scroll_is_at_limit((0.0, 108.0), (0.0, 108.0), 0.0, 120.0));
    }

    #[test]
    fn a_surface_at_its_top_has_no_room_to_scroll_up() {
        assert!(scroll_is_at_limit((0.0, 0.0), (0.0, 900.0), 0.0, -120.0));
    }

    #[test]
    fn one_pixel_of_room_is_still_the_limit() {
        assert!(scroll_is_at_limit((0.0, 107.0), (0.0, 108.0), 0.0, 120.0));
        assert!(scroll_is_at_limit((1.0, 0.0), (300.0, 900.0), -120.0, 0.0));
    }

    #[test]
    fn room_in_the_requested_direction_is_not_the_limit() {
        assert!(!scroll_is_at_limit((0.0, 0.0), (0.0, 900.0), 0.0, 120.0));
        assert!(!scroll_is_at_limit((0.0, 108.0), (0.0, 108.0), 0.0, -120.0));
        assert!(!scroll_is_at_limit((0.0, 106.0), (0.0, 108.0), 0.0, 120.0));
    }

    #[test]
    fn each_axis_is_read_on_its_own() {
        assert!(scroll_is_at_limit((300.0, 0.0), (300.0, 900.0), 120.0, 0.0));
        assert!(!scroll_is_at_limit((0.0, 0.0), (300.0, 900.0), 120.0, 0.0));
        assert!(scroll_is_at_limit((0.0, 0.0), (300.0, 900.0), -120.0, 0.0));
        assert!(!scroll_is_at_limit(
            (300.0, 0.0),
            (300.0, 900.0),
            -120.0,
            0.0
        ));
    }

    #[test]
    fn one_axis_with_room_keeps_the_scroll_alive() {
        assert!(!scroll_is_at_limit(
            (0.0, 108.0),
            (300.0, 108.0),
            120.0,
            120.0
        ));
        assert!(!scroll_is_at_limit(
            (300.0, 0.0),
            (300.0, 900.0),
            120.0,
            120.0
        ));
    }

    #[test]
    fn a_scroll_that_asks_for_nothing_is_not_at_a_limit() {
        assert!(!scroll_is_at_limit((0.0, 0.0), (0.0, 0.0), 0.0, 0.0));
    }
}
