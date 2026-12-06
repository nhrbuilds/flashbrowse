//! Coordinate-based mouse input for Firefox (WebDriver BiDi).
//!
//! The coordinates are viewport CSS pixels: the same space
//! `getBoundingClientRect` reports. BiDi pointer actions take their origin
//! as `viewport`, which is exactly that space, and BiDi integer coordinates
//! are the pixel grid, so the coordinates are rounded to whole pixels.

use super::*;
use crate::actions::mouse::MouseCommand;

impl BidiSession {
    /// Run one mouse command at viewport coordinates and return the refreshed
    /// semantic tree.
    pub async fn mouse(&mut self, command: &MouseCommand) -> Result<String, CoreError> {
        let context = self.context_id.clone();
        match command {
            MouseCommand::Move { x, y } => {
                input::move_to(&self.client, &context, px(*x), px(*y)).await?;
            }
            MouseCommand::Click {
                x,
                y,
                button,
                click_count,
            } => {
                let count = if *click_count == 0 { 1 } else { *click_count };
                input::click_at(
                    &self.client,
                    &context,
                    px(*x),
                    px(*y),
                    button.bidi_code(),
                    count,
                )
                .await?;
            }
            MouseCommand::Down { x, y, button } => {
                input::pointer_down(&self.client, &context, px(*x), px(*y), button.bidi_code())
                    .await?;
            }
            MouseCommand::Up { x, y, button } => {
                input::pointer_up(&self.client, &context, px(*x), px(*y), button.bidi_code())
                    .await?;
            }
            MouseCommand::Drag {
                from_x,
                from_y,
                to_x,
                to_y,
            } => {
                input::drag_and_drop_points(
                    &self.client,
                    &context,
                    px(*from_x),
                    px(*from_y),
                    px(*to_x),
                    px(*to_y),
                )
                .await?;
            }
            MouseCommand::Tap { .. } => {
                // Firefox only fires a touch event when the profile sets
                // `dom.w3c_touch_events.enabled=1`. flashbrowse does not own
                // the caller's profile, so a tap here would silently do
                // nothing. It fails instead.
                return Err(CoreError::UnsupportedOnEngine {
                    feature: "tap".to_string(),
                });
            }
            MouseCommand::Wheel {
                x,
                y,
                delta_x,
                delta_y,
            } => {
                input::wheel_scroll(
                    &self.client,
                    &context,
                    px(*x),
                    px(*y),
                    px(*delta_x),
                    px(*delta_y),
                )
                .await?;
            }
        }
        self.post_action_settle(Duration::from_millis(300)).await?;
        self.refresh_title_url().await;
        self.rebuild_tree().await
    }
}

/// A CSS pixel coordinate rounded to the integer pixel grid BiDi uses.
fn px(value: f64) -> i64 {
    value.round() as i64
}
