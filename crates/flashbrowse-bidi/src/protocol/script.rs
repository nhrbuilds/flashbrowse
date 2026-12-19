//! WebDriver BiDi `script` domain and RemoteValue conversion.

use serde_json::{json, Map, Value};

use crate::error::BidiError;
use crate::transport::BidiClient;

#[derive(Debug, Clone)]
pub struct ScriptEvalResult {
    pub value: Value,
    pub shared_id: Option<String>,
}

/// Evaluate a JavaScript expression in a browsing context (`script.evaluate`).
pub async fn evaluate(
    client: &BidiClient,
    context: &str,
    expression: &str,
    await_promise: bool,
) -> Result<ScriptEvalResult, BidiError> {
    evaluate_with_timeout(
        client,
        context,
        expression,
        await_promise,
        crate::transport::CALL_TIMEOUT,
    )
    .await
}

/// Evaluate an expression with a custom timeout.
///
/// A probe that runs while a navigation has already timed out must not wait for
/// the same budget the navigation did, or the probe becomes a second timeout.
pub(crate) async fn evaluate_with_timeout(
    client: &BidiClient,
    context: &str,
    expression: &str,
    await_promise: bool,
    timeout: std::time::Duration,
) -> Result<ScriptEvalResult, BidiError> {
    let raw = client
        .send_with_timeout(
            "script.evaluate",
            json!({
                "expression": expression,
                "target": { "context": context },
                "awaitPromise": await_promise,
                "resultOwnership": "none",
            }),
            timeout,
        )
        .await?;
    parse_eval_response("script.evaluate", &raw)
}

/// Call a JavaScript function in a browsing context (`script.callFunction`).
pub async fn call_function(
    client: &BidiClient,
    context: &str,
    function_declaration: &str,
    arguments: Vec<Value>,
    await_promise: bool,
) -> Result<ScriptEvalResult, BidiError> {
    let raw = client
        .send(
            "script.callFunction",
            json!({
                "functionDeclaration": function_declaration,
                "arguments": arguments,
                "target": { "context": context },
                "awaitPromise": await_promise,
                "resultOwnership": "none",
            }),
        )
        .await?;
    parse_eval_response("script.callFunction", &raw)
}

/// Register a preload script (`script.addPreloadScript`) returning its id.
pub async fn add_preload_script(
    client: &BidiClient,
    function_declaration: &str,
    contexts: Option<&[&str]>,
) -> Result<String, BidiError> {
    add_preload_script_with_timeout(
        client,
        function_declaration,
        contexts,
        crate::transport::CALL_TIMEOUT,
    )
    .await
}

/// Register a preload script with a custom timeout.
pub async fn add_preload_script_with_timeout(
    client: &BidiClient,
    function_declaration: &str,
    contexts: Option<&[&str]>,
    timeout: std::time::Duration,
) -> Result<String, BidiError> {
    let mut params = Map::from_iter([(
        "functionDeclaration".into(),
        Value::String(function_declaration.to_string()),
    )]);
    if let Some(contexts) = contexts {
        params.insert("contexts".into(), json!(contexts));
    }
    let raw = client
        .send_with_timeout("script.addPreloadScript", Value::Object(params), timeout)
        .await?;
    // An empty id would later be sent straight back to
    // `script.removePreloadScript`, so treat a missing field as an error
    // instead of silently returning "".
    raw.get("script")
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty())
        .map(str::to_string)
        .ok_or_else(|| BidiError::ProtocolError {
            method: "script.addPreloadScript".to_string(),
            error: "invalid response".to_string(),
            message: "response did not contain a preload script id".to_string(),
        })
}

pub(crate) async fn remove_preload_script(
    client: &BidiClient,
    script_id: &str,
) -> Result<(), BidiError> {
    let _: Value = client
        .send("script.removePreloadScript", json!({ "script": script_id }))
        .await?;
    Ok(())
}

fn parse_eval_response(method: &str, raw: &Value) -> Result<ScriptEvalResult, BidiError> {
    let status = raw.get("type").and_then(Value::as_str).unwrap_or("");
    if status == "exception" {
        let details = raw
            .get("exceptionDetails")
            .and_then(|d| d.get("text"))
            .and_then(Value::as_str)
            .unwrap_or("JavaScript exception");
        return Err(BidiError::ProtocolError {
            method: method.to_string(),
            error: "javascript_exception".to_string(),
            message: details.to_string(),
        });
    }
    let result_rv = raw.get("result").unwrap_or(&Value::Null);
    let shared_id = result_rv
        .get("sharedId")
        .and_then(Value::as_str)
        .map(str::to_string);
    let value = remote_value_to_json(result_rv);
    Ok(ScriptEvalResult { value, shared_id })
}

/// Marker substituted for a value that exceeds the nesting limits below.
///
/// Never `null`: a silent `null` reads as "the page returned nothing", which is
/// the wrong conclusion for a value that was merely too deep to convert. This
/// mirrors the CDP accessibility precedent in `flashbrowse-cdp`.
const TRUNCATED_MARKER: &str = "[truncated: value nested deeper than the supported limit]";

/// Convert a WebDriver BiDi RemoteValue object into a plain `serde_json::Value`.
pub(crate) fn remote_value_to_json(rv: &Value) -> Value {
    const MAX_DEPTH: usize = 64;
    let mut truncated = false;
    let value = convert_rv(rv, 0, MAX_DEPTH, &mut truncated);
    if truncated {
        tracing::warn!(
            target: "flashbrowse_bidi::protocol::script",
            max_depth = MAX_DEPTH,
            "truncated a remote value nested deeper than the supported limit"
        );
    }
    value
}

