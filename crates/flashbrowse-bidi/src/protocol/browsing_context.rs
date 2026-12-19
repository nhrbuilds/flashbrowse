//! WebDriver BiDi `browsingContext` domain.

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::error::BidiError;
use crate::transport::{BidiClient, CALL_TIMEOUT};

/// Navigation waits for the `load` event, which legitimately outlasts the
/// 15s [`CALL_TIMEOUT`] every other command uses. This is a deliberate,
/// documented exception rather than a silent override: a slow page should fail
/// with a clear timeout, not look like a protocol hang.
pub const NAVIGATE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

fn deserialize_null_default<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    T: Default + serde::Deserialize<'de>,
    D: serde::Deserializer<'de>,
{
    let opt = Option::<T>::deserialize(deserializer)?;
    Ok(opt.unwrap_or_default())
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ContextInfo {
    pub context: String,
    #[serde(default)]
    pub url: String,
    #[serde(default)]
    pub user_context: Option<String>,
    #[serde(default)]
    pub original_opener: Option<String>,
    #[serde(default)]
    pub parent: Option<String>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub children: Vec<ContextInfo>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct NavigateResult {
    pub navigation: Option<String>,
    pub url: String,
}

#[derive(Debug, Clone, Deserialize)]
struct CreateContextResult {
    context: String,
}

#[derive(Debug, Clone, Deserialize)]
struct ScreenshotResult {
    data: String,
}

#[derive(Debug, Clone, Copy, Serialize)]
pub struct BoxClip {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

#[derive(Debug, Clone)]
pub struct PrintOptions {
    pub landscape: bool,
    pub background: bool,
    pub scale: f64,
    pub page_width_cm: f64,
    pub page_height_cm: f64,
    pub margin_top_cm: f64,
    pub margin_right_cm: f64,
    pub margin_bottom_cm: f64,
    pub margin_left_cm: f64,
    pub shrink_to_fit: bool,
}

pub async fn get_tree(
    client: &BidiClient,
    root: Option<&str>,
    max_depth: Option<u32>,
) -> Result<Vec<ContextInfo>, BidiError> {
    get_tree_with_timeout(client, root, max_depth, CALL_TIMEOUT).await
}

/// Fetch the context tree with a custom timeout.
///
/// The first tree of a fresh session is fetched while the browser is still
/// starting, so it needs the larger startup budget.
pub async fn get_tree_with_timeout(
    client: &BidiClient,
    root: Option<&str>,
    max_depth: Option<u32>,
    timeout: std::time::Duration,
) -> Result<Vec<ContextInfo>, BidiError> {
    let mut params = serde_json::Map::new();
    if let Some(root) = root {
        params.insert("root".into(), Value::String(root.to_string()));
    }
    if let Some(max_depth) = max_depth {
        params.insert("maxDepth".into(), Value::from(max_depth));
    }
    let result = client
        .send_with_timeout("browsingContext.getTree", Value::Object(params), timeout)
        .await?;
    parse_context_tree(&result)
}

/// Parse a `browsingContext.getTree` result.
///
/// Firefox answers with `context: null` for a top-level content browsing
/// context it cannot address: `NavigableManager.getIdForBrowsingContext`
/// returns `null` when the context has no `<browser>` with a `permanentKey`
/// and no navigable id, which is the case for a print preview browser and for
/// a context created and discarded before the session started. Such an entry
/// cannot be navigated, selected or read, so it is skipped and logged instead
/// of failing the whole tree. A caller that needs a context then falls back to
/// creating a tab.
///
/// Only that one field is tolerated: any other shape error stays an error, so
/// a real protocol change is never swallowed.
fn parse_context_tree(result: &Value) -> Result<Vec<ContextInfo>, BidiError> {
    let contexts = result
        .get("contexts")
        .and_then(Value::as_array)
        .ok_or_else(|| BidiError::ProtocolError {
            method: "browsingContext.getTree".to_string(),
            error: "invalid response".to_string(),
            message: "response did not contain a contexts array".to_string(),
        })?;
    let mut tree = Vec::with_capacity(contexts.len());
    for entry in contexts {
        if entry.get("context").and_then(Value::as_str).is_none() {
            let url = entry.get("url").and_then(Value::as_str).unwrap_or_default();
            tracing::warn!(
                target: "flashbrowse_bidi::protocol::browsing_context",
                url,
                "skipping a browsing context Firefox reported without an id"
            );
            continue;
        }
        tree.push(ContextInfo::deserialize(entry)?);
    }
    Ok(tree)
}

/// Return the shared node reference for a child context's embedding element.
///
/// The context locator is resolved by the remote end, so this also works when
/// the child document is cross-origin with its parent.
pub async fn locate_frame_owner(
    client: &BidiClient,
    parent_context: &str,
    child_context: &str,
) -> Result<Option<String>, BidiError> {
    let response: Value = client
        .send(
            "browsingContext.locateNodes",
            json!({
                "context": parent_context,
                "locator": {
                    "type": "context",
                    "value": { "context": child_context },
                },
                "maxNodeCount": 1,
            }),
        )
        .await?;
    let shared_id = response
        .get("nodes")
        .and_then(Value::as_array)
        .and_then(|nodes| nodes.first())
        .and_then(|node| node.get("sharedId"))
        .and_then(Value::as_str)
        .map(str::to_string);
    Ok(shared_id)
}

pub async fn navigate(
    client: &BidiClient,
    context: &str,
    url: &str,
    wait: &str,
) -> Result<NavigateResult, BidiError> {
    navigate_with_timeout(
        client,
        context,
        url,
        wait,
        CALL_TIMEOUT.max(NAVIGATE_TIMEOUT),
    )
    .await
}

/// How long the probe of a timed out navigation may take.
const NAVIGATE_PROBE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(2);

/// How long a committed document may take to settle its child frames after the
/// navigation timed out, before the timeout is reported as it was.
const FRAME_GRACE: std::time::Duration = std::time::Duration::from_secs(3);

/// How often the child frames are polled inside that grace.
const FRAME_POLL: std::time::Duration = std::time::Duration::from_millis(200);

/// Navigate with a custom budget.
///
/// The timeout means "the load event did not arrive", which is not the same as
/// "the document did not arrive": a top-level load event waits for its child
/// frames, and on a loaded runner that can outlast the budget for a page whose
/// document is already interactive. So a timeout is followed by a probe, and the
/// navigation is accepted only when three things hold: the requested URL
/// committed, the document is past `loading`, and no child frame is still
/// loading. The last one is the accuracy rule: accepting a committed document
/// with a frame still arriving would return a tree with that frame's text
/// silently missing, and a reported timeout is better than a quiet text loss.
/// The frames get `FRAME_GRACE` to settle; a document that never commits, or a
/// frame that never settles, is reported as a timeout exactly as before.
#[doc(hidden)]
pub async fn navigate_with_timeout(
    client: &BidiClient,
    context: &str,
    url: &str,
    wait: &str,
    timeout: std::time::Duration,
) -> Result<NavigateResult, BidiError> {
    let params = json!({
        "context": context,
        "url": url,
        "wait": wait,
    });
    let mut attempt = 0u32;
    let mut activation: Option<String> = None;
    loop {
        attempt = attempt.saturating_add(1);
        match client
            .send_with_timeout("browsingContext.navigate", params.clone(), timeout)
            .await
        {
            Ok(value) => return Ok(serde_json::from_value(value)?),
            Err(BidiError::Timeout { method, .. }) if method == "browsingContext.navigate" => {
                if let Some(result) = accept_committed_document(client, context, url).await {
                    tracing::warn!(
                        url,
                        "the load event was still pending when the navigation timed out;                          the document committed and its frames settled"
                    );
                    return Ok(result);
                }
                if attempt == 2 {
                    let detail = navigate_timeout_diagnostics(
                        client,
                        context,
                        url,
                        timeout,
                        activation.as_deref(),
                    )
                    .await;
                    return Err(BidiError::Timeout { method, detail });
                }
                // The first navigation of a cold browser can outlast the budget
                // on a loaded machine, and the browser is warm by the time it is
                // retried. One retry covers that case.
                //
                // A hidden tab is the other shape a stalled load takes: the
                // startup escalation creates `background: true` tabs, and
                // nothing else ever brings this session's own context to the
                // front. Activation touches no document, so it is done here, on
                // the retry path, and nowhere else. Whether it worked is part
                // of the failure, because a tab that could not be activated is
                // a different problem from a tab that was and still stalled.
                match activate(client, context).await {
                    Ok(()) => {
                        activation = Some("the retry activated the context".to_string());
                        tracing::warn!(
                            url,
                            context,
                            "navigation timed out; the context was activated and the navigation is retried once"
                        );
                    }
                    Err(error) => {
                        activation =
                            Some(format!("the retry could not activate the context: {error}"));
                        tracing::warn!(
                            url,
                            context,
                            %error,
                            "navigation timed out; the context could not be activated, retrying once"
                        );
                    }
                }
            }
            Err(error) => return Err(error),
        }
    }
}

/// What the browser can still say about a navigation that never reported its
/// `load` event.
///
/// A bare timeout cannot tell a context Firefox replaced from a document that
/// never committed or a frame that never settled, and those need different
/// fixes, so the failure carries the tree, whether this context is still in
/// it, and what the document reads.
async fn navigate_timeout_diagnostics(
    client: &BidiClient,
    context: &str,
    url: &str,
    timeout: std::time::Duration,
    activation: Option<&str>,
) -> String {
    const DIAGNOSTIC_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(2);
    let suffix = activation
        .map(|note| format!("; {note}"))
        .unwrap_or_default();
    let listed = match get_tree_with_timeout(client, None, Some(0), DIAGNOSTIC_TIMEOUT).await {
        Ok(tree) => tree
            .iter()
            .map(|entry| entry.context.clone())
            .collect::<Vec<_>>(),
        Err(error) => {
            return format!(
                "no load event for {url} within {timeout:?} on two attempts; the context tree could not be read: {error}{suffix}"
            )
        }
    };
    let still_listed = listed.iter().any(|id| id == context);
    let document = match crate::protocol::script::evaluate_with_timeout(
        client,
        context,
        probe_expression(),
        false,
        DIAGNOSTIC_TIMEOUT,
    )
    .await
    {
        Ok(probe) => probe
            .value
            .as_str()
            .map(str::to_string)
            .unwrap_or_else(|| "unreadable".to_string()),
        Err(error) => format!("unreadable ({error})"),
    };
    format!(
        "no load event for {url} within {timeout:?} on two attempts; the context {context} is {}; the tree lists {listed:?}; the document reads {document}{suffix}",
        if still_listed {
            "still listed"
        } else {
            "no longer listed"
        }
    )
}

/// The document state the probe reads inside the navigated context.
fn probe_expression() -> &'static str {
    // A frame that is still loading holds an initial about:blank document whose
    // readyState already reads complete, so the document alone cannot tell it
    // from a frame that has arrived. Its URL can: while the request is pending
    // the document's URL is about:blank and the element's src is not. A frame
    // this probe cannot inspect, which is every cross-origin frame, counts as
    // loading, so the timeout is reported rather than a frame silently dropped.
    "JSON.stringify({                                             \
       href: location.href,                                       \
       readyState: document.readyState,                           \
       loadingFrames: Array.from(document.querySelectorAll('iframe,frame')) \
         .filter(function (frame) {                               \
           try {                                                  \
             var doc = frame.contentDocument;                     \
             if (!doc) return true;                               \
             if (doc.readyState !== 'complete') return true;      \
             if (doc.URL === 'about:blank' && frame.src &&        \
                 frame.src.indexOf('about:') !== 0) return true;  \
             return false;                                        \
           } catch (error) {                                      \
             return true;                                         \
           }                                                      \
         }).length                                               \
     })"
}

/// Whether the document a probe read is the one the caller asked for.
///
/// The query and the fragment are the only parts that may differ: a redirect
/// that lands on the same scheme, authority and path is the document that was
/// asked for, and anything else is not this navigation's to accept.
fn same_document(requested: &str, href: &str) -> bool {
    fn document_key(value: &str) -> &str {
        let without_fragment = value.split('#').next().unwrap_or(value);
        without_fragment
            .split('?')
            .next()
            .unwrap_or(without_fragment)
    }
    document_key(requested) == document_key(href)
}

/// Accept a navigation whose load event never came, when the document it asked
/// for is there and every child frame has settled.
async fn accept_committed_document(
    client: &BidiClient,
    context: &str,
    url: &str,
) -> Option<NavigateResult> {
    let deadline = std::time::Instant::now().checked_add(FRAME_GRACE)?;
    loop {
        let probe = crate::protocol::script::evaluate_with_timeout(
            client,
            context,
            probe_expression(),
            false,
            NAVIGATE_PROBE_TIMEOUT,
        )
        .await
        .ok()?;
        let state = probe
            .value
            .as_str()
            .and_then(|text| serde_json::from_str::<serde_json::Value>(text).ok())?;
        let href = state.get("href").and_then(serde_json::Value::as_str)?;
        let ready_state = state
            .get("readyState")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("loading");
        let loading_frames = state
            .get("loadingFrames")
            .and_then(serde_json::Value::as_u64)
            .unwrap_or(0);
        if !same_document(url, href) || ready_state == "loading" {
            return None;
        }
        if loading_frames == 0 {
            return Some(NavigateResult {
                navigation: None,
                url: href.to_string(),
            });
        }
        if std::time::Instant::now() >= deadline {
            return None;
        }
        tokio::time::sleep(FRAME_POLL).await;
    }
}

/// The first pause before retrying after a discarded browsing context.
/// Each further pause doubles: 100ms, 200ms, 400ms, 800ms, 1600ms, up to
/// [`CREATE_RETRY_MAX_PAUSE`].
const CREATE_RETRY_DELAY: std::time::Duration = std::time::Duration::from_millis(100);

/// Upper bound on a single backoff sleep so a browser that finishes starting
/// seconds into the startup budget does not sit idle for tens of seconds.
const CREATE_RETRY_MAX_PAUSE: std::time::Duration = std::time::Duration::from_millis(3_200);

/// How long `browsingContext.create` and startup context acquisition keep
/// retrying while Firefox reports `DiscardedBrowsingContextError`.
///
/// Why time, not a count, and why 60s (`STARTUP_TIMEOUT`):
/// - Gecko's `waitForCurrentWindowGlobal()` in
///   `remote/shared/messagehandler/transports/BrowsingContextUtils.sys.mjs`
///   waits only 100ms for `currentWindowGlobal` and throws
///   `DiscardedBrowsingContextError` even when the context is merely slow to
///   start rather than actually discarded (Mozilla Bug 1935104, introduced by
///   Bug 1932916; see also Bug 1918672 and Puppeteer #13360).
/// - Counting attempts failed on loaded Windows runners: two discards in a row
///   (run 49120710777), three in a row (run 49141341350), and even a 5s budget
///   (3.1s effective before the next doubled sleep) failed on two-core Windows
///   runners (run 49729051778).
/// - Aligning the budget to [`crate::transport::STARTUP_TIMEOUT`] (60s) lets a
///   slow browser finish starting while bounding a genuinely broken browser to
///   the startup deadline, after which the last error is returned unchanged.
const CREATE_BUDGET: std::time::Duration = crate::transport::STARTUP_TIMEOUT;

/// True when Firefox reports that the browsing context was discarded.
///
/// The error arrives as `no such frame` with a `DiscardedBrowsingContext`
/// message. Only this error is retried: a `no such frame` without the discard
/// marker (for example, a caller naming a closed reference context), a timeout,
/// or an invalid argument fails immediately without retrying.
pub(crate) fn is_discarded_context(error: &BidiError) -> bool {
    matches!(
        error,
        BidiError::ProtocolError { error, message, .. }
            if error == "no such frame" && message.contains("DiscardedBrowsingContext")
    )
}

/// Shared bounded retry loop for startup context reads (`getTree`) and tab
/// creation (`browsingContext.create`).
///
/// Retries only when `op` returns a `DiscardedBrowsingContext`-marked
/// `no such frame` error, using exponential backoff (100ms, 200ms, 400ms,
/// 800ms, 1600ms, capped at 3200ms) until `budget` is spent, then returns the
/// last error unchanged. Passes the remaining budget into `op` so inner calls
/// cannot outlast the startup deadline.
async fn retry_on_discarded_context<T, F, Fut>(
    budget: std::time::Duration,
    mut op: F,
) -> Result<T, BidiError>
where
    F: FnMut(std::time::Duration) -> Fut,
    Fut: std::future::Future<Output = Result<T, BidiError>>,
{
    let started = tokio::time::Instant::now();
    let mut pause = CREATE_RETRY_DELAY;
    loop {
        let remaining = budget.saturating_sub(started.elapsed());
        match op(remaining).await {
            Ok(result) => return Ok(result),
            Err(error) if is_discarded_context(&error) => {
                let remaining = budget.saturating_sub(started.elapsed());
                if remaining.is_zero() {
                    return Err(error);
                }
                let wait = pause.min(remaining);
                tracing::warn!(
                    target: "flashbrowse_bidi::protocol::browsing_context",
                    %error,
                    pause_ms = wait.as_millis(),
                    "Firefox discarded the browsing context while starting; retrying"
                );
                tokio::time::sleep(wait).await;
                pause = pause.saturating_mul(2).min(CREATE_RETRY_MAX_PAUSE);
            }
            Err(error) => return Err(error),
        }
    }
}

async fn create_once(client: &BidiClient, body: &Value) -> Result<CreateContextResult, BidiError> {
    client
        .send_typed::<Value, CreateContextResult>("browsingContext.create", body)
        .await
}

/// Build the `browsingContext.create` payload for attempt `attempt`.
///
/// In Gecko (`remote/webdriver-bidi/modules/root/browsingContext.sys.mjs`):
/// - `case "tab"` with default `background: false` calls
///   `#waitForVisibilityState(selectedTab.browsingContext, "hidden")` on the
///   window's currently selected tab. When Firefox's initial startup tab is
///   unaddressable (no `currentWindowGlobal`, which is also why `getTree`
///   returned empty), every foreground `tab` retry queries that same broken
///   `selectedTab` and throws `DiscardedBrowsingContextError` for the entire
///   60s budget (observed in Windows CI run 49750655120).
/// - Passing `background: true` skips both `#waitForVisibilityState` IPC calls
///   (`"hidden"` on the old tab and `"visible"` on the new tab), which bypasses
///   the 100ms `waitForCurrentWindowGlobal` timeout (Mozilla Bug 1935104)
///   completely while staying in the window the session already has.
/// - `case "window"` opens a fresh browser window and never touches the
///   window's `selectedTab`, so it is the last resort once a background tab in
///   the existing window still cannot be created.
///
/// The escalation is ordered cheapest-first for a reason: a new window is a
/// more invasive recovery than a background tab, and every extra window a
/// session opens is another top-level context the caller did not ask for.
fn create_body_for_attempt(
    attempt: usize,
    context_type: &str,
    user_context: Option<&str>,
    reference_context: Option<&str>,
) -> Value {
    let can_fall_back_to_window = context_type == "tab" && reference_context.is_none();
    let effective_type = if attempt >= 2 && can_fall_back_to_window {
        "window"
    } else {
        context_type
    };
    let mut params = serde_json::Map::from_iter([("type".into(), json!(effective_type))]);
    if attempt >= 1 || effective_type != context_type {
        params.insert("background".into(), json!(true));
    }
    if let Some(uc) = user_context {
        params.insert("userContext".into(), json!(uc));
    }
    if let Some(rc) = reference_context {
        params.insert("referenceContext".into(), json!(rc));
    }
    Value::Object(params)
}

/// Say which escalated payload a retried create is about to send.
///
/// A silent escalation is indistinguishable from the untouched first attempt
/// in a CI log, so the one line that explains a slow startup would be missing
/// exactly when it is needed.
fn warn_on_create_escalation(attempt: usize, body: &Value) {
    if attempt == 0 {
        return;
    }
    tracing::warn!(
        target: "flashbrowse_bidi::protocol::browsing_context",
        attempt,
        payload = %body,
        "escalating the browsingContext.create payload after a discarded context"
    );
}

/// Replacement tabs one startup may create.
///
/// A confirmed dead context is excluded and the next candidate is used, so the
/// create path is the recovery of last resort. Two covers a browser whose first
/// tree is empty and whose first replacement is then discarded, and it stops a
/// browser that keeps discarding from being handed tab after tab.
/// Steps one startup takes before the budget is treated as spent.
///
/// The count is a second bound beside the deadline: it makes a tree that keeps
/// yielding dead contexts terminate even if every step is instant, which no
/// deadline alone guarantees.
const MAX_STARTUP_STEPS: usize = 16;

/// The floor of one startup call, so a nearly spent budget still asks once.
const MIN_STARTUP_CALL: std::time::Duration = std::time::Duration::from_secs(1);

/// What the startup acquisition should do with the tree it just read.
#[derive(Debug)]
enum StartupStep<'a> {
    /// Use this tree entry.
    Use(&'a ContextInfo),
    /// No entry is usable: create a replacement tab.
    Create,
    /// No entry is usable and no replacement may be created.
    Exhausted,
}

/// What the startup already knows: which contexts are confirmed dead, and how
/// many replacements it has created.
///
/// A stale first entry is the reason this exists. Firefox publishes a startup
/// tab and can replace it moments later, and `browsingContext.getTree` keeps
/// returning the dead id at the top of the list. Selecting "the first entry"
/// again on every retry therefore retries the same dead context until the
/// budget runs out, which is what CI runs 49763670639 and 49788844644 showed
/// (`verify.rs:223` failing at launch with `DiscardedBrowsingContextError`).
#[derive(Debug, Default)]
struct StartupState {
    excluded: std::collections::HashSet<String>,
    creates: usize,
}

impl StartupState {
    /// `remaining` is what is left of the one absolute startup budget. A
    /// replacement is created whenever it still covers a create plus the probe
    /// that follows: the bound is time, not a count, because a loaded runner
    /// needs more attempts, not more tabs. The step bound stays as the runaway
    /// guard for a tree that keeps yielding dead ids instantly.
    fn next<'a>(&self, tree: &'a [ContextInfo], remaining: std::time::Duration) -> StartupStep<'a> {
        if let Some(found) = tree
            .iter()
            .find(|candidate| !self.excluded.contains(&candidate.context))
        {
            return StartupStep::Use(found);
        }
        if remaining >= MIN_STARTUP_CALL.saturating_mul(2) {
            return StartupStep::Create;
        }
        StartupStep::Exhausted
    }

    /// Remember that this context is gone, so it is never selected again.
    fn exclude(&mut self, context: &str) {
        self.excluded.insert(context.to_string());
    }
}

