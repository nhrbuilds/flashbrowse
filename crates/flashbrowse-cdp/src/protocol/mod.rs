//! Strongly-typed CDP protocol envelopes.
//!
//! Each submodule mirrors one CDP domain and exposes plain `Serialize`/`Deserialize`
//! structs plus free async helpers taking `&CdpClient`. See `transport` for the
//! untyped fallback (`send`).

// Not every shape of the wire format is on a path this crate reads today.
// The module mirrors the protocol, so a field or a request type can be present
// for completeness, and `#[doc(hidden)]` keeps it out of the documented API.
// Without this, the mirror would be trimmed to whatever the current code
// happens to call.
#![allow(dead_code)]

pub mod accessibility;
pub mod browser;
pub mod css;
pub mod dom;
pub mod emulation;
pub mod fetch;
pub mod input;
pub mod network;
pub mod page;
pub mod runtime;
pub mod target;

#[cfg(test)]
mod wire_names;
