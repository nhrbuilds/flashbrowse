use super::*;
use crate::session::capture::{parse_effective_viewport, EffectiveViewport};
use flashbrowse_cdp::protocol::{fetch, page};

impl BidiSession {
    pub(in crate::session) async fn wait_for_capture_restoration(&self) -> Result<(), CoreError> {
        let _guard = self.lock_faithful_render().await?;
        Ok(())
    }

    /// Extract Markdown together with how much of the page text it carries.
    ///
    /// See [`CdpSession::extract_markdown_document`] for why the coverage
    /// matters.
    pub(in crate::session) async fn extract_markdown_document(
        &self,
    ) -> Result<MarkdownDocument, CoreError> {
        match self.driver.evaluate(EXTRACT_SCRIPT).await? {
            Value::String(s) => Ok(MarkdownDocument {
                markdown: s,
                coverage: Coverage::default(),
                ..Default::default()
            }),
            Value::Object(obj) => {
                let coverage = obj
                    .get("stats")
                    .and_then(|stats| serde_json::from_value::<Coverage>(stats.clone()).ok())
                    .unwrap_or_default();
                let stats = obj
                    .get("stats")
                    .and_then(|stats| serde_json::from_value::<ExtractionStats>(stats.clone()).ok())
                    .unwrap_or_default();
                let markdown = match obj.get("markdown") {
                    Some(Value::String(md)) => md.clone(),
                    _ => serde_json::to_string(&Value::Object(obj))?,
                };
                Ok(MarkdownDocument {
                    markdown,
                    coverage,
                    stats,
                })
            }
            Value::Null => Ok(MarkdownDocument::default()),
            other => Ok(MarkdownDocument {
                markdown: other.to_string(),
                coverage: Coverage::default(),
                ..Default::default()
            }),
        }
    }

    pub(in crate::session) async fn screenshot(
        &self,
        opts: ScreenshotOptions,
    ) -> Result<String, CoreError> {
        let (png, _) = self.capture_png(opts).await?;
        Ok(png)
    }

    /// Capture a screenshot and draw a numbered tag for every action ID that
    /// intersects the captured region.
    ///
    /// The labels are composited after capture, so the page is never mutated.
    pub(in crate::session) async fn screenshot_marked(
        &self,
        opts: ScreenshotOptions,
    ) -> Result<crate::marks::MarkedScreenshot, CoreError> {
        let transform_opts = opts.clone();
        let known = self.action_map.len();
        let (png, clip) = self.capture_png(opts).await?;
        let marks = self.collect_mark_boxes().await?;
        let transform = self.mark_transform(&transform_opts, clip.as_ref()).await?;
        let mut marked =
            crate::marks::composite(&png, &marks, transform).map_err(CoreError::MarksFailed)?;
        // Counted from what the picture carries, not from what was offered:
        // an action ID with no rectangle, or with a rectangle outside this
        // capture, is not marked either, and the caller has to hear about it.
        marked.omitted = crate::marks::omitted_ids(known, marked.marks.len());
        Ok(marked)
    }