/// Whether a context can still be addressed, without touching its document.
///
/// A constant `script.evaluate` is the cheapest command that answers with
/// `DiscardedBrowsingContextError` on a dead context, and it has no effect on
/// the document: no navigation, no focus, no scroll, no reload. Navigating the
/// candidate to `about:blank` was the earlier probe and it was wrong twice. It
/// erased the page of every attach that has no target context, and against a
/// stale first entry it failed forever while the tree kept offering that id.
pub(crate) async fn probe_context(
    client: &BidiClient,
    context: &str,
    timeout: std::time::Duration,
) -> Result<(), BidiError> {
    crate::protocol::script::evaluate_with_timeout(client, context, "1", false, timeout)
        .await
        .map(|_| ())
}

/// The pause before re-reading a tree that failed for a transient reason.
fn startup_backoff(step: usize) -> std::time::Duration {
    CREATE_RETRY_DELAY
        .saturating_mul(1u32 << step.min(5) as u32)
        .min(CREATE_RETRY_MAX_PAUSE)
}

/// The protocol calls one startup makes.
///
/// They are a trait so the decision loop can be driven by a scripted sequence
/// (a stale first id, ids that change on every read, an empty tree, a mixed
/// tree) in a test, instead of being asserted only through a real browser that
/// fails once in fifty runs on Windows.
trait StartupOps {
    fn read_tree(
        &mut self,
        timeout: std::time::Duration,
    ) -> impl std::future::Future<Output = Result<Vec<ContextInfo>, BidiError>>;
    fn probe(
        &mut self,
        context: &str,
        timeout: std::time::Duration,
    ) -> impl std::future::Future<Output = Result<(), BidiError>>;
    fn create(
        &mut self,
        body: Value,
    ) -> impl std::future::Future<Output = Result<String, BidiError>>;
}

