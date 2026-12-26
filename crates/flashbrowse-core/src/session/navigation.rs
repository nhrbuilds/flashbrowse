use super::navigation_identity::DocumentIdentity;
use super::*;

/// Legacy settle result kept while the candidate is measured in shadow mode.
struct SettleSnapshot {
    nodes: Vec<crate::tree::SemanticNode>,
    map: ActionMap,
    action_sessions: HashMap<u32, FrameSession>,
    frame_sessions: Vec<String>,
    raw_nodes: Vec<flashbrowse_cdp::protocol::accessibility::AXNode>,
}

impl CdpSession {
    /// Navigate and return the compressed, numbered action tree.
    ///
    /// Return a tree only after the current navigation has a stable,
    /// non-empty accessibility snapshot. The settle loop checks document
    /// readiness, DOM quiet time, and a semantic AX fingerprint. If it cannot
    /// verify stability within 15 seconds, it returns an error and invalidates
    /// the action map instead of exposing the latest partial snapshot.
    pub async fn open(&mut self, url: &str) -> Result<String, CoreError> {
        self.open_with_raw_snapshot(url)
            .await
            .map(|(rendered, _)| rendered)
    }

    /// Open a URL and return the raw AX snapshot used for the authoritative
    /// rendered tree. This is intended for fidelity diagnostics that must
    /// compare both representations from the same browser observation.
    pub async fn open_with_raw_snapshot(
        &mut self,
        url: &str,
    ) -> Result<
        (
            String,
            Vec<flashbrowse_cdp::protocol::accessibility::AXNode>,
        ),
        CoreError,
    > {
        flashbrowse_cdp::runtime::run(self.open_with_raw_snapshot_inner(url)).await?
    }

    async fn open_with_raw_snapshot_inner(
        &mut self,
        url: &str,
    ) -> Result<
        (
            String,
            Vec<flashbrowse_cdp::protocol::accessibility::AXNode>,
        ),
        CoreError,
    > {
        self.open_with_raw_snapshot_attempt(url, true).await
    }

    /// One attempt at opening `url`, under the faithful-render lock.
    ///
    /// `allow_reissue` permits exactly one re-issue of the navigation when the
    /// first one demonstrably never left the browser: no commit, no lifecycle
    /// event for our loader, and no network request since the navigation was
    /// sent. Re-issuing then is idempotent (nothing was sent), not a blind
    /// retry: a request or a lifecycle event cancels it.
    async fn open_with_raw_snapshot_attempt(
        &mut self,
        url: &str,
        allow_reissue: bool,
    ) -> Result<
        (
            String,
            Vec<flashbrowse_cdp::protocol::accessibility::AXNode>,
        ),
        CoreError,
    > {
        // A local file is refused unless the caller opted in. The refusal
        // happens before the navigation, so nothing is opened and nothing
        // is left half-loaded.
        crate::url_norm::check_file_url(url, self.allow_file)?;
        let _capture_lock = self.lock_faithful_render().await?;
        self.open_with_raw_snapshot_locked(url, allow_reissue).await
    }

