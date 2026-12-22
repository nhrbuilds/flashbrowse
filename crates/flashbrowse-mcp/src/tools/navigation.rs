use super::*;
use flashbrowse_core::observability_session::{
    body_fetch_refusal, refused_browser_owned_header, refused_header_message,
};
use flashbrowse_core::url_norm::ALLOW_FILE_ENV;

/// The largest `network_idle_ms` the wait tool accepts.
///
/// The outer `tools/call` budget is 120 s, so a larger promise could never
/// be honored; the cap composes with the 30 s `timeout_ms` and the
/// navigation that may already have run.
pub(super) const NETWORK_IDLE_MS_CAP: u64 = 90_000;

pub(super) async fn call_navigate(
    arguments: &Args<'_>,
    handle: &SessionHandle,
) -> Result<ToolResult, McpError> {
    let action = arg_string(arguments, "action")?;
    let ignore_cache = arg_bool(arguments, "ignore_cache")?;
    // The cache is bypassed on a reload only: a history navigation has no
    // cache decision this build can make. The key used to be accepted and
    // ignored, which reads as "the reload you asked for happened".
    if ignore_cache && action != "reload" {
        return Ok(ToolResult::error(format!(
            "ignore_cache applies to action=reload only, and the action here is '{action}'. Nothing was done."
        )));
    }
    let options = arg_snapshot_options(arguments)?;
    let mut guard = handle.lock().await;
    let session = require_session(&mut guard)?;
    session.set_snapshot_options(options);
    // Validate the scope before navigating. Ids do not survive a navigation, so
    // a target checked only afterwards reports failure for a navigation that
    // already happened, and an agent retries it.
    if let Some(refusal) = refuse_unknown_scope(session, options) {
        return Ok(refusal);
    }
    let res = match action.as_str() {
        "back" => session.back().await,
        "forward" => session.forward().await,
        "reload" => session.reload(ignore_cache).await,
        other => {
            return Err(McpError::InvalidParams(format!(
                "unknown navigate action '{other}' (expected back|forward|reload)"
            )));
        }
    };
    match res {
        Ok(tree) => {
            let meta = session.snapshot_meta();
            Ok(tree_result(tree, meta, options))
        }
        Err(e) => Ok(ToolResult::error(e.to_string())),
    }
}

pub(super) async fn call_wait_for(
    arguments: &Args<'_>,
    handle: &SessionHandle,
) -> Result<ToolResult, McpError> {
    let text = arg_opt_string(arguments, "text")?;
    let selector = arg_opt_string(arguments, "selector")?;
    let url = arg_opt_string(arguments, "url")?;
    let network_idle_ms = arg_opt_u64(arguments, "network_idle_ms")?;
    let timeout_ms = arg_opt_u64(arguments, "timeout_ms")?.unwrap_or(10_000);

    let provided = [
        text.is_some(),
        selector.is_some(),
        url.is_some(),
        network_idle_ms.is_some(),
    ]
    .into_iter()
    .filter(|present| *present)
    .count();
    if provided != 1 {
        return Err(McpError::InvalidParams(
            "browser_wait_for requires exactly one of: text, selector, url, network_idle_ms"
                .to_string(),
        ));
    }
    if let Some(ms) = network_idle_ms {
        if ms > NETWORK_IDLE_MS_CAP {
            // The outer tools/call budget is 120 s; a larger promise used to
            // pass schema validation and then die as a transport timeout
            // with the browser contexts preserved and nothing waited for.
            return Err(McpError::InvalidParams(format!(
                "network_idle_ms {ms} exceeds the {NETWORK_IDLE_MS_CAP} ms cap; the outer tools/call budget is 120 s and could not honor more"
            )));
        }
    }
    let condition = if let Some(t) = text {
        WaitCondition::Text(t)
    } else if let Some(s) = selector {
        WaitCondition::Selector(s)
    } else if let Some(u) = url {
        WaitCondition::UrlContains(u)
    } else {
        WaitCondition::NetworkIdle {
            quiet_ms: network_idle_ms.unwrap_or(200),
        }
    };

    let options = arg_snapshot_options(arguments)?;
    let mut guard = handle.lock().await;
    let session = require_session(&mut guard)?;
    session.set_snapshot_options(options);
    if let Some(refusal) = refuse_unknown_scope(session, options) {
        return Ok(refusal);
    }
    let waited = session.wait_for(condition, timeout_ms).await;
    let meta = session.snapshot_meta();
    match waited {
        Ok(tree) => Ok(tree_result(tree, meta, options)),
        Err(e) => Ok(ToolResult::error(e.to_string())),
    }
}

pub(super) async fn call_console(
    arguments: &Args<'_>,
    handle: &SessionHandle,
) -> Result<ToolResult, McpError> {
    let action = arg_opt_string(arguments, "action")?.unwrap_or_else(|| "list".to_string());
    let level = arg_opt_string(arguments, "level")?;
    let mut guard = handle.lock().await;
    let session = require_session(&mut guard)?;
    match action.as_str() {
        "list" => {
            let entries = session.console_entries(level.as_deref());
            let dropped = session.console_dropped();
            let json =
                serde_json::to_string(&entries).map_err(|e| McpError::Internal(e.to_string()))?;
            // The console log keeps the last entries, so a caller that reads
            // a full log has to be told that earlier entries were left out.
            // The notice is a second content block, so the JSON stays
            // parseable on its own.
            let mut result = ToolResult::text(json);
            if dropped > 0 {
                result.content.push(serde_json::json!({
                    "type": "text",
                    "text": format!(
                        "[flashbrowse: {dropped} older console entries were dropped; the log keeps the last 200]"
                    )
                }));
            }
            Ok(result)
        }
        "clear" => {
            session.clear_console();
            Ok(ToolResult::text("console cleared".to_string()))
        }
        other => Err(McpError::InvalidParams(format!(
            "unknown console action '{other}' (expected list|clear)"
        ))),
    }
}

