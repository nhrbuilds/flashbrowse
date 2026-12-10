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
    let params = json!({
        "context": context,
        "url": url,
        "wait": wait,
    });
    let timeout = CALL_TIMEOUT.max(NAVIGATE_TIMEOUT);
    let value = match client
        .send_with_timeout("browsingContext.navigate", params.clone(), timeout)
        .await
    {
        Ok(value) => value,
        // The first navigation of a cold browser can outlast the budget on a
        // loaded machine, and the browser is warm by the time it is retried.
        // One retry covers that case; a second timeout is reported as before,
        // so a page that genuinely never loads still fails with the same error.
        Err(BidiError::Timeout { method }) if method == "browsingContext.navigate" => {
            tracing::warn!(
                url,
                "navigation timed out; retrying once on the warm browser"
            );
            client
                .send_with_timeout("browsingContext.navigate", params, timeout)
                .await?
        }
        Err(error) => return Err(error),
    };
    Ok(serde_json::from_value(value)?)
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
    let resp: CreateContextResult = client
        .send_typed("browsingContext.create", &Value::Object(params))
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
    use super::{parse_context_tree, BidiError};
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
}
