use super::*;
use futures_util::StreamExt;

/// Largest viewport width or height the capture path accepts.
///
/// A viewport beyond this cannot be rendered, so the request is refused with
/// the offending value instead of being clamped silently.
pub(crate) const MAX_VIEWPORT_SIDE: i32 = 16_384;

/// Largest device scale factor the capture path accepts.
pub(crate) const MAX_DEVICE_SCALE_FACTOR: f64 = 10.0;

/// The viewport the browser actually applied, read back from the page.
///
/// The requested emulation values are what the caller asked for. These are
/// what the page really got, so the capture geometry follows the page.
#[derive(Debug, Clone, Copy, PartialEq)]
#[doc(hidden)]
pub struct EffectiveViewport {
    /// Viewport width in CSS pixels.
    pub width: i32,
    /// Viewport height in CSS pixels.
    pub height: i32,
    /// Device pixel ratio the page renders at.
    pub device_scale_factor: f64,
}

impl EffectiveViewport {
    /// Pixels the viewport occupies on screen.
    pub(crate) fn pixel_count(&self) -> f64 {
        let width = f64::from(self.width.max(0));
        let height = f64::from(self.height.max(0));
        width
            .mul_add(height, 0.0)
            .mul_add(self.device_scale_factor.powi(2), 0.0)
    }
}

/// The capture pixel limit, shared with the compositor.
pub(super) fn max_capture_pixels() -> f64 {
    crate::marks::MAX_CAPTURE_PIXELS as f64
}

/// Restore the agent's scroll position when a capture is cancelled while the
/// page is still scrolling.
///
/// The prepare awaits an in-page scroll, so a cancelled capture drops that
/// future and leaves the page scrolling until its own deadline. The guard
/// schedules the cancel flag and the restore on that path, the way the
/// faithful-render guard restores the resource policy.
struct LazyScrollGuard {
    client: Arc<CdpClient>,
    session_id: String,
    saved_y: f64,
    armed: bool,
}

impl Drop for LazyScrollGuard {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        let client = Arc::clone(&self.client);
        let session_id = self.session_id.clone();
        let saved = self.saved_y;
        let schedule = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            match flashbrowse_cdp::runtime::spawn(async move {
                let script = format!(
                    "(() => {{ if ('__flashbrowseLazyCancel' in window) {{ window.__flashbrowseLazyCancel = true; }} window.scrollTo({{ top: {saved}, left: 0, behavior: 'instant' }}); return true; }})()"
                );
                match flashbrowse_cdp::runtime::run(flashbrowse_cdp::protocol::runtime::evaluate(
                    &client,
                    &session_id,
                    &script,
                ))
                .await
                {
                    Ok(Ok(_)) => {}
                    Ok(Err(error)) | Err(error) => {
                        tracing::warn!(%error, "deferred lazy-scroll restore failed");
                    }
                }
            }) {
                Ok(_task) => {}
                Err(error) => {
                    tracing::warn!(%error, "could not schedule the lazy-scroll restore");
                }
            }
        }));
        if let Err(payload) = schedule {
            flashbrowse_cdp::runtime::discard_panic_payload(payload);
        }
    }
}

/// Refuse a viewport request, naming the offending value.
fn invalid_viewport(reason: String) -> CoreError {
    CoreError::NavigationFailed(format!("invalid viewport: {reason}"))
}

/// Check a requested viewport before it is applied.
///
/// Every failure names the offending value: a silently clamped viewport would
/// capture something else than what the caller asked for.
pub(crate) fn validate_viewport(vp: &ViewportOptions) -> Result<(), CoreError> {
    if vp.width <= 0 {
        return Err(invalid_viewport(format!(
            "width {} is not positive (expected 1..={MAX_VIEWPORT_SIDE})",
            vp.width
        )));
    }
    if vp.width > MAX_VIEWPORT_SIDE {
        return Err(invalid_viewport(format!(
            "width {} is above the maximum of {MAX_VIEWPORT_SIDE}",
            vp.width
        )));
    }
    if vp.height <= 0 {
        return Err(invalid_viewport(format!(
            "height {} is not positive (expected 1..={MAX_VIEWPORT_SIDE})",
            vp.height
        )));
    }
    if vp.height > MAX_VIEWPORT_SIDE {
        return Err(invalid_viewport(format!(
            "height {} is above the maximum of {MAX_VIEWPORT_SIDE}",
            vp.height
        )));
    }
    if !vp.device_scale_factor.is_finite() {
        return Err(invalid_viewport(format!(
            "device scale factor {} is not a finite number",
            vp.device_scale_factor
        )));
    }
    if vp.device_scale_factor <= 0.0 {
        return Err(invalid_viewport(format!(
            "device scale factor {} is not positive (expected 0 < dsf <= {MAX_DEVICE_SCALE_FACTOR})",
            vp.device_scale_factor
        )));
    }
    if vp.device_scale_factor > MAX_DEVICE_SCALE_FACTOR {
        return Err(invalid_viewport(format!(
            "device scale factor {} is above the maximum of {MAX_DEVICE_SCALE_FACTOR}",
            vp.device_scale_factor
        )));
    }
    let viewport = EffectiveViewport {
        width: vp.width,
        height: vp.height,
        device_scale_factor: vp.device_scale_factor,
    };
    let pixels = viewport.pixel_count();
    let limit = max_capture_pixels();
    if pixels > limit {
        return Err(invalid_viewport(format!(
            "a {}x{} viewport at device scale factor {} is {pixels:.0} pixels, above the {limit:.0} pixel limit for a capture; use a smaller viewport",
            vp.width, vp.height, vp.device_scale_factor
        )));
    }
    Ok(())
}

/// Read the effective viewport out of an evaluated object.
pub(super) fn parse_effective_viewport(value: &Value) -> Option<EffectiveViewport> {
    let width = value.get("width").and_then(Value::as_f64)?;
    let height = value.get("height").and_then(Value::as_f64)?;
    let device_scale_factor = value.get("dpr").and_then(Value::as_f64)?;
    if !width.is_finite() || !height.is_finite() || !device_scale_factor.is_finite() {
        return None;
    }
    if width <= 0.0 || height <= 0.0 || device_scale_factor <= 0.0 {
        return None;
    }
    Some(EffectiveViewport {
        width: width.round() as i32,
        height: height.round() as i32,
        device_scale_factor,
    })
}

impl CdpSession {
    /// Extract clean Markdown (boss-level `browser_extract_markdown`).
    pub async fn extract_markdown(&self) -> Result<String, CoreError> {
        Ok(self.extract_markdown_document().await?.markdown)
    }

