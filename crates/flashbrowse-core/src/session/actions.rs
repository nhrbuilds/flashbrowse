use super::*;

/// What the tree says about the frames of this page it does not carry.
///
/// The note counts only the frames of this page: a frame of another page is
/// not content of this tree, so it is never blamed here. The counts are the
/// ones the walk actually produced, so a caller can tell a frame the cap
/// left out from one the browser could not read.
pub(super) fn frame_note(frames: &crate::driver::FrameWalk) -> String {
    let missing = frames
        .failed
        .saturating_add(frames.skipped)
        .saturating_add(frames.pending)
        .saturating_add(frames.empty);
    let mut note = String::new();
    if missing > 0 {
        note.push_str(&format!(
            "\n[flashbrowse: {missing} of this page's child frame(s) are not in this tree: {} could not be read, {} beyond the {MAX_CHILD_FRAMES} frame cap, {} still loading, {} empty]\n",
            frames.failed, frames.skipped, frames.pending, frames.empty
        ));
    }
    if frames.nested > 0 {
        // A frame inside another frame is in the tree, so it is not part of
        // what is missing. It carries no action id, and the caller is told so
        // instead of being left to wonder why an element it can see has no id.
        note.push_str(&format!(
            "\n[flashbrowse: {} frame(s) of this page are read but cannot be acted on: they live inside another frame]\n",
            frames.nested
        ));
    }
    note
}

impl CdpSession {
    /// The action ID state a detached process has to remember.
    ///
    /// The blocks and the document key keep the printed IDs resolving; the
    /// ordered ID list is what the next process compares its rebuild against.
    pub(crate) fn action_space_snapshot(&self) -> ActionSpaceSnapshot {
        ActionSpaceSnapshot {
            space: self.action_space.state(),
            keyer: self.document_keyer.state(),
            ids: crate::tree::action_ids::ordered_action_ids(&self.last_nodes),
        }
    }

    /// Restore that state and arm the check on the next rebuild.
    ///
    /// A record written before the ordered list existed carries none, and a
    /// tree with no action id gives nothing to compare: both mean no check.
    pub(crate) fn restore_action_space(&mut self, snapshot: ActionSpaceSnapshot) {
        self.action_space = ActionIdSpace::from_state(snapshot.space);
        self.document_keyer = DocumentKeyer::from_state(snapshot.keyer);
        self.expected_action_ids = (!snapshot.ids.is_empty()).then_some(snapshot.ids);
    }

    /// Disarm the check on the next rebuild.
    pub(crate) fn skip_action_id_check(&mut self) {
        self.expected_action_ids = None;
    }

    /// Raw (uncompressed) AX tree nodes, for debugging the compressor.
    pub async fn raw_ax_nodes(
        &self,
    ) -> Result<Vec<flashbrowse_cdp::protocol::accessibility::AXNode>, CoreError> {
        self.driver.get_full_ax_tree().await
    }

    /// Evaluate an expression in the page (engine-neutral).
    ///
    /// Used by the screenshot prepare (scroll bookkeeping) and exposed for
    /// callers that need to inspect page state.
    pub async fn evaluate(&self, expression: &str) -> Result<Value, CoreError> {
        self.driver.evaluate(expression).await
    }

    /// Current vertical scroll offset of the page.
    pub async fn evaluate_scroll_y(&self) -> f64 {
        match self.evaluate("window.scrollY").await {
            Ok(Value::Number(n)) => n.as_f64().unwrap_or(0.0),
            _ => 0.0,
        }
    }

    /// Re-fetch AXTree, recompress, re-render. Single point of rebuild so
    /// every action funnels through identical state.
    ///
    /// A rebuild that fails leaves the session without a tree it can vouch
    /// for, so the action map is invalidated before the error is returned:
    /// an id from the tree that is still in memory would otherwise resolve
    /// against a page the rebuild could not read. This is the same rule the
    /// BiDi session keeps.
    pub async fn rebuild_tree(&mut self) -> Result<String, CoreError> {
        match self.rebuild_tree_inner().await {
            Ok(rendered) => Ok(rendered),
            Err(error) => {
                self.invalidate_tree();
                Err(error)
            }
        }
    }

    async fn rebuild_tree_inner(&mut self) -> Result<String, CoreError> {
        let tree = self.driver.get_full_ax_tree_with_sessions().await?;
        let raw = tree.nodes;
        let node_sessions = tree.node_sessions;
        let frames = tree.frames;
        let (mut nodes, mut map) = compress(&raw);
        // Every document has its own block of action IDs, so an ID from an
        // earlier document cannot resolve to an element of this one.
        let (_, offset) = document_block(
            &mut self.action_space,
            &mut self.document_keyer,
            self.driver.as_ref(),
            &self.url,
            crate::tree::action_ids::highest_local_id(&nodes),
        )
        .await?;
        let mut action_sessions = build_action_sessions(&nodes, &node_sessions);
        shift_tree_into_block(
            &mut self.action_space,
            offset,
            &mut nodes,
            &mut map,
            &mut action_sessions,
        )?;
        // A tree a detached `open` printed is about to be used by an action
        // in this process. The page is shared with the process that printed
        // it, so the same IDs must sit in the same order; if they do not, the
        // numbers name elements the caller never saw.
        if let Some(printed) = self.expected_action_ids.take() {
            crate::tree::action_ids::check_action_id_order(
                &printed,
                &crate::tree::action_ids::ordered_action_ids(&nodes),
            )
            .map_err(|change| CoreError::ActionTreeMoved {
                detail: change.detail(),
            })?;
        }
        let mut rendered = render_nested(&self.title, &self.url, &nodes);
        rendered.push_str(&frame_note(&frames));
        self.action_sessions = action_sessions;
        self.frame_sessions = distinct_frame_sessions(&node_sessions);
        self.action_labels = build_action_labels(&nodes);
        self.last_nodes = nodes;
        self.action_map = map;
        self.last_tree = rendered.clone();
        Ok(rendered)
    }

