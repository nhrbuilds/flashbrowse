//! Firefox WebDriver BiDi session implementation backing [`BrowserSession`](crate::BrowserSession).

use std::collections::{HashMap, HashSet, VecDeque};
use std::future::Future;
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use flashbrowse_bidi::protocol::{
    browser, browsing_context, emulation, input, network, permissions, script, session, storage,
};
use flashbrowse_bidi::transport::STARTUP_TIMEOUT;
use flashbrowse_bidi::BidiEventObserver;
use flashbrowse_bidi::{BidiClient, FirefoxLaunchOptions, FirefoxProcess, LadybirdProcess};
use flashbrowse_cdp::protocol::accessibility::AXNode;
use flashbrowse_cdp::protocol::target::TargetInfo;
use serde_json::Value;

use crate::actions::ScrollDirection;
use crate::capabilities::{EngineCapabilities, Feature};
use crate::driver::{
    handle_blocked_request, BiDiDriver, BidiInterceptController, BrowserDriver,
    BIDI_CLOSED_SHADOW_PRELOAD,
};
use crate::engine::BrowserEngine;
use crate::interceptor::{blocked_patterns, blocked_patterns_for_screenshot};
use crate::markdown::{Coverage, ExtractionStats, MarkdownDocument, EXTRACT_SCRIPT};
use crate::observability_session::{ConsoleEntry, NetworkEntry, RouteRule};
use crate::resource_policy::ResourcePolicy;
use crate::session::MediaEmulation;
use crate::stealth::{stealth_script, StealthProfile, SETTLE_DIAGNOSTICS_SCRIPT};
use crate::tree::action_ids::{ActionIdSpace, DocumentKeyer};
use crate::tree::{compress, render_nested, ActionMap, SemanticNode};

use super::{
    build_action_labels, download_directory, now_ms, settle_shadow_enabled, sha256_hex,
    tree_fingerprint, ActionLabels, CoreError, DialogInfo, DialogPolicy, DialogState, DownloadInfo,
    DownloadTracker, EmulationOptions, EngineDetachedSession, EngineSessionConfig, FillFormOutcome,
    PdfExportOptions, PdfOptions, ScreenshotOptions, WaitCondition, SCREENSHOT_PREPARE_MS_MAX,
    SETTLE_DOM_STATS_JS,
};

mod actions;
mod capture;
mod dialog_shim;
mod lifecycle;
mod mouse;
mod navigation;
mod observability;
mod select;
mod storage_ops;
mod tabs;

pub(in crate::session) use actions::depth_note;

const MAX_LOG_ENTRIES: usize = 200;

struct BidiContextCleanup {
    client: Arc<BidiClient>,
    user_context: Option<String>,
}

impl BidiContextCleanup {
    fn new(client: Arc<BidiClient>, user_context: String) -> Self {
        Self {
            client,
            user_context: Some(user_context),
        }
    }

    async fn dispose(&mut self) -> Result<(), flashbrowse_bidi::BidiError> {
        let Some(uc) = self.user_context.as_deref() else {
            return Ok(());
        };
        browser::remove_user_context(&self.client, uc).await?;
        self.user_context = None;
        Ok(())
    }
}

impl Drop for BidiContextCleanup {
    fn drop(&mut self) {
        let Some(uc) = self.user_context.take() else {
            return;
        };
        let client = Arc::clone(&self.client);
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _ = flashbrowse_bidi::runtime::spawn(async move {
                let _ = browser::remove_user_context(&client, &uc).await;
            });
        }));
    }
}

struct BidiFaithfulRenderGuard {
    intercept: BidiInterceptController,
    resource_policy: ResourcePolicy,
    restore_needed: Arc<AtomicBool>,
    capture_lock: Option<tokio::sync::OwnedMutexGuard<()>>,
    armed: bool,
}

