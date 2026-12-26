//! Firefox WebDriver BiDi driver for flashbrowse.
//!
//! Spawns headless Firefox on `about:blank` with `--remote-debugging-port`,
//! which is what starts the WebDriver BiDi endpoint on Firefox 141 and newer
//! (the old `remote.active-protocols` preference is gone and is never set), and
//! speaks native WebDriver BiDi JSON-RPC over WebSocket
//! (`ws://127.0.0.1:<port>/session`) without `geckodriver`.

#![forbid(unsafe_code)]
#![cfg_attr(
    not(test),
    deny(
        clippy::arithmetic_side_effects,
        clippy::expect_used,
        clippy::indexing_slicing,
        clippy::print_stderr,
        clippy::print_stdout,
        clippy::string_slice,
        clippy::panic,
        clippy::todo,
        clippy::unimplemented,
        clippy::unreachable,
        clippy::unwrap_used
    )
)]

#[cfg(all(not(test), panic = "abort"))]
compile_error!("flashbrowse requires panic unwinding for panic recovery.");

pub mod error;
pub mod events;
pub mod ladybird;
pub mod launcher;
#[doc(hidden)]
pub mod protocol;
pub mod runtime;
#[doc(hidden)]
pub mod test_support;
pub mod transport;

pub use error::{BidiError, FirefoxNotAvailable, LadybirdNotAvailable};
pub use events::{BidiEvent, BidiEventEmitter, BidiEventObserver};
pub use ladybird::{
    find_ladybird_driver, launch_connected_ladybird, LadybirdLaunchOptions, LadybirdProcess,
};
pub use launcher::{
    find_firefox, firefox_version, launch_connected_firefox, managed_firefox_root,
    FirefoxLaunchOptions, FirefoxProcess,
};
pub use transport::BidiClient;
