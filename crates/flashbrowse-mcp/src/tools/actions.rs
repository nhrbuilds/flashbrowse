use super::navigation::focus_new_popup;
use super::*;

/// The pre-action tab snapshot for popup detection.
///
/// The snapshot used to be a fresh `Target.getTargets` round trip on every
/// `browser_act` and `browser_mouse`, the two highest-frequency tools on
/// remote endpoints. The session's target event tracker maintains the same
/// set, so it is cloned instead; a session that has seen no events for the
/// tabs it inherited (a fresh attach) seeds the tracker from one listing,
/// and every call after that pays nothing.
pub(super) async fn existing_tabs_snapshot(
    session: &mut EngineSession,
) -> std::collections::HashSet<String> {
    let known = session.known_page_targets();
    if !known.is_empty() {
        return known;
    }
    let tabs = session.list_tabs().await.unwrap_or_default();
    session.seed_page_targets(tabs.clone());
    tabs.into_iter().map(|t| t.target_id).collect()
}

pub(super) async fn call_fill_form(
    arguments: &Args<'_>,
    handle: &SessionHandle,
) -> Result<ToolResult, McpError> {
    let raw_fields = arguments
        .items("fields")?
        .ok_or_else(|| McpError::InvalidParams("missing required 'fields' array".into()))?;
    if raw_fields.is_empty() {
        return Err(McpError::InvalidParams("'fields' must not be empty".into()));
    }
    let mut fields = Vec::with_capacity(raw_fields.len());
    for item in &raw_fields {
        let action_id = arg_opt_u32(item, "action_id")?;
        let value = arg_string(item, "value")?;
        let target = arg_target(item, action_id)?;
        fields.push((target, value));
    }
    let options = arg_snapshot_options(arguments)?;
    let mut guard = handle.lock().await;
    if guard.is_none() {
        return Ok(ToolResult::error(
            "no browser session: call browser_open first".to_string(),
        ));
    }
    let Some(session) = guard.as_mut() else {
        return Ok(ToolResult::error(
            "no browser session: call browser_open first".to_string(),
        ));
    };
    session.set_snapshot_options(options);
    // The scope is refused before a single field is filled: a failed fill
    // still types into the page, so the caller has to know nothing ran.
    if let Some(refusal) = refuse_unknown_scope(session, options, false) {
        return Ok(refusal);
    }
    // A selector or a role and a name is resolved before anything is
    // filled: it needs a fresh tree, and the tree has to be the one the
    // other action ids belong to.
    //
    // A plain action id is not resolved here. It belongs to the tree the
    // caller already has, and the core fill stops at an id that is not in
    // the map, so a bad id is reported as a partial fill instead of
    // cancelling the fields before it.
    let mut resolved_fields = Vec::with_capacity(fields.len());
    for (target, value) in &fields {
        let Some(target) = target else {
            return Ok(ToolResult::error(
                "every field needs one of: action_id, selector, or role with name".to_string(),
            ));
        };
        match target {
            Target::ActionId(action_id) => {
                resolved_fields.push((*action_id, value.clone()));
            }
            Target::Selector(_) | Target::RoleName { .. } => {
                match &session.resolve_target(target).await {
                    Ok(resolved) => resolved_fields.push((resolved.action_id, value.clone())),
                    Err(error) => return Ok(ToolResult::error(error.to_string())),
                }
            }
            other => return Ok(ToolResult::error(format!("unsupported target: {other:?}"))),
        }
    }
    let filled = session.fill_form(&resolved_fields).await;
    let meta = session.snapshot_meta();
    match filled {
        Ok(outcome) => match outcome.failed {
            None => Ok(tree_result(outcome.tree, meta, options)),
            Some((failed_id, reason)) => Ok(ToolResult::error(format!(
                "completed fields {:?}; stopped at field {failed_id}: {reason}\n\n{}",
                outcome.completed, outcome.tree
            ))),
        },
        Err(e) => Ok(ToolResult::error(e.to_string())),
    }
}

