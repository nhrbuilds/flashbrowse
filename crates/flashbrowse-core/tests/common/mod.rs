//! Shared, dependency-free test helpers.
//!
//! Integration test binaries cannot import from one another, so anything used
//! by more than one test file belongs here (Rust looks for `common/mod.rs`,
//! not `common.rs`). Modules are `pub` and carry `#![allow(dead_code)]`
//! internally, because each test binary compiles this file separately and only
//! uses part of it.

pub mod fault_server;
pub mod parity;
pub mod pdf_inspect;