    /// Extract Markdown together with how much of the page text it carries.
    ///
    /// The coverage is what a caller uses to notice an extraction that lost
    /// visible text. Comparing the two is a coverage question, not a size
    /// question: a short page is allowed to be short.
    pub async fn extract_markdown_document(&self) -> Result<MarkdownDocument, CoreError> {
        let resp = runtime::evaluate(&self.client, &self.session_id, EXTRACT_SCRIPT).await?;
        if let Some(details) = resp.exception_details {
            return Err(CoreError::NavigationFailed(format!(
                "page extraction failed: {details}"
            )));
        }
        if let Some(v) = resp.result.value {
            match v {
                Value::String(s) => {
                    return Ok(MarkdownDocument {
                        markdown: s,
                        coverage: Coverage::default(),
                        ..Default::default()
                    })
                }
                Value::Object(obj) => {
                    let coverage = obj
                        .get("stats")
                        .and_then(|stats| serde_json::from_value::<Coverage>(stats.clone()).ok())
                        .unwrap_or_default();
                    let stats = obj
                        .get("stats")
                        .and_then(|stats| {
                            serde_json::from_value::<ExtractionStats>(stats.clone()).ok()
                        })
                        .unwrap_or_default();
                    let markdown = match obj.get("markdown") {
                        Some(Value::String(md)) => md.clone(),
                        _ => serde_json::to_string(&Value::Object(obj))?,
                    };
                    return Ok(MarkdownDocument {
                        markdown,
                        coverage,
                        stats,
                    });
                }
                other => {
                    return Ok(MarkdownDocument {
                        markdown: other.to_string(),
                        coverage: Coverage::default(),
                        ..Default::default()
                    })
                }
            }
        }
        Ok(MarkdownDocument::default())
    }

    /// Capture PNG screenshot (base64). See [`ScreenshotOptions`].
    ///
    /// In agent-default mode, font and image blocks are lifted for the prepare
    /// window, then restored. [`ResourcePolicy::FullRender`] skips that dance.
    ///
    /// Lifting the blocklist alone is **not** enough: `Network.setBlockedURLs`
    /// only affects *future* requests, and Chrome never retries a request that
    /// was already blocked. A blocked `<img>` therefore stays broken forever.
    /// So the prepare window also re-requests the images (see
    /// [`Self::reload_blocked_images`]), which is what actually makes pixels
    /// appear.
    ///
    /// `opts.marks` is ignored here; use [`Self::screenshot_marked`] for a
    /// labelled capture.
    pub async fn screenshot(&self, opts: ScreenshotOptions) -> Result<String, CoreError> {
        let (png, _) = flashbrowse_cdp::runtime::run(self.capture_png_inner(opts)).await??;
        Ok(png)
    }

    /// Capture a screenshot and draw a numbered tag for every action ID that
    /// intersects the captured region.
    ///
    /// The labels are composited onto the returned PNG **after** capture, so
    /// the page is never mutated: the accessibility tree, the layout, and any
    /// later screenshot are unaffected. See [`crate::marks`].
    pub async fn screenshot_marked(
        &self,
        opts: ScreenshotOptions,
    ) -> Result<crate::marks::MarkedScreenshot, CoreError> {
        flashbrowse_cdp::runtime::run(self.screenshot_marked_inner(opts)).await?
    }

    async fn screenshot_marked_inner(
        &self,
        opts: ScreenshotOptions,
    ) -> Result<crate::marks::MarkedScreenshot, CoreError> {
        let transform_opts = opts.clone();
        let known = self.action_map.len();
        let (png, clip) = self.capture_png_inner(opts).await?;
        let marks = self.collect_mark_boxes().await?;
        let transform = self.mark_transform(&transform_opts, clip.as_ref()).await?;
        let mut marked =
            crate::marks::composite(&png, &marks, transform).map_err(CoreError::MarksFailed)?;
        // Counted from what the picture carries, not from what was offered:
        // an action ID that had no measurable box, or whose box is outside
        // this capture, is not marked either, and the caller has to hear
        // about it.
        marked.omitted = crate::marks::omitted_ids(known, marked.marks.len());
        Ok(marked)
    }

    /// Capture the PNG and report the clip that produced it.
    ///
    /// The clip is returned because a marked capture has to know where the
    /// image starts in document space.
    async fn capture_png_inner(
        &self,
        opts: ScreenshotOptions,
    ) -> Result<(String, Option<page::Viewport>), CoreError> {
        // Validate action_id before lifting resource blocks or mutating page state.
        if let Some(action_id) = opts.action_id {
            if !self.action_map.contains_key(&action_id) {
                return Err(CoreError::ActionNotFound(action_id));
            }
        }
        let capture_lock = self.lock_faithful_render().await?;
        let restore_on_drop = self.resource_policy != ResourcePolicy::FullRender;
        if restore_on_drop {
            self.faithful_render_restore_needed
                .store(true, std::sync::atomic::Ordering::Release);
        }
        let mut guard = FaithfulRenderGuard {
            client: Arc::clone(&self.client),
            session_id: self.session_id.clone(),
            resource_policy: self.resource_policy,
            restore_needed: Arc::clone(&self.faithful_render_restore_needed),
            capture_lock: Some(capture_lock),
            armed: restore_on_drop,
        };
        let prepare = self
            .prepare_for_faithful_render(FaithfulRenderOptions {
                prepare_lazy_content: opts.prepare_lazy_content && opts.action_id.is_none(),
                timeout_ms: opts.timeout_ms,
            })
            .await;
        if let Err(error) = prepare {
            if let Err(restore_error) = self.restore_resource_policy().await {
                tracing::error!(%error, %restore_error, "could not restore resource policy after screenshot preparation failed");
                return Err(CoreError::NavigationFailed(format!(
                    "screenshot preparation failed: {error}; resource policy restoration failed: {restore_error}"
                )));
            }
            guard.armed = false;
            return Err(error);
        }
        let capture_res = async {
            let clip = if let Some(action_id) = opts.action_id {
                let backend = *self
                    .action_map
                    .get(&action_id)
                    .ok_or(CoreError::ActionNotFound(action_id))?;
                let (dom_sid, owner, out_of_process) = self.frame_for_action(action_id);
                let _ = dom::scroll_into_view_if_needed(&self.client, &dom_sid, backend).await;
                let resp = dom::get_box_model(&self.client, &dom_sid, backend).await?;
                let quad = if resp.model.border.len() >= 8 {
                    &resp.model.border
                } else {
                    &resp.model.content
                };
                let [x1, y1, x2, y2, x3, y3, x4, y4, ..] = quad.as_slice() else {
                    return Err(CoreError::NoBoxModel(action_id));
                };
                let (ox, oy) = self.box_model_offset(owner, out_of_process).await;
                // `DOM.getBoxModel` quads are viewport relative while a
                // `Page.captureScreenshot` clip is document relative, so the
                // visual viewport offset has to be added. Without it a clip on
                // a scrolled page captures the wrong region.
                let (page_x, page_y) = self.visual_viewport_offset().await?;
                let xs = [*x1, *x2, *x3, *x4];
                let ys = [*y1, *y2, *y3, *y4];
                let min_x = xs.into_iter().fold(f64::INFINITY, f64::min) + ox + page_x;
                let max_x = xs.into_iter().fold(f64::NEG_INFINITY, f64::max) + ox + page_x;
                let min_y = ys.into_iter().fold(f64::INFINITY, f64::min) + oy + page_y;
                let max_y = ys.into_iter().fold(f64::NEG_INFINITY, f64::max) + oy + page_y;
                let width = (max_x - min_x).max(1.0);
                let height = (max_y - min_y).max(1.0);
                Some(page::Viewport {
                    x: min_x.max(0.0),
                    y: min_y.max(0.0),
                    width,
                    height,
                    scale: 1.0,
                })
            } else {
                None
            };
            self.check_capture_budget(clip.as_ref(), opts.full_page && clip.is_none())
                .await?;
            let full_page = opts.full_page && clip.is_none();
            match self
                .driver
                .capture_screenshot_clipped(full_page, clip.clone())
                .await
            {
                Ok(png) => Ok::<_, CoreError>((png, clip)),
                // A page that is too tall for the compositor refuses the
                // full page capture. The viewport capture always works, so
                // the caller gets a picture of what is on screen instead of
                // nothing at all.
                Err(error) if full_page => {
                    tracing::warn!(
                        target: "flashbrowse_core::session",
                        %error,
                        "the browser refused the full page capture; falling back to the viewport"
                    );
                    let png = self.driver.capture_screenshot_clipped(false, None).await?;
                    Ok::<_, CoreError>((png, None))
                }
                Err(error) => Err(error),
            }
        }
        .await;
        self.restore_resource_policy().await?;
        guard.armed = false;
        capture_res
    }