pub(super) async fn call_network(
    arguments: &Args<'_>,
    handle: &SessionHandle,
) -> Result<ToolResult, McpError> {
    let action = arg_opt_string(arguments, "action")?.unwrap_or_else(|| "list".to_string());
    let mut guard = handle.lock().await;
    let session = require_session(&mut guard)?;
    match action.as_str() {
        "list" => {
            let failed_only = arg_bool(arguments, "failed_only")?;
            let entries = session.network_entries(failed_only);
            let json =
                serde_json::to_string(&entries).map_err(|e| McpError::Internal(e.to_string()))?;
            Ok(ToolResult::text(json))
        }
        "body" => {
            let request_id = arg_string(arguments, "request_id")?;
            // The network log decides whether the body can be fetched at all,
            // so an id that is unknown or that carries no body fails with an
            // error that names the id instead of a raw protocol error.
            let entries = session.network_entries(false);
            if let Some(refusal) = body_fetch_refusal(&entries, &request_id) {
                return Ok(ToolResult::error(refusal));
            }
            match session.network_response_body(&request_id).await {
                Ok(body) => Ok(ToolResult::text(body)),
                Err(e) => Ok(ToolResult::error(e.to_string())),
            }
        }
        "clear" => {
            session.clear_network();
            Ok(ToolResult::text("network log cleared".to_string()))
        }
        "set_headers" => {
            let obj = arguments.map("headers")?.ok_or_else(|| {
                McpError::InvalidParams("set_headers requires 'headers' object".to_string())
            })?;
            let mut map = std::collections::HashMap::with_capacity(obj.len());
            for (k, v) in obj {
                let s = v.as_str().ok_or_else(|| {
                    McpError::InvalidParams(format!("header '{k}' value must be a string"))
                })?;
                if k.is_empty()
                    || !k.is_ascii()
                    || k.bytes().any(|b| b.is_ascii_control() || b == b':')
                {
                    return Err(McpError::InvalidParams(format!(
                        "header name '{k}' must be non-empty ASCII without control characters or ':'"
                    )));
                }
                if !s.is_ascii() || s.bytes().any(|b| b.is_ascii_control()) {
                    return Err(McpError::InvalidParams(format!(
                        "header '{k}' value must be ASCII without control characters"
                    )));
                }
                // A header the browser owns is refused before it is sent, so
                // the caller learns that the header cannot be set instead of
                // seeing a request that never carried it.
                if let Some(canonical) = refused_browser_owned_header(k) {
                    return Ok(ToolResult::error(refused_header_message(canonical)));
                }
                map.insert(k.clone(), s.to_string());
            }
            match session.set_extra_headers(map).await {
                Ok(()) => Ok(ToolResult::text("extra headers updated".to_string())),
                Err(e) => Ok(ToolResult::error(e.to_string())),
            }
        }
        other => Err(McpError::InvalidParams(format!(
            "unknown network action '{other}' (expected list|body|clear|set_headers)"
        ))),
    }
}

pub(super) async fn call_route(
    arguments: &Args<'_>,
    handle: &SessionHandle,
) -> Result<ToolResult, McpError> {
    let action = arg_opt_string(arguments, "action")?.unwrap_or_else(|| "list".to_string());
    let mut guard = handle.lock().await;
    let session = require_session(&mut guard)?;
    match action.as_str() {
        "add" => {
            let url_pattern = arg_string(arguments, "url_pattern")?;
            if url_pattern.trim().is_empty() {
                return Err(McpError::InvalidParams(
                    "url_pattern must not be empty".to_string(),
                ));
            }
            let status = match arg_opt_u64(arguments, "status")? {
                None => 200,
                Some(n) => u16::try_from(n)
                    .ok()
                    .filter(|code| (100..=599).contains(code))
                    .ok_or_else(|| {
                        McpError::InvalidParams(format!(
                            "route 'status' must be an HTTP status integer in 100..=599, got {n}"
                        ))
                    })?,
            };
            let content_type = arg_opt_string(arguments, "content_type")?
                .unwrap_or_else(|| "application/json".to_string());
            let content_type = content_type.trim().to_string();
            if content_type.is_empty()
                || !content_type.is_ascii()
                || content_type.bytes().any(|b| b.is_ascii_control())
            {
                return Err(McpError::InvalidParams(
                    "route 'content_type' must be non-empty ASCII without control characters"
                        .to_string(),
                ));
            }
            let body = arg_opt_string(arguments, "body")?.unwrap_or_default();
            let abort = arg_bool(arguments, "abort")?;
            let rule = RouteRule {
                url_pattern,
                status,
                content_type,
                body,
                abort,
            };
            match session.add_route(rule).await {
                Ok(()) => Ok(ToolResult::text("route rule added".to_string())),
                Err(e) => Ok(ToolResult::error(e.to_string())),
            }
        }
        "list" => {
            let rules = session.list_routes();
            let json =
                serde_json::to_string(&rules).map_err(|e| McpError::Internal(e.to_string()))?;
            Ok(ToolResult::text(json))
        }
        "clear" => match session.clear_routes().await {
            Ok(()) => Ok(ToolResult::text("routes cleared".to_string())),
            Err(e) => Ok(ToolResult::error(e.to_string())),
        },
        other => Err(McpError::InvalidParams(format!(
            "unknown route action '{other}' (expected add|list|clear)"
        ))),
    }
}

