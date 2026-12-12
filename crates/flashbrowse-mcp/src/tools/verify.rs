//! The verification tool: read-only checks of what the page shows.
//!
//! The tool never changes the page. It re-reads the page for every call, so
//! a tree the caller holds from an earlier moment cannot make a check pass.
//! The answer holds one verdict per check and no tree.

use super::*;

/// Read one target out of a check object.
///
/// The three ways of naming an element are mutually exclusive, exactly as
/// they are for an action.
fn check_target(check: &Args) -> Result<Target, McpError> {
    let action_id = arg_opt_u32(check, "action_id")?;
    arg_target(check, action_id)?.ok_or_else(|| {
        McpError::InvalidParams(
            "a check needs an action_id, a selector, or a role with a name".to_string(),
        )
    })
}

/// Read the expectation of a value check.
fn check_expectation(check: &Args) -> Result<ValueExpect, McpError> {
    if let Some(wanted) = arg_opt_string(check, "equals")? {
        return Ok(ValueExpect::Equals(wanted));
    }
    if let Some(wanted) = arg_opt_string(check, "contains")? {
        return Ok(ValueExpect::Contains(wanted));
    }
    match check.get("regex")? {
        None | Some(Value::Null) => {}
        Some(Value::String(pattern)) => return Ok(ValueExpect::Regex(pattern.clone())),
        Some(other) => {
            return Err(check.wrong_type("regex", "the pattern string for a value check", other))
        }
    }
    if arg_bool(check, "non_empty")? {
        return Ok(ValueExpect::NonEmpty);
    }
    Err(McpError::InvalidParams(
        "a value check needs one of 'equals', 'contains', 'non_empty' or 'regex'".to_string(),
    ))
}

/// Read one check out of the request.
fn parse_check(check: &Args) -> Result<VerifyCheck, McpError> {
    let kind = arg_opt_string(check, "kind")?
        .ok_or_else(|| McpError::InvalidParams("every check needs a 'kind'".to_string()))?;
    match kind.as_str() {
        "visible" => Ok(VerifyCheck::visible(check_target(check)?)),
        "text_visible" => {
            let text = arg_opt_string(check, "text")?.ok_or_else(|| {
                McpError::InvalidParams("a text_visible check needs 'text'".to_string())
            })?;
            if text.is_empty() {
                return Err(McpError::InvalidParams(
                    "a text_visible check needs 'text' that is not empty".to_string(),
                ));
            }
            let regex = match check.get("regex")? {
                None | Some(Value::Null) => false,
                Some(Value::Bool(flag)) => *flag,
                Some(other) => {
                    return Err(check.wrong_type(
                        "regex",
                        "a boolean for a text_visible check",
                        other,
                    ))
                }
            };
            Ok(VerifyCheck::text_visible(&text, regex))
        }
        "value" => Ok(VerifyCheck::value(
            check_target(check)?,
            check_expectation(check)?,
        )),
        other => Err(McpError::InvalidParams(format!(
            "unknown check kind '{other}'"
        ))),
    }
}

/// Run the checks of one call.
pub(super) async fn call_verify(
    arguments: &Args<'_>,
    handle: &SessionHandle,
) -> Result<ToolResult, McpError> {
    let raw = arguments
        .items("checks")?
        .ok_or_else(|| McpError::InvalidParams("missing required 'checks'".to_string()))?;
    if raw.is_empty() {
        return Err(McpError::InvalidParams(
            "'checks' must hold at least one check".to_string(),
        ));
    }
    let mut checks = Vec::with_capacity(raw.len());
    for check in &raw {
        checks.push(parse_check(check)?);
    }
    let mut guard = handle.lock().await;
    let session = require_session(&mut guard)?;
    let report = match session.verify(&checks).await {
        Ok(report) => report,
        Err(error) => return Ok(ToolResult::error(error.to_string())),
    };
    let outcomes: Vec<Value> = report
        .checks
        .iter()
        .map(|outcome| {
            let mut entry = serde_json::Map::new();
            entry.insert(
                "kind".to_string(),
                Value::String(outcome.kind.as_str().to_string()),
            );
            entry.insert("ok".to_string(), Value::Bool(outcome.ok));
            entry.insert("detail".to_string(), Value::String(outcome.detail.clone()));
            if let Some(in_viewport) = outcome.in_viewport {
                entry.insert("in_viewport".to_string(), Value::Bool(in_viewport));
            }
            if let Some(count) = outcome.match_count {
                entry.insert("match_count".to_string(), Value::from(count));
            }
            if let Some(value) = &outcome.value {
                entry.insert("value".to_string(), Value::String(value.clone()));
            }
            Value::Object(entry)
        })
        .collect();
    let json = serde_json::json!({
        "all_ok": report.all_ok,
        "checks": outcomes,
    });
    Ok(ToolResult::text(
        serde_json::to_string(&json).map_err(|e| McpError::Internal(e.to_string()))?,
    ))
}