/// The real browser behind [`StartupOps`].
struct BidiStartup<'a> {
    client: &'a BidiClient,
}

impl StartupOps for BidiStartup<'_> {
    async fn read_tree(
        &mut self,
        timeout: std::time::Duration,
    ) -> Result<Vec<ContextInfo>, BidiError> {
        get_tree_with_timeout(self.client, None, Some(0), timeout).await
    }

    async fn probe(
        &mut self,
        context: &str,
        timeout: std::time::Duration,
    ) -> Result<(), BidiError> {
        probe_context(self.client, context, timeout).await
    }

    async fn create(&mut self, body: Value) -> Result<String, BidiError> {
        Ok(create_once(self.client, &body).await?.context)
    }
}

/// Acquire the context a session works in.
///
/// One absolute budget covers the whole acquisition: every tree read, every
/// probe and every create spends from the same deadline, so no retry inside can
/// outlast the startup window. `probe` is what separates a browser this session
/// launched from one it attached to: a probe is read-only, but a caller's
/// already-open document is not the session's to touch at all.
async fn acquire_context<O: StartupOps>(
    ops: &mut O,
    probe: bool,
) -> Result<(String, Option<String>, bool), BidiError> {
    let started = tokio::time::Instant::now();
    let mut state = StartupState::default();
    let mut last_error: Option<BidiError> = None;
    // Every attempt in order, so a final failure can say whether Firefox kept
    // offering one dead id (a stale entry) or a new one each read (a browser
    // that keeps replacing its tab). Those need different fixes, and the
    // distinction was previously guesswork.
    let mut attempts: Vec<(usize, String, &'static str)> = Vec::new();
    for step in 0..MAX_STARTUP_STEPS {
        let remaining = CREATE_BUDGET.saturating_sub(started.elapsed());
        if remaining.is_zero() {
            tracing::warn!(
                target: "flashbrowse_bidi::protocol::browsing_context",
                elapsed_ms = started.elapsed().as_millis(),
                excluded = state.excluded.len(),
                creates = state.creates,
                "the startup budget is spent before a usable context appeared"
            );
            break;
        }
        let call_timeout = remaining.max(MIN_STARTUP_CALL);
        let tree = match ops.read_tree(call_timeout).await {
            Ok(tree) => tree,
            // The read itself hit a dead context. That says nothing about the
            // next read, so it is retried within the same budget.
            Err(error) if is_discarded_context(&error) => {
                attempts.push((step, "<tree read>".to_string(), "tree-discarded"));
                tracing::warn!(
                    target: "flashbrowse_bidi::protocol::browsing_context",
                    step,
                    %error,
                    "the startup tree read was discarded; re-reading"
                );
                last_error = Some(error);
                tokio::time::sleep(startup_backoff(step)).await;
                continue;
            }
            Err(error) => return Err(error),
        };
        let ids: Vec<&str> = tree.iter().map(|entry| entry.context.as_str()).collect();
        tracing::debug!(
            target: "flashbrowse_bidi::protocol::browsing_context",
            step,
            ids = ?ids,
            excluded = state.excluded.len(),
            creates = state.creates,
            elapsed_ms = started.elapsed().as_millis(),
            "startup context tree"
        );

        let remaining = CREATE_BUDGET.saturating_sub(started.elapsed());
        match state.next(&tree, remaining) {
            StartupStep::Exhausted => {
                tracing::warn!(
                    target: "flashbrowse_bidi::protocol::browsing_context",
                    step,
                    ids = ?ids,
                    excluded = state.excluded.len(),
                    creates = state.creates,
                    "every startup context was discarded and no replacement is left"
                );
                break;
            }
            StartupStep::Create => {
                let body = create_body_for_attempt(state.creates, "tab", None, None);
                warn_on_create_escalation(state.creates, &body);
                // The escalation's `background: true` is what a caller has to
                // know about: nothing has brought this tab to the front yet.
                let created_in_background = body
                    .get("background")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                state.creates = state.creates.saturating_add(1);
                match ops.create(body).await {
                    Ok(context_id) => {
                        if !probe {
                            return Ok((context_id, None, created_in_background));
                        }
                        match ops.probe(&context_id, call_timeout).await {
                            Ok(()) => return Ok((context_id, None, created_in_background)),
                            Err(error) if is_discarded_context(&error) => {
                                attempts.push((step, context_id.clone(), "created-discarded"));
                                tracing::warn!(
                                    target: "flashbrowse_bidi::protocol::browsing_context",
                                    step,
                                    context = %context_id,
                                    "the replacement tab was discarded too; excluding it"
                                );
                                state.exclude(&context_id);
                                last_error = Some(error);
                            }
                            Err(error) => return Err(error),
                        }
                    }
                    Err(error) if is_discarded_context(&error) => {
                        attempts.push((step, "<create>".to_string(), "create-discarded"));
                        last_error = Some(error);
                        tokio::time::sleep(startup_backoff(step)).await;
                    }
                    Err(error) => return Err(error),
                }
            }
            StartupStep::Use(candidate) => {
                let context_id = candidate.context.clone();
                let user_context = candidate.user_context.clone();
                if !probe {
                    return Ok((context_id, user_context, false));
                }
                match ops.probe(&context_id, call_timeout).await {
                    Ok(()) => {
                        tracing::debug!(
                            target: "flashbrowse_bidi::protocol::browsing_context",
                            step,
                            context = %context_id,
                            elapsed_ms = started.elapsed().as_millis(),
                            "startup context is addressable"
                        );
                        return Ok((context_id, user_context, false));
                    }
                    // Confirmed dead: skip it at once, no sleep, and it is
                    // never selected again.
                    Err(error) if is_discarded_context(&error) => {
                        attempts.push((step, context_id.clone(), "probe-discarded"));
                        tracing::warn!(
                            target: "flashbrowse_bidi::protocol::browsing_context",
                            step,
                            context = %context_id,
                            elapsed_ms = started.elapsed().as_millis(),
                            "the startup context was discarded; excluding it"
                        );
                        state.exclude(&context_id);
                        last_error = Some(error);
                    }
                    // Slow is not dead. The context is kept and re-probed
                    // inside the same budget.
                    Err(error @ BidiError::Timeout { .. }) => {
                        attempts.push((step, context_id.clone(), "probe-timeout"));
                        tracing::warn!(
                            target: "flashbrowse_bidi::protocol::browsing_context",
                            step,
                            context = %context_id,
                            %error,
                            "the startup probe timed out; re-probing"
                        );
                        last_error = Some(error);
                        tokio::time::sleep(startup_backoff(step)).await;
                    }
                    // A protocol error is a genuine failure of this startup,
                    // not something another attempt can fix.
                    Err(error) => return Err(error),
                }
            }
        }
    }
    tracing::warn!(
        target: "flashbrowse_bidi::protocol::browsing_context",
        attempts = ?attempts,
        elapsed_ms = started.elapsed().as_millis(),
        "startup context acquisition failed; the attempts above are in order"
    );
    // The attempts only reached a tracing subscriber, and a CI test run has
    // none, so the failure a runner sees said nothing about what was tried.
    // The same summary now travels with the error.
    let summary = format!(
        "{STARTUP_EXHAUSTED_MARKER} after {} recorded attempts in {:?}: {:?}",
        attempts.len(),
        started.elapsed(),
        attempts
    );
    Err(with_startup_summary(
        last_error.unwrap_or(BidiError::Timeout {
            method: "browsingContext.getTree".to_string(),
            detail: String::new(),
        }),
        &summary,
    ))
}

/// The phrase a startup context acquisition appends to its error when its
/// budget or its step cap ran out while Firefox kept discarding contexts.
pub(crate) const STARTUP_EXHAUSTED_MARKER: &str = "flashbrowse startup gave up";

/// True when a startup context acquisition gave up rather than failing on an
/// error of its own.
///
/// A browser that never yields an addressable context inside the startup
/// budget is a browser a fresh launch may replace; every other failure is the
/// caller's and is reported as it is.
pub fn is_startup_exhausted(error: &BidiError) -> bool {
    match error {
        BidiError::ProtocolError { message, .. } => message.contains(STARTUP_EXHAUSTED_MARKER),
        BidiError::Timeout { detail, .. } => detail.contains(STARTUP_EXHAUSTED_MARKER),
        _ => false,
    }
}

/// Append the startup summary to an error without changing its shape.
///
/// The discard marker and the protocol error code stay exactly as Firefox sent
/// them, so a caller that classifies the error still classifies it the same
/// way.
fn with_startup_summary(error: BidiError, summary: &str) -> BidiError {
    match error {
        BidiError::ProtocolError {
            method,
            error,
            message,
        } => BidiError::ProtocolError {
            method,
            error,
            message: format!("{message}; {summary}"),
        },
        BidiError::Timeout { method, detail } => BidiError::Timeout {
            method,
            detail: if detail.is_empty() {
                summary.to_string()
            } else {
                format!("{detail}; {summary}")
            },
        },
        other => other,
    }
}

/// The context for a browser this session launched, and how it was obtained.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StartupContext {
    /// The browsing context the session works in.
    pub context: String,
    /// The user context it belongs to, when Firefox reports one.
    pub user_context: Option<String>,
    /// True when this startup created the context with `background: true`.
    ///
    /// The escalation to a background tab or window skips Gecko's visibility
    /// IPC, and nothing else ever brings that tab to the front. A caller that
    /// is about to navigate it for the first time has to know.
    pub created_in_background: bool,
}

