//! Browser engine seam (Chrome CDP and Firefox WebDriver BiDi).
//!
//! [`CdpDriver`] and [`BiDiDriver`] both implement [`BrowserDriver`]. The BiDi
//! driver lives here in `flashbrowse-core` (it depends on the shared tree and
//! interceptor code); `flashbrowse-bidi` holds only the transport, launcher and
//! protocol types.
//!
//! The seam covers the **engine-neutral** primitives: resource policy,
//! in-page evaluation, the accessibility tree and screen capture. The input and
//! DOM-query primitives (`click`, `fill`, `select`, `press_key`, uploads) are
//! implemented per engine in `session/` (`session/actions.rs` for CDP,
//! `session/bidi/actions.rs` for BiDi) rather than on this trait, because they
//! resolve action ids through engine-specific node handles.

mod bidi;
mod cdp;
mod frames;

use std::collections::HashMap;

use async_trait::async_trait;
use flashbrowse_cdp::protocol::accessibility::AXNode;
use serde_json::Value;

use crate::resource_policy::ResourcePolicy;
use crate::CoreError;

pub(crate) use bidi::handle_blocked_request;
pub(crate) use bidi::BIDI_CLOSED_SHADOW_PRELOAD;
pub use bidi::{BiDiDriver, BidiInterceptController};
pub use cdp::CdpDriver;
pub use frames::FrameRegistry;

/// How many child frames one tree walk reads.
///
/// A page with more frames than this is walked up to the cap, and the result
/// states how many frames the cap left out.
pub(crate) const MAX_CHILD_FRAMES: usize = 32;

/// What a selector match looks like after the accessibility walk.
///
/// The count is every element of the document that matches the selector,
/// including the ones the walk prunes as hidden. The backend ids are the
/// matches that are also actionable, each with the session it was found in.
#[derive(Debug, Clone, Default)]
pub struct SelectorMatches {
    /// How many elements match the selector.
    pub count: usize,
    /// The backend ids of the matching elements that are actionable.
    pub backend_ids: Vec<i64>,
    /// The session each backend id of `backend_ids` was found in, by index.
    ///
    /// A backend node id is only unique inside its own CDP session: an
    /// out-of-process frame numbers its nodes in its own space, so the same
    /// number can name a different element of the main frame. Empty for a
    /// driver whose ids are unique across the whole session (Firefox), where
    /// the session carries no information.
    pub sessions: Vec<Option<String>>,
}

impl SelectorMatches {
    /// Record a match and the session it was found in.
    pub fn push_match(&mut self, session_id: Option<&str>, backend_node_id: i64) {
        self.backend_ids.push(backend_node_id);
        self.sessions.push(session_id.map(str::to_string));
    }

    /// Every recorded match with the session it was found in.
    pub fn with_sessions(&self) -> impl Iterator<Item = (Option<&str>, i64)> + '_ {
        self.backend_ids
            .iter()
            .enumerate()
            .map(move |(index, backend)| {
                let session = self
                    .sessions
                    .get(index)
                    .and_then(|session| session.as_deref());
                (session, *backend)
            })
    }
}

/// CDP session and parent `<iframe>` owner handle for a child frame.
///
/// `out_of_process` records whether the frame has its own CDP session, and it
/// decides how a coordinate must be interpreted. Measured against Chromium: on
/// the main session, `DOM.getBoxModel` returns main-frame relative quads for an
/// element inside an in-process frame, both same-origin and cross-origin, while
/// an out-of-process frame's own session returns frame-local quads.
#[derive(Debug, Clone)]
pub struct FrameSession {
    pub session_id: String,
    pub owner_backend: Option<i64>,
    pub out_of_process: bool,
}

/// What a tree fetch walked, and what it left out.
///
/// The counts are part of the accuracy contract: a frame cap or a frame that
/// could not be read must be visible in the result, never silent.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FrameWalk {
    /// Child frames whose content was spliced into the tree.
    pub walked: usize,
    /// Child frames of this page whose content could not be read.
    pub failed: usize,
    /// Child frames left out because the walk reached its cap.
    pub skipped: usize,
    /// Child frames the page attached that have no content yet.
    pub pending: usize,
    /// Child frames that still had no content when the walk stopped waiting.
    pub empty: usize,
    /// Child frames of this page that live inside another frame of this page.
    ///
    /// They are recognised and counted, not read: a coordinate inside one
    /// needs the offset of the frame it lives in composed with its own.
    pub nested: usize,
}

/// A fetched accessibility tree, its per-node frame sessions, and what the
/// frame walk did.
#[derive(Debug, Default)]
pub struct AxTree {
    pub nodes: Vec<AXNode>,
    pub node_sessions: HashMap<String, FrameSession>,
    pub frames: FrameWalk,
}

