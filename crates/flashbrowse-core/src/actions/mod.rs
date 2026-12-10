//! Action executors (`click`, `fill`, `scroll`, `keys`).
//!
//! `select` lives in `session::select` because it spans both engines and needs
//! the session's action map, frame offsets, and real input.

pub mod click;
pub mod drag;
pub mod fill;
pub mod guard;
pub mod keys;
pub mod mouse;
pub mod scroll;
pub mod touch;

pub use click::box_center;
pub use mouse::{MouseAction, MouseButton, MouseCommand};
pub use scroll::ScrollDirection;
