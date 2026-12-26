use super::*;
use crate::session::navigation_identity::DocumentIdentity;
use crate::session::{document_block, shift_tree_into_block};

/// Append what the browser reported since the navigation was sent to a
/// navigate timeout, plus what Firefox wrote to stderr while the navigation
/// was waiting.
///
/// Only a timeout carries a detail of its own; every other error is reported
/// exactly as the browser or the transport produced it.
fn with_request_evidence(
    error: flashbrowse_bidi::BidiError,
    requests: usize,
    blocked_without_request_id: u64,
    firefox_stderr: Option<&str>,
) -> flashbrowse_bidi::BidiError {
    match error {
        flashbrowse_bidi::BidiError::Timeout { method, detail } => {
            let mut evidence = format!(
                "the browser reported {requests} request{} since the navigation was sent",
                if requests == 1 { "" } else { "s" }
            );
            if blocked_without_request_id > 0 {
                evidence.push_str(&format!(
                    "; {blocked_without_request_id} blocked request{} could not be answered because no request id was present",
                    if blocked_without_request_id == 1 { "" } else { "s" }
                ));
            }
            let mut detail = if detail.is_empty() {
                evidence
            } else {
                format!("{detail}; {evidence}")
            };
            if let Some(tail) = firefox_stderr {
                let trimmed = tail.trim_end();
                if !trimmed.is_empty() {
                    detail.push_str(&format!("\nFirefox stderr tail:\n{trimmed}"));
                }
            }
            flashbrowse_bidi::BidiError::Timeout { method, detail }
        }
        other => other,
    }
}

impl BidiSession {
    pub(super) async fn refresh_title_url(&mut self) {
        if let Ok(Value::String(s)) = self.driver.evaluate("document.title").await {
            self.title = s;
        }
        if let Ok(Value::String(s)) = self.driver.evaluate("location.href").await {
            if !s.is_empty() {
                self.url = s;
            }
        }
    }

    pub(super) async fn wait_for_popup_settle(&self) -> Result<(), CoreError> {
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
                } else if now.duration_since(stable_since) >= Duration::from_millis(400) {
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
        Ok(())
    }

    fn is_error_url(url: &str) -> bool {
        url.starts_with("about:neterror")
            || url.starts_with("about:certerror")
            || url.starts_with("about:blocked")
    }

    pub(in crate::session) async fn open(&mut self, url: &str) -> Result<String, CoreError> {
        self.open_with_raw_snapshot(url)
            .await
            .map(|(rendered, _)| rendered)
    }

