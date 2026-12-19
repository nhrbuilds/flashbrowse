use super::*;

/// Test-only: make `select_tab`'s per-session state restore fail.
///
/// The restore only fails when a real CDP call rejects it, and nothing
/// reachable makes that happen deterministically after a successful attach:
/// a `chrome://` target accepts `Fetch.enable`, an invalid route rule is
/// rejected before it is ever stored, and a crashed renderer fails at attach
/// instead. So the failure is injected. Without it the ownership bug is
/// invisible, because the old code was already correct on the success path.
///
/// The injection is scoped to the session that asked for it, so a test running
/// in parallel cannot see it.
impl CdpSession {
    #[cfg(test)]
    pub(crate) fn set_restore_fails_for_tests(&mut self, fail: bool) {
        self.restore_fails_for_tests = fail;
    }

    /// Create a new isolated session inside an existing `browserContextId` on the same Chrome.
    pub(crate) async fn new_in_context(
        client: Arc<CdpClient>,
        browser_ws_url: String,
        browser_context_id: String,
        config: &SessionConfig,
    ) -> Result<Self, CoreError> {
        let t = target::create_target_in_context(&client, "about:blank", Some(&browser_context_id))
            .await?;
        let mut sess =
            Self::attach_with_client(client, browser_ws_url, Some(t.target_id), config).await?;
        sess.browser_context_id = Some(browser_context_id);
        Ok(sess)
    }

    /// Spawn an isolated incognito-like `BrowserSession` sharing this Chrome process.
    pub async fn create_isolated_context(&self, config: &SessionConfig) -> Result<Self, CoreError> {
        let cid = target::create_browser_context(&self.client).await?;
        let mut cleanup = BrowserContextCleanup::new(self.client.clone(), cid.clone());
        match Self::new_in_context(
            self.client.clone(),
            self.browser_ws_url.clone(),
            cid.clone(),
            config,
        )
        .await
        {
            Ok(mut sess) => {
                cleanup.browser_context_id = None;
                // The overrides belong to the browser session, so the new
                // context starts with them applied.
                let media = self.media_emulation.clone();
                sess.apply_media_emulation(&media).await?;
                Ok(sess)
            }
            Err(err) => {
                if let Err(cleanup_error) = cleanup.dispose().await {
                    tracing::warn!(target: "flashbrowse_core::session", %cleanup_error, "isolated browser context cleanup failed after creation error");
                }
                Err(err)
            }
        }
    }

    pub fn current_url(&self) -> &str {
        &self.url
    }

    pub fn browser_context_id(&self) -> Option<&str> {
        self.browser_context_id.as_deref()
    }

    pub async fn list_tabs(&self) -> Result<Vec<target::TargetInfo>, CoreError> {
        let targets = target::get_targets(&self.client).await?;
        Ok(targets
            .target_infos
            .into_iter()
            .filter(|t| t.kind == "page")
            .filter(|t| t.browser_context_id == self.target_context_id)
            // A page of the browser itself (`chrome://newtab/`, a DevTools
            // window) is not a tab an agent can drive, and listing it makes
            // the tab list wrong. The tab this session is on is always kept,
            // so a session that was told to open one is never hidden from
            // itself.
            .filter(|t| t.target_id == self.target_id || !is_browser_page(&t.url))
            .collect())
    }

    /// Reattach to a live page in this session's browser context if the active
    /// page was closed outside flashbrowse. If its context has no pages left,
    /// create a blank page in that same context before reattaching.
    pub async fn recover_closed_active_tab(
        &mut self,
        config: &SessionConfig,
    ) -> Result<Vec<target::TargetInfo>, CoreError> {
        let mut tabs = self.list_tabs().await?;
        if tabs.iter().any(|tab| tab.target_id == self.target_id) {
            return Ok(tabs);
        }

        let target_id = tabs
            .iter()
            .find(|tab| !tab.url.starts_with("chrome://"))
            .or_else(|| tabs.first())
            .map(|tab| tab.target_id.clone());
        let target_id = match target_id {
            Some(target_id) => target_id,
            None => {
                target::create_target_in_context(
                    &self.client,
                    "about:blank",
                    self.target_context_id.as_deref(),
                )
                .await?
                .target_id
            }
        };

        self.select_tab(&target_id, config).await?;
        tabs = self.list_tabs().await?;
        if !tabs.iter().any(|tab| tab.target_id == self.target_id) {
            return Err(CoreError::NavigationFailed(
                "could not restore an active page in the browser context".to_string(),
            ));
        }
        Ok(tabs)
    }