fn convert_rv(rv: &Value, depth: usize, max_depth: usize, truncated: &mut bool) -> Value {
    if depth >= max_depth {
        *truncated = true;
        return Value::String(TRUNCATED_MARKER.to_string());
    }
    let Some(obj) = rv.as_object() else {
        return rv.clone();
    };
    let Some(kind) = obj.get("type").and_then(Value::as_str) else {
        return rv.clone();
    };
    let next_depth = depth.saturating_add(1);
    match kind {
        "undefined" | "null" => Value::Null,
        "string" => obj.get("value").cloned().unwrap_or(Value::Null),
        "boolean" => obj.get("value").cloned().unwrap_or(Value::Null),
        "number" => match obj.get("value") {
            Some(Value::Number(n)) => Value::Number(n.clone()),
            Some(Value::String(s)) => match s.as_str() {
                "NaN" | "Infinity" | "-Infinity" => Value::Null,
                "-0" => json!(0),
                other => other
                    .parse::<f64>()
                    .ok()
                    .and_then(serde_json::Number::from_f64)
                    .map(Value::Number)
                    .unwrap_or(Value::Null),
            },
            _ => Value::Null,
        },
        "bigint" => obj
            .get("value")
            .and_then(Value::as_str)
            .and_then(|s| s.parse::<i64>().ok())
            .map(Value::from)
            .unwrap_or_else(|| obj.get("value").cloned().unwrap_or(Value::Null)),
        "array" | "set" => {
            let items = obj
                .get("value")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .map(|item| convert_rv(item, next_depth, max_depth, &mut *truncated))
                        .collect()
                })
                .unwrap_or_default();
            Value::Array(items)
        }
        "object" | "map" => {
            let mut out = Map::new();
            if let Some(entries) = obj.get("value").and_then(Value::as_array) {
                for pair in entries {
                    let Some(pair_arr) = pair.as_array() else {
                        continue;
                    };
                    let (Some(k_rv), Some(v_rv)) = (pair_arr.first(), pair_arr.get(1)) else {
                        continue;
                    };
                    let key = match k_rv.as_str() {
                        Some(s) => s.to_string(),
                        None => match convert_rv(k_rv, next_depth, max_depth, &mut *truncated) {
                            Value::String(s) => s,
                            other => other.to_string(),
                        },
                    };
                    out.insert(
                        key,
                        convert_rv(v_rv, next_depth, max_depth, &mut *truncated),
                    );
                }
            }
            Value::Object(out)
        }
        "date" => obj.get("value").cloned().unwrap_or(Value::Null),
        "regexp" => obj
            .get("value")
            .and_then(|v| v.get("pattern"))
            .cloned()
            .unwrap_or(Value::Null),
        "node" => {
            let mut out = Map::new();
            if let Some(sid) = obj.get("sharedId") {
                out.insert("sharedId".into(), sid.clone());
            }
            if let Some(val) = obj.get("value") {
                // This arm clones the payload verbatim, so it used to bypass the
                // depth guard above entirely.
                if crate::transport::validate_json_depth(val).is_err() {
                    *truncated = true;
                    out.insert("value".into(), Value::String(TRUNCATED_MARKER.to_string()));
                } else {
                    out.insert("value".into(), val.clone());
                }
            }
            Value::Object(out)
        }
        _ => obj.get("value").cloned().unwrap_or(Value::Null),
    }
}

#[cfg(test)]
mod tests {
    use super::remote_value_to_json;
    use serde_json::json;

    #[test]
    fn converts_nested_remote_values() {
        let rv = json!({
            "type": "object",
            "value": [
                ["title", {"type": "string", "value": "Hello"}],
                ["count", {"type": "number", "value": 42}],
                ["negZero", {"type": "number", "value": "-0"}],
                ["tags", {"type": "array", "value": [{"type": "string", "value": "a"}, {"type": "boolean", "value": true}]}],
                ["missing", {"type": "undefined"}]
            ]
        });
        assert_eq!(
            remote_value_to_json(&rv),
            json!({
                "title": "Hello",
                "count": 42,
                "negZero": 0,
                "tags": ["a", true],
                "missing": null
            })
        );
    }

    #[test]
    fn deep_values_are_truncated_with_a_visible_marker() {
        // 70 nested arrays: past the 64-level guard.
        let mut rv = json!({ "type": "string", "value": "leaf" });
        for _ in 0..70 {
            rv = json!({ "type": "array", "value": [rv] });
        }
        let out = remote_value_to_json(&rv);
        let mut current = &out;
        while let Some(first) = current.as_array().and_then(|items| items.first()) {
            current = first;
        }
        let marker = current
            .as_str()
            .expect("the truncated level must be a marker string, not null");
        assert!(
            marker.contains("truncated"),
            "a value past the depth limit must be marked: {marker}"
        );
    }

    #[test]
    fn a_node_value_past_the_json_depth_limit_is_marked() {
        // The `node` arm clones its payload verbatim, so it needs the transport
        // depth check or a deep node value bypasses the guard entirely.
        let mut deep = json!("leaf");
        for _ in 0..200 {
            deep = json!({ "nested": deep });
        }
        let rv = json!({ "type": "node", "sharedId": "abc", "value": deep });
        let out = remote_value_to_json(&rv);
        let value = out.get("value").expect("node value");
        assert!(
            value
                .as_str()
                .is_some_and(|text| text.contains("truncated")),
            "a node value past the JSON depth limit must be marked: {value}"
        );
        assert_eq!(
            out.get("sharedId").and_then(|sid| sid.as_str()),
            Some("abc")
        );
    }
}