/// The context for a browser this session launched, with its origin.
///
/// A fresh launch owns the browser, so a context it cannot address is replaced:
/// candidates are probed read-only and a dead one is excluded rather than
/// selected again.
pub async fn context_for_startup_detailed(
    client: &BidiClient,
) -> Result<StartupContext, BidiError> {
    let (context, user_context, created_in_background) =
        acquire_context(&mut BidiStartup { client }, true).await?;
    Ok(StartupContext {
        context,
        user_context,
        created_in_background,
    })
}

/// The context for a browser this session launched.
pub async fn context_for_startup(
    client: &BidiClient,
) -> Result<(String, Option<String>), BidiError> {
    context_for_startup_detailed(client)
        .await
        .map(|startup| (startup.context, startup.user_context))
}

/// The context of a browser this session attached to.
///
/// An attached browser already has a document the caller may be looking at, so
/// nothing here navigates, probes or replaces it: the first addressable context
/// is taken as it is.
pub async fn context_for_attach(
    client: &BidiClient,
) -> Result<(String, Option<String>), BidiError> {
    acquire_context(&mut BidiStartup { client }, false)
        .await
        .map(|(context, user_context, _)| (context, user_context))
}

/// A context this session created, and how it was created.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CreatedContext {
    /// The browsing context that was created.
    pub context: String,
    /// True when the payload that created it carried `background: true`,
    /// which the escalation does after a discarded foreground attempt. Nothing
    /// has brought such a tab to the front.
    pub created_in_background: bool,
}