    /// Offset of the visual viewport inside the document, in CSS pixels.
    ///
    /// `visualViewport` is preferred because it also accounts for pinch zoom;
    /// `layoutViewport` and `window.scrollX/Y` are the fallbacks.
    async fn visual_viewport_offset(&self) -> Result<(f64, f64), CoreError> {
        if let Ok(metrics) = page::get_layout_metrics(&self.client, &self.session_id).await {
            if let Some(viewport) = metrics.visual_viewport.or(metrics.layout_viewport) {
                return Ok((viewport.page_x, viewport.page_y));
            }
        }
        let value = self
            .driver
            .evaluate("({ x: window.scrollX || 0, y: window.scrollY || 0 })")
            .await?;
        let x = value.get("x").and_then(Value::as_f64).unwrap_or(0.0);
        let y = value.get("y").and_then(Value::as_f64).unwrap_or(0.0);
        Ok((x, y))
    }

    /// The viewport the browser actually applied, read back from the page.
    ///
    /// The page is the only authority: the requested emulation values can be
    /// clamped by the browser, so the capture geometry follows what the page
    /// reports rather than what was requested.
    pub async fn effective_viewport(&self) -> Result<EffectiveViewport, CoreError> {
        let value = self
            .driver
            .evaluate(
                "({ width: window.innerWidth, height: window.innerHeight, dpr: window.devicePixelRatio })",
            )
            .await?;
        parse_effective_viewport(&value).ok_or_else(|| {
            CoreError::NavigationFailed(
                "could not read the effective viewport from the page".to_string(),
            )
        })
    }

    /// Refuse a capture that would need more pixels than the limit allows.
    ///
    /// The geometry comes from the page (the viewport is read back), not from
    /// the request, so a clamped viewport cannot slip an oversized capture
    /// through.
    async fn check_capture_budget(
        &self,
        clip: Option<&page::Viewport>,
        full_page: bool,
    ) -> Result<(), CoreError> {
        if full_page {
            // A full page capture is as large as the document, and the page
            // does not report its size before the capture. The compositor
            // refuses an oversized picture afterwards.
            return Ok(());
        }
        let (width, height, device_scale_factor) = match clip {
            Some(viewport) => (
                viewport.width,
                viewport.height,
                self.device_pixel_ratio().await?,
            ),
            None => {
                let effective = self.effective_viewport().await?;
                (
                    f64::from(effective.width),
                    f64::from(effective.height),
                    effective.device_scale_factor,
                )
            }
        };
        let pixels = width
            .max(0.0)
            .mul_add(height.max(0.0), 0.0)
            .mul_add(device_scale_factor.powi(2), 0.0);
        let limit = max_capture_pixels();
        if pixels > limit {
            return Err(CoreError::NavigationFailed(format!(
                "capture refused: a {width}x{height} capture at device scale factor {device_scale_factor} is {pixels:.0} pixels, above the {limit:.0} pixel limit; capture a smaller viewport or an element clip"
            )));
        }
        Ok(())
    }

    /// Device pixel ratio the capture will be rendered at.
    async fn device_pixel_ratio(&self) -> Result<f64, CoreError> {
        let value = self.driver.evaluate("window.devicePixelRatio || 1").await?;
        let ratio = value.as_f64().unwrap_or(1.0);
        if ratio.is_finite() && ratio > 0.0 {
            Ok(ratio)
        } else {
            Ok(1.0)
        }
    }

    /// Where the captured image starts in document CSS pixels, and its scale.
    async fn mark_transform(
        &self,
        opts: &ScreenshotOptions,
        clip: Option<&page::Viewport>,
    ) -> Result<crate::marks::MarkTransform, CoreError> {
        let ratio = self.device_pixel_ratio().await?;
        let (origin_x, origin_y, scale) = match clip {
            Some(viewport) => (viewport.x, viewport.y, ratio * viewport.scale),
            None if opts.full_page => (0.0, 0.0, ratio),
            None => {
                let (page_x, page_y) = self.visual_viewport_offset().await?;
                (page_x, page_y, ratio)
            }
        };
        Ok(crate::marks::MarkTransform {
            origin_x,
            origin_y,
            scale,
        })
    }

