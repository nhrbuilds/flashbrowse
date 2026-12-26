use super::*;
use crate::capabilities::{DialogSupport, EngineCapabilities, Feature};
use crate::observability_session::status_has_body;
use crate::session::navigation_identity::attach_lands_on_settled_document;
use crate::session::{record_attach, warn_insecure_tls, MediaEmulation};
use url::Url;

/// Join the WebDriver BiDi session path onto an endpoint.
///
/// The session segment is added only when the endpoint carries no path of its
/// own. A hosted endpoint keeps its own path, its query and its credentials,
/// so appending to it would corrupt the URL.
pub(in crate::session) fn bidi_session_url(ws_url: &str) -> String {
    let Ok(mut parsed) = Url::parse(ws_url) else {
        // A URL the parser rejects keeps the previous behaviour.
        let trimmed = ws_url.trim_end_matches('/');
        return if trimmed.ends_with("/session") {
            ws_url.to_string()
        } else {
            format!("{trimmed}/session")
        };
    };
    let path = parsed.path().to_string();
    if path.is_empty() || path == "/" {
        parsed.set_path("/session");
    }
    parsed.to_string()
}

/// Why a BiDi session could not be set up.
///
/// The distinction exists for one caller. A fresh launch whose context
/// acquisition ran out of its budget while Firefox kept discarding contexts
/// may replace the browser it started; nothing else is retried.
pub(super) enum SetupFailure {
    /// The startup context acquisition gave up. The browser this session
    /// launched has already been shut down by the time this is returned.
    StartupExhausted(CoreError),
    /// Anything else: the caller's failure, reported as it is.
    Other(CoreError),
}

impl From<CoreError> for SetupFailure {
    fn from(error: CoreError) -> Self {
        SetupFailure::Other(error)
    }
}

impl From<flashbrowse_bidi::BidiError> for SetupFailure {
    fn from(error: flashbrowse_bidi::BidiError) -> Self {
        SetupFailure::Other(CoreError::Bidi(error))
    }
}

impl SetupFailure {
    pub(super) fn into_core_error(self) -> CoreError {
        match self {
            SetupFailure::StartupExhausted(error) | SetupFailure::Other(error) => error,
        }
    }
}

impl BidiSession {
    pub(in crate::session) async fn launch(config: EngineSessionConfig) -> Result<Self, CoreError> {
        config.validate_engine()?;
        if let Some(endpoint) = config.bidi_url.as_deref() {
            return Self::attach(endpoint.to_string(), None, &config).await;
        }
        if config.base.engine == BrowserEngine::Ladybird {
            return Self::launch_ladybird(&config).await;
        }
        // A browser that never yields an addressable context inside the
        // startup budget is replaced once, the way the Chrome launch replaces a
        // browser whose network service never serves. A second browser that
        // does the same is reported: that is the host's condition, not a cold
        // start. An attached browser is never relaunched.
        let mut replaced = false;
        loop {
            let (firefox, client) =
                flashbrowse_bidi::launch_connected_firefox(FirefoxLaunchOptions {
                    firefox_path: config.firefox_path.clone(),
                    headless: true,
                    remote_debugging_port: 0,
                    user_data_dir: config.user_data_dir.clone(),
                    persistent: config.persistent,
                    extra_args: config.extra_args.clone(),
                })
                .await?;
            let ws_url = firefox.ws_url().to_string();
            let client = Arc::new(client);
            match Self::setup_session(
                Some(firefox),
                None,
                client,
                ws_url,
                None,
                None,
                &config,
                true,
            )
            .await
            {
                Ok(sess) => return Ok(sess),
                Err(SetupFailure::StartupExhausted(error)) if !replaced => {
                    replaced = true;
                    tracing::warn!(
                        target: "flashbrowse_core::session",
                        %error,
                        "Firefox never yielded an addressable context; relaunching the browser once"
                    );
                }
                Err(failure) => return Err(failure.into_core_error()),
            }
        }
    }

    /// Start a managed Ladybird WebDriver service, create its classic session
    /// with a BiDi endpoint, and attach to that endpoint.
    ///
    /// The service is started with a writable `XDG_RUNTIME_DIR` (it creates its
    /// session socket there and fails to start without one) and with an
    /// `XDG_DOWNLOAD_DIR` this session controls. The classic session is
    /// deleted when the session shuts down, and kept when it detaches.
    async fn launch_ladybird(config: &EngineSessionConfig) -> Result<Self, CoreError> {
        let download_dir = download_directory(&config.base);
        let (process, client) =
            flashbrowse_bidi::launch_connected_ladybird(flashbrowse_bidi::LadybirdLaunchOptions {
                driver_path: config.ladybird_path.clone(),
                no_sandbox: config.ladybird_no_sandbox,
                download_dir,
            })
            .await?;
        let ws_url = process.ws_url().to_string();
        let client = Arc::new(client);
        Self::setup_session(
            None,
            Some(process),
            client,
            ws_url,
            None,
            None,
            config,
            true,
        )
        .await
        .map_err(SetupFailure::into_core_error)
    }

    pub(in crate::session) async fn attach(
        ws_url: String,
        target_id: Option<String>,
        config: &EngineSessionConfig,
    ) -> Result<Self, CoreError> {
        Self::attach_with_target_url(ws_url, target_id, None, config).await
    }

    pub(in crate::session) async fn attach_with_target_url(
        ws_url: String,
        target_id: Option<String>,
        expected_url: Option<String>,
        config: &EngineSessionConfig,
    ) -> Result<Self, CoreError> {
        config.validate_engine()?;
        let normalized_ws = bidi_session_url(&ws_url);
        warn_insecure_tls(&normalized_ws, config.base.wss_insecure);
        let started = std::time::Instant::now();
        let client = Arc::new(
            BidiClient::connect_with_tls(&normalized_ws, &config.base.tls_options()).await?,
        );
        record_attach(&normalized_ws, started, config.base.wss_insecure);
        Self::setup_session(
            None,
            None,
            client,
            normalized_ws,
            target_id,
            expected_url,
            config,
            false,
        )
        .await
        .map_err(SetupFailure::into_core_error)
    }