/// Create a context, reporting whether the escalation created it in the
/// background.
pub async fn create_detailed(
    client: &BidiClient,
    context_type: &str,
    user_context: Option<&str>,
    reference_context: Option<&str>,
) -> Result<CreatedContext, BidiError> {
    let mut attempt: usize = 0;
    let mut created_in_background = false;
    let resp = retry_on_discarded_context(CREATE_BUDGET, |_| {
        let body = create_body_for_attempt(attempt, context_type, user_context, reference_context);
        warn_on_create_escalation(attempt, &body);
        created_in_background = body
            .get("background")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        attempt = attempt.saturating_add(1);
        async move { create_once(client, &body).await }
    })
    .await?;
    Ok(CreatedContext {
        context: resp.context,
        created_in_background,
    })
}

pub async fn create(
    client: &BidiClient,
    context_type: &str,
    user_context: Option<&str>,
    reference_context: Option<&str>,
) -> Result<String, BidiError> {
    create_detailed(client, context_type, user_context, reference_context)
        .await
        .map(|created| created.context)
}

pub async fn close(client: &BidiClient, context: &str) -> Result<(), BidiError> {
    let _: Value = client
        .send("browsingContext.close", json!({ "context": context }))
        .await?;
    Ok(())
}

pub async fn activate(client: &BidiClient, context: &str) -> Result<(), BidiError> {
    let _: Value = client
        .send("browsingContext.activate", json!({ "context": context }))
        .await?;
    Ok(())
}

/// Reload a browsing context.
///
/// The spec's `ignoreCache` argument is deliberately NOT sent: Firefox answers
/// `unsupported operation: Argument "ignoreCache" is not supported yet.` A hard
/// reload is expressed with `network.setCacheBehavior("bypass", ...)` around
/// this call instead (see `session/bidi/navigation.rs`).
pub async fn reload(client: &BidiClient, context: &str, wait: &str) -> Result<(), BidiError> {
    let _: Value = client
        .send(
            "browsingContext.reload",
            json!({
                "context": context,
                "wait": wait,
            }),
        )
        .await?;
    Ok(())
}

pub async fn traverse_history(
    client: &BidiClient,
    context: &str,
    delta: i64,
) -> Result<(), BidiError> {
    let _: Value = client
        .send(
            "browsingContext.traverseHistory",
            json!({ "context": context, "delta": delta }),
        )
        .await?;
    Ok(())
}

pub async fn handle_user_prompt(
    client: &BidiClient,
    context: &str,
    accept: bool,
    user_text: Option<&str>,
) -> Result<(), BidiError> {
    let mut params = serde_json::Map::from_iter([
        ("context".into(), json!(context)),
        ("accept".into(), json!(accept)),
    ]);
    if let Some(text) = user_text {
        params.insert("userText".into(), json!(text));
    }
    let _: Value = client
        .send("browsingContext.handleUserPrompt", Value::Object(params))
        .await?;
    Ok(())
}

pub async fn set_viewport(
    client: &BidiClient,
    context: &str,
    viewport: Option<(u32, u32)>,
    device_pixel_ratio: Option<f64>,
) -> Result<(), BidiError> {
    let vp_val = match viewport {
        Some((width, height)) => json!({ "width": width, "height": height }),
        None => Value::Null,
    };
    let dpr_val = match device_pixel_ratio {
        Some(dpr) => json!(dpr),
        None => Value::Null,
    };
    let _: Value = client
        .send(
            "browsingContext.setViewport",
            json!({
                "context": context,
                "viewport": vp_val,
                "devicePixelRatio": dpr_val,
            }),
        )
        .await?;
    Ok(())
}

pub async fn capture_screenshot(
    client: &BidiClient,
    context: &str,
    origin: &str,
    clip: Option<BoxClip>,
) -> Result<String, BidiError> {
    let mut params = serde_json::Map::from_iter([
        ("context".into(), json!(context)),
        ("origin".into(), json!(origin)),
    ]);
    if let Some(box_clip) = clip {
        params.insert(
            "clip".into(),
            json!({
                "type": "box",
                "x": box_clip.x,
                "y": box_clip.y,
                "width": box_clip.width,
                "height": box_clip.height,
            }),
        );
    }
    let res: ScreenshotResult = client
        .send_typed("browsingContext.captureScreenshot", &Value::Object(params))
        .await?;
    Ok(res.data)
}