    /// Document-space boxes for up to [`crate::marks::MAX_MARK_BOXES`] action
    /// IDs of the current action map.
    ///
    /// Nothing is scrolled into view: a mark must describe where an element is
    /// in the captured picture, not where it would be after scrolling.
    ///
    /// An ID this returns no box for is not lost: the caller counts the IDs
    /// the compositor did not draw, so the capture reports every one of them.
    ///
    /// The boxes are read a few at a time. A page with hundreds of actions
    /// used to pay one round trip after another for the whole list, and a
    /// loopback round trip is still about half a millisecond.
    async fn collect_mark_boxes(&self) -> Result<Vec<crate::marks::MarkBox>, CoreError> {
        const MARK_BOX_CONCURRENCY: usize = 8;
        let (page_x, page_y) = self.visual_viewport_offset().await?;
        let mut ids: Vec<u32> = self.action_map.keys().copied().collect();
        ids.sort_unstable();
        ids.truncate(crate::marks::MAX_MARK_BOXES);
        // The offsets of the out-of-process frames are measured once each,
        // before the boxes: a shared cache behind a concurrent loop would
        // need a lock to save a round trip that is already paid once.
        let offsets = self.mark_owner_offsets(&ids).await;
        let boxes: Vec<Option<crate::marks::MarkBox>> = futures_util::stream::iter(ids)
            .map(|id| {
                let offsets = &offsets;
                async move {
                    let backend = self.action_map.get(&id).copied()?;
                    let (dom_sid, owner, out_of_process) = self.frame_for_action(id);
                    let resp = dom::get_box_model(&self.client, &dom_sid, backend)
                        .await
                        .ok()?;
                    let quad = if resp.model.border.len() >= 8 {
                        &resp.model.border
                    } else {
                        &resp.model.content
                    };
                    let [x1, y1, x2, y2, x3, y3, x4, y4, ..] = quad.as_slice() else {
                        return None;
                    };
                    // A node that lost its box (detached, display:none, or in
                    // a frame that went away) simply gets no mark.
                    let (ox, oy) = if out_of_process {
                        owner
                            .and_then(|owner_backend| offsets.get(&owner_backend).copied())
                            .unwrap_or((0.0, 0.0))
                    } else {
                        (0.0, 0.0)
                    };
                    let xs = [*x1, *x2, *x3, *x4];
                    let ys = [*y1, *y2, *y3, *y4];
                    let min_x = xs.into_iter().fold(f64::INFINITY, f64::min) + ox + page_x;
                    let max_x = xs.into_iter().fold(f64::NEG_INFINITY, f64::max) + ox + page_x;
                    let min_y = ys.into_iter().fold(f64::INFINITY, f64::min) + oy + page_y;
                    let max_y = ys.into_iter().fold(f64::NEG_INFINITY, f64::max) + oy + page_y;
                    let width = max_x - min_x;
                    let height = max_y - min_y;
                    if !width.is_finite() || !height.is_finite() || width < 0.5 || height < 0.5 {
                        return None;
                    }
                    let (role, name) = self
                        .action_labels
                        .get(&id)
                        .cloned()
                        .unwrap_or_else(|| (String::from("element"), String::new()));
                    Some(crate::marks::MarkBox {
                        action_id: id,
                        role,
                        name,
                        x: min_x,
                        y: min_y,
                        width,
                        height,
                    })
                }
            })
            .buffered(MARK_BOX_CONCURRENCY)
            .collect()
            .await;
        // `buffered` keeps the order of the ids, so the marks stay in action
        // id order without a second sort.
        Ok(boxes.into_iter().flatten().collect())
    }

    /// The offsets of the out-of-process frames among the measured actions.
    async fn mark_owner_offsets(&self, ids: &[u32]) -> HashMap<i64, (f64, f64)> {
        let mut owners: Vec<i64> = Vec::new();
        for &id in ids {
            let Some(frame) = self.action_sessions.get(&id) else {
                continue;
            };
            if !frame.out_of_process {
                continue;
            }
            let Some(owner) = frame.owner_backend else {
                continue;
            };
            if !owners.contains(&owner) {
                owners.push(owner);
            }
        }
        let mut offsets = HashMap::new();
        for owner in owners {
            offsets.insert(owner, self.frame_offset(Some(owner)).await);
        }
        offsets
    }

    /// Resolve once pending font loads settle and report the final
    /// `document.fonts.status` (`"loaded"` when nothing is pending).
    ///
    /// Exposed for diagnostics and for tests that assert the faithful-render
    /// wait actually observed a settled `FontFaceSet`.
    pub async fn font_status(&self) -> Result<Value, CoreError> {
        self.driver.await_fonts_ready().await
    }

    /// Restore the session's configured blocklist after a faithful-render lift.
    async fn restore_resource_policy(&self) -> Result<(), CoreError> {
        if self.resource_policy != ResourcePolicy::FullRender {
            self.driver
                .set_resource_policy(self.resource_policy)
                .await?;
            self.faithful_render_restore_needed
                .store(false, std::sync::atomic::Ordering::Release);
        }
        Ok(())
    }

    /// Hold the per-session capture/policy gate and retry a prior deferred
    /// restoration before allowing another operation to use the session.
    pub(super) async fn lock_faithful_render(
        &self,
    ) -> Result<tokio::sync::OwnedMutexGuard<()>, CoreError> {
        let guard = Arc::clone(&self.faithful_render_lock).lock_owned().await;
        if self
            .faithful_render_restore_needed
            .load(std::sync::atomic::Ordering::Acquire)
        {
            self.driver
                .set_resource_policy(self.resource_policy)
                .await?;
            self.faithful_render_restore_needed
                .store(false, std::sync::atomic::Ordering::Release);
        }
        Ok(guard)
    }

    /// Lift policy blocks and wait for the page to be visually ready, so a
    /// screenshot or PDF shows the real page (images and fonts) rather than a
    /// blocklist-degraded one.
    ///
    /// The caller must hold a [`FaithfulRenderGuard`](super::FaithfulRenderGuard)
    /// and call [`Self::restore_resource_policy`] when done. Under
    /// [`ResourcePolicy::FullRender`] nothing is lifted and only the readiness
    /// wait runs.
    ///
    /// Lifting the blocklist is **not** enough on its own: `Network.setBlockedURLs`
    /// only affects future requests, and Chrome never retries a request it
    /// already blocked, so [`Self::reload_blocked_images`] re-issues them.
    async fn prepare_for_faithful_render(
        &self,
        opts: FaithfulRenderOptions,
    ) -> Result<(), CoreError> {
        let needs_lift = self.resource_policy != ResourcePolicy::FullRender;
        if needs_lift {
            self.driver
                .set_blocklist(blocked_patterns_for_screenshot(self.resource_policy))
                .await?;
            self.reload_blocked_images().await?;
            self.reload_blocked_fonts().await?;
        }
        if opts.prepare_lazy_content {
            self.prepare_lazy_content_for_screenshot().await?;
        }
        self.wait_for_visual_ready(opts.timeout_ms).await?;
        Ok(())
    }

