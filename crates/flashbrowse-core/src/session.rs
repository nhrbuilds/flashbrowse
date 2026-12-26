//! High-level browser session controller.

use std::collections::HashMap;
use std::future::Future;
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::time::Duration;

use flashbrowse_cdp::protocol::{
    browser, dom, emulation, fetch, input, network, page, runtime, target,
};
use flashbrowse_cdp::{CdpClient, CdpError, ChromeProcess, LaunchOptions};
use serde_json::Value;

use crate::actions::fill::escape_event;
use crate::actions::{box_center, ScrollDirection};
use crate::driver::{BrowserDriver, CdpDriver, FrameRegistry, FrameSession, MAX_CHILD_FRAMES};
use crate::engine::BrowserEngine;
use crate::interceptor::{blocked_patterns, blocked_patterns_for_screenshot};
use crate::markdown::{Coverage, ExtractionStats, MarkdownDocument, EXTRACT_SCRIPT};
use crate::observability_session::{
    recv_until_stop, spawn_supervised, ConsoleEntry, ConsoleTracker, NetworkEntry,
    NetworkLogTracker, RouteInterceptor, RouteRule,
};
use crate::resource_policy::ResourcePolicy;
use crate::stealth::{
    build_ua_override, stealth_script, StealthProfile, SETTLE_DIAGNOSTICS_SCRIPT,
};
use crate::tree::action_ids::{shift_action_ids, shift_node_ids, ActionIdSpace, DocumentKeyer};
use crate::tree::{
    compress, render_nested, ActionMap, ActionSpaceSnapshot, SemanticNode, SnapshotMeta,
    SnapshotOptions,
};

mod actions;
mod bidi;
mod capture;
mod cookies;
mod dispatch;
pub(crate) mod emulation_overrides;
mod geometry;
mod http_auth;
mod lifecycle;
pub mod limits;
mod media_emulation;
mod mouse;
mod navigation;
mod navigation_identity;
mod observability;
mod select;
mod select_scripts;
mod settling;
mod storage;
mod tabs;
mod targeting;
mod verify;

use bidi::BidiSession;
use settling::NetActivity;

pub use cookies::{CookieAction, CookieInfo, CookieSpec, StorageAction, StorageArea};
pub use emulation_overrides::{is_locale_tag, is_timezone_id};
pub use flashbrowse_cdp::launcher::ChromeVariant;
pub use lifecycle::{probe_attach_endpoint, probe_attach_endpoints};
pub use media_emulation::{
    ColorScheme, ForcedColors, MediaEmulation, ReducedMotion, TouchEmulation,
};
pub use targeting::{LocatorInfo, ResolvedTarget, Target};
pub use verify::{CheckOutcome, ValueExpect, VerifyCheck, VerifyKind, VerifyReport};

/// Best-effort cleanup for an isolated Chrome context while unwinding or when
/// an operation is cancelled. The explicit async cleanup path disarms this
/// guard only after Chrome confirms disposal.
struct BrowserContextCleanup {
    client: Arc<CdpClient>,
    browser_context_id: Option<String>,
}

impl BrowserContextCleanup {
    fn new(client: Arc<CdpClient>, browser_context_id: String) -> Self {
        Self {
            client,
            browser_context_id: Some(browser_context_id),
        }
    }

    async fn dispose(&mut self) -> Result<(), CdpError> {
        let Some(browser_context_id) = self.browser_context_id.as_deref() else {
            return Ok(());
        };
        target::dispose_browser_context(&self.client, browser_context_id).await?;
        self.browser_context_id = None;
        Ok(())
    }
}

impl Drop for BrowserContextCleanup {
    fn drop(&mut self) {
        let Some(browser_context_id) = self.browser_context_id.take() else {
            return;
        };
        let client = Arc::clone(&self.client);
        let schedule = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            match flashbrowse_cdp::runtime::spawn(async move {
                match flashbrowse_cdp::runtime::run(target::dispose_browser_context(
                    &client,
                    &browser_context_id,
                ))
                .await
                {
                    Ok(Ok(())) => {}
                    Ok(Err(error)) | Err(error) => {
                        tracing::warn!(%error, "deferred isolated browser context cleanup failed");
                    }
                }
            }) {
                Ok(_task) => {}
                Err(error) => {
                    tracing::warn!(%error, "could not schedule isolated browser context cleanup");
                }
            }
        }));
        if let Err(payload) = schedule {
            flashbrowse_cdp::runtime::discard_panic_payload(payload);
        }
    }
}

/// Restore the configured resource policy if capture is cancelled or panics.
///
/// Normal errors use the awaited restoration path. `Drop` schedules the same
/// restoration for cancellation or unwinding, preserving the browser client
/// and its isolated contexts whenever the CDP connection remains usable.
struct FaithfulRenderGuard {
    client: Arc<CdpClient>,
    session_id: String,
    resource_policy: ResourcePolicy,
    restore_needed: Arc<AtomicBool>,
    capture_lock: Option<tokio::sync::OwnedMutexGuard<()>>,
    armed: bool,
}

impl Drop for FaithfulRenderGuard {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        let client = Arc::clone(&self.client);
        let session_id = self.session_id.clone();
        let patterns = blocked_patterns(self.resource_policy);
        let restore_needed = Arc::clone(&self.restore_needed);
        let Some(capture_lock) = self.capture_lock.take() else {
            return;
        };
        let restore = async move {
            match flashbrowse_cdp::runtime::run(network::set_blocked_urls(
                &client,
                &session_id,
                patterns,
            ))
            .await
            {
                Ok(Ok(())) => Ok(()),
                Ok(Err(error)) | Err(error) => Err(error.to_string()),
            }
        };
        let schedule = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            match schedule_faithful_render_restore(capture_lock, restore_needed, restore) {
                Ok(()) => {}
                Err(error) => {
                    self.restore_needed
                        .store(true, std::sync::atomic::Ordering::Release);
                    tracing::warn!(target: "flashbrowse_core::session", %error, "could not schedule resource policy restoration");
                }
            }
        }));
        if let Err(payload) = schedule {
            self.restore_needed
                .store(true, std::sync::atomic::Ordering::Release);
            drop(self.capture_lock.take());
            flashbrowse_cdp::runtime::discard_panic_payload(payload);
        }
    }
}

fn schedule_faithful_render_restore<F>(
    capture_lock: tokio::sync::OwnedMutexGuard<()>,
    restore_needed: Arc<AtomicBool>,
    restore: F,
) -> Result<(), CdpError>
where
    F: Future<Output = Result<(), String>> + Send + 'static,
{
    flashbrowse_cdp::runtime::spawn(async move {
        match restore.await {
            Ok(()) => {
                restore_needed.store(false, std::sync::atomic::Ordering::Release);
                tracing::debug!(target: "flashbrowse_core::session", "restored resource policy after capture cancellation");
            }
            Err(error) => {
                restore_needed.store(true, std::sync::atomic::Ordering::Release);
                tracing::warn!(target: "flashbrowse_core::session", %error, "deferred resource policy restoration failed");
            }
        }
        drop(capture_lock);
    })?;
    Ok(())
}

const SETTLE_DOM_STATS_JS: &str = r#"(() => {
  let count = 0;
  let textLen = document.body ? document.body.innerText.length : 0;
  const pending = [document];
  while (pending.length) {
    const root = pending.pop();
    const els = root.querySelectorAll('*');
    count += els.length;
    for (const el of els) {
      if (el.shadowRoot) {
        textLen += (el.shadowRoot.textContent || '').length;
        pending.push(el.shadowRoot);
      }
    }
  }
  return `${document.readyState}|${count}|${textLen}`;
})()"#;