pub async fn print(
    client: &BidiClient,
    context: &str,
    opts: &PrintOptions,
) -> Result<String, BidiError> {
    let orientation = if opts.landscape {
        "landscape"
    } else {
        "portrait"
    };
    let res: ScreenshotResult = client
        .send_typed(
            "browsingContext.print",
            &json!({
                "context": context,
                "orientation": orientation,
                "background": opts.background,
                "scale": opts.scale,
                "shrinkToFit": opts.shrink_to_fit,
                "page": {
                    "width": opts.page_width_cm,
                    "height": opts.page_height_cm,
                },
                "margin": {
                    "top": opts.margin_top_cm,
                    "right": opts.margin_right_cm,
                    "bottom": opts.margin_bottom_cm,
                    "left": opts.margin_left_cm,
                }
            }),
        )
        .await?;
    Ok(res.data)
}

#[cfg(test)]
mod tests {
    use super::{
        acquire_context, create_body_for_attempt, is_discarded_context, is_startup_exhausted,
        parse_context_tree, retry_on_discarded_context, BidiError, ContextInfo,
        CreateContextResult, StartupOps, CREATE_BUDGET,
    };
    use serde_json::{json, Value};

    fn entry(context: Value) -> Value {
        json!({
            "context": context,
            "url": "about:blank",
            "children": null,
            "parent": null,
            "originalOpener": null,
            "userContext": "default",
            "clientWindow": "window-1"
        })
    }

    /// Firefox reports `context: null` for a top-level browsing context it
    /// cannot address. That entry is unusable, so it is skipped and the
    /// addressable context survives.
    #[test]
    fn a_context_without_an_id_is_skipped() {
        let tree = parse_context_tree(&json!({
            "contexts": [entry(json!(null)), entry(json!("tab-1"))]
        }))
        .expect("the tree must parse");
        assert_eq!(tree.len(), 1, "only the addressable context survives");
        assert_eq!(tree[0].context, "tab-1");
    }

    /// An empty tree is not an error: the caller creates a tab instead.
    #[test]
    fn a_tree_of_only_unaddressable_contexts_is_empty() {
        let tree = parse_context_tree(&json!({"contexts": [entry(json!(null))]}))
            .expect("the tree must parse");
        assert!(tree.is_empty(), "the caller must be able to create a tab");
    }

    /// Only the missing id is tolerated. Any other shape error must still
    /// fail, so a real protocol change is never swallowed.
    #[test]
    fn another_shape_error_is_still_an_error() {
        let error = parse_context_tree(&json!({
            "contexts": [{"context": "tab-1", "url": null}]
        }))
        .expect_err("a null url must not be tolerated");
        assert!(
            error.to_string().contains("invalid type: null"),
            "unexpected error: {error}"
        );
    }

    #[test]
    fn a_result_without_a_contexts_array_is_a_protocol_error() {
        let error = parse_context_tree(&json!({"unexpected": true}))
            .expect_err("a result without contexts must fail");
        assert!(
            matches!(error, BidiError::ProtocolError { .. }),
            "unexpected error: {error:?}"
        );
    }

    fn discarded(method: &str) -> BidiError {
        BidiError::ProtocolError {
            method: method.to_string(),
            error: "no such frame".to_string(),
            message: "DiscardedBrowsingContextError: BrowsingContext does no longer exist"
                .to_string(),
        }
    }

    fn created(id: &str) -> CreateContextResult {
        CreateContextResult {
            context: id.to_string(),
        }
    }

    fn context(id: &str) -> ContextInfo {
        ContextInfo {
            context: id.to_string(),
            url: "about:blank".to_string(),
            user_context: None,
            original_opener: None,
            parent: None,
            children: Vec::new(),
        }
    }

    type TreeScript = Box<dyn FnMut() -> Result<Vec<ContextInfo>, BidiError>>;
    type ProbeScript = Box<dyn FnMut(&str) -> Result<(), BidiError>>;
    type CreateScript = Box<dyn FnMut() -> Result<String, BidiError>>;

    /// A startup whose protocol answers are scripted, so the decision loop can
    /// be driven through the sequences a real browser produces only rarely.
    struct Scripted {
        tree: TreeScript,
        probe: ProbeScript,
        create: CreateScript,
        probed: Vec<String>,
        reads: usize,
        created: usize,
    }

    impl Scripted {
        fn new(tree: Vec<ContextInfo>) -> Self {
            Self {
                tree: Box::new(move || Ok(tree.clone())),
                probe: Box::new(|_| Ok(())),
                create: Box::new(|| Ok("created-1".to_string())),
                probed: Vec::new(),
                reads: 0,
                created: 0,
            }
        }

        fn with_probe(
            mut self,
            probe: impl FnMut(&str) -> Result<(), BidiError> + 'static,
        ) -> Self {
            self.probe = Box::new(probe);
            self
        }

        fn with_create(
            mut self,
            create: impl FnMut() -> Result<String, BidiError> + 'static,
        ) -> Self {
            self.create = Box::new(create);
            self
        }
    }

    impl StartupOps for Scripted {
        async fn read_tree(
            &mut self,
            _timeout: std::time::Duration,
        ) -> Result<Vec<ContextInfo>, BidiError> {
            self.reads += 1;
            (self.tree)()
        }

        async fn probe(
            &mut self,
            context: &str,
            _timeout: std::time::Duration,
        ) -> Result<(), BidiError> {
            self.probed.push(context.to_string());
            (self.probe)(context)
        }

        async fn create(&mut self, _body: Value) -> Result<String, BidiError> {
            self.created += 1;
            (self.create)()
        }
    }

    fn protocol_error(error: &str, message: &str) -> BidiError {
        BidiError::ProtocolError {
            method: "script.evaluate".to_string(),
            error: error.to_string(),
            message: message.to_string(),
        }
    }

    /// The regression this loop exists for: Firefox keeps returning the dead
    /// startup tab at the top of the tree, and selecting "the first entry"
    /// again on every retry retried the same dead id until the budget ran out.
    #[tokio::test(start_paused = true)]
    async fn a_stale_first_entry_is_excluded_instead_of_selected_again() {
        let mut ops = Scripted::new(vec![context("dead"), context("live")]).with_probe(|id| {
            if id == "dead" {
                Err(discarded("script.evaluate"))
            } else {
                Ok(())
            }
        });
        let (context_id, _, _) = acquire_context(&mut ops, true).await.expect("a context");
        assert_eq!(context_id, "live");
        assert_eq!(
            ops.probed,
            vec!["dead".to_string(), "live".to_string()],
            "the dead id must be probed once and never selected again"
        );
        assert_eq!(ops.created, 0, "a live sibling means no replacement tab");
    }

    /// An empty tree is the documented create path, and a created tab that
    /// answers is used without a second create.
    #[tokio::test(start_paused = true)]
    async fn an_empty_tree_creates_one_replacement() {
        let mut ops = Scripted::new(Vec::new()).with_create(|| Ok("created-1".to_string()));
        let (context_id, _, _) = acquire_context(&mut ops, true).await.expect("a context");
        assert_eq!(context_id, "created-1");
        assert_eq!(ops.created, 1);
    }

    /// A browser that keeps discarding is bounded by the budget, not by a
    /// count: it keeps trying while time is left and then reports the last
    /// real error, never looping forever and never probing one id twice.
    #[tokio::test(start_paused = true)]
    async fn a_tree_of_dead_contexts_is_bounded() {
        let counter = std::cell::Cell::new(0);
        let mut ops = Scripted::new(vec![context("dead")])
            .with_probe(|_| Err(discarded("script.evaluate")))
            .with_create(move || {
                counter.set(counter.get() + 1);
                Ok(format!("created-{}", counter.get()))
            });
        let error = acquire_context(&mut ops, true)
            .await
            .expect_err("nothing usable");
        assert!(is_discarded_context(&error), "unexpected error: {error:?}");
        assert!(
            ops.created > 2,
            "the budget, not a count of two, bounds the recovery: {} creates",
            ops.created
        );
        let mut unique = ops.probed.clone();
        unique.sort();
        unique.dedup();
        assert_eq!(unique.len(), ops.probed.len(), "no id is probed twice");
    }

