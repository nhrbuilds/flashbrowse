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
    loop {
        attempt = attempt.saturating_add(1);
        match client
            .send_with_timeout("browsingContext.navigate", params.clone(), timeout)
            .await
        {
            Ok(value) => return Ok(serde_json::from_value(value)?),
            Err(BidiError::Timeout { method }) if method == "browsingContext.navigate" => {
                if let Some(result) = accept_committed_document(client, context, url).await {
                    tracing::warn!(
                        url,
                        "the load event was still pending when the navigation timed out;                          the document committed and its frames settled"
                    );
                    return Ok(result);
                }
                if attempt == 2 {
                    return Err(BidiError::Timeout { method });
                }
                // The first navigation of a cold browser can outlast the budget
                // on a loaded machine, and the browser is warm by the time it is
                // retried. One retry covers that case.
                tracing::warn!(
                    url,
                    "navigation timed out; retrying once on the warm browser"
                );
            }
            Err(error) => return Err(error),
        }
    }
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

/// The first pause before creating the context again. Each further pause doubles,
/// so the waits are 100ms, 200ms, 400ms, 800ms and so on.
const CREATE_RETRY_DELAY: std::time::Duration = std::time::Duration::from_millis(100);

/// How long a tab creation keeps retrying while Firefox reports that the context
/// it would have used was discarded.
///
/// Counting attempts is the wrong bound for a browser that is still starting:
/// Windows CI discarded three creations in a row on a cold, loaded runner (run
/// 49141341350) after 100ms pauses, because the browser needed seconds to settle
/// rather than more tries. The budget is spent in doubling pauses, and once it
/// is gone the discard is reported exactly as it was before.
const CREATE_BUDGET: std::time::Duration = std::time::Duration::from_secs(5);

/// True when the only thing wrong is that Firefox no longer has the browsing
/// context it would create the new tab against.
///
/// The error arrives as `no such frame` with a `DiscardedBrowsingContext`
/// message, and it is nobody's fault: no caller names a reference context, so
/// the context that went away is Firefox's own default one. A retry is for
/// exactly this case and nothing else, so a `no such frame` without the
/// discard, a timeout or an invalid argument still fails as it did before.
fn is_discarded_context(error: &BidiError) -> bool {
    matches!(
        error,
        BidiError::ProtocolError { error, message, .. }
            if error == "no such frame" && message.contains("DiscardedBrowsingContext")
    )
}

/// Create a context, retrying while Firefox reports it discarded the one it
/// would have used, until `CREATE_BUDGET` is spent.
///
/// A count is the wrong bound: three discards in a row arrived on a cold Windows
/// runner even though the pause between attempts was already one. Time is what
/// the browser needs, so the pauses double and the budget decides when to stop.
/// Nothing else retries, and there is no reference context to re-read between
/// attempts: no caller names one, so the context Firefox lost is its own default
/// one and a fresh create is the only request that can work.
async fn create_with_retry<F, Fut>(mut send: F) -> Result<CreateContextResult, BidiError>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Result<CreateContextResult, BidiError>>,
{
    let started = tokio::time::Instant::now();
    let mut pause = CREATE_RETRY_DELAY;
    loop {
        match send().await {
            Ok(result) => return Ok(result),
            Err(error) if is_discarded_context(&error) => {
                if started.elapsed().saturating_add(pause) > CREATE_BUDGET {
                    return Err(error);
                }
                tracing::warn!(
                    target: "flashbrowse_bidi::protocol::browsing_context",
                    %error,
                    pause_ms = pause.as_millis(),
                    "Firefox discarded the browsing context a new tab is created against; retrying"
                );
                tokio::time::sleep(pause).await;
                pause = pause.saturating_mul(2);
            }
            Err(error) => return Err(error),
        }
    }
}

