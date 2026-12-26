//! Dispatch layer routing [`EngineSession`] API calls to Chrome CDP or Firefox BiDi.

use super::*;
use crate::actions::{MouseCommand, ScrollDirection};
use crate::session::capture::EffectiveViewport;
use flashbrowse_cdp::protocol::accessibility::AXNode;
use flashbrowse_cdp::protocol::target::TargetInfo;

use crate::session::targeting::{
    choose_locator, first_verified, node_for_action, resolve_role_name, resolve_selector_matches,
    section_node, LocatorInfo, ResolvedTarget, Target,
};
use crate::tree::search::{search_tree, SearchOptions, SearchResults};

impl BidiSession {
    pub(super) fn invalidate_tree(&mut self) {
        self.action_map.clear();
        self.action_labels.clear();
        self.last_nodes.clear();
        self.last_tree.clear();
        self.depth_omitted = (0, 0);
    }
}

impl CdpSession {
    #[cfg(test)]
    pub(super) fn target_context_id(&self) -> Option<&str> {
        self.target_context_id.as_deref()
    }
}

impl EngineSession {
    pub async fn launch(config: EngineSessionConfig) -> Result<Self, CoreError> {
        config.validate_engine()?;
        match config.engine {
            BrowserEngine::Chrome => Ok(Self {
                backend: SessionBackend::Cdp(Box::new(CdpSession::launch(config.base).await?)),
                snapshot_options: SnapshotOptions::default(),
                snapshot_meta: SnapshotMeta::default(),
                target_identity: None,
                section_identity: None,
            }),
            // Firefox and Ladybird share the WebDriver BiDi session; the
            // engine decides how the session is created and what is gated.
            BrowserEngine::Firefox | BrowserEngine::Ladybird => Ok(Self {
                backend: SessionBackend::Bidi(Box::new(BidiSession::launch(config).await?)),
                snapshot_options: SnapshotOptions::default(),
                snapshot_meta: SnapshotMeta::default(),
                target_identity: None,
                section_identity: None,
            }),
        }
    }

    pub async fn attach(
        ws_url: String,
        target_id: Option<String>,
        config: &EngineSessionConfig,
    ) -> Result<Self, CoreError> {
        Self::attach_with_target_url(ws_url, target_id, None, config).await
    }

    /// Attach to a stored Firefox target, using its URL only if Firefox has
    /// re-minted the browsing-context id since the previous BiDi session.
    pub async fn attach_with_target_url(
        ws_url: String,
        target_id: Option<String>,
        expected_url: Option<String>,
        config: &EngineSessionConfig,
    ) -> Result<Self, CoreError> {
        config.validate_engine()?;
        match config.engine {
            BrowserEngine::Chrome => Ok(Self {
                backend: SessionBackend::Cdp(Box::new(
                    CdpSession::attach(ws_url, target_id, &config.base).await?,
                )),
                snapshot_options: SnapshotOptions::default(),
                snapshot_meta: SnapshotMeta::default(),
                target_identity: None,
                section_identity: None,
            }),
            BrowserEngine::Firefox | BrowserEngine::Ladybird => Ok(Self {
                backend: SessionBackend::Bidi(Box::new(
                    BidiSession::attach_with_target_url(ws_url, target_id, expected_url, config)
                        .await?,
                )),
                snapshot_options: SnapshotOptions::default(),
                snapshot_meta: SnapshotMeta::default(),
                target_identity: None,
                section_identity: None,
            }),
        }
    }

    #[allow(dead_code)] // constructor kept alongside the one this session uses
    pub(crate) async fn new_in_context(
        client: Arc<CdpClient>,
        browser_ws_url: String,
        browser_context_id: String,
        config: &SessionConfig,
    ) -> Result<Self, CoreError> {
        Ok(Self {
            backend: SessionBackend::Cdp(Box::new(
                CdpSession::new_in_context(client, browser_ws_url, browser_context_id, config)
                    .await?,
            )),
            snapshot_options: SnapshotOptions::default(),
            snapshot_meta: SnapshotMeta::default(),
            target_identity: None,
            section_identity: None,
        })
    }

    pub async fn create_isolated_context(
        &self,
        config: &EngineSessionConfig,
    ) -> Result<Self, CoreError> {
        match &self.backend {
            SessionBackend::Cdp(s) => Ok(Self {
                backend: SessionBackend::Cdp(Box::new(
                    s.create_isolated_context(&config.base).await?,
                )),
                snapshot_options: self.snapshot_options,
                snapshot_meta: SnapshotMeta::default(),
                target_identity: None,
                section_identity: None,
            }),
            SessionBackend::Bidi(s) => Ok(Self {
                backend: SessionBackend::Bidi(Box::new(s.create_isolated_context(config).await?)),
                snapshot_options: self.snapshot_options,
                snapshot_meta: SnapshotMeta::default(),
                target_identity: None,
                section_identity: None,
            }),
        }
    }

    #[doc(hidden)]
    pub async fn wait_for_capture_restoration(&self) -> Result<(), CoreError> {
        match &self.backend {
            SessionBackend::Cdp(s) => s.wait_for_capture_restoration().await,
            SessionBackend::Bidi(s) => s.wait_for_capture_restoration().await,
        }
    }

    pub fn engine(&self) -> BrowserEngine {
        match &self.backend {
            SessionBackend::Cdp(_) => BrowserEngine::Chrome,
            // Firefox and Ladybird share the BiDi backend, so the engine is
            // the one the session was built for, not the backend's default.
            SessionBackend::Bidi(s) => s.engine,
        }
    }

    pub fn is_connected(&self) -> bool {
        match &self.backend {
            SessionBackend::Cdp(s) => s.client().is_connected(),
            SessionBackend::Bidi(s) => s.client.is_connected(),
        }
    }

    /// Raw CDP client handle when backed by Chrome (returns `None` for Firefox BiDi).
    pub fn client(&self) -> Option<Arc<CdpClient>> {
        match &self.backend {
            SessionBackend::Cdp(s) => Some(s.client()),
            SessionBackend::Bidi(_) => None,
        }
    }

    pub fn action_map(&self) -> &ActionMap {
        match &self.backend {
            SessionBackend::Cdp(s) => s.action_map(),
            SessionBackend::Bidi(s) => &s.action_map,
        }
    }

    #[doc(hidden)]
    pub fn invalidate_tree(&mut self) {
        match &mut self.backend {
            SessionBackend::Cdp(s) => s.invalidate_tree(),
            SessionBackend::Bidi(s) => s.invalidate_tree(),
        }
    }