    /// Capture the PNG and report the clip that produced it.
    async fn capture_png(
        &self,
        opts: ScreenshotOptions,
    ) -> Result<(String, Option<page::Viewport>), CoreError> {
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
        let mut guard = BidiFaithfulRenderGuard {
            intercept: self.intercept.clone(),
            resource_policy: self.resource_policy,
            restore_needed: Arc::clone(&self.faithful_render_restore_needed),
            capture_lock: Some(capture_lock),
            armed: restore_on_drop,
        };
        let prepare = self
            .prepare_for_faithful_render(
                opts.prepare_lazy_content && opts.action_id.is_none(),
                opts.timeout_ms,
            )
            .await;
        if let Err(error) = prepare {
            if let Err(restore_error) = self.restore_resource_policy().await {
                return Err(CoreError::NavigationFailed(format!(
                    "screenshot preparation failed: {error}; resource policy restoration failed: {restore_error}"
                )));
            }
            guard.armed = false;
            return Err(error);
        }

        let clip = if let Some(action_id) = opts.action_id {
            let backend = *self
                .action_map
                .get(&action_id)
                .ok_or(CoreError::ActionNotFound(action_id))?;
            // BiDi clips are viewport relative and must intersect the visible
            // viewport, so this path scrolls the element into view first.
            let (_, _, left, top, width, height) = self
                .resolve_backend_rect(backend)
                .await
                .map_err(|_| CoreError::NoBoxModel(action_id))?;
            Some(page::Viewport {
                x: left.max(0.0),
                y: top.max(0.0),
                width: width.max(1.0),
                height: height.max(1.0),
                scale: 1.0,
            })
        } else {
            None
        };

        // The pixel limit is checked before the capture is asked for, so an
        // oversized capture is refused instead of being decoded.
        self.check_capture_budget(clip.as_ref(), opts.full_page && clip.is_none())
            .await?;
        let full_page = opts.full_page && clip.is_none();
        // A page that is too tall for the browser refuses the full page
        // capture. The viewport capture always works, so the caller gets a
        // picture of what is on screen instead of nothing at all.
        let (capture_res, fell_back) = match self
            .driver
            .capture_screenshot_clipped(full_page, clip.clone())
            .await
        {
            Ok(png) => (Ok(png), false),
            Err(error) if full_page => {
                tracing::warn!(
                    target: "flashbrowse_core::session",
                    %error,
                    "the browser refused the full page capture; falling back to the viewport"
                );
                let png = self.driver.capture_screenshot_clipped(false, None).await;
                (png, true)
            }
            Err(error) => (Err(error), false),
        };
        self.restore_resource_policy().await?;
        guard.armed = false;
        let png = capture_res?;
        // The clip is the geometry the capture used. A fallback capture
        // shows the viewport, so it has no document clip.
        let clip = if fell_back { None } else { clip };
        Ok((png, clip))
    }