    // The managed browser is one of two kinds, and which one is a parameter
    // rather than a field of a struct the callers would each have to build.
    #[allow(clippy::too_many_arguments)]
    pub(super) async fn setup_session(
        firefox: Option<FirefoxProcess>,
        ladybird: Option<LadybirdProcess>,
        client: Arc<BidiClient>,
        ws_url: String,
        target_context: Option<String>,
        expected_target_url: Option<String>,
        config: &EngineSessionConfig,
        is_fresh_launch: bool,
    ) -> Result<Self, SetupFailure> {
        // Ladybird creates its BiDi session from classic WebDriver and refuses
        // `session.new` on the endpoint it hands out, so the session that is
        // already there is adopted and never ended. Every other engine keeps
        // creating its own session, exactly as before.
        let adopt = config.base.engine == BrowserEngine::Ladybird;
        let mut ladybird = ladybird;
        let cleanup_client = Arc::clone(&client);
        let mut new_session = None;
        if adopt {
            new_session = Some((
                session::NewSessionResult {
                    session_id: session_id_of(&ws_url),
                    capabilities: ladybird
                        .as_ref()
                        .map(|process| process.capabilities().clone())
                        .unwrap_or(serde_json::Value::Null),
                },
                None,
            ));
        } else {
            for attempt in 0..5u32 {
                match new_session_with_cleanup(client.clone()).await {
                    Ok((res, guard)) => {
                        new_session = Some((res, Some(guard)));
                        break;
                    }
                    Err(err)
                        if attempt < 4
                            && err
                                .to_string()
                                .contains("Maximum number of active sessions") =>
                    {
                        tokio::time::sleep(Duration::from_millis(80)).await;
                    }
                    Err(err) => {
                        if let Some(mut ff) = firefox {
                            ff.shutdown().await;
                        }
                        if let Some(mut process) = ladybird {
                            process.shutdown().await;
                        }
                        return Err(SetupFailure::Other(err));
                    }
                }
            }
        }
        let (new_sess, mut cleanup) = match new_session {
            Some(session) => session,
            None => {
                if let Some(mut ff) = firefox {
                    ff.shutdown().await;
                }
                return Err(SetupFailure::Other(CoreError::NavigationFailed(
                    "could not start Firefox WebDriver BiDi session".into(),
                )));
            }
        };

        let result = async {
            let bidi_session_id = new_sess.session_id.clone();
            let mut default_ua = new_sess
                .capabilities
                .get("userAgent")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();

            let (context_id, target_user_context, activate_before_first_navigation) =
                if let Some(ctx) = target_context {
                    let tree = browsing_context::get_tree_with_timeout(
                        &client,
                        None,
                        Some(0),
                        STARTUP_TIMEOUT,
                    )
                    .await?;
                    let found =
                        resolve_attach_context(&tree, &ctx, expected_target_url.as_deref())?;
                    (found.context.clone(), found.user_context.clone(), false)
                } else if is_fresh_launch && !adopt {
                    // The tree read, the liveness probe and the tab create are one
                    // startup step: a browser that is still starting can discard
                    // the context it published, and the recovery belongs with the
                    // read. A fresh launch owns the browser, so a dead context is
                    // replaced.
                    match browsing_context::context_for_startup_detailed(&client).await {
                        Ok(startup) => (
                            startup.context,
                            startup.user_context,
                            startup.created_in_background,
                        ),
                        // A browser that never yields an addressable context
                        // inside the startup budget is a browser this launch
                        // may replace; the caller decides.
                        Err(error) if browsing_context::is_startup_exhausted(&error) => {
                            return Err(SetupFailure::StartupExhausted(CoreError::Bidi(error)));
                        }
                        Err(error) => return Err(SetupFailure::Other(CoreError::Bidi(error))),
                    }
                } else {
                    // An attach has no target context, so the browser's first
                    // addressable context is used as it is. Nothing here may
                    // navigate it: that document belongs to whoever attached.
                    let (context, user_context) =
                        browsing_context::context_for_attach(&client).await?;
                    (context, user_context, false)
                };

            // An adopted session reports no capabilities over BiDi, so the
            // user agent is read from the page instead. It is only used to
            // rewrite a Windows stealth profile, and an empty value is
            // handled there.
            if default_ua.is_empty() {
                if let Ok(result) =
                    script::evaluate(&client, &context_id, "navigator.userAgent", false).await
                {
                    if let Some(ua) = result.value.as_str() {
                        default_ua = ua.to_string();
                    }
                }
            }

            let mut sess = Self::build_on_client(BuildClientParams {
                firefox,
                ladybird: &mut ladybird,
                client,
                ws_url,
                bidi_session_id,
                context_id,
                target_user_context,
                owned_user_context: None,
                default_ua,
                config,
                set_default_viewport: is_fresh_launch,
                activate_before_first_navigation,
            })
            .await?;

            if !is_fresh_launch {
                // A re-attach that lands on the document a previous process
                // already settled proves that from the recorded identity and
                // skips the wait; a popup, a new tab or a reload has a new
                // identity and waits in full.
                let skipped = attach_lands_on_settled_document(
                    &sess.driver,
                    config.base.settled_identity.as_ref(),
                )
                .await;
                if !skipped {
                    sess.wait_for_popup_settle().await?;
                }
                sess.refresh_title_url().await;
                sess.rebuild_tree().await?;
                // A navigation that committed between the identity read and
                // the tree fetch would leave a document that never had its
                // quiet window. The skipped wait is re-proved here, and a
                // mismatch waits in full, exactly like a fresh attach.
                if skipped
                    && !attach_lands_on_settled_document(
                        &sess.driver,
                        config.base.settled_identity.as_ref(),
                    )
                    .await
                {
                    sess.wait_for_popup_settle().await?;
                    sess.refresh_title_url().await;
                    sess.rebuild_tree().await?;
                }
            }
            Ok(sess)
        }
        .await;

        match result {
            Ok(sess) => {
                if let Some(guard) = cleanup.as_mut() {
                    guard.disarm();
                }
                Ok(sess)
            }
            Err(error) => {
                match cleanup.as_mut() {
                    Some(guard) => guard.end().await,
                    // An adopted session is not ended. The socket is closed
                    // with a closing handshake instead, so an endpoint that
                    // allows one client per session can take the next one.
                    None => cleanup_client.close().await,
                }
                if let Some(mut process) = ladybird {
                    process.shutdown().await;
                }
                Err(error)
            }
        }
    }