impl Drop for BidiFaithfulRenderGuard {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        let intercept = self.intercept.clone();
        let patterns = blocked_patterns(self.resource_policy);
        let restore_needed = Arc::clone(&self.restore_needed);
        let Some(capture_lock) = self.capture_lock.take() else {
            return;
        };
        let schedule = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let res = flashbrowse_bidi::runtime::spawn(async move {
                match intercept.set_blocklist(patterns).await {
                    Ok(()) => restore_needed.store(false, std::sync::atomic::Ordering::Release),
                    Err(error) => {
                        restore_needed.store(true, std::sync::atomic::Ordering::Release);
                        tracing::warn!(target: "flashbrowse_core::session", %error, "deferred BiDi resource policy restoration failed");
                    }
                }
                drop(capture_lock);
            });
            if let Err(error) = res {
                self.restore_needed
                    .store(true, std::sync::atomic::Ordering::Release);
                tracing::warn!(target: "flashbrowse_core::session", %error, "could not schedule BiDi resource policy restoration");
            }
        }));
        if let Err(payload) = schedule {
            self.restore_needed
                .store(true, std::sync::atomic::Ordering::Release);
            drop(self.capture_lock.take());
            flashbrowse_bidi::runtime::discard_panic_payload(payload);
        }
    }
}

#[derive(Debug, Clone, Default)]
pub(super) struct BidiNetActivity {
    inflight: Arc<std::sync::atomic::AtomicUsize>,
    last_activity_ms: Arc<std::sync::atomic::AtomicU64>,
    started_at_ms: Arc<std::sync::atomic::AtomicU64>,
    /// Requests the browser reported since the last `reset`.
    started_total: Arc<std::sync::atomic::AtomicUsize>,
}

const HUNG_REQUEST_MS: u64 = 1000;

impl BidiNetActivity {
    fn new() -> Self {
        Self::default()
    }

    fn touch(&self) {
        self.last_activity_ms
            .store(now_ms(), std::sync::atomic::Ordering::Relaxed);
    }

    fn reset(&self) {
        self.inflight.store(0, std::sync::atomic::Ordering::Relaxed);
        self.started_total
            .store(0, std::sync::atomic::Ordering::Relaxed);
        self.touch();
    }

    fn start(&self) {
        self.started_total
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        if self
            .inflight
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            == 0
        {
            self.started_at_ms
                .store(now_ms(), std::sync::atomic::Ordering::Relaxed);
        }
        self.touch();
    }

    fn finish(&self) {
        let _ = self.inflight.try_update(
            std::sync::atomic::Ordering::Relaxed,
            std::sync::atomic::Ordering::Relaxed,
            |v| Some(v.saturating_sub(1)),
        );
        self.touch();
    }

    /// How many requests the browser reported since the last `reset`.
    ///
    /// A navigation that never produced a load event is either one the
    /// browser never sent or one that nothing answered, and this count is
    /// what tells the two apart.
    pub(super) fn requests_since_reset(&self) -> usize {
        self.started_total
            .load(std::sync::atomic::Ordering::Relaxed)
    }

    fn idle(&self, quiet_ms: u64) -> bool {
        if now_ms().saturating_sub(
            self.last_activity_ms
                .load(std::sync::atomic::Ordering::Relaxed),
        ) < quiet_ms
        {
            return false;
        }
        let inflight = self.inflight.load(std::sync::atomic::Ordering::Relaxed);
        if inflight == 0 {
            return true;
        }
        now_ms().saturating_sub(
            self.started_at_ms
                .load(std::sync::atomic::Ordering::Relaxed),
        ) >= HUNG_REQUEST_MS
    }
}

#[derive(Debug, Clone, Default)]
pub(super) struct BidiPopupTracker {
    popups: Arc<Mutex<Vec<TargetInfo>>>,
}

impl BidiPopupTracker {
    fn record(&self, info: TargetInfo) {
        if info.opener_id.is_none() {
            return;
        }
        if let Ok(mut list) = self.popups.lock() {
            if let Some(pos) = list.iter().position(|t| t.target_id == info.target_id) {
                if let Some(existing) = list.get_mut(pos) {
                    *existing = info;
                }
            } else {
                list.push(info);
            }
        }
    }

