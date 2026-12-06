use super::*;

impl BidiSession {
    pub(in crate::session) async fn raw_ax_nodes(&self) -> Result<Vec<AXNode>, CoreError> {
        self.driver.get_full_ax_tree().await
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
        let raw = match self.driver.get_full_ax_tree().await {
            Ok(raw) => raw,
            Err(error) => {
                self.invalidate_tree();
                return Err(error);
            }
        };
        let (nodes, map) = compress(&raw);
        let rendered = render_nested(&self.title, &self.url, &nodes);
        self.action_labels = build_action_labels(&nodes);
        self.last_nodes = nodes;
        self.action_map = map;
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

    pub(in crate::session) async fn click(&mut self, action_id: u32) -> Result<String, CoreError> {
        let (context_id, x, y) = self.resolve_action_center(action_id).await?;
        input::click_at(&self.client, &context_id, x, y, 0, 1).await?;
        self.post_action_settle(Duration::from_millis(400)).await?;
        self.refresh_title_url().await;
        self.rebuild_tree().await
    }

    /// `tap(action_id)`: a touch at the element center -> rebuild.
    ///
    /// Firefox only fires a touch event when the profile sets
    /// `dom.w3c_touch_events.enabled=1`. flashbrowse does not own the
    /// caller's profile, so a tap here would silently do nothing. It fails
    /// instead.
    pub(in crate::session) async fn tap(&mut self, _action_id: u32) -> Result<String, CoreError> {
        Err(CoreError::UnsupportedOnEngine {
            feature: "tap".to_string(),
        })
    }

    pub(in crate::session) async fn hover(&mut self, action_id: u32) -> Result<String, CoreError> {
        let (context_id, x, y) = self.resolve_action_center(action_id).await?;
        input::move_to(&self.client, &context_id, x, y).await?;
        self.post_action_settle(Duration::from_millis(200)).await?;
        self.rebuild_tree().await
    }

    pub(in crate::session) async fn fill_backend(
        &self,
        action_id: u32,
        backend: i64,
        text: &str,
    ) -> Result<(), CoreError> {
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
        let _ = self
            .driver
            .call_backend_function(
                backend,
                "function(el) { if (el && el.focus) el.focus({ preventScroll: true }); }",
                vec![],
            )
            .await;
        input::press_key(&self.client, &target.context_id, "Control+a").await?;
        input::press_key(&self.client, &target.context_id, "Backspace").await?;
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

    pub(in crate::session) async fn fill(
        &mut self,
        action_id: u32,
        text: &str,
    ) -> Result<String, CoreError> {
        let backend = *self
            .action_map
            .get(&action_id)
            .ok_or(CoreError::ActionNotFound(action_id))?;
        self.fill_backend(action_id, backend, text).await?;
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
            if let Err(err) = self.fill_backend(*action_id, backend, value).await {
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
        self.refresh_title_url().await;
        self.rebuild_tree().await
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
        let _ = crate::actions::keys::resolve_chord(key)
            .ok_or_else(|| CoreError::InvalidScrollDirection(format!("unsupported key: {key}")))?;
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
