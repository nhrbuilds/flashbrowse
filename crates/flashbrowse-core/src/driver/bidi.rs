//! Firefox WebDriver BiDi implementation of [`BrowserDriver`].

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};

use async_trait::async_trait;
use flashbrowse_bidi::protocol::{browsing_context, network, script};
use flashbrowse_bidi::BidiClient;
use flashbrowse_cdp::protocol::accessibility::AXNode;
use flashbrowse_cdp::protocol::page::Viewport;
use futures_util::stream::{self, StreamExt};
use serde_json::Value;

use crate::driver::{AxTree, BrowserDriver, FrameWalk, SelectorMatches};
use crate::interceptor;
use crate::observability_session::{url_matches, RouteRule};
use crate::resource_policy::ResourcePolicy;
use crate::CoreError;

const BIDI_AX_SCRIPT: &str = include_str!("bidi_ax.js");

/// Rectangle of a frame owner, in its parent frame's coordinates.
///
/// The border and padding are added because the child document starts inside
/// them.
const FRAME_OFFSET_JS: &str = r#"function(el) {
  if (!el || !el.isConnected) return { ok: false };
  const r = el.getBoundingClientRect();
  const cs = getComputedStyle(el);
  const left = r.left + (parseFloat(cs.borderLeftWidth) || 0) + (parseFloat(cs.paddingLeft) || 0);
  const top = r.top + (parseFloat(cs.borderTopWidth) || 0) + (parseFloat(cs.paddingTop) || 0);
  return { ok: r.width > 0 && r.height > 0, left, top };
}"#;

/// The same, with the frame owner scrolled into view first.
const FRAME_OFFSET_SCROLLED_JS: &str = r#"function(el) {
  if (!el || !el.isConnected) return { ok: false };
  try { el.scrollIntoView({ block: 'nearest', inline: 'nearest', behavior: 'instant' }); } catch (_) {}
  const r = el.getBoundingClientRect();
  const cs = getComputedStyle(el);
  const left = r.left + (parseFloat(cs.borderLeftWidth) || 0) + (parseFloat(cs.paddingLeft) || 0);
  const top = r.top + (parseFloat(cs.borderTopWidth) || 0) + (parseFloat(cs.paddingTop) || 0);
  return { ok: r.width > 0 && r.height > 0, left, top };
}"#;

/// Rectangles of many elements of one document, as `[left, top, width,
/// height]` in that document's coordinates and `null` for one that is gone.
///
/// A `getBoundingClientRect` per element is one page-side call for the whole
/// list instead of one round trip for each.
const BATCH_RECTS_JS: &str = r#"function(els) {
  if (!els) return [];
  return els.map((el) => {
    if (!el || !el.isConnected) return null;
    const r = el.getBoundingClientRect();
    return [r.left, r.top, r.width, r.height];
  });
}"#;

/// The accessibility script, with an optional CSS selector.
///
/// The selector makes the walk report every element that matches it, so a
/// caller can tell an ambiguous match from a unique one without querying
/// the DOM a second time.
pub(crate) fn bidi_ax_script(selector: Option<&str>) -> String {
    let encoded = match selector {
        Some(selector) => serde_json::to_string(selector).unwrap_or_else(|_| "null".to_string()),
        None => "null".to_string(),
    };
    BIDI_AX_SCRIPT.replace("__FLASHBROWSE_SELECTOR__", &encoded)
}

/// Preload script that records closed shadow roots on their host element so
/// [`BIDI_AX_SCRIPT`] can walk them. Chromium exposes closed shadow DOM in its
/// accessibility tree, so the Firefox DOM walk has to see it too.
pub(crate) const BIDI_CLOSED_SHADOW_PRELOAD: &str = include_str!("bidi_closed_shadow.js");

/// Coordinates network blocking (`ResourcePolicy`) and custom `RouteRule` mocking
/// over one WebDriver BiDi `network.addIntercept` for a browsing context.
#[derive(Clone)]
pub struct BidiInterceptController {
    client: Arc<BidiClient>,
    context_id: String,
    state: Arc<Mutex<InterceptState>>,
    /// Blocked requests that could not be answered because the event had no request id.
    blocked_without_request_id: Arc<AtomicU64>,
}

#[derive(Default)]
struct InterceptState {
    intercept_id: Option<String>,
    blocklist: Vec<String>,
    routes: Vec<RouteRule>,
}

impl BidiInterceptController {
    pub fn new(client: Arc<BidiClient>, context_id: String) -> Self {
        Self {
            client,
            context_id,
            state: Arc::new(Mutex::new(InterceptState::default())),
            blocked_without_request_id: Arc::new(AtomicU64::new(0)),
        }
    }

    pub(crate) fn blocked_without_request_id_count(&self) -> u64 {
        self.blocked_without_request_id.load(Ordering::Relaxed)
    }

    fn record_blocked_without_request_id(&self) {
        self.blocked_without_request_id
            .fetch_add(1, Ordering::Relaxed);
    }

    #[allow(dead_code)] // driver accessor
    pub fn context_id(&self) -> &str {
        &self.context_id
    }

    #[allow(dead_code)] // driver accessor
    pub fn set_context_id(&mut self, context_id: String) {
        self.context_id = context_id;
    }

    pub async fn set_blocklist(&self, patterns: Vec<String>) -> Result<(), CoreError> {
        {
            let mut guard = self
                .state
                .lock()
                .map_err(|_| CoreError::NavigationFailed("intercept lock poisoned".into()))?;
            guard.blocklist = patterns;
        }
        let result = self.sync_intercept().await;
        if result.is_err() {
            self.clear_intercept().await;
        }
        result
    }