    /// Apply viewport, timezone, locale, and/or geolocation emulation overrides.
    ///
    /// A viewport is validated before it is applied: an invalid size, an
    /// out-of-range device scale factor or an oversized capture is refused
    /// with the offending value, never clamped silently.
    ///
    /// After the override the effective viewport is read back from the page,
    /// because the browser may apply something else than what was asked for.
    /// When the read-back fails the requested viewport stands and the
    /// fallback is reported in the log.
    pub async fn emulate(&self, opts: EmulationOptions) -> Result<(), CoreError> {
        if let Some(vp) = opts.viewport {
            validate_viewport(&vp)?;
            emulation::set_device_metrics_override(
                &self.client,
                &self.session_id,
                &emulation::DeviceMetricsParams {
                    width: vp.width,
                    height: vp.height,
                    device_scale_factor: vp.device_scale_factor,
                    mobile: vp.mobile,
                },
            )
            .await?;
            if vp.mobile {
                // A mobile viewport without touch is not a mobile viewport:
                // the page still reports that it can only be used with a
                // mouse. The device metrics override does not turn touch on
                // by itself, so it is turned on here.
                emulation::set_touch_emulation_enabled(&self.client, &self.session_id, true, 1)
                    .await?;
                emulation::set_emit_touch_events_for_mouse(&self.client, &self.session_id, true)
                    .await?;
                let script = crate::session::emulation_overrides::touch_points_script(1);
                if let Err(error) = runtime::evaluate(&self.client, &self.session_id, &script).await
                {
                    tracing::warn!(target: "flashbrowse_core::session", %error, "could not tell the page how many touch points it has");
                }
                // Chrome lays a mobile page out at 980 CSS pixels when the
                // page carries no viewport meta tag, so the size the caller
                // asked for is not the size the page gets. A tag that asks for
                // the device width makes the requested size the real one, and
                // a reset takes it out again.
                const VIEWPORT_META: &str = "(() => { if (document.querySelector('meta[name=viewport]')) return false; const meta = document.createElement('meta'); meta.name = 'viewport'; meta.content = 'width=device-width, initial-scale=1'; meta.setAttribute('data-flashbrowse', 'viewport'); (document.head || document.documentElement).appendChild(meta); return true; })()";
                if let Err(error) =
                    runtime::evaluate(&self.client, &self.session_id, VIEWPORT_META).await
                {
                    tracing::warn!(target: "flashbrowse_core::session", %error, "could not give the page a viewport meta tag");
                }
            }
            match self.effective_viewport().await {
                Ok(effective) => {
                    let same_size = effective.width == vp.width && effective.height == vp.height;
                    let same_scale =
                        (effective.device_scale_factor - vp.device_scale_factor).abs() <= 0.001;
                    if !same_size || !same_scale {
                        tracing::warn!(
                            target: "flashbrowse_core::session",
                            requested_width = vp.width,
                            requested_height = vp.height,
                            requested_device_scale_factor = vp.device_scale_factor,
                            effective_width = effective.width,
                            effective_height = effective.height,
                            effective_device_scale_factor = effective.device_scale_factor,
                            "the browser applied a different viewport than requested"
                        );
                    }
                }
                Err(error) => {
                    tracing::warn!(
                        target: "flashbrowse_core::session",
                        %error,
                        requested_width = vp.width,
                        requested_height = vp.height,
                        requested_device_scale_factor = vp.device_scale_factor,
                        "could not read the effective viewport back; the capture falls back to the requested viewport"
                    );
                }
            }
        }
        if let Some(tz) = opts.timezone {
            // Chrome accepts an unknown timezone and answers with a page
            // that is in the wrong zone, so the value is refused here with
            // the offending value named.
            if !crate::session::is_timezone_id(&tz) {
                return Err(CoreError::NavigationFailed(format!(
                    "'{tz}' is not a timezone the browser knows; use an IANA zone ID such as Asia/Tokyo"
                )));
            }
            emulation::set_timezone_override(&self.client, &self.session_id, &tz).await?;
        }
        if let Some(loc) = opts.locale {
            if !crate::session::is_locale_tag(&loc) {
                return Err(CoreError::NavigationFailed(format!(
                    "'{loc}' is not a locale tag such as en-US"
                )));
            }
            emulation::set_locale_override(&self.client, &self.session_id, &loc).await?;
            // The browser override does not change what the page reports,
            // so the page is told which locale it is in.
            let script = crate::session::emulation_overrides::locale_override_script(&loc);
            if let Err(error) = runtime::evaluate(&self.client, &self.session_id, &script).await {
                tracing::warn!(target: "flashbrowse_core::session", %error, "could not tell the page which locale it is in");
            }
        }
        if let Some(geo) = opts.geolocation {
            emulation::set_geolocation_override(
                &self.client,
                &self.session_id,
                geo.latitude,
                geo.longitude,
                geo.accuracy,
            )
            .await?;
        }
        Ok(())
    }

    /// Clear device metrics, timezone, locale, geolocation, and permission overrides.
    pub async fn reset_emulation(&self) -> Result<(), CoreError> {
        let mut first_err: Option<CoreError> = None;
        let mut remember = |result: Result<(), CdpError>| {
            if let Err(err) = result {
                first_err.get_or_insert(err.into());
            }
        };
        remember(emulation::clear_device_metrics_override(&self.client, &self.session_id).await);
        remember(emulation::set_timezone_override(&self.client, &self.session_id, "").await);
        remember(emulation::set_locale_override(&self.client, &self.session_id, "").await);
        remember(emulation::clear_geolocation_override(&self.client, &self.session_id).await);
        remember(
            emulation::set_touch_emulation_enabled(&self.client, &self.session_id, false, 1).await,
        );
        remember(
            emulation::set_emit_touch_events_for_mouse(&self.client, &self.session_id, false).await,
        );
        // The browser side is only half of the override. The page was told
        // which locale and how many touch points it has, so the page is
        // told to report its own values again.
        let restore = crate::session::emulation_overrides::restore_overrides_script();
        if let Err(error) = runtime::evaluate(&self.client, &self.session_id, &restore).await {
            tracing::warn!(target: "flashbrowse_core::session", %error, "could not give the page its own locale and touch values back");
        }
        // The viewport meta tag a mobile viewport added is taken out, and only
        // the one flashbrowse added.
        const REMOVE_VIEWPORT_META: &str = "(() => { const meta = document.querySelector('meta[name=viewport][data-flashbrowse=viewport]'); if (meta && meta.parentNode) meta.parentNode.removeChild(meta); return true; })()";
        if let Err(error) =
            runtime::evaluate(&self.client, &self.session_id, REMOVE_VIEWPORT_META).await
        {
            tracing::warn!(target: "flashbrowse_core::session", %error, "could not take the viewport meta tag back out");
        }
        remember(
            browser::reset_permissions(&self.client, self.browser_context_id.as_deref()).await,
        );
        // The reset takes every grant away, so the set this session
        // remembers is empty again: a later grant must not bring back the
        // permissions the caller just reset.
        if let Ok(mut granted) = self.granted_permissions.lock() {
            granted.clear();
        }
        match first_err {
            Some(err) => Err(err),
            None => Ok(()),
        }
    }

    /// Grant permissions, one at a time.
    ///
    /// `Browser.grantPermissions` replaces the whole set of an origin, so a
    /// caller that grants one permission turned every permission it never
    /// named into a denial. One `Browser.setPermission` per name leaves the
    /// permissions the caller did not name as the browser had them, and a
    /// permission this session granted before stays granted because nothing
    /// takes it away.
    ///
    /// An empty list adds nothing: it does not deny anything. A caller that
    /// wants no grants at all asks for a reset.
    pub async fn grant_permissions(
        &self,
        origin: Option<&str>,
        permissions: &[String],
    ) -> Result<(), CoreError> {
        if permissions.is_empty() {
            return Ok(());
        }
        // A grant names an origin and `Browser.setPermission` needs one, so
        // the origin of the page is the one the caller means when it names
        // none.
        let target: Option<String> = match origin {
            Some(o) if !o.is_empty() => Some(o.to_string()),
            _ => self.current_origin().await,
        };
        let named = target.as_deref().unwrap_or("every origin");
        // Every name is resolved before anything is granted, so a call that
        // names a permission Chrome cannot set on its own grants nothing
        // instead of leaving the names before it granted.
        let mut descriptors = Vec::with_capacity(permissions.len());
        for name in permissions {
            let Some(descriptor) = browser::permission_descriptor(name) else {
                return Err(CoreError::NavigationFailed(format!(
                    "the permission {name} cannot be granted on Chrome without denying every other permission of {named}, so it is refused; grant a permission Chrome can set on its own instead"
                )));
            };
            descriptors.push(descriptor);
        }
        for descriptor in &descriptors {
            browser::set_permission(
                &self.client,
                descriptor,
                "granted",
                target.as_deref(),
                self.browser_context_id.as_deref(),
            )
            .await?;
        }
        // The record names what this session granted, so a later reset can
        // put every one of them back.
        if let Ok(mut map) = self.granted_permissions.lock() {
            let entry = map.entry(named.to_string()).or_default();
            entry.extend(permissions.iter().cloned());
        }
        Ok(())
    }

