//! `flashbrowse act <id>` - dispatch one action against a persistent tab.
//!
//! The session file pins `browser_ws_url + target_id`. Because CDP flatten
//! sockets die with each CLI process, `act` re-connects, re-attaches, rebuilds
//! the tree so IDs are current, then performs the requested action and prints
//! the new tree.

use std::path::PathBuf;

use flashbrowse_core::{
    actions::ScrollDirection, BrowserEngine, EngineSession, EngineSessionConfig, SessionConfig,
    SnapshotOptions, StealthProfile,
};

use super::session_file::{
    effective_resource_policy, read_session, update_session_after_action, SettledIdentity,
};
use flashbrowse_core::observability;

/// What the command line contributes to one `act` run, beyond the action.
///
/// Browser paths and the engine behave exactly as before. The connection
/// settings are `Some` only when the user explicitly passed the flag on
/// this `act` command, and an explicitly typed flag wins over the session
/// record; `None` falls back to the settings the session was opened with.
#[derive(Debug, Default, Clone)]
pub struct ActOverrides {
    /// Explicit Chrome path (`--chrome-path` / `CHROME_PATH`).
    pub chrome_path: Option<PathBuf>,
    /// Explicit Firefox path (`--firefox-path` / `FIREFOX_PATH`).
    pub firefox_path: Option<PathBuf>,
    /// `Some` only when the user typed `--engine` on this command line.
    pub requested_engine: Option<BrowserEngine>,
    /// Extra certificate authorities for an encrypted `wss://` endpoint.
    pub wss_ca_file: Option<PathBuf>,
    /// Whether the endpoint is attached without certificate validation.
    pub wss_insecure: Option<bool>,
    /// Stealth User-Agent/platform profile.
    pub stealth_profile: Option<StealthProfile>,
}

/// The connection settings one `act` re-attach runs with.
///
/// CLI override > session record > default. The record is what the session
/// was opened with, so it is what a re-attach needs; the override exists for
/// the command line that carries a new value for the same endpoint.
fn resolve_connection_settings(
    overrides: &ActOverrides,
    record_wss_ca_file: Option<String>,
    record_wss_insecure: bool,
    record_stealth_profile: Option<String>,
) -> (Option<PathBuf>, bool, StealthProfile) {
    let wss_ca_file = overrides
        .wss_ca_file
        .clone()
        .or_else(|| record_wss_ca_file.map(PathBuf::from));
    let wss_insecure = overrides.wss_insecure.unwrap_or(false) || record_wss_insecure;
    let stealth_profile = overrides
        .stealth_profile
        .or_else(|| {
            record_stealth_profile
                .as_deref()
                .and_then(|profile| profile.parse::<StealthProfile>().ok())
        })
        .unwrap_or_default();
    (wss_ca_file, wss_insecure, stealth_profile)
}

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