    /// Remove any active WebDriver BiDi intercept for this context immediately.
    pub async fn clear_intercept(&self) {
        let existing_id = self
            .state
            .lock()
            .ok()
            .and_then(|mut guard| guard.intercept_id.take());
        if let Some(id) = existing_id {
            let _ = network::remove_intercept(&self.client, &id).await;
        }
    }

    pub async fn add_route(&self, rule: RouteRule) -> Result<(), CoreError> {
        if !(100..=599).contains(&rule.status) {
            return Err(CoreError::NavigationFailed(format!(
                "invalid route status {} (expected 100..=599)",
                rule.status
            )));
        }
        let ct = rule.content_type.trim();
        if ct.is_empty() || !ct.is_ascii() || ct.bytes().any(|b| b.is_ascii_control()) {
            return Err(CoreError::NavigationFailed(
                "route content_type must be non-empty ASCII without control characters".into(),
            ));
        }
        {
            let mut guard = self
                .state
                .lock()
                .map_err(|_| CoreError::NavigationFailed("intercept lock poisoned".into()))?;
            guard.routes.push(rule);
        }
        self.sync_intercept().await
    }

    pub fn list_routes(&self) -> Vec<RouteRule> {
        self.state
            .lock()
            .map(|guard| guard.routes.clone())
            .unwrap_or_default()
    }

    pub async fn clear_routes(&self) -> Result<(), CoreError> {
        {
            let mut guard = self
                .state
                .lock()
                .map_err(|_| CoreError::NavigationFailed("intercept lock poisoned".into()))?;
            guard.routes.clear();
        }
        self.sync_intercept().await
    }

    /// Snapshot current `(routes, blocklist)` for fast event-loop matching.
    pub fn snapshot_rules(&self) -> (Vec<RouteRule>, Vec<String>) {
        self.state
            .lock()
            .map(|guard| (guard.routes.clone(), guard.blocklist.clone()))
            .unwrap_or_default()
    }

    async fn sync_intercept(&self) -> Result<(), CoreError> {
        let (needs_intercept, existing_id) = {
            let guard = self
                .state
                .lock()
                .map_err(|_| CoreError::NavigationFailed("intercept lock poisoned".into()))?;
            let needs = !guard.blocklist.is_empty() || !guard.routes.is_empty();
            (needs, guard.intercept_id.clone())
        };
        if needs_intercept && existing_id.is_none() {
            let id = network::add_intercept(
                &self.client,
                &["beforeRequestSent"],
                Some(&[self.context_id.as_str()]),
            )
            .await?;
            let stored = self
                .state
                .lock()
                .map(|mut guard| guard.intercept_id = Some(id.clone()))
                .is_ok();
            if !stored {
                let _ = network::remove_intercept(&self.client, &id).await;
                return Err(CoreError::NavigationFailed(
                    "intercept lock poisoned".into(),
                ));
            }
        } else if !needs_intercept {
            if let Some(id) = existing_id {
                if let Ok(mut guard) = self.state.lock() {
                    guard.intercept_id = None;
                }
                let _ = network::remove_intercept(&self.client, &id).await;
            }
        }
        Ok(())
    }
}

/// Evaluate whether an intercepted BiDi request should be aborted, mocked, or continued.
pub(crate) async fn handle_blocked_request(
    controller: &BidiInterceptController,
    client: &BidiClient,
    params: &Value,
) {
    if params.get("isBlocked").and_then(Value::as_bool) != Some(true) {
        return;
    }
    let Some(req_id) = params
        .get("request")
        .and_then(|r| r.get("request"))
        .and_then(Value::as_str)
    else {
        // Nothing can be answered without the request id, and the request
        // then waits forever. It has never been observed, so make it loud.
        controller.record_blocked_without_request_id();
        tracing::error!(
            count = controller.blocked_without_request_id_count(),
            "blocked Firefox request without a request id cannot be answered"
        );
        return;
    };
    let url = params
        .get("request")
        .and_then(|r| r.get("url"))
        .and_then(Value::as_str)
        .unwrap_or("");
    let is_document_navigation = params.get("navigation").and_then(Value::as_str).is_some();
    let is_css = url.split('?').next().is_some_and(|p| p.ends_with(".css"));

    let (routes, blocklist) = controller.snapshot_rules();
    if let Some(rule) = routes.iter().find(|r| url_matches(&r.url_pattern, url)) {
        if rule.abort {
            if network::fail_request(client, req_id).await.is_err() {
                let _ = network::continue_request(client, req_id).await;
            }
        } else if network::provide_response(
            client,
            req_id,
            rule.status,
            reason_phrase(rule.status),
            &rule.content_type,
            &rule.body,
        )
        .await
        .is_err()
        {
            let _ = network::continue_request(client, req_id).await;
        }
        return;
    }

    if !is_document_navigation
        && !is_css
        && blocklist.iter().any(|pattern| url_matches(pattern, url))
    {
        if network::fail_request(client, req_id).await.is_err() {
            let _ = network::continue_request(client, req_id).await;
        }
        return;
    }

    let _ = network::continue_request(client, req_id).await;
}

fn frame_has_content(nodes: &[AXNode]) -> bool {
    nodes.iter().any(|node| {
        if node.ignored {
            return false;
        }
        let role = node
            .role
            .as_ref()
            .map(|role| role.as_text().to_string())
            .unwrap_or_default();
        if role.eq_ignore_ascii_case("rootwebarea") {
            return false;
        }
        node.name
            .as_ref()
            .map(|name| !name.as_text().trim().is_empty())
            .unwrap_or(false)
    })
}

