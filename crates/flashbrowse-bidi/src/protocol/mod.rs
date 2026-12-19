//! Typed WebDriver BiDi protocol domains.

// Not every shape of the wire format is on a path this crate reads today.
// The module mirrors the protocol, so a field or a request type can be present
// for completeness, and `#[doc(hidden)]` keeps it out of the documented API.
// Without this, the mirror would be trimmed to whatever the current code
// happens to call.
#![allow(dead_code)]

pub mod browser;
pub mod browsing_context;
pub mod emulation;
pub mod input;
pub mod network;
pub mod permissions;
pub mod script;
pub mod session;
pub mod storage;