    fn take(&self, opener_id: &str, existing: &HashSet<String>) -> Option<TargetInfo> {
        let mut list = self.popups.lock().ok()?;
        let pos = list.iter().rposition(|t| {
            t.opener_id.as_deref() == Some(opener_id) && !existing.contains(&t.target_id)
        })?;
        let picked = list.remove(pos);
        list.retain(|t| {
            t.opener_id.as_deref() != Some(opener_id) || existing.contains(&t.target_id)
        });
        Some(picked)
    }
}

fn push_bounded<T>(buf: &Mutex<VecDeque<T>>, item: T) {
    push_bounded_counting(buf, None, item);
}

/// Push an entry into a bounded log and count what the cap left out.
///
/// The log keeps the last entries, so a caller that reads a full log has
/// to be told that earlier entries were dropped. A count that is never
/// reported is a count the caller cannot know about.
fn push_bounded_counting<T>(buf: &Mutex<VecDeque<T>>, dropped: Option<&Mutex<u64>>, item: T) {
    let mut left_out = false;
    if let Ok(mut guard) = buf.lock() {
        if guard.len() >= MAX_LOG_ENTRIES {
            guard.pop_front();
            left_out = true;
        }
        guard.push_back(item);
    }
    if left_out {
        if let Some(counter) = dropped {
            if let Ok(mut count) = counter.lock() {
                *count = count.saturating_add(1);
            }
        }
    }
}

async fn bidi_recv_until_stop<T: Clone>(
    rx: &mut tokio::sync::broadcast::Receiver<T>,
    stop: &mut tokio::sync::watch::Receiver<()>,
) -> Option<T> {
    loop {
        tokio::select! {
            biased;
            _ = stop.changed() => return None,
            res = rx.recv() => match res {
                Ok(v) => return Some(v),
                Err(tokio::sync::broadcast::error::RecvError::Lagged(count)) => {
                    tracing::warn!(count, "Firefox BiDi observer lagged and lost events");
                    continue;
                }
                Err(tokio::sync::broadcast::error::RecvError::Closed) => return None,
            }
        }
    }
}

fn spawn_bidi_supervised(
    client: &Arc<BidiClient>,
    task: impl Future<Output = ()> + Send + 'static,
) {
    use futures_util::FutureExt;
    let worker_client = client.clone();
    let result = flashbrowse_bidi::runtime::spawn(async move {
        if let Err(payload) = std::panic::AssertUnwindSafe(task).catch_unwind().await {
            flashbrowse_bidi::runtime::discard_panic_payload(payload);
            tracing::error!("Firefox BiDi event task failed; disconnecting session");
            worker_client.shutdown();
        }
    });
    if let Err(error) = result {
        tracing::error!(%error, "could not start Firefox BiDi event task");
        client.shutdown();
    }
}