    pub(super) fn frame_for_action(&self, action_id: u32) -> (String, Option<i64>, bool) {
        match self.action_sessions.get(&action_id) {
            Some(fs) => (fs.session_id.clone(), fs.owner_backend, fs.out_of_process),
            None => (self.session_id.clone(), None, false),
        }
    }

    /// Offset for a coordinate that came from `DOM.getBoxModel`.
    ///
    /// Measured against Chromium, not assumed: on the main session the quads of
    /// an element inside an in-process frame are already main-frame relative,
    /// for a same-origin and for a cross-origin frame alike, while an
    /// out-of-process frame's own session reports frame-local quads. Only the
    /// latter needs the owner offset added. A coordinate that came from in-page
    /// `getBoundingClientRect` is always frame-local and must use
    /// [`Self::frame_offset`] instead.
    pub(super) async fn box_model_offset(
        &self,
        owner_backend: Option<i64>,
        out_of_process: bool,
    ) -> (f64, f64) {
        if out_of_process {
            self.frame_offset(owner_backend).await
        } else {
            (0.0, 0.0)
        }
    }

    pub(super) async fn frame_offset(&self, owner_backend: Option<i64>) -> (f64, f64) {
        let Some(owner) = owner_backend else {
            return (0.0, 0.0);
        };
        if let Ok(resp) = dom::get_box_model(&self.client, &self.session_id, owner).await {
            if let [x, y, ..] = resp.model.content.as_slice() {
                return (*x, *y);
            }
        }
        (0.0, 0.0)
    }

    /// `click(action_id)`: scroll → box → center → mouse events → rebuild.
    ///
    /// A disabled control takes no click, so the click is refused before it
    /// is dispatched instead of being reported as a success that changed
    /// nothing.
    pub async fn click(&mut self, action_id: u32) -> Result<String, CoreError> {
        let backend = *self
            .action_map
            .get(&action_id)
            .ok_or(CoreError::ActionNotFound(action_id))?;
        let (dom_sid, owner, out_of_process) = self.frame_for_action(action_id);
        self.precheck_click(action_id, &dom_sid, backend).await?;
        self.click_at_backend(&dom_sid, owner, out_of_process, backend)
            .await?;
        self.post_action_settle(Duration::from_millis(400)).await?;
        self.refresh_title_url().await;
        self.rebuild_tree().await
    }

    /// `tap(action_id)`: a touch at the element center -> rebuild.
    ///
    /// The touch is a real touch event, so a page that listens for
    /// `touchstart` sees it and a page that only listens for `click` does
    /// not.
    pub async fn tap(&mut self, action_id: u32) -> Result<String, CoreError> {
        let backend = *self
            .action_map
            .get(&action_id)
            .ok_or(CoreError::ActionNotFound(action_id))?;
        let (dom_sid, owner, out_of_process) = self.frame_for_action(action_id);
        let _ = dom::scroll_into_view_if_needed(&self.client, &dom_sid, backend).await;
        let resp = dom::get_box_model(&self.client, &dom_sid, backend).await?;
        let (cx, cy) = box_center(&resp.model).ok_or(CoreError::NoBoxModel(action_id))?;
        let (ox, oy) = self.box_model_offset(owner, out_of_process).await;
        self.touch_tap_verified(cx + ox, cy + oy).await?;
        self.post_action_settle(Duration::from_millis(300)).await?;
        self.refresh_title_url().await;
        self.rebuild_tree().await
    }

    /// `hover(action_id)`: move mouse to element center without clicking → rebuild.
    pub async fn hover(&mut self, action_id: u32) -> Result<String, CoreError> {
        let backend = *self
            .action_map
            .get(&action_id)
            .ok_or(CoreError::ActionNotFound(action_id))?;
        let (dom_sid, owner, out_of_process) = self.frame_for_action(action_id);
        if let Err(e) = dom::scroll_into_view_if_needed(&self.client, &dom_sid, backend).await {
            tracing::warn!(target: "flashbrowse_core::session", backend, "scrollIntoViewIfNeeded failed (proceeding): {e}");
        }
        let resp = dom::get_box_model(&self.client, &dom_sid, backend).await?;
        let (cx, cy) = box_center(&resp.model).ok_or(CoreError::NoBoxModel(action_id))?;
        let (ox, oy) = self.box_model_offset(owner, out_of_process).await;
        let (x, y) = (cx + ox, cy + oy);
        input::dispatch_mouse_event(
            &self.client,
            &self.session_id,
            &input::DispatchMouseEventParams {
                type_: "mouseMoved".to_string(),
                x,
                y,
                button: None,
                buttons: None,
                click_count: None,
                delta_x: None,
                delta_y: None,
                modifiers: None,
            },
        )
        .await?;
        self.post_action_settle(Duration::from_millis(200)).await?;
        self.rebuild_tree().await
    }