    pub(in crate::session) async fn open_with_raw_snapshot(
        &mut self,
        url: &str,
    ) -> Result<(String, Vec<AXNode>), CoreError> {
        // A local file is refused unless the caller opted in. The refusal
        // happens before the navigation, so nothing is opened and nothing
        // is left half-loaded.
        crate::url_norm::check_file_url(url, self.allow_file)?;
        let _capture_lock = self.lock_faithful_render().await?;
        let t_open = std::time::Instant::now();
        let shadow_enabled = settle_shadow_enabled();
        // The identity of the document the page is showing now. A navigation
        // that leaves it unchanged never reached a new document, and the
        // tree it produces belongs to the page that was already open.
        let before_identity = DocumentIdentity::read(&self.driver).await;

        self.net.reset();
        // A context the startup escalation created with `background: true` has
        // never been brought to the front, and a hidden tab is one shape a
        // stalled load takes. It is this session's own tab, so activating it
        // touches nobody else's document, and it happens once.
        if self.activate_before_first_navigation {
            self.activate_before_first_navigation = false;
            if let Err(error) = browsing_context::activate(&self.client, &self.context_id).await {
                tracing::warn!(
                    target: "flashbrowse_core::session",
                    context = %self.context_id,
                    %error,
                    "the context created in the background could not be activated before its first navigation"
                );
            }
        }
        let t_nav = std::time::Instant::now();
        // The navigate budget is the 30s `NAVIGATE_TIMEOUT`, but a loaded
        // runner needs the deadline the existing scale path already moves
        // (`FLASHBROWSE_TEST_TIMEOUT_SCALE`): `max` keeps production at 30s
        // and lets a test host raise it without changing what is accepted.
        let navigate_budget = browsing_context::NAVIGATE_TIMEOUT.max(self.timeouts.open);
        let nav = match browsing_context::navigate_with_timeout(
            &self.client,
            &self.context_id,
            url,
            "complete",
            navigate_budget,
        )
        .await
        {
            Ok(n) => n,
            Err(err) => {
                self.invalidate_tree();
                // A BiDi transport or protocol failure, not a browser error
                // page: `CoreError::Bidi` keeps a navigate timeout from
                // reading as "the page failed to load". How many requests the
                // browser reported since the navigation was sent travels with
                // a timeout, because zero means the browser never sent it and
                // more means nothing answered it.
                let requests = self.net.requests_since_reset();
                let blocked_without_request_id = self.intercept.blocked_without_request_id_count();
                let firefox_stderr = self
                    .firefox
                    .as_ref()
                    .map(flashbrowse_bidi::FirefoxProcess::stderr_tail);
                return Err(CoreError::Bidi(with_request_evidence(
                    err,
                    requests,
                    blocked_without_request_id,
                    firefox_stderr.as_deref(),
                )));
            }
        };
        let nav_ms = t_nav.elapsed().as_millis() as u64;
        self.url = if nav.url.is_empty() {
            url.to_string()
        } else {
            nav.url
        };
        let t_titles = std::time::Instant::now();
        self.refresh_title_url().await;
        let mut title_url_ms = t_titles.elapsed().as_millis() as u64;

        if Self::is_error_url(&self.url) {
            self.invalidate_tree();
            return Err(CoreError::NavigationFailed(self.url.clone()));
        }

        let mut raw_ax_nodes = 0usize;
        let mut nodes: Vec<crate::tree::SemanticNode> = Vec::new();
        let mut map = ActionMap::new();
        let mut fingerprint = 0u64;
        let mut poll_ms = 0u64;
        let mut sleep_ms = 0u64;
        let mut ax_fetch_ms = 0u64;
        let mut compress_ms = 0u64;
        let mut iterations = 0u64;
        let mut ax_fetches = 0u64;
        let mut exit_reason = "deadline";
        let mut last_raw_nodes = Vec::new();

        const QUIET_MS_STATIC: u64 = 250;
        const QUIET_MS_DYNAMIC: u64 = 600;
        const QUIET_MS_SMALL_TREE: u64 = 1200;
        let deadline = {
            let now = tokio::time::Instant::now();
            now.checked_add(self.timeouts.open).unwrap_or(now)
        };
        let tick_ms: u64 = 100;
        let mut last_change = tokio::time::Instant::now();
        let mut prev_dom = (0u64, 0u64);
        let mut saw_change = false;

        loop {
            iterations = iterations.saturating_add(1);
            if tokio::time::Instant::now() >= deadline {
                break;
            }
            let t_sleep = std::time::Instant::now();
            tokio::time::sleep(Duration::from_millis(tick_ms)).await;
            sleep_ms = sleep_ms.saturating_add(t_sleep.elapsed().as_millis() as u64);

            let mut ready_state = String::from("loading");
            let mut dom_count = 0u64;
            let mut text_len = 0u64;
            let mut provably_static = false;
            let t_poll = std::time::Instant::now();
            let cheap_expr = r#"(() => {
  let count = 0;
  let textLen = document.body ? document.body.innerText.length : 0;
  const pending = [document];
  while (pending.length) {
    const root = pending.pop();
    const els = root.querySelectorAll('*');
    count += els.length;
    for (const el of els) {
      if (el.shadowRoot) {
        textLen += (el.shadowRoot.textContent || '').length;
        pending.push(el.shadowRoot);
      }
      if (el.tagName === 'IFRAME') {
        try {
          const cd = el.contentDocument;
          if (cd && cd.body) {
            textLen += (cd.body.innerText || '').length;
            pending.push(cd);
          }
        } catch (_) {}
      }
    }
  }
  const isStatic = document.scripts.length === 0 && document.querySelectorAll('iframe').length === 0 && !document.querySelector('meta[http-equiv=refresh]');
  return `${document.readyState}|${count}|${textLen}|${isStatic}`;
})()"#;
            if let Ok(Value::String(s)) = self.driver.evaluate(cheap_expr).await {
                let mut it = s.split('|');
                ready_state = it.next().unwrap_or("loading").to_string();
                dom_count = it.next().unwrap_or("0").parse().unwrap_or(0);
                text_len = it.next().unwrap_or("0").parse().unwrap_or(0);
                provably_static = it.next().unwrap_or("false") == "true";
            }
            poll_ms = poll_ms.saturating_add(t_poll.elapsed().as_millis() as u64);