    pub(super) async fn build_on_client(params: BuildClientParams<'_>) -> Result<Self, CoreError> {
        let BuildClientParams {
            firefox,
            ladybird,
            client,
            ws_url,
            bidi_session_id,
            context_id,
            target_user_context,
            owned_user_context,
            default_ua,
            config,
            set_default_viewport,
            activate_before_first_navigation,
        } = params;
        let engine = config.base.engine;
        let capabilities = EngineCapabilities::for_engine(engine);
        // Only a session this process created may be ended. An adopted one
        // belongs to whoever created it, and a persistent session re-attaches
        // to it later.
        let owns_session = engine != BrowserEngine::Ladybird;
        let (stop_tx, stop_rx) = tokio::sync::watch::channel(());

        let download_dir = download_directory(config);
        std::fs::create_dir_all(&download_dir).map_err(|error| {
            CoreError::NavigationFailed(format!("cannot create download directory: {error}"))
        })?;
        let scoped_user_contexts = target_user_context.as_deref().map(|context| [context]);
        let user_contexts = scoped_user_contexts
            .as_ref()
            .map(|contexts| contexts.as_slice());
        let _ =
            browser::set_download_behavior(&client, &download_dir.to_string_lossy(), user_contexts)
                .await;

        let _ = network::add_data_collector(&client, 1_048_576, user_contexts).await;

        // Local state first: none of this talks to the browser.
        let intercept = BidiInterceptController::new(client.clone(), context_id.clone());
        let net = BidiNetActivity::new();
        let console_dropped: Arc<Mutex<u64>> = Arc::new(Mutex::new(0u64));
        let console_entries: Arc<Mutex<VecDeque<ConsoleEntry>>> =
            Arc::new(Mutex::new(VecDeque::with_capacity(64)));
        let network_entries: Arc<Mutex<VecDeque<NetworkEntry>>> =
            Arc::new(Mutex::new(VecDeque::with_capacity(64)));
        let dialog_state = Arc::new(Mutex::new(DialogState {
            policy: config.dialog_policy,
            ..DialogState::default()
        }));
        let downloads: DownloadTracker = Arc::default();
        let popups = BidiPopupTracker::default();

        // Then the local receivers, BEFORE the event stream is switched on. A
        // broadcast channel only delivers events emitted after `subscribe`, so
        // registering them after `session::subscribe` silently dropped whatever
        // the browser emitted while setup was still running: a console entry, a
        // child context, a dialog, or a blocked request that nothing would ever
        // answer. The Chrome path subscribes before navigating for the same
        // reason (see `session/navigation.rs`).
        let blocked_request_observer = install_bidi_observers(ObserverSetup {
            client: &client,
            context_id: context_id.clone(),
            intercept: intercept.clone(),
            net: net.clone(),
            console_entries: console_entries.clone(),
            console_dropped: console_dropped.clone(),
            network_entries: network_entries.clone(),
            dialog_state: dialog_state.clone(),
            downloads: downloads.clone(),
            popups: popups.clone(),
            download_dir: download_dir.clone(),
            stop: stop_rx,
        });

        // Invariant: the receivers above exist before the stream is switched on.
        // Debug builds (which is what the tests run) turn a reordering of this
        // function into a failure instead of silently dropped events.
        debug_assert!(
            client.events().has_subscriber("network.beforeRequestSent")
                && client.events().has_subscriber("log.entryAdded")
                && client
                    .events()
                    .has_subscriber("browsingContext.contextCreated"),
            "BiDi local receivers must exist before the event stream is enabled"
        );

        session::subscribe_with_timeout(
            &client,
            &[
                "log.entryAdded",
                "network.beforeRequestSent",
                "network.responseCompleted",
                "network.fetchError",
                "browsingContext.userPromptOpened",
                "browsingContext.contextCreated",
                "browsingContext.downloadWillBegin",
                "browsingContext.downloadEnd",
                "browsingContext.domContentLoaded",
                "browsingContext.load",
            ],
            None,
            STARTUP_TIMEOUT,
        )
        .await?;

        if set_default_viewport {
            let _ =
                browsing_context::set_viewport(&client, &context_id, Some((1280, 800)), Some(1.0))
                    .await;
        }

        let stealth_body = stealth_script(config.stealth_profile);
        let preload_stealth = format!("() => {{ {stealth_body} }}");
        script::add_preload_script_with_timeout(
            &client,
            &preload_stealth,
            Some(&[context_id.as_str()]),
            STARTUP_TIMEOUT,
        )
        .await?;

        // Must be installed before any page script runs, otherwise a closed
        // shadow root is already unreachable by the time the AX walk runs.
        // Registered for the whole session rather than this context: a popup or
        // a tab opened later needs the hook too, and the wrapper is idempotent.
        // A document that had already loaded before this preload existed (an
        // attach to an older persistent session, an adopted popup) keeps its
        // closed roots invisible until its next navigation.
        let preload_closed_shadow = format!("() => {{ {BIDI_CLOSED_SHADOW_PRELOAD} }}");
        script::add_preload_script_with_timeout(
            &client,
            &preload_closed_shadow,
            None,
            STARTUP_TIMEOUT,
        )
        .await?;

        if settle_shadow_enabled() {
            let preload_diag = format!("() => {{ {SETTLE_DIAGNOSTICS_SCRIPT} }}");
            let _ = script::add_preload_script_with_timeout(
                &client,
                &preload_diag,
                Some(&[context_id.as_str()]),
                STARTUP_TIMEOUT,
            )
            .await;
        }

        if config.stealth_profile == StealthProfile::Windows {
            // The Windows profile is a user-agent override, so an engine
            // without one refuses the profile instead of pretending to apply
            // it.
            capabilities.require(Feature::EmulateUserAgent)?;
            let win_ua = rewrite_firefox_windows_ua(&default_ua);
            let _ = emulation::set_user_agent_override(
                &client,
                Some(&[context_id.as_str()]),
                Some(&win_ua),
            )
            .await;
        }

        // Last, because this is what starts producing
        // `network.beforeRequestSent` for blocked requests: the receiver that
        // answers them is live by now, so no blocked request can be stranded.
        intercept
            .set_blocklist(blocked_patterns(config.resource_policy))
            .await?;

        // An engine that can neither report nor answer a prompt gets the
        // shim, so no prompt can open and wedge the session.
        if capabilities.dialogs() == DialogSupport::PreloadShim {
            crate::session::bidi::dialog_shim::install_dialog_shim(
                &client,
                &context_id,
                config.dialog_policy,
            )
            .await?;
        }

        let driver = BiDiDriver::new(client.clone(), context_id.clone(), intercept.clone());

        let sess = Self {
            timeouts: config.timeouts,
            firefox,
            ladybird: ladybird.take(),
            engine,
            capabilities,
            owns_session,
            ws_url,
            client,
            bidi_session_id,
            context_id,
            target_user_context,
            owned_user_context,
            resource_policy: config.resource_policy,
            allow_file: config.allow_file,
            intercept,
            faithful_render_lock: Arc::new(tokio::sync::Mutex::new(())),
            faithful_render_restore_needed: Arc::new(AtomicBool::new(false)),
            driver,
            net,
            activate_before_first_navigation,
            action_map: ActionMap::new(),
            action_space: ActionIdSpace::new(),
            expected_action_ids: None,
            document_keyer: DocumentKeyer::new(),
            action_labels: ActionLabels::new(),
            title: String::new(),
            url: String::new(),
            last_tree: String::new(),
            last_nodes: Vec::new(),
            depth_omitted: (0, 0),
            last_settle: None,
            dialog_state,
            downloads,
            download_dir,
            popups,
            console_entries,
            console_dropped,
            network_entries,
            extra_headers: HashMap::new(),
            media_emulation: MediaEmulation::default(),
            granted_permissions: Arc::default(),
            _blocked_request_observer: blocked_request_observer,
            _stop_tx: stop_tx,
        };
        // The media, offline and touch overrides are per-session state, so
        // they are applied on every launch and every attach. Firefox has no
        // command for them, so a session that asks for one fails here with
        // an explicit error rather than carrying a state the engine ignores.
        let mut sess = sess;
        let media = config.media_emulation.clone();
        sess.apply_media_emulation(&media).await?;
        Ok(sess)
    }