    /// Consume the newest `page` target opened by `opener_id` from the
    /// `Target.targetCreated` / `Target.attachedToTarget` event tracker.
    pub fn take_popup_for(
        &self,
        opener_id: &str,
        existing: &std::collections::HashSet<String>,
    ) -> Option<target::TargetInfo> {
        take_popup_from_tracker(&self.popups, opener_id, existing)
    }

    /// The page targets this session has seen, from target events.
    ///
    /// This is the pre-action tab snapshot for popup detection: a clone of
    /// the tracker instead of a `Target.getTargets` round trip. An empty
    /// set means the session has seen no events for the tabs it inherited
    /// (a fresh attach), and the caller seeds it from one listing.
    pub fn known_page_targets(&self) -> std::collections::HashSet<String> {
        self.page_targets
            .lock()
            .map(|list| list.iter().map(|t| t.target_id.clone()).collect())
            .unwrap_or_default()
    }

    /// Merge a tab listing into the page target tracker.
    pub fn seed_page_targets(&mut self, tabs: Vec<target::TargetInfo>) {
        seed_page_targets(&self.page_targets, tabs);
    }

    /// The newest page target of `opener_id` the pre-action snapshot did
    /// not have, from the target event tracker (never consuming it).
    pub fn newest_known_popup_for(
        &self,
        opener_id: &str,
        existing: &std::collections::HashSet<String>,
    ) -> Option<target::TargetInfo> {
        newest_known_popup(&self.page_targets, opener_id, existing)
    }

    pub async fn select_tab(
        &mut self,
        target_id: &str,
        config: &SessionConfig,
    ) -> Result<String, CoreError> {
        if target_id == self.target_id {
            return Ok(self.last_tree.clone());
        }
        let tabs = self.list_tabs().await?;
        if !tabs.iter().any(|t| t.target_id == target_id) {
            return Err(CoreError::NavigationFailed(format!(
                "unknown page target: {target_id}"
            )));
        }
        let ws_url = self.browser_ws_url.clone();
        // Attach the replacement and re-apply per-session state before
        // detaching the old session or moving the Chrome handle. If any of
        // this fails, `self` stays attached and still owns the browser.
        let mut replacement = Self::attach_with_client(
            self.client.clone(),
            ws_url,
            Some(target_id.to_string()),
            config,
        )
        .await?;
        // The action ID space and the document identity belong to the
        // session, not to the page that is attached. They are carried over,
        // so the IDs of a document that is left and opened again still
        // resolve, and so the next document gets a block above every ID the
        // session has used.
        replacement.action_space = std::mem::take(&mut self.action_space);
        replacement.document_keyer = std::mem::take(&mut self.document_keyer);
        let restore = async {
            #[cfg(test)]
            if self.restore_fails_for_tests {
                return Err(CoreError::NavigationFailed(
                    "injected per-session state restore failure".to_string(),
                ));
            }
            if !self.extra_headers.is_empty() {
                replacement
                    .set_extra_headers(self.extra_headers.clone())
                    .await?;
            }
            for rule in self.routes.list_rules() {
                replacement.add_route(rule).await?;
            }
            // The media, offline and touch overrides belong to the browser
            // session, not to the page, so the new session has to carry
            // them again.
            let media = self.media_emulation.clone();
            replacement.apply_media_emulation(&media).await?;
            Ok::<(), CoreError>(())
        }
        .await;
        if let Err(error) = restore {
            let _ = target::detach_from_target(&self.client, &replacement.session_id).await;
            return Err(error);
        }
        let _ = target::detach_from_target(&self.client, &self.session_id).await;
        replacement.chrome = self.chrome.take();
        // Ownership of the context id moves to the replacement in one step, at
        // the commit point. `Drop` disposes a context id that is still set, so
        // handing it over any earlier would let a failed restore, or a panic
        // inside it, destroy the context `self` is still attached to.
        replacement.browser_context_id = self.browser_context_id.take();
        *self = replacement;
        // The tree of the replacement was built with the block of a fresh
        // space, so it is built again with the space of the session.
        let tree = self.rebuild_tree().await?;
        Ok(tree)
    }