pub(super) async fn call_act(
    arguments: &Args<'_>,
    handle: &SessionHandle,
    default_config: &EngineSessionConfig,
) -> Result<ToolResult, McpError> {
    let action = arg_string(arguments, "action")?;
    let options = arg_snapshot_options(arguments)?;
    let action_id_opt = arg_opt_u32(arguments, "action_id")?;
    let target = arg_target(arguments, action_id_opt)?;
    let needs_target = matches!(
        action.as_str(),
        "click"
            | "tap"
            | "double_click"
            | "right_click"
            | "drag_and_drop"
            | "fill"
            | "hover"
            | "select"
    );
    if needs_target && target.is_none() {
        return Ok(ToolResult::error(
            "this action needs one of: action_id, selector, or role with name".to_string(),
        ));
    }
    if action == "drag_and_drop" {
        arg_u32(arguments, "target_action_id")?;
    } else if arguments.has("target_action_id")? {
        // A destination for an action that has none was accepted and
        // ignored, so a caller believed it had asked for a drag.
        return Ok(ToolResult::error(format!(
            "target_action_id applies to action=drag_and_drop only, and the action here is '{action}'. Nothing was done."
        )));
    }
    let value_given = arguments.has("value")?;
    let value = arg_opt_string(arguments, "value")?.unwrap_or_default();
    let amount = arg_opt_number(arguments, "amount")?.unwrap_or(300.0);

    // The value rules are about the arguments alone, so they are checked
    // before a session is required: a caller with no browser and a bad
    // argument should hear about the argument.
    if action == "fill" && !value_given {
        return Ok(ToolResult::error(
            "fill requires 'value' (text payload, may be empty to clear)".to_string(),
        ));
    }
    if action == "press_key" && value.is_empty() {
        return Ok(ToolResult::error(
            "press_key requires 'value' (key name, e.g. Enter, ArrowDown, a)".to_string(),
        ));
    }
    if action == "select" && !value_given {
        return Ok(ToolResult::error(
            "select requires 'value' (option text or value)".to_string(),
        ));
    }
    if action == "scroll" {
        // An empty direction used to mean "down" without saying so.
        if value.is_empty() {
            return Ok(ToolResult::error(
                "scroll requires 'value' with a direction (up|down|left|right). Nothing was done."
                    .to_string(),
            ));
        }
        if ScrollDirection::parse(&value).is_none() {
            return Ok(ToolResult::error(format!(
                "invalid scroll direction '{value}' (expected up|down|left|right). Nothing was done."
            )));
        }
        if amount < 0.0 {
            return Ok(ToolResult::error(
                "scroll 'amount' must be a non-negative finite number".to_string(),
            ));
        }
    }

    let mut guard = handle.lock().await;
    // Reuse existing session; if none, this is an error (must open first).
    if guard.is_none() {
        // Try launching with defaults so a fresh agent can act after open-less flow?
        // Spec ordering is open→act; surface a clear error instead of silent launch.
        return Ok(ToolResult::error(
            "no browser session: call browser_open first".to_string(),
        ));
    }
    // Touch default_config so the launch path stays explicit for future use.
    let _ = default_config;
    let Some(session) = guard.as_mut() else {
        return Ok(ToolResult::error(
            "no browser session: call browser_open first".to_string(),
        ));
    };
    session.set_snapshot_options(options);
    // A selector or a role and a name are resolved against a fresh tree, so
    // the action id that comes back belongs to the tree the action runs on.
    let resolved = match &target {
        Some(target) => match session.resolve_target(target).await {
            Ok(resolved) => Some(resolved),
            Err(error) => return Ok(ToolResult::error(error.to_string())),
        },
        None => None,
    };
    // A `target` scope is validated here, before anything runs. Action ids are
    // positional and a click can change the page, so checking the scope after
    // the side effect would either lose the scope or report a failure for an
    // action that did happen: an agent reads that error as "the click did not
    // happen" and clicks again, and a form submit runs twice.
    if let Some(refusal) = refuse_unknown_scope(session, options, false) {
        return Ok(refusal);
    }
    let resolved_action_id = resolved.as_ref().map(|resolved| resolved.action_id);
    let require_action_id = || {
        resolved_action_id
            .ok_or_else(|| McpError::InvalidParams("missing required 'action_id'".to_string()))
    };
    let opener = session.target_id().to_string();
    let existing = existing_tabs_snapshot(session).await;

    let prompt_text = arg_opt_string(arguments, "prompt_text")?;
    if let Some(dialog_action) = arg_opt_string(arguments, "dialog_action")? {
        match dialog_action.as_str() {
            "accept" => session.set_dialog_override(true, prompt_text),
            "dismiss" if prompt_text.is_none() => session.set_dialog_override(false, None),
            "dismiss" => {
                return Ok(ToolResult::error(
                    "prompt_text requires dialog_action=accept".into(),
                ))
            }
            _ => {
                return Ok(ToolResult::error(
                    "dialog_action must be accept or dismiss".into(),
                ))
            }
        }
    } else if prompt_text.is_some() {
        return Ok(ToolResult::error(
            "prompt_text requires dialog_action=accept".into(),
        ));
    }

    let result = match action.as_str() {
        "click" => session.click(require_action_id()?).await,
        "tap" => session.tap(require_action_id()?).await,
        "double_click" => session.double_click(require_action_id()?).await,
        "right_click" => session.right_click(require_action_id()?).await,
        "drag_and_drop" => {
            let src = require_action_id()?;
            let dst = arg_u32(arguments, "target_action_id")?;
            session.drag_and_drop(src, dst).await
        }
        "fill" => session.fill(require_action_id()?, &value).await,
        "hover" => session.hover(require_action_id()?).await,
        "press_key" => session.press_key(&value).await,
        "select" => session.select(require_action_id()?, &value).await,
        "scroll" => {
            let direction = ScrollDirection::parse(&value).unwrap_or(ScrollDirection::Down);
            session.scroll_at(resolved_action_id, direction, amount).await
        }
        other => {
            return Ok(ToolResult::error(format!(
                "unknown action '{other}' (expected click|tap|double_click|right_click|drag_and_drop|fill|hover|press_key|scroll|select)"
            )))
        }
    };
    session.clear_dialog_override();
    let dialog = session.take_dialog_info();
    match result {
        Ok(tree) => {
            let tree = if let Some(dialog) = dialog {
                format!(
                    "{tree}\n\n[handled JavaScript {} dialog: {} ({})]",
                    dialog.dialog_type,
                    if dialog.accepted {
                        "accepted"
                    } else {
                        "dismissed"
                    },
                    dialog.message
                )
            } else {
                tree
            };
            let mut config = default_config.clone();
            config.resource_policy = session.resource_policy();
            let meta = session.snapshot_meta();
            match focus_new_popup(session, &opener, &existing, &config).await {
                Ok(Some(popup_tree)) => Ok(tree_result(popup_tree, meta, options)),
                Ok(None) => Ok(tree_result(tree, meta, options)),
                Err(e) => Ok(ToolResult::error(e.to_string())),
            }
        }
        Err(e) => Ok(ToolResult::error(e.to_string())),
    }
}

