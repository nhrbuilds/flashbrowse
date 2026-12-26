use super::*;

impl BidiSession {
    pub(in crate::session) async fn create_isolated_context(
        &self,
        config: &EngineSessionConfig,
    ) -> Result<Self, CoreError> {
        self.capabilities.require(Feature::IsolatedContexts)?;
        let mut cleanup = create_user_context_cleanup(self.client.clone()).await?;
        let user_ctx = cleanup
            .user_context
            .as_deref()
            .ok_or_else(|| CoreError::NavigationFailed("new Firefox user context was lost".into()))?
            .to_string();
        let created =
            browsing_context::create_detailed(&self.client, "tab", Some(&user_ctx), None).await?;
        // An isolated context is a tab of a user context this session
        // created, so it never owns a browser service of its own.
        let mut no_service = None;
        let mut sess = Self::build_on_client(super::lifecycle::BuildClientParams {
            firefox: None,
            ladybird: &mut no_service,
            client: self.client.clone(),
            ws_url: self.ws_url.clone(),
            bidi_session_id: self.bidi_session_id.clone(),
            context_id: created.context,
            target_user_context: Some(user_ctx.clone()),
            owned_user_context: Some(user_ctx),
            default_ua: String::new(),
            config,
            set_default_viewport: true,
            activate_before_first_navigation: created.created_in_background,
        })
        .await?;
        // The overrides belong to the browser session, so the new context
        // starts with them applied.
        let media = self.media_emulation.clone();
        sess.apply_media_emulation(&media).await?;
        sess.refresh_title_url().await;
        sess.rebuild_tree().await?;
        cleanup.user_context = None;
        Ok(sess)
    }

    pub(in crate::session) async fn list_tabs(&self) -> Result<Vec<TargetInfo>, CoreError> {
        let tree = browsing_context::get_tree(&self.client, None, Some(0)).await?;
        let mut out = Vec::new();
        for c in tree
            .into_iter()
            .filter(|c| c.parent.is_none())
            .filter(|c| c.user_context == self.target_user_context)
        {
            let title = Self::tab_title(&self.client, &c.context).await;
            out.push(TargetInfo {
                target_id: c.context,
                kind: "page".to_string(),
                url: c.url,
                title,
                opener_id: c.original_opener,
                browser_context_id: c.user_context,
            });
        }
        Ok(out)
    }

    /// Title of a Firefox tab.
    ///
    /// The browsing context tree does not report a title, so it is read from the
    /// document itself. A context that cannot be read (a print preview, a context
    /// that was closed while the tree was fetched) reports an empty title instead
    /// of failing the whole listing.
    async fn tab_title(client: &BidiClient, context: &str) -> String {
        match script::evaluate(client, context, "document.title", false).await {
            Ok(result) => match result.value {
                Value::String(title) => title,
                _ => String::new(),
            },
            Err(_) => String::new(),
        }
    }

    pub(in crate::session) async fn recover_closed_active_tab(
        &mut self,
        config: &EngineSessionConfig,
    ) -> Result<Vec<TargetInfo>, CoreError> {
        let mut tabs = self.list_tabs().await?;
        if tabs.iter().any(|tab| tab.target_id == self.context_id) {
            return Ok(tabs);
        }
        let next_ctx = tabs.first().map(|t| t.target_id.clone());
        let target_ctx = match next_ctx {
            Some(id) => id,
            None => {
                browsing_context::create(
                    &self.client,
                    "tab",
                    self.target_user_context.as_deref(),
                    None,
                )
                .await?
            }
        };
        self.select_tab(&target_ctx, config).await?;
        tabs = self.list_tabs().await?;
        if !tabs.iter().any(|tab| tab.target_id == self.context_id) {
            return Err(CoreError::NavigationFailed(
                "could not restore an active Firefox tab".into(),
            ));
        }
        Ok(tabs)
    }

    pub(in crate::session) fn take_popup_for(
        &self,
        opener_id: &str,
        existing: &HashSet<String>,
    ) -> Option<TargetInfo> {
        self.popups.take(opener_id, existing)
    }