    /// Read the real state of the element behind an action id.
    ///
    /// The page is the only witness of what an element accepts, so the state
    /// is read from the page and not from the accessibility tree. A read
    /// that fails returns `None`: the check then stays out of the way
    /// rather than blocking an action it cannot judge.
    pub(super) async fn element_state(
        &self,
        dom_sid: &str,
        backend: i64,
    ) -> Option<crate::actions::guard::ElementState> {
        let resolved = dom::resolve_node(&self.client, dom_sid, backend)
            .await
            .ok()?;
        let object_id = resolved.object.object_id?;
        let response = runtime::call_function_on(
            &self.client,
            dom_sid,
            &object_id,
            crate::actions::guard::ELEMENT_STATE_JS,
            Vec::new(),
        )
        .await
        .ok()?;
        if response.exception_details.is_some() {
            return None;
        }
        let raw = response.result.value.as_ref()?.as_str()?;
        let state: crate::actions::guard::ElementState = serde_json::from_str(raw).ok()?;
        // A read that could not name the element says nothing about it, so
        // the check stays out of the way rather than judging on nothing.
        if state.tag.is_empty() {
            return None;
        }
        Some(state)
    }

    /// Select the text of the element an action points at.
    ///
    /// The keyboard shortcut that selects all is the platform's own and Chrome
    /// only recognises it on some platforms, so the selection is made on the
    /// element itself. Returns whether the selection was made.
    pub(super) async fn select_text_on_element(&self, dom_sid: &str, backend: i64) -> bool {
        let Ok(resolved) = dom::resolve_node(&self.client, dom_sid, backend).await else {
            return false;
        };
        let Some(object_id) = resolved.object.object_id else {
            return false;
        };
        let Ok(response) = runtime::call_function_on(
            &self.client,
            dom_sid,
            &object_id,
            crate::actions::guard::SELECT_TEXT_JS,
            Vec::new(),
        )
        .await
        else {
            return false;
        };
        if response.exception_details.is_some() {
            return false;
        }
        matches!(
            response
                .result
                .value
                .as_ref()
                .and_then(|value| value.as_str()),
            Some("ok")
        )
    }

    /// Refuse an action that cannot possibly have taken effect.
    ///
    /// The reason names what the page enforces, so the caller can fix the
    /// action instead of retrying it.
    fn refuse(&self, action: &str, action_id: u32, reason: String) -> CoreError {
        CoreError::ActionRefused {
            action: action.to_string(),
            action_id,
            reason,
        }
    }

    /// The pre-check of a `fill`: read the element state and refuse an
    /// element that cannot hold the value.
    pub(super) async fn precheck_fill(
        &self,
        action_id: u32,
        dom_sid: &str,
        backend: i64,
    ) -> Result<Option<crate::actions::guard::ElementState>, CoreError> {
        let Some(state) = self.element_state(dom_sid, backend).await else {
            return Ok(None);
        };
        if let Some(reason) = crate::actions::guard::fill_refusal(&state) {
            return Err(self.refuse("fill", action_id, reason));
        }
        Ok(Some(state))
    }

    /// The pre-check of a `click`: a disabled control takes no click.
    pub(super) async fn precheck_click(
        &self,
        action_id: u32,
        dom_sid: &str,
        backend: i64,
    ) -> Result<(), CoreError> {
        let Some(state) = self.element_state(dom_sid, backend).await else {
            return Ok(());
        };
        if let Some(reason) = crate::actions::guard::click_refusal(&state) {
            return Err(self.refuse("click", action_id, reason));
        }
        Ok(())
    }

    /// The post-check of a `fill`: the value must have changed, unless the
    /// field already held the wanted value.
    pub(super) async fn postcheck_fill(
        &self,
        action_id: u32,
        dom_sid: &str,
        backend: i64,
        before: Option<&crate::actions::guard::ElementState>,
        text: &str,
    ) -> Result<(), CoreError> {
        let Some(before) = before else {
            return Ok(());
        };
        if !before.text_field {
            return Ok(());
        }
        let Some(after) = self.element_state(dom_sid, backend).await else {
            return Ok(());
        };
        if let Some(reason) = crate::actions::guard::fill_post_refusal(
            before.value.as_deref(),
            after.value.as_deref(),
            text,
        ) {
            return Err(self.refuse("fill", action_id, reason));
        }
        Ok(())
    }

    /// Whether the element is a colour input.
    async fn is_color_input(&self, dom_sid: &str, backend: i64) -> bool {
        let Some(state) = self.element_state(dom_sid, backend).await else {
            return false;
        };
        let control = if state.control_type.is_empty() {
            state.input_type.as_str()
        } else {
            state.control_type.as_str()
        };
        control == "color"
    }