    pub(in crate::session) fn pid(&self) -> Option<u32> {
        self.firefox
            .as_ref()
            .and_then(|f| f.pid())
            .or_else(|| self.ladybird.as_ref().and_then(|process| process.pid()))
    }

    pub(in crate::session) fn user_data_dir(&self) -> Option<&PathBuf> {
        self.firefox
            .as_ref()
            .map(|f| f.user_data_dir())
            .or_else(|| self.ladybird.as_ref().map(|process| process.runtime_dir()))
    }

    pub(in crate::session) fn detached_metadata(&self) -> EngineDetachedSession {
        EngineDetachedSession {
            engine: self.engine,
            browser_ws_url: self.ws_url.clone(),
            target_id: self.context_id.clone(),
            pid: self.pid().unwrap_or(0),
            user_data_dir: self.user_data_dir().cloned().unwrap_or_default(),
            resource_policy: self.resource_policy,
        }
    }

    /// Gracefully end the WebDriver BiDi session before detaching Firefox so
    /// subsequent CLI processes can call `session.new` and re-attach.
    ///
    /// A session this process did not create is not ended: it is left for the
    /// next process, which adopts it again.
    pub(in crate::session) async fn detach_async(
        mut self,
    ) -> Result<EngineDetachedSession, CoreError> {
        let metadata = self.detached_metadata();
        if self.owns_session {
            if let Err(error) = session::end(&self.client).await {
                self.client.shutdown();
                return Err(error.into());
            }
        }
        if let Some(ff) = self.firefox.take() {
            if let Some((child, _dir)) = ff.detach() {
                std::mem::forget(child);
            }
        }
        if let Some(process) = self.ladybird.take() {
            if let Some((child, _dir)) = process.detach() {
                std::mem::forget(child);
            }
        }
        self.client.close().await;
        Ok(metadata)
    }

    pub(in crate::session) async fn shutdown(mut self) {
        if let Some(mut process) = self.ladybird.take() {
            // A managed service owns its classic session: the socket is
            // closed first, then the session is deleted and the service
            // stopped.
            self.client.close().await;
            process.shutdown().await;
            return;
        }
        if self.firefox.is_none() {
            if let Some(uc) = self.owned_user_context.take() {
                let mut cleanup = BidiContextCleanup::new(self.client.clone(), uc);
                if let Err(error) = cleanup.dispose().await {
                    tracing::warn!(target: "flashbrowse_core::session", %error, "Firefox userContext disposal failed");
                }
                return;
            }
            // Attached (non-owned) session: end the BiDi session only when
            // this process created it, and never terminate the browser.
            if self.owns_session {
                let _ = session::end(&self.client).await;
            }
            self.client.close().await;
            return;
        }
        let _ = session::end(&self.client).await;
        self.client.shutdown();
        if let Some(mut ff) = self.firefox.take() {
            ff.shutdown().await;
        }
    }

    pub(in crate::session) async fn close_isolated_context(mut self) -> Result<(), CoreError> {
        let Some(uc) = self.owned_user_context.take() else {
            self.shutdown().await;
            return Ok(());
        };
        let mut cleanup = BidiContextCleanup::new(self.client.clone(), uc);
        cleanup.dispose().await?;
        Ok(())
    }
}

async fn new_session_with_cleanup(
    client: Arc<BidiClient>,
) -> Result<(session::NewSessionResult, BidiSessionEndGuard), CoreError> {
    let (tx, rx) = tokio::sync::oneshot::channel();
    let operation_client = client.clone();
    flashbrowse_bidi::runtime::spawn(async move {
        let result = session::new_with_timeout(&operation_client, STARTUP_TIMEOUT)
            .await
            .map(|new_session| {
                (
                    new_session,
                    BidiSessionEndGuard::new(operation_client.clone()),
                )
            });
        // If setup was cancelled while session.new was in flight, sending
        // fails and dropping the returned guard schedules session.end.
        let _ = tx.send(result);
    })?;
    rx.await
        .map_err(|_| {
            CoreError::NavigationFailed("Firefox BiDi session creation was cancelled".into())
        })?
        .map_err(CoreError::from)
}

struct BidiSessionEndGuard {
    client: Arc<BidiClient>,
    armed: bool,
}

impl BidiSessionEndGuard {
    fn new(client: Arc<BidiClient>) -> Self {
        Self {
            client,
            armed: true,
        }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }

    async fn end(&mut self) {
        if !self.armed {
            return;
        }
        self.armed = false;
        if let Err(error) = session::end(&self.client).await {
            tracing::warn!(target: "flashbrowse_core::session", %error, "Firefox BiDi session setup cleanup failed");
        }
        self.client.shutdown();
    }
}

impl Drop for BidiSessionEndGuard {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        self.armed = false;
        let client = self.client.clone();
        let fallback = client.clone();
        let scheduled = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            flashbrowse_bidi::runtime::spawn(async move {
                if let Err(error) = session::end(&client).await {
                    tracing::warn!(target: "flashbrowse_core::session", %error, "Firefox BiDi session cancellation cleanup failed");
                }
                client.shutdown();
            })
        }));
        if !matches!(scheduled, Ok(Ok(_))) {
            fallback.shutdown();
        }
    }
}