/// Errors surfaced by the core engine (maps to MCP `tools/call` error).
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum CoreError {
    #[error("CDP error: {0}")]
    Cdp(#[from] CdpError),
    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("action id [{0}] not in current action map")]
    ActionNotFound(u32),
    /// The action IDs no longer name the elements they named when the tree
    /// was printed.
    ///
    /// `open` detaches the browser and a later `act` rebuilds the tree from
    /// the live page. The numbers are positional, so a page that gained or
    /// lost an actionable element between the two calls hands the same
    /// numbers to different elements. Acting on one of those would write
    /// into an element the caller never saw, so it is refused and the caller
    /// is told to print a fresh tree.
    #[error("the action tree moved since it was printed: {detail}. Run open again to print a fresh tree")]
    ActionTreeMoved {
        /// What changed between the printed tree and the live page.
        detail: String,
    },
    /// The session ran out of action IDs.
    ///
    /// Explicit and fatal on purpose: reusing an ID would point an action at
    /// a different element, which is exactly what the session-scoped
    /// allocator exists to prevent.
    #[error("action id space exhausted: the session cannot bind more action ids")]
    ActionIdSpaceExhausted,
    #[error("action id [{0}] has no backend node handle")]
    NoBackendId(u32),
    #[error("action id [{0}] has no box model")]
    NoBoxModel(u32),
    #[error("invalid scroll direction: {0}")]
    InvalidScrollDirection(String),
    /// A key name the browser cannot be asked to press.
    ///
    /// The message names the key and says what is wrong with it, so a
    /// caller that passed a typo or an unsupported key knows which one.
    #[error("unsupported key: {0}")]
    UnsupportedKey(String),
    #[error("navigation failed (browser error page): {0}")]
    NavigationFailed(String),
    /// The server refused the credentials this call gave it.
    ///
    /// The browser re-challenged a request that had already been answered, so
    /// the credentials are wrong rather than the page being unreachable. The
    /// session stops answering at that point: repeating the same credentials
    /// only repeats the refusal, and the browser's own end to that loop is a
    /// retry-limit error that names neither the request nor the credentials.
    #[error("credentials refused: the server re-challenged the request {refusals} time(s), so the browser was told to cancel rather than repeat them")]
    HttpAuthRefused {
        /// How many challenges arrived for a request that was already answered.
        refusals: usize,
    },
    /// An expression evaluated in the page threw.
    ///
    /// The page did not move: the script failed. A caller that reads
    /// "navigation failed" goes looking for the wrong problem.
    #[error("the expression threw in the page: {0}")]
    EvaluationFailed(String),
    /// An attach endpoint that could not be reached.
    ///
    /// The message names the endpoint, because the failure is a
    /// configuration error rather than something a tool call did.
    #[error("the browser endpoint could not be reached: {0}")]
    AttachUnreachable(String),
    /// A storage state that cannot be applied.
    ///
    /// A storage-state problem is not a navigation problem: nothing was
    /// navigated when the file is refused, so the message must not say the
    /// browser showed an error page.
    #[error("storage state refused: {0}")]
    StorageState(String),
    /// A cookie the session refused to plant.
    ///
    /// The refusal names the cookie and the rule it broke, so a caller is
    /// not told a navigation failed when a cookie was simply not allowed.
    #[error("cookie refused: {0}")]
    CookieRefused(String),
    /// A wait that ran out of time.
    ///
    /// The page did not fail: the condition simply never became true, so the
    /// message names what was waited for and for how long.
    #[error("wait_for timed out after {timeout_ms}ms: {condition}")]
    WaitTimeout {
        /// How long the wait was allowed to run, in milliseconds.
        timeout_ms: u64,
        /// What was waited for, in the words of the caller.
        condition: String,
    },
    /// The navigation did not reach the document that was asked for.
    ///
    /// The browser is still showing the document it was showing before the
    /// navigation, so the tree that navigation produced belongs to the
    /// previous page. The error names the URL that was asked for and the one
    /// the browser is showing, because the two are what makes the failure
    /// readable.
    #[error("navigation to {requested} did not reach a new document: {reason}")]
    NavigationStale {
        /// The URL that was asked for.
        requested: String,
        /// The URL the browser is showing.
        shown: String,
        /// Why the navigation was refused.
        reason: String,
    },
    /// A URL the local-file policy refused.
    ///
    /// The refusal names the opt-in, so the caller knows how to open the
    /// file instead of only what is wrong with it.
    #[error(transparent)]
    Url(#[from] crate::url_norm::UrlError),
    #[error("unsupported browser engine: {0}")]
    UnsupportedEngine(String),
    /// A Firefox WebDriver BiDi failure. Kept separate from
    /// [`CoreError::NavigationFailed`] so a transport timeout or a protocol
    /// error does not read as "browser error page".
    #[error("Firefox WebDriver BiDi error: {0}")]
    Bidi(#[from] flashbrowse_bidi::BidiError),
    /// Set-of-marks compositing failed. The capture itself succeeded, but the
    /// labels could not be drawn, so the caller is told instead of receiving
    /// an unmarked image that claims to carry marks.
    #[error("screenshot marks failed: {0}")]
    MarksFailed(String),
    /// `select` was pointed at something that is neither a `<select>` nor a
    /// combobox.
    #[error("action id [{action_id}] is not a select or combobox (found {found})")]
    NotACombobox { action_id: u32, found: String },
    /// No element matches the target.
    #[error("no element matches {query}")]
    TargetNotFound { query: String },
    /// More than one element matches the target.
    ///
    /// Ambiguity is always an error: a silent first pick is how an agent
    /// ends up acting on the wrong element.
    #[error("ambiguous target {query}: {candidates}")]
    AmbiguousTarget { query: String, candidates: String },
    /// The element matches, but it is not in the action tree.
    #[error("the element matching {query} is not in the action tree")]
    TargetNotActionable { query: String },
    /// The selector is not valid CSS.
    #[error("invalid selector {selector:?}: {reason}")]
    InvalidSelector { selector: String, reason: String },
    /// A search pattern could not be compiled.
    #[error("invalid regular expression {pattern:?}: {reason}")]
    InvalidPattern { pattern: String, reason: String },
    /// A locator matches more than one element.
    #[error("the locator {locator} matches {count} elements")]
    LocatorNotUnique { locator: String, count: usize },
    /// `select` found no option matching the wanted text. The selection is
    /// unchanged.
    #[error("no option matching {wanted:?} in action id [{action_id}]; available: {available}")]
    SelectNoMatch {
        action_id: u32,
        wanted: String,
        available: String,
    },
    /// The engine cannot carry the feature.
    ///
    /// A feature that the engine does not support fails with this error, so a
    /// caller never sees a silent no-op.
    #[error("{feature} is not supported on this engine")]
    UnsupportedOnEngine { feature: String },
    /// The engine cannot carry the feature, and the reason is known.
    ///
    /// The refusal names the engine, the feature and what the engine is
    /// missing, so a caller can tell a gated feature from a broken browser
    /// without reading the protocol. The message starts with the error kind,
    /// so a surface that carries text only (an MCP tool result, a CLI line)
    /// still says which refusal it is.
    #[error("unsupported_by_engine: {feature} is not supported by the {engine} engine: {reason}")]
    UnsupportedByEngine {
        /// The engine that refused, as `--engine` spells it.
        engine: String,
        /// The feature, in the words a caller used.
        feature: String,
        /// What the engine is missing.
        reason: String,
    },
    /// `select` could not complete for a reason other than a missing option.
    #[error("select failed: {0}")]
    SelectFailed(String),
    /// Chrome still reports an isolated browser context after disposal.
    #[error("isolated browser context was not disposed: {0}")]
    ContextNotDisposed(String),
    /// The action cannot take effect, so it is refused instead of being
    /// reported as a success that never happened.
    ///
    /// The reason names what the page actually does: a disabled control, a
    /// readonly control, or an input type that cannot hold the value.
    #[error("{action} on action id [{action_id}] cannot take effect: {reason}")]
    ActionRefused {
        action: String,
        action_id: u32,
        reason: String,
    },
    /// A request value is larger than the session accepts.
    ///
    /// The value is refused before it reaches the browser, because a
    /// transport that cannot carry it drops the request without answering
    /// it. The message names the limit and the refused size, so a caller
    /// knows what to cut instead of waiting for a reply that never comes.
    #[error("{kind} is too large: {size} bytes refused, the limit is {limit} bytes")]
    RequestTooLarge {
        kind: String,
        size: usize,
        limit: usize,
    },
}

impl CoreError {
    /// A stable name for the class of this failure.
    ///
    /// A client that has to decide what to do next (snapshot again, raise the
    /// budget, wait longer) should branch on this name rather than on the
    /// message text, which is prose and changes. The set is part of the
    /// surface a client sees: adding a name is additive, renaming one is a
    /// breaking change, and a class that gains a variant keeps its name.
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Cdp(error) => Self::cdp_error_kind(error),
            Self::Bidi(error) => Self::bidi_error_kind(error),
            Self::Json(_) => "serialization",
            Self::ActionNotFound(_) => "action_not_found",
            Self::ActionTreeMoved { .. } => "action_tree_moved",
            Self::ActionIdSpaceExhausted => "action_id_exhausted",
            Self::NoBackendId(_) | Self::NoBoxModel(_) => "action_unavailable",
            Self::InvalidScrollDirection(_)
            | Self::UnsupportedKey(_)
            | Self::NotACombobox { .. }
            | Self::InvalidSelector { .. }
            | Self::InvalidPattern { .. }
            | Self::LocatorNotUnique { .. } => "invalid_params",
            Self::NavigationFailed(_) => "navigation_failed",
            Self::NavigationStale { .. } => "navigation_stale",
            Self::Url(_) => "url_refused",
            Self::HttpAuthRefused { .. } => "http_auth_refused",
            Self::EvaluationFailed(_) => "evaluation_failed",
            Self::AttachUnreachable(_) => "browser_unreachable",
            Self::StorageState(_) => "storage_state_refused",
            Self::CookieRefused(_) => "cookie_refused",
            Self::WaitTimeout { .. } => "timeout",
            Self::UnsupportedEngine(_) => "unsupported_engine",
            Self::UnsupportedOnEngine { .. } => "unsupported_on_engine",
            Self::UnsupportedByEngine { .. } => "unsupported_by_engine",
            Self::MarksFailed(_) => "screenshot_marks_failed",
            Self::TargetNotFound { .. } => "target_not_found",
            Self::AmbiguousTarget { .. } => "target_ambiguous",
            Self::TargetNotActionable { .. } => "target_not_actionable",
            Self::SelectNoMatch { .. } | Self::SelectFailed(_) => "select_failed",
            Self::ContextNotDisposed(_) => "context_not_disposed",
            Self::ActionRefused { .. } => "action_refused",
            Self::RequestTooLarge { .. } => "request_too_large",
        }
    }

    fn cdp_error_kind(error: &CdpError) -> &'static str {
        match error {
            CdpError::Timeout { .. } => "protocol_timeout",
            CdpError::ProtocolError { .. } => "protocol_error",
            CdpError::Disconnected { .. }
            | CdpError::WsConnectFailed { .. }
            | CdpError::InvalidCdpEndpoint { .. } => "browser_unreachable",
            _ => "browser",
        }
    }

    fn bidi_error_kind(error: &flashbrowse_bidi::BidiError) -> &'static str {
        match error {
            flashbrowse_bidi::BidiError::Timeout { .. } => "protocol_timeout",
            flashbrowse_bidi::BidiError::ProtocolError { .. } => "protocol_error",
            flashbrowse_bidi::BidiError::Disconnected { .. }
            | flashbrowse_bidi::BidiError::WsConnectFailed { .. } => "browser_unreachable",
            _ => "browser",
        }
    }
}