            let page_complete = ready_state.eq_ignore_ascii_case("complete");
            let parsed = !ready_state.eq_ignore_ascii_case("loading");
            if !parsed {
                last_change = tokio::time::Instant::now();
                continue;
            }

            let cheap_now = (dom_count, text_len);
            if prev_dom == (0, 0) {
                prev_dom = cheap_now;
            } else if cheap_now != prev_dom {
                prev_dom = cheap_now;
                last_change = tokio::time::Instant::now();
                saw_change = true;
                continue;
            }

            let quiet_ms = if saw_change {
                QUIET_MS_DYNAMIC
            } else if raw_ax_nodes < 100 && !provably_static {
                QUIET_MS_SMALL_TREE
            } else {
                QUIET_MS_STATIC
            };
            let quiet_enough = last_change.elapsed() >= Duration::from_millis(quiet_ms);
            let tree_unready =
                raw_ax_nodes == 0 || (raw_ax_nodes < 20 && dom_count >= 20 && !page_complete);
            if !tree_unready && !quiet_enough {
                continue;
            }

            let t_fetch = std::time::Instant::now();
            let fresh = match self.driver.get_full_ax_tree().await {
                Ok(nodes) => nodes,
                Err(error) => {
                    self.invalidate_tree();
                    return Err(error);
                }
            };
            ax_fetch_ms = ax_fetch_ms.saturating_add(t_fetch.elapsed().as_millis() as u64);
            ax_fetches = ax_fetches.saturating_add(1);
            let t_compress = std::time::Instant::now();
            let raw_before = raw_ax_nodes;
            raw_ax_nodes = fresh.len();
            let (n2, m2) = compress(&fresh);
            let fp2 = tree_fingerprint(&n2, &m2);
            let same = raw_before == raw_ax_nodes && fp2 == fingerprint;
            nodes = n2;
            map = m2;
            fingerprint = fp2;
            compress_ms = compress_ms.saturating_add(t_compress.elapsed().as_millis() as u64);

            let net_idle = self.net.idle(250);
            let first_fetch = raw_before == 0;
            // An empty document settles: `about:blank` has no content by
            // definition, so its empty tree is the truth and not a broken
            // extraction.
            let empty_document =
                nodes.is_empty() && page_complete && crate::session::is_about_blank(url);
            let frames = self.driver.last_frame_walk();
            let stable = same
                && (!nodes.is_empty() || empty_document)
                && (page_complete || net_idle)
                && (!first_fetch || !saw_change)
                && quiet_enough
                && !tree_unready
                && frames.pending == 0;