    pub fn last_tree(&self) -> &str {
        match &self.backend {
            SessionBackend::Cdp(s) => s.last_tree(),
            SessionBackend::Bidi(s) => &s.last_tree,
        }
    }

    /// Snapshot options applied to the next tree-returning operation.
    ///
    /// Both options are off by default: the tree and the latency of a
    /// default call stay exactly what they were. The options stay in force
    /// until they are changed, so a caller sets them once per call.
    pub fn set_snapshot_options(&mut self, options: SnapshotOptions) {
        self.snapshot_options = options;
    }

    /// The snapshot options currently in force.
    #[allow(dead_code)] // getter for the options this session carries
    pub(crate) fn snapshot_options(&self) -> SnapshotOptions {
        self.snapshot_options
    }

    /// The compressed nodes of the current tree.
    pub fn last_nodes(&self) -> &[SemanticNode] {
        match &self.backend {
            SessionBackend::Cdp(s) => &s.last_nodes,
            SessionBackend::Bidi(s) => &s.last_nodes,
        }
    }

    /// Whether a one-based structural section handle exists in this tree.
    pub fn section_exists(&self, section: u32) -> bool {
        section_node(self.last_nodes(), section).is_some()
    }

    /// Resolve a target to exactly one element of the current tree.
    ///
    /// A selector and a role and a name are resolved against a fresh tree,
    /// so an answer can never come from a tree the page has moved on from.
    /// A failed resolution invalidates the tree: the ids of a tree that no
    /// longer describes the page must stop working at once.
    pub async fn resolve_target(&mut self, target: &Target) -> Result<ResolvedTarget, CoreError> {
        match target {
            Target::ActionId(action_id) => {
                if !self.action_map().contains_key(action_id) {
                    return Err(CoreError::ActionNotFound(*action_id));
                }
                let node = node_for_action(self.last_nodes(), *action_id);
                Ok(ResolvedTarget {
                    action_id: *action_id,
                    role: node.map(|node| node.role.clone()).unwrap_or_default(),
                    name: node.map(|node| node.name.clone()).unwrap_or_default(),
                    frame: None,
                })
            }
            Target::Selector(selector) => {
                self.validate_selector(selector).await?;
                self.prepare_selector(selector).await?;
                let rebuilt = self.rebuild_tree().await;
                self.clear_prepared_selector().await;
                rebuilt?;
                let matches = self.selector_matches(selector).await?;
                let resolved = resolve_selector_matches(
                    &matches,
                    self.action_map(),
                    self.last_nodes(),
                    self.action_sessions(),
                    self.main_session_id(),
                    selector,
                );
                match resolved {
                    Ok(resolved) => Ok(resolved),
                    Err(error) => {
                        self.invalidate_tree();
                        Err(error)
                    }
                }
            }
            Target::RoleName { role, name, exact } => {
                self.rebuild_tree().await?;
                let resolved = resolve_role_name(
                    self.last_nodes(),
                    role,
                    name,
                    *exact,
                    self.action_sessions(),
                    self.main_session_id(),
                );
                match resolved {
                    Ok(resolved) => Ok(resolved),
                    Err(error) => {
                        self.invalidate_tree();
                        Err(error)
                    }
                }
            }
        }
    }

    /// A locator for an element, verified against the page.
    ///
    /// A locator is only handed out as unique when the page confirmed that
    /// it matches exactly the element it was made for.
    pub async fn locator_for(&mut self, action_id: u32) -> Result<LocatorInfo, CoreError> {
        if !self.action_map().contains_key(&action_id) {
            return Err(CoreError::ActionNotFound(action_id));
        }
        let candidates = match &self.backend {
            SessionBackend::Cdp(s) => s.locator_candidates(action_id).await?,
            SessionBackend::Bidi(s) => s.locator_candidates(action_id).await?,
        };
        let structural_at = candidates.len().saturating_sub(1);
        let (simple, structural) = candidates.split_at(structural_at);
        if let Some(candidate) = first_verified(simple) {
            return Ok(LocatorInfo {
                locator: candidate.locator.clone(),
                unique: true,
                match_count: 1,
            });
        }
        if let Some(node) = node_for_action(self.last_nodes(), action_id) {
            let pair = format!("role={}[name={:?}]", node.role, node.name);
            if let Ok(resolved) = resolve_role_name(
                self.last_nodes(),
                &node.role,
                &node.name,
                true,
                self.action_sessions(),
                self.main_session_id(),
            ) {
                if resolved.action_id == action_id {
                    return Ok(LocatorInfo {
                        locator: pair,
                        unique: true,
                        match_count: 1,
                    });
                }
            }
        }
        if let Some(candidate) = first_verified(structural) {
            return Ok(LocatorInfo {
                locator: candidate.locator.clone(),
                unique: true,
                match_count: 1,
            });
        }
        Ok(choose_locator(&candidates).unwrap_or(LocatorInfo {
            locator: String::new(),
            unique: false,
            match_count: 0,
        }))
    }

    /// A locator for an element that has to identify exactly one element.
    ///
    /// A locator that the page did not confirm is an error, not a locator
    /// the caller has to check.
    pub async fn locator_for_unique(&mut self, action_id: u32) -> Result<LocatorInfo, CoreError> {
        let locator = self.locator_for(action_id).await?;
        if !locator.unique {
            return Err(CoreError::LocatorNotUnique {
                locator: locator.locator,
                count: locator.match_count,
            });
        }
        Ok(locator)
    }

    /// Search the current tree for text or a pattern.
    pub fn find_in_tree(&self, options: &SearchOptions) -> Result<SearchResults, CoreError> {
        search_tree(self.last_nodes(), options).map_err(|error| CoreError::InvalidPattern {
            pattern: error.pattern,
            reason: error.reason,
        })
    }

    /// The frame session of every actionable node, when the engine has one.
    fn action_sessions(&self) -> Option<&HashMap<u32, FrameSession>> {
        match &self.backend {
            SessionBackend::Cdp(s) => Some(&s.action_sessions),
            SessionBackend::Bidi(_) => None,
        }
    }

    /// The session id of the main frame.
    fn main_session_id(&self) -> &str {
        match &self.backend {
            SessionBackend::Cdp(s) => &s.session_id,
            SessionBackend::Bidi(s) => &s.context_id,
        }
    }

    /// Ask the page whether a selector is valid.
    async fn validate_selector(&self, selector: &str) -> Result<(), CoreError> {
        match &self.backend {
            SessionBackend::Cdp(s) => s.validate_selector(selector).await,
            SessionBackend::Bidi(s) => s.validate_selector(selector).await,
        }
    }