pub async fn create(
    client: &BidiClient,
    context_type: &str,
    user_context: Option<&str>,
    reference_context: Option<&str>,
) -> Result<String, BidiError> {
    let mut params = serde_json::Map::from_iter([("type".into(), json!(context_type))]);
    if let Some(uc) = user_context {
        params.insert("userContext".into(), json!(uc));
    }
    if let Some(rc) = reference_context {
        params.insert("referenceContext".into(), json!(rc));
    }
    let body = Value::Object(params);
    let resp = create_with_retry(|| {
        client.send_typed::<Value, CreateContextResult>("browsingContext.create", &body)
    })
    .await?;
    Ok(resp.context)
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
        create_with_retry, is_discarded_context, parse_context_tree, BidiError,
        CreateContextResult, CREATE_BUDGET,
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

    fn discarded() -> BidiError {
        BidiError::ProtocolError {
            method: "browsingContext.create".to_string(),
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

    #[test]
    fn a_discarded_context_is_the_only_retryable_error() {
        assert!(is_discarded_context(&discarded()));
        assert!(!is_discarded_context(&BidiError::Timeout {
            method: "browsingContext.create".to_string()
        }));
        assert!(!is_discarded_context(&BidiError::ProtocolError {
            method: "browsingContext.create".to_string(),
            error: "invalid argument".to_string(),
            message: "type is not supported".to_string(),
        }));
        assert!(!is_discarded_context(&BidiError::ProtocolError {
            method: "browsingContext.create".to_string(),
            error: "no such frame".to_string(),
            message: "no such frame".to_string(),
        }));
    }

    #[tokio::test(start_paused = true)]
    async fn a_create_retries_once_when_the_context_was_discarded() {
        let started = tokio::time::Instant::now();
        let mut attempts = 0;
        let result = create_with_retry(|| {
            attempts += 1;
            let attempt = attempts;
            async move {
                if attempt == 1 {
                    Err(discarded())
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
        let error = create_with_retry(|| {
            attempts += 1;
            async {
                Err(BidiError::Timeout {
                    method: "browsingContext.create".to_string(),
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
        let error = create_with_retry(|| {
            sends += 1;
            async {
                Err(BidiError::ProtocolError {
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

    /// The marker is what buys the further sends, and the budget is what ends
    /// them: a browser that keeps discarding is reported once the pauses 100,
    /// 200, 400, 800 and 1600 have been spent.
    #[tokio::test(start_paused = true)]
    async fn a_no_such_frame_with_the_discard_marker_is_sent_until_the_budget_is_spent() {
        let started = tokio::time::Instant::now();
        let mut sends = 0;
        let error = create_with_retry(|| {
            sends += 1;
            async { Err(discarded()) }
        })
        .await
        .expect_err("a browser that keeps discarding is reported");
        assert!(is_discarded_context(&error));
        assert_eq!(
            sends, 6,
            "one send, then one per pause that fits the budget"
        );
        assert_eq!(started.elapsed(), std::time::Duration::from_millis(3100));
        assert!(started.elapsed() <= CREATE_BUDGET);
    }

    /// Two discards in a row were observed in Windows CI, so the retry has to
    /// survive a discarded retry. The third send creates the tab.
    #[tokio::test(start_paused = true)]
    async fn two_discards_are_absorbed_and_the_third_send_creates_the_tab() {
        let started = tokio::time::Instant::now();
        let mut attempts = 0;
        let result = create_with_retry(|| {
            attempts += 1;
            let attempt = attempts;
            async move {
                if attempt < 3 {
                    Err(discarded())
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

    /// The bound is what a browser that cannot create tabs meets: it is reported
    /// rather than looped.
    /// Three discards arrived on a cold Windows runner (run 49141341350), which
    /// is what makes a pause long enough a matter of time rather than count: a
    /// browser that needs about a second to settle still creates the tab.
    #[tokio::test(start_paused = true)]
    async fn a_browser_that_settles_within_a_second_creates_the_tab() {
        let started = tokio::time::Instant::now();
        let mut sends = 0;
        let result = create_with_retry(|| {
            sends += 1;
            let settled = tokio::time::Instant::now().duration_since(started)
                >= std::time::Duration::from_secs(1);
            async move {
                if settled {
                    Ok(created("ctx-settled"))
                } else {
                    Err(discarded())
                }
            }
        })
        .await;
        assert_eq!(
            result
                .expect("a browser that settles is not reported")
                .context,
            "ctx-settled"
        );
        assert!(started.elapsed() <= CREATE_BUDGET);
        assert!(sends > 3, "the count bound of three would have failed here");
    }

    /// The budget is what a browser that cannot create tabs meets: it is reported
    /// rather than looped, and the wait stays inside the budget.
    #[tokio::test(start_paused = true)]
    async fn the_budget_reports_the_discard_instead_of_looping() {
        let started = tokio::time::Instant::now();
        let mut attempts = 0;
        let error = create_with_retry(|| {
            attempts += 1;
            async { Err(discarded()) }
        })
        .await
        .expect_err("a browser that cannot create tabs fails the session");
        assert!(is_discarded_context(&error));
        assert!(attempts >= 3, "it retried, {attempts} sends");
        assert!(started.elapsed() <= CREATE_BUDGET);
    }
}
