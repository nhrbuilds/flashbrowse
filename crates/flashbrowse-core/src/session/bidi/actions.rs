use super::*;
use crate::session::{document_block, shift_tree_into_block};
use crate::tree::ActionSpaceSnapshot;

/// The chord that selects the text of a field.
///
/// The shortcut is the platform's own: `Cmd+A` on macOS and `Ctrl+A`
/// elsewhere. WebDriver names the Command key `Meta`, so the chord differs
/// by platform.
#[cfg(target_os = "macos")]
const SELECT_ALL_CHORD: &str = "Meta+a";
#[cfg(not(target_os = "macos"))]
const SELECT_ALL_CHORD: &str = "Control+a";

/// What the tree says about the content the in-page walk did not read
/// because the page nests deeper than it reads.
///
/// Chromium returns its whole accessibility tree in one call, so this note
/// only ever appears on a page read through the Firefox DOM walk. A tree
/// that is missing content says how much: the caller must never be handed a
/// partial tree that reads as complete.
pub(in crate::session) fn depth_note(omitted: (usize, usize)) -> String {
    let (nodes, text_nodes) = omitted;
    if nodes == 0 && text_nodes == 0 {
        return String::new();
    }
    format!(
        "\n[flashbrowse: {nodes} node(s) are not in this tree: the page nests deeper than the Firefox accessibility walk reads, and {text_nodes} of them carry visible text]\n"
    )
}