pub(super) async fn call_contexts(
    arguments: &Args<'_>,
    handle: &SessionHandle,
    default_config: &EngineSessionConfig,
) -> Result<ToolResult, McpError> {
    let action = arg_opt_string(arguments, "action")?.unwrap_or_else(|| "list".to_string());
    match action.as_str() {
        "list" => {
            let guard = handle.lock().await;
            let mut items: Vec<Value> = guard
                .sessions
                .iter()
                .map(|(name, sess)| {
                    serde_json::json!({
                        "name": name,
                        "active": name == guard.active_name(),
                        "url": sess.current_url(),
                        "browser_context_id": sess.browser_context_id(),
                    })
                })
                .collect();
            items.sort_by(|a, b| a["name"].as_str().cmp(&b["name"].as_str()));
            let json =
                serde_json::to_string(&items).map_err(|e| McpError::Internal(e.to_string()))?;
            Ok(ToolResult::text(json))
        }
        "create" => {
            let name = arg_string(arguments, "name")?;
            if name.trim().is_empty() || name == "default" {
                return Err(McpError::InvalidParams(
                    "context name must be non-empty and not 'default'".to_string(),
                ));
            }
            let mut guard = handle.lock().await;
            if guard.sessions.contains_key(&name) {
                return Ok(ToolResult::error(format!(
                    "browser context '{name}' already exists"
                )));
            }
            if !guard.sessions.contains_key("default") {
                let fresh = EngineSession::launch(default_config.clone())
                    .await
                    .map_err(|e| McpError::Internal(e.to_string()))?;
                guard.sessions.insert("default".to_string(), fresh);
            }
            let Some(default_sess) = guard.sessions.get("default") else {
                return Err(McpError::Internal(
                    "default browser session was not created".to_string(),
                ));
            };
            let sess = default_sess
                .create_isolated_context(default_config)
                .await
                .map_err(|e| McpError::Internal(e.to_string()))?;
            guard.sessions.insert(name.clone(), sess);
            guard.active = name.clone();
            Ok(ToolResult::text(format!(
                "created and selected browser context '{name}'"
            )))
        }
        "select" => {
            let name = arg_string(arguments, "name")?;
            let mut guard = handle.lock().await;
            if !guard.sessions.contains_key(&name) {
                return Ok(ToolResult::error(format!(
                    "unknown browser context '{name}'"
                )));
            }
            guard.active = name.clone();
            let tree = guard
                .sessions
                .get(&name)
                .map(|s| s.last_tree().to_string())
                .unwrap_or_default();
            Ok(ToolResult::text(if tree.is_empty() {
                format!("selected browser context '{name}'")
            } else {
                tree
            }))
        }
        "close" => {
            let name = arg_string(arguments, "name")?;
            if name == "default" {
                return Ok(ToolResult::error(
                    "cannot close the 'default' browser context".to_string(),
                ));
            }
            let mut guard = handle.lock().await;
            let Some(sess) = guard.sessions.remove(&name) else {
                return Ok(ToolResult::error(format!(
                    "unknown browser context '{name}'"
                )));
            };
            if guard.active == name {
                guard.active = "default".to_string();
            }
            if let Err(error) = sess.close_isolated_context().await {
                return Ok(ToolResult::error(format!(
                    "failed to close browser context '{name}': {error}"
                )));
            }
            Ok(ToolResult::text(format!("closed browser context '{name}'")))
        }
        other => Err(McpError::InvalidParams(format!(
            "unknown contexts action '{other}' (expected list|create|select|close)"
        ))),
    }
}

/// The media feature values the tool accepts.
/// The keys `browser_emulate` understands.
///
/// A key the tool does not know is refused instead of ignored: a caller that
/// misspelled a knob was told the emulation was updated while nothing changed.
const EMULATE_KEYS: &[&str] = &[
    "viewport",
    "timezone",
    "locale",
    "geolocation",
    "permissions",
    "color_scheme",
    "reduced_motion",
    "forced_colors",
    "offline",
    "touch",
    "max_touch_points",
    "reset",
];

/// Refuse a key `browser_emulate` does not know.
fn refuse_unknown_emulate_keys(arguments: &Args) -> Result<(), McpError> {
    for key in arguments.sent_keys() {
        if !EMULATE_KEYS.contains(&key.as_str()) {
            return Err(McpError::InvalidParams(format!(
                "unknown key '{key}': browser_emulate takes {}",
                EMULATE_KEYS.join(", ")
            )));
        }
    }
    Ok(())
}

/// A readable message for a permission grant the browser refused.
///
/// The raw protocol text is never surfaced: it is not something a caller can
/// act on, and it can echo back what was refused. The sentence names the
/// grant and the origin; the full text stays in the logs.
fn permission_error_text(_raw: &str, origin: Option<&str>, grants: &[String]) -> String {
    let target = origin.unwrap_or("the current page");
    let names = if grants.is_empty() {
        "no permission".to_string()
    } else {
        grants.join(", ")
    };
    format!("the browser refused the grant of {names} for {target}")
}