    /// Tell the engine that the next tree walk reports the matches of a
    /// selector.
    async fn prepare_selector(&mut self, selector: &str) -> Result<(), CoreError> {
        match &mut self.backend {
            SessionBackend::Cdp(_) => Ok(()),
            SessionBackend::Bidi(s) => {
                s.driver
                    .set_pending_selector(Some(selector.to_string()))
                    .await;
                Ok(())
            }
        }
    }

    /// Forget the prepared selector.
    async fn clear_prepared_selector(&mut self) {
        if let SessionBackend::Bidi(s) = &mut self.backend {
            s.driver.set_pending_selector(None).await;
        }
    }

    /// The elements of the page that match a selector.
    async fn selector_matches(
        &self,
        selector: &str,
    ) -> Result<crate::driver::SelectorMatches, CoreError> {
        match &self.backend {
            SessionBackend::Cdp(s) => s.selector_matches(selector).await,
            SessionBackend::Bidi(s) => s.selector_matches(selector).await,
        }
    }

    /// What the last tree-returning operation measured and left out.
    pub fn snapshot_meta(&self) -> SnapshotMeta {
        self.snapshot_meta
    }

    fn default_snapshot_meta(&self) -> SnapshotMeta {
        match &self.backend {
            SessionBackend::Cdp(_) => SnapshotMeta::default(),
            SessionBackend::Bidi(s) => {
                let (omitted_nodes, omitted_text_nodes) = s.depth_omitted;
                SnapshotMeta {
                    truncated: omitted_nodes > 0 || omitted_text_nodes > 0,
                    omitted_nodes,
                    omitted_text_nodes,
                    ..SnapshotMeta::default()
                }
            }
        }
    }

    /// Render a tree that the caller compressed itself, with the snapshot
    /// options. Used by the CLI dump path, which compresses its own nodes.
    pub async fn render_nodes_with_options(
        &self,
        nodes: &[SemanticNode],
        map: &ActionMap,
        options: &SnapshotOptions,
        nested: bool,
    ) -> (String, SnapshotMeta) {
        match &self.backend {
            SessionBackend::Cdp(s) => s.render_snapshot(nodes, map, options, nested).await,
            SessionBackend::Bidi(s) => s.render_snapshot(nodes, map, options, nested).await,
        }
    }

    /// Apply the snapshot options to a rendered tree.
    ///
    /// With the default options the tree is returned unchanged, byte for
    /// byte, so a caller that asks for nothing extra pays nothing and sees
    /// nothing different.
    /// Record what the `target` scope names right now, before the page moves.
    ///
    /// Call this immediately before an operation that changes the page. The
    /// ids in a tree are positional, so the same number can name a different
    /// element afterwards; capturing the identity first is what lets
    /// [`Self::finish_tree_after_action`] tell a real target from a recycled
    /// one instead of quietly rendering the wrong region.
    pub(crate) fn capture_target_identity(&mut self) {
        self.target_identity = match self.snapshot_options.target {
            Some(action_id) => {
                node_for_action(self.last_nodes(), action_id).map(|node| TargetIdentity {
                    action_id,
                    role: node.role.clone(),
                    name: node.name.clone(),
                })
            }
            None => None,
        };
        self.section_identity = match self.snapshot_options.section {
            Some(handle) => section_node(self.last_nodes(), handle).map(|node| SectionIdentity {
                handle,
                role: node.role.clone(),
                name: node.name.clone(),
            }),
            None => None,
        };
    }

    /// Apply the snapshot options to a tree that came back from an operation
    /// which changed the page.
    ///
    /// A `target` that is gone after the action is not a caller error: the
    /// action removed it, which is exactly what the caller asked for. It is
    /// reported as a note, because failing here would tell an agent its click
    /// did not happen when it did, and the agent would retry a completed
    /// purchase. A target that still resolves but now names a *different*
    /// element is reported too: that is the recycled-id case.
    async fn finish_tree_after_action(&mut self, tree: String) -> Result<String, CoreError> {
        let identity = self.target_identity.take();
        let options = self.snapshot_options;
        if options.is_default() {
            self.snapshot_meta = self.default_snapshot_meta();
            return Ok(tree);
        }
        let (text, meta) = match &self.backend {
            SessionBackend::Cdp(s) => {
                s.render_snapshot(&s.last_nodes, &s.action_map, &options, true)
                    .await
            }
            SessionBackend::Bidi(s) => {
                s.render_snapshot(&s.last_nodes, &s.action_map, &options, true)
                    .await
            }
        };
        self.snapshot_meta = meta;
        let section_identity = self.section_identity.take();
        if let Some(handle) = options.section {
            // A handle names the same region only for as long as the tree
            // keeps its shape. A page that gained or lost a landmark renames
            // it, and a section the action removed is gone. Either way the
            // caller asked for a region of the page the action produced, so
            // the honest answer is the whole page and the fact stated, not a
            // success with no tree in it.
            let now = section_node(self.last_nodes(), handle);
            let recycled = match (&section_identity, now) {
                (Some(before), Some(node)) => node.role != before.role || node.name != before.name,
                _ => false,
            };
            if meta.target_missing || recycled {
                let unscoped = SnapshotOptions {
                    target: None,
                    section: None,
                    ..options
                };
                let (full, full_meta) = match &self.backend {
                    SessionBackend::Cdp(s) => {
                        s.render_snapshot(&s.last_nodes, &s.action_map, &unscoped, true)
                            .await
                    }
                    SessionBackend::Bidi(s) => {
                        s.render_snapshot(&s.last_nodes, &s.action_map, &unscoped, true)
                            .await
                    }
                };
                self.snapshot_meta = full_meta;
                let note = match (meta.target_missing, &section_identity) {
                    (true, _) => format!(
                        "\n\n[flashbrowse: the action changed the page and section s{handle} is \
                         no longer in the tree, so nothing is scoped. The action itself ran to \
                         completion. The tree above is the whole page.]"
                    ),
                    (false, Some(before)) => format!(
                        "\n\n[flashbrowse: section s{handle} named {} \"{}\" before this action and \
                         names something else now. Handles are positional, so nothing is scoped. \
                         The action itself ran to completion. The tree above is the whole page.]",
                        before.role, before.name
                    ),
                    (false, None) => format!(
                        "\n\n[flashbrowse: section s{handle} was not in the tree before this \
                         action, so nothing is scoped. The action itself ran to completion. The \
                         tree above is the whole page.]"
                    ),
                };
                let text = format!("{full}{note}");
                match &mut self.backend {
                    SessionBackend::Cdp(s) => s.last_tree = text.clone(),
                    SessionBackend::Bidi(s) => s.last_tree = text.clone(),
                }
                return Ok(text);
            }
            match &mut self.backend {
                SessionBackend::Cdp(s) => s.last_tree = text.clone(),
                SessionBackend::Bidi(s) => s.last_tree = text.clone(),
            }
            return Ok(text);
        }
        let Some(target) = options.target else {
            match &mut self.backend {
                SessionBackend::Cdp(s) => s.last_tree = text.clone(),
                SessionBackend::Bidi(s) => s.last_tree = text.clone(),
            }
            return Ok(text);
        };
        if meta.target_missing {
            // Render the whole page instead of the "nothing rendered" line: the
            // caller asked to see a region after an action, and the honest
            // answer is the page the action produced, said plainly.
            let unscoped = SnapshotOptions {
                target: None,
                ..options
            };
            let (full, full_meta) = match &self.backend {
                SessionBackend::Cdp(s) => {
                    s.render_snapshot(&s.last_nodes, &s.action_map, &unscoped, true)
                        .await
                }
                SessionBackend::Bidi(s) => {
                    s.render_snapshot(&s.last_nodes, &s.action_map, &unscoped, true)
                        .await
                }
            };
            self.snapshot_meta = full_meta;
            let note = format!(
                "\n\n[flashbrowse: the action changed the page and action id {target} is no longer \
                 in the tree, so nothing is scoped. The action itself ran to completion. The tree \
                 above is the whole page.]"
            );
            let text = format!("{full}{note}");
            match &mut self.backend {
                SessionBackend::Cdp(s) => s.last_tree = text.clone(),
                SessionBackend::Bidi(s) => s.last_tree = text.clone(),
            }
            return Ok(text);
        }
        // The id resolved. Did it resolve to the element the caller asked for?
        if let Some(identity) = identity {
            let now = node_for_action(self.last_nodes(), target);
            let reassigned =
                now.is_some_and(|node| node.role != identity.role || node.name != identity.name);
            if reassigned {
                let now_role = now.map(|node| node.role.clone()).unwrap_or_default();
                let now_name = now.map(|node| node.name.clone()).unwrap_or_default();
                let note = format!(
                    "\n\n[flashbrowse: action id {target} named {} \"{}\" before this action and \
                     names {now_role} \"{now_name}\" after it. Ids are positional, so this is the \
                     element that took that position, not necessarily the one you meant. Re-read \
                     the tree before acting on it again.]",
                    identity.role, identity.name
                );
                let text = format!("{text}{note}");
                match &mut self.backend {
                    SessionBackend::Cdp(s) => s.last_tree = text.clone(),
                    SessionBackend::Bidi(s) => s.last_tree = text.clone(),
                }
                return Ok(text);
            }
        }
        match &mut self.backend {
            SessionBackend::Cdp(s) => s.last_tree = text.clone(),
            SessionBackend::Bidi(s) => s.last_tree = text.clone(),
        }
        Ok(text)
    }