/// Engine-neutral browser primitives (one flattened page target).
#[async_trait]
pub trait BrowserDriver: Send + Sync {
    /// Apply the session's network resource policy.
    async fn set_resource_policy(&self, policy: ResourcePolicy) -> Result<(), CoreError>;
    /// Replace the network blocklist with `patterns`.
    async fn set_blocklist(&self, patterns: Vec<String>) -> Result<(), CoreError>;
    /// Evaluate an expression in the page and return its value.
    async fn evaluate(&self, expression: &str) -> Result<Value, CoreError>;
    /// Evaluate an expression whose result is a promise, resolving it first.
    ///
    /// The default falls back to [`evaluate`](Self::evaluate), which does not
    /// resolve promises. An engine that can await must override this so
    /// `await document.fonts.ready`-style waits settle rather than returning a
    /// `Promise` object.
    async fn evaluate_awaiting_promise(&self, expression: &str) -> Result<Value, CoreError> {
        self.evaluate(expression).await
    }
    /// Resolve once pending font loads settle (`document.fonts.ready`), then
    /// return the final `document.fonts.status`.
    ///
    /// Engine-neutral: built on [`evaluate_awaiting_promise`](Self::evaluate_awaiting_promise).
    /// A page with no `FontFaceSet` reports `loaded`.
    async fn await_fonts_ready(&self) -> Result<Value, CoreError> {
        self.evaluate_awaiting_promise(
            "document.fonts && document.fonts.ready ? document.fonts.ready.then(() => document.fonts.status) : 'loaded'",
        )
        .await
    }
    /// Fetch the full accessibility tree.
    async fn get_full_ax_tree(&self) -> Result<Vec<AXNode>, CoreError>;
    /// Fetch the full accessibility tree plus `node_id -> FrameSession`
    /// overrides for out-of-process iframes (OOPIFs), and what the frame
    /// walk did.
    async fn get_full_ax_tree_with_sessions(&self) -> Result<AxTree, CoreError> {
        Ok(AxTree {
            nodes: self.get_full_ax_tree().await?,
            node_sessions: HashMap::new(),
            frames: FrameWalk::default(),
        })
    }
    /// What the last accessibility walk left out because it hit a depth
    /// limit: the nodes it did not read, and the nodes whose derived name it
    /// could not read completely.
    ///
    /// The default reports nothing left out. An engine whose walk reads the
    /// whole tree has no depth limit to state.
    #[allow(dead_code)] // driver capability the whole-tree engines answer with zero
    async fn last_omitted_nodes(&self) -> (usize, usize) {
        (0, 0)
    }
    /// Capture a PNG screenshot (base64).
    async fn capture_screenshot(&self, full_page: bool) -> Result<String, CoreError>;
    /// Capture a PNG screenshot (base64) with an optional clip viewport.
    async fn capture_screenshot_clipped(
        &self,
        full_page: bool,
        clip: Option<flashbrowse_cdp::protocol::page::Viewport>,
    ) -> Result<String, CoreError> {
        let _ = clip;
        self.capture_screenshot(full_page).await
    }
}

#[async_trait]
impl BrowserDriver for CdpDriver {
    async fn set_resource_policy(&self, policy: ResourcePolicy) -> Result<(), CoreError> {
        CdpDriver::set_resource_policy(self, policy).await
    }

    async fn set_blocklist(&self, patterns: Vec<String>) -> Result<(), CoreError> {
        CdpDriver::set_blocklist(self, patterns).await
    }

    async fn evaluate(&self, expression: &str) -> Result<Value, CoreError> {
        CdpDriver::evaluate(self, expression).await
    }

    async fn evaluate_awaiting_promise(&self, expression: &str) -> Result<Value, CoreError> {
        CdpDriver::evaluate_awaiting_promise(self, expression).await
    }

    async fn get_full_ax_tree(&self) -> Result<Vec<AXNode>, CoreError> {
        CdpDriver::get_full_ax_tree(self).await
    }

    async fn get_full_ax_tree_with_sessions(&self) -> Result<AxTree, CoreError> {
        CdpDriver::get_full_ax_tree_with_sessions(self).await
    }

    async fn last_omitted_nodes(&self) -> (usize, usize) {
        // Chromium reads its whole accessibility tree in one call, so there
        // is no depth limit to state. (Delegating to a same-named method here
        // would call this very function again.)
        (0, 0)
    }
    async fn capture_screenshot(&self, full_page: bool) -> Result<String, CoreError> {
        CdpDriver::capture_screenshot(self, full_page).await
    }

    async fn capture_screenshot_clipped(
        &self,
        full_page: bool,
        clip: Option<flashbrowse_cdp::protocol::page::Viewport>,
    ) -> Result<String, CoreError> {
        CdpDriver::capture_screenshot_clipped(self, full_page, clip).await
    }
}
