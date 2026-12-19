//! Coordinate-based mouse input.
//!
//! The coordinates are **viewport CSS pixels**: the origin `(0, 0)` is the top
//! left of the visible viewport, and one unit is one CSS pixel. This is the
//! space `getBoundingClientRect` reports, the space `DOM.getBoxModel` quads
//! are in, and the space WebDriver BiDi calls a `viewport` origin. A device
//! pixel ratio never changes it: a page on a 2x display still takes CSS
//! pixels, so the same coordinate works on every display.
//!
//! A screenshot PNG is a different space: it is rendered at the device pixel
//! ratio, so image pixels are CSS pixels times that ratio. An agent that
//! reads a coordinate off a PNG has to divide by the ratio first. The
//! set-of-marks capture avoids that entirely, because it hands back action
//! ids instead of pixels.

/// A mouse button.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum MouseButton {
    Left,
    Middle,
    Right,
}

impl MouseButton {
    /// Parse `"left" | "middle" | "right"` (case-insensitive).
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "left" => Some(Self::Left),
            "middle" => Some(Self::Middle),
            "right" => Some(Self::Right),
            _ => None,
        }
    }

    /// The name CDP expects in `Input.dispatchMouseEvent`.
    pub(crate) fn cdp_name(self) -> &'static str {
        match self {
            Self::Left => "left",
            Self::Middle => "middle",
            Self::Right => "right",
        }
    }

    /// The `buttons` bitmask CDP expects while the button is held.
    pub(crate) fn cdp_mask(self) -> i32 {
        match self {
            Self::Left => 1,
            Self::Middle => 4,
            Self::Right => 2,
        }
    }

    /// The button code WebDriver BiDi expects (0 left, 1 middle, 2 right).
    pub(crate) fn bidi_code(self) -> u32 {
        match self {
            Self::Left => 0,
            Self::Middle => 1,
            Self::Right => 2,
        }
    }
}

/// The mouse operation a caller asked for.
#[derive(Debug, Clone, Copy, PartialEq)]
#[non_exhaustive]
pub enum MouseCommand {
    /// Press and release at a point. `click_count` is 1 for a click and 2
    /// for a double click.
    Click {
        x: f64,
        y: f64,
        button: MouseButton,
        click_count: u32,
    },
    /// Move the pointer to a point without pressing anything.
    Move { x: f64, y: f64 },
    /// Press a button and keep it held.
    Down { x: f64, y: f64, button: MouseButton },
    /// Release a held button.
    Up { x: f64, y: f64, button: MouseButton },
    /// Press at one point, move to another, release there.
    Drag {
        from_x: f64,
        from_y: f64,
        to_x: f64,
        to_y: f64,
    },
    /// Turn the wheel at a point.
    Wheel {
        x: f64,
        y: f64,
        delta_x: f64,
        delta_y: f64,
    },
    /// Touch the screen at a point.
    Tap { x: f64, y: f64 },
}

/// The named mouse operations the tools expose.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum MouseAction {
    Click,
    DoubleClick,
    RightClick,
    Move,
    Down,
    Up,
    Drag,
    Wheel,
    Tap,
}

impl MouseAction {
    /// Parse the action name (case-insensitive).
    ///
    /// The names are exactly the ones the tool schema advertises, so a name
    /// this accepts is a name a caller can actually send.
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "click" => Some(Self::Click),
            "double_click" => Some(Self::DoubleClick),
            "right_click" => Some(Self::RightClick),
            "move" => Some(Self::Move),
            "down" => Some(Self::Down),
            "up" => Some(Self::Up),
            "drag" => Some(Self::Drag),
            "wheel" => Some(Self::Wheel),
            "tap" => Some(Self::Tap),
            _ => None,
        }
    }

    /// The canonical name of the action.
    pub fn name(self) -> &'static str {
        match self {
            Self::Click => "click",
            Self::DoubleClick => "double_click",
            Self::RightClick => "right_click",
            Self::Move => "move",
            Self::Down => "down",
            Self::Up => "up",
            Self::Drag => "drag",
            Self::Wheel => "wheel",
            Self::Tap => "tap",
        }
    }

    /// The action names this tool accepts, in the order they are listed to a
    /// caller.
    pub fn all() -> &'static [Self] {
        &[
            Self::Click,
            Self::DoubleClick,
            Self::RightClick,
            Self::Move,
            Self::Down,
            Self::Up,
            Self::Drag,
            Self::Wheel,
            Self::Tap,
        ]
    }
}

#[cfg(test)]
mod tests {
    use super::{MouseAction, MouseButton};

    #[test]
    fn parses_buttons() {
        assert_eq!(MouseButton::parse("left"), Some(MouseButton::Left));
        assert_eq!(MouseButton::parse("MIDDLE"), Some(MouseButton::Middle));
        assert_eq!(MouseButton::parse(" right "), Some(MouseButton::Right));
        assert_eq!(MouseButton::parse("extra"), None);
    }

    #[test]
    fn button_codes_differ_per_engine() {
        // CDP uses names and a bitmask, BiDi uses 0/1/2.
        assert_eq!(MouseButton::Right.cdp_name(), "right");
        assert_eq!(MouseButton::Right.cdp_mask(), 2);
        assert_eq!(MouseButton::Middle.cdp_mask(), 4);
        assert_eq!(MouseButton::Left.cdp_mask(), 1);
        assert_eq!(MouseButton::Middle.bidi_code(), 1);
        assert_eq!(MouseButton::Right.bidi_code(), 2);
    }

    #[test]
    fn parses_actions() {
        assert_eq!(MouseAction::parse("click"), Some(MouseAction::Click));
        assert_eq!(
            MouseAction::parse("double_click"),
            Some(MouseAction::DoubleClick)
        );
        assert_eq!(
            MouseAction::parse("RIGHT_CLICK"),
            Some(MouseAction::RightClick)
        );
        assert_eq!(MouseAction::parse("wheel"), Some(MouseAction::Wheel));
        assert_eq!(MouseAction::parse("nope"), None);
        // An alias the tool schema never advertises must not parse here
        // either, so the two stay the same set.
        assert_eq!(MouseAction::parse("double-click"), None);
        assert_eq!(MouseAction::parse("scroll"), None);
        assert_eq!(MouseAction::all().len(), 9);
        for action in MouseAction::all() {
            assert_eq!(
                MouseAction::parse(action.name()),
                Some(*action),
                "every advertised action must parse back to itself"
            );
        }
    }
}