    async fn finish_tree(&mut self, tree: String) -> Result<String, CoreError> {
        let options = self.snapshot_options;
        if options.is_default() {
            self.snapshot_meta = self.default_snapshot_meta();
            return Ok(tree);
        }
        let (text, meta) = match &self.backend {
            SessionBackend::Cdp(s) => {
                s.render_snapshot(&s.last_nodes, &s.action_map, &options, true)
                    .await
            }
            SessionBackend::Bidi(s) => {
                s.render_snapshot(&s.last_nodes, &s.action_map, &options, true)
                    .await
            }
        };
        self.snapshot_meta = meta;
        // A `target` the tree does not have is an explicit failure, never a
        // tree that says it rendered nothing: a caller that asked for one
        // region must not be handed a plausible-looking payload and exit 0.
        if meta.target_missing {
            if let Some(target) = options.target {
                return Err(CoreError::ActionNotFound(target));
            }
            if let Some(section) = options.section {
                return Err(CoreError::TargetNotFound {
                    query: format!("s{section}"),
                });
            }
        }
        match &mut self.backend {
            SessionBackend::Cdp(s) => s.last_tree = text.clone(),
            SessionBackend::Bidi(s) => s.last_tree = text.clone(),
        }
        Ok(text)
    }

    pub fn last_settle(&self) -> Option<&crate::observability::SettleBreakdown> {
        match &self.backend {
            SessionBackend::Cdp(s) => s.last_settle(),
            SessionBackend::Bidi(s) => s.last_settle.as_ref(),
        }
    }

    pub fn page_title(&self) -> &str {
        match &self.backend {
            SessionBackend::Cdp(s) => s.page_title(),
            SessionBackend::Bidi(s) => &s.title,
        }
    }

    pub fn page_url(&self) -> &str {
        match &self.backend {
            SessionBackend::Cdp(s) => s.page_url(),
            SessionBackend::Bidi(s) => &s.url,
        }
    }

    pub fn current_url(&self) -> &str {
        match &self.backend {
            SessionBackend::Cdp(s) => s.current_url(),
            SessionBackend::Bidi(s) => &s.url,
        }
    }

    pub fn session_id(&self) -> &str {
        match &self.backend {
            SessionBackend::Cdp(s) => s.session_id(),
            SessionBackend::Bidi(s) => &s.bidi_session_id,
        }
    }

    pub fn target_id(&self) -> &str {
        match &self.backend {
            SessionBackend::Cdp(s) => s.target_id(),
            SessionBackend::Bidi(s) => &s.context_id,
        }
    }

    pub fn browser_ws_url(&self) -> &str {
        match &self.backend {
            SessionBackend::Cdp(s) => s.browser_ws_url(),
            SessionBackend::Bidi(s) => &s.ws_url,
        }
    }

    pub fn pid(&self) -> Option<u32> {
        match &self.backend {
            SessionBackend::Cdp(s) => s.pid(),
            SessionBackend::Bidi(s) => s.pid(),
        }
    }

    pub fn user_data_dir(&self) -> Option<&PathBuf> {
        match &self.backend {
            SessionBackend::Cdp(s) => s.user_data_dir(),
            SessionBackend::Bidi(s) => s.user_data_dir(),
        }
    }

    pub fn browser_context_id(&self) -> Option<&str> {
        match &self.backend {
            SessionBackend::Cdp(s) => s.browser_context_id(),
            SessionBackend::Bidi(s) => s.owned_user_context.as_deref(),
        }
    }

    pub fn set_dialog_override(&self, accept: bool, prompt_text: Option<String>) {
        let state = match &self.backend {
            SessionBackend::Cdp(s) => &s.dialog_state,
            SessionBackend::Bidi(s) => &s.dialog_state,
        };
        if let Ok(mut state) = state.lock() {
            state.override_decision = Some((accept, prompt_text));
            state.last_dialog = None;
        }
    }