fn resolve_attach_context<'a>(
    contexts: &'a [browsing_context::ContextInfo],
    context_id: &str,
    expected_url: Option<&str>,
) -> Result<&'a browsing_context::ContextInfo, CoreError> {
    if let Some(context) = contexts
        .iter()
        .find(|context| context.parent.is_none() && context.context == context_id)
    {
        return Ok(context);
    }

    let Some(expected_url) = expected_url else {
        return Err(CoreError::NavigationFailed(format!(
            "Firefox browsing context {context_id} changed and no expected URL was stored"
        )));
    };
    let mut matches = contexts
        .iter()
        .filter(|context| context.parent.is_none() && context.url == expected_url);
    let Some(context) = matches.next() else {
        return Err(CoreError::NavigationFailed(format!(
            "Firefox browsing context {context_id} changed and no tab matches stored URL {expected_url:?}"
        )));
    };
    if matches.next().is_some() {
        return Err(CoreError::NavigationFailed(format!(
            "Firefox browsing context {context_id} changed and multiple tabs match stored URL {expected_url:?}"
        )));
    }
    Ok(context)
}

/// The session id an endpoint URL carries.
///
/// Ladybird's endpoint is `ws://127.0.0.1:<port>/session/<id>`, so the last
/// path segment is the id of the session that is adopted. An endpoint without
/// one (`ws://host/session`) keeps its last segment as the name.
fn session_id_of(ws_url: &str) -> String {
    ws_url
        .trim_end_matches('/')
        .rsplit('/')
        .next()
        .filter(|segment| !segment.is_empty())
        .unwrap_or("adopted")
        .to_string()
}

fn rewrite_firefox_windows_ua(raw_ua: &str) -> String {
    if let Some((prefix, suffix)) = raw_ua.split_once("Mozilla/5.0 (") {
        if let Some((_, tail)) = suffix.split_once(')') {
            return format!("{prefix}Mozilla/5.0 (Windows NT 10.0; Win64; x64; rv:161.0){tail}");
        }
    }
    "Mozilla/5.0 (Windows NT 10.0; Win64; x64; rv:161.0) Gecko/20100101 Firefox/161.0".to_string()
}

pub(super) struct BuildClientParams<'a> {
    pub(super) firefox: Option<FirefoxProcess>,
    /// The managed Ladybird service, taken into the session when it is built.
    pub(super) ladybird: &'a mut Option<LadybirdProcess>,
    pub(super) client: Arc<BidiClient>,
    pub(super) ws_url: String,
    pub(super) bidi_session_id: String,
    pub(super) context_id: String,
    pub(super) target_user_context: Option<String>,
    pub(super) owned_user_context: Option<String>,
    pub(super) default_ua: String,
    pub(super) config: &'a EngineSessionConfig,
    pub(super) set_default_viewport: bool,
    /// Whether the context was created in the background by the startup
    /// escalation and still has to be brought to the front.
    pub(super) activate_before_first_navigation: bool,
}

struct ObserverSetup<'a> {
    client: &'a Arc<BidiClient>,
    context_id: String,
    intercept: BidiInterceptController,
    net: BidiNetActivity,
    console_entries: Arc<Mutex<VecDeque<ConsoleEntry>>>,
    /// How many console entries the cap dropped.
    console_dropped: Arc<Mutex<u64>>,
    network_entries: Arc<Mutex<VecDeque<NetworkEntry>>>,
    dialog_state: Arc<Mutex<DialogState>>,
    downloads: DownloadTracker,
    popups: BidiPopupTracker,
    /// The directory the browser writes downloads into.
    ///
    /// WebDriver BiDi has no download progress event, so the byte counts
    /// are measured from the file the browser wrote.
    download_dir: std::path::PathBuf,
    stop: tokio::sync::watch::Receiver<()>,
}