    /// The viewport the browser actually applied, read back from the page.
    ///
    /// The page is the only authority, so the capture geometry follows what
    /// the page reports rather than what was requested.
    pub(in crate::session) async fn effective_viewport(
        &self,
    ) -> Result<EffectiveViewport, CoreError> {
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
    /// The geometry comes from the page, so a clamped viewport cannot slip an
    /// oversized capture through. The element clip is checked as well: a clip
    /// of a very large element is the easiest way past the limit.
    async fn check_capture_budget(
        &self,
        clip: Option<&page::Viewport>,
        full_page: bool,
    ) -> Result<(), CoreError> {
        if full_page {
            // A full page capture is as large as the document, and the page
            // does not report its size before the capture.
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
        let limit = super::super::capture::max_capture_pixels();
        if pixels > limit {
            return Err(CoreError::NavigationFailed(format!(
                "capture refused: a {width}x{height} capture at device scale factor {device_scale_factor} is {pixels:.0} pixels, above the {limit:.0} pixel limit; capture a smaller viewport or an element clip"
            )));
        }
        Ok(())
    }
    /// Offset of the viewport inside the document, in CSS pixels.
    async fn visual_viewport_offset(&self) -> Result<(f64, f64), CoreError> {
        let value = self
            .driver
            .evaluate("({ x: window.scrollX || 0, y: window.scrollY || 0 })")
            .await?;
        let x = value.get("x").and_then(Value::as_f64).unwrap_or(0.0);
        let y = value.get("y").and_then(Value::as_f64).unwrap_or(0.0);
        Ok((x, y))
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
        let (page_x, page_y) = self.visual_viewport_offset().await?;
        let (origin_x, origin_y, scale) = match clip {
            // A BiDi clip box is viewport relative, so its document origin is
            // the box plus the current scroll offset.
            Some(viewport) => (
                viewport.x + page_x,
                viewport.y + page_y,
                ratio * viewport.scale,
            ),
            None if opts.full_page => (0.0, 0.0, ratio),
            None => (page_x, page_y, ratio),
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
    /// in the captured picture.
    ///
    /// An ID this returns no box for is not lost: the caller counts the IDs
    /// the compositor did not draw, so the capture reports every one of them.
    async fn collect_mark_boxes(&self) -> Result<Vec<crate::marks::MarkBox>, CoreError> {
        let (page_x, page_y) = self.visual_viewport_offset().await?;
        let mut ids: Vec<u32> = self.action_map.keys().copied().collect();
        ids.sort_unstable();
        ids.truncate(crate::marks::MAX_MARK_BOXES);
        let backends: Vec<i64> = ids
            .iter()
            .filter_map(|id| self.action_map.get(id).copied())
            .collect();
        // One round trip per browsing context for the whole set of boxes.
        let rects = self.driver.resolve_backend_rects_batch(&backends).await;
        let mut out = Vec::with_capacity(ids.len());
        for id in ids {
            let Some(backend) = self.action_map.get(&id).copied() else {
                continue;
            };
            let Some(&(left, top, width, height)) = rects.get(&backend) else {
                continue;
            };
            if !width.is_finite() || !height.is_finite() || width < 0.5 || height < 0.5 {
                continue;
            }
            let (role, name) = self
                .action_labels
                .get(&id)
                .cloned()
                .unwrap_or_else(|| (String::from("element"), String::new()));
            out.push(crate::marks::MarkBox {
                action_id: id,
                role,
                name,
                x: left + page_x,
                y: top + page_y,
                width,
                height,
            });
        }
        Ok(out)
    }

    pub(in crate::session) async fn screenshot_viewport(&self) -> Result<String, CoreError> {
        self.screenshot(ScreenshotOptions::default()).await
    }

    pub(in crate::session) async fn font_status(&self) -> Result<Value, CoreError> {
        self.driver.await_fonts_ready().await
    }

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

    async fn prepare_for_faithful_render(
        &self,
        prepare_lazy_content: bool,
        timeout_ms: u64,
    ) -> Result<(), CoreError> {
        let needs_lift = self.resource_policy != ResourcePolicy::FullRender;
        if needs_lift {
            self.driver
                .set_blocklist(blocked_patterns_for_screenshot(self.resource_policy))
                .await?;
            self.reload_blocked_images().await?;
            self.reload_blocked_fonts().await?;
        }
        if prepare_lazy_content {
            self.prepare_lazy_content_for_screenshot().await?;
        }
        self.wait_for_visual_ready(timeout_ms).await?;
        Ok(())
    }

    async fn reload_blocked_images(&self) -> Result<(), CoreError> {
        const MAX_RETRY: usize = 200;
        let expr = format!(
            r#"(function(){{
      const imgs = Array.from(document.images || []);
      let n = 0;
      for (const img of imgs) {{
        if (n >= {MAX_RETRY}) break;
        if (img.complete && img.naturalWidth > 0) continue;
        const src = img.currentSrc || img.src;
        if (!src || src.indexOf('data:') === 0) continue;
        if (img.srcset) {{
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
        let _ = self.driver.evaluate(&expr).await?;
        Ok(())
    }

    async fn reload_blocked_fonts(&self) -> Result<(), CoreError> {
        let _ = self
            .driver
            .evaluate_awaiting_promise(
                r#"(async () => {
                  if (!document.fonts || typeof document.fonts[Symbol.iterator] !== 'function') return 0;
                  let count = 0;
                  for (const face of document.fonts) {
                    if (face.status !== 'loaded') {
                      count++;
                      try { await face.load(); } catch (_) {}
                    }
                  }
                  return count;
                })()"#,
            )
            .await;
        Ok(())
    }

    async fn prepare_lazy_content_for_screenshot(&self) -> Result<(), CoreError> {
        let saved_y = self
            .driver
            .evaluate("window.scrollY")
            .await?
            .as_f64()
            .ok_or_else(|| {
                CoreError::NavigationFailed("could not read the page scroll position".to_string())
            })?;
        // The scroll yields a frame at every step: an IntersectionObserver
        // callback and the native `loading="lazy"` loader both run on a
        // rendering opportunity, so a loop that scrolls without yielding
        // never brings an image into view for them.
        let script = format!(
            r#"(async function(){{
      const root = document.documentElement;
      if (!root) return true;
      const saved = {saved_y};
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
          window.scrollTo({{ top: y, left: 0, behavior: 'instant' }});
          await frame();
        }}
        window.scrollTo({{ top: h, left: 0, behavior: 'instant' }});
        await frame();
        return true;
      }} finally {{
        window.scrollTo({{ top: saved, left: 0, behavior: 'instant' }});
      }}
    }})()"#
        );
        self.driver.evaluate_awaiting_promise(&script).await?;
        // A page that loads its images lazily assigns the source in an
        // IntersectionObserver callback, which runs after the scroll. The
        // capture has to wait for that callback, or the picture shows the
        // placeholders instead of the images.
        self.wait_for_lazy_sources().await;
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
        let budget_remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        let fonts_ok =
            match tokio::time::timeout(budget_remaining, self.driver.await_fonts_ready()).await {
                Ok(Ok(value)) => value.as_str() == Some("loaded"),
                _ => false,
            };
        loop {
            if tokio::time::Instant::now() >= deadline {
                break;
            }
            let net_idle = self.net.idle(quiet_ms);
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            let images_ok = match tokio::time::timeout(remaining, self.images_ready()).await {
                Ok(result) => result?,
                Err(_) => break,
            };
            if net_idle && images_ok && fonts_ok {
                break;
            }
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            tokio::time::sleep(remaining.min(Duration::from_millis(100))).await;
        }
        Ok(())
    }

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