    pub async fn close_tab(
        &mut self,
        target_id: &str,
        config: &SessionConfig,
    ) -> Result<Option<String>, CoreError> {
        let tabs = self.list_tabs().await?;
        if tabs.len() <= 1 {
            return Err(CoreError::NavigationFailed(
                "cannot close the last browser tab".into(),
            ));
        }
        if !tabs.iter().any(|t| t.target_id == target_id) {
            return Err(CoreError::NavigationFailed(format!(
                "unknown page target: {target_id}"
            )));
        }
        if target_id == self.target_id {
            let opener_id = tabs
                .iter()
                .find(|t| t.target_id == target_id)
                .and_then(|t| t.opener_id.as_deref());
            let next = opener_id
                .and_then(|oid| tabs.iter().find(|t| t.target_id == oid))
                .or_else(|| {
                    tabs.iter()
                        .find(|t| t.target_id != target_id && !t.url.starts_with("chrome://"))
                })
                .or_else(|| tabs.iter().find(|t| t.target_id != target_id));
            let Some(next) = next else {
                return Err(CoreError::NavigationFailed(
                    "Chrome reported multiple tabs but no remaining tab was available".into(),
                ));
            };
            let tree = self.select_tab(&next.target_id, config).await?;
            if !target::close_target(&self.client, target_id).await? {
                return Err(CoreError::NavigationFailed(format!(
                    "Chrome refused to close page target: {target_id}"
                )));
            }
            return Ok(Some(tree));
        }
        if !target::close_target(&self.client, target_id).await? {
            return Err(CoreError::NavigationFailed(format!(
                "Chrome refused to close page target: {target_id}"
            )));
        }
        Ok(None)
    }

    pub fn resource_policy(&self) -> ResourcePolicy {
        self.resource_policy
    }

    /// Update the active resource policy via `Network.setBlockedURLs` without
    /// restarting the browser. Only updates session state after CDP succeeds.
    pub async fn set_resource_policy(&mut self, policy: ResourcePolicy) -> Result<(), CoreError> {
        let _capture_lock = self.lock_faithful_render().await?;
        if self.resource_policy == policy {
            return Ok(());
        }
        self.driver.set_resource_policy(policy).await?;
        self.resource_policy = policy;
        Ok(())
    }

    /// Raw `CdpClient` handle (escape hatch for advanced callers).
    pub fn client(&self) -> Arc<CdpClient> {
        self.client.clone()
    }
}

/// Whether a URL is a page of the browser itself rather than of the web.
fn is_browser_page(url: &str) -> bool {
    url.starts_with("chrome://")
        || url.starts_with("devtools://")
        || url.starts_with("chrome-untrusted://")
}

#[cfg(test)]
mod tests {
    use super::is_browser_page;

    #[test]
    fn a_page_of_the_browser_is_not_a_tab_of_the_page() {
        assert!(is_browser_page("chrome://newtab/"));
        assert!(is_browser_page(
            "devtools://devtools/bundled/inspector.html"
        ));
        assert!(!is_browser_page("about:blank"));
        assert!(!is_browser_page("https://example.com/"));
    }
}