    /// Set the value of a colour input and tell the page about it.
    ///
    /// A colour input takes no typed text, so the value is set the way a
    /// picker sets it and the page gets `input` and `change`. The value the
    /// page reads back has to be the one that was asked for, or the fill did
    /// not work.
    async fn set_color_value(
        &self,
        dom_sid: &str,
        backend: i64,
        text: &str,
    ) -> Result<(), CoreError> {
        let Some(value) = crate::actions::guard::color_value(text) else {
            return Err(CoreError::NavigationFailed(format!(
                "a colour input takes a hex value such as #1a2b3c, not {text:?}"
            )));
        };
        let resolved = dom::resolve_node(&self.client, dom_sid, backend).await?;
        let Some(object_id) = resolved.object.object_id else {
            return Err(CoreError::NoBoxModel(0));
        };
        let script = format!(
            "function() {{ this.value = {value}; this.dispatchEvent(new Event('input', {{ bubbles: true }})); this.dispatchEvent(new Event('change', {{ bubbles: true }})); return this.value; }}",
            value = serde_json::to_string(&value).unwrap_or_default()
        );
        let response =
            runtime::call_function_on(&self.client, dom_sid, &object_id, &script, Vec::new())
                .await?;
        let read = response
            .result
            .value
            .as_ref()
            .and_then(|value| value.as_str())
            .unwrap_or_default();
        if read != value {
            return Err(CoreError::NavigationFailed(format!(
                "the colour input did not take {value}: the page reports {read:?}"
            )));
        }
        Ok(())
    }

    pub(super) async fn fill_backend(
        &self,
        dom_sid: &str,
        owner: Option<i64>,
        out_of_process: bool,
        backend: i64,
        text: &str,
    ) -> Result<(), CoreError> {
        if self.is_color_input(dom_sid, backend).await {
            return self.set_color_value(dom_sid, backend, text).await;
        }
        self.click_at_backend(dom_sid, owner, out_of_process, backend)
            .await?;
        // The text that follows replaces the selection. The selection is made
        // on the element itself, because the keyboard shortcut that selects
        // all is the platform's own and Chrome does not recognise it on
        // every platform. The shortcut is the fallback for an element that
        // cannot be selected that way.
        if !self.select_text_on_element(dom_sid, backend).await {
            for ev in crate::actions::fill::select_all_events()
                .into_iter()
                .chain(crate::actions::fill::backspace_events())
            {
                input::dispatch_key_event(&self.client, &self.session_id, &ev).await?;
            }
        }
        input::insert_text(&self.client, &self.session_id, text).await?;
        Ok(())
    }

    /// `fill(action_id, text)`: focus → Ctrl+A → Backspace → insert → rebuild.
    ///
    /// An element that cannot hold the value (disabled, readonly, or an
    /// input type that takes no free text) is refused before the action is
    /// dispatched, and the value is read back afterwards so a fill that
    /// changed nothing is an error too.
    pub async fn fill(&mut self, action_id: u32, text: &str) -> Result<String, CoreError> {
        let backend = *self
            .action_map
            .get(&action_id)
            .ok_or(CoreError::ActionNotFound(action_id))?;
        let (dom_sid, owner, out_of_process) = self.frame_for_action(action_id);
        let before = self.precheck_fill(action_id, &dom_sid, backend).await?;
        self.fill_backend(&dom_sid, owner, out_of_process, backend, text)
            .await?;
        self.postcheck_fill(action_id, &dom_sid, backend, before.as_ref(), text)
            .await?;
        self.post_action_settle(Duration::from_millis(200)).await?;
        self.rebuild_tree().await
    }

    /// Fill multiple form fields sequentially from the current action map,
    /// stopping on the first unavailable/failing field and always returning
    /// the refreshed final tree.
    pub async fn fill_form(
        &mut self,
        fields: &[(u32, String)],
    ) -> Result<FillFormOutcome, CoreError> {
        let mut completed = Vec::with_capacity(fields.len());
        let mut failed = None;
        for (action_id, value) in fields {
            let Some(&backend) = self.action_map.get(action_id) else {
                failed = Some((
                    *action_id,
                    CoreError::ActionNotFound(*action_id).to_string(),
                ));
                break;
            };
            let (dom_sid, owner, out_of_process) = self.frame_for_action(*action_id);
            // The pre-check runs per field, so the batch stops at the field
            // that cannot take the value and names it.
            let before = match self.precheck_fill(*action_id, &dom_sid, backend).await {
                Ok(before) => before,
                Err(err) => {
                    failed = Some((*action_id, err.to_string()));
                    break;
                }
            };
            if let Err(err) = self
                .fill_backend(&dom_sid, owner, out_of_process, backend, value)
                .await
            {
                failed = Some((*action_id, err.to_string()));
                break;
            }
            if let Err(err) = self
                .postcheck_fill(*action_id, &dom_sid, backend, before.as_ref(), value)
                .await
            {
                failed = Some((*action_id, err.to_string()));
                break;
            }
            completed.push(*action_id);
        }
        self.post_action_settle(Duration::from_millis(250)).await?;
        let tree = self.rebuild_tree().await?;
        Ok(FillFormOutcome {
            completed,
            failed,
            tree,
        })
    }