    pub fn clear_dialog_override(&self) {
        let state = match &self.backend {
            SessionBackend::Cdp(s) => &s.dialog_state,
            SessionBackend::Bidi(s) => &s.dialog_state,
        };
        if let Ok(mut state) = state.lock() {
            state.override_decision = None;
        }
    }

    pub fn take_dialog_info(&self) -> Option<DialogInfo> {
        let state = match &self.backend {
            SessionBackend::Cdp(s) => &s.dialog_state,
            SessionBackend::Bidi(s) => &s.dialog_state,
        };
        state
            .lock()
            .ok()
            .and_then(|mut state| state.last_dialog.take())
    }

    pub async fn open(&mut self, url: &str) -> Result<String, CoreError> {
        let tree = match &mut self.backend {
            SessionBackend::Cdp(s) => s.open(url).await,
            SessionBackend::Bidi(s) => s.open(url).await,
        }?;
        self.finish_tree(tree).await
    }

    /// Open a URL, answering an HTTP auth challenge with these credentials.
    pub async fn open_with_http_auth(
        &mut self,
        url: &str,
        username: &str,
        password: &str,
    ) -> Result<String, CoreError> {
        let tree = match &mut self.backend {
            SessionBackend::Cdp(s) => s.open_with_http_auth(url, username, password).await,
            SessionBackend::Bidi(s) => s.open_with_http_auth(url, username, password).await,
        }?;
        self.finish_tree(tree).await
    }

    pub async fn open_with_raw_snapshot(
        &mut self,
        url: &str,
    ) -> Result<(String, Vec<AXNode>), CoreError> {
        let (tree, raw) = match &mut self.backend {
            SessionBackend::Cdp(s) => s.open_with_raw_snapshot(url).await,
            SessionBackend::Bidi(s) => s.open_with_raw_snapshot(url).await,
        }?;
        Ok((self.finish_tree(tree).await?, raw))
    }

    pub async fn back(&mut self) -> Result<String, CoreError> {
        self.capture_target_identity();
        let tree = match &mut self.backend {
            SessionBackend::Cdp(s) => s.back().await,
            SessionBackend::Bidi(s) => s.back().await,
        }?;
        self.finish_tree_after_action(tree).await
    }

    pub async fn forward(&mut self) -> Result<String, CoreError> {
        self.capture_target_identity();
        let tree = match &mut self.backend {
            SessionBackend::Cdp(s) => s.forward().await,
            SessionBackend::Bidi(s) => s.forward().await,
        }?;
        self.finish_tree_after_action(tree).await
    }

    pub async fn reload(&mut self, ignore_cache: bool) -> Result<String, CoreError> {
        self.capture_target_identity();
        let tree = match &mut self.backend {
            SessionBackend::Cdp(s) => s.reload(ignore_cache).await,
            SessionBackend::Bidi(s) => s.reload(ignore_cache).await,
        }?;
        self.finish_tree_after_action(tree).await
    }

    pub async fn wait_for(
        &mut self,
        condition: WaitCondition,
        timeout_ms: u64,
    ) -> Result<String, CoreError> {
        self.capture_target_identity();
        let tree = match &mut self.backend {
            SessionBackend::Cdp(s) => s.wait_for(condition, timeout_ms).await,
            SessionBackend::Bidi(s) => s.wait_for(condition, timeout_ms).await,
        }?;
        self.finish_tree_after_action(tree).await
    }

    pub async fn raw_ax_nodes(&self) -> Result<Vec<AXNode>, CoreError> {
        match &self.backend {
            SessionBackend::Cdp(s) => s.raw_ax_nodes().await,
            SessionBackend::Bidi(s) => s.raw_ax_nodes().await,
        }
    }

    pub async fn evaluate(&self, expression: &str) -> Result<Value, CoreError> {
        limits::check_request_size("evaluate expression", expression.len())?;
        match &self.backend {
            SessionBackend::Cdp(s) => s.evaluate(expression).await,
            SessionBackend::Bidi(s) => s.evaluate(expression).await,
        }
    }

    /// Evaluate an expression in the page and resolve a promise it returns.
    ///
    /// The engine-neutral primitive resolves the promise before the value is
    /// read, so a caller that evaluates an async expression gets the
    /// resolved value instead of a pending promise object. A rejected
    /// promise is an error, never an empty result.
    pub async fn evaluate_awaiting_promise(&self, expression: &str) -> Result<Value, CoreError> {
        limits::check_request_size("evaluate expression", expression.len())?;
        match &self.backend {
            SessionBackend::Cdp(s) => s.driver.evaluate_awaiting_promise(expression).await,
            SessionBackend::Bidi(s) => s.driver.evaluate_awaiting_promise(expression).await,
        }
    }

    pub async fn evaluate_scroll_y(&self) -> f64 {
        match &self.backend {
            SessionBackend::Cdp(s) => s.evaluate_scroll_y().await,
            SessionBackend::Bidi(s) => s.evaluate_scroll_y().await,
        }
    }

    pub async fn rebuild_tree(&mut self) -> Result<String, CoreError> {
        let tree = match &mut self.backend {
            SessionBackend::Cdp(s) => s.rebuild_tree().await,
            SessionBackend::Bidi(s) => s.rebuild_tree().await,
        }?;
        self.finish_tree(tree).await
    }

    /// The identity of the document the session is on, as a session file can
    /// store it.
    ///
    /// A later process compares the document it attaches to against this
    /// hint: the same identity is a document that already had its settle
    /// window, a different one (a popup, a new tab, a reload) waits in full.
    pub async fn document_identity_hint(&self) -> super::DocumentIdentityHint {
        let identity = match &self.backend {
            SessionBackend::Cdp(s) => {
                navigation_identity::DocumentIdentity::read(s.driver.as_ref()).await
            }
            SessionBackend::Bidi(s) => navigation_identity::DocumentIdentity::read(&s.driver).await,
        };
        super::DocumentIdentityHint {
            time_origin: identity.time_origin,
            url: identity.url,
        }
    }

    /// The page targets this session has seen, from target events.
    ///
    /// The pre-action tab snapshot for popup detection: a clone of the
    /// tracker instead of a `Target.getTargets` round trip. An empty set
    /// means the session has seen no events for the tabs it inherited, and
    /// the caller seeds the tracker from one listing.
    pub fn known_page_targets(&self) -> std::collections::HashSet<String> {
        match &self.backend {
            SessionBackend::Cdp(s) => s.known_page_targets(),
            SessionBackend::Bidi(_) => std::collections::HashSet::new(),
        }
    }