pub(super) async fn call_evaluate(
    arguments: &Args<'_>,
    handle: &SessionHandle,
) -> Result<ToolResult, McpError> {
    let expression = arg_string(arguments, "expression")?;
    if expression.is_empty() {
        return Err(McpError::InvalidParams(
            "expression must not be empty".to_string(),
        ));
    }
    let mut guard = handle.lock().await;
    let session = require_session(&mut guard)?;
    match session.evaluate_awaiting_promise(&expression).await {
        // The result is rendered as JSON, so a string is quoted and a
        // number is not. A caller can then tell a number from a string
        // that happens to look like one.
        Ok(value) => Ok(ToolResult::text(value.to_string())),
        Err(e) => Ok(ToolResult::error(e.to_string())),
    }
}

/// Re-read the current page and return its tree.
///
/// Nothing acts here: this is the explicit "show me the page again" verb, and
/// the one place a caller can ask for one subtree (`target`), a shallower
/// tree (`max_depth`) or the compact grammar without changing the session's
/// own defaults.
pub(super) async fn call_snapshot(
    arguments: &Args<'_>,
    handle: &SessionHandle,
    default_config: &EngineSessionConfig,
) -> Result<ToolResult, McpError> {
    let options = arg_snapshot_options(arguments)?;
    let filename = arg_opt_string(arguments, "filename")?;
    if let Some(name) = &filename {
        super::files::check_tree_filename(name)?;
    }
    let mut guard = handle.lock().await;
    let Some(session) = guard.as_mut() else {
        return Ok(ToolResult::error(
            "no browser session: call browser_open first".to_string(),
        ));
    };
    session.set_snapshot_options(options);
    if let Some(refusal) = refuse_unknown_scope(session, options, false) {
        return Ok(refusal);
    }
    match session.rebuild_tree().await {
        Ok(tree) => {
            let meta = session.snapshot_meta();
            match filename {
                Some(name) => Ok(filename_result(name, tree, meta, options, default_config).await),
                None => Ok(tree_result(tree, meta, options)),
            }
        }
        Err(error) => Ok(ToolResult::error(format!("{error}"))),
    }
}