fn arg_color_scheme(arguments: &Args) -> Result<Option<ColorScheme>, McpError> {
    let Some(raw) = arg_opt_string(arguments, "color_scheme")? else {
        return Ok(None);
    };
    match raw.to_ascii_lowercase().as_str() {
        "light" => Ok(Some(ColorScheme::Light)),
        "dark" => Ok(Some(ColorScheme::Dark)),
        "no-preference" => Ok(Some(ColorScheme::NoPreference)),
        other => Err(McpError::InvalidParams(format!(
            "'color_scheme' must be light, dark or no-preference, not {other:?}"
        ))),
    }
}

/// The reduced motion values the tool accepts.
fn arg_reduced_motion(arguments: &Args) -> Result<Option<ReducedMotion>, McpError> {
    let Some(raw) = arg_opt_string(arguments, "reduced_motion")? else {
        return Ok(None);
    };
    match raw.to_ascii_lowercase().as_str() {
        "reduce" => Ok(Some(ReducedMotion::Reduce)),
        "no-preference" => Ok(Some(ReducedMotion::NoPreference)),
        other => Err(McpError::InvalidParams(format!(
            "'reduced_motion' must be reduce or no-preference, not {other:?}"
        ))),
    }
}

/// The forced colors values the tool accepts.
fn arg_forced_colors(arguments: &Args) -> Result<Option<ForcedColors>, McpError> {
    let Some(raw) = arg_opt_string(arguments, "forced_colors")? else {
        return Ok(None);
    };
    match raw.to_ascii_lowercase().as_str() {
        "active" => Ok(Some(ForcedColors::Active)),
        "none" => Ok(Some(ForcedColors::None)),
        other => Err(McpError::InvalidParams(format!(
            "'forced_colors' must be active or none, not {other:?}"
        ))),
    }
}