    /// Merge a tab listing into the page target tracker.
    pub fn seed_page_targets(&mut self, tabs: Vec<TargetInfo>) {
        if let SessionBackend::Cdp(s) = &mut self.backend {
            s.seed_page_targets(tabs);
        }
    }

    /// The newest page target of `opener_id` the pre-action snapshot did
    /// not have, from the target event tracker (never consuming it).
    pub fn newest_known_popup_for(
        &self,
        opener_id: &str,
        existing: &std::collections::HashSet<String>,
    ) -> Option<TargetInfo> {
        match &self.backend {
            SessionBackend::Cdp(s) => s.newest_known_popup_for(opener_id, existing),
            SessionBackend::Bidi(_) => None,
        }
    }

    /// The action ID space of the session, as it has to survive a process
    /// boundary.
    ///
    /// The CLI detaches the browser after open and re-attaches it in a later
    /// process for act. The action IDs the first process printed have to
    /// resolve in the second one, so the space and the document identity
    /// have to be remembered.
    pub fn action_space_snapshot(&self) -> ActionSpaceSnapshot {
        match &self.backend {
            SessionBackend::Cdp(s) => s.action_space_snapshot(),
            SessionBackend::Bidi(s) => s.action_space_snapshot(),
        }
    }

    /// Restore the action ID space of a session that was detached earlier.
    ///
    /// The tree has to be rebuilt afterwards, so the printed IDs match the
    /// block the earlier process used, and that rebuild compares its IDs
    /// against the list the snapshot carries: a page that changed under the
    /// numbers is refused instead of acted on.
    pub fn restore_action_space(&mut self, snapshot: ActionSpaceSnapshot) {
        match &mut self.backend {
            SessionBackend::Cdp(s) => s.restore_action_space(snapshot),
            SessionBackend::Bidi(s) => s.restore_action_space(snapshot),
        }
    }

    /// Disarm the stale-id check the next rebuild would run.
    ///
    /// An action that names no element (a key press, a scroll at the viewport
    /// centre) cannot land on the wrong one, so a page that moved under the
    /// numbers is not a reason to refuse it. Every action that does name an
    /// id keeps the check.
    pub fn skip_action_id_check(&mut self) {
        match &mut self.backend {
            SessionBackend::Cdp(s) => s.skip_action_id_check(),
            SessionBackend::Bidi(s) => s.skip_action_id_check(),
        }
    }

    pub async fn click(&mut self, action_id: u32) -> Result<String, CoreError> {
        self.capture_target_identity();
        let tree = match &mut self.backend {
            SessionBackend::Cdp(s) => s.click(action_id).await,
            SessionBackend::Bidi(s) => s.click(action_id).await,
        }?;
        self.finish_tree_after_action(tree).await
    }

    /// Tap an element by action id.
    pub async fn tap(&mut self, action_id: u32) -> Result<String, CoreError> {
        self.capture_target_identity();
        let tree = match &mut self.backend {
            SessionBackend::Cdp(s) => s.tap(action_id).await,
            SessionBackend::Bidi(s) => s.tap(action_id).await,
        }?;
        self.finish_tree_after_action(tree).await
    }

    pub async fn hover(&mut self, action_id: u32) -> Result<String, CoreError> {
        self.capture_target_identity();
        let tree = match &mut self.backend {
            SessionBackend::Cdp(s) => s.hover(action_id).await,
            SessionBackend::Bidi(s) => s.hover(action_id).await,
        }?;
        self.finish_tree_after_action(tree).await
    }

    pub async fn fill(&mut self, action_id: u32, text: &str) -> Result<String, CoreError> {
        limits::check_request_size("fill text", text.len())?;
        self.capture_target_identity();
        let tree = match &mut self.backend {
            SessionBackend::Cdp(s) => s.fill(action_id, text).await,
            SessionBackend::Bidi(s) => s.fill(action_id, text).await,
        }?;
        self.finish_tree_after_action(tree).await
    }

    pub async fn fill_form(
        &mut self,
        fields: &[(u32, String)],
    ) -> Result<FillFormOutcome, CoreError> {
        for (_, text) in fields {
            limits::check_request_size("fill text", text.len())?;
        }
        self.capture_target_identity();
        let mut outcome = match &mut self.backend {
            SessionBackend::Cdp(s) => s.fill_form(fields).await,
            SessionBackend::Bidi(s) => s.fill_form(fields).await,
        }?;
        outcome.tree = self.finish_tree_after_action(outcome.tree).await?;
        Ok(outcome)
    }

    pub async fn double_click(&mut self, action_id: u32) -> Result<String, CoreError> {
        self.capture_target_identity();
        let tree = match &mut self.backend {
            SessionBackend::Cdp(s) => s.double_click(action_id).await,
            SessionBackend::Bidi(s) => s.double_click(action_id).await,
        }?;
        self.finish_tree_after_action(tree).await
    }

    pub async fn right_click(&mut self, action_id: u32) -> Result<String, CoreError> {
        self.capture_target_identity();
        let tree = match &mut self.backend {
            SessionBackend::Cdp(s) => s.right_click(action_id).await,
            SessionBackend::Bidi(s) => s.right_click(action_id).await,
        }?;
        self.finish_tree_after_action(tree).await
    }

    pub async fn drag_and_drop(
        &mut self,
        source_id: u32,
        target_id: u32,
    ) -> Result<String, CoreError> {
        self.capture_target_identity();
        let tree = match &mut self.backend {
            SessionBackend::Cdp(s) => s.drag_and_drop(source_id, target_id).await,
            SessionBackend::Bidi(s) => s.drag_and_drop(source_id, target_id).await,
        }?;
        self.finish_tree_after_action(tree).await
    }

    /// Run one coordinate mouse command and return the refreshed tree.
    pub async fn mouse(&mut self, command: &MouseCommand) -> Result<String, CoreError> {
        self.capture_target_identity();
        let tree = match &mut self.backend {
            SessionBackend::Cdp(s) => s.mouse(command).await,
            SessionBackend::Bidi(s) => s.mouse(command).await,
        }?;
        self.finish_tree_after_action(tree).await
    }

    pub async fn scroll(
        &mut self,
        direction: ScrollDirection,
        amount: f64,
    ) -> Result<String, CoreError> {
        let tree = match &mut self.backend {
            SessionBackend::Cdp(s) => s.scroll(direction, amount).await,
            SessionBackend::Bidi(s) => s.scroll(direction, amount).await,
        }?;
        self.finish_tree(tree).await
    }