fn reason_phrase(status: u16) -> &'static str {
    match status {
        200 => "OK",
        201 => "Created",
        204 => "No Content",
        301 => "Moved Permanently",
        302 => "Found",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        500 => "Internal Server Error",
        _ => "OK",
    }
}

/// How long a Firefox child browsing context may show an empty tree while loading.
const PENDING_CONTEXT_WAIT_MS: u64 = 2_000;

/// Firefox WebDriver BiDi implementation of [`BrowserDriver`].
#[derive(Clone)]
pub struct BiDiDriver {
    client: Arc<BidiClient>,
    context_id: Arc<RwLock<String>>,
    snapshot: Arc<RwLock<DriverSnapshot>>,
    pending_contexts: Arc<std::sync::Mutex<HashMap<String, std::time::Instant>>>,
    intercept: BidiInterceptController,
    /// The selector the next accessibility walk reports its matches for.
    pending_selector: Arc<RwLock<Option<String>>>,
    /// What the last accessibility walk found for that selector.
    last_selector_matches: Arc<RwLock<SelectorMatches>>,
}

#[derive(Clone, Debug)]
pub struct BidiActionTarget {
    pub context_id: String,
    pub shared_id: String,
}

#[derive(Clone)]
struct FrameOwner {
    parent_context: String,
    shared_id: String,
}

#[derive(Default)]
struct DriverSnapshot {
    next_backend_id: i64,
    shared_backend_ids: HashMap<String, i64>,
    targets: HashMap<i64, BidiActionTarget>,
    frame_owners: HashMap<String, FrameOwner>,
    /// Nodes the last accessibility walk did not read because the in-page
    /// walk hit its depth limit.
    omitted_nodes: usize,
    /// Nodes whose derived name the last walk could not read completely.
    omitted_text_nodes: usize,
    /// What the last frame walk left out of the tree.
    frames: FrameWalk,
}

#[derive(serde::Deserialize)]
struct AxScriptResult {
    nodes: Vec<AXNode>,
    #[serde(default)]
    targets: Vec<AxScriptTarget>,
    #[serde(default, rename = "selectorMatchCount")]
    selector_match_count: usize,
    #[serde(default, rename = "selectorMatchedBackendIds")]
    selector_matched_backend_ids: Vec<i64>,
    /// Nodes the in-page walk did not read because it hit its depth limit.
    #[serde(default, rename = "omittedNodes")]
    omitted_nodes: usize,
    /// Nodes whose derived name could not be read completely because the
    /// name-text walk hit its depth limit.
    #[serde(default, rename = "omittedTextNodes")]
    omitted_text_nodes: usize,
}

#[derive(serde::Deserialize)]
struct AxScriptTarget {
    #[serde(rename = "backendId")]
    backend_id: i64,
    el: Value,
}

#[derive(serde::Deserialize)]
struct ViewportSize {
    width: f64,
    height: f64,
}

#[derive(serde::Deserialize)]
struct RectResult {
    ok: bool,
    #[serde(default)]
    x: f64,
    #[serde(default)]
    y: f64,
    #[serde(default)]
    left: f64,
    #[serde(default)]
    top: f64,
    #[serde(default)]
    width: f64,
    #[serde(default)]
    height: f64,
}

impl BiDiDriver {
    pub(crate) fn last_frame_walk(&self) -> FrameWalk {
        self.snapshot
            .read()
            .map(|guard| guard.frames)
            .unwrap_or_default()
    }
    pub fn new(
        client: Arc<BidiClient>,
        context_id: String,
        intercept: BidiInterceptController,
    ) -> Self {
        Self {
            client,
            context_id: Arc::new(RwLock::new(context_id)),
            snapshot: Arc::new(RwLock::new(DriverSnapshot::default())),
            pending_contexts: Arc::new(std::sync::Mutex::new(HashMap::new())),
            intercept,
            pending_selector: Arc::new(RwLock::new(None)),
            last_selector_matches: Arc::new(RwLock::new(SelectorMatches::default())),
        }
    }

    fn note_pending_context(&self, context_id: &str) -> bool {
        let Ok(mut since) = self.pending_contexts.lock() else {
            return false;
        };
        let first = since
            .entry(context_id.to_string())
            .or_insert_with(std::time::Instant::now);
        first.elapsed() < std::time::Duration::from_millis(PENDING_CONTEXT_WAIT_MS)
    }

    fn clear_pending_context(&self, context_id: &str) {
        if let Ok(mut since) = self.pending_contexts.lock() {
            since.remove(context_id);
        }
    }

    /// Ask the next accessibility walk to report the elements a selector
    /// matches.
    pub async fn set_pending_selector(&self, selector: Option<String>) {
        if let Ok(mut pending) = self.pending_selector.write() {
            *pending = selector;
        }
    }

    /// What the last accessibility walk left out because it hit the depth
    /// limit of the in-page walk: the nodes it did not read and the nodes
    /// whose derived name it could not read completely.
    ///
    /// A tree that is missing content says so, so the caller can state how
    /// much was left out instead of presenting a partial tree as complete.
    pub fn last_omitted_nodes(&self) -> (usize, usize) {
        self.snapshot
            .read()
            .map(|state| (state.omitted_nodes, state.omitted_text_nodes))
            .unwrap_or((0, 0))
    }

    /// What the last accessibility walk found for the pending selector.
    pub async fn take_selector_matches(&self) -> SelectorMatches {
        self.last_selector_matches
            .read()
            .map(|matches| matches.clone())
            .unwrap_or_default()
    }