    /// A slow runner needs attempts, not a limit of two: with budget left, a
    /// third replacement that answers is used instead of giving up.
    #[tokio::test(start_paused = true)]
    async fn enough_budget_recovers_after_many_discards() {
        let counter = std::cell::Cell::new(0);
        let mut ops = Scripted::new(vec![context("dead")])
            .with_probe(|id| {
                if id == "created-3" {
                    Ok(())
                } else {
                    Err(discarded("script.evaluate"))
                }
            })
            .with_create(move || {
                counter.set(counter.get() + 1);
                Ok(format!("created-{}", counter.get()))
            });
        let (context_id, _, _) = acquire_context(&mut ops, true).await.expect("a context");
        assert_eq!(context_id, "created-3");
        assert_eq!(
            ops.created, 3,
            "two discards were not the end of the budget"
        );
    }

    /// A replacement the escalation created with `background: true` is
    /// reported as such, so a caller can bring it to the front before it
    /// navigates that tab for the first time.
    #[tokio::test(start_paused = true)]
    async fn an_escalated_background_tab_is_reported() {
        let counter = std::cell::Cell::new(0);
        let mut ops = Scripted::new(Vec::new()).with_create(move || {
            counter.set(counter.get() + 1);
            if counter.get() == 1 {
                Err(discarded("browsingContext.create"))
            } else {
                Ok("created-2".to_string())
            }
        });
        let (context_id, _, created_in_background) =
            acquire_context(&mut ops, true).await.expect("a context");
        assert_eq!(context_id, "created-2");
        assert!(
            created_in_background,
            "the second create is the escalated background tab"
        );
    }

    /// A context the tree already offered was not created by this startup, so
    /// nothing about it is reported as a background tab.
    #[tokio::test(start_paused = true)]
    async fn a_context_from_the_tree_is_not_a_background_tab() {
        let mut ops = Scripted::new(vec![context("existing")]);
        let (context_id, _, created_in_background) =
            acquire_context(&mut ops, true).await.expect("a context");
        assert_eq!(context_id, "existing");
        assert!(!created_in_background);
        assert_eq!(ops.created, 0);
    }

    /// A startup that ran out of its budget says so on the error, and the
    /// discard shape survives, so a caller can tell a browser worth replacing
    /// from a failure of its own. The attempts travel with it because a CI run
    /// has no tracing subscriber to print them.
    #[tokio::test(start_paused = true)]
    async fn a_spent_startup_budget_is_reported_on_the_error() {
        let mut ops = Scripted::new(vec![context("dead")])
            .with_probe(|_| Err(discarded("script.evaluate")))
            .with_create(|| Err(discarded("browsingContext.create")));
        let error = acquire_context(&mut ops, true)
            .await
            .expect_err("nothing usable");
        assert!(is_startup_exhausted(&error), "unexpected error: {error:?}");
        assert!(
            is_discarded_context(&error),
            "the discard shape must survive the summary: {error:?}"
        );
        let text = error.to_string();
        assert!(
            text.contains("probe-discarded") && text.contains("create-discarded"),
            "the attempts must travel with the error: {text}"
        );
    }

    /// A genuine protocol error is not a discard and is never retried.
    #[tokio::test(start_paused = true)]
    async fn a_non_discard_probe_error_is_returned_at_once() {
        let mut ops = Scripted::new(vec![context("closed")]).with_probe(|_| {
            Err(protocol_error(
                "no such frame",
                "BrowsingContext closed by the user",
            ))
        });
        let error = acquire_context(&mut ops, true)
            .await
            .expect_err("the error is genuine");
        assert!(!is_discarded_context(&error), "unexpected error: {error:?}");
        assert_eq!(ops.probed.len(), 1, "one probe, no retry");
        assert_eq!(ops.created, 0, "no replacement is minted for it");
    }

    /// Ids that change on every read cannot extend the loop past its step cap.
    #[tokio::test(start_paused = true)]
    async fn changing_ids_do_not_loop_forever() {
        let counter = std::cell::Cell::new(0);
        let mut ops = Scripted::new(Vec::new())
            .with_probe(|_| Err(discarded("script.evaluate")))
            .with_create(|| Ok(String::new()));
        ops.tree = Box::new(move || {
            counter.set(counter.get() + 1);
            Ok(vec![context(&format!("tab-{}", counter.get()))])
        });
        ops.create = Box::new(|| Err(discarded("browsingContext.create")));
        let error = acquire_context(&mut ops, true)
            .await
            .expect_err("nothing usable");
        assert!(is_discarded_context(&error), "unexpected error: {error:?}");
        assert!(
            ops.reads <= super::MAX_STARTUP_STEPS,
            "{} reads exceeds the step cap",
            ops.reads
        );
    }

    /// An attach must not touch the document at all: the first context is
    /// taken as it is, with no probe and no navigation, so an existing URL
    /// cannot change.
    #[tokio::test(start_paused = true)]
    async fn attach_takes_the_first_context_without_probing() {
        let mut ops = Scripted::new(vec![context("existing")])
            .with_probe(|_| panic!("an attach must never probe"));
        let (context_id, _, _) = acquire_context(&mut ops, false).await.expect("a context");
        assert_eq!(context_id, "existing");
        assert_eq!(ops.reads, 1);
        assert!(ops.probed.is_empty());
        assert_eq!(ops.created, 0);
    }

    /// A mixed tree is resolved to the first live entry in tree order.
    #[tokio::test(start_paused = true)]
    async fn a_mixed_tree_prefers_the_first_live_entry() {
        let mut ops = Scripted::new(vec![context("dead"), context("live-1"), context("live-2")])
            .with_probe(|id| {
                if id == "dead" {
                    Err(discarded("script.evaluate"))
                } else {
                    Ok(())
                }
            });
        let (context_id, _, _) = acquire_context(&mut ops, true).await.expect("a context");
        assert_eq!(context_id, "live-1");
        assert_eq!(ops.probed, vec!["dead".to_string(), "live-1".to_string()]);
    }

    /// A probe that times out is a slow browser, not a dead context: the same
    /// id is kept and re-probed instead of being excluded.
    #[tokio::test(start_paused = true)]
    async fn a_slow_probe_is_retried_rather_than_excluded() {
        let calls = std::cell::Cell::new(0);
        let mut ops = Scripted::new(vec![context("slow")]).with_probe(move |_| {
            calls.set(calls.get() + 1);
            if calls.get() < 3 {
                Err(BidiError::Timeout {
                    method: "script.evaluate".to_string(),
                    detail: String::new(),
                })
            } else {
                Ok(())
            }
        });
        let (context_id, _, _) = acquire_context(&mut ops, true).await.expect("a context");
        assert_eq!(context_id, "slow");
        assert_eq!(ops.probed, vec!["slow".to_string(); 3]);
        assert_eq!(ops.created, 0);
    }

    /// A genuine protocol error is the caller's to see, not a retry target.
    #[tokio::test(start_paused = true)]
    async fn a_genuine_protocol_error_is_propagated() {
        let mut ops = Scripted::new(vec![context("tab")])
            .with_probe(|_| Err(protocol_error("invalid argument", "type is not supported")));
        let error = acquire_context(&mut ops, true)
            .await
            .expect_err("a genuine error must fail the startup");
        assert!(
            matches!(error, BidiError::ProtocolError { ref error, .. } if error == "invalid argument"),
            "unexpected error: {error:?}"
        );
        assert_eq!(ops.created, 0);
    }

    #[test]
    fn a_discarded_context_is_the_only_retryable_error() {
        assert!(is_discarded_context(&discarded("browsingContext.create")));
        assert!(is_discarded_context(&discarded("browsingContext.getTree")));
        assert!(!is_discarded_context(&BidiError::Timeout {
            method: "browsingContext.create".to_string(),
            detail: String::new(),
        }));
        assert!(!is_discarded_context(&BidiError::ProtocolError {
            method: "browsingContext.create".to_string(),
            error: "invalid argument".to_string(),
            message: "type is not supported".to_string(),
        }));
        assert!(!is_discarded_context(&BidiError::ProtocolError {
            method: "browsingContext.create".to_string(),
            error: "no such frame".to_string(),
            message: "Browsing Context with id 4398bedc not found".to_string(),
        }));
    }