/// The touch support the tool accepts.
///
/// `max_touch_points` only means something when touch is named in the same
/// call, and a number the browser cannot hold is refused instead of being
/// quietly replaced by 1.
fn arg_touch(arguments: &Args) -> Result<Option<TouchEmulation>, McpError> {
    let touch = arguments.get("touch")?;
    let max_touch_points = arguments.get("max_touch_points")?;
    if touch.is_none() && max_touch_points.is_none() {
        return Ok(None);
    }
    if max_touch_points.is_some() && touch.is_none() {
        return Err(McpError::InvalidParams(
            "'max_touch_points' needs 'touch' in the same call: the number of touch points says nothing on its own"
                .to_string(),
        ));
    }
    let enabled = match touch {
        Some(Value::Bool(enabled)) => *enabled,
        Some(other) => return Err(arguments.wrong_type("touch", "true or false", other)),
        None => {
            return Err(McpError::InvalidParams(
                "'touch' must be true or false".to_string(),
            ))
        }
    };
    let points = match max_touch_points {
        None => 1,
        Some(raw) => {
            let number = raw.as_u64().ok_or_else(|| {
                McpError::InvalidParams(format!(
                    "'max_touch_points' must be an integer between 1 and {}, not {raw}",
                    u32::MAX
                ))
            })?;
            let points = u32::try_from(number).map_err(|_| {
                McpError::InvalidParams(format!(
                    "'max_touch_points' must be an integer between 1 and {}, not {number}",
                    u32::MAX
                ))
            })?;
            if points == 0 {
                return Err(McpError::InvalidParams(
                    "'max_touch_points' must be at least 1: a device with no touch point is not a touch device"
                        .to_string(),
                ));
            }
            points
        }
    };
    Ok(Some(TouchEmulation {
        enabled,
        max_touch_points: points,
    }))
}
pub(super) async fn call_emulate(
    arguments: &Args<'_>,
    handle: &SessionHandle,
) -> Result<ToolResult, McpError> {
    refuse_unknown_emulate_keys(arguments)?;
    let viewport = if let Some(vp) = arguments.object("viewport")? {
        let width = arg_viewport_side(&vp, "width")?;
        let height = arg_viewport_side(&vp, "height")?;
        let device_scale_factor = arg_opt_number(&vp, "device_scale_factor")?.unwrap_or(1.0);
        if device_scale_factor <= 0.0 || device_scale_factor > 10.0 {
            return Err(McpError::InvalidParams(format!(
                "'viewport.device_scale_factor' must be greater than 0 and at most 10, got {device_scale_factor}"
            )));
        }
        let mobile = arg_bool(&vp, "mobile")?;
        Some(ViewportOptions {
            width,
            height,
            device_scale_factor,
            mobile,
        })
    } else {
        None
    };
    let geolocation = if let Some(g) = arguments.object("geolocation")? {
        let latitude = arg_number(&g, "latitude")?;
        if !(-90.0..=90.0).contains(&latitude) {
            return Err(McpError::InvalidParams(format!(
                "'geolocation.latitude' must be at least -90 and at most 90, got {latitude}"
            )));
        }
        let longitude = arg_number(&g, "longitude")?;
        if !(-180.0..=180.0).contains(&longitude) {
            return Err(McpError::InvalidParams(format!(
                "'geolocation.longitude' must be at least -180 and at most 180, got {longitude}"
            )));
        }
        let accuracy = arg_opt_number(&g, "accuracy")?.unwrap_or(10.0);
        if accuracy < 0.0 {
            return Err(McpError::InvalidParams(format!(
                "'geolocation.accuracy' must be at least 0, got {accuracy}"
            )));
        }
        Some(GeolocationOptions {
            latitude,
            longitude,
            accuracy,
        })
    } else {
        None
    };
    let opts = EmulationOptions {
        viewport,
        timezone: arg_timezone(arguments, "timezone")?,
        locale: arg_locale(arguments, "locale")?,
        geolocation,
    };
    let permissions = if let Some(perms) = arguments.object("permissions")? {
        let origin = arg_opt_string(&perms, "origin")?;
        let raw_grants = perms
            .strings("grants")?
            .ok_or_else(|| McpError::InvalidParams("permissions.grants must be an array".into()))?;
        let mut grants = Vec::with_capacity(raw_grants.len());
        for perm in raw_grants {
            if !is_known_permission(&perm) {
                return Err(McpError::InvalidParams(format!(
                    "'{perm}' is not a permission the browser knows"
                )));
            }
            grants.push(perm);
        }
        Some((origin, grants))
    } else {
        None
    };
    // A call that names nothing is not an update. Saying so is the point: an
    // agent that sent an empty call must not read "emulation updated" and
    // believe something changed.
    let reset_requested = arg_bool(arguments, "reset")?;
    let mut named_knob = false;
    for key in EMULATE_KEYS.iter().filter(|key| **key != "reset") {
        named_knob |= arguments.has(key)?;
    }
    if !named_knob && !reset_requested {
        return Ok(ToolResult::text(
            "emulation unchanged: the call named no override".to_string(),
        ));
    }
    let color_scheme = arg_color_scheme(arguments)?;
    let reduced_motion = arg_reduced_motion(arguments)?;
    let forced_colors = arg_forced_colors(arguments)?;
    let offline = arg_opt_bool(arguments, "offline")?;
    let touch = arg_touch(arguments)?;
    let mut guard = handle.lock().await;
    let session = require_session(&mut guard)?;
    if reset_requested {
        if let Err(e) = session.reset_emulation().await {
            return Ok(ToolResult::error(e.to_string()));
        }
        if let Err(e) = session.reset_media_emulation().await {
            return Ok(ToolResult::error(e.to_string()));
        }
    }
    let requested_viewport = opts.viewport.clone();
    if let Err(e) = session.emulate(opts).await {
        return Ok(ToolResult::error(e.to_string()));
    }
    // A viewport is a request, not a promise. Chrome lays a mobile page out
    // at a default width when the page carries no viewport meta tag, so the
    // caller is told what the page actually got.
    let mut note = String::new();
    if let Some(vp) = requested_viewport {
        match session.effective_viewport().await {
            Ok(effective) => {
                if effective.width != vp.width || effective.height != vp.height {
                    note = format!(
                        "

note: the page got a {}x{} layout viewport, not the requested {}x{}; a page without a viewport meta tag is laid out at a default width on Chrome",
                        effective.width,
                        effective.height,
                        vp.width,
                        vp.height
                    );
                }
            }
            Err(error) => {
                note = format!(
                    "

note: the effective viewport could not be read back ({error}), so the requested {}x{} is unconfirmed",
                    vp.width, vp.height
                );
            }
        }
    }
    // Each knob the call mentions changes; a knob it does not mention keeps
    // the value it had. `no-preference` and `none` clear that one override,
    // and `reset` clears all of them.
    let mut media = session.media_emulation().clone();
    if let Some(scheme) = color_scheme {
        media.color_scheme = match scheme {
            ColorScheme::Light => Some(ColorScheme::Light),
            ColorScheme::Dark => Some(ColorScheme::Dark),
            ColorScheme::NoPreference => None,
            other => Some(other),
        };
    }
    if let Some(motion) = reduced_motion {
        media.reduced_motion = match motion {
            ReducedMotion::Reduce => Some(ReducedMotion::Reduce),
            ReducedMotion::NoPreference => None,
            other => Some(other),
        };
    }
    if let Some(colors) = forced_colors {
        media.forced_colors = match colors {
            ForcedColors::Active => Some(ForcedColors::Active),
            ForcedColors::None => None,
            other => Some(other),
        };
    }
    if let Some(offline) = offline {
        media.offline = offline;
    }
    if let Some(touch) = touch {
        media.touch = Some(touch);
    }
    // The state is applied whenever it differs from what the session
    // carries, so clearing the last knob reaches the browser too.
    let touch_requested = media.touch;
    if media != *session.media_emulation() {
        if let Err(e) = session.set_media_emulation(media).await {
            return Ok(ToolResult::error(e.to_string()));
        }
    }
    // The number of touch points is the one knob Chrome does not always
    // answer: the managed headless Chrome reports `navigator.maxTouchPoints`
    // as 0 even with touch emulation on. A caller that asked for a number
    // the page does not see is told so instead of being told it worked.
    if let Some(touch) = touch_requested.filter(|touch| touch.enabled) {
        match session.evaluate("navigator.maxTouchPoints").await {
            Ok(value) => {
                let reported = value.as_f64().unwrap_or(0.0);
                if reported != f64::from(touch.max_touch_points) {
                    note = format!(
                        "\n\nnote: the page reports navigator.maxTouchPoints = {reported}, not the requested {}; touch emulation is on (pointer: coarse) but Chrome does not report the count in this build",
                        touch.max_touch_points
                    );
                }
            }
            Err(error) => {
                note = format!(
                    "\n\nnote: the page could not be asked how many touch points it reports ({error}), so the requested {} is unconfirmed",
                    touch.max_touch_points
                );
            }
        }
    }
    if let Some((origin, grants)) = permissions {
        if let Err(e) = session.grant_permissions(origin.as_deref(), &grants).await {
            return Ok(ToolResult::error(permission_error_text(
                &e.to_string(),
                origin.as_deref(),
                &grants,
            )));
        }
    }
    let headline = if named_knob {
        "emulation updated"
    } else {
        "emulation reset"
    };
    Ok(ToolResult::text(format!("{headline}{note}")))
}