    fn current_context(&self) -> Result<String, CoreError> {
        self.context_id
            .read()
            .map(|c| c.clone())
            .map_err(|_| CoreError::NavigationFailed("context id lock poisoned".into()))
    }

    fn frame_owner(&self, context_id: &str) -> Result<Option<FrameOwner>, CoreError> {
        self.snapshot
            .read()
            .map(|state| state.frame_owners.get(context_id).cloned())
            .map_err(|_| CoreError::NavigationFailed("BiDi snapshot lock poisoned".into()))
    }

    pub fn action_target(&self, backend_id: i64) -> Result<BidiActionTarget, CoreError> {
        self.snapshot
            .read()
            .map_err(|_| CoreError::NavigationFailed("BiDi snapshot lock poisoned".into()))?
            .targets
            .get(&backend_id)
            .cloned()
            .ok_or(CoreError::NoBackendId(0))
    }

    pub async fn call_backend_function(
        &self,
        backend_id: i64,
        function_declaration: &str,
        arguments: Vec<Value>,
    ) -> Result<script::ScriptEvalResult, CoreError> {
        let target = self.action_target(backend_id)?;
        let capacity = arguments.len().checked_add(1).ok_or_else(|| {
            CoreError::NavigationFailed("too many BiDi function arguments".into())
        })?;
        let mut bidi_arguments = Vec::with_capacity(capacity);
        bidi_arguments.push(serde_json::json!({ "sharedId": target.shared_id }));
        bidi_arguments.extend(arguments);
        Ok(script::call_function(
            &self.client,
            &target.context_id,
            function_declaration,
            bidi_arguments,
            false,
        )
        .await?)
    }

    /// Top-level viewport rectangle `(center_x, center_y, left, top, width, height)`.
    ///
    /// Scrolls the element into view first, which is what an action wants.
    /// Geometry that must describe the page as it is right now (set-of-marks
    /// boxes) uses [`Self::resolve_backend_rect_without_scrolling`] instead.
    pub async fn resolve_backend_rect(
        &self,
        backend_id: i64,
    ) -> Result<(f64, f64, f64, f64, f64, f64), CoreError> {
        self.resolve_backend_rect_inner(backend_id, true).await
    }

    /// Same geometry as [`Self::resolve_backend_rect`] without scrolling
    /// anything into view.
    #[allow(dead_code)] // geometry without scrolling the element into view
    pub async fn resolve_backend_rect_without_scrolling(
        &self,
        backend_id: i64,
    ) -> Result<(f64, f64, f64, f64, f64, f64), CoreError> {
        self.resolve_backend_rect_inner(backend_id, false).await
    }

    async fn resolve_backend_rect_inner(
        &self,
        backend_id: i64,
        scroll: bool,
    ) -> Result<(f64, f64, f64, f64, f64, f64), CoreError> {
        let target = self.action_target(backend_id)?;
        let local = self.local_rect(backend_id, scroll).await?;
        let (mut x, mut y, mut left, mut top) = (local.x, local.y, local.left, local.top);
        let (width, height) = (local.width, local.height);

        let mut current_context = target.context_id;
        while let Some(owner) = self.frame_owner(&current_context)? {
            let frame_rect = script::call_function(
                &self.client,
                &owner.parent_context,
                if scroll {
                    FRAME_OFFSET_SCROLLED_JS
                } else {
                    FRAME_OFFSET_JS
                },
                vec![serde_json::json!({ "sharedId": owner.shared_id })],
                false,
            )
            .await?;
            let offset: RectResult = serde_json::from_value(frame_rect.value)?;
            if !offset.ok {
                return Err(CoreError::NoBoxModel(0));
            }
            x += offset.left;
            y += offset.top;
            left += offset.left;
            top += offset.top;
            current_context = owner.parent_context;
        }
        Ok((x, y, left, top, width, height))
    }

    pub async fn resolve_backend_local_rect(
        &self,
        backend_id: i64,
    ) -> Result<(f64, f64, f64, f64, f64, f64), CoreError> {
        let rect = self.local_rect(backend_id, true).await?;
        Ok((rect.x, rect.y, rect.left, rect.top, rect.width, rect.height))
    }