    /// The attempt itself, with the faithful-render lock already held.
    ///
    /// The re-issue below runs inside the attempt that decided to re-issue,
    /// so it must not take that lock a second time: the guard the first
    /// attempt holds would deadlock it, and the session would hang instead of
    /// re-issuing the navigation.
    async fn open_with_raw_snapshot_locked(
        &mut self,
        url: &str,
        allow_reissue: bool,
    ) -> Result<
        (
            String,
            Vec<flashbrowse_cdp::protocol::accessibility::AXNode>,
        ),
        CoreError,
    > {
        let t_open = std::time::Instant::now();
        let shadow_enabled = settle_shadow_enabled();
        // The identity of the document the page is showing now. A navigation
        // that leaves it unchanged never reached a new document, and the
        // tree it produces belongs to the page that was already open.
        let before_identity = DocumentIdentity::read(self.driver.as_ref()).await;
        // Subscribe before navigating: a broadcast channel only delivers
        // events emitted after `subscribe`, so this cannot miss this
        // navigation's AX completion. `Accessibility.enable` is already on
        // (see `launch`/`attach`), so the event stream exists at zero cost.
        let mut ax_complete_rx = self
            .client
            .events()
            .subscribe_envelopes("Accessibility.loadComplete");
        // `Page.navigate` returns before the new document commits. Until the
        // commit event for THIS navigation arrives, the DOM, the readyState
        // and the AX tree all still belong to the previous page, so observing
        // them would look like a page that changed the instant it loaded.
        // Envelopes, not raw params: a lifecycle event is only this
        // navigation's if it comes from this session and names this loader.
        // Cross-site frames are separate targets with their own sessions, and
        // the emitter forwards every session's events to every subscriber, so
        // an unfiltered stream mixes several navigations together.
        let mut lifecycle_rx = self
            .client
            .events()
            .subscribe_envelopes("Page.lifecycleEvent");
        let mut network_rx = self
            .client
            .events()
            .subscribe_envelopes("Network.requestWillBeSent");
        let t_nav = std::time::Instant::now();
        let requests_before = self.net.requests();
        let mut nav_loader_request_seen = false;
        let nav = page::navigate(&self.client, &self.session_id, url).await?;
        // A navigation that failed at the network layer reports the reason
        // here. Reporting it now is what keeps an offline session from
        // waiting for the settle deadline on a page that will never load.
        //
        // `net::ERR_ABORTED` is the one error that is not a failure of the
        // navigation itself: the page cancelled it, usually with a client
        // side redirect, and the next navigation takes over.
        if let Some(reason) = nav.error_text.as_deref() {
            if !reason.is_empty() && reason != "net::ERR_ABORTED" {
                self.invalidate_tree();
                return Err(CoreError::NavigationFailed(format!(
                    "navigation failed: {reason}"
                )));
            }
        }
        let nav_ms = t_nav.elapsed().as_millis() as u64;
        let nav_loader = nav.loader_id.clone();
        // Give the network tracker and loader-scoped drain a moment to see
        // the main-document request before the commit window decides whether
        // the navigation was dropped.
        {
            let network_grace = tokio::time::Instant::now()
                .checked_add(Duration::from_millis(500))
                .unwrap_or_else(tokio::time::Instant::now);
            while tokio::time::Instant::now() < network_grace {
                while let Ok(env) = network_rx.try_recv() {
                    if env.session_id.as_deref() != Some(self.session_id.as_str()) {
                        continue;
                    }
                    if navigation_request_event_matches(&env.params, nav_loader.as_deref(), url) {
                        nav_loader_request_seen = true;
                    }
                }
                if nav_loader_request_seen
                    || self.net.requests().saturating_sub(requests_before) > 0
                {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }
        // NOTE: we deliberately do NOT wait for the `load` event - it waits
        // for every subresource (8+ s on heavy pages) while the AX tree is
        // usually final much earlier. Readiness is decided by the settle loop
        // below (document parsed + AX tree complete vs DOM + tree quiet).

        self.url = url.to_string();
        let client_c = self.client.clone();
        let sid = self.session_id.clone();
        let t_titles = std::time::Instant::now();
        let (title_r, url_r) = tokio::join!(
            runtime::evaluate(&client_c, &sid, "document.title"),
            runtime::evaluate(&client_c, &sid, "location.href")
        );
        if let Ok(r) = title_r {
            if let Some(Value::String(s)) = r.result.value {
                // An empty title is a valid answer: the header must describe
                // the current document, not the previous one.
                self.title = s;
            }
        }
        if let Ok(r) = url_r {
            if let Some(Value::String(s)) = r.result.value {
                if !s.is_empty() {
                    self.url = s;
                }
            }
        }
        let mut title_url_ms = t_titles.elapsed().as_millis() as u64;
        // Chrome error pages (network lost, DNS failure, ...) look like a
        // tiny page. Report them instead of returning a truncated tree.
        if self.url.starts_with("chrome-error://") {
            self.invalidate_tree();
            return Err(CoreError::NavigationFailed(self.url.clone()));
        }
        // The AX tree is fetched inside the settle loop (the tree right
        // after `navigate` belongs to the previous page - fetching it twice
        // wasted ~200 KB of JSON per open).
        let mut raw_ax_nodes = 0usize;
        let mut nodes: Vec<crate::tree::SemanticNode> = Vec::new();
        let mut map = ActionMap::new();
        let mut action_sessions: HashMap<u32, FrameSession> = HashMap::new();
        let mut frame_sessions: Vec<String> = Vec::new();
        // What the frame walk did for the tree that is finally accepted, so
        // the result can say which frames of this page are missing from it.
        let mut last_frames = crate::driver::FrameWalk::default();
        let mut fingerprint = 0u64;
        // Separate stage timers are reported through
        // `SettleBreakdown` so a speedup claim can be checked against evidence.
        let mut poll_ms = 0u64;
        let mut sleep_ms = 0u64;
        let mut ax_fetch_ms = 0u64;
        let mut compress_ms = 0u64;
        let mut iterations = 0u64;
        let mut ax_fetches = 0u64;
        let mut exit_reason = "deadline";
        let mut last_raw_nodes = Vec::new();
        let mut mutation_count = None;
        let mut mutation_last_ms = None;
        let mut mutation_quiet_ms = None;
        let mut mutation_would_delay_candidate = None;
        let mut candidate_accept_ms = None;
        let mut legacy_snapshot: Option<SettleSnapshot> = None;
        let mut candidate_nodes: Option<Vec<crate::tree::SemanticNode>> = None;

        // Settle loop.
        //
        // Two-level strategy (fast AND complete):
        //  1. Cheap poll every 100 ms - one `Runtime.evaluate` returning
        //     `readyState|domCount|textLength`. If the DOM is still moving,
        //     the AX tree cannot be final.
        //  2. Once the cheap metrics have been quiet for `QUIET_MS`, fetch
        //     the AX tree once more and compare the content fingerprint.
        //     Only an identical fingerprint ends the wait.
        //
        // Why not just poll the AX tree? Each `getFullAXTree` moves ~200 KB
        // of JSON; three polls cost more than the whole cheap-poll budget.
        //
        // Why the fingerprint and not the node count? Chromium upgrades table
        // semantics after layout (LayoutTableCell -> Link) without changing
        // the node count.
        // Adaptive quiet window: a page that never changed (server-rendered)
        // only needs a short window; a page that is still moving gets a long
        // one. The AX fingerprint check is the final gate in both cases.
        //
        // The small-tree window must cover common hydration delays: a page
        // that fills in content from a `setTimeout(..., 1000)` fires *after*
        // `readyState == "complete"`, and exiting too early truncates that
        // content. 1200 ms of stillness is the compromise between catching
        // late hydration and not doubling the cost of every tiny page.
        const QUIET_MS_STATIC: u64 = 250;
        const QUIET_MS_DYNAMIC: u64 = 600;
        const QUIET_MS_SMALL_TREE: u64 = 1200;
        // The deadline covers the whole settle (page load + hydration + AX
        // population). A slow network can need several seconds just to
        // deliver the HTML, so the budget must not be shorter than the CDP
        // call timeout we already allow elsewhere (15s).
        let deadline = {
            let now = tokio::time::Instant::now();
            now.checked_add(self.timeouts.open).unwrap_or(now)
        };
        // Poll more often without shortening the evidence window. Every
        // acceptance still requires a stable AX fingerprint and full quiet
        // interval.
        let tick_ms: u64 = 100;
        // The quiet window the last poll asked for, so the nap below can
        // stop when the window is about to elapse instead of overshooting
        // it by up to a whole tick.
        let mut quiet_hint_ms = QUIET_MS_STATIC;
        let prefetch_lead_ms: u64 = 150;
        let mut last_change = tokio::time::Instant::now();
        let mut prev_dom = (0u64, 0u64);
        let mut legacy_saw_change = false;
        let mut candidate_saw_change = false;
        let mut ax_complete = false;
        // Same-document navigations carry no `loaderId`; the current document
        // is the right one from the start.
        let mut nav_committed = nav_loader.is_none();
        // The document the session was showing before this navigation. Until
        // the URL moves away from it nothing has committed, so the loop is
        // still polling the previous page rather than the requested one.
        let before_href = before_identity.url.clone().unwrap_or_default();
        let mut observed_href = before_href.clone();
        let mut saw_new_document = before_href.is_empty();
        // `Page.navigate` returns before commit; `location.href` may already
        // name the target while the previous document still shows `complete`.
        // Letting the settle loop treat that as "no navigation yet" would
        // re-issue a live navigation and race the first request.
        if !self.url.is_empty() {
            observed_href.clone_from(&self.url);
            if navigation_target_observed(url, &before_href, &self.url, saw_new_document)
                && urls_without_fragment(&self.url) != urls_without_fragment(&before_href)
            {
                saw_new_document = true;
            }
        }
        // Evidence for the failure message. A settle that expires has to say
        // which phase it was in (fixture, commit, AX), because "did not reach
        // a stable tree" alone cannot tell a slow server from a frame that
        // never became ready.
        let mut poll_errors = 0u64;
        let mut last_ready_state = String::new();
        let mut last_tree_same = false;
        let mut last_lifecycle: Option<String> = None;
        let mut last_foreign_lifecycle: Option<String> = None;
        let mut foreign_lifecycle = 0u64;
        // Defensive fallback: a page whose commit event never arrives must not
        // hang the settle. After this, the loop trusts its own readyState and
        // DOM checks as before.
        let commit_fallback = {
            let now = tokio::time::Instant::now();
            now.checked_add(Duration::from_millis(3000)).unwrap_or(now)
        };
        loop {
            iterations = iterations.saturating_add(1);
            // Deadline check FIRST: every `continue` path below must be
            // able to exit the loop (a page that keeps changing would
            // otherwise spin forever).
            if tokio::time::Instant::now() >= deadline {
                tracing::debug!(target: "flashbrowse_core::session", raw_ax_nodes,
                    semantic = nodes.len(),
                    "settle deadline reached before the page stabilized"
                );
                break;
            }
            // Drain AX load-complete notifications for this navigation.
            // Chrome emits `Accessibility.loadComplete` once the tree for the
            // loaded document is fully populated, which is what separates a
            // legitimately sparse tree from one that is merely early.
            while let Ok(env) = ax_complete_rx.try_recv() {
                if env.session_id.as_deref() == Some(self.session_id.as_str()) {
                    ax_complete = true;
                }
            }
            // Wait for this navigation's document to commit before observing
            // anything. Any event with the matching loaderId means the new
            // document is now the one being polled.
            while let Ok(env) = lifecycle_rx.try_recv() {
                let ev = &env.params;
                let name = ev.get("name").and_then(|v| v.as_str()).unwrap_or("?");
                let loader = ev.get("loaderId").and_then(|v| v.as_str());
                let own_session = env.session_id.as_deref() == Some(self.session_id.as_str());
                if !crate::session::lifecycle_belongs(own_session, loader, nav_loader.as_deref()) {
                    foreign_lifecycle = foreign_lifecycle.saturating_add(1);
                    last_foreign_lifecycle = Some(format!("{name} {loader:?}"));
                    continue;
                }
                last_lifecycle = Some(format!("{name} {loader:?}"));
                if !nav_committed {
                    nav_committed = true;
                    // The quiet window starts at commit: time spent before the
                    // new document existed must not count as stillness.
                    last_change = tokio::time::Instant::now();
                }
            }
            while let Ok(env) = network_rx.try_recv() {
                if env.session_id.as_deref() != Some(self.session_id.as_str()) {
                    continue;
                }
                if navigation_request_event_matches(&env.params, nav_loader.as_deref(), url) {
                    nav_loader_request_seen = true;
                }
            }
            // A navigation that never reached the network has no side effects, so
            // a browser whose network service crashed must not burn the whole
            // deadline first. A page that is still `loading` the requested URL
            // is live even when the network tracker has not seen a request yet.
            if tokio::time::Instant::now() >= commit_fallback {
                drain_navigation_network_activity(
                    &mut network_rx,
                    &self.session_id,
                    nav_loader.as_deref(),
                    url,
                    requests_before,
                    &self.net,
                    &mut nav_loader_request_seen,
                    Duration::from_millis(2000),
                )
                .await;
                if should_reissue(
                    allow_reissue,
                    url,
                    &before_href,
                    &observed_href,
                    saw_new_document,
                    last_lifecycle.as_deref(),
                    self.net.requests().saturating_sub(requests_before),
                    self.net.inflight(),
                    &last_ready_state,
                    nav_loader_request_seen,
                ) {
                    exit_reason = "no network activity";
                    break;
                }
            }
            if !nav_committed {
                if tokio::time::Instant::now() >= commit_fallback {
                    tracing::debug!(target: "flashbrowse_core::session", "no commit lifecycle event; proceeding on own checks");
                    nav_committed = true;
                    last_change = tokio::time::Instant::now();
                } else {
                    if iterations > 1 {
                        let t_sleep = std::time::Instant::now();
                        tokio::time::sleep(Duration::from_millis(tick_ms)).await;
                        sleep_ms = sleep_ms.saturating_add(t_sleep.elapsed().as_millis() as u64);
                    }
                    continue;
                }
            }
            // Give the new document (and Chromium's accessibility tree) a
            // tick before the first observation. Fetching immediately after
            // commit samples a pre-population tree, which then reads as a
            // change at the end of the quiet window and costs a second full
            // window. Once a tree is in hand the tick is only a ceiling: the
            // nap is what is left of the quiet window, so the confirming
            // fetch lands when the window elapses instead of a tick later.
            // Neither the window nor the acceptance test changes.
            let t_sleep = std::time::Instant::now();
            let nap_ms = settle_nap_ms(raw_ax_nodes, quiet_hint_ms, last_change.elapsed(), tick_ms);
            tokio::time::sleep(Duration::from_millis(nap_ms)).await;
            sleep_ms = sleep_ms.saturating_add(t_sleep.elapsed().as_millis() as u64);

            // (1) cheap change detection: is the document still moving?
            let mut ready_state = String::from("loading");
            let mut dom_count = 0u64;
            let mut text_len = 0u64;
            let mut provably_static = false;
            let t_poll = std::time::Instant::now();
            let needs_static_classification = raw_ax_nodes < 100 && !legacy_saw_change;
            let cheap_expression = if shadow_enabled {
                format!(
                        "{SETTLE_DOM_STATS_JS} + '|' + (document.scripts.length === 0 && document.querySelectorAll('iframe').length === 0 && !document.querySelector('meta[http-equiv=refresh]')) + '|' + (window.__flashbrowseMutationState?.count ?? 0) + '|' + (window.__flashbrowseMutationState?.last_ms ?? 0) + '|' + (window.__flashbrowseMutationState ? performance.now() - window.__flashbrowseMutationState.last_ms : 0)"
                    )
            } else if needs_static_classification {
                format!(
                        "{SETTLE_DOM_STATS_JS} + '|' + (document.scripts.length === 0 && document.querySelectorAll('iframe').length === 0 && !document.querySelector('meta[http-equiv=refresh]'))"
                    )
            } else {
                format!("{SETTLE_DOM_STATS_JS} + '|false'")
            };
            // The document this poll is about, appended once for every branch
            // so the failure can say whether the requested document ever
            // became the one being observed.
            let cheap_expression = format!("{cheap_expression} + '|' + location.href");
            let cheap =
                match runtime::evaluate(&self.client, &self.session_id, &cheap_expression).await {
                    Ok(cheap) => cheap,
                    Err(error) => {
                        poll_errors = poll_errors.saturating_add(1);
                        tracing::debug!(
                            target: "flashbrowse_core::session",
                            %error,
                            "the settle poll failed"
                        );
                        continue;
                    }
                };
            {
                if let Some(Value::String(s)) = cheap.result.value.as_ref() {
                    let mut it = s.split('|');
                    ready_state = it.next().unwrap_or("loading").to_string();
                    dom_count = it.next().unwrap_or("0").parse().unwrap_or(0);
                    text_len = it.next().unwrap_or("0").parse().unwrap_or(0);
                    provably_static = it.next().unwrap_or("false") == "true";
                    if shadow_enabled {
                        mutation_count = it.next().and_then(|v| v.parse().ok());
                        mutation_last_ms = it
                            .next()
                            .and_then(|v| v.parse::<f64>().ok())
                            .map(|ms| ms.max(0.0) as u64);
                        mutation_quiet_ms = it
                            .next()
                            .and_then(|v| v.parse::<f64>().ok())
                            .map(|ms| ms.max(0.0) as u64);
                        while it.next().is_some() {}
                    }
                    if let Some(href) = it.next() {
                        if !href.is_empty() && href != observed_href {
                            observed_href = href.to_string();
                            if !saw_new_document && observed_href != before_href {
                                saw_new_document = true;
                            }
                        }
                    }
                }
            }
            poll_ms = poll_ms.saturating_add(t_poll.elapsed().as_millis() as u64);
            // "loading" = the document is still streaming; "interactive" = the
            // DOM is parsed but subresources (JS bundles!) are still coming;
            // "complete" = the browser considers the page fully loaded.
            last_ready_state = ready_state.clone();
            let page_complete = ready_state.eq_ignore_ascii_case("complete");
            let parsed = !ready_state.eq_ignore_ascii_case("loading");
            if !parsed {
                // Still parsing - the tree cannot be final.
                last_change = tokio::time::Instant::now();
                continue;
            }
            let cheap_now = (dom_count, text_len);
            if prev_dom == (0, 0) {
                prev_dom = cheap_now; // baseline, not a change
            } else if cheap_now != prev_dom {
                prev_dom = cheap_now;
                last_change = tokio::time::Instant::now();
                legacy_saw_change = true;
                candidate_saw_change = true;
                continue;
            }
            // Quiet window:
            //   - the DOM was moving          -> wait longer (600 ms)
            //   - the tree is still small      -> wait longer (800 ms): a
            //     small tree is either a tiny page or a page that has not
            //     hydrated yet (nhrdev.com truncated to 140 tokens with a
            //     250 ms window);
            //   - a big, static tree           -> settle fast (250 ms).
            let legacy_quiet_ms = if legacy_saw_change {
                QUIET_MS_DYNAMIC
            } else if raw_ax_nodes < 100 && !provably_static {
                QUIET_MS_SMALL_TREE
            } else {
                QUIET_MS_STATIC
            };
            let candidate_quiet_ms = if shadow_enabled && candidate_saw_change {
                QUIET_MS_DYNAMIC
            } else if raw_ax_nodes < 100 && !provably_static {
                QUIET_MS_SMALL_TREE
            } else {
                QUIET_MS_STATIC
            };
            let legacy_quiet_enough =
                last_change.elapsed() >= Duration::from_millis(legacy_quiet_ms);
            let candidate_quiet_enough =
                last_change.elapsed() >= Duration::from_millis(candidate_quiet_ms);
            quiet_hint_ms = legacy_quiet_ms.max(candidate_quiet_ms);

            // (2) the AX tree must not be obviously empty while the DOM
            // already has content.
            //
            // Chromium populates the accessibility tree asynchronously
            // (~400 ms after the DOM is final, measured on Hacker News), so a
            // DOM-stability window alone truncates the page (140 tokens
            // instead of 1770). A pre-hydration tree is tiny (2-21 nodes)
            // while the DOM already holds hundreds of elements.
            // A tree with a handful of nodes cannot be a real page (unless
            // the page itself is tiny) - treat it as "not populated yet".
            // `raw_ax_nodes == 0` means "not fetched yet" -> fetch now.
            let tree_short = raw_ax_nodes == 0 || (raw_ax_nodes < 20 && dom_count >= 20);
            // A short tree is final when Chrome itself reports the document's
            // accessibility tree complete. Without this escape a page whose
            // DOM is large but whose tree is legitimately tiny (deep wrapper
            // chains that compress to a single text node) can never satisfy
            // `tree_unready` and burns the whole 15 s deadline on every open.
            // The stability gate is unchanged: the samples must still match
            // across the quiet window.
            let sparse_final = tree_short && ax_complete && page_complete;
            // Chromium's completed accessibility tree can legitimately be
            // sparse, so only keep waiting when the candidate lacks both
            // completion signals.
            let candidate_unready = tree_short && !sparse_final;
            let legacy_unready =
                raw_ax_nodes == 0 || (raw_ax_nodes < 20 && dom_count >= 20 && !sparse_final);

            // Sample early enough that the confirming fetch lands as soon as
            // the quiet window elapses. The two samples still bracket the
            // window (they are ~PREFETCH_LEAD_MS apart), so the stability
            // evidence is at least as strong as before, but acceptance no
            // longer pays an extra poll interval plus a sleep.
            let elapsed_ms = last_change.elapsed().as_millis() as u64;
            let prefetch_due = prefetch_lead_ms > 0
                && !candidate_quiet_enough
                && elapsed_ms.saturating_add(prefetch_lead_ms) >= candidate_quiet_ms;

            // Fetch when the tree looks unready (it must be refreshed while
            // we wait for it), when the DOM settled, or when the confirming
            // sample is due.
            if (legacy_snapshot.is_some() || (!legacy_unready && !legacy_quiet_enough))
                && (candidate_accept_ms.is_some()
                    || (!candidate_unready && !candidate_quiet_enough && !prefetch_due))
            {
                continue;
            }

            // (3) verify the AX tree itself
            let t_fetch = std::time::Instant::now();
            let tree = self.driver.get_full_ax_tree_with_sessions().await?;
            let fresh = tree.nodes;
            let node_sessions = tree.node_sessions;
            frame_sessions = distinct_frame_sessions(&node_sessions);
            last_frames = tree.frames;
            ax_fetch_ms = ax_fetch_ms.saturating_add(t_fetch.elapsed().as_millis() as u64);
            ax_fetches = ax_fetches.saturating_add(1);
            let t_compress = std::time::Instant::now();
            let raw_ax_nodes_before = raw_ax_nodes;
            raw_ax_nodes = fresh.len();
            let (n2, m2) = compress(&fresh);
            let fp2 = tree_fingerprint(&n2, &m2);
            let ratio_ok = settle_dom_ax_ratio_ok(dom_count, raw_ax_nodes);
            let same = raw_ax_nodes_before == raw_ax_nodes && fp2 == fingerprint;
            action_sessions = build_action_sessions(&n2, &node_sessions);
            nodes = n2;
            map = m2;
            fingerprint = fp2;
            compress_ms = compress_ms.saturating_add(t_compress.elapsed().as_millis() as u64);

            let net_idle = self.net.idle(250);
            tracing::debug!(target: "flashbrowse_core::session", dom_count,
                text_len,
                raw_ax_nodes,
                semantic = nodes.len(),
                same,
                legacy_quiet_enough,
                candidate_quiet_enough,
                ax_complete,
                prefetch_due,
                sparse_final,
                net_idle,
                "settle poll"
            );

            // Accept when the tree is stable and the page is done.
            //
            // `readyState == "complete"` is the browser's own verdict that
            // everything (including JS bundles) has loaded - the
            // authoritative, network-speed-independent signal. The network
            // idle check is only a fallback for pages that keep a socket
            // open forever (never "complete").
            //
            // The tree must contain *something* (`nodes.len() >= 1`), not
            // three nodes: a minimal page ("<h1>Hi</h1>") legitimately
            // compresses to one or two nodes, and requiring three made
            // every such page wait out the whole settle deadline.
            let first_fetch = raw_ax_nodes_before == 0;
            // A frame the page attached and that has not loaded yet is not a
            // settled page: the tree would look complete while a frame is
            // missing. The walk reports such a frame as pending, and gives up
            // on it after a bounded number of polls.
            // A document that has no accessible content is only a real
            // tree when the document is empty on purpose. `about:blank`
            // is the one the caller asks for by name, and it is empty by
            // definition, so its empty tree settles instead of waiting
            // out the whole deadline.
            let empty_document =
                nodes.is_empty() && page_complete && crate::session::is_about_blank(url);
            let requests_since_navigate_loop = self.net.requests().saturating_sub(requests_before);
            let navigation_live = nav_loader_request_seen
                || requests_since_navigate_loop > 0
                || last_lifecycle.is_some();
            let stable = same
                && ratio_ok
                && (!nodes.is_empty() || empty_document)
                && (page_complete || net_idle)
                && tree.frames.pending == 0
                && (navigation_live
                    || navigation_target_observed(
                        url,
                        &before_href,
                        &observed_href,
                        saw_new_document,
                    ));
            let legacy_stable = stable
                && (!first_fetch || !legacy_saw_change)
                && legacy_quiet_enough
                && !legacy_unready;
            let candidate_stable = stable
                && shadow_enabled
                && (!first_fetch || !candidate_saw_change)
                && candidate_quiet_enough
                && !candidate_unready;
            if legacy_stable && !shadow_enabled {
                last_raw_nodes = fresh;
                exit_reason = "settled";
                break;
            }
            if legacy_stable && legacy_snapshot.is_none() {
                legacy_snapshot = Some(SettleSnapshot {
                    nodes: nodes.clone(),
                    map: map.clone(),
                    action_sessions: action_sessions.clone(),
                    frame_sessions: frame_sessions.clone(),
                    raw_nodes: fresh.clone(),
                });
            }
            if candidate_stable && candidate_accept_ms.is_none() {
                candidate_nodes = Some(nodes.clone());
                candidate_accept_ms = Some(t_open.elapsed().as_millis() as u64);
                mutation_would_delay_candidate =
                    mutation_quiet_ms.map(|quiet| quiet < candidate_quiet_ms);
            }
            last_tree_same = same;
            if !same {
                // The tree still moves - restart the quiet window.
                last_change = tokio::time::Instant::now();
                // AX changes are evidence of dynamic page content just like
                // DOM text changes. The next confirmation uses the existing
                // dynamic quiet interval instead of treating the page as an
                // untouched small tree and waiting another full 1200 ms.
                if shadow_enabled && raw_ax_nodes_before > 0 {
                    candidate_saw_change = true;
                }
            }
            last_raw_nodes = fresh;
            if shadow_enabled && legacy_snapshot.is_some() && candidate_accept_ms.is_some() {
                exit_reason = "settled";
                break;
            }
        }
        // A settle that ran out its deadline with nothing sent is the same
        // case as one that gave up early: the fast check above can run before
        // the first readyState poll, so a short deadline reaches here with a
        // readyState it never saw and the navigation still provably never left
        // the browser.
        if legacy_snapshot.is_none()
            && (exit_reason == "no network activity" || exit_reason == "deadline")
        {
            drain_navigation_network_activity(
                &mut network_rx,
                &self.session_id,
                nav_loader.as_deref(),
                url,
                requests_before,
                &self.net,
                &mut nav_loader_request_seen,
                Duration::from_millis(1000),
            )
            .await;
            let requests_since_navigate = self.net.requests().saturating_sub(requests_before);
            if should_reissue(
                allow_reissue,
                url,
                &before_href,
                &observed_href,
                saw_new_document,
                last_lifecycle.as_deref(),
                requests_since_navigate,
                self.net.inflight(),
                &last_ready_state,
                nav_loader_request_seen,
            ) {
                tracing::warn!(
                    target: "flashbrowse_core::session",
                    url = %flashbrowse_tls::redact_url(url),
                    loader = ?nav_loader,
                    "the navigation never reached the network or the browser; re-issuing it once"
                );
                let outcome = Box::pin(self.open_with_raw_snapshot_locked(url, false)).await;
                return outcome.map_err(|error| match error {
                    CoreError::NavigationFailed(message) => {
                        let evidence = format!(
                            "{} (committed: {saw_new_document}, observed: {}, loader: {nav_loader:?}, last_lifecycle: {last_lifecycle:?}, exit: {exit_reason}, readyState: {last_ready_state}, requests since navigate: {requests_since_navigate})",
                            flashbrowse_tls::redact_url(&self.url),
                            flashbrowse_tls::redact_url(&observed_href),
                        );
                        CoreError::NavigationFailed(format!(
                            "{message}\nthe attempt before the re-issue: {evidence}"
                        ))
                    }
                    other => other,
                });
            }
        }
        if legacy_snapshot.is_none()
            && (exit_reason == "deadline" || exit_reason == "no network activity")
        {
            self.last_settle = Some(crate::observability::SettleBreakdown {
                nav_ms,
                poll_ms,
                sleep_ms,
                ax_fetch_ms,
                compress_ms,
                title_url_ms,
                render_ms: 0,
                iterations,
                ax_fetches,
                exit_reason: exit_reason.to_string(),
                candidate_accept_ms,
                legacy_tree_sha256: None,
                candidate_tree_sha256: None,
                shadow_diverged: None,
                raw_ax_nodes: raw_ax_nodes as u64,
                semantic_nodes: nodes.len() as u64,
                mutation_count,
                mutation_last_ms,
                mutation_quiet_ms,
                mutation_would_delay_candidate,
            });
            self.invalidate_tree();
            let requests_since_navigate = self.net.requests().saturating_sub(requests_before);
            let evidence = format!(
                "{} (committed: {saw_new_document}, observed: {}, loader: {nav_loader:?}, last_lifecycle: {last_lifecycle:?}, foreign_lifecycle: {foreign_lifecycle} (last: {last_foreign_lifecycle:?}), exit: {exit_reason}, predicate: {}, readyState: {last_ready_state}, ax_complete: {ax_complete}, tree_unchanged: {last_tree_same}, pending_frames: {}, iterations: {iterations}, ax_fetches: {ax_fetches}, poll_errors: {poll_errors}, requests since navigate: {requests_since_navigate}, raw nodes: {raw_ax_nodes}, semantic nodes: {})",
                flashbrowse_tls::redact_url(&self.url),
                flashbrowse_tls::redact_url(&observed_href),
                settle_predicate(saw_new_document, ax_complete, raw_ax_nodes as u64, last_tree_same),
                frame_sessions.len(),
                nodes.len()
            );
            return Err(CoreError::NavigationFailed(
                crate::session::settle_timeout_message(self.timeouts, &evidence),
            ));
        }
        let accepted_raw_nodes;
        if let Some(snapshot) = legacy_snapshot {
            nodes = snapshot.nodes;
            map = snapshot.map;
            action_sessions = snapshot.action_sessions;
            frame_sessions = snapshot.frame_sessions;
            accepted_raw_nodes = snapshot.raw_nodes;
        } else {
            accepted_raw_nodes = last_raw_nodes;
        }
        if nodes.is_empty() && !crate::session::is_about_blank(url) {
            // The page never rendered (network hiccup, bot wall, JS-only
            // shell). Report it instead of returning an empty tree.
            self.last_settle = Some(crate::observability::SettleBreakdown {
                nav_ms,
                poll_ms,
                sleep_ms,
                ax_fetch_ms,
                compress_ms,
                title_url_ms,
                render_ms: 0,
                iterations,
                ax_fetches,
                exit_reason: "empty".to_string(),
                candidate_accept_ms,
                legacy_tree_sha256: None,
                candidate_tree_sha256: None,
                shadow_diverged: None,
                raw_ax_nodes: raw_ax_nodes as u64,
                semantic_nodes: nodes.len() as u64,
                mutation_count,
                mutation_last_ms,
                mutation_quiet_ms,
                mutation_would_delay_candidate,
            });
            self.invalidate_tree();
            return Err(CoreError::NavigationFailed(format!(
                "page produced no accessibility content: {}",
                flashbrowse_tls::redact_url(&self.url)
            )));
        }
        // Re-read the title and URL now that the page has settled. The
        // first read happens right after `navigate`, when the new document
        // often has not been parsed yet - `document.title` is then empty
        // and the header line was blank about one page in five.
        let t_titles_final = std::time::Instant::now();
        self.refresh_title_url().await;
        title_url_ms = title_url_ms.saturating_add(t_titles_final.elapsed().as_millis() as u64);
        // The navigation must have reached the document that was asked for.
        // A server that answers `204 No Content`, or a body that is not a
        // document, leaves the browser on the page it was already showing:
        // the tree below belongs to the PREVIOUS page, and reporting it as
        // the result of this navigation would send an agent to act on the
        // old page.
        let outcome = DocumentIdentity::outcome_after_navigation(
            self.driver.as_ref(),
            &before_identity,
            url,
            &self.url,
        )
        .await?;
        if outcome.is_stale() {
            self.invalidate_tree();
            self.last_settle = Some(crate::observability::SettleBreakdown {
                nav_ms,
                poll_ms,
                sleep_ms,
                ax_fetch_ms,
                compress_ms,
                title_url_ms,
                render_ms: 0,
                iterations,
                ax_fetches,
                exit_reason: "no new document".to_string(),
                candidate_accept_ms,
                legacy_tree_sha256: None,
                candidate_tree_sha256: None,
                shadow_diverged: None,
                raw_ax_nodes: raw_ax_nodes as u64,
                semantic_nodes: nodes.len() as u64,
                mutation_count,
                mutation_last_ms,
                mutation_quiet_ms,
                mutation_would_delay_candidate,
            });
            return Err(outcome.stale_refusal(url, &self.url));
        }
        // Every document has its own block of action IDs. An ID printed for
        // an earlier document is not in this map any more, so a stale ID
        // fails with ActionNotFound instead of writing into another element.
        let (_, offset) = document_block(
            &mut self.action_space,
            &mut self.document_keyer,
            self.driver.as_ref(),
            &self.url,
            crate::tree::action_ids::highest_local_id(&nodes),
        )
        .await?;
        shift_tree_into_block(
            &mut self.action_space,
            offset,
            &mut nodes,
            &mut map,
            &mut action_sessions,
        )?;
        let t_render = std::time::Instant::now();
        let mut rendered = render_nested(&self.title, &self.url, &nodes);
        // A frame this page owns that is not in the tree is content the
        // caller does not see, so the tree says so. The note is the same
        // one the action path prints, so a caller reads one sentence
        // whichever way the tree was produced.
        rendered.push_str(&crate::session::actions::frame_note(&last_frames));
        if nodes.is_empty() {
            // The document is empty on purpose. The tree says so, so an
            // agent does not read the empty tree as a broken extraction.
            rendered.push_str(
                "\nnote: the document has no accessible content (about:blank is empty by definition)\n",
            );
        }
        let render_ms = t_render.elapsed().as_millis() as u64;
        let (legacy_tree_sha256, candidate_tree_sha256, shadow_diverged) = if shadow_enabled {
            let legacy_hash = sha256_hex(rendered.as_bytes());
            let candidate_hash = candidate_nodes.as_ref().map(|candidate| {
                // The candidate was captured with the local IDs of the
                // compressor. It has to be shifted onto the same block as
                // the accepted tree, or the two hashes would differ for
                // every document after the first.
                let mut candidate = candidate.clone();
                let _ = shift_node_ids(&mut candidate, offset);
                sha256_hex(render_nested(&self.title, &self.url, &candidate).as_bytes())
            });
            let diverged = candidate_hash
                .as_ref()
                .map(|candidate| candidate != &legacy_hash);
            (Some(legacy_hash), candidate_hash, diverged)
        } else {
            (None, None, None)
        };
        self.last_settle = Some(crate::observability::SettleBreakdown {
            nav_ms,
            poll_ms,
            sleep_ms,
            ax_fetch_ms,
            compress_ms,
            title_url_ms,
            render_ms,
            iterations,
            ax_fetches,
            exit_reason: exit_reason.to_string(),
            candidate_accept_ms,
            legacy_tree_sha256,
            candidate_tree_sha256,
            shadow_diverged,
            raw_ax_nodes: raw_ax_nodes as u64,
            semantic_nodes: nodes.len() as u64,
            mutation_count,
            mutation_last_ms,
            mutation_quiet_ms,
            mutation_would_delay_candidate,
        });
        self.action_map = map;
        self.action_sessions = action_sessions;
        self.frame_sessions = frame_sessions;
        self.action_labels = build_action_labels(&nodes);
        self.last_tree = rendered.clone();
        tracing::debug!(target: "flashbrowse_core::session", ms = t_open.elapsed().as_millis(),
            nodes = nodes.len(),
            settle = ?self.last_settle,
            "open complete"
        );
        self.last_nodes = nodes;
        Ok((rendered, accepted_raw_nodes))
    }

    /// Navigate back one entry in session history and return the refreshed tree.
    pub async fn back(&mut self) -> Result<String, CoreError> {
        let hist = page::get_navigation_history(&self.client, &self.session_id).await?;
        let target = adjacent_history_entry(&hist, -1)
            .ok_or_else(|| CoreError::NavigationFailed("no previous history entry".to_string()))?;
        self.net.reset();
        page::navigate_to_history_entry(&self.client, &self.session_id, target.id).await?;
        self.settle_after_history_nav().await
    }

    /// Navigate forward one entry in session history and return the refreshed tree.
    pub async fn forward(&mut self) -> Result<String, CoreError> {
        let hist = page::get_navigation_history(&self.client, &self.session_id).await?;
        let target = adjacent_history_entry(&hist, 1)
            .ok_or_else(|| CoreError::NavigationFailed("no next history entry".to_string()))?;
        self.net.reset();
        page::navigate_to_history_entry(&self.client, &self.session_id, target.id).await?;
        self.settle_after_history_nav().await
    }

    /// Reload the current page and return the refreshed tree.
    pub async fn reload(&mut self, ignore_cache: bool) -> Result<String, CoreError> {
        self.net.reset();
        page::reload(&self.client, &self.session_id, ignore_cache).await?;
        self.settle_after_history_nav().await
    }

    async fn settle_after_history_nav(&mut self) -> Result<String, CoreError> {
        flashbrowse_cdp::runtime::run(self.settle_after_history_nav_inner()).await?
    }

    async fn settle_after_history_nav_inner(&mut self) -> Result<String, CoreError> {
        // Brief grace period so Chrome begins transitioning out of the old document.
        tokio::time::sleep(Duration::from_millis(60)).await;
        self.wait_for_popup_settle().await?;
        self.refresh_title_url().await;
        if self.url.starts_with("chrome-error://") {
            self.invalidate_tree();
            return Err(CoreError::NavigationFailed(self.url.clone()));
        }
        self.rebuild_tree().await
    }

    /// Wait until `condition` holds or `timeout_ms` elapses (capped 100..=30_000 ms),
    /// then return the refreshed semantic tree.
    pub async fn wait_for(
        &mut self,
        condition: WaitCondition,
        timeout_ms: u64,
    ) -> Result<String, CoreError> {
        flashbrowse_cdp::runtime::run(self.wait_for_inner(condition, timeout_ms)).await?
    }

    async fn wait_for_inner(
        &mut self,
        condition: WaitCondition,
        timeout_ms: u64,
    ) -> Result<String, CoreError> {
        let clamped = timeout_ms.clamp(100, 30_000);
        let deadline = {
            let now = tokio::time::Instant::now();
            now.checked_add(Duration::from_millis(clamped))
                .unwrap_or(now)
        };
        loop {
            let matched = match &condition {
                WaitCondition::Text(needle) => {
                    let needle_js = serde_json::to_string(needle)?;
                    let expr = format!(
                        r#"(() => {{
      const want = {needle_js};
      const pending = [document];
      while (pending.length) {{
        const root = pending.pop();
        if (root === document && document.body && (document.body.innerText || '').includes(want)) return true;
        if (root instanceof ShadowRoot && (root.textContent || '').includes(want)) return true;
        for (const el of root.querySelectorAll('*')) {{
          if (el.shadowRoot) pending.push(el.shadowRoot);
        }}
      }}
      return false;
    }})()"#
                    );
                    let in_main = self
                        .driver
                        .evaluate(&expr)
                        .await
                        .ok()
                        .and_then(|v| v.as_bool())
                        .unwrap_or(false);
                    if in_main {
                        true
                    } else {
                        // The frames of the page are separate documents, so
                        // the text of a cross-site frame is not in the walk
                        // above. A freshly read tree carries the frames of
                        // the page, and it is searched with the rule
                        // `browser_verify` and `browser_find` use.
                        super::verify::tree_contains_text_cdp(self, needle).await
                    }
                }
                WaitCondition::Selector(selector) => {
                    // The main document is asked with a walk that also reaches
                    // open shadow roots. The frames of the page are separate
                    // sessions, so every frame session is asked too: a selector
                    // that only matches inside a cross-site frame used to wait
                    // for something the page already had.
                    let sel_js = serde_json::to_string(selector)?;
                    let expr = format!(
                        r#"(() => {{
      const sel = {sel_js};
      const pending = [document];
      while (pending.length) {{
        const root = pending.pop();
        try {{ if (root.querySelector(sel)) return true; }} catch (_) {{ return false; }}
        for (const el of root.querySelectorAll('*')) {{
          if (el.shadowRoot) pending.push(el.shadowRoot);
        }}
      }}
      return false;
    }})()"#
                    );
                    let in_main = self
                        .driver
                        .evaluate(&expr)
                        .await
                        .ok()
                        .and_then(|v| v.as_bool())
                        .unwrap_or(false);
                    if in_main {
                        true
                    } else {
                        match self.selector_matches(selector).await {
                            Ok(matches) => matches.count > 0,
                            Err(_) => false,
                        }
                    }
                }
                WaitCondition::UrlContains(part) => self
                    .driver
                    .evaluate("location.href")
                    .await
                    .ok()
                    .and_then(|v| v.as_str().map(|s| s.contains(part.as_str())))
                    .unwrap_or(false),
                WaitCondition::NetworkIdle { quiet_ms } => self.net.idle(*quiet_ms),
            };
            if matched {
                self.refresh_title_url().await;
                return self.rebuild_tree().await;
            }
            if tokio::time::Instant::now() >= deadline {
                // A timeout is not a navigation failure: the page did not
                // fail, the condition simply never became true.
                return Err(CoreError::WaitTimeout {
                    timeout_ms: clamped,
                    condition: match &condition {
                        WaitCondition::Text(text) => {
                            format!("the text {text:?} did not appear")
                        }
                        WaitCondition::Selector(selector) => {
                            format!("no element matched the selector {selector:?}")
                        }
                        WaitCondition::UrlContains(part) => {
                            format!("the URL never contained {part:?}")
                        }
                        WaitCondition::NetworkIdle { quiet_ms } => {
                            format!("the network was never idle for {quiet_ms}ms")
                        }
                    },
                });
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }
}

