//! `flashbrowse act <id>` - dispatch one action against a persistent tab.
//!
//! The session file pins `browser_ws_url + target_id`. Because CDP flatten
//! sockets die with each CLI process, `act` re-connects, re-attaches, rebuilds
//! the tree so IDs are current, then performs the requested action and prints
//! the new tree.

use std::path::PathBuf;

use flashbrowse_core::{
    actions::ScrollDirection, BrowserEngine, EngineSession, EngineSessionConfig, SessionConfig,
};

use super::session_file::{
    effective_resource_policy, read_session, update_session_action_space, update_session_target,
};
use flashbrowse_core::observability;

#[derive(Debug)]
enum ActionRequest {
    Click,
    Tap,
    DoubleClick,
    RightClick,
    DragAndDrop(u32),
    Fill(String),
    Hover,
    PressKey(String),
    Scroll(ScrollDirection),
    Select(String),
    Upload(PathBuf),
}

fn parse_action(action: &str, value: Option<String>) -> anyhow::Result<ActionRequest> {
    match action {
        "click" => Ok(ActionRequest::Click),
        "tap" => Ok(ActionRequest::Tap),
        "double_click" => Ok(ActionRequest::DoubleClick),
        "right_click" => Ok(ActionRequest::RightClick),
        "drag_and_drop" => {
            let target_id = value
                .ok_or_else(|| {
                    anyhow::anyhow!("drag_and_drop requires --value <target_action_id>")
                })?
                .parse::<u32>()
                .map_err(|_| anyhow::anyhow!("target_action_id must be an integer"))?;
            Ok(ActionRequest::DragAndDrop(target_id))
        }
        "fill" => Ok(ActionRequest::Fill(
            value.ok_or_else(|| anyhow::anyhow!("fill requires --value <text>"))?,
        )),
        "hover" => Ok(ActionRequest::Hover),
        "press_key" => Ok(ActionRequest::PressKey(
            value.ok_or_else(|| anyhow::anyhow!("press_key requires --value <key>"))?,
        )),
        "scroll" => {
            let direction = ScrollDirection::parse(value.as_deref().unwrap_or("down"))
                .unwrap_or(ScrollDirection::Down);
            Ok(ActionRequest::Scroll(direction))
        }
        "select" => Ok(ActionRequest::Select(
            value.ok_or_else(|| anyhow::anyhow!("select requires --value <option>"))?,
        )),
        "upload" => Ok(ActionRequest::Upload(PathBuf::from(
            value.ok_or_else(|| anyhow::anyhow!("upload requires --value <file-path>"))?,
        ))),
        other => anyhow::bail!(
            "unknown action '{other}' (expected click|tap|double_click|right_click|drag_and_drop|fill|hover|press_key|scroll|select|upload)"
        ),
    }
}

async fn perform_action(
    session: &mut EngineSession,
    action_id: u32,
    request: ActionRequest,
) -> anyhow::Result<String> {
    let tree = match request {
        ActionRequest::Click => session.click(action_id).await?,
        ActionRequest::Tap => session.tap(action_id).await?,
        ActionRequest::DoubleClick => session.double_click(action_id).await?,
        ActionRequest::RightClick => session.right_click(action_id).await?,
        ActionRequest::DragAndDrop(target_id) => {
            session.drag_and_drop(action_id, target_id).await?
        }
        ActionRequest::Fill(value) => session.fill(action_id, &value).await?,
        ActionRequest::Hover => session.hover(action_id).await?,
        ActionRequest::PressKey(key) => session.press_key(&key).await?,
        ActionRequest::Scroll(direction) => {
            session
                .scroll_at((action_id > 0).then_some(action_id), direction, 300.0)
                .await?
        }
        ActionRequest::Select(value) => session.select(action_id, &value).await?,
        ActionRequest::Upload(path) => session.upload_files(action_id, &[path]).await?,
    };
    Ok(tree)
}