fn install_bidi_observers(setup: ObserverSetup<'_>) -> Arc<BidiEventObserver> {
    let ObserverSetup {
        client,
        context_id,
        intercept,
        net,
        console_entries,
        console_dropped,
        network_entries,
        dialog_state,
        downloads,
        popups,
        ref download_dir,
        stop,
    } = setup;
    let tracked_contexts = Arc::new(std::sync::RwLock::new(HashSet::from([context_id.clone()])));

    // A request that an intercept blocks waits for an answer: the browser
    // holds it in its blocked request map until the client calls continue,
    // fail or provide. An unanswered request never proceeds, so the document
    // that needs it never finishes loading and a navigation waits forever.
    //
    // This observer runs inline on the reader task, so no event can be lost
    // or reordered before the answer is sent, and it answers every blocked
    // request whatever its context is: an intercept on a context covers the
    // requests of its frames too, and a frame context can be created before
    // the tracker below has seen it. The tracked filter further down decides
    // what is observed, never what is answered.
    let answer_client = Arc::clone(client);
    let answer_intercept = intercept.clone();
    let (blocked_tx, mut blocked_rx) = tokio::sync::mpsc::unbounded_channel();
    let answerer_controller = answer_intercept.clone();
    let answerer_sender = Arc::clone(&answer_client);
    spawn_bidi_supervised(client, async move {
        while let Some(params) = blocked_rx.recv().await {
            handle_blocked_request(&answerer_controller, &answerer_sender, &params).await;
        }
    });
    let blocked_shutdown = Arc::clone(client);
    let blocked_request_observer =
        client
            .events()
            .observe(&["network.beforeRequestSent"], move |_method, params| {
                if params.get("isBlocked").and_then(Value::as_bool) != Some(true) {
                    return;
                }
                if blocked_tx.send(params.clone()).is_err() {
                    tracing::error!(
                        "blocked-request answerer stopped; shutting down the Firefox session"
                    );
                    blocked_shutdown.shutdown();
                }
            });

    // Track child frames (e.g. same-origin/cross-origin iframes) belonging to this tab.
    {
        let mut rx = client.events().subscribe("browsingContext.contextCreated");
        let mut s = stop.clone();
        let tracked = tracked_contexts.clone();
        spawn_bidi_supervised(client, async move {
            while let Some(ev) = bidi_recv_until_stop(&mut rx, &mut s).await {
                let Some(ctx) = ev.get("context").and_then(Value::as_str) else {
                    continue;
                };
                if let Some(parent) = ev.get("parent").and_then(Value::as_str) {
                    if let Ok(mut set) = tracked.write() {
                        if set.contains(parent) {
                            set.insert(ctx.to_string());
                        }
                    }
                }
            }
        });
    }

    // Console logs
    {
        let mut rx = client.events().subscribe("log.entryAdded");
        let mut s = stop.clone();
        let tracked = tracked_contexts.clone();
        spawn_bidi_supervised(client, async move {
            while let Some(ev) = bidi_recv_until_stop(&mut rx, &mut s).await {
                if let Some(ev_ctx) = ev
                    .get("source")
                    .and_then(|src| src.get("context"))
                    .and_then(Value::as_str)
                {
                    if tracked
                        .read()
                        .map(|set| !set.contains(ev_ctx))
                        .unwrap_or(false)
                    {
                        continue;
                    }
                }
                let kind = ev.get("type").and_then(Value::as_str).unwrap_or("console");
                let raw_level = ev.get("level").and_then(Value::as_str).unwrap_or("info");
                let level = if kind == "javascript" && raw_level == "error" {
                    "exception".to_string()
                } else {
                    match ev.get("method").and_then(Value::as_str) {
                        // Firefox reports every `console.*` call with the
                        // level `info` and names the call in `method`. The
                        // level filter names the call, which is also what
                        // Chromium puts in `type`, so the two engines answer
                        // the same filter the same way: `console.log` was
                        // recorded as `info` and a `level: "log"` filter came
                        // back empty on a page that had logged.
                        Some("log") => "log".to_string(),
                        // Chromium calls this level `warning`, so both
                        // engines answer one word.
                        Some("warn") => "warning".to_string(),
                        Some("error") => "error".to_string(),
                        Some("info") => "info".to_string(),
                        Some("debug") => "debug".to_string(),
                        _ => raw_level.to_string(),
                    }
                };
                let text = ev
                    .get("text")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                let frame = ev
                    .get("stackTrace")
                    .and_then(|st| st.get("callFrames"))
                    .and_then(Value::as_array)
                    .and_then(|arr| arr.first());
                let url = frame
                    .and_then(|f| f.get("url"))
                    .and_then(Value::as_str)
                    .filter(|u| !u.is_empty())
                    .map(str::to_string);
                let line = frame
                    .and_then(|f| f.get("lineNumber"))
                    .and_then(Value::as_i64);
                push_bounded_counting(
                    &console_entries,
                    Some(&console_dropped),
                    ConsoleEntry {
                        level,
                        text,
                        url,
                        line,
                    },
                );
            }
        });
    }

    // Network beforeRequestSent (+ intercept fulfillment/blocking)
    {
        let mut rx = client.events().subscribe("network.beforeRequestSent");
        let mut s = stop.clone();
        let tracked = tracked_contexts.clone();
        let net_c = net.clone();
        let log_entries = network_entries.clone();
        spawn_bidi_supervised(client, async move {
            while let Some(ev) = bidi_recv_until_stop(&mut rx, &mut s).await {
                let Some(ev_ctx) = ev.get("context").and_then(Value::as_str) else {
                    continue;
                };
                if tracked
                    .read()
                    .map(|set| !set.contains(ev_ctx))
                    .unwrap_or(true)
                {
                    continue;
                }
                let req = ev.get("request");
                let req_id = req
                    .and_then(|r| r.get("request"))
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let url = req
                    .and_then(|r| r.get("url"))
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let method = req
                    .and_then(|r| r.get("method"))
                    .and_then(Value::as_str)
                    .unwrap_or("GET");
                if !url.contains("/favicon.ico") {
                    net_c.start();
                }
                if !req_id.is_empty() {
                    let resource_type = req
                        .and_then(|r| r.get("destination"))
                        .and_then(Value::as_str)
                        .filter(|d| !d.is_empty())
                        .map(str::to_string);
                    push_bounded(
                        &log_entries,
                        NetworkEntry {
                            request_id: req_id.to_string(),
                            // The log is written to disk, so the credentials
                            // a URL carries are removed before the entry is
                            // kept, the same way the Chrome log does it.
                            url: redacted_network_url(url),
                            method: method.to_string(),
                            resource_type,
                            status: None,
                            failed: false,
                            error_text: None,
                            body_available: false,
                        },
                    );
                }
                // Blocked requests are answered by the inline observer above.
                // This loop only records what the tracked contexts did.
            }
        });
    }

    // Network responseCompleted
    {
        let mut rx = client.events().subscribe("network.responseCompleted");
        let mut s = stop.clone();
        let tracked = tracked_contexts.clone();
        let net_c = net.clone();
        let log_entries = network_entries.clone();
        spawn_bidi_supervised(client, async move {
            while let Some(ev) = bidi_recv_until_stop(&mut rx, &mut s).await {
                let Some(ev_ctx) = ev.get("context").and_then(Value::as_str) else {
                    continue;
                };
                if tracked
                    .read()
                    .map(|set| !set.contains(ev_ctx))
                    .unwrap_or(true)
                {
                    continue;
                }
                net_c.finish();
                let Some(req_id) = ev
                    .get("request")
                    .and_then(|r| r.get("request"))
                    .and_then(Value::as_str)
                else {
                    continue;
                };
                if let Some(status) = ev
                    .get("response")
                    .and_then(|r| r.get("status"))
                    .and_then(Value::as_u64)
                    .and_then(|n| u16::try_from(n).ok())
                {
                    if let Ok(mut guard) = log_entries.lock() {
                        if let Some(entry) = guard.iter_mut().rev().find(|e| e.request_id == req_id)
                        {
                            entry.status = Some(status);
                            entry.failed |= status >= 400;
                            // An HTTP error status still carries a body that
                            // can be fetched, so only a failed transfer
                            // takes the body away.
                            entry.body_available =
                                entry.error_text.is_none() && status_has_body(status);
                        }
                    }
                }
            }
        });
    }

    // Network fetchError
    {
        let mut rx = client.events().subscribe("network.fetchError");
        let mut s = stop.clone();
        let tracked = tracked_contexts.clone();
        let net_c = net;
        let log_entries = network_entries;
        spawn_bidi_supervised(client, async move {
            while let Some(ev) = bidi_recv_until_stop(&mut rx, &mut s).await {
                let Some(ev_ctx) = ev.get("context").and_then(Value::as_str) else {
                    continue;
                };
                if tracked
                    .read()
                    .map(|set| !set.contains(ev_ctx))
                    .unwrap_or(true)
                {
                    continue;
                }
                net_c.finish();
                let Some(req_id) = ev
                    .get("request")
                    .and_then(|r| r.get("request"))
                    .and_then(Value::as_str)
                else {
                    continue;
                };
                let error_text = ev
                    .get("errorText")
                    .and_then(Value::as_str)
                    .unwrap_or("net::ERR_FAILED")
                    .to_string();
                if let Ok(mut guard) = log_entries.lock() {
                    if let Some(entry) = guard.iter_mut().rev().find(|e| e.request_id == req_id) {
                        entry.failed = true;
                        entry.body_available = false;
                        entry.error_text = Some(error_text);
                    }
                }
            }
        });
    }

    // Dialog / userPromptOpened
    {
        let mut rx = client
            .events()
            .subscribe("browsingContext.userPromptOpened");
        let mut s = stop.clone();
        let ctx = context_id.clone();
        let cl = client.clone();
        spawn_bidi_supervised(client, async move {
            while let Some(ev) = bidi_recv_until_stop(&mut rx, &mut s).await {
                if ev.get("context").and_then(Value::as_str) != Some(ctx.as_str()) {
                    continue;
                }
                let dialog_type = ev
                    .get("type")
                    .and_then(Value::as_str)
                    .unwrap_or("alert")
                    .to_string();
                let message = ev
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                let (accepted, prompt_text) = {
                    let Ok(mut state) = dialog_state.lock() else {
                        continue;
                    };
                    match state.override_decision.take() {
                        Some(decision) => decision,
                        None => match state.policy {
                            DialogPolicy::SafeDefault => (dialog_type == "alert", None),
                            DialogPolicy::AcceptAll => (true, None),
                            DialogPolicy::DismissAll => (false, None),
                        },
                    }
                };
                match browsing_context::handle_user_prompt(
                    &cl,
                    &ctx,
                    accepted,
                    prompt_text.as_deref(),
                )
                .await
                {
                    Ok(()) => {
                        if let Ok(mut state) = dialog_state.lock() {
                            state.last_dialog = Some(DialogInfo {
                                dialog_type,
                                message,
                                accepted,
                            });
                        }
                    }
                    Err(error) => {
                        tracing::warn!(%error, "failed to resolve Firefox JavaScript dialog");
                    }
                }
            }
        });
    }

    // Popups (browsingContext.contextCreated with originalOpener)
    {
        let mut rx = client.events().subscribe("browsingContext.contextCreated");
        let mut s = stop.clone();
        spawn_bidi_supervised(client, async move {
            while let Some(ev) = bidi_recv_until_stop(&mut rx, &mut s).await {
                let Some(ctx) = ev.get("context").and_then(Value::as_str) else {
                    continue;
                };
                let opener = ev
                    .get("originalOpener")
                    .and_then(Value::as_str)
                    .map(str::to_string);
                if opener.is_none() {
                    continue;
                }
                popups.record(TargetInfo {
                    target_id: ctx.to_string(),
                    kind: "page".to_string(),
                    url: ev
                        .get("url")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string(),
                    title: String::new(),
                    opener_id: opener,
                    browser_context_id: ev
                        .get("userContext")
                        .and_then(Value::as_str)
                        .map(str::to_string),
                });
            }
        });
    }

    // Downloads
    {
        let mut rx_begin = client
            .events()
            .subscribe("browsingContext.downloadWillBegin");
        let mut s_begin = stop.clone();
        let d_begin = downloads.clone();
        let tracked_begin = tracked_contexts.clone();
        spawn_bidi_supervised(client, async move {
            while let Some(ev) = bidi_recv_until_stop(&mut rx_begin, &mut s_begin).await {
                if !download_event_is_tracked(&ev, &tracked_begin) {
                    continue;
                }
                let guid = ev
                    .get("navigation")
                    .and_then(Value::as_str)
                    .unwrap_or("dl")
                    .to_string();
                if let Ok(mut map) = d_begin.lock() {
                    map.insert(
                        guid.clone(),
                        DownloadInfo {
                            guid,
                            url: ev
                                .get("url")
                                .and_then(Value::as_str)
                                .unwrap_or_default()
                                .to_string(),
                            suggested_filename: ev
                                .get("suggestedFilename")
                                .and_then(Value::as_str)
                                .unwrap_or_default()
                                .to_string(),
                            // WebDriver BiDi has no download progress event:
                            // `downloadWillBegin` carries no byte counts. The
                            // bytes are measured from the file the browser
                            // wrote once the download ends.
                            received_bytes: 0.0,
                            total_bytes: 0.0,
                            state: "inProgress".to_string(),
                        },
                    );
                }
            }
        });

        let mut rx_end = client.events().subscribe("browsingContext.downloadEnd");
        let mut s_end = stop;
        let tracked_end = tracked_contexts;
        let download_dir = download_dir.clone();
        spawn_bidi_supervised(client, async move {
            while let Some(ev) = bidi_recv_until_stop(&mut rx_end, &mut s_end).await {
                if !download_event_is_tracked(&ev, &tracked_end) {
                    continue;
                }
                let guid = ev.get("navigation").and_then(Value::as_str).unwrap_or("dl");
                let status = ev
                    .get("status")
                    .and_then(Value::as_str)
                    .unwrap_or("complete");
                if let Ok(mut map) = downloads.lock() {
                    if let Some(info) = map.get_mut(guid) {
                        info.state = if status == "complete" {
                            "completed".to_string()
                        } else {
                            status.to_string()
                        };
                        // The browser wrote the file, so its size is the
                        // number of bytes that arrived.
                        if info.state == "completed" && info.total_bytes == 0.0 {
                            if let Some(size) =
                                downloaded_file_size(&download_dir, &info.suggested_filename)
                            {
                                info.received_bytes = size;
                                info.total_bytes = size;
                            }
                        }
                    }
                }
            }
        });
    }

    blocked_request_observer
}