/// MCP URL allowlist.
///
/// Only `http(s)://`, `data:`, and `about:blank` are navigable via MCP.
/// A `file://` URL is refused here too, because the local-file policy is the
/// same on every surface: the CLI, this server and the library all refuse
/// local files unless the caller opted in with `--allow-file` or
/// `FLASHBROWSE_ALLOW_FILE=1`.
///
/// What this allowlist is not: a promise that the MCP server cannot read
/// local files. It does read local files, for the browser profile and for
/// the storage-state directory. What it prevents is a `file://` URL being
/// used to read an arbitrary path through the browser.
///
/// A link-local or cloud metadata address is refused here for the same
/// reason: `169.254.169.254` answers with the instance's temporary
/// credentials, and a page an agent is told to read can ask it to open one.
/// That check lives in `flashbrowse_core::url_norm::check_link_local_url`, so
/// the policy and its opt-in are the same on every surface, and RFC1918
/// addresses and `localhost` stay open because a service on the operator's own
/// network is a real use.
///
/// Expects an already-normalized URL: `resolve_mcp_url` adds the scheme for a
/// bare host first, so the shorthand `example.com` is judged as the
/// `https://example.com` it becomes rather than rejected for having no scheme.
pub(super) fn validate_mcp_url(
    url: &str,
    allow_file: bool,
    allow_link_local: bool,
) -> Result<(), McpError> {
    let t = url.trim();
    if t.is_empty() {
        return Err(McpError::InvalidParams("url must not be empty".to_string()));
    }
    let lower = t.to_ascii_lowercase();
    if lower.starts_with("file:") {
        if allow_file {
            return Ok(());
        }
        return Err(McpError::InvalidParams(format!(
            "local files are closed by default: '{t}' is a file:// URL; start the server with --allow-file or {ALLOW_FILE_ENV}=1 to open it"
        )));
    }
    if lower.starts_with("http://")
        || lower.starts_with("https://")
        || lower.starts_with("data:")
        || lower == "about:blank"
    {
        // Reject file/chrome/view-source smuggling via whitespace/control.
        if t.chars().any(|c| c.is_control()) {
            return Err(McpError::InvalidParams(
                "url contains control characters".to_string(),
            ));
        }
        flashbrowse_core::url_norm::check_link_local_url(t, allow_link_local)
            .map_err(|error| McpError::InvalidParams(error.to_string()))?;
        return Ok(());
    }
    Err(McpError::InvalidParams(format!(
        "url scheme not allowed via MCP (allowed: http, https, data, about:blank): {t}"
    )))
}

/// Resolve a caller's URL, then apply the MCP allowlist to the result.
///
/// Order matters: normalizing first means `example.com` is checked as
/// `https://example.com`, while `file:///etc/passwd` keeps its scheme and is
/// still rejected by the allowlist.
pub(super) fn resolve_mcp_url(
    raw: &str,
    allow_file: bool,
    allow_link_local: bool,
) -> Result<String, McpError> {
    let url = normalize_url(raw).map_err(|e| McpError::InvalidParams(e.to_string()))?;
    validate_mcp_url(&url, allow_file, allow_link_local)?;
    Ok(url)
}

pub(super) async fn call_open(
    arguments: &Args<'_>,
    handle: &SessionHandle,
    default_config: &EngineSessionConfig,
) -> Result<ToolResult, McpError> {
    let raw = arg_string(arguments, "url")?;
    let url = resolve_mcp_url(
        &raw,
        default_config.base.allow_file,
        default_config.base.allow_link_local,
    )?;
    let policy = arg_resource_policy(arguments, default_config)?;
    let options = arg_snapshot_options(arguments)?;
    let filename = arg_opt_string(arguments, "filename")?;
    if let Some(name) = &filename {
        super::files::check_tree_filename(name)?;
    }
    let http_auth = arg_http_auth(arguments)?;
    let mut guard = ensure_session(handle, default_config, policy).await?;
    let session = require_session(&mut guard)?;
    session.set_snapshot_options(options);
    // The scope names an element of the tree the caller is looking at, and
    // that tree does not survive the navigation. It is checked before the
    // browser moves, so an error here means the page really did not change.
    if let Some(refusal) = refuse_unknown_scope(session, options) {
        return Ok(refusal);
    }
    let mut cfg = default_config.clone();
    cfg.resource_policy = session.resource_policy();
    let existing_tabs = match session.recover_closed_active_tab(&cfg).await {
        Ok(tabs) => tabs,
        Err(error) => return Ok(ToolResult::error(error.to_string())),
    };
    let opener = session.target_id().to_string();
    let existing: std::collections::HashSet<String> =
        existing_tabs.into_iter().map(|t| t.target_id).collect();
    // An HTTP auth challenge is answered with the credentials the caller
    // gave. They are read here and never written anywhere else.
    let opened = match http_auth {
        Some((username, password)) => {
            session
                .open_with_http_auth(&url, &username, &password)
                .await
        }
        None => session.open(&url).await,
    };
    let meta = session.snapshot_meta();
    let tree = match opened {
        Ok(tree) => match focus_new_popup(session, &opener, &existing, &cfg).await {
            Ok(Some(popup_tree)) => popup_tree,
            Ok(None) => tree,
            Err(e) => return Ok(ToolResult::error(e.to_string())),
        },
        Err(e) => return Ok(ToolResult::error(e.to_string())),
    };
    match filename {
        Some(name) => {
            Ok(super::actions::filename_result(name, tree, meta, options, default_config).await)
        }
        None => Ok(tree_result(tree, meta, options)),
    }
}