    pub async fn scroll_at(
        &mut self,
        action_id: Option<u32>,
        direction: ScrollDirection,
        amount: f64,
    ) -> Result<String, CoreError> {
        let tree = match &mut self.backend {
            SessionBackend::Cdp(s) => s.scroll_at(action_id, direction, amount).await,
            SessionBackend::Bidi(s) => s.scroll_at(action_id, direction, amount).await,
        }?;
        self.finish_tree(tree).await
    }

    pub async fn select(&mut self, action_id: u32, text: &str) -> Result<String, CoreError> {
        self.capture_target_identity();
        let tree = match &mut self.backend {
            SessionBackend::Cdp(s) => s.select(action_id, text).await,
            SessionBackend::Bidi(s) => s.select(action_id, text).await,
        }?;
        self.finish_tree_after_action(tree).await
    }

    pub async fn press_key(&mut self, key: &str) -> Result<String, CoreError> {
        let tree = match &mut self.backend {
            SessionBackend::Cdp(s) => s.press_key(key).await,
            SessionBackend::Bidi(s) => s.press_key(key).await,
        }?;
        self.finish_tree(tree).await
    }

    pub async fn extract_markdown(&self) -> Result<String, CoreError> {
        Ok(self.extract_markdown_document().await?.markdown)
    }

    /// Extract Markdown together with how much of the page text it carries.
    pub async fn extract_markdown_document(&self) -> Result<MarkdownDocument, CoreError> {
        match &self.backend {
            SessionBackend::Cdp(s) => s.extract_markdown_document().await,
            SessionBackend::Bidi(s) => s.extract_markdown_document().await,
        }
    }

    pub async fn screenshot(&self, opts: ScreenshotOptions) -> Result<String, CoreError> {
        match &self.backend {
            SessionBackend::Cdp(s) => s.screenshot(opts).await,
            SessionBackend::Bidi(s) => s.screenshot(opts).await,
        }
    }

    /// Capture a screenshot with a numbered tag drawn on every action ID that
    /// intersects it. See [`crate::marks`].
    pub async fn screenshot_marked(
        &self,
        opts: ScreenshotOptions,
    ) -> Result<crate::marks::MarkedScreenshot, CoreError> {
        match &self.backend {
            SessionBackend::Cdp(s) => s.screenshot_marked(opts).await,
            SessionBackend::Bidi(s) => s.screenshot_marked(opts).await,
        }
    }

    pub async fn screenshot_viewport(&self) -> Result<String, CoreError> {
        match &self.backend {
            SessionBackend::Cdp(s) => s.screenshot_viewport().await,
            SessionBackend::Bidi(s) => s.screenshot_viewport().await,
        }
    }

    pub async fn font_status(&self) -> Result<Value, CoreError> {
        match &self.backend {
            SessionBackend::Cdp(s) => s.font_status().await,
            SessionBackend::Bidi(s) => s.font_status().await,
        }
    }

    /// The viewport the page actually got.
    ///
    /// A mobile viewport is a request, not a promise: Chrome lays a page
    /// out at a default width when the page carries no viewport meta tag,
    /// so the caller has to be able to read back what the page received.
    pub async fn effective_viewport(&self) -> Result<EffectiveViewport, CoreError> {
        match &self.backend {
            SessionBackend::Cdp(s) => s.effective_viewport().await,
            SessionBackend::Bidi(s) => s.effective_viewport().await,
        }
    }

    pub async fn emulate(&self, opts: EmulationOptions) -> Result<(), CoreError> {
        match &self.backend {
            SessionBackend::Cdp(s) => s.emulate(opts).await,
            SessionBackend::Bidi(s) => s.emulate(opts).await,
        }
    }

    pub async fn reset_emulation(&self) -> Result<(), CoreError> {
        match &self.backend {
            SessionBackend::Cdp(s) => s.reset_emulation().await,
            SessionBackend::Bidi(s) => s.reset_emulation().await,
        }
    }

    pub async fn grant_permissions(
        &self,
        origin: Option<&str>,
        permissions: &[String],
    ) -> Result<(), CoreError> {
        match &self.backend {
            SessionBackend::Cdp(s) => s.grant_permissions(origin, permissions).await,
            SessionBackend::Bidi(s) => s.grant_permissions(origin, permissions).await,
        }
    }

    pub async fn print_to_pdf(&self, opts: PdfOptions) -> Result<Vec<u8>, CoreError> {
        match &self.backend {
            SessionBackend::Cdp(s) => s.print_to_pdf(opts).await,
            SessionBackend::Bidi(s) => s.print_to_pdf(opts).await,
        }
    }

    pub async fn print_to_pdf_with_options(
        &self,
        opts: PdfExportOptions,
    ) -> Result<Vec<u8>, CoreError> {
        match &self.backend {
            SessionBackend::Cdp(s) => s.print_to_pdf_with_options(opts).await,
            SessionBackend::Bidi(s) => s.print_to_pdf_with_options(opts).await,
        }
    }

    pub async fn list_tabs(&self) -> Result<Vec<TargetInfo>, CoreError> {
        match &self.backend {
            SessionBackend::Cdp(s) => s.list_tabs().await,
            SessionBackend::Bidi(s) => s.list_tabs().await,
        }
    }

    pub async fn recover_closed_active_tab(
        &mut self,
        config: &EngineSessionConfig,
    ) -> Result<Vec<TargetInfo>, CoreError> {
        match &mut self.backend {
            SessionBackend::Cdp(s) => s.recover_closed_active_tab(&config.base).await,
            SessionBackend::Bidi(s) => s.recover_closed_active_tab(config).await,
        }
    }

    pub fn take_popup_for(
        &self,
        opener_id: &str,
        existing: &std::collections::HashSet<String>,
    ) -> Option<TargetInfo> {
        match &self.backend {
            SessionBackend::Cdp(s) => s.take_popup_for(opener_id, existing),
            SessionBackend::Bidi(s) => s.take_popup_for(opener_id, existing),
        }
    }

    pub async fn select_tab(
        &mut self,
        target_id: &str,
        config: &EngineSessionConfig,
    ) -> Result<String, CoreError> {
        // A `target` scope names an id in the tree of the tab being left, so
        // the switch removes it. Record what it named first, then report the
        // removal as a note on the new page rather than as an error: the
        // switch did happen.
        self.capture_target_identity();
        let tree = match &mut self.backend {
            SessionBackend::Cdp(s) => s.select_tab(target_id, &config.base).await,
            SessionBackend::Bidi(s) => s.select_tab(target_id, config).await,
        }?;
        self.finish_tree_after_action(tree).await
    }