/// The size of the file a download wrote.
///
/// WebDriver BiDi reports no byte counts, so the number of bytes that
/// arrived is measured from the file the browser wrote into the download
/// directory.
fn downloaded_file_size(download_dir: &std::path::Path, filename: &str) -> Option<f64> {
    if filename.is_empty() {
        return None;
    }
    // The browser may rename the file when one with that name already
    // exists, so every file in the directory is a candidate.
    let entries = std::fs::read_dir(download_dir).ok()?;
    for entry in entries.flatten() {
        let path = entry.path();
        if path.file_name().and_then(|n| n.to_str()) != Some(filename) {
            continue;
        }
        if let Ok(metadata) = entry.metadata() {
            return Some(metadata.len() as f64);
        }
    }
    None
}

/// The URL a Firefox network entry keeps.
///
/// The network log is written to disk, so the credentials a URL carries in
/// its authority are removed before the entry is kept. This is the same rule
/// the Chrome network log follows.
fn redacted_network_url(url: &str) -> String {
    crate::observability_session::strip_url_credentials(url)
}

fn download_event_is_tracked(
    event: &Value,
    tracked_contexts: &std::sync::RwLock<HashSet<String>>,
) -> bool {
    event
        .get("context")
        .and_then(Value::as_str)
        .is_some_and(|context| {
            tracked_contexts
                .read()
                .map(|tracked| tracked.contains(context))
                .unwrap_or(false)
        })
}

#[cfg(test)]
mod tests {
    use super::{browsing_context, network, BidiSession, Duration, EngineSessionConfig};
    use super::{download_event_is_tracked, redacted_network_url, resolve_attach_context};
    use crate::engine::BrowserEngine;
    use crate::session::bidi::browsing_context::ContextInfo;
    use crate::session::SessionConfig;
    use std::collections::HashSet;
    use std::io::{Read, Write};
    use std::net::TcpListener;