    pub(in crate::session) async fn emulate(
        &self,
        opts: EmulationOptions,
    ) -> Result<(), CoreError> {
        if let Some(vp) = opts.viewport {
            // The same validation the Chrome path applies: an invalid size,
            // an out-of-range device scale factor or an oversized capture is
            // refused with the offending value, never clamped silently.
            super::super::capture::validate_viewport(&vp)?;
            let w = u32::try_from(vp.width.max(1)).unwrap_or(1280);
            let h = u32::try_from(vp.height.max(1)).unwrap_or(800);
            browsing_context::set_viewport(
                &self.client,
                &self.context_id,
                Some((w, h)),
                Some(vp.device_scale_factor),
            )
            .await?;
        }
        if let Some(tz) = opts.timezone {
            self.capabilities.require(Feature::EmulateTimezone)?;
            // The browser accepts an unknown zone and answers with a page in
            // the wrong zone, so the value is refused here with the
            // offending value named.
            if !crate::session::is_timezone_id(&tz) {
                return Err(CoreError::NavigationFailed(format!(
                    "'{tz}' is not a timezone the browser knows; use an IANA zone ID such as Asia/Tokyo"
                )));
            }
            let tz_opt = (!tz.is_empty()).then_some(tz.as_str());
            emulation::set_timezone_override(&self.client, &self.context_id, tz_opt).await?;
        }
        if let Some(loc) = opts.locale {
            self.capabilities.require(Feature::EmulateLocale)?;
            if !crate::session::is_locale_tag(&loc) {
                return Err(CoreError::NavigationFailed(format!(
                    "'{loc}' is not a locale tag such as en-US"
                )));
            }
            let loc_opt = (!loc.is_empty()).then_some(loc.as_str());
            emulation::set_locale_override(&self.client, &self.context_id, loc_opt).await?;
        }
        if let Some(geo) = opts.geolocation {
            self.capabilities.require(Feature::EmulateGeolocation)?;
            emulation::set_geolocation_override(
                &self.client,
                &self.context_id,
                Some((geo.latitude, geo.longitude, geo.accuracy)),
            )
            .await?;
        }
        Ok(())
    }

    pub(in crate::session) async fn reset_emulation(&self) -> Result<(), CoreError> {
        let mut first_err: Option<CoreError> = None;
        let mut remember = |result: Result<(), flashbrowse_bidi::BidiError>| {
            if let Err(err) = result {
                first_err.get_or_insert(err.into());
            }
        };
        remember(browsing_context::set_viewport(&self.client, &self.context_id, None, None).await);
        // A command an engine does not implement is not sent: the reset
        // clears what this engine can carry and says nothing about the rest.
        if self.capabilities.supports(Feature::EmulateTimezone) {
            remember(emulation::set_timezone_override(&self.client, &self.context_id, None).await);
        }
        if self.capabilities.supports(Feature::EmulateLocale) {
            remember(emulation::set_locale_override(&self.client, &self.context_id, None).await);
        }
        if self.capabilities.supports(Feature::EmulateGeolocation) {
            remember(
                emulation::set_geolocation_override(&self.client, &self.context_id, None).await,
            );
        }
        // The page was told which locale it is in, so it is told to report
        // its own value again.
        let restore = crate::session::emulation_overrides::restore_overrides_script();
        if let Err(error) = self.driver.evaluate(&restore).await {
            tracing::warn!(target: "flashbrowse_core::session", %error, "could not give the page its own locale back");
        }
        // The browser has no command that clears every grant, so every
        // permission this session granted is set back to `prompt`. A reset
        // that left a grant behind would leave the page with a permission the
        // caller asked to take away, which is what the Chrome path refuses to
        // do as well.
        let granted: Vec<(String, String)> = match self.granted_permissions.lock() {
            Ok(mut map) => std::mem::take(&mut *map)
                .into_iter()
                .flat_map(|(origin, names)| {
                    names
                        .into_iter()
                        .map(move |name| (origin.clone(), name))
                        .collect::<Vec<_>>()
                })
                .collect(),
            Err(_) => Vec::new(),
        };
        for (origin, name) in granted {
            if !self.capabilities.supports(Feature::Permissions) {
                break;
            }
            remember(
                permissions::set_permission(
                    &self.client,
                    &name,
                    "prompt",
                    &origin,
                    self.target_user_context.as_deref(),
                )
                .await,
            );
        }
        match first_err {
            Some(err) => Err(err),
            None => Ok(()),
        }
    }