            last_raw_nodes = fresh;
            if stable {
                exit_reason = "settled";
                break;
            }
            if !same {
                last_change = tokio::time::Instant::now();
                if raw_before > 0 {
                    saw_change = true;
                }
            }
        }

        if exit_reason == "deadline" {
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
                candidate_accept_ms: None,
                legacy_tree_sha256: None,
                candidate_tree_sha256: None,
                shadow_diverged: None,
                raw_ax_nodes: raw_ax_nodes as u64,
                semantic_nodes: nodes.len() as u64,
                mutation_count: None,
                mutation_last_ms: None,
                mutation_quiet_ms: None,
                mutation_would_delay_candidate: None,
            });
            self.invalidate_tree();
            return Err(CoreError::NavigationFailed(
                crate::session::settle_timeout_message(
                    self.timeouts,
                    &flashbrowse_tls::redact_url(&self.url),
                ),
            ));
        }

        if nodes.is_empty() && !crate::session::is_about_blank(url) {
            self.invalidate_tree();
            return Err(CoreError::NavigationFailed(format!(
                "page produced no accessibility content: {}",
                flashbrowse_tls::redact_url(&self.url)
            )));
        }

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
            &self.driver,
            &before_identity,
            url,
            &self.url,
        )
        .await?;
        if outcome.is_stale() {
            self.invalidate_tree();
            return Err(outcome.stale_refusal(url, &self.url));
        }
        // Every document has its own block of action IDs. An ID printed for
        // an earlier document is not in this map any more, so a stale ID
        // fails with ActionNotFound instead of writing into another element.
        let (_, offset) = document_block(
            &mut self.action_space,
            &mut self.document_keyer,
            &self.driver,
            &self.url,
            crate::tree::action_ids::highest_local_id(&nodes),
        )
        .await?;
        shift_tree_into_block(
            &mut self.action_space,
            offset,
            &mut nodes,
            &mut map,
            &mut HashMap::new(),
        )?;
        let t_render = std::time::Instant::now();
        self.record_depth_omission();
        let mut rendered = render_nested(&self.title, &self.url, &nodes);
        // The walk reports what its depth limit left out, so the tree says so
        // instead of reading as complete.
        rendered.push_str(&depth_note(self.depth_omitted));
        if nodes.is_empty() {
            // The document is empty on purpose. The tree says so, so an
            // agent does not read the empty tree as a broken extraction.
            rendered.push_str(
                "\nnote: the document has no accessible content (about:blank is empty by definition)\n",
            );
        }
        let render_ms = t_render.elapsed().as_millis() as u64;
        let tree_hash = if shadow_enabled {
            Some(sha256_hex(rendered.as_bytes()))
        } else {
            None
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
            candidate_accept_ms: None,
            legacy_tree_sha256: tree_hash,
            candidate_tree_sha256: None,
            shadow_diverged: None,
            raw_ax_nodes: raw_ax_nodes as u64,
            semantic_nodes: nodes.len() as u64,
            mutation_count: None,
            mutation_last_ms: None,
            mutation_quiet_ms: None,
            mutation_would_delay_candidate: None,
        });
        let _ = t_open;
        self.action_labels = build_action_labels(&nodes);
        self.action_map = map;
        self.last_tree = rendered.clone();
        self.last_nodes = nodes;
        Ok((rendered, last_raw_nodes))
    }

    pub(in crate::session) async fn back(&mut self) -> Result<String, CoreError> {
        let len = self
            .driver
            .evaluate("window.history.length")
            .await
            .ok()
            .and_then(|v| v.as_u64())
            .unwrap_or(1);
        if len <= 1 {
            return Err(CoreError::NavigationFailed(
                "no previous history entry".to_string(),
            ));
        }
        self.net.reset();
        browsing_context::traverse_history(&self.client, &self.context_id, -1)
            .await
            .map_err(|_| CoreError::NavigationFailed("no previous history entry".to_string()))?;
        self.settle_after_history_nav().await
    }

    pub(in crate::session) async fn forward(&mut self) -> Result<String, CoreError> {
        self.net.reset();
        browsing_context::traverse_history(&self.client, &self.context_id, 1)
            .await
            .map_err(|_| CoreError::NavigationFailed("no next history entry".to_string()))?;
        self.settle_after_history_nav().await
    }

    pub(in crate::session) async fn reload(
        &mut self,
        ignore_cache: bool,
    ) -> Result<String, CoreError> {
        self.net.reset();
        // Firefox rejects `browsingContext.reload`'s `ignoreCache` argument, so
        // a hard reload is expressed by bypassing the cache for this context
        // around the reload instead.
        if ignore_cache {
            let _ = network::set_cache_behavior(
                &self.client,
                "bypass",
                Some(&[self.context_id.as_str()]),
            )
            .await;
        }
        let reload_res = browsing_context::reload(&self.client, &self.context_id, "complete").await;
        if ignore_cache {
            let _ = network::set_cache_behavior(
                &self.client,
                "default",
                Some(&[self.context_id.as_str()]),
            )
            .await;
        }
        reload_res?;
        self.settle_after_history_nav().await
    }

    async fn settle_after_history_nav(&mut self) -> Result<String, CoreError> {
        tokio::time::sleep(Duration::from_millis(60)).await;
        self.wait_for_popup_settle().await?;
        self.refresh_title_url().await;
        if Self::is_error_url(&self.url) {
            self.invalidate_tree();
            return Err(CoreError::NavigationFailed(self.url.clone()));
        }
        self.rebuild_tree().await
    }

    pub(in crate::session) async fn wait_for(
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
                    // The tree of the context carries its frames, and the
                    // text is matched the way `browser_verify` and
                    // `browser_find` match it.
                    let wanted = needle.to_lowercase();
                    self.driver
                        .get_full_ax_tree()
                        .await
                        .ok()
                        .is_some_and(|nodes| {
                            nodes.iter().any(|node| {
                                node.name.as_ref().is_some_and(|name| {
                                    name.as_text().to_lowercase().contains(&wanted)
                                })
                            })
                        })
                }
                WaitCondition::Selector(selector) => {
                    // The main document is asked with a walk that also reaches
                    // open shadow roots. A frame of the context is not part of
                    // that document, so the tree walk is asked for the matches
                    // of the selector as well: it covers every frame of the
                    // context, which is the ground the tree itself covers.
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
                        self.driver
                            .set_pending_selector(Some(selector.clone()))
                            .await;
                        let walked = self.driver.get_full_ax_tree().await.is_ok();
                        let matches = self.driver.take_selector_matches().await;
                        self.driver.set_pending_selector(None).await;
                        walked && matches.count > 0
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

#[cfg(test)]
mod tests {
    use super::with_request_evidence;
    use flashbrowse_bidi::BidiError;

    fn timeout_detail(error: BidiError) -> String {
        match error {
            BidiError::Timeout { detail, .. } => detail,
            other => panic!("expected a timeout, got {other:?}"),
        }
    }

    #[test]
    fn navigate_timeout_quotes_firefox_stderr_when_present() {
        let error = BidiError::Timeout {
            method: "browsingContext.navigate".to_string(),
            detail: "no load event within 30s".to_string(),
        };
        let detail = timeout_detail(with_request_evidence(
            error,
            2,
            0,
            Some("RemoteAgent TRACE Received: network.beforeRequestSent\n\n"),
        ));
        assert_eq!(
            detail,
            "no load event within 30s; the browser reported 2 requests since the navigation was sent\nFirefox stderr tail:\nRemoteAgent TRACE Received: network.beforeRequestSent"
        );
    }

    #[test]
    fn navigate_timeout_without_stderr_adds_no_tail_heading() {
        for stderr in [None, Some(""), Some(" \n")] {
            let error = BidiError::Timeout {
                method: "browsingContext.navigate".to_string(),
                detail: String::new(),
            };
            assert_eq!(
                timeout_detail(with_request_evidence(error, 1, 0, stderr)),
                "the browser reported 1 request since the navigation was sent"
            );
        }
    }

    #[test]
    fn navigate_timeout_reports_blocked_requests_without_request_id() {
        let error = BidiError::Timeout {
            method: "browsingContext.navigate".to_string(),
            detail: String::new(),
        };
        assert_eq!(
            timeout_detail(with_request_evidence(error, 0, 2, None)),
            "the browser reported 0 requests since the navigation was sent; 2 blocked requests could not be answered because no request id was present"
        );
    }
}