    pub async fn close_tab(
        &mut self,
        target_id: &str,
        config: &EngineSessionConfig,
    ) -> Result<Option<String>, CoreError> {
        self.capture_target_identity();
        let tree = match &mut self.backend {
            SessionBackend::Cdp(s) => s.close_tab(target_id, &config.base).await,
            SessionBackend::Bidi(s) => s.close_tab(target_id, config).await,
        }?;
        match tree {
            Some(tree) => Ok(Some(self.finish_tree_after_action(tree).await?)),
            None => Ok(None),
        }
    }

    pub fn resource_policy(&self) -> ResourcePolicy {
        match &self.backend {
            SessionBackend::Cdp(s) => s.resource_policy(),
            SessionBackend::Bidi(s) => s.resource_policy,
        }
    }

    pub async fn set_resource_policy(&mut self, policy: ResourcePolicy) -> Result<(), CoreError> {
        match &mut self.backend {
            SessionBackend::Cdp(s) => s.set_resource_policy(policy).await,
            SessionBackend::Bidi(s) => s.set_resource_policy(policy).await,
        }
    }

    pub fn text_only(&self) -> bool {
        self.resource_policy() == ResourcePolicy::TextOnly
    }

    pub fn console_entries(&self, level: Option<&str>) -> Vec<ConsoleEntry> {
        match &self.backend {
            SessionBackend::Cdp(s) => s.console_entries(level),
            SessionBackend::Bidi(s) => s.console_entries(level),
        }
    }

    /// How many console entries the cap dropped.
    ///
    /// The console log keeps the last entries, so a caller that reads a
    /// full log has to be told that earlier entries were left out.
    pub fn console_dropped(&self) -> u64 {
        match &self.backend {
            SessionBackend::Cdp(s) => s.console_dropped(),
            SessionBackend::Bidi(s) => s.console_dropped(),
        }
    }

    pub fn clear_console(&self) {
        match &self.backend {
            SessionBackend::Cdp(s) => s.clear_console(),
            SessionBackend::Bidi(s) => s.clear_console(),
        }
    }

    pub fn network_entries(&self, failed_only: bool) -> Vec<NetworkEntry> {
        match &self.backend {
            SessionBackend::Cdp(s) => s.network_entries(failed_only),
            SessionBackend::Bidi(s) => s.network_entries(failed_only),
        }
    }

    pub async fn network_response_body(&self, request_id: &str) -> Result<String, CoreError> {
        match &self.backend {
            SessionBackend::Cdp(s) => s.network_response_body(request_id).await,
            SessionBackend::Bidi(s) => s.network_response_body(request_id).await,
        }
    }

    pub fn clear_network(&self) {
        match &self.backend {
            SessionBackend::Cdp(s) => s.clear_network(),
            SessionBackend::Bidi(s) => s.clear_network(),
        }
    }

    pub async fn set_extra_headers(
        &mut self,
        headers: HashMap<String, String>,
    ) -> Result<(), CoreError> {
        match &mut self.backend {
            SessionBackend::Cdp(s) => s.set_extra_headers(headers).await,
            SessionBackend::Bidi(s) => s.set_extra_headers(headers).await,
        }
    }

    pub async fn add_route(&self, rule: RouteRule) -> Result<(), CoreError> {
        limits::check_request_size("route body", rule.body.len())?;
        match &self.backend {
            SessionBackend::Cdp(s) => s.add_route(rule).await,
            SessionBackend::Bidi(s) => s.add_route(rule).await,
        }
    }

    pub fn list_routes(&self) -> Vec<RouteRule> {
        match &self.backend {
            SessionBackend::Cdp(s) => s.list_routes(),
            SessionBackend::Bidi(s) => s.list_routes(),
        }
    }

    pub async fn clear_routes(&self) -> Result<(), CoreError> {
        match &self.backend {
            SessionBackend::Cdp(s) => s.clear_routes().await,
            SessionBackend::Bidi(s) => s.clear_routes().await,
        }
    }

    pub async fn export_storage_state(&self) -> Result<Value, CoreError> {
        match &self.backend {
            SessionBackend::Cdp(s) => s.export_storage_state().await,
            SessionBackend::Bidi(s) => s.export_storage_state().await,
        }
    }

    pub async fn import_storage_state(&mut self, state: &Value) -> Result<String, CoreError> {
        let tree = match &mut self.backend {
            SessionBackend::Cdp(s) => s.import_storage_state(state).await,
            SessionBackend::Bidi(s) => s.import_storage_state(state).await,
        }?;
        self.finish_tree(tree).await
    }

    pub async fn upload_files(
        &mut self,
        action_id: u32,
        files: &[PathBuf],
    ) -> Result<String, CoreError> {
        let tree = match &mut self.backend {
            SessionBackend::Cdp(s) => s.upload_files(action_id, files).await,
            SessionBackend::Bidi(s) => s.upload_files(action_id, files).await,
        }?;
        self.finish_tree(tree).await
    }

    /// Whether this engine reports the downloads a page started.
    ///
    /// A gated engine answers with a typed refusal that names the directory
    /// the browser writes to, so a caller is never handed an empty list that
    /// reads as "nothing was downloaded".
    pub fn require_download_tracking(&self) -> Result<(), CoreError> {
        match &self.backend {
            SessionBackend::Cdp(_) => Ok(()),
            SessionBackend::Bidi(s) => s.require_download_tracking(),
        }
    }

    pub fn downloads(&self) -> Vec<DownloadInfo> {
        match &self.backend {
            SessionBackend::Cdp(s) => s.downloads(),
            SessionBackend::Bidi(s) => s.downloads(),
        }
    }

    pub fn download_dir(&self) -> &std::path::Path {
        match &self.backend {
            SessionBackend::Cdp(s) => s.download_dir(),
            SessionBackend::Bidi(s) => s.download_dir(),
        }
    }

    pub fn detached_metadata(&self) -> EngineDetachedSession {
        match &self.backend {
            SessionBackend::Cdp(s) => s.detached_metadata().into(),
            SessionBackend::Bidi(s) => s.detached_metadata(),
        }
    }

    /// Detach from the browser, ending any active WebDriver BiDi session first.
    pub async fn detach_async(self) -> Result<EngineDetachedSession, CoreError> {
        match self.backend {
            SessionBackend::Cdp(s) => Ok(s.detach().into()),
            SessionBackend::Bidi(s) => s.detach_async().await,
        }
    }

    pub async fn shutdown(self) {
        match self.backend {
            SessionBackend::Cdp(s) => s.shutdown().await,
            SessionBackend::Bidi(s) => s.shutdown().await,
        }
    }

    pub async fn close_isolated_context(self) -> Result<(), CoreError> {
        match self.backend {
            SessionBackend::Cdp(s) => s.close_isolated_context().await,
            SessionBackend::Bidi(s) => s.close_isolated_context().await,
        }
    }
}