/// Perform one action (`click|tap|fill|hover|press_key|scroll`) on `[action_id]`.
///
/// `requested_engine` is `Some` only when the user typed `--engine` on the
/// command line; the session record stays authoritative, so a mismatch is a
/// user error worth reporting instead of silently running the other engine.
pub async fn run(
    session_id: String,
    action_id: u32,
    action: String,
    value: Option<String>,
    chrome_path: Option<PathBuf>,
    firefox_path: Option<PathBuf>,
    requested_engine: Option<BrowserEngine>,
) -> anyhow::Result<()> {
    let started = std::time::Instant::now();
    let target = format!("{session_id}#{action_id}:{action}");
    let persisted = match read_session(&session_id)? {
        Some(p) => p,
        None => {
            let msg = format!("no session '{session_id}' (open one with --session-id first)");
            observability::record_op("act", &target, started, None, false, Some(msg.clone()));
            return Err(anyhow::anyhow!(msg));
        }
    };
    if let Some(requested) = requested_engine {
        if requested != persisted.engine {
            let msg = format!(
                "--engine {} does not match session '{session_id}', which was opened with {}",
                requested.as_str(),
                persisted.engine.as_str()
            );
            observability::record_op("act", &target, started, None, false, Some(msg.clone()));
            return Err(anyhow::anyhow!(msg));
        }
    }
    let request = match parse_action(&action, value) {
        Ok(request) => request,
        Err(error) => {
            let message = error.to_string();
            observability::record_op("act", &target, started, None, false, Some(message));
            return Err(error);
        }
    };

    let config = EngineSessionConfig {
        base: SessionConfig {
            engine: persisted.engine,
            chrome_path,
            resource_policy: effective_resource_policy(&persisted),
            ..SessionConfig::default()
        },
        firefox_path,
        ..EngineSessionConfig::default()
    };
    let result: anyhow::Result<String> = async {
        let mut session = EngineSession::attach_with_target_url(
            persisted.browser_ws_url.clone(),
            Some(persisted.target_id.clone()),
            persisted.target_url.clone(),
            &config,
        )
        .await?;

        // The IDs `open` printed have to resolve here. The action ID blocks
        // of that run are stored in the session file, so the tree is rebuilt
        // on the same blocks.
        if let Some(snapshot) = persisted.action_space.clone() {
            session.restore_action_space(snapshot);
            session.rebuild_tree().await?;
        }

        let action_result = perform_action(&mut session, action_id, request).await;
        let update_result = match (&action_result, persisted.engine) {
            (Ok(_), BrowserEngine::Firefox) => {
                update_session_target(&session_id, session.target_id(), session.current_url())
            }
            _ => Ok(()),
        };
        // The action moved the session forward in the ID space, so the
        // blocks have to be stored again for the next run.
        let space_result = match &action_result {
            Ok(_) => update_session_action_space(&session_id, session.action_space_snapshot()),
            Err(_) => Ok(()),
        };
        // End the BiDi session after every attached act, including invalid
        // action ids and browser errors, so the next CLI process can attach.
        session.shutdown().await;
        update_result?;
        space_result?;
        action_result
    }
    .await;

    match result {
        Ok(tree) => {
            crate::write_stdout(format_args!("{tree}"))?;
            let payload = (tree.len(), observability::count_actions(&tree));
            observability::record_op("act", &target, started, Some(payload), true, None);
            Ok(())
        }
        Err(e) => {
            let msg = e.to_string();
            observability::record_op("act", &target, started, None, false, Some(msg.clone()));
            Err(e)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{parse_action, ActionRequest};

    #[test]
    fn invalid_actions_fail_before_any_browser_attach() {
        assert!(parse_action("unknown", None).is_err());
        assert!(parse_action("fill", None).is_err());
        assert!(parse_action("drag_and_drop", Some("not-an-id".to_string())).is_err());
    }

    #[test]
    fn valid_actions_are_parsed_before_browser_attach() {
        assert!(matches!(
            parse_action("drag_and_drop", Some("17".to_string())),
            Ok(ActionRequest::DragAndDrop(17))
        ));
        assert!(matches!(
            parse_action("click", None),
            Ok(ActionRequest::Click)
        ));
    }
}