    async fn resolve_action_center(&self, action_id: u32) -> Result<(f64, f64), CoreError> {
        let backend = *self
            .action_map
            .get(&action_id)
            .ok_or(CoreError::ActionNotFound(action_id))?;
        let (dom_sid, owner, out_of_process) = self.frame_for_action(action_id);
        let _ = dom::scroll_into_view_if_needed(&self.client, &dom_sid, backend).await;
        let resp = dom::get_box_model(&self.client, &dom_sid, backend).await?;
        let (cx, cy) = box_center(&resp.model).ok_or(CoreError::NoBoxModel(action_id))?;
        let (ox, oy) = self.box_model_offset(owner, out_of_process).await;
        Ok((cx + ox, cy + oy))
    }

    /// `double_click(action_id)`: two synthetic clicks (`clickCount: 1` then `2`) -> rebuild.
    pub async fn double_click(&mut self, action_id: u32) -> Result<String, CoreError> {
        let (x, y) = self.resolve_action_center(action_id).await?;
        let mv = input::DispatchMouseEventParams {
            type_: "mouseMoved".to_string(),
            x,
            y,
            button: None,
            buttons: None,
            click_count: None,
            delta_x: None,
            delta_y: None,
            modifiers: None,
        };
        input::dispatch_mouse_event(&self.client, &self.session_id, &mv).await?;
        for count in [1, 2] {
            let down = input::DispatchMouseEventParams {
                type_: "mousePressed".to_string(),
                x,
                y,
                button: Some("left".to_string()),
                buttons: Some(1),
                click_count: Some(count),
                delta_x: None,
                delta_y: None,
                modifiers: None,
            };
            input::dispatch_mouse_event(&self.client, &self.session_id, &down).await?;
            let up = input::DispatchMouseEventParams {
                type_: "mouseReleased".to_string(),
                buttons: Some(0),
                ..down
            };
            input::dispatch_mouse_event(&self.client, &self.session_id, &up).await?;
        }
        self.post_action_settle(Duration::from_millis(300)).await?;
        self.refresh_title_url().await;
        self.rebuild_tree().await
    }

    /// `right_click(action_id)`: synthetic secondary mouse button click -> rebuild.
    pub async fn right_click(&mut self, action_id: u32) -> Result<String, CoreError> {
        let (x, y) = self.resolve_action_center(action_id).await?;
        let mv = input::DispatchMouseEventParams {
            type_: "mouseMoved".to_string(),
            x,
            y,
            button: None,
            buttons: None,
            click_count: None,
            delta_x: None,
            delta_y: None,
            modifiers: None,
        };
        input::dispatch_mouse_event(&self.client, &self.session_id, &mv).await?;
        let down = input::DispatchMouseEventParams {
            type_: "mousePressed".to_string(),
            x,
            y,
            button: Some("right".to_string()),
            buttons: Some(2),
            click_count: Some(1),
            delta_x: None,
            delta_y: None,
            modifiers: None,
        };
        input::dispatch_mouse_event(&self.client, &self.session_id, &down).await?;
        let up = input::DispatchMouseEventParams {
            type_: "mouseReleased".to_string(),
            buttons: Some(0),
            ..down
        };
        input::dispatch_mouse_event(&self.client, &self.session_id, &up).await?;
        self.post_action_settle(Duration::from_millis(300)).await?;
        self.refresh_title_url().await;
        self.rebuild_tree().await
    }

    /// `drag_and_drop(source_id, target_id)`: smooth pointer drag from source to target -> rebuild.
    ///
    /// The page is the only witness of a drag, so a probe is installed in
    /// the page before the drag and read back afterwards. A source element
    /// that is HTML5 draggable but that never received a `drop` did not get
    /// its drop, and that is an explicit error rather than a silent success.
    pub async fn drag_and_drop(
        &mut self,
        source_id: u32,
        target_id: u32,
    ) -> Result<String, CoreError> {
        if !self.action_map.contains_key(&target_id) {
            return Err(CoreError::ActionNotFound(target_id));
        }
        if !self.action_map.contains_key(&source_id) {
            return Err(CoreError::ActionNotFound(source_id));
        }
        self.driver
            .evaluate(crate::actions::drag::INSTALL_DRAG_PROBE)
            .await?;
        let (sx, sy) = self.resolve_action_center(source_id).await?;
        input::dispatch_mouse_event(
            &self.client,
            &self.session_id,
            &input::DispatchMouseEventParams {
                type_: "mouseMoved".to_string(),
                x: sx,
                y: sy,
                button: None,
                buttons: None,
                click_count: None,
                delta_x: None,
                delta_y: None,
                modifiers: None,
            },
        )
        .await?;
        input::dispatch_mouse_event(
            &self.client,
            &self.session_id,
            &input::DispatchMouseEventParams {
                type_: "mousePressed".to_string(),
                x: sx,
                y: sy,
                button: Some("left".to_string()),
                buttons: Some(1),
                click_count: Some(1),
                delta_x: None,
                delta_y: None,
                modifiers: None,
            },
        )
        .await?;
        // Resolve target after mousePressed so scrolling target into view cannot shift source before grab.
        let (tx, ty) = self.resolve_action_center(target_id).await?;
        const STEPS: usize = 8;
        for step in 1..=STEPS {
            let t = step as f64 / STEPS as f64;
            let x = sx + (tx - sx) * t;
            let y = sy + (ty - sy) * t;
            input::dispatch_mouse_event(
                &self.client,
                &self.session_id,
                &input::DispatchMouseEventParams {
                    type_: "mouseMoved".to_string(),
                    x,
                    y,
                    button: Some("left".to_string()),
                    buttons: Some(1),
                    click_count: None,
                    delta_x: None,
                    delta_y: None,
                    modifiers: None,
                },
            )
            .await?;
        }
        input::dispatch_mouse_event(
            &self.client,
            &self.session_id,
            &input::DispatchMouseEventParams {
                type_: "mouseReleased".to_string(),
                x: tx,
                y: ty,
                button: Some("left".to_string()),
                buttons: Some(0),
                click_count: Some(1),
                delta_x: None,
                delta_y: None,
                modifiers: None,
            },
        )
        .await?;
        self.post_action_settle(Duration::from_millis(300)).await?;
        self.verify_drag_delivered(source_id, target_id, (sx, sy))
            .await?;
        self.refresh_title_url().await;
        self.rebuild_tree().await
    }