    /// Element rectangle in its own frame, optionally scrolled into view.
    async fn local_rect(&self, backend_id: i64, scroll: bool) -> Result<RectResult, CoreError> {
        let target = self.action_target(backend_id)?;
        let rect = script::call_function(
            &self.client,
            &target.context_id,
            if scroll {
                r#"function(el) {
                  if (!el || !el.isConnected) return { ok: false };
                  try { el.scrollIntoView({ block: 'center', inline: 'center', behavior: 'instant' }); } catch (_) {}
                  const r = el.getBoundingClientRect();
                  return { ok: r.width > 0 && r.height > 0, x: r.left + r.width / 2, y: r.top + r.height / 2, left: r.left, top: r.top, width: r.width, height: r.height };
                }"#
            } else {
                r#"function(el) {
                  if (!el || !el.isConnected) return { ok: false };
                  const r = el.getBoundingClientRect();
                  return { ok: r.width > 0 && r.height > 0, x: r.left + r.width / 2, y: r.top + r.height / 2, left: r.left, top: r.top, width: r.width, height: r.height };
                }"#
            },
            vec![serde_json::json!({ "sharedId": target.shared_id })],
            false,
        )
        .await?;
        let rect: RectResult = serde_json::from_value(rect.value)?;
        if !rect.ok {
            return Err(CoreError::NoBoxModel(0));
        }
        Ok(rect)
    }

    pub async fn viewport_size(&self) -> Result<(f64, f64), CoreError> {
        let ctx = self.current_context()?;
        self.viewport_size_for_context(&ctx).await
    }

    pub async fn viewport_size_for_context(
        &self,
        context_id: &str,
    ) -> Result<(f64, f64), CoreError> {
        let value = script::evaluate(
            &self.client,
            context_id,
            "({ width: window.innerWidth, height: window.innerHeight })",
            false,
        )
        .await?
        .value;
        let size: ViewportSize = serde_json::from_value(value)?;
        Ok((size.width, size.height))
    }

    /// The offset every element of a context inherits from the frames it
    /// lives in: the border box of each frame owner, added up to the top.
    ///
    /// One element of the context pays for the walk, and every element of
    /// the same context reuses the answer: an element's position inside its
    /// own frame does not change the frames around it.
    async fn frame_chain_offset(&self, context_id: &str) -> Result<(f64, f64), CoreError> {
        let (mut left, mut top) = (0.0, 0.0);
        let mut current_context = context_id.to_string();
        while let Some(owner) = self.frame_owner(&current_context)? {
            let frame_rect = script::call_function(
                &self.client,
                &owner.parent_context,
                FRAME_OFFSET_JS,
                vec![serde_json::json!({ "sharedId": owner.shared_id })],
                false,
            )
            .await?;
            let offset: RectResult = serde_json::from_value(frame_rect.value)?;
            if !offset.ok {
                return Err(CoreError::NoBoxModel(0));
            }
            left += offset.left;
            top += offset.top;
            current_context = owner.parent_context;
        }
        Ok((left, top))
    }

    /// Measure many elements at once, with one round trip per browsing
    /// context instead of one per element.
    ///
    /// The rectangles describe the page as it is right now: nothing is
    /// scrolled into view. A backend id whose element is gone, hidden or has
    /// a zero-sized box is absent from the result, the same way
    /// [`Self::resolve_backend_rect_without_scrolling`] reports it.
    pub async fn resolve_backend_rects_batch(
        &self,
        backend_ids: &[i64],
    ) -> HashMap<i64, (f64, f64, f64, f64)> {
        let mut out = HashMap::new();
        if backend_ids.is_empty() {
            return out;
        }
        let mut by_context: HashMap<String, Vec<(i64, String)>> = HashMap::new();
        for &backend_id in backend_ids {
            let Ok(target) = self.action_target(backend_id) else {
                continue;
            };
            by_context
                .entry(target.context_id)
                .or_default()
                .push((backend_id, target.shared_id));
        }
        for (context_id, entries) in by_context {
            let elements: Vec<Value> = entries
                .iter()
                .map(|(_, shared_id)| serde_json::json!({ "sharedId": shared_id }))
                .collect();
            let argument = serde_json::json!({ "type": "array", "value": elements });
            let Ok(result) = script::call_function(
                &self.client,
                &context_id,
                BATCH_RECTS_JS,
                vec![argument],
                false,
            )
            .await
            else {
                continue;
            };
            let Ok(rows) = serde_json::from_value::<Vec<Option<[f64; 4]>>>(result.value) else {
                continue;
            };
            // A frame chain that cannot be measured leaves every element of
            // the context without a trustworthy position, so none is
            // reported: a box in the wrong coordinate space is worse than a
            // missing one.
            let Ok((offset_left, offset_top)) = self.frame_chain_offset(&context_id).await else {
                continue;
            };
            for ((backend_id, _), row) in entries.iter().zip(rows) {
                let Some(rect) = row else {
                    continue;
                };
                out.insert(
                    *backend_id,
                    (
                        rect[0] + offset_left,
                        rect[1] + offset_top,
                        rect[2],
                        rect[3],
                    ),
                );
            }
        }
        out
    }
}

#[async_trait]
impl BrowserDriver for BiDiDriver {
    async fn set_resource_policy(&self, policy: ResourcePolicy) -> Result<(), CoreError> {
        self.intercept
            .set_blocklist(interceptor::blocked_patterns(policy))
            .await
    }

    async fn set_blocklist(&self, patterns: Vec<String>) -> Result<(), CoreError> {
        self.intercept.set_blocklist(patterns).await
    }

    async fn evaluate(&self, expression: &str) -> Result<Value, CoreError> {
        let ctx = self.current_context()?;
        let res = script::evaluate(&self.client, &ctx, expression, false).await?;
        Ok(res.value)
    }

    async fn evaluate_awaiting_promise(&self, expression: &str) -> Result<Value, CoreError> {
        let ctx = self.current_context()?;
        let res = script::evaluate(&self.client, &ctx, expression, true).await?;
        Ok(res.value)
    }

    async fn last_omitted_nodes(&self) -> (usize, usize) {
        BiDiDriver::last_omitted_nodes(self)
    }

