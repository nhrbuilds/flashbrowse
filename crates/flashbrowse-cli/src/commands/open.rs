//! `flashbrowse open <url>` - print the compressed action tree.

use flashbrowse_core::{
    normalize_url, BrowserEngine, EngineSession, EngineSessionConfig, SnapshotOptions,
};

use super::session_file::{discard_session_record, write_session};
use flashbrowse_core::observability;

/// Ephemeral `open` or persistent (`--session-id` detach).
pub async fn run(
    url: String,
    session_id: Option<String>,
    options: SnapshotOptions,
    out: Option<std::path::PathBuf>,
    mut config: EngineSessionConfig,
) -> anyhow::Result<()> {
    let started = std::time::Instant::now();
    let url = match normalize_url(&url) {
        Ok(u) => u,
        Err(e) => {
            observability::record_op("open", &url, started, None, false, Some(e.to_string()));
            return Err(anyhow::anyhow!("{e}"));
        }
    };
    // A local file is closed by default. The refusal happens before the
    // browser launches, and it names the opt-in.
    if let Err(e) = flashbrowse_core::url_norm::check_file_url(&url, config.base.allow_file) {
        observability::record_op("open", &url, started, None, false, Some(e.to_string()));
        return Err(anyhow::anyhow!("{e}"));
    }
    // Validate the session id BEFORE launching the browser: an invalid id must not
    // spawn a persistent browser with no session file to stop it.
    if let Some(id) = session_id.as_deref() {
        crate::commands::session_file::validate_session_id(id)?;
        // `open` always launches, so a second call under an id that still has a
        // live browser would overwrite the record and orphan the first browser,
        // leaving `close` unable to stop it. Refuse instead. A record whose
        // browser is already gone is stale and safe to drop.
        if let Some(existing) = crate::commands::session_file::read_session(id)? {
            if crate::commands::session_file::pid_alive(existing.pid)
                && crate::commands::session_file::pid_belongs_to_browser(
                    existing.pid,
                    existing.engine,
                )
            {
                return Err(anyhow::anyhow!(
                    "session '{id}' already has a live browser (pid {}); stop it with \
                     'flashbrowse close --session-id {id}' or use a different id",
                    existing.pid
                ));
            }
            crate::commands::session_file::discard_session_record(id)?;
        }
    }
    let owned_profile =
        config.user_data_dir.is_none() && config.cdp_url.is_none() && config.bidi_url.is_none();
    config.persistent = session_id.is_some();
    // The connection settings the session is opened with: the config moves
    // into the launch, and the record written below still needs them.
    let connection = crate::commands::session_file::AttachContext {
        wss_ca_file: config.base.wss_ca_file.clone(),
        wss_insecure: config.base.wss_insecure,
        stealth_profile: config.base.stealth_profile,
        settled_identity: None,
    };
    let mut session = EngineSession::launch(config).await?;
    session.set_snapshot_options(options);
    let result = session.open(&url).await;
    // Capture the settle breakdown before the session is consumed below.
    let settle = session.last_settle().cloned();
    match result {
        Err(e) => {
            session.shutdown().await;
            let msg = e.to_string();
            observability::record_op_with_settle(
                "open",
                &url,
                started,
                None,
                false,
                Some(msg.clone()),
                settle,
            );
            return Err(e.into());
        }
        Ok(tree) => {
            let payload = (tree.len(), observability::count_actions(&tree));
            match session_id {
                Some(id) => {
                    let metadata = session.detached_metadata();
                    let target_url = matches!(
                        metadata.engine,
                        BrowserEngine::Firefox | BrowserEngine::Ladybird
                    )
                    .then(|| session.current_url().to_string());
                    // The document this run settled is what a later `act`
                    // compares against: the same identity skips the popup
                    // settle wait on re-attach, anything new waits in full.
                    let settled_identity = session.document_identity_hint().await;
                    let context = crate::commands::session_file::AttachContext {
                        settled_identity: Some(settled_identity),
                        ..connection
                    };
                    // The tree is written before the browser detaches, so a
                    // write that cannot land can still close the browser: the
                    // old order left a persistent browser running with no
                    // session the caller knew about, and the error said
                    // nothing about it.
                    if let Err(error) = crate::write_tree(&tree, out.as_deref()) {
                        session.shutdown().await;
                        return Err(anyhow::anyhow!(
                            "{error}; the browser session was closed, so nothing is left running"
                        ));
                    }
                    // The action IDs this run printed have to resolve in a
                    // later `act`, which runs in another process.
                    let action_space = session.action_space_snapshot();
                    write_session(
                        &id,
                        &metadata,
                        owned_profile,
                        target_url.as_deref(),
                        Some(action_space),
                        context,
                    )?;
                    let detached = match session.detach_async().await {
                        Ok(detached) => detached,
                        Err(error) => {
                            discard_session_record(&id)?;
                            return Err(error.into());
                        }
                    };
                    crate::write_stdout(format_args!(
                        "(persistent session '{id}' pid {} - 'flashbrowse close --session-id {id}' to stop)",
                        detached.pid
                    ))?;
                }
                None => {
                    let written = crate::write_tree(&tree, out.as_deref());
                    session.shutdown().await;
                    written.map_err(|error| {
                        anyhow::anyhow!(
                            "{error}; the browser session was closed, so nothing is left running"
                        )
                    })?;
                }
            }
            observability::record_op_with_settle(
                "open",
                &url,
                started,
                Some(payload),
                true,
                None,
                settle,
            );
        }
    }
    Ok(())
}