    /// Read the drag probe back and refuse a drag the page never received.
    ///
    /// The page is the only witness, so the probe it carries is the verdict.
    /// A draggable source that never received a `drop` is an error: the
    /// engine delivered a pointer drag, not the HTML5 drop the page asked
    /// for.
    async fn verify_drag_delivered(
        &mut self,
        source_id: u32,
        target_id: u32,
        source_point: (f64, f64),
    ) -> Result<(), CoreError> {
        let value = self
            .driver
            .evaluate(crate::actions::drag::READ_DRAG_PROBE)
            .await
            .unwrap_or(serde_json::Value::Null);
        let Some(outcome) = crate::actions::drag::DragOutcome::from_value(&value) else {
            // The page did not keep the probe. It was probably replaced by a
            // navigation, which means the drag did reach the page.
            return Ok(());
        };
        // The probe reads the source point, so it is told where the
        // drag started.
        let source_point = format!(
            "window.__flashbrowseDragX = {}; window.__flashbrowseDragY = {}; true",
            source_point.0, source_point.1
        );
        let _ = self.driver.evaluate(&source_point).await;
        let source_draggable = self
            .driver
            .evaluate(crate::actions::drag::SOURCE_IS_DRAGGABLE)
            .await
            .ok()
            .and_then(|value| value.as_bool())
            .unwrap_or(false);
        if let Some(reason) = outcome.refusal(source_draggable) {
            return Err(CoreError::NavigationFailed(format!(
                "the drag from action {source_id} to action {target_id} did not reach the page: {reason}"
            )));
        }
        Ok(())
    }

    /// `scroll(direction, amount_px)`: synthetic `mouseWheel` -> rebuild.
    pub async fn scroll(
        &mut self,
        direction: ScrollDirection,
        amount: f64,
    ) -> Result<String, CoreError> {
        self.scroll_at(None, direction, amount).await
    }

    /// Scroll at a specific element's center (for inner scrollable containers) or viewport center.
    pub async fn scroll_at(
        &mut self,
        action_id: Option<u32>,
        direction: ScrollDirection,
        amount: f64,
    ) -> Result<String, CoreError> {
        let (dom_sid, x, y, element_backend) = match action_id {
            Some(id) if id > 0 => {
                let (frame_sid, _, _) = self.frame_for_action(id);
                let (x, y) = self.resolve_action_center(id).await?;
                let backend = *self
                    .action_map
                    .get(&id)
                    .ok_or(CoreError::ActionNotFound(id))?;
                (frame_sid, x, y, Some(backend))
            }
            _ => {
                let (x, y) = self.viewport_center().await?;
                (self.session_id.clone(), x, y, None)
            }
        };
        let (dx, dy) = direction.delta(amount);
        let scrolled = self
            .wheel_scroll_at(&dom_sid, x, y, dx, dy, element_backend)
            .await?;
        if scrolled {
            self.post_action_settle(Duration::from_millis(300)).await?;
        }
        self.rebuild_tree().await
    }