    #[tokio::test(start_paused = true)]
    async fn a_create_retries_once_when_the_context_was_discarded() {
        let started = tokio::time::Instant::now();
        let mut attempts = 0;
        let result = retry_on_discarded_context(CREATE_BUDGET, |_| {
            attempts += 1;
            let attempt = attempts;
            async move {
                if attempt == 1 {
                    Err(discarded("browsingContext.create"))
                } else {
                    Ok(created("ctx-2"))
                }
            }
        })
        .await;
        assert_eq!(result.expect("the retry creates the tab").context, "ctx-2");
        assert_eq!(attempts, 2, "exactly one retry");
        assert_eq!(
            started.elapsed(),
            std::time::Duration::from_millis(100),
            "the first pause is 100ms"
        );
    }

    #[tokio::test]
    async fn a_create_does_not_retry_another_error() {
        let mut attempts = 0;
        let error = retry_on_discarded_context(CREATE_BUDGET, |_| {
            attempts += 1;
            async {
                Err::<CreateContextResult, _>(BidiError::Timeout {
                    method: "browsingContext.create".to_string(),
                    detail: String::new(),
                })
            }
        })
        .await
        .expect_err("a timeout is not retried");
        assert!(matches!(error, BidiError::Timeout { .. }));
        assert_eq!(attempts, 1, "no retry for another error");
    }

    /// The error a closed reference context produces is `no such frame` with a
    /// not-found message and no discard marker. It is sent once: a blanket
    /// "retry any `no such frame`" would send it twice, and the live tests in
    /// `tests/discard_context.rs` cannot show that, because a re-sent call gets
    /// the same answer. This gate can.
    #[tokio::test]
    async fn a_no_such_frame_without_the_discard_marker_is_sent_once() {
        let mut sends = 0;
        let error = retry_on_discarded_context(CREATE_BUDGET, |_| {
            sends += 1;
            async {
                Err::<CreateContextResult, _>(BidiError::ProtocolError {
                    method: "browsingContext.create".to_string(),
                    error: "no such frame".to_string(),
                    message: "Browsing Context with id 4398bedc not found".to_string(),
                })
            }
        })
        .await
        .expect_err("a closed reference is reported");
        assert!(matches!(error, BidiError::ProtocolError { .. }));
        assert_eq!(
            sends, 1,
            "a closed context is gone, not discarded, so it is sent once"
        );
    }

    /// Exponential backoff starts at 100, 200, 400, 800, 1600, 3200ms and stops
    /// at the exact budget deadline, returning the real discard error.
    #[tokio::test(start_paused = true)]
    async fn a_no_such_frame_with_the_discard_marker_is_sent_until_the_budget_is_spent() {
        let started = tokio::time::Instant::now();
        let mut timestamps = Vec::new();
        let error = retry_on_discarded_context(CREATE_BUDGET, |_| {
            timestamps.push(started.elapsed());
            async { Err::<CreateContextResult, _>(discarded("browsingContext.create")) }
        })
        .await
        .expect_err("a browser that keeps discarding is reported");
        assert!(is_discarded_context(&error));
        assert_eq!(
            &timestamps[..7],
            &[
                std::time::Duration::from_millis(0),
                std::time::Duration::from_millis(100),
                std::time::Duration::from_millis(300),
                std::time::Duration::from_millis(700),
                std::time::Duration::from_millis(1500),
                std::time::Duration::from_millis(3100),
                std::time::Duration::from_millis(6300),
            ],
            "backoff must double 100, 200, 400, 800, 1600, 3200ms"
        );
        assert_eq!(started.elapsed(), CREATE_BUDGET);
    }

    /// Two discards in a row were observed in Windows CI, so the retry has to
    /// survive a discarded retry. The third send creates the tab.
    #[tokio::test(start_paused = true)]
    async fn two_discards_are_absorbed_and_the_third_send_creates_the_tab() {
        let started = tokio::time::Instant::now();
        let mut attempts = 0;
        let result = retry_on_discarded_context(CREATE_BUDGET, |_| {
            attempts += 1;
            let attempt = attempts;
            async move {
                if attempt < 3 {
                    Err(discarded("browsingContext.create"))
                } else {
                    Ok(created("ctx-3"))
                }
            }
        })
        .await;
        assert_eq!(
            result.expect("the third send creates the tab").context,
            "ctx-3"
        );
        assert_eq!(attempts, 3, "two discards are absorbed by the second retry");
        assert_eq!(started.elapsed(), std::time::Duration::from_millis(300));
    }

    /// A cold Windows runner can take more than the old 5s budget before
    /// `waitForCurrentWindowGlobal` succeeds (Mozilla Bug 1935104, CI run
    /// 49729051778). The shared loop absorbs discards across both `getTree`
    /// and `browsingContext.create` until the browser settles inside the
    /// startup budget.
    #[tokio::test(start_paused = true)]
    async fn startup_retry_absorbs_slow_get_tree_and_create_discards_past_five_seconds() {
        let started = tokio::time::Instant::now();
        let mut sends = 0;
        let result = retry_on_discarded_context(CREATE_BUDGET, |_| {
            sends += 1;
            let elapsed = started.elapsed();
            let attempt = sends;
            async move {
                if attempt == 1 {
                    Err(discarded("browsingContext.getTree"))
                } else if elapsed < std::time::Duration::from_secs(10) {
                    Err(discarded("browsingContext.create"))
                } else {
                    Ok(("ctx-settled".to_string(), None::<String>))
                }
            }
        })
        .await;
        assert_eq!(
            result.expect("a browser that settles inside STARTUP_TIMEOUT succeeds"),
            ("ctx-settled".to_string(), None)
        );
        assert!(started.elapsed() >= std::time::Duration::from_secs(10));
        assert!(started.elapsed() <= CREATE_BUDGET);
        assert!(sends > 6, "old 5s budget would have stopped at 6 sends");
    }

    /// On repeated `DiscardedBrowsingContextError` replies, creation escalates
    /// from a foreground `tab` to a background `tab` (skipping Gecko's 100ms
    /// `#waitForVisibilityState` IPC), and only then to a background `window`
    /// (which also stops consulting the broken initial `selectedTab`).
    #[test]
    fn create_payload_escalates_past_selected_tab_and_visibility_waits() {
        assert_eq!(
            create_body_for_attempt(0, "tab", None, None),
            json!({ "type": "tab" })
        );
        assert_eq!(
            create_body_for_attempt(1, "tab", None, None),
            json!({ "type": "tab", "background": true })
        );
        assert_eq!(
            create_body_for_attempt(2, "tab", None, None),
            json!({ "type": "window", "background": true })
        );
        assert_eq!(
            create_body_for_attempt(1, "tab", Some("uc-1"), None),
            json!({ "type": "tab", "background": true, "userContext": "uc-1" })
        );
        assert_eq!(
            create_body_for_attempt(1, "window", None, None),
            json!({ "type": "window", "background": true })
        );
        assert_eq!(
            create_body_for_attempt(0, "tab", None, Some("ref-1")),
            json!({ "type": "tab", "referenceContext": "ref-1" })
        );
    }

    /// The budget is what a browser that cannot create tabs meets: it is reported
    /// rather than looped, and the wait stays inside the budget.
    #[tokio::test(start_paused = true)]
    async fn the_budget_reports_the_discard_instead_of_looping() {
        let started = tokio::time::Instant::now();
        let mut attempts = 0;
        let error = retry_on_discarded_context(CREATE_BUDGET, |_| {
            attempts += 1;
            async { Err::<CreateContextResult, _>(discarded("browsingContext.create")) }
        })
        .await
        .expect_err("a browser that cannot create tabs fails the session");
        assert!(is_discarded_context(&error));
        assert!(
            attempts >= 10,
            "it retried across the startup budget, {attempts} sends"
        );
        assert!(started.elapsed() <= CREATE_BUDGET);
    }
}