/// The credentials of `http_auth`, both of them non-empty strings.
///
/// The object is checked before the browser is touched, so a call that sent
/// a number for the password is refused instead of opening the page with an
/// empty one. Neither value is ever echoed back.
fn arg_http_auth(arguments: &Args) -> Result<Option<(String, String)>, McpError> {
    let Some(auth) = arguments.object("http_auth")? else {
        return Ok(None);
    };
    let username = arg_string(&auth, "username")?;
    let password = arg_string(&auth, "password")?;
    if username.is_empty() || password.is_empty() {
        return Err(McpError::InvalidParams(
            "'http_auth' needs a 'username' and a 'password' that are not empty".to_string(),
        ));
    }
    Ok(Some((username, password)))
}

/// One side of an emulated viewport, in CSS pixels.
fn arg_viewport_side(viewport: &Args, key: &str) -> Result<i32, McpError> {
    let raw = arg_opt_u64(viewport, key)?.ok_or_else(|| {
        McpError::InvalidParams(format!("missing required '{}'", viewport.name(key)))
    })?;
    i32::try_from(raw)
        .ok()
        .filter(|side| (1..=16_384).contains(side))
        .ok_or_else(|| {
            McpError::InvalidParams(format!(
                "'{}' must be at least 1 and at most 16384, got {raw}",
                viewport.name(key)
            ))
        })
}

pub(super) async fn focus_new_popup(
    session: &mut EngineSession,
    opener: &str,
    existing: &std::collections::HashSet<String>,
    config: &EngineSessionConfig,
) -> Result<Option<String>, flashbrowse_core::CoreError> {
    if let Some(tab) = session.take_popup_for(opener, existing) {
        if let Ok(tree) = session.select_tab(&tab.target_id, config).await {
            return Ok(Some(tree));
        }
    }
    // Fallback when the popup tracker missed the event: the newest page
    // target the session knows about (from the same target events) that the
    // pre-action snapshot did not have, found without a round trip.
    if let Some(tab) = session.newest_known_popup_for(opener, existing) {
        if let Ok(tree) = session.select_tab(&tab.target_id, config).await {
            return Ok(Some(tree));
        }
    }
    // Last resort for a session that has seen no target events at all: list
    // the tabs and diff, one round trip, exactly the behavior before the
    // event tracker existed.
    let tabs = session.list_tabs().await?;
    let popup = tabs.iter().rev().find(|t| {
        t.kind == "page"
            && t.opener_id.as_deref() == Some(opener)
            && !existing.contains(&t.target_id)
    });
    match popup {
        Some(tab) => session.select_tab(&tab.target_id, config).await.map(Some),
        None => Ok(None),
    }
}