/// Return a tree to disk instead of to the context window.
///
/// A page whose tree is 50k tokens costs one line of context this way, and
/// the caller reads the region it needs with `target`. The file is confined
/// to the MCP file root; a name that would leave it is refused.
pub(super) async fn filename_result(
    filename: String,
    tree: String,
    meta: SnapshotMeta,
    options: SnapshotOptions,
    config: &EngineSessionConfig,
) -> ToolResult {
    match super::files::write_tree_file(&config.base, &filename, &tree).await {
        Ok(summary) => {
            let mut text = summary;
            if options != default_snapshot_options() {
                text.push('\n');
                text.push_str(&snapshot_report(meta));
            }
            ToolResult::text(text)
        }
        Err(error) => ToolResult::error(error.to_string()),
    }
}

pub(super) async fn call_markdown(handle: &SessionHandle) -> Result<ToolResult, McpError> {
    let guard = handle.lock().await;
    match guard.as_ref() {
        None => Ok(ToolResult::error(
            "no browser session: call browser_open first".to_string(),
        )),
        Some(s) => match s.extract_markdown_document().await {
            Ok(doc) => {
                let summary = doc.summary();
                let collapsed_sections = doc.stats.collapsed_sections;
                let mut text = doc.markdown;
                // The summary is always part of the result: the release notes
                // promise that the extractor reports how much of the page
                // text it carried, and a caller that only reads the tool
                // result has to see it too.
                text.push_str(&format!("\n\n[flashbrowse: {summary}]"));
                if doc.coverage.should_warn() {
                    text.push_str(&format!(
                        "\n\n[flashbrowse warning: {}]",
                        doc.coverage.summary()
                    ));
                }
                if collapsed_sections > 0 {
                    text.push_str(&format!(
                        "\n\n[flashbrowse note: {collapsed_sections} collapsed sections on the page were not opened, and the text behind them is not in the payload. Open the page and click the control that reveals them.]",
                    ));
                }
                Ok(ToolResult::text(text))
            }
            Err(e) => Ok(ToolResult::error(e.to_string())),
        },
    }
}

pub(super) async fn call_screenshot(
    arguments: &Args<'_>,
    handle: &SessionHandle,
) -> Result<ToolResult, McpError> {
    let action_id = arg_opt_u32(arguments, "action_id")?;
    let marks = arg_bool(arguments, "marks")?;
    let opts = ScreenshotOptions {
        full_page: arg_bool(arguments, "full_page")?,
        prepare_lazy_content: arg_bool_or(arguments, "prepare_lazy_content", true)?,
        timeout_ms: arg_opt_u64(arguments, "timeout_ms")?
            .unwrap_or(SCREENSHOT_PREPARE_MS_DEFAULT)
            .clamp(500, SCREENSHOT_PREPARE_MS_MAX),
        action_id,
        marks,
    };
    let guard = handle.lock().await;
    match guard.as_ref() {
        None => Ok(ToolResult::error(
            "no browser session: call browser_open first".to_string(),
        )),
        Some(s) if marks => match s.screenshot_marked(opts).await {
            Ok(marked) => {
                let mut listing = if marked.marks.is_empty() {
                    "No action IDs intersect this capture.".to_string()
                } else {
                    format!(
                        "{} marked action IDs (the numbers are the action_id values browser_act accepts):\n{}",
                        marked.marks.len(),
                        flashbrowse_core::marks::describe(&marked.marks)
                    )
                };
                if marked.omitted > 0 {
                    listing.push_str(&format!(
                        "\n{} action IDs of this capture were not marked. At most {} boxes are drawn, an element with no measurable box gets no tag, and an element outside the picture is not marked; the ids that were left out are still valid for browser_act.",
                        marked.omitted, flashbrowse_core::marks::MAX_MARK_BOXES
                    ));
                }
                Ok(ToolResult::image_with_text(marked.png_base64, listing))
            }
            Err(e) => Ok(ToolResult::error(e.to_string())),
        },
        Some(s) => match s.screenshot(opts).await {
            Ok(data) => Ok(ToolResult::image(data)),
            Err(e) => Ok(ToolResult::error(e.to_string())),
        },
    }
}