/// Whether the document being polled is plausibly the navigation target.
///
/// A navigation to a new URL must not settle on the previous document: the
/// tree would belong to the old page while the caller believes it opened a
/// new one.
fn navigation_target_observed(
    requested: &str,
    before_href: &str,
    observed_href: &str,
    saw_new_document: bool,
) -> bool {
    if crate::session::is_about_blank(requested) {
        return true;
    }
    if saw_new_document {
        return true;
    }
    if urls_without_fragment(requested) == urls_without_fragment(before_href) {
        return true;
    }
    urls_without_fragment(requested) == urls_without_fragment(observed_href)
}

fn urls_without_fragment(url: &str) -> &str {
    url.split('#').next().unwrap_or(url)
}

fn navigation_request_event_matches(
    params: &serde_json::Value,
    nav_loader: Option<&str>,
    requested_url: &str,
) -> bool {
    let loader = params.get("loaderId").and_then(|v| v.as_str());
    let document_url = params
        .get("documentURL")
        .and_then(|v| v.as_str())
        .or_else(|| {
            params
                .get("request")
                .and_then(|r| r.get("url"))
                .and_then(|u| u.as_str())
        });
    let loader_match = nav_loader.is_none_or(|expected| loader == Some(expected));
    let url_match = document_url
        .is_some_and(|seen| urls_without_fragment(seen) == urls_without_fragment(requested_url));
    loader_match || url_match
}

