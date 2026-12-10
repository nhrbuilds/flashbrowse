//! The cookie and web storage tools.
//!
//! A cookie belongs to the browser context of the session, and a web
//! storage entry belongs to the origin of the current document. The answer
//! never carries a tree: it is the state of the storage, nothing else.

use super::*;

/// A sentence for a refused cookie or storage call.
///
/// The browser's protocol text can echo the value that was refused and is not
/// something a caller can act on, so the tool result names the operation and
/// says the browser refused it. The full text stays in the logs.
fn storage_error_text(operation: &str, error: &flashbrowse_core::CoreError) -> String {
    match error {
        flashbrowse_core::CoreError::Cdp(_) | flashbrowse_core::CoreError::Bidi(_) => {
            format!("the {operation} failed: the browser refused it")
        }
        other => other.to_string(),
    }
}

/// The same-site policy, as the browser spells it.
fn same_site_of(arguments: &Value) -> Result<Option<String>, McpError> {
    let Some(raw) = arguments.get("same_site").and_then(Value::as_str) else {
        return Ok(None);
    };
    match raw.to_ascii_lowercase().as_str() {
        "strict" => Ok(Some("strict".to_string())),
        "lax" => Ok(Some("lax".to_string())),
        "none" => Ok(Some("none".to_string())),
        other => Err(McpError::InvalidParams(format!(
            "'same_site' must be strict, lax or none, not {other:?}"
        ))),
    }
}

/// One cookie as a JSON object.
fn cookie_json(cookie: &CookieInfo) -> Value {
    let mut entry = serde_json::Map::new();
    entry.insert("name".into(), Value::String(cookie.name.clone()));
    entry.insert("value".into(), Value::String(cookie.value.clone()));
    entry.insert("domain".into(), Value::String(cookie.domain.clone()));
    entry.insert("path".into(), Value::String(cookie.path.clone()));
    entry.insert("secure".into(), Value::Bool(cookie.secure));
    entry.insert("http_only".into(), Value::Bool(cookie.http_only));
    if let Some(same_site) = cookie.same_site.as_ref() {
        entry.insert("same_site".into(), Value::String(same_site.clone()));
    }
    if let Some(expires) = cookie.expires {
        entry.insert("expires".into(), serde_json::json!(expires));
    }
    Value::Object(entry)
}

/// The list of cookies, as a JSON array.
fn cookies_json(cookies: &[CookieInfo]) -> Value {
    Value::Array(cookies.iter().map(cookie_json).collect())
}
/// Read the cookie operations of a call.
pub(super) async fn call_cookies(
    arguments: &Value,
    handle: &SessionHandle,
) -> Result<ToolResult, McpError> {
    let action = arg_string(arguments, "action")?;
    if !matches!(action.as_str(), "list" | "get" | "set" | "delete" | "clear") {
        return Err(McpError::InvalidParams(format!(
            "unknown cookie action {action:?}: use list, get, set, delete or clear"
        )));
    }
    let name = arg_opt_string(arguments, "name");
    let value = arg_opt_string(arguments, "value");
    let domain = arg_opt_string(arguments, "domain");
    let path = arg_opt_string(arguments, "path");
    let secure = arguments.get("secure").and_then(Value::as_bool);
    let http_only = arguments.get("http_only").and_then(Value::as_bool);
    let same_site = same_site_of(arguments)?;
    let expires = arguments.get("expires").and_then(Value::as_f64);
    let url = arg_opt_string(arguments, "url");
    if matches!(action.as_str(), "get" | "delete") && name.is_none() {
        return Err(McpError::InvalidParams(format!(
            "a cookie {action} needs a 'name'"
        )));
    }
    if action == "set" && (name.is_none() || value.is_none()) {
        return Err(McpError::InvalidParams(
            "a cookie set needs a 'name' and a 'value'".to_string(),
        ));
    }
    let mut guard = handle.lock().await;
    let session = require_session(&mut guard)?;
    let outcome: Result<Value, flashbrowse_core::CoreError> = async {
        match action.as_str() {
            "list" => {
                let cookies = session.cookies().await?;
                Ok(serde_json::json!({ "cookies": cookies_json(&cookies) }))
            }
            "get" => {
                let name = name.clone().unwrap_or_default();
                let cookie = session.cookie(&name).await?;
                Ok(serde_json::json!({
                    "cookie": cookie.as_ref().map(cookie_json),
                }))
            }
            "set" => {
                let spec = CookieSpec {
                    name: name.clone().unwrap_or_default(),
                    value: value.clone().unwrap_or_default(),
                    domain: domain.clone(),
                    path: path.clone(),
                    secure,
                    http_only,
                    same_site: same_site.clone(),
                    expires,
                    url: url.clone(),
                };
                session.set_cookie(&spec).await?;
                Ok(serde_json::json!({ "set": spec.name }))
            }
            "delete" => {
                let name = name.clone().unwrap_or_default();
                session.delete_cookie(&name).await?;
                Ok(serde_json::json!({ "deleted": name }))
            }
            _ => {
                session.clear_cookies().await?;
                Ok(serde_json::json!({ "cleared": true }))
            }
        }
    }
    .await;
    let json = match outcome {
        Ok(json) => json,
        Err(error) => {
            return Ok(ToolResult::error(storage_error_text(
                &format!("cookie {action}"),
                &error,
            )))
        }
    };
    Ok(ToolResult::text(
        serde_json::to_string(&json).map_err(|e| McpError::Internal(e.to_string()))?,
    ))
}