#[cfg(test)]
mod kind_tests {
    use super::CoreError;
    use flashbrowse_cdp::CdpError;

    #[test]
    fn a_class_is_a_name_and_not_the_message() {
        // The MCP server sends these names to a client, which branches on
        // them, so a change here is a change to the protocol surface.
        assert_eq!(
            CoreError::WaitTimeout {
                timeout_ms: 5,
                condition: "a condition".to_string(),
            }
            .kind(),
            "timeout"
        );
        assert_eq!(CoreError::ActionNotFound(7).kind(), "action_not_found");
        assert_eq!(
            CoreError::ActionTreeMoved {
                detail: "the tree moved".to_string()
            }
            .kind(),
            "action_tree_moved"
        );
        assert_eq!(
            CoreError::NavigationStale {
                requested: "https://a.test/".to_string(),
                shown: "https://b.test/".to_string(),
                reason: "a reason".to_string(),
            }
            .kind(),
            "navigation_stale"
        );
        assert_eq!(
            CoreError::Cdp(CdpError::Timeout {
                method: "Input.dispatchMouseEvent".to_string(),
            })
            .kind(),
            "protocol_timeout"
        );
        assert_eq!(
            CoreError::RequestTooLarge {
                kind: "evaluate expression".to_string(),
                size: 2,
                limit: 1,
            }
            .kind(),
            "request_too_large",
            "the field named kind is not the class"
        );
    }
}

/// The identity of a settled document, as a session file stores it.
///
/// `time_origin` is `performance.timeOrigin` of the document and `url` the
/// URL it was read at. Both are read from the page, so two processes that
/// look at the same document compute the same identity.
///
/// A process that re-attaches compares the attached document against the
/// hint: the same identity means the document is the one a previous process
/// already gave the full settle window, so the wait can be skipped. A popup,
/// a new tab or a reload has a new identity and waits in full.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct DocumentIdentityHint {
    /// `performance.timeOrigin` of the settled document.
    pub time_origin: Option<String>,
    /// The URL the identity was read at.
    pub url: Option<String>,
}

/// The deadlines one session sets, in one place.
///
/// [`Timeouts::PRODUCTION`] holds the production values. A host slower than
/// the one they were picked on (a two-core Windows CI runner) lengthens them
/// through `FLASHBROWSE_TEST_TIMEOUT_SCALE`, which CI sets for its test legs
/// and nothing else sets, so a session with no scale in its environment keeps
/// exactly the production deadlines.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Timeouts {
    /// One RPC to the browser.
    pub call: Duration,
    /// The handshake to the browser's control endpoint.
    pub connect: Duration,
    /// How long one navigation may take to reach a stable accessibility tree.
    pub open: Duration,
}

impl Timeouts {
    /// The production deadlines.
    ///
    /// The transport pair is named from `flashbrowse_cdp` so the two crates
    /// cannot drift apart, and the settle deadline is the 15s the open loop
    /// has always used.
    pub(crate) const PRODUCTION: Self = Self {
        call: flashbrowse_cdp::transport::TransportTimeouts::DEFAULT.call,
        connect: flashbrowse_cdp::transport::TransportTimeouts::DEFAULT.connect,
        open: Duration::from_secs(15),
    };

    /// The production deadlines multiplied by `scale`.
    ///
    /// A `scale` of 0 or 1 is [`Timeouts::PRODUCTION`].
    pub fn scaled(scale: u32) -> Self {
        let factor = scale.max(1);
        Self {
            call: Self::PRODUCTION.call.saturating_mul(factor),
            connect: Self::PRODUCTION.connect.saturating_mul(factor),
            open: Self::PRODUCTION.open.saturating_mul(factor),
        }
    }

    /// The production deadlines scaled by `FLASHBROWSE_TEST_TIMEOUT_SCALE`.
    ///
    /// A test measures the host it runs on: the same assertions pass on an
    /// idle machine and time out on a loaded two-core runner, so the deadline
    /// is the part a slow host may move. Only the wait grows; every acceptance
    /// still needs the same evidence, so a longer deadline can never accept a
    /// tree a shorter one would have rejected. An absent or unparsable value
    /// means the production deadlines unchanged.
    pub(crate) fn from_env_scale() -> Self {
        let scale = std::env::var("FLASHBROWSE_TEST_TIMEOUT_SCALE")
            .ok()
            .and_then(|raw| raw.trim().parse::<u32>().ok())
            .unwrap_or(1);
        Self::scaled(scale)
    }

    /// These deadlines as the transport's own pair.
    pub fn transport(self) -> flashbrowse_cdp::transport::TransportTimeouts {
        flashbrowse_cdp::transport::TransportTimeouts {
            call: self.call,
            connect: self.connect,
        }
    }
}

impl Default for Timeouts {
    fn default() -> Self {
        Self::from_env_scale()
    }
}

/// The error a settle reports when its deadline expired.
///
/// The seconds in the message come from the deadline that actually ran out, so
/// a log never claims a wait that was not the one performed: a session on a
/// slow host reports the deadline it used, not the production one. `detail`
/// carries the settled evidence (the document, whether it ever committed, and
/// the counters the loop kept), because a failure that reports only a URL
/// cannot be diagnosed without reproducing it.
pub(crate) fn settle_timeout_message(timeouts: Timeouts, detail: &str) -> String {
    format!(
        "page did not reach a stable accessibility tree within {} seconds: {detail}",
        timeouts.open.as_secs()
    )
}

/// Whether a lifecycle event belongs to the navigation a session issued.
///
/// The event emitter forwards every session's events to every subscriber, and
/// a cross-site frame is its own target with its own session and loader, so an
/// event has to match both the session and the loader of the navigation being
/// settled. When the navigation has no loader (a same-document navigation)
/// there is nothing to compare against and the session is the whole test.
pub(crate) fn lifecycle_belongs(
    own_session: bool,
    loader: Option<&str>,
    navigated: Option<&str>,
) -> bool {
    if !own_session {
        return false;
    }
    match navigated {
        Some(navigated) => loader == Some(navigated),
        None => true,
    }
}

/// The predicate a settle was still waiting on when its deadline expired.
///
/// It names the phase, in the order the loop passes through them, so a failure
/// says whether the document arrived, the AX tree was announced, or the tree
/// was still moving.
pub(crate) fn settle_predicate(
    committed: bool,
    ax_complete: bool,
    raw_ax_nodes: u64,
    tree_unchanged: bool,
) -> &'static str {
    if !committed {
        "the requested document never committed"
    } else if raw_ax_nodes == 0 {
        "the accessibility tree is still empty"
    } else if !ax_complete {
        "waiting for Accessibility.loadComplete"
    } else if !tree_unchanged {
        "the accessibility tree is still changing"
    } else {
        "the quiet window never elapsed"
    }
}