impl ActionRequest {
    /// Whether this action resolves an action id.
    ///
    /// A key press names no element, and a scroll names one only when it is
    /// given an id (id 0 scrolls the viewport centre). For those, the ids the
    /// earlier `open` printed are not what the action acts on, so a page that
    /// moved under the numbers is not a reason to refuse the action.
    fn targets_an_element(&self, action_id: u32) -> bool {
        match self {
            Self::PressKey(_) => false,
            Self::Scroll(_) => action_id > 0,
            _ => true,
        }
    }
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
/// The CLI-provided values (`ActOverrides`) behave exactly as the previous
/// per-argument form did; the connection settings among them are `Some` only
/// when the user typed the flag on this command line, and the session record
/// stays the fallback.
pub async fn run(
    session_id: String,
    action_id: u32,
    action: String,
    value: Option<String>,
    overrides: ActOverrides,
    options: SnapshotOptions,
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
    if let Some(requested) = overrides.requested_engine {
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

    let (wss_ca_file, wss_insecure, stealth_profile) = resolve_connection_settings(
        &overrides,
        persisted.wss_ca_file.clone(),
        persisted.wss_insecure,
        persisted.stealth_profile.clone(),
    );
    let config = EngineSessionConfig {
        base: SessionConfig {
            engine: persisted.engine,
            chrome_path: overrides.chrome_path.clone(),
            resource_policy: effective_resource_policy(&persisted),
            // The TLS and stealth settings the session was opened with, with
            // a flag typed on this command line winning over the record: a
            // `wss://` session used to re-attach without the CA file `open`
            // accepted and then failed the handshake.
            wss_ca_file,
            wss_insecure,
            stealth_profile,
            // The document the previous process left settled. When the
            // attached document still reports this identity, the popup
            // settle wait is skipped; a popup, a new tab or a reload has a
            // new identity and waits in full.
            settled_identity: persisted.settled_identity.clone(),
            ..SessionConfig::default()
        },
        firefox_path: overrides.firefox_path.clone(),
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
        session.set_snapshot_options(options);

        // The IDs `open` printed have to resolve here. The action ID blocks
        // of that run are stored in the session file, so the tree is rebuilt
        // on the same blocks.
        if let Some(snapshot) = persisted.action_space.clone() {
            session.restore_action_space(snapshot);
            if !request.targets_an_element(action_id) {
                session.skip_action_id_check();
            }
            session.rebuild_tree().await?;
        }

        // The identity of the document this process attached to. Attach
        // either proved it settled (the stored hint matched) or waited for it,
        // so this document has had its quiet window. An action can navigate,
        // and the document it lands on has had only the short post-action
        // settle: recording that one would let the next process skip a wait it
        // needs. The comparison below is what tells the two apart.
        let before_identity = session.document_identity_hint().await;
        let action_result = perform_action(&mut session, action_id, request).await;
        // Everything a finished act has to persist goes into one
        // read-modify-write: the Firefox target identity, the settled
        // document identity for the next re-attach, and the action ID
        // blocks. A failed action persists nothing new.
        let (target_update, identity_update, space_update) = match &action_result {
            Ok(_) => {
                let identity = session.document_identity_hint().await;
                // A navigation during the action leaves a document this
                // process never settled, so the hint is cleared and the next
                // attach waits in full. A re-read that fails proves nothing
                // either, and clearing is the safe direction.
                let identity_update =
                    if before_identity.time_origin.is_some() && identity == before_identity {
                        SettledIdentity::Set(identity)
                    } else {
                        SettledIdentity::Clear
                    };
                let target_update = match persisted.engine {
                    BrowserEngine::Firefox | BrowserEngine::Ladybird => Some((
                        session.target_id().to_string(),
                        session.current_url().to_string(),
                    )),
                    _ => None,
                };
                let space_update = session.action_space_snapshot();
                (target_update, identity_update, Some(space_update))
            }
            Err(_) => (None, SettledIdentity::Leave, None),
        };
        // End the BiDi session after every attached act, including invalid
        // action ids and browser errors, so the next CLI process can attach.
        session.shutdown().await;
        update_session_after_action(
            &session_id,
            target_update
                .as_ref()
                .map(|(target_id, target_url)| (target_id.as_str(), target_url.as_str())),
            identity_update,
            space_update,
        )?;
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
    use super::{parse_action, resolve_connection_settings, ActOverrides, ActionRequest};
    use flashbrowse_core::actions::ScrollDirection;
    use std::path::PathBuf;

    #[test]
    fn invalid_actions_fail_before_any_browser_attach() {
        assert!(parse_action("unknown", None).is_err());
        assert!(parse_action("fill", None).is_err());
        assert!(parse_action("drag_and_drop", Some("not-an-id".to_string())).is_err());
    }

    #[test]
    fn only_an_action_that_names_an_element_carries_the_stale_id_check() {
        // The check exists because a positional number can come to name
        // another element. A key press has no number, and a scroll names one
        // only when it is given an id.
        assert!(!ActionRequest::PressKey("Enter".to_string()).targets_an_element(0));
        assert!(!ActionRequest::Scroll(ScrollDirection::Down).targets_an_element(0));
        assert!(ActionRequest::Scroll(ScrollDirection::Down).targets_an_element(4));
        assert!(ActionRequest::Click.targets_an_element(4));
        assert!(ActionRequest::Fill("text".to_string()).targets_an_element(4));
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

    #[test]
    fn an_explicit_flag_wins_over_the_session_record() {
        let (ca, insecure, stealth) = resolve_connection_settings(
            &ActOverrides {
                chrome_path: None,
                firefox_path: None,
                requested_engine: None,
                wss_ca_file: Some(PathBuf::from("/tmp/override-ca.pem")),
                wss_insecure: Some(true),
                stealth_profile: Some(flashbrowse_core::StealthProfile::Windows),
            },
            Some("/etc/record-ca.pem".to_string()),
            false,
            Some("host-native".to_string()),
        );
        assert_eq!(ca, Some(PathBuf::from("/tmp/override-ca.pem")));
        assert!(insecure);
        assert_eq!(stealth, flashbrowse_core::StealthProfile::Windows);
    }

    #[test]
    fn without_an_override_the_record_settings_apply() {
        // M2: `act` used to drop --wss-ca-file/--wss-insecure/--stealth-profile
        // on re-attach, so a persistent wss:// session failed its handshake.
        let (ca, insecure, stealth) = resolve_connection_settings(
            &ActOverrides::default(),
            Some("/etc/record-ca.pem".to_string()),
            true,
            Some("windows".to_string()),
        );
        assert_eq!(ca, Some(PathBuf::from("/etc/record-ca.pem")));
        assert!(insecure);
        assert_eq!(stealth, flashbrowse_core::StealthProfile::Windows);
    }

    #[test]
    fn a_record_without_connection_settings_falls_back_to_defaults() {
        let (ca, insecure, stealth) =
            resolve_connection_settings(&ActOverrides::default(), None, false, None);
        assert_eq!(ca, None);
        assert!(!insecure);
        assert_eq!(stealth, flashbrowse_core::StealthProfile::HostNative);
    }

    #[test]
    fn an_unparsable_recorded_profile_falls_back_to_the_default() {
        let (_, _, stealth) = resolve_connection_settings(
            &ActOverrides::default(),
            None,
            false,
            Some("not-a-profile".to_string()),
        );
        assert_eq!(stealth, flashbrowse_core::StealthProfile::HostNative);
    }
}