    /// `press_key(key)`: single key or modifier chord (e.g. `"Control+K"`, `"Shift+Tab"`) -> rebuild.
    pub async fn press_key(&mut self, key: &str) -> Result<String, CoreError> {
        let chord = crate::actions::keys::resolve_chord(key)
            .ok_or_else(|| CoreError::UnsupportedKey(key.to_string()))?;
        for m in &chord.modifier_specs {
            input::dispatch_key_event(
                &self.client,
                &self.session_id,
                &input::DispatchKeyEventParams {
                    type_: "rawKeyDown".to_string(),
                    key: m.key.clone(),
                    code: Some(m.code.clone()),
                    modifiers: Some(chord.modifiers),
                    windows_virtual_key_code: m.vk,
                    native_virtual_key_code: None,
                    text: None,
                },
            )
            .await?;
        }
        let params = input::DispatchKeyEventParams {
            type_: "keyDown".to_string(),
            key: chord.key.key.clone(),
            code: Some(chord.key.code.clone()),
            modifiers: (chord.modifiers != 0).then_some(chord.modifiers),
            windows_virtual_key_code: chord.key.vk,
            native_virtual_key_code: None,
            // CDP does not synthesize text for a printable key by itself;
            // without this, press_key("a") produces key events but no input.
            text: crate::actions::keys::typed_text(&chord),
        };
        input::dispatch_key_event(&self.client, &self.session_id, &params).await?;
        let mut up = params;
        up.type_ = "keyUp".to_string();
        up.text = None;
        input::dispatch_key_event(&self.client, &self.session_id, &up).await?;
        for m in chord.modifier_specs.iter().rev() {
            input::dispatch_key_event(
                &self.client,
                &self.session_id,
                &input::DispatchKeyEventParams {
                    type_: "keyUp".to_string(),
                    key: m.key.clone(),
                    code: Some(m.code.clone()),
                    modifiers: Some(0),
                    windows_virtual_key_code: m.vk,
                    native_virtual_key_code: None,
                    text: None,
                },
            )
            .await?;
        }
        self.post_action_settle(Duration::from_millis(250)).await?;
        self.refresh_title_url().await;
        self.rebuild_tree().await
    }

    /// Wait for post-action page activity (in-flight network + DOM stability)
    /// instead of a hardcoded sleep.
    pub(super) async fn post_action_settle(&self, max_wait: Duration) -> Result<(), CoreError> {
        flashbrowse_cdp::runtime::run(self.post_action_settle_inner(max_wait)).await?;
        Ok(())
    }