/// Session launch configuration.
#[derive(Debug, Clone, Default)]
pub struct SessionConfig {
    /// Explicit Chrome path (`--chrome-path` / `CHROME_PATH`).
    pub chrome_path: Option<PathBuf>,
    /// Network resource load policy (AX tree format is unchanged).
    pub resource_policy: ResourcePolicy,
    /// Browser engine (`chrome` or `firefox`).
    pub engine: BrowserEngine,
    /// Pass `--no-sandbox` (containers/CI). `None` → `FLASHBROWSE_NO_SANDBOX` env.
    pub no_sandbox: Option<bool>,
    /// Extra browser CLI args.
    pub extra_args: Vec<String>,
    /// Keep browser alive after parent CLI exit (`open --session-id`).
    pub persistent: bool,
    /// Default disposition for native JavaScript dialogs.
    pub dialog_policy: DialogPolicy,
    /// Use an existing browser profile when launching a managed browser.
    pub user_data_dir: Option<PathBuf>,
    /// Attach to an existing Chrome debugging endpoint instead of launching.
    pub cdp_url: Option<String>,
    /// Extra certificate authorities for an encrypted `wss://` endpoint.
    pub wss_ca_file: Option<PathBuf>,
    /// Accept any certificate for an encrypted `wss://` endpoint.
    ///
    /// This switches the authentication of the server off, so it belongs to
    /// a self-signed development endpoint and nowhere else.
    pub wss_insecure: bool,
    /// Root directory allowed for MCP storage-state files.
    pub storage_state_root: Option<PathBuf>,
    /// The deadlines this session sets.
    ///
    /// [`Timeouts::default`] is the production behaviour; a slow host scales
    /// them, which lengthens a wait without weakening what it accepts.
    pub timeouts: Timeouts,
    /// Whether a `file://` URL may be opened.
    ///
    /// Local files are closed by default on every surface. This is the
    /// explicit opt-in, set by `--allow-file` or `FLASHBROWSE_ALLOW_FILE=1`.
    pub allow_file: bool,
    /// Whether the MCP server may open a link-local or cloud metadata address.
    ///
    /// The instance metadata service answers on a link-local address, and its
    /// answer is the instance's credentials, so it is closed by default for
    /// the same reason `file://` is. This is the explicit opt-in, set by
    /// `--allow-link-local` or `FLASHBROWSE_ALLOW_LINK_LOCAL=1`.
    pub allow_link_local: bool,
    /// Root for MCP upload inputs and browser downloads.
    pub mcp_file_root: Option<PathBuf>,
    /// Stealth User-Agent/platform/Client-Hints profile (`host-native` default).
    pub stealth_profile: StealthProfile,
    /// Insist on one Chromium build (`None` keeps the default order).
    ///
    /// The full Chrome build separates a cross-site frame into its own
    /// process; the headless shell keeps it in the parent process.
    pub chrome_variant: Option<ChromeVariant>,
    /// Media, offline and touch overrides to apply to the session.
    ///
    /// They belong to the browser session, not to the page, so they are
    /// applied again on every attach, exactly like the stealth script and
    /// the blocked URL list.
    pub media_emulation: MediaEmulation,
    /// A settled document identity a previous process recorded for this target.
    ///
    /// When a re-attach lands on the document this identity describes, its
    /// settle wait can be skipped: that document already had the full quiet
    /// window when the identity was recorded. A popup, a new tab or a reload
    /// reports a new identity and waits in full. `None` (the default) always
    /// waits.
    pub settled_identity: Option<DocumentIdentityHint>,
}

impl SessionConfig {
    /// The trust configuration for an encrypted endpoint.
    pub(crate) fn tls_options(&self) -> flashbrowse_tls::TlsOptions {
        flashbrowse_tls::TlsOptions {
            ca_file: self.wss_ca_file.clone(),
            insecure: self.wss_insecure,
        }
    }

    /// Check the trust configuration of an encrypted endpoint.
    pub(crate) fn validate_tls(&self) -> Result<(), CoreError> {
        if let Some(path) = &self.wss_ca_file {
            if !path.is_file() {
                return Err(CoreError::NavigationFailed(format!(
                    "the CA file {} does not exist",
                    path.display()
                )));
            }
        }
        Ok(())
    }
}

/// Record one attach operation in the metrics trail.
///
/// The endpoint is redacted, and the insecure mode is recorded so a reader can
/// tell later that the server was not authenticated.
pub(crate) fn record_attach(url: &str, started: std::time::Instant, insecure: bool) {
    crate::observability::record_op_with_extras(
        "attach",
        url,
        started,
        None,
        true,
        None,
        crate::observability::RecordExtras {
            settle: None,
            coverage: None,
            tls_insecure: insecure,
        },
    );
}

/// Warn once that the certificate validation of an endpoint is switched off.
///
/// The warning names the host, so a reader can tell which endpoint is not
/// authenticated.
pub(crate) fn warn_insecure_tls(url: &str, insecure: bool) {
    if !insecure {
        return;
    }
    let host = flashbrowse_tls::host_of(url).unwrap_or_else(|| "the endpoint".to_string());
    tracing::warn!(
        target: "flashbrowse_core::session",
        host,
        "certificate validation is disabled for this endpoint (--wss-insecure)"
    );
}

/// Engine-aware configuration that keeps Firefox options out of SessionConfig.
#[derive(Debug, Clone, Default)]
pub struct EngineSessionConfig {
    pub base: SessionConfig,
    pub firefox_path: Option<PathBuf>,
    pub bidi_url: Option<String>,
    /// Explicit `ladybird-driver` path (`--ladybird-path` / `LADYBIRD_PATH`).
    /// The managed install and `PATH` are tried when this is `None`.
    pub ladybird_path: Option<PathBuf>,
    /// Opt-in: start the Ladybird WebDriver service with `--disable-sandbox`.
    /// The sandbox stays on unless a container needs it off.
    pub ladybird_no_sandbox: bool,
}

impl EngineSessionConfig {
    /// Validate the selected browser engine and attachment flags.
    pub fn validate_engine(&self) -> Result<(), CoreError> {
        self.base.validate_tls()?;
        if self.base.cdp_url.is_some() && self.bidi_url.is_some() {
            return Err(CoreError::NavigationFailed(
                "--cdp-url and --bidi-url cannot be used together".into(),
            ));
        }
        match self.base.engine {
            BrowserEngine::Chrome => {
                if self.bidi_url.is_some() {
                    return Err(CoreError::NavigationFailed(
                        "--bidi-url requires --engine firefox".into(),
                    ));
                }
                if self.base.cdp_url.is_some() && self.base.user_data_dir.is_some() {
                    return Err(CoreError::NavigationFailed(
                        "--cdp-url and --user-data-dir cannot be used together".into(),
                    ));
                }
            }
            BrowserEngine::Firefox => {
                if self.base.cdp_url.is_some() {
                    return Err(CoreError::NavigationFailed(
                        "--cdp-url requires --engine chrome".into(),
                    ));
                }
                if self.bidi_url.is_some() && self.base.user_data_dir.is_some() {
                    return Err(CoreError::NavigationFailed(
                        "--bidi-url and --user-data-dir cannot be used together".into(),
                    ));
                }
            }
            BrowserEngine::Ladybird => {
                if self.base.cdp_url.is_some() {
                    return Err(CoreError::NavigationFailed(
                        "--cdp-url requires --engine chrome".into(),
                    ));
                }
                if self.bidi_url.is_some() && self.base.user_data_dir.is_some() {
                    return Err(CoreError::NavigationFailed(
                        "--bidi-url and --user-data-dir cannot be used together".into(),
                    ));
                }
            }
        }
        Ok(())
    }
}

impl From<SessionConfig> for EngineSessionConfig {
    fn from(base: SessionConfig) -> Self {
        Self {
            base,
            ..Self::default()
        }
    }
}

impl std::ops::Deref for EngineSessionConfig {
    type Target = SessionConfig;

    fn deref(&self) -> &Self::Target {
        &self.base
    }
}

impl std::ops::DerefMut for EngineSessionConfig {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.base
    }
}

/// Native JavaScript dialog handling policy.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[non_exhaustive]
pub enum DialogPolicy {
    /// Accept alerts; dismiss confirms and prompts to avoid blocking the page.
    #[default]
    SafeDefault,
    /// Accept all dialog types (prompts receive no text).
    AcceptAll,
    /// Dismiss all dialog types.
    DismissAll,
}

#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct DialogInfo {
    pub dialog_type: String,
    pub message: String,
    pub accepted: bool,
}

#[derive(Debug, Clone, serde::Serialize)]
#[doc(hidden)]
pub struct DownloadInfo {
    pub guid: String,
    pub url: String,
    pub suggested_filename: String,
    pub received_bytes: f64,
    pub total_bytes: f64,
    pub state: String,
}

#[derive(Debug, Default)]
struct DialogState {
    policy: DialogPolicy,
    override_decision: Option<(bool, Option<String>)>,
    last_dialog: Option<DialogInfo>,
}

type DownloadTracker = Arc<std::sync::Mutex<HashMap<String, DownloadInfo>>>;

fn download_directory(config: &SessionConfig) -> PathBuf {
    config
        .mcp_file_root
        .clone()
        .unwrap_or_else(|| crate::paths::cache_dir().join("files"))
        .join("downloads")
}