pub(super) async fn call_mouse(
    arguments: &Args<'_>,
    handle: &SessionHandle,
    default_config: &EngineSessionConfig,
) -> Result<ToolResult, McpError> {
    let action_name = arg_string(arguments, "action")?;
    let options = arg_snapshot_options(arguments)?;
    let Some(action) = MouseAction::parse(&action_name) else {
        return Ok(ToolResult::error(format!(
            "unknown mouse action '{action_name}' (expected click|double_click|right_click|move|down|up|drag|wheel|tap)"
        )));
    };
    let x = arg_number(arguments, "x")?;
    let y = arg_number(arguments, "y")?;
    let button = match arg_opt_string(arguments, "button")? {
        Some(name) => match MouseButton::parse(&name) {
            Some(button) => button,
            None => {
                return Ok(ToolResult::error(format!(
                    "unknown mouse button '{name}' (expected left|middle|right)"
                )))
            }
        },
        None => MouseButton::Left,
    };
    let delta_x = arg_opt_number(arguments, "delta_x")?.unwrap_or(0.0);
    let delta_y = arg_opt_number(arguments, "delta_y")?.unwrap_or(0.0);

    let command = match action {
        MouseAction::Click => MouseCommand::Click {
            x,
            y,
            button,
            click_count: 1,
        },
        MouseAction::DoubleClick => MouseCommand::Click {
            x,
            y,
            button: MouseButton::Left,
            click_count: 2,
        },
        MouseAction::RightClick => MouseCommand::Click {
            x,
            y,
            button: MouseButton::Right,
            click_count: 1,
        },
        MouseAction::Move => MouseCommand::Move { x, y },
        MouseAction::Down => MouseCommand::Down { x, y, button },
        MouseAction::Up => MouseCommand::Up { x, y, button },
        MouseAction::Drag => {
            let to_x = arg_number(arguments, "to_x")?;
            let to_y = arg_number(arguments, "to_y")?;
            MouseCommand::Drag {
                from_x: x,
                from_y: y,
                to_x,
                to_y,
            }
        }
        MouseAction::Wheel => MouseCommand::Wheel {
            x,
            y,
            delta_x,
            delta_y,
        },
        MouseAction::Tap => MouseCommand::Tap { x, y },
        other => {
            return Ok(ToolResult::error(format!(
                "unsupported mouse action: {other:?}"
            )))
        }
    };

    let mut guard = handle.lock().await;
    let Some(session) = guard.as_mut() else {
        return Ok(ToolResult::error(
            "no browser session: call browser_open first".to_string(),
        ));
    };
    session.set_snapshot_options(options);
    // A coordinate click has no action id of its own, so the scope is the
    // only thing that can be stale here. It is refused before the pointer
    // moves: a click that lands and then answers with an error reads as a
    // click that did not happen.
    if let Some(refusal) = refuse_unknown_scope(session, options, false) {
        return Ok(refusal);
    }

    // A coordinate click can open a popup or raise a dialog, exactly like a
    // click on an action id. The opener and the tabs that existed before the
    // click are what tell the popup apart from the page it came from.
    let opener = session.target_id().to_string();
    let existing = existing_tabs_snapshot(session).await;

    let prompt_text = arg_opt_string(arguments, "prompt_text")?;
    if let Some(dialog_action) = arg_opt_string(arguments, "dialog_action")? {
        match dialog_action.as_str() {
            "accept" => session.set_dialog_override(true, prompt_text),
            "dismiss" if prompt_text.is_none() => session.set_dialog_override(false, None),
            "dismiss" => {
                return Ok(ToolResult::error(
                    "prompt_text requires dialog_action=accept".into(),
                ))
            }
            _ => {
                return Ok(ToolResult::error(
                    "dialog_action must be accept or dismiss".into(),
                ))
            }
        }
    } else if prompt_text.is_some() {
        return Ok(ToolResult::error(
            "prompt_text requires dialog_action=accept".into(),
        ));
    }

    let result = session.mouse(&command).await;
    session.clear_dialog_override();
    let dialog = session.take_dialog_info();
    match result {
        Ok(tree) => {
            let tree = if let Some(dialog) = dialog {
                format!(
                    "{tree}\n\n[handled JavaScript {} dialog: {} ({})]",
                    dialog.dialog_type,
                    if dialog.accepted {
                        "accepted"
                    } else {
                        "dismissed"
                    },
                    dialog.message
                )
            } else {
                tree
            };
            let mut config = default_config.clone();
            config.resource_policy = session.resource_policy();
            let meta = session.snapshot_meta();
            match focus_new_popup(session, &opener, &existing, &config).await {
                Ok(Some(popup_tree)) => Ok(tree_result(popup_tree, meta, options)),
                Ok(None) => Ok(tree_result(tree, meta, options)),
                Err(e) => Ok(ToolResult::error(e.to_string())),
            }
        }
        Err(e) => Ok(ToolResult::error(e.to_string())),
    }
}