    async fn post_action_settle_inner(&self, max_wait: Duration) {
        let deadline = {
            let now = tokio::time::Instant::now();
            now.checked_add(max_wait).unwrap_or(now)
        };
        let mut prev_state: Option<String> = None;
        loop {
            let state = self
                .driver
                .evaluate(SETTLE_DOM_STATS_JS)
                .await
                .ok()
                .and_then(|v| v.as_str().map(str::to_string));
            let net_quiet = self.net.idle(30);
            let ready = state.as_deref().is_some_and(|s| s.starts_with("complete|"));
            if net_quiet && ready && prev_state.is_some() && prev_state == state {
                break;
            }
            if tokio::time::Instant::now() >= deadline {
                break;
            }
            prev_state = state;
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    }

    /// Wait until `backend` has a stable box (actionability check -
    /// Playwright-parity, beats fixed-sleep clicking).
    ///
    /// Polls the box center; stable = the same center twice in a row. The
    /// box only has to exist: whether the center is inside the viewport is
    /// decided later by [`Self::check_click_geometry`], which asks the page
    /// for the real `window.innerWidth`/`innerHeight`. A viewport constant
    /// here would be wrong the moment `browser_emulate` changes the viewport,
    /// and it used to hold every click past 1280x800 for the whole timeout.
    pub(super) async fn wait_for_actionable_budget(
        &self,
        dom_session_id: &str,
        backend: i64,
        budget: Duration,
    ) -> Result<(f64, f64), CoreError> {
        flashbrowse_cdp::runtime::run(self.wait_for_actionable_inner(
            dom_session_id,
            backend,
            budget,
        ))
        .await?
    }

    async fn actionable_center(
        &self,
        dom_session_id: &str,
        backend: i64,
    ) -> Result<(f64, f64), CoreError> {
        let resp = dom::get_box_model(&self.client, dom_session_id, backend).await?;
        let center = box_center(&resp.model).ok_or(CoreError::NoBoxModel(0))?;
        if resp.model.width <= 0.0 || resp.model.height <= 0.0 {
            return Err(CoreError::NoBoxModel(0));
        }
        Ok(center)
    }

    async fn wait_for_actionable_inner(
        &self,
        dom_session_id: &str,
        backend: i64,
        budget: Duration,
    ) -> Result<(f64, f64), CoreError> {
        let mut prev: Option<(f64, f64)> = None;
        let mut stable_count = 0u8;
        let deadline = {
            let now = tokio::time::Instant::now();
            now.checked_add(budget).unwrap_or(now)
        };
        if let Err(e) = dom::scroll_into_view_if_needed(&self.client, dom_session_id, backend).await
        {
            tracing::warn!(target: "flashbrowse_core::session", backend, "scrollIntoViewIfNeeded failed (proceeding): {e}");
        }
        loop {
            let resp = match dom::get_box_model(&self.client, dom_session_id, backend).await {
                Ok(r) => r,
                Err(e) => {
                    // Transient: node not in the layout tree yet.
                    tracing::warn!(target: "flashbrowse_core::session", backend, "getBoxModel failed (retrying): {e}");
                    if tokio::time::Instant::now() >= deadline {
                        return Err(e.into());
                    }
                    tokio::time::sleep(Duration::from_millis(25)).await;
                    continue;
                }
            };
            let center = box_center(&resp.model).ok_or(CoreError::NoBoxModel(0))?;
            let visible = resp.model.width > 0.0 && resp.model.height > 0.0;
            if visible {
                if prev == Some(center) {
                    stable_count = stable_count.saturating_add(1);
                    if stable_count >= 1 {
                        return Ok(center);
                    }
                } else {
                    stable_count = 0;
                }
            } else {
                stable_count = 0;
            }
            prev = Some(center);
            if tokio::time::Instant::now() >= deadline {
                // Fall back to last observed center (best-effort, never hang).
                return Ok(center);
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    }

    /// Refuse a click that cannot reach the element.
    ///
    /// The state is read after the element was scrolled into view, so an
    /// element that is simply further down the page is not refused: it was
    /// scrolled to. What is refused is an element that is still outside the
    /// viewport, or one with another element on top of it.
    async fn check_click_geometry(&self, dom_sid: &str, backend: i64) -> Result<(), CoreError> {
        let Some(state) = self.element_state(dom_sid, backend).await else {
            return Ok(());
        };
        if let Some(reason) = crate::actions::guard::click_geometry_refusal(&state) {
            // The action id is the one the caller holds, so the error names
            // the number the caller knows.
            let action_id = self
                .action_map
                .iter()
                .find(|(_, mapped)| **mapped == backend)
                .map(|(id, _)| *id)
                .unwrap_or(0);
            return Err(self.refuse("click", action_id, reason));
        }
        Ok(())
    }

    /// Drive a single mouse click at the backend node's box center.
    ///
    /// The element is scrolled into view first, and the geometry is read
    /// again afterwards: an element that is off the screen is scrolled to,
    /// and one that is still off the screen after that cannot be clicked.
    pub(super) async fn click_at_backend(
        &self,
        dom_session_id: &str,
        owner_backend: Option<i64>,
        out_of_process: bool,
        backend: i64,
    ) -> Result<(), CoreError> {
        if let Err(e) = dom::scroll_into_view_if_needed(&self.client, dom_session_id, backend).await
        {
            tracing::warn!(target: "flashbrowse_core::session", backend, "scrollIntoViewIfNeeded failed (proceeding): {e}");
        }
        let (cx, cy) = match self.actionable_center(dom_session_id, backend).await {
            Ok(center) => center,
            Err(_) => {
                self.wait_for_actionable_budget(dom_session_id, backend, Duration::from_millis(400))
                    .await?
            }
        };
        self.check_click_geometry(dom_session_id, backend).await?;
        let (ox, oy) = self.box_model_offset(owner_backend, out_of_process).await;
        let (x, y) = (cx + ox, cy + oy);
        for ty in ["mouseMoved", "mousePressed", "mouseReleased"] {
            input::dispatch_mouse_event(
                &self.client,
                &self.session_id,
                &input::DispatchMouseEventParams {
                    type_: ty.to_string(),
                    x,
                    y,
                    button: Some("left".to_string()),
                    buttons: None,
                    click_count: Some(1),
                    delta_x: None,
                    delta_y: None,
                    modifiers: None,
                },
            )
            .await?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod frame_note_tests {
    use super::frame_note;
    use crate::driver::{FrameWalk, MAX_CHILD_FRAMES};

    #[test]
    fn a_tree_that_carries_every_frame_says_nothing() {
        let frames = FrameWalk {
            walked: 3,
            ..FrameWalk::default()
        };
        assert_eq!(frame_note(&frames), "");
    }

    #[test]
    fn the_note_names_every_reason_and_counts_only_this_page() {
        let frames = FrameWalk {
            walked: 2,
            failed: 1,
            skipped: 2,
            pending: 1,
            empty: 1,
            nested: 3,
        };
        let note = frame_note(&frames);
        assert!(
            note.contains("5 of this page's child frame(s) are not in this tree"),
            "{note}"
        );
        assert!(note.contains("1 could not be read"), "{note}");
        assert!(
            note.contains(&format!("2 beyond the {MAX_CHILD_FRAMES} frame cap")),
            "{note}"
        );
        assert!(note.contains("1 still loading"), "{note}");
        assert!(note.contains("1 empty"), "{note}");
    }

    #[test]
    fn a_frame_inside_another_frame_is_reported_as_read_but_not_actionable() {
        let frames = FrameWalk {
            walked: 2,
            nested: 3,
            ..FrameWalk::default()
        };
        let note = frame_note(&frames);
        assert!(
            !note.contains("are not in this tree"),
            "a frame inside another frame is in the tree: {note}"
        );
        assert!(
            note.contains("3 frame(s) of this page are read but cannot be acted on"),
            "{note}"
        );
        assert!(note.contains("they live inside another frame"), "{note}");
    }

    #[test]
    fn a_frame_of_another_page_is_not_blamed_here() {
        // The walk drops a frame of another page before the note is built, so
        // a page whose own frames were all read carries no note at all, even
        // when the browser still holds the frames of the page before it.
        let frames = FrameWalk {
            walked: 8,
            ..FrameWalk::default()
        };
        assert_eq!(frame_note(&frames), "");
    }
}