fn install_download_tracker(
    client: &Arc<CdpClient>,
    stop: tokio::sync::watch::Receiver<()>,
) -> DownloadTracker {
    let downloads: DownloadTracker = Arc::default();
    let mut begun = client.events().subscribe("Browser.downloadWillBegin");
    let mut progress = client.events().subscribe("Browser.downloadProgress");
    let begin_state = downloads.clone();
    let progress_state = downloads.clone();
    let mut stop_begin = stop.clone();
    spawn_supervised(client, async move {
        while let Some(event) = recv_until_stop(&mut begun, &mut stop_begin).await {
            let Some(guid) = event.get("guid").and_then(Value::as_str) else {
                continue;
            };
            if let Ok(mut downloads) = begin_state.lock() {
                downloads.insert(
                    guid.to_string(),
                    DownloadInfo {
                        guid: guid.to_string(),
                        url: event
                            .get("url")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_string(),
                        suggested_filename: event
                            .get("suggestedFilename")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_string(),
                        received_bytes: 0.0,
                        total_bytes: 0.0,
                        state: "inProgress".to_string(),
                    },
                );
            }
        }
    });
    let mut stop_progress = stop;
    spawn_supervised(client, async move {
        while let Some(event) = recv_until_stop(&mut progress, &mut stop_progress).await {
            let Some(guid) = event.get("guid").and_then(Value::as_str) else {
                continue;
            };
            if let Ok(mut downloads) = progress_state.lock() {
                if let Some(info) = downloads.get_mut(guid) {
                    info.received_bytes = event
                        .get("receivedBytes")
                        .and_then(Value::as_f64)
                        .unwrap_or(info.received_bytes);
                    info.total_bytes = event
                        .get("totalBytes")
                        .and_then(Value::as_f64)
                        .unwrap_or(info.total_bytes);
                    info.state = event
                        .get("state")
                        .and_then(Value::as_str)
                        .unwrap_or(&info.state)
                        .to_string();
                }
            }
        }
    });
    downloads
}

impl SessionConfig {
    /// Validate that this legacy configuration can launch or attach Chrome.
    pub fn validate_engine(&self) -> Result<(), CoreError> {
        self.validate_tls()?;
        if self.engine != BrowserEngine::Chrome {
            return Err(CoreError::UnsupportedEngine(format!(
                "{} (chrome only today)",
                self.engine.as_str()
            )));
        }
        if self.cdp_url.is_some() && self.user_data_dir.is_some() {
            return Err(CoreError::NavigationFailed(
                "--cdp-url and --user-data-dir cannot be used together".into(),
            ));
        }
        Ok(())
    }

    /// The browser arguments a Chrome session needs on top of the caller's.
    ///
    /// Chrome blocks the second and the later `window.open` of one click,
    /// so a page that opens several windows at once loses all but the
    /// first one. The popup tracker can only track the windows the browser
    /// actually created, so the blocker is switched off for the session.
    ///
    /// The flag is Chrome specific: Firefox does not block popups and does
    /// not know the flag, so the Firefox launch path is untouched.
    pub(crate) fn chrome_extra_args(&self) -> Vec<String> {
        const DISABLE_POPUP_BLOCKING: &str = "--disable-popup-blocking";
        let mut args = self.extra_args.clone();
        if !args.iter().any(|arg| arg == DISABLE_POPUP_BLOCKING) {
            args.push(DISABLE_POPUP_BLOCKING.to_string());
        }
        args
    }
}

type PopupTracker = Arc<std::sync::Mutex<Vec<target::TargetInfo>>>;

/// Every page target the session has seen, newest insertion last.
///
/// The pre-action tab snapshot for popup detection used to be a fresh
/// `Target.getTargets` round trip on every `browser_act` and
/// `browser_mouse`; this set is maintained by the target events the popup
/// tracker already consumes, so the snapshot is a clone instead of a round
/// trip. It is also the fallback source for the popup diff when the popup
/// tracker missed an event.
type PageTargetTracker = Arc<std::sync::Mutex<Vec<target::TargetInfo>>>;

/// Payload for `Target.targetDestroyed` events.
#[derive(Debug, Clone, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct TargetDestroyedEvent {
    target_id: String,
}

fn record_popup_target(tracker: &PopupTracker, info: target::TargetInfo) {
    if info.kind != "page" || info.opener_id.is_none() {
        return;
    }
    if let Ok(mut list) = tracker.lock() {
        if let Some(pos) = list.iter().position(|t| t.target_id == info.target_id) {
            if let Some(existing) = list.get_mut(pos) {
                *existing = info;
            }
        } else {
            list.push(info);
        }
    }
}

/// Remember every page target an event reported, whatever its opener.
fn record_page_target(tracker: &PageTargetTracker, info: target::TargetInfo) {
    if info.kind != "page" {
        return;
    }
    if let Ok(mut list) = tracker.lock() {
        if let Some(pos) = list.iter().position(|t| t.target_id == info.target_id) {
            if let Some(existing) = list.get_mut(pos) {
                *existing = info;
            }
        } else {
            list.push(info);
        }
    }
}

/// Forget a page target that was destroyed.
fn forget_page_target(tracker: &PageTargetTracker, target_id: &str) {
    if let Ok(mut list) = tracker.lock() {
        list.retain(|t| t.target_id != target_id);
    }
}

fn take_popup_from_tracker(
    tracker: &PopupTracker,
    opener_id: &str,
    existing: &std::collections::HashSet<String>,
) -> Option<target::TargetInfo> {
    let Ok(mut list) = tracker.lock() else {
        return None;
    };
    let pos = list.iter().rposition(|t| {
        t.kind == "page"
            && t.opener_id.as_deref() == Some(opener_id)
            && !existing.contains(&t.target_id)
    })?;
    let picked = list.remove(pos);
    // Only the popup that was handed out leaves the tracker. The siblings
    // stay, because a page can open several windows at once and every one
    // of them has to be reachable.
    list.retain(|t| !existing.contains(&t.target_id));
    Some(picked)
}

/// The newest page target an event reported for `opener_id` that the
/// pre-action snapshot did not have, without consuming it.
///
/// This is the fallback for a popup the popup tracker missed: the target
/// events also feed the full page list, so the diff needs no round trip.
fn newest_known_popup(
    tracker: &PageTargetTracker,
    opener_id: &str,
    existing: &std::collections::HashSet<String>,
) -> Option<target::TargetInfo> {
    let list = tracker.lock().ok()?;
    list.iter()
        .rev()
        .find(|t| {
            t.kind == "page"
                && t.opener_id.as_deref() == Some(opener_id)
                && !existing.contains(&t.target_id)
        })
        .cloned()
}

/// Merge a tab listing into the page target tracker.
///
/// A session that attached to a browser whose tabs were created before it
/// started listening has seen no events for them; the first caller that
/// needs the tab set seeds the tracker from one listing, and the events
/// keep it current afterwards.
fn seed_page_targets(tracker: &PageTargetTracker, tabs: Vec<target::TargetInfo>) {
    if let Ok(mut list) = tracker.lock() {
        for info in tabs {
            if info.kind != "page" {
                continue;
            }
            if let Some(pos) = list.iter().position(|t| t.target_id == info.target_id) {
                if let Some(existing) = list.get_mut(pos) {
                    *existing = info;
                }
            } else {
                list.push(info);
            }
        }
    }
}

/// Install the target event trackers: the popup tracker for new pages of
/// this session, and the full page list the pre-action tab snapshots read.
fn install_target_trackers(
    client: &Arc<CdpClient>,
    stop: tokio::sync::watch::Receiver<()>,
) -> (PopupTracker, PageTargetTracker) {
    let tracker: PopupTracker = Arc::new(std::sync::Mutex::new(Vec::new()));
    let pages: PageTargetTracker = Arc::new(std::sync::Mutex::new(Vec::new()));

    let mut created_rx = client.events().subscribe("Target.targetCreated");
    let t_created = tracker.clone();
    let p_created = pages.clone();
    let mut stop_created = stop.clone();
    spawn_supervised(client, async move {
        while let Some(v) = recv_until_stop(&mut created_rx, &mut stop_created).await {
            if let Ok(ev) = serde_json::from_value::<target::TargetCreatedEvent>(v) {
                record_popup_target(&t_created, ev.target_info.clone());
                record_page_target(&p_created, ev.target_info);
            }
        }
    });

    let mut attached_rx = client.events().subscribe("Target.attachedToTarget");
    let t_attached = tracker.clone();
    let p_attached = pages.clone();
    let mut stop_attached = stop.clone();
    spawn_supervised(client, async move {
        while let Some(v) = recv_until_stop(&mut attached_rx, &mut stop_attached).await {
            if let Ok(ev) = serde_json::from_value::<target::AttachedToTargetEvent>(v) {
                record_popup_target(&t_attached, ev.target_info.clone());
                record_page_target(&p_attached, ev.target_info);
            }
        }
    });

    let mut destroyed_rx = client.events().subscribe("Target.targetDestroyed");
    let p_destroyed = pages.clone();
    let mut stop_destroyed = stop;
    spawn_supervised(client, async move {
        while let Some(v) = recv_until_stop(&mut destroyed_rx, &mut stop_destroyed).await {
            if let Ok(ev) = serde_json::from_value::<TargetDestroyedEvent>(v) {
                forget_page_target(&p_destroyed, &ev.target_id);
            }
        }
    });

    (tracker, pages)
}