    async fn get_full_ax_tree(&self) -> Result<Vec<AXNode>, CoreError> {
        let ctx = self.current_context()?;
        let pending_selector = self
            .pending_selector
            .read()
            .map(|selector| selector.clone())
            .unwrap_or_default();
        let ax_script = bidi_ax_script(pending_selector.as_deref());
        let tree = browsing_context::get_tree(&self.client, Some(&ctx), None).await?;
        let Some(root) = tree.into_iter().next() else {
            return Err(CoreError::NavigationFailed(
                "Firefox browsing context is missing".into(),
            ));
        };

        fn flatten_contexts(
            context: &browsing_context::ContextInfo,
            parent: Option<&str>,
            out: &mut Vec<(String, Option<String>)>,
        ) {
            out.push((context.context.clone(), parent.map(str::to_string)));
            for child in &context.children {
                flatten_contexts(child, Some(&context.context), out);
            }
        }

        struct ContextSnapshot {
            context_id: String,
            parent_context: Option<String>,
            nodes: Vec<AXNode>,
            target_ids: HashMap<i64, (i64, String)>,
            selector_match_count: usize,
            selector_matched_backend_ids: Vec<i64>,
            omitted_nodes: usize,
            omitted_text_nodes: usize,
        }

        let mut contexts = Vec::new();
        flatten_contexts(&root, None, &mut contexts);
        let context_count = contexts.len();

        // Fetch every context concurrently, then restore the depth-first order.
        // The assembly below depends on that order (a parent has to be reachable
        // before its children, and backend ids are handed out in iteration
        // order), so the index travels with each fetch instead of relying on
        // completion order. There is deliberately no cap on the number of
        // contexts: skipping a frame would drop visible text.
        const MAX_CONTEXT_CONCURRENCY: usize = 4;

        struct FetchedContext {
            snapshot: ContextSnapshot,
            owner: Option<FrameOwner>,
        }

        let client: &BidiClient = &self.client;
        let mut fetched: Vec<(usize, Result<FetchedContext, CoreError>)> =
            stream::iter(contexts.into_iter().enumerate())
                .map(|(index, (context_id, parent_context))| {
                    let ax_script = ax_script.clone();
                    async move {
                        let outcome: Result<FetchedContext, CoreError> = async {
                            let owner_lookup = async {
                                let Some(parent) = parent_context.as_deref() else {
                                    return Ok::<Option<FrameOwner>, CoreError>(None);
                                };
                                let owner = browsing_context::locate_frame_owner(
                                    client,
                                    parent,
                                    &context_id,
                                )
                                .await
                                .map_err(CoreError::from)?;
                                let Some(shared_id) = owner else {
                                    return Err(CoreError::NavigationFailed(format!(
                                    "Firefox could not locate frame owner for context {context_id}"
                                )));
                                };
                                Ok(Some(FrameOwner {
                                    parent_context: parent.to_string(),
                                    shared_id,
                                }))
                            };
                            let (result, owner) = tokio::join!(
                                script::evaluate(client, &context_id, &ax_script, false),
                                owner_lookup
                            );
                            let result = result.map_err(CoreError::from)?;
                            let mut snapshot: AxScriptResult =
                                serde_json::from_value(result.value)?;
                            let mut target_ids = HashMap::new();
                            for target in snapshot.targets.drain(..) {
                                let Some(shared_id) =
                                    target.el.get("sharedId").and_then(Value::as_str)
                                else {
                                    continue;
                                };
                                target_ids.insert(target.backend_id, (0, shared_id.to_string()));
                            }
                            Ok(FetchedContext {
                                snapshot: ContextSnapshot {
                                    context_id,
                                    parent_context,
                                    nodes: std::mem::take(&mut snapshot.nodes),
                                    target_ids,
                                    selector_match_count: snapshot.selector_match_count,
                                    selector_matched_backend_ids: std::mem::take(
                                        &mut snapshot.selector_matched_backend_ids,
                                    ),
                                    omitted_nodes: snapshot.omitted_nodes,
                                    omitted_text_nodes: snapshot.omitted_text_nodes,
                                },
                                owner: owner?,
                            })
                        }
                        .await;
                        (index, outcome)
                    }
                })
                .buffer_unordered(MAX_CONTEXT_CONCURRENCY)
                .collect()
                .await;

        // Deterministic failure: report the first context that failed in
        // depth-first order, not whichever finished first.
        fetched.sort_by_key(|(index, _)| *index);

        let mut snapshots = Vec::with_capacity(fetched.len());
        let mut frame_owners = HashMap::new();
        for (_, outcome) in fetched {
            let fetched = outcome?;
            if let Some(owner) = fetched.owner {
                frame_owners.insert(fetched.snapshot.context_id.clone(), owner);
            }
            snapshots.push(fetched.snapshot);
        }

        let Some(root_context_id) = snapshots
            .first()
            .map(|snapshot| snapshot.context_id.clone())
        else {
            return Err(CoreError::NavigationFailed(
                "Firefox browsing context tree is empty".into(),
            ));
        };
        let mut reachable_contexts = std::collections::HashSet::new();
        reachable_contexts.insert(root_context_id);
        let mut visible_snapshots: Vec<ContextSnapshot> = Vec::with_capacity(snapshots.len());
        let mut visible_frame_owners = HashMap::new();
        let mut frames = FrameWalk::default();
        for snapshot in snapshots {
            let Some(parent_context) = snapshot.parent_context.as_deref() else {
                reachable_contexts.insert(snapshot.context_id.clone());
                visible_snapshots.push(snapshot);
                continue;
            };
            if !reachable_contexts.contains(parent_context) {
                frames.skipped = frames.skipped.saturating_add(1);
                continue;
            }
            let Some(owner) = frame_owners.get(&snapshot.context_id).cloned() else {
                return Err(CoreError::NavigationFailed(format!(
                    "Firefox frame owner is missing for context {}",
                    snapshot.context_id
                )));
            };
            let parent = visible_snapshots
                .iter()
                .find(|parent| parent.context_id == parent_context)
                .ok_or_else(|| {
                    CoreError::NavigationFailed(format!(
                        "Firefox parent context is missing for frame {}",
                        snapshot.context_id
                    ))
                })?;
            let owner_backend = parent
                .target_ids
                .iter()
                .find_map(|(local_id, (_, shared_id))| {
                    (shared_id == &owner.shared_id).then_some(*local_id)
                });
            let owner_is_accessible = owner_backend.is_some_and(|backend_id| {
                parent.nodes.iter().any(|node| {
                    node.backend_node_id == Some(backend_id)
                        && node
                            .role
                            .as_ref()
                            .is_some_and(|role| role.as_text() == "Iframe")
                })
            });
            if !owner_is_accessible {
                let visibility = script::call_function(
                    &self.client,
                    &owner.parent_context,
                    r#"function(el) {
                      if (!el || !el.isConnected) return false;
                      for (let node = el; node && node.nodeType === 1; node = node.parentElement) {
                        const style = node.ownerDocument.defaultView.getComputedStyle(node);
                        if (node.hidden || node.getAttribute('aria-hidden') === 'true' ||
                            style.display === 'none' || style.visibility === 'hidden' ||
                            style.visibility === 'collapse') return false;
                      }
                      const rect = el.getBoundingClientRect();
                      return rect.width > 0 && rect.height > 0;
                    }"#,
                    vec![serde_json::json!({ "sharedId": owner.shared_id })],
                    false,
                )
                .await?;
                if visibility.value.as_bool() == Some(true) {
                    return Err(CoreError::NavigationFailed(format!(
                        "visible Firefox frame owner is missing from the accessibility snapshot for context {}",
                        snapshot.context_id
                    )));
                }
                frames.skipped = frames.skipped.saturating_add(1);
                continue;
            }
            reachable_contexts.insert(snapshot.context_id.clone());
            visible_frame_owners.insert(snapshot.context_id.clone(), owner);
            visible_snapshots.push(snapshot);
        }