    /// Serve one page on a loopback port. A `data:` URL is not a network
    /// request, so an intercept never sees it.
    fn serve_one_page() -> u16 {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = listener.local_addr().expect("addr").port();
        std::thread::spawn(move || {
            for mut stream in listener.incoming().flatten() {
                std::thread::spawn(move || {
                    let mut buffer = [0u8; 2048];
                    let _ = stream.read(&mut buffer);
                    let body = "<!doctype html><title>untracked</title><h1>untracked</h1>";
                    let response = format!(
                        "HTTP/1.1 200 OK
Content-Type: text/html
Content-Length: {}
Connection: close

{body}",
                        body.len()
                    );
                    let _ = stream.write_all(response.as_bytes());
                    let _ = stream.flush();
                });
            }
        });
        port
    }

    /// A blocked request of a context this session does not track must still
    /// be answered.
    ///
    /// The browser holds an intercepted request in its blocked request map
    /// until the client continues, fails or answers it, so a request that is
    /// never answered leaves the navigation waiting forever. The observers
    /// only track the session context and the frames created under it, and an
    /// intercept on a context covers the requests of its frames, so a blocked
    /// request of another context used to be dropped unanswered.
    #[tokio::test]
    async fn blocked_request_of_an_untracked_context_is_answered() {
        if let Err(error) = flashbrowse_bidi::launcher::find_firefox(None) {
            if std::env::var("FLASHBROWSE_REQUIRE_FIREFOX").as_deref() == Ok("1") {
                panic!("this test requires Firefox, but discovery failed: {error:?}");
            }
            eprintln!("skipping: Firefox not found ({error:?})");
            return;
        }

        let port = serve_one_page();
        let session = BidiSession::launch(EngineSessionConfig {
            base: SessionConfig {
                engine: BrowserEngine::Firefox,
                ..SessionConfig::default()
            },
            ..EngineSessionConfig::default()
        })
        .await
        .expect("launch Firefox");

        let other = browsing_context::create(&session.client, "tab", None, None)
            .await
            .expect("create a second context");
        let intercept = network::add_intercept(
            &session.client,
            &["beforeRequestSent"],
            Some(&[other.as_str()]),
        )
        .await
        .expect("register an intercept");

        // The navigation budget of the protocol is the only clock here: a
        // request that is never answered makes the navigation wait for it.
        let navigated = tokio::time::timeout(
            Duration::from_secs(15),
            browsing_context::navigate(
                &session.client,
                &other,
                &format!("http://127.0.0.1:{port}/untracked"),
                "complete",
            ),
        )
        .await
        .unwrap_or_else(|_| {
            Err(flashbrowse_bidi::BidiError::Timeout {
                method: "browsingContext.navigate".to_string(),
                detail: String::new(),
            })
        });

        let _ = network::remove_intercept(&session.client, &intercept).await;
        session.shutdown().await;

        assert!(
            navigated.is_ok(),
            "a blocked request of an untracked context must be answered, got {navigated:?}"
        );
    }

    #[test]
    fn the_session_segment_is_added_only_to_an_endpoint_without_a_path() {
        assert_eq!(
            super::bidi_session_url("ws://127.0.0.1:9222"),
            "ws://127.0.0.1:9222/session"
        );
        assert_eq!(
            super::bidi_session_url("ws://127.0.0.1:9222/"),
            "ws://127.0.0.1:9222/session"
        );
        assert_eq!(
            super::bidi_session_url("ws://127.0.0.1:9222/session"),
            "ws://127.0.0.1:9222/session"
        );
    }

    #[test]
    fn an_endpoint_with_its_own_path_keeps_it() {
        assert_eq!(
            super::bidi_session_url("wss://host.example/bidi?token=abc"),
            "wss://host.example/bidi?token=abc"
        );
        assert_eq!(
            super::bidi_session_url("wss://user:pass@host.example/bidi"),
            "wss://user:pass@host.example/bidi"
        );
    }

    fn context(id: &str, url: &str) -> ContextInfo {
        ContextInfo {
            context: id.to_string(),
            url: url.to_string(),
            user_context: Some("default".to_string()),
            original_opener: None,
            parent: None,
            children: Vec::new(),
        }
    }

    #[test]
    fn attach_prefers_a_live_context_id() {
        let contexts = vec![context("current", "https://current.example/")];
        let selected = resolve_attach_context(&contexts, "current", Some("https://other.example/"))
            .expect("exact context should win");
        assert_eq!(selected.context, "current");
    }

    #[test]
    fn changed_context_id_requires_one_exact_url_match() {
        let contexts = vec![
            context("other", "https://other.example/"),
            context("wanted", "https://wanted.example/"),
        ];
        let selected =
            resolve_attach_context(&contexts, "expired", Some("https://wanted.example/"))
                .expect("unique URL should identify the persisted tab");
        assert_eq!(selected.context, "wanted");
    }

    #[test]
    fn changed_context_id_never_falls_back_to_an_unrelated_or_ambiguous_tab() {
        let contexts = vec![
            context("first", "https://same.example/"),
            context("second", "https://same.example/"),
        ];
        assert!(resolve_attach_context(&contexts, "expired", None).is_err());
        assert!(
            resolve_attach_context(&contexts, "expired", Some("https://missing.example/")).is_err()
        );
        assert!(
            resolve_attach_context(&contexts, "expired", Some("https://same.example/")).is_err()
        );
    }

    #[test]
    fn a_firefox_network_entry_does_not_keep_the_credentials() {
        let url = redacted_network_url("http://alice:s3cr3t@example.com/page?q=1");
        assert!(!url.contains("s3cr3t"), "{url}");
        assert!(url.contains("example.com"), "{url}");
        assert_eq!(
            redacted_network_url("https://example.com/page"),
            "https://example.com/page"
        );
    }

    #[test]
    fn download_events_are_scoped_to_the_session_contexts() {
        let tracked = std::sync::RwLock::new(HashSet::from(["tab-a".to_string()]));
        assert!(download_event_is_tracked(
            &serde_json::json!({"context": "tab-a", "url": "https://a.example/file"}),
            &tracked
        ));
        assert!(!download_event_is_tracked(
            &serde_json::json!({"context": "tab-b", "url": "https://b.example/file"}),
            &tracked
        ));
        assert!(!download_event_is_tracked(
            &serde_json::json!({"url": "https://unknown.example/file"}),
            &tracked
        ));
    }
}