    /// The origin of the page, or `None` when the page has none to name.
    ///
    /// A `data:` or `about:blank` document has an opaque origin. A grant for
    /// such a page names no origin, which the browser applies to every
    /// origin, the same way it always did.
    async fn current_origin(&self) -> Option<String> {
        let response = runtime::evaluate(&self.client, &self.session_id, "location.origin")
            .await
            .ok()?;
        let origin = response.result.value.as_ref()?.as_str()?;
        if origin.is_empty() || origin == "null" {
            return None;
        }
        Some(origin.to_string())
    }

    /// Render the current page to PDF bytes via `Page.printToPDF`.
    ///
    /// Uses the same faithful-render preparation as
    /// [`Self::screenshot`]: under `agent-default`/`text-only` the font and
    /// image blocks are lifted, blocked images and fonts are re-requested, and
    /// the export waits for network, image and font readiness before printing.
    /// [`ResourcePolicy::FullRender`] skips the lift and only waits.
    pub async fn print_to_pdf(&self, opts: PdfOptions) -> Result<Vec<u8>, CoreError> {
        self.print_to_pdf_with_options(opts.into()).await
    }

    /// Render the current page to PDF using paper layout and readiness options.
    pub async fn print_to_pdf_with_options(
        &self,
        opts: PdfExportOptions,
    ) -> Result<Vec<u8>, CoreError> {
        flashbrowse_cdp::runtime::run(self.print_to_pdf_inner(opts)).await?
    }

    async fn print_to_pdf_inner(&self, opts: PdfExportOptions) -> Result<Vec<u8>, CoreError> {
        let safe_scale = if opts.scale.is_finite() {
            opts.scale.clamp(0.1, 2.0)
        } else {
            1.0
        };
        let capture_lock = self.lock_faithful_render().await?;
        let restore_on_drop = self.resource_policy != ResourcePolicy::FullRender;
        if restore_on_drop {
            self.faithful_render_restore_needed
                .store(true, std::sync::atomic::Ordering::Release);
        }
        let mut guard = FaithfulRenderGuard {
            client: Arc::clone(&self.client),
            session_id: self.session_id.clone(),
            resource_policy: self.resource_policy,
            restore_needed: Arc::clone(&self.faithful_render_restore_needed),
            capture_lock: Some(capture_lock),
            armed: restore_on_drop,
        };
        let prepare = self
            .prepare_for_faithful_render(FaithfulRenderOptions {
                prepare_lazy_content: opts.prepare_lazy_content,
                timeout_ms: opts.timeout_ms,
            })
            .await;
        if let Err(error) = prepare {
            if let Err(restore_error) = self.restore_resource_policy().await {
                tracing::error!(%error, %restore_error, "could not restore resource policy after PDF preparation failed");
                return Err(CoreError::NavigationFailed(format!(
                    "PDF preparation failed: {error}; resource policy restoration failed: {restore_error}"
                )));
            }
            guard.armed = false;
            return Err(error);
        }
        let print_res = page::print_to_pdf_with_layout(
            &self.client,
            &self.session_id,
            &page::PrintToPdfParamsWithLayout {
                params: page::PrintToPdfParams {
                    landscape: Some(opts.landscape),
                    print_background: Some(opts.print_background),
                    scale: Some(safe_scale),
                    paper_width: Some(opts.paper_width),
                    paper_height: Some(opts.paper_height),
                },
                margin_top: Some(opts.margin_top),
                margin_right: Some(opts.margin_right),
                margin_bottom: Some(opts.margin_bottom),
                margin_left: Some(opts.margin_left),
                prefer_css_page_size: Some(opts.prefer_css_page_size),
            },
        )
        .await;
        self.restore_resource_policy().await?;
        guard.armed = false;
        let resp = print_res?;
        fetch::decode_base64(&resp.data).map_err(CoreError::NavigationFailed)
    }

    /// Convenience wrapper (viewport, default prepare/timeout).
    pub async fn screenshot_viewport(&self) -> Result<String, CoreError> {
        self.screenshot(ScreenshotOptions::default()).await
    }