pub(super) async fn call_tabs(
    arguments: &Args<'_>,
    handle: &SessionHandle,
    default_config: &EngineSessionConfig,
) -> Result<ToolResult, McpError> {
    let action = arg_string(arguments, "action")?;
    let options = arg_snapshot_options(arguments)?;
    // `list` answers with the tab list and renders nothing, so the tree
    // options have nothing to apply to. Accepting them and answering anyway
    // is how a caller comes to believe it scoped a tree it never got.
    if action == "list" {
        let mut inert: Vec<&str> = Vec::new();
        if options.target.is_some() {
            inert.push("'target'");
        }
        if options.geometry {
            inert.push("'geometry'");
        }
        if options.max_depth.is_some() {
            inert.push("'max_depth'");
        }
        if options.outline {
            inert.push("'outline'");
        }
        if options.auto_outline_tokens.is_some() {
            inert.push("'auto_outline_tokens'");
        }
        if options.section.is_some() {
            inert.push("'section'");
        }
        if options.page.is_some() {
            inert.push("'page'");
        }
        if !inert.is_empty() {
            return Err(McpError::InvalidParams(format!(
                "browser_tabs action=list returns the tab list and no action tree, so {} cannot apply. Nothing was done. Use browser_snapshot for a scoped tree.",
                inert.join(" and ")
            )));
        }
    }
    let mut guard = handle.lock().await;
    let session = require_session(&mut guard)?;
    session.set_snapshot_options(options);
    let mut config = default_config.clone();
    config.resource_policy = session.resource_policy();
    session
        .recover_closed_active_tab(&config)
        .await
        .map_err(|error| McpError::Internal(error.to_string()))?;
    match action.as_str() {
        "list" => {
            let active = session.target_id().to_string();
            let tabs = session
                .list_tabs()
                .await
                .map_err(|e| McpError::Internal(e.to_string()))?;
            let rows: Vec<Value> = tabs
                .into_iter()
                .map(|t| {
                    serde_json::json!({
                        "target_id": t.target_id,
                        "title": t.title,
                        "url": t.url,
                        "active": t.target_id == active
                    })
                })
                .collect();
            Ok(ToolResult::text(
                serde_json::to_string(&rows).unwrap_or_default(),
            ))
        }
        "select" => {
            let id = arg_string(arguments, "target_id")?;
            // A scope names an id in the tree of the tab being left, and that
            // tree is gone the moment the switch happens. It is checked here,
            // before the switch, so an id the current tree does not have
            // refuses the call instead of reporting a failure after the tab
            // moved. A scope the switch removes is not an error: the core
            // reports it as a note on the new page.
            if let Some(refusal) = refuse_unknown_scope(session, options) {
                return Ok(refusal);
            }
            let selected = session.select_tab(&id, &config).await;
            match selected {
                Ok(tree) => {
                    let meta = session.snapshot_meta();
                    Ok(tree_result(tree, meta, options))
                }
                Err(e) => Err(McpError::InvalidParams(e.to_string())),
            }
        }
        "close" => {
            let id = arg_string(arguments, "target_id")?;
            // Closing a background tab renders no tree, so a scope on the tab
            // being closed has nothing to apply to. Refused before the tab
            // closes, and the active tab keeps working: closing it returns the
            // tree of the tab the browser falls back to.
            if id != session.target_id() {
                let mut inert: Vec<String> = Vec::new();
                if let Some(scope) = options.target {
                    inert.push(format!("target [{scope}]"));
                }
                if let Some(section) = options.section {
                    inert.push(format!("section s{section}"));
                }
                if !inert.is_empty() {
                    return Ok(ToolResult::error(format!(
                        "browser_tabs action=close on a background tab returns no action tree, so \
                         {} cannot apply. Nothing was done. Close the active tab to \
                         get its tree back, or call browser_snapshot for a scoped tree.",
                        inert.join(" and ")
                    )));
                }
            }
            // Same as `select`: refuse an unknown scope before the tab closes,
            // never after.
            if let Some(refusal) = refuse_unknown_scope(session, options) {
                return Ok(refusal);
            }
            let closed = session.close_tab(&id, &config).await;
            match closed {
                Ok(Some(tree)) => {
                    let meta = session.snapshot_meta();
                    Ok(tree_result(tree, meta, options))
                }
                Ok(None) => Ok(ToolResult::text("Tab closed".to_string())),
                Err(e) => Err(McpError::InvalidParams(e.to_string())),
            }
        }
        _ => Err(McpError::InvalidParams(
            "action must be list, select, or close".into(),
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::{arg_touch, permission_error_text, refuse_unknown_emulate_keys, Args};
    use crate::protocol::McpError;
    use serde_json::{json, Value};

    fn emulate(arguments: &Value) -> Args<'_> {
        Args::of("browser_emulate", arguments)
    }

    fn message(error: McpError) -> String {
        error.to_string()
    }

    #[test]
    fn an_unknown_key_is_refused() {
        let error = refuse_unknown_emulate_keys(&emulate(
            &json!({"viewort": {"width": 800, "height": 600}}),
        ))
        .expect_err("a key the tool does not know");
        let text = message(error);
        assert!(text.contains("unknown key 'viewort'"), "{text}");
    }

    #[test]
    fn every_known_key_is_accepted() {
        refuse_unknown_emulate_keys(&emulate(&json!({
            "viewport": {"width": 800, "height": 600},
            "timezone": "UTC",
            "locale": "en-US",
            "geolocation": {"latitude": 1.0, "longitude": 2.0},
            "permissions": {"grants": ["geolocation"]},
            "color_scheme": "dark",
            "reduced_motion": "reduce",
            "forced_colors": "active",
            "offline": false,
            "touch": true,
            "max_touch_points": 2,
            "reset": false
        })))
        .expect("every known key");
    }

    #[test]
    fn a_null_object_is_a_type_error_and_not_a_silent_no_op() {
        for key in ["viewport", "geolocation", "permissions"] {
            let arguments = json!({ key: null });
            let error = emulate(&arguments)
                .object(key)
                .expect_err("a null is not an object");
            let text = message(error);
            assert!(text.contains("omit the key"), "{text}");
        }
        assert!(emulate(&json!({}))
            .object("viewport")
            .expect("an absent key")
            .is_none());
    }

    #[test]
    fn touch_points_need_touch() {
        let error = arg_touch(&emulate(&json!({"max_touch_points": 3})))
            .expect_err("touch points without touch");
        let text = message(error);
        assert!(text.contains("needs 'touch'"), "{text}");
    }

    #[test]
    fn a_touch_point_count_the_browser_cannot_hold_is_refused() {
        let error = arg_touch(&emulate(
            &json!({"touch": true, "max_touch_points": 4294967296u64}),
        ))
        .expect_err("a count that does not fit");
        assert!(
            message(error).contains("4294967295"),
            "the limit must be named"
        );
        let error = arg_touch(&emulate(&json!({"touch": true, "max_touch_points": 0})))
            .expect_err("no touch point at all");
        assert!(message(error).contains("at least 1"));
        let error = arg_touch(&emulate(&json!({"touch": null}))).expect_err("a null touch");
        assert!(message(error).contains("must be true or false"));
    }

    #[test]
    fn a_touch_request_is_read_as_asked() {
        let touch = arg_touch(&emulate(&json!({"touch": true, "max_touch_points": 5})))
            .expect("a touch request")
            .expect("touch is named");
        assert!(touch.enabled);
        assert_eq!(touch.max_touch_points, 5);
        assert!(arg_touch(&emulate(&json!({})))
            .expect("no touch key")
            .is_none());
    }

    #[test]
    fn a_permission_failure_reads_as_a_sentence() {
        let text = permission_error_text(
            "CDP error -32602: Invalid parameters: Failed to deserialize params: unknown permission",
            Some("https://example.com"),
            &["geolocation".to_string()],
        );
        assert!(text.contains("geolocation"), "{text}");
        assert!(text.contains("https://example.com"), "{text}");
        assert!(
            !text.contains("Failed to deserialize"),
            "the raw protocol text must not be surfaced: {text}"
        );
    }
}