fn settle_shadow_enabled() -> bool {
    std::env::var("FLASHBROWSE_SETTLE_SHADOW").is_ok_and(|value| value == "1")
}

async fn apply_stealth_profile(
    client: &Arc<CdpClient>,
    session_id: &str,
    profile: StealthProfile,
) -> Result<(), CoreError> {
    let version = browser::get_version(client).await?;
    let params = build_ua_override(version.user_agent.as_deref().unwrap_or(""), profile);
    let _: Value = client
        .send(Some(session_id), "Emulation.setUserAgentOverride", params)
        .await?;
    Ok(())
}

fn install_dialog_handler(
    client: &Arc<CdpClient>,
    session_id: &str,
    policy: DialogPolicy,
    mut stop: tokio::sync::watch::Receiver<()>,
) -> Arc<std::sync::Mutex<DialogState>> {
    let state = Arc::new(std::sync::Mutex::new(DialogState {
        policy,
        ..DialogState::default()
    }));
    let mut events = client
        .events()
        .subscribe_envelopes("Page.javascriptDialogOpening");
    let state_for_task = Arc::downgrade(&state);
    let dialog_client = client.clone();
    let session_id = session_id.to_string();
    spawn_supervised(client, async move {
        while let Some(env) = recv_until_stop(&mut events, &mut stop).await {
            if env.session_id.as_deref() != Some(session_id.as_str()) {
                continue;
            }
            let event = env.params;
            let Some(state_arc) = state_for_task.upgrade() else {
                break;
            };
            let dialog_type = event
                .get("type")
                .and_then(Value::as_str)
                .unwrap_or("alert")
                .to_string();
            let message = event
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            let (accepted, prompt_text) = {
                let Ok(mut state) = state_arc.lock() else {
                    continue;
                };
                let (accepted, prompt_text) = match state.override_decision.take() {
                    Some(decision) => decision,
                    None => match state.policy {
                        DialogPolicy::SafeDefault => (dialog_type == "alert", None),
                        DialogPolicy::AcceptAll => (true, None),
                        DialogPolicy::DismissAll => (false, None),
                    },
                };
                (accepted, prompt_text)
            };
            let mut params = serde_json::Map::from_iter([("accept".into(), Value::Bool(accepted))]);
            if let Some(prompt_text) = prompt_text {
                params.insert("promptText".into(), Value::String(prompt_text));
            }
            let response: Result<Value, CdpError> = dialog_client
                .send(
                    Some(&session_id),
                    "Page.handleJavaScriptDialog",
                    Value::Object(params),
                )
                .await;
            match response {
                Ok(_) => {
                    if let Ok(mut state) = state_arc.lock() {
                        state.last_dialog = Some(DialogInfo {
                            dialog_type,
                            message,
                            accepted,
                        });
                    }
                }
                Err(error) => tracing::warn!(%error, "failed to resolve JavaScript dialog"),
            }
        }
    });
    state
}

/// Result of [`BrowserSession::fill_form`].
#[derive(Debug, Clone)]
#[doc(hidden)]
pub struct FillFormOutcome {
    /// Action IDs that were filled before completion or failure.
    pub completed: Vec<u32>,
    /// `(action_id, error_message)` if the batch stopped early on a field.
    pub failed: Option<(u32, String)>,
    /// Authoritative refreshed semantic tree after the batch.
    pub tree: String,
}

/// Condition for [`BrowserSession::wait_for`].
#[derive(Debug, Clone)]
#[non_exhaustive]
pub enum WaitCondition {
    /// Wait until visible text appears in the document or an open shadow root.
    Text(String),
    /// Wait until a CSS selector matches in the document or an open shadow root.
    Selector(String),
    /// Wait until `location.href` contains the given substring.
    UrlContains(String),
    /// Wait until no in-flight network requests exist for at least `quiet_ms`.
    NetworkIdle { quiet_ms: u64 },
}

/// Options for [`BrowserSession::screenshot`].
#[derive(Debug, Clone)]
pub struct ScreenshotOptions {
    pub full_page: bool,
    /// Scroll the document to surface lazy-loaded images before capture.
    pub prepare_lazy_content: bool,
    /// Readiness polling budget after resource and lazy-content preparation.
    /// Clamped to 500-60,000 ms; preparation time is additional.
    pub timeout_ms: u64,
    /// Optional element ID to clip the screenshot to its bounding box.
    pub action_id: Option<u32>,
    /// Draw a numbered tag for every action ID that intersects the capture.
    /// Only [`BrowserSession::screenshot_marked`] honors this; the plain
    /// [`BrowserSession::screenshot`] path returns unmarked pixels.
    pub marks: bool,
}

impl Default for ScreenshotOptions {
    fn default() -> Self {
        Self {
            full_page: false,
            prepare_lazy_content: true,
            timeout_ms: 8_000,
            action_id: None,
            marks: false,
        }
    }
}

/// Preparation options for [`BrowserSession::prepare_for_faithful_render`].
#[derive(Debug, Clone, Copy)]
struct FaithfulRenderOptions {
    /// Scroll the document to surface lazy-loaded images before capture.
    prepare_lazy_content: bool,
    /// Readiness polling budget after preparation; preparation time is additional.
    timeout_ms: u64,
}

/// Viewport dimensions for [`BrowserSession::emulate`].
#[derive(Debug, Clone)]
pub struct ViewportOptions {
    pub width: i32,
    pub height: i32,
    pub device_scale_factor: f64,
    pub mobile: bool,
}

/// Geolocation override for [`BrowserSession::emulate`].
#[derive(Debug, Clone)]
pub struct GeolocationOptions {
    pub latitude: f64,
    pub longitude: f64,
    pub accuracy: f64,
}

/// Device, locale, timezone, and geolocation emulation options.
#[derive(Debug, Clone, Default)]
pub struct EmulationOptions {
    pub viewport: Option<ViewportOptions>,
    pub timezone: Option<String>,
    pub locale: Option<String>,
    pub geolocation: Option<GeolocationOptions>,
}

/// Basic options for [`BrowserSession::print_to_pdf`].
#[derive(Debug, Clone)]
pub struct PdfOptions {
    pub landscape: bool,
    pub print_background: bool,
    pub scale: f64,
}

impl Default for PdfOptions {
    fn default() -> Self {
        Self {
            landscape: false,
            print_background: true,
            scale: 1.0,
        }
    }
}

/// Extended options for [`BrowserSession::print_to_pdf_with_options`].
///
/// Kept separate from [`PdfOptions`] so existing Rust callers that construct
/// that public struct continue to compile.
///
/// Paper dimensions and margins are in inches. Defaults match Chromium: US
/// Letter (8.5 x 11 in) with 1 cm (~0.39 in) margins. When
/// `prefer_css_page_size` is true and the page declares a CSS `@page` size,
/// that size takes precedence over `paper_width`/`paper_height`. Those
/// dimensions remain the fallback when no CSS page size is declared.
#[derive(Debug, Clone)]
pub struct PdfExportOptions {
    pub landscape: bool,
    pub print_background: bool,
    pub scale: f64,
    /// Fallback paper width in inches.
    pub paper_width: f64,
    /// Fallback paper height in inches.
    pub paper_height: f64,
    /// Top margin in inches.
    pub margin_top: f64,
    /// Right margin in inches.
    pub margin_right: f64,
    /// Bottom margin in inches.
    pub margin_bottom: f64,
    /// Left margin in inches.
    pub margin_left: f64,
    /// Prefer a size defined by the CSS `@page` rule when present.
    pub prefer_css_page_size: bool,
    /// Scroll the document to surface lazy-loaded images before capture.
    pub prepare_lazy_content: bool,
    /// Readiness polling budget after preparation; preparation time is additional.
    pub timeout_ms: u64,
}

impl Default for PdfExportOptions {
    fn default() -> Self {
        Self {
            landscape: false,
            print_background: true,
            scale: 1.0,
            paper_width: 8.5,
            paper_height: 11.0,
            // Chromium's default margin is 1 cm.
            margin_top: 0.393_700_787_4,
            margin_right: 0.393_700_787_4,
            margin_bottom: 0.393_700_787_4,
            margin_left: 0.393_700_787_4,
            prefer_css_page_size: false,
            prepare_lazy_content: true,
            timeout_ms: SCREENSHOT_PREPARE_MS_DEFAULT,
        }
    }
}

impl From<PdfOptions> for PdfExportOptions {
    fn from(options: PdfOptions) -> Self {
        Self {
            landscape: options.landscape,
            print_background: options.print_background,
            scale: options.scale,
            ..Self::default()
        }
    }
}

/// Default readiness polling budget after preparation (milliseconds).
pub const SCREENSHOT_PREPARE_MS_DEFAULT: u64 = 8_000;

