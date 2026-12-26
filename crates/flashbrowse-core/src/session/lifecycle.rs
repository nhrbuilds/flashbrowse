use super::*;
use crate::session::navigation_identity::attach_lands_on_settled_document;

/// Ask Chrome to attach to the out-of-process frames of this page, in
/// flatten mode, and to hand their sessions over as they appear.
///
/// The filter keeps the attach to iframes, so a popup or another page target
/// is not attached behind the popup tracker's back.
async fn enable_frame_auto_attach(
    client: &Arc<CdpClient>,
    session_id: &str,
) -> Result<(), CoreError> {
    let _: Value = client
        .send(
            Some(session_id),
            "Target.setAutoAttach",
            serde_json::json!({
                "autoAttach": true,
                "waitForDebuggerOnStart": false,
                "flatten": true,
                "filter": [{ "type": "iframe" }],
            }),
        )
        .await?;
    Ok(())
}

/// Marker of a probe failure, the only launch error that is retried.
const NETWORK_PROBE_FAILED: &str = "the network service did not serve a request";

/// One probe navigation's observation window. A loopback request a serving
/// network service really issues arrives in milliseconds, so anything slower
/// is the browser waiting on a service that is not answering.
const PROBE_ATTEMPT_WINDOW: Duration = Duration::from_millis(1500);

/// The whole budget for one browser's probe, retries included. Two browsers
/// (the first and its one relaunch) stay inside `STARTUP_TIMEOUT`.
const PROBE_BUDGET: Duration = Duration::from_secs(15);

/// The pause between two probe navigations.
const PROBE_RETRY_PAUSE: Duration = Duration::from_millis(200);

/// How long the probe waits for its throwaway target to really be gone.
const PROBE_TEARDOWN_BUDGET: Duration = Duration::from_secs(5);

/// Prove the network service is serving before the first real navigation.
///
/// Chrome can start with its network service crashing and restarting. Windows
/// CI run 49980293653 logged "Network service crashed or was terminated,
/// restarting service" at every launch, before Flashbrowse's first command. A
/// navigation issued while the service restarts comes back with a loader id
/// and then does nothing: no request reaches the server, no lifecycle event
/// arrives for that loader and the settle spends its whole deadline on
/// `about:blank`.
///
/// So this navigates a throwaway target to a loopback server the probe starts
/// itself and requires that server to observe the request. A `data:` URL
/// would prove nothing (it needs no network), and a navigation that merely
/// returned is not evidence either: the failure being ruled out returns
/// normally. The navigation is retried inside the budget, which is what
/// absorbs a service that is still restarting, and the probe target is closed
/// and confirmed gone before this returns, so the caller's tab keeps its
/// document, its history and its place in the target list.
async fn verify_network_service(
    client: &Arc<CdpClient>,
    session_id: &str,
    target_id: &str,
) -> Result<(), CoreError> {
    use std::sync::atomic::{AtomicU64, Ordering};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .map_err(|error| {
            CoreError::NavigationFailed(format!(
                "the network probe could not listen on a loopback port: {error}"
            ))
        })?;
    let address = listener.local_addr().map_err(|error| {
        CoreError::NavigationFailed(format!(
            "the network probe could not read its loopback address: {error}"
        ))
    })?;
    let served = Arc::new(AtomicU64::new(0));
    let served_worker = Arc::clone(&served);
    let server = tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let served = Arc::clone(&served_worker);
            tokio::spawn(async move {
                let mut buffer = [0u8; 1024];
                // A socket that connects and sends nothing is a preconnect,
                // not a request: it must not count and must not hang the
                // listener.
                let read =
                    tokio::time::timeout(Duration::from_millis(500), stream.read(&mut buffer))
                        .await;
                let Ok(Ok(count)) = read else {
                    return;
                };
                if count == 0 {
                    return;
                }
                served.fetch_add(1, Ordering::SeqCst);
                let _ = stream
                    .write_all(
                        b"HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok",
                    )
                    .await;
            });
        }
    });
    // Subscribe before creating the target: a broadcast channel only delivers
    // what is emitted after the subscription.
    let mut destroyed = client
        .events()
        .subscribe_envelopes("Target.targetDestroyed");
    let result = match target::create_target(client, "about:blank").await {
        Ok(probe) => {
            let outcome = probe_until_served(client, &probe.target_id, &address, &served).await;
            let _ = target::close_target(client, &probe.target_id).await;
            wait_for_probe_target_gone(client, &mut destroyed, &probe.target_id).await;
            outcome
        }
        Err(error) => Err(CoreError::NavigationFailed(format!(
            "{NETWORK_PROBE_FAILED}: could not create the probe target: {error} (target {target_id}, session {session_id})"
        ))),
    };
    server.abort();
    result
}

