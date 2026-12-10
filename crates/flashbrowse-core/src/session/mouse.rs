//! Coordinate-based mouse input for Chrome (CDP).
//!
//! The coordinates are viewport CSS pixels: the same space
//! `getBoundingClientRect` reports and the same space `Input.dispatchMouseEvent`
//! expects, where the origin is the top left of the visible viewport. A device
//! pixel ratio never changes it.

use super::*;
use crate::actions::mouse::{MouseButton, MouseCommand};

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
                self.dispatch_mouse(
                    "mouseWheel",
                    *x,
                    *y,
                    None,
                    None,
                    None,
                    Some((*delta_x, *delta_y)),
                )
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