/// Hard ceiling on readiness polling after preparation (milliseconds).
///
/// An agent could otherwise ask for a 24-hour polling wait and pin the (serial)
/// MCP server. This cap does not include resource or lazy-content preparation.
pub const SCREENSHOT_PREPARE_MS_MAX: u64 = 60_000;

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// One engine-neutral browser session (Chrome CDP or Firefox WebDriver BiDi).
///
/// Action IDs are ephemeral: every `open`/`click`/`fill`/`scroll` rebuilds
/// the tree and replaces `action_map`. Stale IDs return `ActionNotFound`.
pub struct EngineSession {
    backend: SessionBackend,
    /// Options for the next tree-returning operation.
    snapshot_options: SnapshotOptions,
    /// What the last tree-returning operation measured and left out.
    snapshot_meta: SnapshotMeta,
    /// Set when a `target` scope survived an operation that changed the page.
    ///
    /// A `target` is resolved before a side-effecting call runs, and action
    /// ids are positional: after the page changes, the same number can name a
    /// different element. Comparing the identity captured before the call
    /// against the tree the call returns turns a silent wrong-region render
    /// into a stated fact.
    target_identity: Option<TargetIdentity>,
    /// Set when a `section` handle survived an operation that changed the page.
    ///
    /// Handles are positional too: `s2` is the second structural entry of the
    /// tree it was read from, so a page that gains a landmark renames it. The
    /// identity captured before the call is what lets a post-action render say
    /// the handle now names a different region instead of rendering it as if
    /// the caller had asked for that one.
    section_identity: Option<SectionIdentity>,
}

/// What a `target` named in the tree it was resolved against.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TargetIdentity {
    pub action_id: u32,
    pub role: String,
    pub name: String,
}

/// What a `section` handle named in the tree it was resolved against.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SectionIdentity {
    pub handle: u32,
    pub role: String,
    pub name: String,
}

enum SessionBackend {
    Cdp(Box<CdpSession>),
    Bidi(Box<BidiSession>),
}

/// One headless Chromium browser + one flattened page target.
#[doc(hidden)]
pub struct CdpSession {
    chrome: Option<ChromeProcess>,
    /// The navigation and call deadlines this session carries.
    timeouts: Timeouts,
    browser_ws_url: String,
    client: Arc<CdpClient>,
    session_id: String,
    target_id: String,
    resource_policy: ResourcePolicy,
    /// Whether a `file://` URL may be opened.
    ///
    /// Local files are closed by default on every surface. The opt-in is
    /// explicit and it is the same switch everywhere: the `--allow-file`
    /// flag, or the `FLASHBROWSE_ALLOW_FILE` environment variable.
    allow_file: bool,
    /// Serializes temporary faithful-render policy changes and retains the
    /// lock until cancellation cleanup has restored the configured policy.
    faithful_render_lock: Arc<tokio::sync::Mutex<()>>,
    faithful_render_restore_needed: Arc<AtomicBool>,
    /// Engine-neutral primitives. Held behind the trait object so a BiDi
    /// driver can replace `CdpDriver` without touching the call sites.
    driver: Box<dyn BrowserDriver>,
    net: NetActivity,
    action_map: ActionMap,
    /// Session-scoped action IDs.
    ///
    /// Every document gets its own block of IDs, so an ID from an earlier
    /// document never resolves to an element of a later one.
    action_space: ActionIdSpace,
    /// The action IDs a detached read printed, in document order.
    ///
    /// Armed by [`EngineSession::restore_action_space`] from a session file
    /// and consumed by the first rebuild: when the rebuilt list differs, the
    /// page moved under the numbers and the action must not be performed.
    /// It stays disarmed afterwards, because every later tree in this process
    /// is one this process printed itself.
    expected_action_ids: Option<Vec<u32>>,
    /// The identity of the document the current tree belongs to.
    document_keyer: DocumentKeyer,
    action_sessions: HashMap<u32, FrameSession>,
    /// The sessions of every frame of the last tree, including the frames that
    /// carry no action id.
    ///
    /// A selector has to be searched in all of them: a frame inside another
    /// frame is read but carries no action id, and a selector that matches
    /// only inside such a frame must not be answered with "no element
    /// matches the selector".
    frame_sessions: Vec<String>,
    /// Role and accessible name per action ID, captured with the action map so
    /// a marked screenshot can label each mark without re-parsing the rendered
    /// tree.
    action_labels: ActionLabels,
    title: String,
    url: String,
    last_tree: String,
    /// Compressed nodes of the last tree, kept so a snapshot can be rendered
    /// again with the geometry and depth options.
    last_nodes: Vec<SemanticNode>,
    /// Timing breakdown of the most recent `open` operation.
    last_settle: Option<crate::observability::SettleBreakdown>,
    dialog_state: Arc<std::sync::Mutex<DialogState>>,
    downloads: DownloadTracker,
    download_dir: PathBuf,
    popups: PopupTracker,
    /// Every page target this session has seen, from target events.
    ///
    /// Feeds the pre-action tab snapshot for popup detection and the popup
    /// diff fallback without a `Target.getTargets` round trip.
    page_targets: PageTargetTracker,
    console: ConsoleTracker,
    network_log: NetworkLogTracker,
    routes: RouteInterceptor,
    extra_headers: HashMap<String, String>,
    /// Context reported for the current target, including Chrome's default
    /// context. This scopes tab listing and recovery.
    target_context_id: Option<String>,
    /// Isolated context created and owned by this session, if any.
    browser_context_id: Option<String>,
    /// The permissions this session granted, per origin.
    ///
    /// The browser replaces the whole set of an origin on every grant, so
    /// the set this session granted before has to be granted again with the
    /// new ones. Without it, granting one permission silently denied every
    /// other permission of that origin.
    pub(crate) granted_permissions:
        Arc<std::sync::Mutex<HashMap<String, std::collections::BTreeSet<String>>>>,
    /// The media, offline and touch overrides the session carries.
    ///
    /// They belong to the browser session, not to the page, so a tab switch
    /// applies them again on the new session.
    media_emulation: MediaEmulation,
    /// Test-only: make this session's `select_tab` state restore fail.
    ///
    /// The fault is per session on purpose. A process-wide flag would be seen
    /// by every other test that selects a tab while it is set, and the unit
    /// tests run in parallel threads in one process.
    #[cfg(test)]
    restore_fails_for_tests: bool,
    /// The task answering HTTP auth challenges for the current
    /// `open_with_http_auth` call.
    ///
    /// It holds that call's credentials and its subscription, so one call owns
    /// one answerer: the next call and the shutdown both abort it rather than
    /// letting an earlier call's credentials answer a later challenge.
    http_auth_answerer: Option<tokio::task::JoinHandle<()>>,
    /// Dropping this wakes and stops all background CDP event tasks for this session.
    _stop_tx: tokio::sync::watch::Sender<()>,
}

impl CdpSession {
    /// Wait for any cancelled capture to finish restoring this session's
    /// network policy. MCP recovery uses this before making the session
    /// available to another tool call.
    #[doc(hidden)]
    pub async fn wait_for_capture_restoration(&self) -> Result<(), CoreError> {
        let _guard = self.lock_faithful_render().await?;
        Ok(())
    }

    /// Current action map (`ID → BackendNodeId`).
    pub fn action_map(&self) -> &ActionMap {
        &self.action_map
    }

    /// Drop the action map and the rendered tree.
    ///
    /// Called when a navigation fails: the old map points at backend node
    /// ids from the *previous* page, which no longer exist. Acting on them
    /// makes CDP calls hang until they time out. Clearing them turns a
    /// stale action into an immediate, explicit "action not found".
    #[doc(hidden)]
    pub fn invalidate_tree(&mut self) {
        self.action_map.clear();
        self.action_sessions.clear();
        self.frame_sessions.clear();
        self.action_labels.clear();
        self.last_nodes.clear();
        self.last_tree.clear();
    }

    /// Last rendered tree (from the most recent rebuild).
    pub fn last_tree(&self) -> &str {
        &self.last_tree
    }

    /// Timing breakdown of the most recent `open`, when one has completed.
    pub fn last_settle(&self) -> Option<&crate::observability::SettleBreakdown> {
        self.last_settle.as_ref()
    }

    /// Document title from the last navigation.
    pub fn page_title(&self) -> &str {
        &self.title
    }

    /// Resolved URL of the loaded page.
    pub fn page_url(&self) -> &str {
        &self.url
    }

    /// Flattened CDP `sessionId`.
    pub fn session_id(&self) -> &str {
        &self.session_id
    }

    /// CDP `Target` id backing this page.
    pub fn target_id(&self) -> &str {
        &self.target_id
    }

    /// Override the default decision for the next JavaScript dialog.
    pub fn set_dialog_override(&self, accept: bool, prompt_text: Option<String>) {
        if let Ok(mut state) = self.dialog_state.lock() {
            state.override_decision = Some((accept, prompt_text));
            state.last_dialog = None;
        }
    }

    /// Clear a pending JavaScript dialog override.
    pub fn clear_dialog_override(&self) {
        if let Ok(mut state) = self.dialog_state.lock() {
            state.override_decision = None;
        }
    }

    /// Take information about the most recently handled JavaScript dialog.
    pub fn take_dialog_info(&self) -> Option<DialogInfo> {
        self.dialog_state
            .lock()
            .ok()
            .and_then(|mut state| state.last_dialog.take())
    }
}