/// Navigate the probe target until the loopback server observes a request.
///
/// Every attempt is a fresh navigation, because a navigation the browser
/// dropped is not resumed by itself. A definite error from the browser (a
/// proxy that refuses, a host that does not resolve) is answered at once:
/// the service is talking, it just cannot serve, and waiting would only make
/// the launch slower to fail.
async fn probe_until_served(
    client: &Arc<CdpClient>,
    probe_target_id: &str,
    address: &std::net::SocketAddr,
    served: &Arc<std::sync::atomic::AtomicU64>,
) -> Result<(), CoreError> {
    use std::sync::atomic::Ordering;

    let attached = target::attach_to_target(client, probe_target_id)
        .await
        .map_err(|error| {
            CoreError::NavigationFailed(format!(
                "{NETWORK_PROBE_FAILED}: could not attach to the probe target {probe_target_id}: {error}"
            ))
        })?;
    let url = format!("http://{address}/probe");
    let started = std::time::Instant::now();
    let budget_deadline = started.checked_add(PROBE_BUDGET).unwrap_or(started);
    let mut attempts = 0u32;
    loop {
        attempts = attempts.saturating_add(1);
        let before = served.load(Ordering::SeqCst);
        let navigation = client
            .send_with_timeout(
                Some(&attached.session_id),
                "Page.navigate",
                serde_json::json!({ "url": url }),
                PROBE_ATTEMPT_WINDOW,
            )
            .await;
        match navigation {
            Ok(value) => {
                if let Some(reason) = value
                    .get("errorText")
                    .and_then(Value::as_str)
                    .filter(|text| !text.is_empty())
                {
                    // The page cancelling its own navigation is not a verdict
                    // on the network service; anything else is.
                    if reason != "net::ERR_ABORTED" {
                        return Err(CoreError::NavigationFailed(format!(
                            "{NETWORK_PROBE_FAILED}: the probe navigation to {url} failed: {reason} (attempt {attempts}, {:?} after the first attempt)",
                            started.elapsed()
                        )));
                    }
                }
            }
            Err(error) => {
                tracing::debug!(
                    target: "flashbrowse_core::session",
                    %error,
                    attempt = attempts,
                    "the probe navigation was not answered; the network service is not serving yet"
                );
            }
        }
        let now = std::time::Instant::now();
        let window_deadline = now.checked_add(PROBE_ATTEMPT_WINDOW).unwrap_or(now);
        loop {
            if served.load(Ordering::SeqCst) > before {
                return Ok(());
            }
            let now = std::time::Instant::now();
            if now >= window_deadline || now >= budget_deadline {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        if std::time::Instant::now() >= budget_deadline {
            return Err(CoreError::NavigationFailed(format!(
                "{NETWORK_PROBE_FAILED}: no request reached the probe server at {url} within {PROBE_BUDGET:?} ({attempts} attempts)"
            )));
        }
        tokio::time::sleep(PROBE_RETRY_PAUSE).await;
    }
}

/// Wait until the probe target is really gone.
///
/// The event is what the page-target tracker consumes, and the listing is
/// what a caller would see: a tab that is still listed when launch returns is
/// state the caller inherits (`browser_tabs` counted it).
async fn wait_for_probe_target_gone(
    client: &Arc<CdpClient>,
    destroyed: &mut tokio::sync::broadcast::Receiver<flashbrowse_cdp::EventEnvelope>,
    probe_target_id: &str,
) {
    let started = std::time::Instant::now();
    let deadline = started
        .checked_add(PROBE_TEARDOWN_BUDGET)
        .unwrap_or(started);
    loop {
        let remaining = deadline.saturating_duration_since(std::time::Instant::now());
        if remaining.is_zero() {
            break;
        }
        match tokio::time::timeout(remaining, destroyed.recv()).await {
            Ok(Ok(envelope))
                if envelope.params.get("targetId").and_then(Value::as_str)
                    == Some(probe_target_id) =>
            {
                break;
            }
            Ok(Ok(_)) => continue,
            Ok(Err(_)) | Err(_) => break,
        }
    }
    loop {
        match target::get_targets(client).await {
            Ok(listing) => {
                if !listing
                    .target_infos
                    .iter()
                    .any(|info| info.target_id == probe_target_id)
                {
                    return;
                }
            }
            // An unreadable listing is not a reason to hold the launch back.
            Err(_) => return,
        }
        if std::time::Instant::now() >= deadline {
            tracing::warn!(
                target: "flashbrowse_core::session",
                probe_target_id,
                "the network probe target was still listed after the teardown budget"
            );
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

impl CdpSession {
    /// Launch Chromium, attach, apply stealth + network filtering.
    pub async fn launch(config: SessionConfig) -> Result<Self, CoreError> {
        flashbrowse_cdp::runtime::run(Self::launch_inner(config)).await?
    }

    /// Launch once, and once more if the browser's network service did not
    /// answer a probe.
    ///
    /// A browser Flashbrowse launched is ours to replace; an attached one is
    /// not, so a probe failure there is reported as it is. Only a probe
    /// failure is retried: every other launch error is returned unchanged.
    async fn launch_inner(config: SessionConfig) -> Result<Self, CoreError> {
        let owns_browser = config.cdp_url.is_none();
        let mut attempt: u32 = 0;
        loop {
            match Self::launch_once(config.clone()).await {
                Ok(session) => return Ok(session),
                Err(CoreError::NavigationFailed(message))
                    if owns_browser
                        && attempt == 0
                        && message.starts_with(NETWORK_PROBE_FAILED) =>
                {
                    tracing::warn!(
                        target: "flashbrowse_core::session",
                        %message,
                        "the browser's network service did not serve a request; relaunching once"
                    );
                    attempt = attempt.saturating_add(1);
                }
                Err(error) => return Err(error),
            }
        }
    }

    async fn launch_once(config: SessionConfig) -> Result<Self, CoreError> {
        config.validate_engine()?;
        if let Some(endpoint) = config.cdp_url.as_deref() {
            let ws_url = flashbrowse_cdp::protocol::browser::resolve_websocket_url_with_tls(
                endpoint,
                &config.tls_options(),
            )
            .await?;
            return Self::attach(ws_url, None, &config).await;
        }
        let (chrome, client) = flashbrowse_cdp::launcher::launch_connected_chrome(LaunchOptions {
            chrome_path: config.chrome_path.clone(),
            extra_args: config.chrome_extra_args(),
            no_sandbox: config.no_sandbox,
            user_data_dir: config.user_data_dir.clone(),
            window_size: (1280, 800),
            persistent: config.persistent,
            // An unset variant falls back to the environment, so
            // `FLASHBROWSE_CHROME_VARIANT=full` reaches the MCP server and
            // every library user too, not only the CLI flag.
            chrome_variant: config.chrome_variant.or_else(ChromeVariant::from_env),
        })
        .await?;
        let client = Arc::new(client);
        target::set_discover_targets(&client, true).await?;
        let (stop_tx, stop_rx) = tokio::sync::watch::channel(());
        let (popups, page_targets) = install_target_trackers(&client, stop_rx.clone());
        let t = target::create_target(&client, "about:blank").await?;
        let target_context_id = target::get_targets(&client)
            .await?
            .target_infos
            .into_iter()
            .find(|target| target.target_id == t.target_id)
            .ok_or_else(|| {
                CoreError::NavigationFailed(format!(
                    "new browser tab is no longer available: {}",
                    t.target_id
                ))
            })?
            .browser_context_id;
        let s = target::attach_to_target(&client, &t.target_id).await?;
        let session_id = s.session_id.clone();
        let dialog_state =
            install_dialog_handler(&client, &session_id, config.dialog_policy, stop_rx.clone());

        // Domains must be enabled before navigate so events + AXTree work.
        // Parallelized (was 3 sequential round-trips).
        let (page_r, net_r, rt_r, acc_r) = tokio::join!(
            page::enable(&client, &session_id),
            network::enable(&client, &session_id),
            runtime::enable(&client, &session_id),
            client.send(
                Some(&session_id),
                "Accessibility.enable",
                serde_json::json!({})
            )
        );
        page_r?;
        net_r?;
        rt_r?;
        // Evidence-based readiness: the domains being enabled only proves the
        // commands were accepted. A trivial round trip on the same session
        // proves the target can actually execute, and it fails here, named,
        // instead of as a 60s settle timeout with no lifecycle events (Windows
        // CI run 49845538200: Chrome returned a loader id for the navigation
        // but never issued its request, and no event for it was ever
        // delivered). The budget is the startup one: a cold renderer is slow,
        // not broken.
        client
            .send_with_timeout(
                Some(&session_id),
                "Runtime.evaluate",
                serde_json::json!({ "expression": "1", "returnByValue": true }),
                flashbrowse_cdp::transport::STARTUP_TIMEOUT,
            )
            .await
            .map_err(|error| {
                CoreError::NavigationFailed(format!(
                    "the attached target {} (session {session_id}) did not answer a trivial round trip: {error}",
                    t.target_id
                ))
            })?;
        // The browser answered, which proves the target can execute, not that
        // its network service can serve. See `verify_network_service`.
        verify_network_service(&client, &session_id, &t.target_id).await?;
        let download_dir = download_directory(&config);
        std::fs::create_dir_all(&download_dir).map_err(|error| {
            CoreError::NavigationFailed(format!("cannot create download directory: {error}"))
        })?;
        let downloads = install_download_tracker(&client, stop_rx.clone());
        flashbrowse_cdp::protocol::browser::set_download_behavior(
            &client,
            &download_dir.to_string_lossy(),
        )
        .await?;
        page::set_download_behavior(&client, &session_id, &download_dir.to_string_lossy()).await?;
        let _: Value = acc_r?;

        let stealth_js = stealth_script(config.stealth_profile);
        let (s_r, b_r, u_r) = tokio::join!(
            page::add_script_on_new_document(&client, &session_id, &stealth_js),
            network::set_blocked_urls(
                &client,
                &session_id,
                blocked_patterns(config.resource_policy),
            ),
            apply_stealth_profile(&client, &session_id, config.stealth_profile),
        );
        s_r?;
        b_r?;
        u_r?;
        if settle_shadow_enabled() {
            page::add_script_on_new_document(&client, &session_id, SETTLE_DIAGNOSTICS_SCRIPT)
                .await?;
        }

        let browser_ws_url = chrome.browser_ws_url().to_string();
        let net = NetActivity::new();
        net.attach(&client, &session_id, stop_rx.clone());
        let console = ConsoleTracker::install(&client, &session_id, stop_rx.clone());
        let network_log = NetworkLogTracker::install(&client, &session_id, stop_rx.clone());
        let routes = RouteInterceptor::install(&client, &session_id, stop_rx.clone());
        // The child frames of this page, including the out-of-process ones
        // its own frame tree leaves out. Auto-attach is filtered to iframes,
        // so popups and other page targets keep their existing path.
        let frames = FrameRegistry::install(&client, stop_rx);
        enable_frame_auto_attach(&client, &session_id).await?;
        let driver: Box<dyn BrowserDriver> =
            Box::new(CdpDriver::new(client.clone(), session_id.clone(), frames));
        let mut sess = Self {
            chrome: Some(chrome),
            timeouts: config.timeouts,
            browser_ws_url,
            client,
            session_id,
            target_id: t.target_id,
            resource_policy: config.resource_policy,
            allow_file: config.allow_file,
            faithful_render_lock: Arc::new(tokio::sync::Mutex::new(())),
            faithful_render_restore_needed: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            driver,
            net,
            action_map: ActionMap::new(),
            action_space: ActionIdSpace::new(),
            expected_action_ids: None,
            document_keyer: DocumentKeyer::new(),
            action_sessions: HashMap::new(),
            action_labels: ActionLabels::new(),
            title: String::new(),
            url: String::new(),
            last_tree: String::new(),
            last_nodes: Vec::new(),
            last_settle: None,
            dialog_state,
            downloads,
            download_dir,
            popups,
            page_targets,
            console,
            network_log,
            routes,
            extra_headers: HashMap::new(),
            target_context_id,
            browser_context_id: None,
            media_emulation: MediaEmulation::default(),
            granted_permissions: Arc::default(),
            frame_sessions: Vec::new(),
            #[cfg(test)]
            restore_fails_for_tests: false,
            http_auth_answerer: None,
            _stop_tx: stop_tx,
        };
        // Seed the page target tracker with the tab the launch created; the
        // target events keep it current from here on.
        if let Ok(mut list) = sess.page_targets.lock() {
            list.push(target::TargetInfo {
                target_id: sess.target_id.clone(),
                kind: "page".to_string(),
                url: String::new(),
                title: String::new(),
                opener_id: None,
                browser_context_id: sess.target_context_id.clone(),
            });
        }
        // The media, offline and touch overrides are per-session CDP state,
        // so they are applied on every launch and every attach.
        let media = config.media_emulation.clone();
        sess.apply_media_emulation(&media).await?;
        Ok(sess)
    }

    /// Attach to an already-running Chromium (session-file persistence).
    ///
    /// If `target_id` is `Some`, re-attaches to that live target in flatten
    /// mode. If `None`, creates a fresh target.
    ///
    /// NOTE: `Page.addScriptToEvaluateOnNewDocument` and
    /// `Network.setBlockedURLs` are scoped to the CDP *session*, so they are
    /// re-applied on every attach (a new `sessionId` is minted each time).
    pub async fn attach(
        ws_url: String,
        target_id: Option<String>,
        config: &SessionConfig,
    ) -> Result<Self, CoreError> {
        flashbrowse_cdp::runtime::run(Self::attach_inner(ws_url, target_id, config)).await?
    }

    async fn attach_inner(
        ws_url: String,
        target_id: Option<String>,
        config: &SessionConfig,
    ) -> Result<Self, CoreError> {
        config.validate_engine()?;
        warn_insecure_tls(&ws_url, config.wss_insecure);
        let started = std::time::Instant::now();
        let client = Arc::new(
            CdpClient::connect_with_tls_timeouts(
                &ws_url,
                &config.tls_options(),
                config.timeouts.transport(),
            )
            .await?,
        );
        record_attach(&ws_url, started, config.wss_insecure);
        Self::attach_with_client(client, ws_url, target_id, config).await
    }

    pub(super) async fn attach_with_client(
        client: Arc<CdpClient>,
        ws_url: String,
        target_id: Option<String>,
        config: &SessionConfig,
    ) -> Result<Self, CoreError> {
        config.validate_engine()?;
        target::set_discover_targets(&client, true).await?;
        let (stop_tx, stop_rx) = tokio::sync::watch::channel(());
        let (popups, page_targets) = install_target_trackers(&client, stop_rx.clone());
        // Target events alone can describe only the attached page. Merge the
        // full listing so an existing sibling is never mistaken for a popup.
        let (tid, target_context_id) = match target_id {
            Some(tid) => {
                let targets = target::get_targets(&client).await?;
                seed_page_targets(&page_targets, targets.target_infos.clone());
                let context_id = targets
                    .target_infos
                    .iter()
                    .find(|target| target.target_id == tid)
                    .ok_or_else(|| {
                        CoreError::NavigationFailed(format!(
                            "page target is no longer available: {tid}"
                        ))
                    })?
                    .browser_context_id
                    .clone();
                (tid, context_id)
            }
            None => {
                let target_id = target::create_target(&client, "about:blank")
                    .await?
                    .target_id;
                let targets = target::get_targets(&client).await?;
                seed_page_targets(&page_targets, targets.target_infos.clone());
                let context_id = targets
                    .target_infos
                    .iter()
                    .find(|target| target.target_id == target_id)
                    .ok_or_else(|| {
                        CoreError::NavigationFailed(format!(
                            "new browser tab is no longer available: {target_id}"
                        ))
                    })?
                    .browser_context_id
                    .clone();
                (target_id, context_id)
            }
        };
        let s = target::attach_to_target(&client, &tid).await?;
        let session_id = s.session_id.clone();
        let dialog_state =
            install_dialog_handler(&client, &session_id, config.dialog_policy, stop_rx.clone());

        // Domains (parallel - 1 round-trip instead of 3).
        let (p_r, n_r, rt_r, a_r) = tokio::join!(
            page::enable(&client, &session_id),
            network::enable(&client, &session_id),
            runtime::enable(&client, &session_id),
            client.send(
                Some(&session_id),
                "Accessibility.enable",
                serde_json::json!({})
            )
        );
        p_r?;
        n_r?;
        rt_r?;
        let download_dir = download_directory(config);
        std::fs::create_dir_all(&download_dir).map_err(|error| {
            CoreError::NavigationFailed(format!("cannot create download directory: {error}"))
        })?;
        let downloads = install_download_tracker(&client, stop_rx.clone());
        flashbrowse_cdp::protocol::browser::set_download_behavior(
            &client,
            &download_dir.to_string_lossy(),
        )
        .await?;
        page::set_download_behavior(&client, &session_id, &download_dir.to_string_lossy()).await?;
        let _: Value = a_r?;

        // Per-session settings: always re-apply (parallel).
        let stealth_js = stealth_script(config.stealth_profile);
        let (s_r, b_r, u_r) = tokio::join!(
            page::add_script_on_new_document(&client, &session_id, &stealth_js),
            network::set_blocked_urls(
                &client,
                &session_id,
                blocked_patterns(config.resource_policy),
            ),
            apply_stealth_profile(&client, &session_id, config.stealth_profile),
        );
        s_r?;
        b_r?;
        u_r?;
        if settle_shadow_enabled() {
            page::add_script_on_new_document(&client, &session_id, SETTLE_DIAGNOSTICS_SCRIPT)
                .await?;
        }

        let net = NetActivity::new();
        net.attach(&client, &session_id, stop_rx.clone());
        let console = ConsoleTracker::install(&client, &session_id, stop_rx.clone());
        let network_log = NetworkLogTracker::install(&client, &session_id, stop_rx.clone());
        let routes = RouteInterceptor::install(&client, &session_id, stop_rx.clone());
        // Same as on launch: the frames of this session, and auto-attach for
        // the out-of-process ones.
        let frames = FrameRegistry::install(&client, stop_rx);
        enable_frame_auto_attach(&client, &session_id).await?;
        let driver: Box<dyn BrowserDriver> =
            Box::new(CdpDriver::new(client.clone(), session_id.clone(), frames));
        let mut sess = Self {
            chrome: None,
            timeouts: config.timeouts,
            browser_ws_url: ws_url,
            client,
            session_id,
            target_id: tid,
            resource_policy: config.resource_policy,
            allow_file: config.allow_file,
            faithful_render_lock: Arc::new(tokio::sync::Mutex::new(())),
            faithful_render_restore_needed: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            driver,
            net,
            action_map: ActionMap::new(),
            action_space: ActionIdSpace::new(),
            expected_action_ids: None,
            document_keyer: DocumentKeyer::new(),
            action_sessions: HashMap::new(),
            action_labels: ActionLabels::new(),
            title: String::new(),
            url: String::new(),
            last_tree: String::new(),
            last_nodes: Vec::new(),
            last_settle: None,
            dialog_state,
            downloads,
            download_dir,
            popups,
            page_targets,
            console,
            network_log,
            routes,
            extra_headers: HashMap::new(),
            target_context_id,
            browser_context_id: None,
            media_emulation: MediaEmulation::default(),
            granted_permissions: Arc::default(),
            frame_sessions: Vec::new(),
            #[cfg(test)]
            restore_fails_for_tests: false,
            http_auth_answerer: None,
            _stop_tx: stop_tx,
        };
        // The media, offline and touch overrides are per-session CDP state,
        // so they are applied on every attach, like the stealth script and
        // the blocked URL list.
        let media = config.media_emulation.clone();
        sess.apply_media_emulation(&media).await?;
        // Wait for the popup document to finish loading and remain quiet long
        // enough for post-load hydration before creating its first action
        // map. A re-attach that lands on the document a previous process
        // already settled proves that from the recorded identity and skips
        // the wait; a popup, a new tab or a reload has a new identity and
        // waits in full.
        let skipped = attach_lands_on_settled_document(
            sess.driver.as_ref(),
            config.settled_identity.as_ref(),
        )
        .await;
        if !skipped {
            sess.wait_for_popup_settle().await?;
        }
        // Seed title/url + action_map so `act` never uses a blank map.
        // Propagate failures (H6): a blank map must not masquerade as
        // "ActionNotFound" later.
        sess.refresh_title_url().await;
        sess.rebuild_tree().await?;
        // A navigation that committed between the identity read and the tree
        // fetch would leave a document that never had its quiet window, and
        // the skip would hand back a tree that is still filling in. The read
        // costs one evaluation, and a mismatch waits in full like a fresh
        // attach, so the skip keeps its premise instead of assuming it.
        if skipped
            && !attach_lands_on_settled_document(
                sess.driver.as_ref(),
                config.settled_identity.as_ref(),
            )
            .await
        {
            sess.wait_for_popup_settle().await?;
            sess.refresh_title_url().await;
            sess.rebuild_tree().await?;
        }
        Ok(sess)
    }

    pub(super) async fn wait_for_popup_settle(&self) -> Result<(), CoreError> {
        flashbrowse_cdp::runtime::run(self.wait_for_popup_settle_inner()).await?;
        Ok(())
    }

    async fn wait_for_popup_settle_inner(&self) {
        let deadline = {
            let now = std::time::Instant::now();
            now.checked_add(Duration::from_secs(5)).unwrap_or(now)
        };
        let mut previous = None;
        let mut stable_since = std::time::Instant::now();
        loop {
            let state = self
                .driver
                .evaluate(SETTLE_DOM_STATS_JS)
                .await
                .ok()
                .and_then(|v| v.as_str().map(str::to_string));
            let now = std::time::Instant::now();
            if let Some(state) = state {
                let mut parts = state.split('|');
                let complete = parts.next() == Some("complete");
                let dom_signature = (
                    parts.next().and_then(|v| v.parse::<usize>().ok()),
                    parts.next().and_then(|v| v.parse::<usize>().ok()),
                );
                if !complete {
                    previous = None;
                    stable_since = now;
                } else if previous != Some(dom_signature) {
                    previous = Some(dom_signature);
                    stable_since = now;
                } else if now.duration_since(stable_since) >= Duration::from_millis(1200) {
                    break;
                }
            } else {
                previous = None;
                stable_since = now;
            }
            if now >= deadline {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    /// Browser-level WebSocket URL (for session files).
    pub fn browser_ws_url(&self) -> &str {
        &self.browser_ws_url
    }

    /// Owned process id (ephemeral sessions only; `None` after attach).
    pub fn pid(&self) -> Option<u32> {
        self.chrome.as_ref().and_then(|c| c.pid())
    }

    /// Owned profile dir (ephemeral sessions only).
    pub fn user_data_dir(&self) -> Option<&PathBuf> {
        self.chrome.as_ref().map(|c| c.user_data_dir())
    }

    /// Detach the browser process so it survives CLI exit and return
    /// metadata for the session file. The CdpClient socket is closed
    /// (pending calls drained); the target page persists in Chromium.
    pub fn detach(mut self) -> DetachedSession {
        let metadata = self.detached_metadata();
        if let Some(proc) = self.chrome.take() {
            if let Some((child, _dir)) = proc.detach() {
                // Forget Child so kill_on_drop does not kill the daemon browser.
                std::mem::forget(child);
            }
        }
        self.client.shutdown();
        metadata
    }

    /// Return the information needed to persist a session while retaining ownership.
    pub fn detached_metadata(&self) -> DetachedSession {
        DetachedSession {
            browser_ws_url: self.browser_ws_url.clone(),
            target_id: self.target_id.clone(),
            pid: self.pid().unwrap_or(0),
            user_data_dir: self.user_data_dir().cloned().unwrap_or_default(),
            resource_policy: self.resource_policy,
        }
    }

    /// Drain pending RPCs, kill Chromium (if owned), drop profile dir.
    /// Isolated context sessions dispose their browserContextId without shutting
    /// down the shared `CdpClient`. Attached sessions only disconnect.
    pub async fn shutdown(mut self) {
        if let Some(answerer) = self.http_auth_answerer.take() {
            answerer.abort();
        }
        if self.chrome.is_none() {
            if let Some(cid) = self.browser_context_id.take() {
                let mut cleanup = BrowserContextCleanup::new(self.client.clone(), cid);
                if let Err(error) = cleanup.dispose().await {
                    tracing::warn!(target: "flashbrowse_core::session", %error, "isolated browser context disposal failed; scheduling a retry");
                }
                return;
            }
        }
        self.client.shutdown();
        if let Some(mut proc) = self.chrome.take() {
            proc.shutdown().await;
        }
    }

    /// Close an isolated context and report a disposal failure to its caller.
    ///
    /// A `Target.disposeBrowserContext` that returns `Ok` is not proof that the
    /// context is gone, so the result is verified against
    /// `Target.getBrowserContexts` and disposed once more if Chrome still
    /// lists it. Verification is advisory: an unreadable answer is logged
    /// rather than turned into an error, because the dispose already succeeded
    /// and a wedged browser must not make a good close look like a failure.
    /// Whenever the context may still exist the guard stays armed, so its
    /// `Drop` schedules one more best-effort attempt instead of leaking it.
    pub async fn close_isolated_context(mut self) -> Result<(), CoreError> {
        let Some(browser_context_id) = self.browser_context_id.take() else {
            self.shutdown().await;
            return Ok(());
        };
        let mut cleanup =
            BrowserContextCleanup::new(self.client.clone(), browser_context_id.clone());
        if let Err(error) = cleanup.dispose().await {
            // Chrome can report a context that is already gone. That is the
            // outcome we wanted, so verify instead of failing the close.
            tracing::debug!(target: "flashbrowse_core::session", %error, "isolated context disposal reported an error; verifying");
            cleanup.browser_context_id = Some(browser_context_id.clone());
            return match self.context_is_listed(&browser_context_id).await {
                Ok(false) => Ok(()),
                Ok(true) => Err(CoreError::ContextNotDisposed(browser_context_id)),
                Err(error) => {
                    tracing::warn!(target: "flashbrowse_core::session", %error, "could not verify isolated context disposal");
                    Ok(())
                }
            };
        }
        let still_listed = match self.context_is_listed(&browser_context_id).await {
            Ok(listed) => listed,
            Err(error) => {
                tracing::warn!(target: "flashbrowse_core::session", %error, "could not verify isolated context disposal");
                return Ok(());
            }
        };
        if !still_listed {
            return Ok(());
        }
        tracing::warn!(target: "flashbrowse_core::session", browser_context_id, "Chrome still lists the context after disposal; retrying once");
        cleanup.browser_context_id = Some(browser_context_id.clone());
        if let Err(error) = cleanup.dispose().await {
            // Chrome can finish the removal between the check and the retry and
            // then answer "not found", which is the outcome we wanted. The
            // re-check below decides, so keep the guard armed for now.
            tracing::debug!(target: "flashbrowse_core::session", %error, "the isolated context disposal retry reported an error");
            cleanup.browser_context_id = Some(browser_context_id.clone());
        }
        match self.context_is_listed(&browser_context_id).await {
            Ok(true) => {
                cleanup.browser_context_id = Some(browser_context_id.clone());
                Err(CoreError::ContextNotDisposed(browser_context_id))
            }
            Ok(false) => Ok(()),
            Err(error) => {
                tracing::warn!(target: "flashbrowse_core::session", %error, "could not verify the isolated context disposal retry");
                cleanup.browser_context_id = Some(browser_context_id.clone());
                Ok(())
            }
        }
    }

    /// True when Chrome still reports this isolated context.
    async fn context_is_listed(&self, browser_context_id: &str) -> Result<bool, CoreError> {
        #[cfg(test)]
        match CONTEXT_VERIFY_MODE.load(std::sync::atomic::Ordering::Relaxed) {
            VERIFY_ERRORS => {
                return Err(CoreError::NavigationFailed(
                    "injected Target.getBrowserContexts failure".to_string(),
                ))
            }
            VERIFY_ALWAYS_LISTED => return Ok(true),
            _ => {}
        }
        let listed = target::get_browser_contexts(&self.client).await?;
        Ok(listed
            .browser_context_ids
            .iter()
            .any(|id| id == browser_context_id))
    }
}

/// Test-only override for the disposal verification.
///
/// `Target.getBrowserContexts` cannot be made to fail, or to keep listing a
/// context Chrome has dropped, while `Target.disposeBrowserContext` succeeds:
/// both travel the same client and the same browser. So the two verification
/// outcomes are injected. Without this the advisory and `ContextNotDisposed`
/// branches have no coverage at all, because the real browser always answers.
#[cfg(test)]
pub(crate) const VERIFY_REAL: u8 = 0;
#[cfg(test)]
pub(crate) const VERIFY_ERRORS: u8 = 1;
#[cfg(test)]
pub(crate) const VERIFY_ALWAYS_LISTED: u8 = 2;

#[cfg(test)]
static CONTEXT_VERIFY_MODE: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);

#[cfg(test)]
pub(crate) fn set_context_verify_mode_for_tests(mode: u8) {
    CONTEXT_VERIFY_MODE.store(mode, std::sync::atomic::Ordering::Relaxed);
}

/// Dropping an isolated session without an explicit close must still dispose
/// its browser context.
///
/// `shutdown` and `close_isolated_context` take the id first, so this only runs
/// on the paths that abandon a session: a cancelled MCP teardown, a panic, or a
/// caller that simply drops the value. Without it the context survives until
/// the CDP connection drops, which is a leak for as long as the browser lives.
impl Drop for CdpSession {
    fn drop(&mut self) {
        let Some(browser_context_id) = self.browser_context_id.take() else {
            return;
        };
        let client = Arc::clone(&self.client);
        let schedule = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            match flashbrowse_cdp::runtime::spawn(async move {
                match flashbrowse_cdp::runtime::run(target::dispose_browser_context(
                    &client,
                    &browser_context_id,
                ))
                .await
                {
                    Ok(Ok(())) => {}
                    Ok(Err(error)) | Err(error) => {
                        tracing::warn!(%error, "deferred isolated browser context cleanup failed");
                    }
                }
            }) {
                Ok(_task) => {}
                Err(error) => {
                    tracing::warn!(%error, "could not schedule isolated browser context cleanup");
                }
            }
        }));
        if let Err(payload) = schedule {
            flashbrowse_cdp::runtime::discard_panic_payload(payload);
        }
    }
}

/// Check that an attach endpoint answers, without opening a page.
///
/// A server that was told to attach to an endpoint has to fail at startup: an
/// endpoint that cannot be reached, or a CA file that cannot be parsed, used
/// to surface only on the first tool call that needed the browser, so
/// `initialize` and `tools/list` succeeded against a browser that was never
/// there.
pub async fn probe_attach_endpoint(config: &SessionConfig) -> Result<(), CoreError> {
    let tls = config.tls_options();
    // The trust configuration is built even when nothing is attached, so a CA
    // file that cannot be parsed is reported here as well.
    if let Some(path) = tls.ca_file.as_deref() {
        flashbrowse_tls::ca_certificates(path).map_err(|error| {
            CoreError::AttachUnreachable(format!(
                "the CA file {} cannot be used: {error}",
                path.display()
            ))
        })?;
    }
    if let Some(endpoint) = config.cdp_url.as_deref() {
        let ws_url =
            flashbrowse_cdp::protocol::browser::resolve_websocket_url_with_tls(endpoint, &tls)
                .await
                .map_err(|error| {
                    CoreError::AttachUnreachable(format!("{endpoint} did not answer: {error}"))
                })?;
        if endpoint.starts_with("ws://") || endpoint.starts_with("wss://") {
            // A direct browser WebSocket URL is handed back without a
            // request, so nothing has answered yet. The connection is opened
            // and closed again: that is the proof that the endpoint is there.
            let client = CdpClient::connect_with_tls(&ws_url, &tls)
                .await
                .map_err(|error| {
                    CoreError::AttachUnreachable(format!("{endpoint} did not answer: {error}"))
                })?;
            client.shutdown();
        }
    }
    Ok(())
}

/// Check every attach endpoint of an engine configuration.
///
/// The Chrome endpoint and the trust configuration are checked by
/// [`probe_attach_endpoint`]. A Firefox WebDriver BiDi endpoint is a WebSocket
/// URL, so it is opened and closed for the same reason: a server that was
/// told to attach has to fail at startup rather than on the first tool call.
pub async fn probe_attach_endpoints(config: &EngineSessionConfig) -> Result<(), CoreError> {
    probe_attach_endpoint(&config.base).await?;
    if let Some(endpoint) = config.bidi_url.as_deref() {
        let client =
            flashbrowse_bidi::BidiClient::connect_with_tls(endpoint, &config.base.tls_options())
                .await
                .map_err(|error| {
                    CoreError::AttachUnreachable(format!("{endpoint} did not answer: {error}"))
                })?;
        // The probe connection is closed with a closing handshake, not
        // dropped: an endpoint that allows one client per session frees the
        // slot only when it sees the close frame, and the session this probe
        // is about to attach to would otherwise be refused.
        client.close().await;
    }
    Ok(())
}