    /// Re-request images that the network layer blocked during page load.
    ///
    /// `Network.setBlockedURLs` prevents the *request*; it does not prevent
    /// the `<img>` element from existing, and Chrome does not retry a blocked
    /// request on its own. Re-assigning the source issues a fresh request,
    /// which now succeeds because the blocklist has been lifted.
    ///
    /// Images that already loaded are left alone (`complete && naturalWidth`),
    /// so this never re-fetches a working image. Inline `data:` URIs are
    /// never blocked, so they are skipped too.
    async fn reload_blocked_images(&self) -> Result<(), CoreError> {
        // Bounded: a pathological page with thousands of images must not
        // turn one screenshot into thousands of requests.
        const MAX_RETRY: usize = 200;
        let expr = format!(
            r#"(function(){{
      const imgs = Array.from(document.images || []);
      let n = 0;
      for (const img of imgs) {{
        if (n >= {MAX_RETRY}) break;
        if (img.complete && img.naturalWidth > 0) continue; // already loaded
        const src = img.currentSrc || img.src;
        if (!src || src.indexOf('data:') === 0) continue;   // inline data URI
        if (img.srcset) {{
          // Re-trigger the srcset selection rather than pinning one candidate.
          const s = img.srcset;
          img.srcset = '';
          img.srcset = s;
        }} else {{
          img.src = '';
          img.src = src;
        }}
        n++;
      }}
      return n;
    }})()"#
        );
        if let Value::Number(n) = self.driver.evaluate(&expr).await? {
            let count = n.as_u64().unwrap_or(0);
            if count > 0 {
                tracing::debug!(target: "flashbrowse_core::session", count, "re-requested blocked images");
            }
            if count as usize >= MAX_RETRY {
                tracing::warn!(
                    target: "flashbrowse_core::session",
                    cap = MAX_RETRY,
                    "screenshot preparation hit the blocked-image re-request cap; some images may still be missing"
                );
            }
        }
        Ok(())
    }

    /// Re-request webfonts that the network layer blocked during page load.
    ///
    /// The stylesheet is reprocessed through CDP, which can inspect
    /// cross-origin stylesheets without changing signed font URLs. A CSS
    /// stylesheet edit causes Chromium to rebuild its font faces; appending a
    /// query parameter is unsafe because it can invalidate a signed URL.
    async fn reload_blocked_fonts(&self) -> Result<(), CoreError> {
        const INSPECT_STYLESHEET: &str = r#"(function(css, pending) {
          try {
            // Imported stylesheets are reported as separate CDP stylesheets.
            // Remove @import directives only from this detached parser input,
            // so parsing never starts another network request.
            const withoutImports = css.replace(/@import\s+(?:url\([^)]*\)|\"[^\"]*\"|'[^']*'|[^;])+;/gi, '');
            const parsed = new CSSStyleSheet();
            parsed.replaceSync(withoutImports);
            const wanted = new Set(pending.map(x => String(x).replace(/^['\"]|['\"]$/g, '').trim().toLowerCase()));
            const stack = [parsed.cssRules];
            while (stack.length) {
              for (const rule of Array.from(stack.pop())) {
                if (rule.type === CSSRule.FONT_FACE_RULE) {
                  const family = rule.style.getPropertyValue('font-family').replace(/^['\"]|['\"]$/g, '').trim().toLowerCase();
                  if (wanted.has(family)) return true;
                }
                if (rule.cssRules) stack.push(rule.cssRules);
              }
            }
            return false;
          } catch (_) {
            // Keep recovery best-effort for unfamiliar CSS syntax. The family
            // check avoids rewriting unrelated stylesheets in that case.
            const lower = css.toLowerCase();
            return /@font-face/i.test(css) && pending.some(x => lower.includes(String(x).toLowerCase()));
          }
        })"#;

        let pending = self
            .driver
            .evaluate(
                r#"(function(){
                  if (!document.fonts || typeof document.fonts[Symbol.iterator] !== 'function') return [];
                  const families = new Set();
                  for (const face of document.fonts) {
                    if (face.status !== 'loaded') {
                      families.add(String(face.family).replace(/^['\"]|['\"]$/g, '').trim());
                    }
                  }
                  return [...families];
                })()"#,
            )
            .await?;
        let Some(pending) = pending.as_array().filter(|items| !items.is_empty()) else {
            return Ok(());
        };

        let style_sheets = Arc::new(std::sync::Mutex::new(std::collections::BTreeSet::new()));
        let observed_style_sheets = Arc::clone(&style_sheets);
        let _style_sheet_observer = self.client.events().observe_session_events(
            &self.session_id,
            &["CSS.styleSheetAdded"],
            move |_method, params| {
                let Some(style_sheet_id) = params
                    .get("header")
                    .and_then(|header| header.get("styleSheetId"))
                    .and_then(Value::as_str)
                else {
                    return;
                };
                let mut observed = match observed_style_sheets.lock() {
                    Ok(observed) => observed,
                    Err(poisoned) => poisoned.into_inner(),
                };
                observed.insert(style_sheet_id.to_owned());
            },
        );
        // Reset CSS instrumentation so repeated captures receive a fresh
        // inventory, including stylesheets already loaded in this document.
        let _ = flashbrowse_cdp::protocol::css::disable(&self.client, &self.session_id).await;
        dom::enable(&self.client, &self.session_id).await?;
        flashbrowse_cdp::protocol::css::enable(&self.client, &self.session_id).await?;

        // CSS.enable normally emits the inventory before its response, but a
        // page can still produce stylesheet events immediately afterward.
        // Collect until a short quiet window, with a hard cap for pages whose
        // scripts keep adding stylesheets continuously.
        let collection_started = tokio::time::Instant::now();
        let collection_deadline = collection_started
            .checked_add(Duration::from_millis(500))
            .unwrap_or(collection_started);
        let mut last_sheet_count = 0;
        let mut quiet_since = collection_started;
        loop {
            let now = tokio::time::Instant::now();
            let remaining = collection_deadline.saturating_duration_since(now);
            if remaining.is_zero() {
                tracing::debug!(target: "flashbrowse_core::session", "stylesheet inventory collection reached its time limit");
                break;
            }
            tokio::time::sleep(remaining.min(Duration::from_millis(10))).await;
            let current_sheet_count = match style_sheets.lock() {
                Ok(sheets) => sheets.len(),
                Err(poisoned) => poisoned.into_inner().len(),
            };
            if current_sheet_count != last_sheet_count {
                last_sheet_count = current_sheet_count;
                quiet_since = tokio::time::Instant::now();
            } else if tokio::time::Instant::now().saturating_duration_since(quiet_since)
                >= Duration::from_millis(50)
            {
                break;
            }
        }

        // The observer runs synchronously on the CDP reader, so it cannot miss
        // sheets when a page emits more events than the broadcast buffer holds.
        let sheets = match style_sheets.lock() {
            Ok(sheets) => sheets.iter().cloned().collect::<Vec<_>>(),
            Err(poisoned) => poisoned.into_inner().iter().cloned().collect::<Vec<_>>(),
        };

        let pending_json = serde_json::to_string(pending)?;
        let mut retried = 0usize;
        for style_sheet_id in sheets {
            let sheet = match flashbrowse_cdp::protocol::css::get_style_sheet_text(
                &self.client,
                &self.session_id,
                &style_sheet_id,
            )
            .await
            {
                Ok(sheet) => sheet,
                Err(error) => {
                    tracing::debug!(target: "flashbrowse_core::session", %error, "could not inspect stylesheet during font recovery");
                    continue;
                }
            };
            let sheet_json = serde_json::to_string(&sheet.text)?;
            let inspect = [
                INSPECT_STYLESHEET,
                "(",
                &sheet_json,
                ",",
                &pending_json,
                ")",
            ]
            .concat();
            if self.driver.evaluate(&inspect).await? != Value::Bool(true) {
                continue;
            }

            // Toggle only terminal whitespace. It causes Chromium to reparse
            // the stylesheet while preserving its rules and every resource URL.
            let base = sheet.text.trim_end_matches(char::is_whitespace);
            let retry_text = if base.len() == sheet.text.len() {
                format!("{}\n", sheet.text)
            } else {
                base.to_string()
            };
            if retry_text == sheet.text {
                continue;
            }
            match flashbrowse_cdp::protocol::css::set_style_sheet_text(
                &self.client,
                &self.session_id,
                &style_sheet_id,
                &retry_text,
            )
            .await
            {
                Ok(()) => retried = retried.saturating_add(1),
                Err(error) => {
                    tracing::debug!(target: "flashbrowse_core::session", %error, "could not reprocess stylesheet during font recovery")
                }
            }
        }
        if retried > 0 {
            tracing::debug!(target: "flashbrowse_core::session", stylesheets = retried, "reprocessed stylesheets containing blocked fonts");
        }
        Ok(())
    }

    /// Surface lazy-loaded content before a capture.
    ///
    /// The page is scrolled through so that `loading="lazy"` images start
    /// fetching, then the agent's original scroll position is restored. The
    /// restore matters: the agent asked for a picture of what it is currently
    /// looking at, so snapping the viewport back to the top would destroy
    /// that context.
    async fn prepare_lazy_content_for_screenshot(&self) -> Result<(), CoreError> {
        // Remember where the agent was. The value is held here (not on
        // `window`) so nothing is left behind in the page's global scope.
        let saved_y = self
            .driver
            .evaluate("window.scrollY")
            .await?
            .as_f64()
            .ok_or_else(|| {
                CoreError::NavigationFailed("could not read the page scroll position".to_string())
            })?;
        // A cancelled capture drops this future while the page is still
        // scrolling, so the guard puts the agent back where it was.
        let mut guard = LazyScrollGuard {
            client: Arc::clone(&self.client),
            session_id: self.session_id.clone(),
            saved_y,
            armed: true,
        };
        // The scroll yields a frame at every step: an IntersectionObserver
        // callback and the native `loading="lazy"` loader both run on a
        // rendering opportunity, so a loop that scrolls without yielding
        // never brings an image into view for them.
        let script = format!(
            r#"(async function(){{
      const root = document.documentElement;
      if (!root) return true;
      const saved = {saved_y};
      window.__flashbrowseLazyCancel = false;
      const h = Math.max(document.body ? document.body.scrollHeight : 0, root.scrollHeight || 0);
      const step = Math.max(400, window.innerHeight);
      const deadline = Date.now() + 8000;
      // A frame is a rendering opportunity, and a tab that is not visible
      // never gets one, so a timeout moves the scroll on instead of hanging
      // the call, and the deadline stops a very tall page from running past
      // the call budget.
      const frame = () => new Promise((resolve) => {{
        let done = false;
        const finish = () => {{ if (!done) {{ done = true; resolve(); }} }};
        requestAnimationFrame(() => setTimeout(finish, 0));
        setTimeout(finish, 120);
      }});
      try {{
        for (let y = 0; y <= h && Date.now() < deadline; y += step) {{
          if (window.__flashbrowseLazyCancel) break;
          window.scrollTo({{ top: y, left: 0, behavior: 'instant' }});
          await frame();
        }}
        if (!window.__flashbrowseLazyCancel) {{
          window.scrollTo({{ top: h, left: 0, behavior: 'instant' }});
          await frame();
        }}
        return true;
      }} finally {{
        window.scrollTo({{ top: saved, left: 0, behavior: 'instant' }});
        delete window.__flashbrowseLazyCancel;
      }}
    }})()"#
        );
        self.driver.evaluate_awaiting_promise(&script).await?;
        // A page that loads its images lazily assigns the source in an
        // IntersectionObserver callback, which runs after the scroll. The
        // capture has to wait for that callback, or the picture shows the
        // placeholders instead of the images.
        self.wait_for_lazy_sources().await;
        guard.armed = false;
        Ok(())
    }

    /// Wait for the page to assign the sources of its lazy images.
    ///
    /// A page that loads its images lazily sets the source in an
    /// IntersectionObserver callback, which runs after the scroll that
    /// brought the image into view. The callback is asynchronous, so the
    /// capture waits for it: without the wait the picture shows the
    /// placeholder the page had before the observer ran.
    ///
    /// The wait is bounded and reports how much was still missing, so a
    /// page whose observer never fires does not stall the capture.
    async fn wait_for_lazy_sources(&self) {
        let deadline = tokio::time::Instant::now()
            .checked_add(Duration::from_millis(1200))
            .unwrap_or_else(tokio::time::Instant::now);
        loop {
            let pending = self
                .driver
                .evaluate(
                    "(function(){ const imgs = Array.from(document.images || []); return imgs.filter(function(img){ return !img.complete && (img.dataset && img.dataset.src ? true : (!img.currentSrc && !img.src)); }).length; })()",
                )
                .await
                .ok()
                .and_then(|value| value.as_i64())
                .unwrap_or(0);
            if pending <= 0 {
                return;
            }
            if tokio::time::Instant::now() >= deadline {
                tracing::debug!(
                    target: "flashbrowse_core::session",
                    pending,
                    "the page did not assign every lazy image source before the capture"
                );
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    async fn wait_for_visual_ready(&self, timeout_ms: u64) -> Result<(), CoreError> {
        let budget = timeout_ms.clamp(500, SCREENSHOT_PREPARE_MS_MAX);
        let deadline = {
            let now = tokio::time::Instant::now();
            now.checked_add(Duration::from_millis(budget))
                .unwrap_or(now)
        };
        let quiet_ms = 350u64;
        // Fonts are awaited once (not polled): `document.fonts.ready` resolves
        // when the currently-pending loads settle, so a single await is both
        // cheaper and more accurate than re-checking `status` in the loop.
        // A page with no webfonts reports `loaded` immediately.
        //
        // Bounded by the prepare budget, not the 15 s CDP call timeout: a page
        // whose font request hangs must not turn a 500 ms screenshot into a
        // 15 s stall of the (serial) MCP server. On timeout the loop's own
        // deadline decides, so behavior stays best-effort.
        let budget_remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        let fonts_ok = match tokio::time::timeout(budget_remaining, self.driver.await_fonts_ready())
            .await
        {
            Ok(Ok(value)) => value.as_str() == Some("loaded"),
            Ok(Err(error)) => {
                tracing::debug!(target: "flashbrowse_core::session", %error, "font readiness check failed; proceeding");
                false
            }
            Err(_) => {
                tracing::debug!(target: "flashbrowse_core::session", "font readiness wait exceeded the prepare budget");
                false
            }
        };
        loop {
            if tokio::time::Instant::now() >= deadline {
                tracing::warn!(target: "flashbrowse_core::session", "faithful-render prepare deadline reached; capturing best effort");
                break;
            }
            let net_idle = self.net.idle(quiet_ms);
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            let images_ok = match tokio::time::timeout(remaining, self.images_ready()).await {
                Ok(result) => result?,
                Err(_) => {
                    tracing::debug!(target: "flashbrowse_core::session", "image readiness check exceeded the prepare budget");
                    break;
                }
            };
            if net_idle && images_ok && fonts_ok {
                break;
            }
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            tokio::time::sleep(remaining.min(Duration::from_millis(100))).await;
        }
        Ok(())
    }

    /// True when no image is still pending.
    ///
    /// `img.complete` is the readiness signal: it is true once the image has
    /// loaded *or* failed. Requiring `naturalWidth > 0` as well would mean a
    /// permanently broken image (blocked, 404, unsupported format) keeps the
    /// wait loop spinning until the deadline - every screenshot of a page with
    /// one bad image would cost the full timeout.
    async fn images_ready(&self) -> Result<bool, CoreError> {
        let expr = r#"(function(){
      const imgs = Array.from(document.images || []);
      if (imgs.length === 0) return true;
      return imgs.every(function(img){
        if (!img.src) return true;
        return img.complete;
      });
    })()"#;
        self.driver.evaluate(expr).await?.as_bool().ok_or_else(|| {
            CoreError::NavigationFailed("could not check image readiness".to_string())
        })
    }
}
