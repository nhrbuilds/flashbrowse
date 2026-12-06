//! The targeting tools: a locator for an element and a search in the tree.

use super::*;

/// A locator for the element of an action id.
pub(super) async fn call_locator(
    arguments: &Value,
    handle: &SessionHandle,
) -> Result<ToolResult, McpError> {
    let action_id = arg_u32(arguments, "action_id")?;
    let require_unique = arg_bool(arguments, "require_unique");
    let mut guard = handle.lock().await;
    let session = require_session(&mut guard)?;
    let locator = match if require_unique {
        session.locator_for_unique(action_id).await
    } else {
        session.locator_for(action_id).await
    } {
        Ok(locator) => locator,
        Err(error) => return Ok(ToolResult::error(error.to_string())),
    };
    let (role, name) = session
        .last_nodes()
        .iter()
        .find(|node| node.action_id == Some(action_id))
        .map(|node| (node.role.clone(), node.name.clone()))
        .unwrap_or_default();
    let json = serde_json::json!({
        "action_id": action_id,
        "role": role,
        "name": name,
        "locator": locator.locator,
        "unique": locator.unique,
        "match_count": locator.match_count,
    });
    Ok(ToolResult::text(
        serde_json::to_string(&json).map_err(|e| McpError::Internal(e.to_string()))?,
    ))
}

/// Search the current tree for text or a pattern.
pub(super) async fn call_find(
    arguments: &Value,
    handle: &SessionHandle,
) -> Result<ToolResult, McpError> {
    let query = arg_string(arguments, "query")?;
    if query.is_empty() {
        return Err(McpError::InvalidParams(
            "query must not be empty".to_string(),
        ));
    }
    let options = SearchOptions {
        query,
        regex: arg_bool(arguments, "regex"),
        role: arg_opt_string(arguments, "role"),
        limit: arguments
            .get("limit")
            .and_then(Value::as_u64)
            .unwrap_or(20)
            .min(200) as usize,
    };
    let mut guard = handle.lock().await;
    let session = require_session(&mut guard)?;
    let results = match session.find_in_tree(&options) {
        Ok(results) => results,
        Err(error) => return Ok(ToolResult::error(error.to_string())),
    };
    let hits: Vec<Value> = results
        .hits
        .iter()
        .map(|hit| {
            serde_json::json!({
                "action_id": hit.action_id,
                "role": hit.role,
                "name": hit.name,
                "depth": hit.depth,
            })
        })
        .collect();
    let json = serde_json::json!({
        "hits": hits,
        "total_matches": results.total_matches,
        "truncated": results.truncated,
    });
    Ok(ToolResult::text(
        serde_json::to_string(&json).map_err(|e| McpError::Internal(e.to_string()))?,
    ))
}