/// Wait for main-document network signals that can lag under load before
/// deciding a navigation never left the browser.
#[allow(clippy::too_many_arguments)]
async fn drain_navigation_network_activity(
    network_rx: &mut tokio::sync::broadcast::Receiver<flashbrowse_cdp::EventEnvelope>,
    session_id: &str,
    nav_loader: Option<&str>,
    url: &str,
    requests_before: u64,
    net: &NetActivity,
    nav_loader_request_seen: &mut bool,
    budget: Duration,
) {
    let end = tokio::time::Instant::now()
        .checked_add(budget)
        .unwrap_or_else(tokio::time::Instant::now);
    while tokio::time::Instant::now() < end {
        while let Ok(env) = network_rx.try_recv() {
            if env.session_id.as_deref() != Some(session_id) {
                continue;
            }
            if navigation_request_event_matches(&env.params, nav_loader, url) {
                *nav_loader_request_seen = true;
            }
        }
        if *nav_loader_request_seen || net.requests().saturating_sub(requests_before) > 0 {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

/// Whether a settle that expired may re-issue its navigation once.
///
/// Only when nothing was sent: no new document committed, no lifecycle event
/// for our loader arrived, and the session's network tracker saw no request
/// since the navigation was issued. In that case the browser dropped the
/// navigation before it did anything, so sending it again is idempotent. A
/// request or a lifecycle event means the navigation is live and a second one
/// would race it, so it is never re-issued then.
#[allow(clippy::too_many_arguments)]
pub(crate) fn should_reissue(
    allow_reissue: bool,
    requested_url: &str,
    before_href: &str,
    observed_href: &str,
    saw_new_document: bool,
    last_lifecycle: Option<&str>,
    requests_since_navigate: u64,
    net_inflight: usize,
    ready_state: &str,
    nav_loader_request_seen: bool,
) -> bool {
    allow_reissue
        && !navigation_target_observed(
            requested_url,
            before_href,
            observed_href,
            saw_new_document,
        )
        && last_lifecycle.is_none()
        && !nav_loader_request_seen
        && requests_since_navigate == 0
        && net_inflight == 0
        // The fast re-issue check can run before the first readyState poll;
        // an empty value is unknown, not "not loading".
        && !ready_state.is_empty()
        && !ready_state.eq_ignore_ascii_case("loading")
}

/// How long the settle loop naps before it looks again.
///
/// Before the first tree a full tick gives the document, and Chromium's
/// accessibility tree, time to populate. After that the tick is only a
/// ceiling: the window is the evidence the loop needs, so the nap is what is
/// left of it, and the confirming fetch lands when the window elapses
/// instead of a whole tick later. The nap is never zero, so a loop that is
/// already past its window still yields to the runtime.
fn settle_dom_ax_ratio_ok(dom_count: u64, raw_ax_nodes: usize) -> bool {
    dom_count < 100 || raw_ax_nodes as u64 >= dom_count.div_ceil(4)
}

fn settle_nap_ms(raw_ax_nodes: usize, quiet_hint_ms: u64, elapsed: Duration, tick_ms: u64) -> u64 {
    if raw_ax_nodes == 0 {
        return tick_ms;
    }
    let remaining =
        quiet_hint_ms.saturating_sub(u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX));
    remaining.clamp(1, tick_ms)
}

#[cfg(test)]
mod settle_nap_tests {
    use super::{settle_nap_ms, should_reissue};
    use std::time::Duration;

    #[test]
    fn the_dom_ax_ratio_heuristic_guards_sparse_trees_on_large_pages() {
        assert!(super::settle_dom_ax_ratio_ok(50, 10));
        assert!(!super::settle_dom_ax_ratio_ok(200, 40));
        assert!(super::settle_dom_ax_ratio_ok(200, 50));
    }

    #[test]
    fn before_the_first_tree_the_nap_is_a_full_tick() {
        assert_eq!(settle_nap_ms(0, 1200, Duration::from_millis(0), 100), 100);
    }

    #[test]
    fn inside_the_window_the_nap_is_a_tick() {
        assert_eq!(
            settle_nap_ms(40, 1200, Duration::from_millis(300), 100),
            100
        );
    }

    #[test]
    fn near_the_end_of_the_window_only_the_remainder_is_spent() {
        // The old loop always spent a whole tick here, which is where the
        // 100 to 150 ms of overshoot per open came from.
        assert_eq!(
            settle_nap_ms(40, 1200, Duration::from_millis(1150), 100),
            50
        );
    }

    #[test]
    fn a_window_that_has_alapsed_still_yields() {
        assert_eq!(settle_nap_ms(40, 250, Duration::from_millis(250), 100), 1);
        assert_eq!(settle_nap_ms(40, 250, Duration::from_millis(900), 100), 1);
    }

    /// The re-issue is only for a navigation that provably never left the
    /// browser, and only once.
    #[test]
    fn a_dropped_navigation_is_reissued_once_and_nothing_else_is() {
        const URL: &str = "http://fault.test/";
        const BLANK: &str = "about:blank";
        // Dropped: no commit, no lifecycle event, no request.
        assert!(should_reissue(
            true, URL, BLANK, BLANK, false, None, 0, 0, "complete", false
        ));
        // A request was sent: the navigation is live, never re-issue.
        assert!(!should_reissue(
            true, URL, BLANK, BLANK, false, None, 1, 0, "complete", false
        ));
        assert!(!should_reissue(
            true, URL, BLANK, BLANK, false, None, 0, 0, "complete", true
        ));
        // A lifecycle event arrived: the browser is working on it.
        assert!(!should_reissue(
            true,
            URL,
            BLANK,
            BLANK,
            false,
            Some("init Some(\"L1\")"),
            0,
            0,
            "complete",
            false
        ));
        // The document committed.
        assert!(!should_reissue(
            true, URL, BLANK, URL, true, None, 0, 0, "complete", false
        ));
        // Already re-issued once.
        assert!(!should_reissue(
            false, URL, BLANK, BLANK, false, None, 0, 0, "complete", false
        ));
        // A document still loading or a request in flight means live.
        assert!(!should_reissue(
            true, URL, BLANK, BLANK, false, None, 0, 0, "loading", false
        ));
        assert!(!should_reissue(
            true, URL, BLANK, BLANK, false, None, 0, 1, "complete", false
        ));
        // Before the first poll, readyState is unknown.
        assert!(!should_reissue(
            true, URL, BLANK, BLANK, false, None, 0, 0, "", false
        ));
        // The bar already shows the target URL even though commit is pending.
        assert!(!should_reissue(
            true, URL, BLANK, URL, false, None, 0, 0, "complete", false
        ));
    }

    #[test]
    fn a_navigation_to_a_new_url_cannot_settle_on_the_previous_document() {
        assert!(!super::navigation_target_observed(
            "http://fake.test/page",
            "about:blank",
            "about:blank",
            false
        ));
        assert!(super::navigation_target_observed(
            "http://fake.test/page",
            "about:blank",
            "http://fake.test/page",
            false
        ));
        assert!(super::navigation_target_observed(
            "http://fake.test/page#one",
            "http://fake.test/page",
            "http://fake.test/page#two",
            false
        ));
    }
}