        let mut state = self
            .snapshot
            .write()
            .map_err(|_| CoreError::NavigationFailed("BiDi snapshot lock poisoned".into()))?;
        let mut next_backend_id = state.next_backend_id.max(1);
        let previous_backend_ids = state.shared_backend_ids.clone();
        drop(state);
        let mut action_targets = HashMap::new();
        let mut shared_backend_ids = HashMap::new();

        for snapshot in &mut visible_snapshots {
            for (global_id, shared_id) in snapshot.target_ids.values_mut() {
                let assigned = match previous_backend_ids.get(shared_id) {
                    Some(id) => *id,
                    None => {
                        let id = next_backend_id;
                        next_backend_id = next_backend_id.checked_add(1).ok_or_else(|| {
                            CoreError::NavigationFailed("BiDi action ID space exhausted".into())
                        })?;
                        id
                    }
                };
                *global_id = assigned;
                shared_backend_ids.insert(shared_id.clone(), assigned);
                action_targets.insert(
                    assigned,
                    BidiActionTarget {
                        context_id: snapshot.context_id.clone(),
                        shared_id: shared_id.clone(),
                    },
                );
            }
            for node in &mut snapshot.nodes {
                let old_id = node.node_id.clone();
                node.node_id = format!("{}:{old_id}", snapshot.context_id);
                for child_id in &mut node.child_ids {
                    *child_id = format!("{}:{child_id}", snapshot.context_id);
                }
                if let Some(local_id) = node.backend_node_id {
                    node.backend_node_id = snapshot
                        .target_ids
                        .get(&local_id)
                        .map(|(global_id, _)| *global_id);
                }
            }
        }

        let mut nodes = Vec::new();
        let mut node_index_by_backend = HashMap::new();
        let mut root_children_by_context = HashMap::new();
        for snapshot in &visible_snapshots {
            let is_top_context = snapshot.parent_context.is_none();
            for node in &snapshot.nodes {
                if !is_top_context
                    && node
                        .role
                        .as_ref()
                        .is_some_and(|role| role.as_text() == "RootWebArea")
                {
                    root_children_by_context
                        .insert(snapshot.context_id.clone(), node.child_ids.clone());
                    continue;
                }
                if let Some(backend_id) = node.backend_node_id {
                    node_index_by_backend.insert(backend_id, nodes.len());
                }
                nodes.push(node.clone());
            }
        }

        for snapshot in &visible_snapshots {
            let Some(parent_context) = snapshot.parent_context.as_deref() else {
                continue;
            };
            let Some(owner) = visible_frame_owners.get(&snapshot.context_id) else {
                continue;
            };
            let frame_backend = visible_snapshots
                .iter()
                .find(|parent| parent.context_id == parent_context)
                .and_then(|parent| {
                    parent
                        .target_ids
                        .iter()
                        .find_map(|(_, (global_id, shared_id))| {
                            (shared_id == &owner.shared_id).then_some(*global_id)
                        })
                });
            let Some(frame_backend) = frame_backend else {
                return Err(CoreError::NavigationFailed(format!(
                    "visible Firefox frame owner disappeared for context {}",
                    snapshot.context_id
                )));
            };
            let Some(frame_index) = node_index_by_backend.get(&frame_backend).copied() else {
                return Err(CoreError::NavigationFailed(format!(
                    "visible Firefox frame node is missing for context {}",
                    snapshot.context_id
                )));
            };
            let Some(child_ids) = root_children_by_context.get(&snapshot.context_id) else {
                return Err(CoreError::NavigationFailed(format!(
                    "Firefox frame document root is missing for context {}",
                    snapshot.context_id
                )));
            };
            let Some(frame_node) = nodes.get_mut(frame_index) else {
                return Err(CoreError::NavigationFailed(
                    "Firefox frame node index is invalid".into(),
                ));
            };
            frame_node.child_ids.extend(child_ids.iter().cloned());
        }