/// The web storage area of a call.
fn storage_area(arguments: &Value) -> Result<StorageArea, McpError> {
    let area = arg_string(arguments, "area")?;
    match area.as_str() {
        "local" => Ok(StorageArea::Local),
        "session" => Ok(StorageArea::Session),
        other => Err(McpError::InvalidParams(format!(
            "unknown storage area {other:?}: use local or session"
        ))),
    }
}

/// Read the web storage operations of a call.
pub(super) async fn call_web_storage(
    arguments: &Value,
    handle: &SessionHandle,
) -> Result<ToolResult, McpError> {
    let area = storage_area(arguments)?;
    let action = arg_string(arguments, "action")?;
    if !matches!(action.as_str(), "list" | "get" | "set" | "delete" | "clear") {
        return Err(McpError::InvalidParams(format!(
            "unknown web storage action {action:?}: use list, get, set, delete or clear"
        )));
    }
    let key = arg_opt_string(arguments, "key");
    let value = arg_opt_string(arguments, "value");
    if matches!(action.as_str(), "get" | "set" | "delete") && key.is_none() {
        return Err(McpError::InvalidParams(format!(
            "a web storage {action} needs a 'key'"
        )));
    }
    if action == "set" && value.is_none() {
        return Err(McpError::InvalidParams(
            "a web storage set needs a 'value'".to_string(),
        ));
    }
    let mut guard = handle.lock().await;
    let session = require_session(&mut guard)?;
    let outcome: Result<Value, flashbrowse_core::CoreError> = async {
        match action.as_str() {
            "list" => {
                let entries = session.web_storage(area).await?;
                let items: Vec<Value> = entries
                    .into_iter()
                    .map(|(key, value)| serde_json::json!({ "key": key, "value": value }))
                    .collect();
                Ok(serde_json::json!({ "entries": items }))
            }
            "get" => {
                let key = key.clone().unwrap_or_default();
                let stored = session.web_storage_get(area, &key).await?;
                Ok(serde_json::json!({ "key": key, "value": stored }))
            }
            "set" => {
                let key = key.clone().unwrap_or_default();
                let value = value.clone().unwrap_or_default();
                session.web_storage_set(area, &key, &value).await?;
                Ok(serde_json::json!({ "key": key, "value": value }))
            }
            "delete" => {
                let key = key.clone().unwrap_or_default();
                session.web_storage_delete(area, &key).await?;
                Ok(serde_json::json!({ "deleted": key }))
            }
            _ => {
                session.web_storage_clear(area).await?;
                Ok(serde_json::json!({ "cleared": true }))
            }
        }
    }
    .await;
    let json = match outcome {
        Ok(json) => json,
        Err(error) => {
            return Ok(ToolResult::error(storage_error_text(
                &format!("web storage {action}"),
                &error,
            )))
        }
    };
    Ok(ToolResult::text(
        serde_json::to_string(&json).map_err(|e| McpError::Internal(e.to_string()))?,
    ))
}