    pub(in crate::session) async fn select_tab(
        &mut self,
        target_id: &str,
        config: &EngineSessionConfig,
    ) -> Result<String, CoreError> {
        if target_id == self.context_id {
            return Ok(self.last_tree.clone());
        }
        let tabs = self.list_tabs().await?;
        if !tabs.iter().any(|t| t.target_id == target_id) {
            return Err(CoreError::NavigationFailed(format!(
                "unknown page target: {target_id}"
            )));
        }
        let previous_context = self.context_id.clone();
        let mut switch_guard =
            BidiTabSwitchGuard::new(self.client.clone(), previous_context.clone());
        if let Err(error) = browsing_context::activate(&self.client, target_id).await {
            switch_guard.rollback().await;
            return Err(error.into());
        }
        // The service stays with the session that owns it: the replacement
        // takes it over below.
        let mut no_service = None;
        let mut replacement = match Self::build_on_client(super::lifecycle::BuildClientParams {
            firefox: None,
            ladybird: &mut no_service,
            client: self.client.clone(),
            ws_url: self.ws_url.clone(),
            bidi_session_id: self.bidi_session_id.clone(),
            context_id: target_id.to_string(),
            target_user_context: self.target_user_context.clone(),
            owned_user_context: None,
            default_ua: String::new(),
            config,
            set_default_viewport: false,
            // The switch activated this tab itself before building on it.
            activate_before_first_navigation: false,
        })
        .await
        {
            Ok(replacement) => replacement,
            Err(error) => {
                switch_guard.rollback().await;
                return Err(error);
            }
        };
        // The action ID space and the document identity belong to the
        // session, not to the page that is attached. They are carried over,
        // so the IDs of a document that is left and opened again still
        // resolve, and so the next document gets a block above every ID the
        // session has used.
        replacement.action_space = std::mem::take(&mut self.action_space);
        replacement.document_keyer = std::mem::take(&mut self.document_keyer);
        switch_guard.intercept = Some(replacement.intercept.clone());
        replacement.owned_user_context = self.owned_user_context.clone();
        let setup_result = async {
            if !self.extra_headers.is_empty() {
                replacement
                    .set_extra_headers(self.extra_headers.clone())
                    .await?;
            }
            for rule in self.intercept.list_routes() {
                replacement.add_route(rule).await?;
            }
            // The media, offline and touch overrides belong to the browser
            // session, not to the page, so the new session has to carry
            // them again.
            let media = self.media_emulation.clone();
            replacement.apply_media_emulation(&media).await?;
            replacement.wait_for_popup_settle().await?;
            replacement.refresh_title_url().await;
            replacement.rebuild_tree().await?;
            Ok::<(), CoreError>(())
        }
        .await;
        if let Err(error) = setup_result {
            switch_guard.rollback().await;
            return Err(error);
        }
        self.intercept.clear_intercept().await;
        replacement.firefox = self.firefox.take();
        replacement.ladybird = self.ladybird.take();
        *self = replacement;
        switch_guard.disarm();
        Ok(self.last_tree.clone())
    }

    pub(in crate::session) async fn close_tab(
        &mut self,
        target_id: &str,
        config: &EngineSessionConfig,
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
        if target_id == self.context_id {
            let opener_id = tabs
                .iter()
                .find(|t| t.target_id == target_id)
                .and_then(|t| t.opener_id.as_deref());
            let next = opener_id
                .and_then(|oid| tabs.iter().find(|t| t.target_id == oid))
                .or_else(|| tabs.iter().find(|t| t.target_id != target_id))
                .ok_or_else(|| {
                    CoreError::NavigationFailed(
                        "Firefox reported multiple tabs but no remaining tab was available".into(),
                    )
                })?;
            let next_id = next.target_id.clone();
            let tree = self.select_tab(&next_id, config).await?;
            browsing_context::close(&self.client, target_id).await?;
            return Ok(Some(tree));
        }
        browsing_context::close(&self.client, target_id).await?;
        Ok(None)
    }

    pub(in crate::session) async fn set_resource_policy(
        &mut self,
        policy: ResourcePolicy,
    ) -> Result<(), CoreError> {
        let _capture_lock = self.lock_faithful_render().await?;
        if self.resource_policy == policy {
            return Ok(());
        }
        self.driver.set_resource_policy(policy).await?;
        self.resource_policy = policy;
        Ok(())
    }
}

struct BidiTabSwitchGuard {
    client: Arc<BidiClient>,
    previous_context: String,
    intercept: Option<BidiInterceptController>,
    armed: bool,
}

impl BidiTabSwitchGuard {
    fn new(client: Arc<BidiClient>, previous_context: String) -> Self {
        Self {
            client,
            previous_context,
            intercept: None,
            armed: true,
        }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }

    async fn rollback(&mut self) {
        if !self.armed {
            return;
        }
        self.armed = false;
        if let Some(intercept) = self.intercept.take() {
            intercept.clear_intercept().await;
        }
        if let Err(error) = browsing_context::activate(&self.client, &self.previous_context).await {
            tracing::warn!(target: "flashbrowse_core::session", %error, "could not restore the active Firefox tab after setup failure");
        }
    }
}

impl Drop for BidiTabSwitchGuard {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        self.armed = false;
        let client = self.client.clone();
        let previous_context = self.previous_context.clone();
        let intercept = self.intercept.take();
        let fallback = self.client.clone();
        let scheduled = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            flashbrowse_bidi::runtime::spawn(async move {
                if let Some(intercept) = intercept {
                    intercept.clear_intercept().await;
                }
                if let Err(error) = browsing_context::activate(&client, &previous_context).await {
                    tracing::warn!(target: "flashbrowse_core::session", %error, "could not restore the active Firefox tab after cancelled switch");
                }
            })
        }));
        if !matches!(scheduled, Ok(Ok(_))) {
            fallback.shutdown();
        }
    }
}

async fn create_user_context_cleanup(
    client: Arc<BidiClient>,
) -> Result<BidiContextCleanup, CoreError> {
    let (tx, rx) = tokio::sync::oneshot::channel();
    let cleanup_client = client.clone();
    flashbrowse_bidi::runtime::spawn(async move {
        let cleanup = browser::create_user_context(&client)
            .await
            .map(|user_context| BidiContextCleanup::new(cleanup_client, user_context));
        // If the caller was cancelled, dropping this result drops the cleanup
        // guard, which schedules removal after the remote create completes.
        let _ = tx.send(cleanup);
    })?;
    rx.await
        .map_err(|_| {
            CoreError::NavigationFailed("Firefox user context creation was cancelled".into())
        })?
        .map_err(CoreError::from)
}