impl BidiSession {
    /// The action ID state a detached process has to remember.
    ///
    /// The blocks and the document key keep the printed IDs resolving; the
    /// ordered ID list is what the next process compares its rebuild against.
    pub(in crate::session) fn action_space_snapshot(&self) -> ActionSpaceSnapshot {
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
    pub(in crate::session) fn restore_action_space(&mut self, snapshot: ActionSpaceSnapshot) {
        self.action_space = ActionIdSpace::from_state(snapshot.space);
        self.document_keyer = DocumentKeyer::from_state(snapshot.keyer);
        self.expected_action_ids = (!snapshot.ids.is_empty()).then_some(snapshot.ids);
    }

    /// Disarm the check on the next rebuild.
    pub(in crate::session) fn skip_action_id_check(&mut self) {
        self.expected_action_ids = None;
    }

    pub(in crate::session) async fn raw_ax_nodes(&self) -> Result<Vec<AXNode>, CoreError> {
        self.driver.get_full_ax_tree().await
    }

    /// Remember what the walk just left out, so a re-render can report it.
    pub(super) fn record_depth_omission(&mut self) {
        self.depth_omitted = self.driver.last_omitted_nodes();
    }

    pub(in crate::session) async fn evaluate(&self, expression: &str) -> Result<Value, CoreError> {
        self.driver.evaluate(expression).await
    }

    pub(in crate::session) async fn evaluate_scroll_y(&self) -> f64 {
        match self.evaluate("window.scrollY").await {
            Ok(Value::Number(n)) => n.as_f64().unwrap_or(0.0),
            _ => 0.0,
        }
    }

    pub(in crate::session) async fn rebuild_tree(&mut self) -> Result<String, CoreError> {
        // Dialogs the shim answered since the last tree are recorded before
        // anything else, so a caller that reads them after an action sees the
        // dialog that action raised.
        self.collect_dialogs().await;
        let raw = match self.driver.get_full_ax_tree().await {
            Ok(raw) => raw,
            Err(error) => {
                self.depth_omitted = (0, 0);
                self.invalidate_tree();
                return Err(error);
            }
        };
        self.record_depth_omission();
        let (mut nodes, mut map) = compress(&raw);
        // Every document has its own block of action IDs, so an ID from an
        // earlier document cannot resolve to an element of this one.
        let block = document_block(
            &mut self.action_space,
            &mut self.document_keyer,
            &self.driver,
            &self.url,
            crate::tree::action_ids::highest_local_id(&nodes),
        )
        .await;
        let (_, offset) = match block {
            Ok(block) => block,
            Err(error) => {
                // The action map of the previous document is still installed,
                // and its ids now name elements this tree does not have.
                self.invalidate_tree();
                return Err(error);
            }
        };
        if let Err(error) = shift_tree_into_block(
            &mut self.action_space,
            offset,
            &mut nodes,
            &mut map,
            &mut HashMap::new(),
        ) {
            self.invalidate_tree();
            return Err(error);
        }
        // A tree a detached `open` printed is about to be used by an action
        // in this process. The page is shared with the process that printed
        // it, so the same IDs must sit in the same order; if they do not, the
        // numbers name elements the caller never saw.
        if let Some(printed) = self.expected_action_ids.take() {
            if let Err(change) = crate::tree::action_ids::check_action_id_order(
                &printed,
                &crate::tree::action_ids::ordered_action_ids(&nodes),
            ) {
                self.invalidate_tree();
                return Err(CoreError::ActionTreeMoved {
                    detail: change.detail(),
                });
            }
        }
        let rendered = render_nested(&self.title, &self.url, &nodes);
        self.action_labels = build_action_labels(&nodes);
        self.last_nodes = nodes;
        self.action_map = map;
        let mut rendered = rendered;
        rendered.push_str(&depth_note(self.depth_omitted));
        self.last_tree = rendered.clone();
        Ok(rendered)
    }

    pub(super) async fn resolve_backend_rect(
        &self,
        backend: i64,
    ) -> Result<(f64, f64, f64, f64, f64, f64), CoreError> {
        self.driver.resolve_backend_rect(backend).await
    }

    pub(in crate::session) async fn resolve_action_center(
        &self,
        action_id: u32,
    ) -> Result<(String, i64, i64), CoreError> {
        let backend = *self
            .action_map
            .get(&action_id)
            .ok_or(CoreError::ActionNotFound(action_id))?;
        let target = self.driver.action_target(backend)?;
        let (viewport_width, viewport_height) = self
            .driver
            .viewport_size_for_context(&target.context_id)
            .await?;
        let deadline = {
            let now = tokio::time::Instant::now();
            now.checked_add(Duration::from_secs(5)).unwrap_or(now)
        };
        let mut prev: Option<(i64, i64)> = None;
        let mut stable = 0u8;
        loop {
            match self.driver.resolve_backend_local_rect(backend).await {
                Ok((cx, cy, _, _, w, h)) => {
                    let pt = (cx.round() as i64, cy.round() as i64);
                    let visible = pt.0 >= 0
                        && pt.1 >= 0
                        && (pt.0 as f64) < viewport_width
                        && (pt.1 as f64) < viewport_height
                        && w > 0.0
                        && h > 0.0;
                    if visible {
                        if prev == Some(pt) {
                            stable = stable.saturating_add(1);
                            if stable >= 1 {
                                return Ok((target.context_id, pt.0, pt.1));
                            }
                        } else {
                            stable = 0;
                        }
                    }
                    prev = Some(pt);
                    if tokio::time::Instant::now() >= deadline {
                        return Err(CoreError::NoBoxModel(action_id));
                    }
                }
                Err(_) => {
                    if tokio::time::Instant::now() >= deadline {
                        return Err(CoreError::NoBoxModel(action_id));
                    }
                }
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    }

    /// A disabled control takes no click, so the click is refused before
    /// it is dispatched instead of being reported as a success that changed
    /// nothing.
    pub(in crate::session) async fn click(&mut self, action_id: u32) -> Result<String, CoreError> {
        self.arm_dialog_override().await;
        let backend = *self
            .action_map
            .get(&action_id)
            .ok_or(CoreError::ActionNotFound(action_id))?;
        self.precheck_click(action_id, backend).await?;
        let (context_id, x, y) = self.resolve_action_center(action_id).await?;
        // The element was scrolled into view to find its center, so the
        // geometry is read again here: an element that is still off the
        // screen cannot be clicked.
        self.check_click_geometry(action_id, backend).await?;
        input::click_at(&self.client, &context_id, x, y, 0, 1).await?;
        self.post_action_settle(Duration::from_millis(400)).await?;
        self.refresh_title_url().await;
        self.rebuild_tree().await
    }

    /// `tap(action_id)`: a touch at the element center -> rebuild.
    ///
    /// The page is the witness that the touch arrived: a tap the page never
    /// saw is an error, never a success.
    pub(in crate::session) async fn tap(&mut self, action_id: u32) -> Result<String, CoreError> {
        self.arm_dialog_override().await;
        let (context_id, x, y) = self.resolve_action_center(action_id).await?;
        self.touch_tap_at(&context_id, x, y).await?;
        self.post_action_settle(Duration::from_millis(300)).await?;
        self.refresh_title_url().await;
        self.rebuild_tree().await
    }

    /// One tap at a viewport point of a context.
    ///
    /// The page is the witness: the probe counts `touchstart`, and a tap the
    /// page never received is an error instead of a success that changed
    /// nothing. Two cases cannot be judged from here and are not failures: a
    /// tap that navigated the page took the probe with it, and a tap whose
    /// point lies over a frame delivers its event inside that frame.
    pub(in crate::session) async fn touch_tap_at(
        &self,
        context: &str,
        x: i64,
        y: i64,
    ) -> Result<(), CoreError> {
        script::evaluate(
            &self.client,
            context,
            crate::actions::touch::INSTALL_TOUCH_PROBE,
            false,
        )
        .await?;
        input::touch_tap(&self.client, context, x, y).await?;
        let value = script::evaluate(
            &self.client,
            context,
            &crate::actions::touch::read_probe_expression(x, y),
            false,
        )
        .await
        .ok()
        .map(|result| result.value)
        .unwrap_or(Value::Null);
        let Some(outcome) = crate::actions::touch::TouchOutcome::from_value(&value) else {
            return Ok(());
        };
        if outcome.delivered() || outcome.inconclusive() {
            return Ok(());
        }
        Err(CoreError::NavigationFailed(
            "the tap did not reach the page: it recorded no touchstart".to_string(),
        ))
    }

    pub(in crate::session) async fn hover(&mut self, action_id: u32) -> Result<String, CoreError> {
        let (context_id, x, y) = self.resolve_action_center(action_id).await?;
        input::move_to(&self.client, &context_id, x, y).await?;
        self.post_action_settle(Duration::from_millis(200)).await?;
        self.rebuild_tree().await
    }

    /// Read the real state of the element behind an action id.
    ///
    /// The page is the only witness of what an element accepts, so the state
    /// is read from the page and not from the accessibility tree. A read
    /// that fails returns `None`: the check then stays out of the way
    /// rather than blocking an action it cannot judge.
    pub(in crate::session) async fn element_state(
        &self,
        backend: i64,
    ) -> Option<crate::actions::guard::ElementState> {
        let result = self
            .driver
            .call_backend_function(backend, crate::actions::guard::ELEMENT_STATE_JS, Vec::new())
            .await
            .ok()?;
        let raw = result.value.as_str()?;
        let state: crate::actions::guard::ElementState = serde_json::from_str(raw).ok()?;
        // A read that could not name the element says nothing about it, so
        // the check stays out of the way rather than judging on nothing.
        if state.tag.is_empty() {
            return None;
        }
        Some(state)
    }

    /// Refuse a click that cannot reach the element.
    ///
    /// The state is read after the element was scrolled into view, so an
    /// element that is simply further down the page is not refused: it was
    /// scrolled to. What is refused is an element that is still outside the
    /// viewport, or one with another element on top of it.
    async fn check_click_geometry(&self, action_id: u32, backend: i64) -> Result<(), CoreError> {
        let Some(state) = self.element_state(backend).await else {
            return Ok(());
        };
        if let Some(reason) = crate::actions::guard::click_geometry_refusal(&state) {
            return Err(self.refuse("click", action_id, reason));
        }
        Ok(())
    }

    /// Refuse an action that cannot possibly have taken effect.
    fn refuse(&self, action: &str, action_id: u32, reason: String) -> CoreError {
        CoreError::ActionRefused {
            action: action.to_string(),
            action_id,
            reason,
        }
    }

    /// The pre-check of a `fill`: read the element state and refuse an
    /// element that cannot hold the value.
    pub(in crate::session) async fn precheck_fill(
        &self,
        action_id: u32,
        backend: i64,
    ) -> Result<Option<crate::actions::guard::ElementState>, CoreError> {
        let Some(state) = self.element_state(backend).await else {
            return Ok(None);
        };
        if let Some(reason) = crate::actions::guard::fill_refusal(&state) {
            return Err(self.refuse("fill", action_id, reason));
        }
        Ok(Some(state))
    }

    /// The pre-check of a `click`: a disabled control takes no click.
    pub(in crate::session) async fn precheck_click(
        &self,
        action_id: u32,
        backend: i64,
    ) -> Result<(), CoreError> {
        let Some(state) = self.element_state(backend).await else {
            return Ok(());
        };
        if let Some(reason) = crate::actions::guard::click_refusal(&state) {
            return Err(self.refuse("click", action_id, reason));
        }
        Ok(())
    }

    /// The post-check of a `fill`: the value must have changed, unless the
    /// field already held the wanted value.
    pub(in crate::session) async fn postcheck_fill(
        &self,
        action_id: u32,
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
        let Some(after) = self.element_state(backend).await else {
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
    async fn is_color_input(&self, backend: i64) -> bool {
        let Some(state) = self.element_state(backend).await else {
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
    async fn set_color_value(&self, backend: i64, text: &str) -> Result<(), CoreError> {
        let Some(value) = crate::actions::guard::color_value(text) else {
            return Err(CoreError::NavigationFailed(format!(
                "a colour input takes a hex value such as #1a2b3c, not {text:?}"
            )));
        };
        let script = format!(
            "function(el) {{ el.value = {value}; el.dispatchEvent(new Event('input', {{ bubbles: true }})); el.dispatchEvent(new Event('change', {{ bubbles: true }})); return el.value; }}",
            value = serde_json::to_string(&value).unwrap_or_default()
        );
        let result = self
            .driver
            .call_backend_function(backend, &script, Vec::new())
            .await?;
        let read = result.value.as_str().unwrap_or_default();
        if read != value {
            return Err(CoreError::NavigationFailed(format!(
                "the colour input did not take {value}: the page reports {read:?}"
            )));
        }
        Ok(())
    }

    pub(in crate::session) async fn fill_backend(
        &self,
        action_id: u32,
        backend: i64,
        text: &str,
    ) -> Result<(), CoreError> {
        if self.is_color_input(backend).await {
            return self.set_color_value(backend, text).await;
        }
        let target = self
            .driver
            .action_target(backend)
            .map_err(|_| CoreError::NoBoxModel(action_id))?;
        let (cx, cy, _, _, _, _) = self
            .driver
            .resolve_backend_local_rect(backend)
            .await
            .map_err(|_| CoreError::NoBoxModel(action_id))?;
        let x = cx.round() as i64;
        let y = cy.round() as i64;
        input::click_at(&self.client, &target.context_id, x, y, 0, 1).await?;
        // The text that follows replaces the selection. The selection is made
        // on the element itself, because the shortcut that selects all is the
        // platform's own and Firefox does not recognise the same chord
        // everywhere. The shortcut is the fallback for an element that cannot
        // be selected that way.
        let selected = self
            .driver
            .call_backend_function(
                backend,
                "function(el) { if (el && el.focus) el.focus({ preventScroll: true }); if (el && el.select) { el.select(); return 'ok'; } return 'none'; }",
                vec![],
            )
            .await
            .ok()
            .and_then(|result| result.value.as_str().map(str::to_string));
        if selected.as_deref() != Some("ok") {
            input::press_key(&self.client, &target.context_id, SELECT_ALL_CHORD).await?;
            input::press_key(&self.client, &target.context_id, "Backspace").await?;
        }
        let mut buf = String::new();
        for ch in text.chars() {
            if ch == '\n' {
                if !buf.is_empty() {
                    input::type_text(&self.client, &target.context_id, &buf).await?;
                    buf.clear();
                }
                input::press_key(&self.client, &target.context_id, "Enter").await?;
            } else {
                buf.push(ch);
            }
        }
        if !buf.is_empty() {
            input::type_text(&self.client, &target.context_id, &buf).await?;
        }
        Ok(())
    }

    /// An element that cannot hold the value (disabled, readonly, or an
    /// input type that takes no free text) is refused before the action is
    /// dispatched, and the value is read back afterwards so a fill that
    /// changed nothing is an error too.
    pub(in crate::session) async fn fill(
        &mut self,
        action_id: u32,
        text: &str,
    ) -> Result<String, CoreError> {
        let backend = *self
            .action_map
            .get(&action_id)
            .ok_or(CoreError::ActionNotFound(action_id))?;
        self.arm_dialog_override().await;
        let before = self.precheck_fill(action_id, backend).await?;
        self.fill_backend(action_id, backend, text).await?;
        self.postcheck_fill(action_id, backend, before.as_ref(), text)
            .await?;
        self.post_action_settle(Duration::from_millis(200)).await?;
        self.rebuild_tree().await
    }

    pub(in crate::session) async fn fill_form(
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
            // The pre-check runs per field, so the batch stops at the field
            // that cannot take the value and names it.
            let before = match self.precheck_fill(*action_id, backend).await {
                Ok(before) => before,
                Err(err) => {
                    failed = Some((*action_id, err.to_string()));
                    break;
                }
            };
            if let Err(err) = self.fill_backend(*action_id, backend, value).await {
                failed = Some((*action_id, err.to_string()));
                break;
            }
            if let Err(err) = self
                .postcheck_fill(*action_id, backend, before.as_ref(), value)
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

    pub(in crate::session) async fn double_click(
        &mut self,
        action_id: u32,
    ) -> Result<String, CoreError> {
        self.arm_dialog_override().await;
        let (context_id, x, y) = self.resolve_action_center(action_id).await?;
        input::click_at(&self.client, &context_id, x, y, 0, 2).await?;
        self.post_action_settle(Duration::from_millis(300)).await?;
        self.refresh_title_url().await;
        self.rebuild_tree().await
    }

    pub(in crate::session) async fn right_click(
        &mut self,
        action_id: u32,
    ) -> Result<String, CoreError> {
        self.arm_dialog_override().await;
        let (context_id, x, y) = self.resolve_action_center(action_id).await?;
        input::click_at(&self.client, &context_id, x, y, 2, 1).await?;
        self.post_action_settle(Duration::from_millis(300)).await?;
        self.refresh_title_url().await;
        self.rebuild_tree().await
    }

    pub(in crate::session) async fn drag_and_drop(
        &mut self,
        source_id: u32,
        target_id: u32,
    ) -> Result<String, CoreError> {
        self.arm_dialog_override().await;
        if !self.action_map.contains_key(&target_id) {
            return Err(CoreError::ActionNotFound(target_id));
        }
        let source_backend = *self
            .action_map
            .get(&source_id)
            .ok_or(CoreError::ActionNotFound(source_id))?;
        let target_backend = *self
            .action_map
            .get(&target_id)
            .ok_or(CoreError::ActionNotFound(target_id))?;
        self.driver
            .evaluate(crate::actions::drag::INSTALL_DRAG_PROBE)
            .await?;
        let (source_context, sx, sy) = self.resolve_action_center(source_id).await?;
        let (target_context, tx, ty) = self.resolve_action_center(target_id).await?;
        let (context_id, sx, sy, tx, ty) = if source_context == target_context {
            (source_context, sx, sy, tx, ty)
        } else {
            let (sx, sy, _, _, _, _) = self
                .resolve_backend_rect(source_backend)
                .await
                .map_err(|_| CoreError::NoBoxModel(source_id))?;
            let (tx, ty, _, _, _, _) = self
                .resolve_backend_rect(target_backend)
                .await
                .map_err(|_| CoreError::NoBoxModel(target_id))?;
            (
                self.context_id.clone(),
                sx.round() as i64,
                sy.round() as i64,
                tx.round() as i64,
                ty.round() as i64,
            )
        };
        input::drag_and_drop_points(&self.client, &context_id, sx, sy, tx, ty).await?;
        self.post_action_settle(Duration::from_millis(300)).await?;
        // The page is the only witness of a drag. A source element that is
        // HTML5 draggable but that never received a `drop` did not get its
        // drop, and that is an explicit error rather than a silent success.
        self.verify_drag_delivered(source_id, target_id, (sx as f64, sy as f64))
            .await?;
        self.refresh_title_url().await;
        self.rebuild_tree().await
    }

    /// Read the drag probe back and refuse a drag the page never received.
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

    pub(in crate::session) async fn scroll(
        &mut self,
        direction: ScrollDirection,
        amount: f64,
    ) -> Result<String, CoreError> {
        self.scroll_at(None, direction, amount).await
    }

    pub(in crate::session) async fn scroll_at(
        &mut self,
        action_id: Option<u32>,
        direction: ScrollDirection,
        amount: f64,
    ) -> Result<String, CoreError> {
        let (context_id, x, y) = match action_id {
            Some(id) if id > 0 => self.resolve_action_center(id).await?,
            _ => {
                let (width, height) = self.driver.viewport_size().await?;
                (
                    self.context_id.clone(),
                    (width / 2.0).round() as i64,
                    (height / 2.0).round() as i64,
                )
            }
        };
        let (dx, dy) = direction.delta(amount);
        input::wheel_scroll(
            &self.client,
            &context_id,
            x,
            y,
            dx.round() as i64,
            dy.round() as i64,
        )
        .await?;
        self.post_action_settle(Duration::from_millis(300)).await?;
        self.rebuild_tree().await
    }

    pub(in crate::session) async fn press_key(&mut self, key: &str) -> Result<String, CoreError> {
        self.arm_dialog_override().await;
        let _ = crate::actions::keys::resolve_chord(key)
            .ok_or_else(|| CoreError::UnsupportedKey(key.to_string()))?;
        input::press_key(&self.client, &self.context_id, key).await?;
        self.post_action_settle(Duration::from_millis(250)).await?;
        self.refresh_title_url().await;
        self.rebuild_tree().await
    }

    pub(in crate::session) async fn post_action_settle(
        &self,
        max_wait: Duration,
    ) -> Result<(), CoreError> {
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
        Ok(())
    }
}

#[cfg(test)]
mod depth_note_tests {
    use super::depth_note;

    /// A complete tree says nothing extra.
    #[test]
    fn a_complete_tree_has_no_note() {
        assert_eq!(depth_note((0, 0)), "");
    }

    /// A truncated tree states both counts, so a caller can tell how much of
    /// the page is missing and how much of it was visible text.
    #[test]
    fn a_truncated_tree_states_what_it_left_out() {
        let note = depth_note((7, 3));
        assert!(note.contains("7 node(s) are not in this tree"), "{note}");
        assert!(note.contains("3 of them carry visible text"), "{note}");
        assert!(note.starts_with("\n[flashbrowse:"), "{note}");
        assert!(note.ends_with("]\n"), "{note}");
    }

    /// A page whose cut only removed wrappers still says so: the count of
    /// omitted nodes is not zero even when no text was lost.
    #[test]
    fn a_cut_without_visible_text_is_still_reported() {
        let note = depth_note((4, 0));
        assert!(note.contains("4 node(s) are not in this tree"), "{note}");
        assert!(note.contains("0 of them carry visible text"), "{note}");
    }
}