    pub(in crate::session) async fn grant_permissions(
        &self,
        origin: Option<&str>,
        permission_names: &[String],
    ) -> Result<(), CoreError> {
        self.capabilities.require(Feature::Permissions)?;
        let target_origin = match origin {
            Some(o) if !o.is_empty() => o.to_string(),
            _ => {
                let eval = self
                    .driver
                    .evaluate("location.origin")
                    .await
                    .ok()
                    .and_then(|v| v.as_str().map(str::to_string))
                    .unwrap_or_else(|| self.url.clone());
                eval
            }
        };
        for name in permission_names {
            let mapped = match name.as_str() {
                "clipboardReadWrite" => "clipboard-read",
                other => other,
            };
            permissions::set_permission(
                &self.client,
                mapped,
                "granted",
                &target_origin,
                self.target_user_context.as_deref(),
            )
            .await?;
        }
        // WebDriver BiDi sets one permission at a time, so a grant adds to
        // the set instead of replacing it. The names the browser knows are
        // recorded, because a reset has to name them to take them away.
        if !permission_names.is_empty() {
            if let Ok(mut map) = self.granted_permissions.lock() {
                let entry = map.entry(target_origin.clone()).or_default();
                for name in permission_names {
                    entry.insert(match name.as_str() {
                        "clipboardReadWrite" => "clipboard-read".to_string(),
                        other => other.to_string(),
                    });
                }
            }
        }
        Ok(())
    }

    pub(in crate::session) async fn print_to_pdf(
        &self,
        opts: PdfOptions,
    ) -> Result<Vec<u8>, CoreError> {
        self.print_to_pdf_with_options(opts.into()).await
    }

    pub(in crate::session) async fn print_to_pdf_with_options(
        &self,
        opts: PdfExportOptions,
    ) -> Result<Vec<u8>, CoreError> {
        self.capabilities.require(Feature::Pdf)?;
        const CM_PER_INCH: f64 = 2.54;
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
        let mut guard = BidiFaithfulRenderGuard {
            intercept: self.intercept.clone(),
            resource_policy: self.resource_policy,
            restore_needed: Arc::clone(&self.faithful_render_restore_needed),
            capture_lock: Some(capture_lock),
            armed: restore_on_drop,
        };
        let prepare = self
            .prepare_for_faithful_render(opts.prepare_lazy_content, opts.timeout_ms)
            .await;
        if let Err(error) = prepare {
            if let Err(restore_error) = self.restore_resource_policy().await {
                return Err(CoreError::NavigationFailed(format!(
                    "PDF preparation failed: {error}; resource policy restoration failed: {restore_error}"
                )));
            }
            guard.armed = false;
            return Err(error);
        }

        let print_res = browsing_context::print(
            &self.client,
            &self.context_id,
            &browsing_context::PrintOptions {
                landscape: opts.landscape,
                background: opts.print_background,
                scale: safe_scale,
                page_width_cm: opts.paper_width * CM_PER_INCH,
                page_height_cm: opts.paper_height * CM_PER_INCH,
                margin_top_cm: opts.margin_top * CM_PER_INCH,
                margin_right_cm: opts.margin_right * CM_PER_INCH,
                margin_bottom_cm: opts.margin_bottom * CM_PER_INCH,
                margin_left_cm: opts.margin_left * CM_PER_INCH,
                shrink_to_fit: opts.prefer_css_page_size,
            },
        )
        .await;
        self.restore_resource_policy().await?;
        guard.armed = false;
        let data = print_res?;
        fetch::decode_base64(&data).map_err(CoreError::NavigationFailed)
    }
}