        // The selector matches of every context the tree carries: a selector
        // is a query over the page, and an element inside a frame is part of
        // the page. Reading only the top context made `target(selector)`
        // answer "no element matches" for an element an iframe showed, and
        // hid a cross-frame ambiguity that Chrome reports.
        let mut selector_matches = SelectorMatches::default();
        if pending_selector.is_some() {
            for snapshot in &visible_snapshots {
                selector_matches.count = selector_matches
                    .count
                    .saturating_add(snapshot.selector_match_count);
                for local in &snapshot.selector_matched_backend_ids {
                    if let Some((global_id, _)) = snapshot.target_ids.get(local) {
                        selector_matches.backend_ids.push(*global_id);
                    }
                }
            }
        }
        if let Ok(mut last) = self.last_selector_matches.write() {
            *last = selector_matches;
        }

        state = self
            .snapshot
            .write()
            .map_err(|_| CoreError::NavigationFailed("BiDi snapshot lock poisoned".into()))?;
        state.next_backend_id = next_backend_id;
        state.shared_backend_ids = shared_backend_ids;
        state.targets = action_targets;
        state.frame_owners = visible_frame_owners;
        // The in-page walk reports what its depth limit left out, so the tree
        // can say so instead of presenting a partial tree as complete.
        state.omitted_nodes = visible_snapshots
            .iter()
            .map(|snapshot| snapshot.omitted_nodes)
            .sum();
        state.omitted_text_nodes = visible_snapshots
            .iter()
            .map(|snapshot| snapshot.omitted_text_nodes)
            .sum();
        for snapshot in &visible_snapshots {
            if snapshot.parent_context.is_none() {
                continue;
            }
            if frame_has_content(&snapshot.nodes) {
                self.clear_pending_context(&snapshot.context_id);
                frames.walked = frames.walked.saturating_add(1);
            } else if self.note_pending_context(&snapshot.context_id) {
                frames.pending = frames.pending.saturating_add(1);
            } else {
                frames.empty = frames.empty.saturating_add(1);
            }
        }
        let _ = context_count;
        state.frames = frames;
        Ok(nodes)
    }

    async fn get_full_ax_tree_with_sessions(&self) -> Result<AxTree, CoreError> {
        let nodes = self.get_full_ax_tree().await?;
        let frames = self.last_frame_walk();
        Ok(AxTree {
            nodes,
            node_sessions: HashMap::new(),
            frames,
        })
    }

    async fn capture_screenshot(&self, full_page: bool) -> Result<String, CoreError> {
        let ctx = self.current_context()?;
        let origin = if full_page { "document" } else { "viewport" };
        let data = browsing_context::capture_screenshot(&self.client, &ctx, origin, None).await?;
        Ok(data)
    }

    async fn capture_screenshot_clipped(
        &self,
        full_page: bool,
        clip: Option<Viewport>,
    ) -> Result<String, CoreError> {
        let ctx = self.current_context()?;
        let origin = if full_page && clip.is_none() {
            "document"
        } else {
            "viewport"
        };
        let box_clip = clip.map(|v| browsing_context::BoxClip {
            x: v.x,
            y: v.y,
            width: v.width,
            height: v.height,
        });
        let data =
            browsing_context::capture_screenshot(&self.client, &ctx, origin, box_clip).await?;
        Ok(data)
    }
}

#[cfg(test)]
mod bidi_ax_script_tests {
    use super::BIDI_AX_SCRIPT;

    /// The script with its line endings folded. The assertions below quote
    /// whole lines, and a checkout that wrote CRLF must not fail them: the
    /// script's text is what is under test, not the checkout's newlines.
    fn script_text() -> String {
        BIDI_AX_SCRIPT.replace("\r\n", "\n")
    }

    /// The script substitutes the selector placeholder and nothing else.
    #[test]
    fn selector_placeholder_is_the_only_substitution() {
        let script = super::bidi_ax_script(Some("#go"));
        assert!(script.contains("#go"));
        assert!(!script.contains("__FLASHBROWSE_SELECTOR__"));
        let plain = super::bidi_ax_script(None);
        assert!(plain.contains("const SELECTOR = null;"));
    }

    /// The depth limit the tree reports has to be the one the walk enforces,
    /// and a cut at that limit has to count the text it removed. The note the
    /// session prints is built from these two counters, so a counter that is
    /// never incremented would make the tree state zero and read as complete.
    #[test]
    fn the_depth_limit_counts_both_nodes_and_text() {
        assert!(
            script_text().contains("const MAX_AX_DEPTH = 100;"),
            "the depth limit moved; the omission note must state the real one"
        );
        assert!(
            script_text().contains("omittedTextNodes += counted.textCarriers;"),
            "a depth-limit cut must count the text it removed"
        );
        assert!(
            script_text().contains("omittedNodes: omittedNodes"),
            "the walk must report what it left out"
        );
    }

    /// Tag names are matched in their namespace form. An SVG element's
    /// `tagName` is lowercase, so a skip set of uppercase names let
    /// `<svg><style>` print its CSS rules as page text.
    #[test]
    fn skip_tags_match_svg_namespace_names() {
        let script = script_text();
        assert!(script.contains(r#"const tagOf = (el) => (el && el.localName) || "";"#));
        assert!(script.contains(
            r#"const SKIP_TAGS = new Set([
    "script", "style", "noscript", "template", "head", "meta", "link", "base",
  ]);"#
        ));
    }
}