fn adjacent_history_entry(
    history: &page::GetNavigationHistoryResponse,
    offset: isize,
) -> Option<&page::NavigationEntry> {
    if history.current_index >= history.entries.len() {
        return None;
    }
    let index = history.current_index.checked_add_signed(offset)?;
    history.entries.get(index)
}

/// Metadata emitted by [`BrowserSession::detach`] for legacy Chrome callers.
#[derive(Debug, Clone)]
pub struct DetachedSession {
    /// Browser WebSocket URL (`ws://127.0.0.1:...`).
    pub browser_ws_url: String,
    /// Live page `targetId` (or BiDi browsing context id).
    pub target_id: String,
    /// Browser OS pid.
    pub pid: u32,
    /// Profile dir (owned by the session file; removed by `close`).
    pub user_data_dir: PathBuf,
    /// Resource policy at launch time.
    pub resource_policy: ResourcePolicy,
}

/// Engine-tagged metadata emitted when detaching an [`EngineSession`].
#[derive(Debug, Clone)]
pub struct EngineDetachedSession {
    pub engine: BrowserEngine,
    pub browser_ws_url: String,
    pub target_id: String,
    pub pid: u32,
    pub user_data_dir: PathBuf,
    pub resource_policy: ResourcePolicy,
}

impl From<DetachedSession> for EngineDetachedSession {
    fn from(session: DetachedSession) -> Self {
        Self {
            engine: BrowserEngine::Chrome,
            browser_ws_url: session.browser_ws_url,
            target_id: session.target_id,
            pid: session.pid,
            user_data_dir: session.user_data_dir,
            resource_policy: session.resource_policy,
        }
    }
}

/// The concrete Chrome session retained for source compatibility.
pub type BrowserSession = CdpSession;

/// Cheap content fingerprint of a compressed tree: roles, names and the
/// action-id -> backend-id mapping. Detects semantic changes (role
/// upgrades, text changes) that a node count would miss.
fn tree_fingerprint(nodes: &[crate::tree::SemanticNode], map: &crate::tree::ActionMap) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    for n in nodes {
        n.role.hash(&mut h);
        n.name.hash(&mut h);
        n.action_id.hash(&mut h);
    }
    // Action map order-independent hash.
    let mut ids: Vec<u32> = map.keys().copied().collect();
    ids.sort_unstable();
    for id in ids {
        id.hash(&mut h);
        map.get(&id).hash(&mut h);
    }
    h.finish()
}

/// The sessions of every frame of a tree, without repeats.
fn distinct_frame_sessions(node_sessions: &HashMap<String, FrameSession>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for frame in node_sessions.values() {
        if !out.contains(&frame.session_id) {
            out.push(frame.session_id.clone());
        }
    }
    out
}

fn build_action_sessions(
    nodes: &[crate::tree::SemanticNode],
    node_sessions: &HashMap<String, FrameSession>,
) -> HashMap<u32, FrameSession> {
    let mut out = HashMap::new();
    if node_sessions.is_empty() {
        return out;
    }
    for n in nodes {
        if let Some(id) = n.action_id {
            if let Some(fs) = node_sessions.get(&n.node_id) {
                out.insert(id, fs.clone());
            }
        }
    }
    out
}

/// Shift the keys of a frame session map onto the same block.
pub(crate) fn shift_frame_sessions(
    sessions: &mut HashMap<u32, FrameSession>,
    offset: u32,
) -> Result<(), CoreError> {
    if offset == 0 {
        return Ok(());
    }
    let previous = std::mem::take(sessions);
    for (id, frame) in previous {
        let shifted = id
            .checked_add(offset)
            .ok_or(CoreError::ActionIdSpaceExhausted)?;
        sessions.insert(shifted, frame);
    }
    Ok(())
}

/// The JS that reads the identity of the current document.
///
/// `performance.timeOrigin` is the time the document was created. It
/// changes on every document load and stays the same for the life of one
/// document, so it tells two documents apart even when they are the same
/// URL.
pub(crate) const DOCUMENT_KEY_JS: &str = "performance.timeOrigin";

/// The document identity carried by an evaluated value.
fn time_origin(value: Option<&Value>) -> Option<f64> {
    match value {
        Some(Value::Number(number)) => number.as_f64(),
        _ => None,
    }
}

/// The identity of the document the page is showing, and the action ID block it owns.
///
/// The identity comes from the page, so two processes that read the same
/// document agree on it. That is what lets a detached session resolve the
/// action IDs another process printed.
///
/// A document the session has not seen before gets a fresh block of action
/// IDs, above every ID the previous documents used. The same document keeps
/// its block, so an element keeps its number for as long as its document
/// lives.
pub(crate) async fn document_block(
    space: &mut ActionIdSpace,
    keyer: &mut DocumentKeyer,
    driver: &dyn BrowserDriver,
    url: &str,
    local_ids: u32,
) -> Result<(u64, u32), CoreError> {
    let origin = driver
        .evaluate(DOCUMENT_KEY_JS)
        .await
        .ok()
        .and_then(|value| time_origin(Some(&value)));
    let document = keyer.key(origin, url);
    // The tree size is what tells a revisited document that grew past its
    // block: its fresh IDs must never overlap the block of the document
    // next to it, so it is moved to a block above everything the session
    // has used instead.
    let offset = space.offset_for(document, url, local_ids);
    Ok((document, offset))
}

/// Whether the URL names the empty document.
///
/// `about:blank` is the empty document by definition, so a tree without
/// nodes is the truth for it and not a broken extraction.
pub(crate) fn is_about_blank(url: &str) -> bool {
    url.trim().eq_ignore_ascii_case("about:blank")
}

/// Put a compressed tree onto the action ID block of its document.
///
/// The compressor numbers a tree 1..N. Those numbers are local to one tree,
/// so a number kept from an earlier document used to point at a completely
/// different element. Every document gets its own block of IDs, so the IDs
/// of two documents never overlap and an ID from an earlier document is
/// simply not in the map any more.
///
/// The count is taken before the shift, when the IDs are still the local ones
/// the compressor assigned, and it is the highest of them: the next block
/// has to start above every ID this document ever used.
pub(crate) fn shift_tree_into_block(
    space: &mut ActionIdSpace,
    offset: u32,
    nodes: &mut [SemanticNode],
    map: &mut ActionMap,
    sessions: &mut HashMap<u32, FrameSession>,
) -> Result<(), CoreError> {
    let count = crate::tree::action_ids::highest_local_id(nodes);
    shift_action_ids(nodes, map, offset).map_err(|_| CoreError::ActionIdSpaceExhausted)?;
    shift_frame_sessions(sessions, offset)?;
    space
        .commit(count)
        .map_err(|_| CoreError::ActionIdSpaceExhausted)?;
    Ok(())
}

/// Action ID to `(role, accessible name)`, rebuilt with every action map.
pub(crate) type ActionLabels = HashMap<u32, (String, String)>;

/// Capture the role and accessible name of every actionable node.
///
/// Stored alongside the action map so a marked screenshot labels each mark
/// from structured data instead of re-parsing the rendered tree.
pub(crate) fn build_action_labels(nodes: &[crate::tree::SemanticNode]) -> ActionLabels {
    let mut out = ActionLabels::new();
    for node in nodes {
        if let Some(id) = node.action_id {
            out.insert(id, (node.role.clone(), node.name.clone()));
        }
    }
    out
}

// The SHA-256 schedule uses a fixed 64-word block. Initialization writes
// at most 16 words, each expansion index is in 16..64, and both round arrays
// have exactly 64 entries.
#[expect(
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects,
    reason = "fixed SHA-256 schedule bounds"
)]
fn sha256_hex(input: &[u8]) -> String {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];
    let mut data = input.to_vec();
    let bit_len = (data.len() as u64).wrapping_mul(8);
    data.push(0x80);
    while data.len() % 64 != 56 {
        data.push(0);
    }
    data.extend_from_slice(&bit_len.to_be_bytes());
    let mut h = [
        0x6a09e667u32,
        0xbb67ae85,
        0x3c6ef372,
        0xa54ff53a,
        0x510e527f,
        0x9b05688c,
        0x1f83d9ab,
        0x5be0cd19,
    ];
    for chunk in data.chunks(64) {
        let mut w = [0u32; 64];
        let (words, _) = chunk.as_chunks::<4>();
        for (i, bytes) in words.iter().take(16).enumerate() {
            w[i] = u32::from_be_bytes(*bytes);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ (!e & g);
            let t1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }
        for (slot, value) in h.iter_mut().zip([a, b, c, d, e, f, g, hh]) {
            *slot = slot.wrapping_add(value);
        }
    }
    h.iter().map(|word| format!("{word:08x}")).collect()
}

#[cfg(test)]
#[path = "session/tests.rs"]
mod tests;

#[cfg(test)]
#[path = "session/network_fault_tests.rs"]
mod network_fault_tests;
