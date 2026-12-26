//! Error types for `flashbrowse-bidi`.

use std::path::PathBuf;

use thiserror::Error;

/// Firefox is not installed or not on PATH.
#[derive(Debug, Error)]
#[error("no Firefox binary found (searched: {searched:?})")]
pub struct FirefoxNotAvailable {
    pub searched: Vec<String>,
}

/// The Ladybird WebDriver service is not installed or not on PATH.
#[derive(Debug, Error)]
#[error("no Ladybird WebDriver service found (searched: {searched:?})")]
pub struct LadybirdNotAvailable {
    pub searched: Vec<String>,
}

/// Errors surfaced by the Firefox WebDriver BiDi launcher, transport, or protocol layer.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum BidiError {
    #[error(transparent)]
    FirefoxNotAvailable(#[from] FirefoxNotAvailable),

    #[error(transparent)]
    LadybirdNotAvailable(#[from] LadybirdNotAvailable),

    #[error("failed to spawn the Ladybird WebDriver service at {path}: {source}")]
    LadybirdSpawnFailed {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },

    #[error("the Ladybird WebDriver service on port {port} did not start listening within {seconds}s{stderr}")]
    LadybirdLaunchTimeout {
        port: u16,
        seconds: u64,
        /// Preformatted stderr tail (`""` when nothing was captured).
        stderr: String,
    },

    #[error("Ladybird WebDriver service error: {0}")]
    LadybirdService(String),

    #[error("failed to spawn Firefox at {path}: {source}")]
    SpawnFailed {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },

    #[error("timed out waiting for WebDriver BiDi WebSocket URL after {seconds}s{stderr}")]
    LaunchTimeout {
        seconds: u64,
        /// Preformatted stderr tail (`""` when nothing was captured).
        stderr: String,
    },

    #[error("Firefox exited before publishing WebDriver BiDi endpoint (code: {code:?}){stderr}")]
    ExitedEarly {
        code: Option<i32>,
        /// Preformatted stderr tail (`""` when nothing was captured).
        stderr: String,
    },

    #[error("launch failed: {0}")]
    LaunchFailed(String),

    #[error("failed to connect WebSocket to {url}: {detail}")]
    WsConnectFailed { url: String, detail: String },

    /// A call that was not answered in time.
    ///
    /// `detail` is what the caller could still find out about the call, and is
    /// empty when there is nothing to add. A navigation whose `load` event
    /// never arrived uses it to say whether the context is still in the tree,
    /// what the tree lists and what the document reads, because a bare method
    /// name cannot tell a replaced context from a document that never
    /// committed or a frame that never settled.
    #[error("WebDriver BiDi call timed out: {method}{detail}")]
    Timeout { method: String, detail: String },

    #[error("WebDriver BiDi socket disconnected while awaiting response for {method}")]
    Disconnected { method: String },

    #[error("JSON nesting exceeds WebDriver BiDi depth limit")]
    DepthLimitExceeded,

    #[error("WebDriver BiDi protocol error for {method}: {error}: {message}")]
    ProtocolError {
        method: String,
        error: String,
        message: String,
    },

    #[error("JSON serialization error: {0}")]
    Json(#[from] serde_json::Error),

    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
}