pub(super) struct BidiSession {
    /// The navigation and call deadlines this session carries.
    pub(super) timeouts: crate::session::Timeouts,
    pub(super) firefox: Option<FirefoxProcess>,
    /// The managed Ladybird WebDriver service, when this session started one.
    pub(super) ladybird: Option<LadybirdProcess>,
    /// The engine this session speaks for.
    ///
    /// Gates are engine-scoped: a Firefox session keeps every feature it has
    /// today, and only the Ladybird engine is gated.
    pub(super) engine: BrowserEngine,
    /// What this engine can carry.
    pub(super) capabilities: EngineCapabilities,
    /// Whether this session created the WebDriver BiDi session itself.
    ///
    /// A session it did not create is never ended: `session.end` closes a
    /// browser somebody else owns, and an adopted session outlives this
    /// process on purpose.
    pub(super) owns_session: bool,
    pub(super) ws_url: String,
    pub(super) client: Arc<BidiClient>,
    pub(super) bidi_session_id: String,
    pub(super) context_id: String,
    pub(super) target_user_context: Option<String>,
    pub(super) owned_user_context: Option<String>,
    pub(super) resource_policy: ResourcePolicy,
    /// Whether a `file://` URL may be opened.
    ///
    /// Local files are closed by default on every surface. The opt-in is
    /// explicit and it is the same switch everywhere: the `--allow-file`
    /// flag, or the `FLASHBROWSE_ALLOW_FILE` environment variable.
    pub(super) allow_file: bool,
    pub(super) intercept: BidiInterceptController,
    pub(super) faithful_render_lock: Arc<tokio::sync::Mutex<()>>,
    pub(super) faithful_render_restore_needed: Arc<AtomicBool>,
    pub(super) driver: BiDiDriver,
    pub(super) net: BidiNetActivity,
    /// Whether the next navigation must first bring this session's context to
    /// the front.
    ///
    /// Set when the startup escalation had to create the context with
    /// `background: true`, which nothing else ever activates. It is cleared by
    /// the first navigation, whatever that navigation does.
    pub(super) activate_before_first_navigation: bool,
    pub(super) action_map: ActionMap,
    /// Session-scoped action IDs.
    ///
    /// Every document gets its own block of IDs, so an ID from an earlier
    /// document never resolves to an element of a later one.
    pub(super) action_space: ActionIdSpace,
    /// The action IDs a detached read printed, in document order.
    ///
    /// Armed by [`EngineSession::restore_action_space`] from a session file
    /// and consumed by the first rebuild: when the rebuilt list differs, the
    /// page moved under the numbers and the action must not be performed.
    /// It stays disarmed afterwards, because every later tree in this process
    /// is one this process printed itself.
    pub(super) expected_action_ids: Option<Vec<u32>>,
    /// The identity of the document the current tree belongs to.
    pub(super) document_keyer: DocumentKeyer,
    /// Role and accessible name per action ID, captured with the action map.
    pub(super) action_labels: ActionLabels,
    pub(super) title: String,
    pub(super) url: String,
    pub(super) last_tree: String,
    /// Compressed nodes of the last tree, kept so a snapshot can be rendered
    /// again with the geometry and depth options.
    pub(super) last_nodes: Vec<SemanticNode>,
    /// What the in-page walk left out of the last tree because the page
    /// nests deeper than it reads: nodes it did not read, and how many of
    /// them carry visible text.
    pub(super) depth_omitted: (usize, usize),
    pub(super) last_settle: Option<crate::observability::SettleBreakdown>,
    pub(super) dialog_state: Arc<Mutex<DialogState>>,
    pub(super) downloads: DownloadTracker,
    pub(super) download_dir: PathBuf,
    pub(super) popups: BidiPopupTracker,
    pub(super) console_entries: Arc<Mutex<VecDeque<ConsoleEntry>>>,
    /// How many console entries the cap dropped.
    pub(super) console_dropped: Arc<Mutex<u64>>,
    pub(super) network_entries: Arc<Mutex<VecDeque<NetworkEntry>>>,
    pub(super) extra_headers: HashMap<String, String>,
    /// The media, offline and touch overrides the session carries.
    ///
    /// They belong to the browser session, not to the page, so a tab switch
    /// applies them again on the new session.
    pub(super) media_emulation: MediaEmulation,
    /// The permissions this session granted, per origin.
    ///
    /// WebDriver BiDi sets one permission at a time, so a grant adds to the
    /// set instead of replacing it. The record is what a reset needs: the
    /// browser has no command that clears every grant, so every permission
    /// this session granted is set back to `prompt`.
    pub(super) granted_permissions:
        Arc<std::sync::Mutex<HashMap<String, std::collections::BTreeSet<String>>>>,
    /// Inline observer that answers every blocked request. It must stay alive
    /// for the life of the session: the emitter only holds a weak reference.
    pub(super) _blocked_request_observer: Arc<BidiEventObserver>,
    pub(super) _stop_tx: tokio::sync::watch::Sender<()>,
}
