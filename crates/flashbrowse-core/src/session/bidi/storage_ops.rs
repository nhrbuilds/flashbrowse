use super::*;

impl BidiSession {
    pub(in crate::session) async fn export_storage_state(&self) -> Result<Value, CoreError> {
        self.capabilities.require(Feature::StorageState)?;
        let cookies =
            storage::get_cookies(&self.client, self.target_user_context.as_deref()).await?;
        let exported_cookies: Vec<Value> = cookies
            .into_iter()
            .map(|c| {
                let mut obj = serde_json::Map::from_iter([
                    ("name".into(), Value::String(c.name)),
                    ("value".into(), Value::String(c.value.value)),
                    ("domain".into(), Value::String(c.domain)),
                    ("path".into(), Value::String(c.path)),
                    ("httpOnly".into(), Value::Bool(c.http_only)),
                    ("secure".into(), Value::Bool(c.secure)),
                ]);
                if let Some(same_site) = c.same_site {
                    obj.insert("sameSite".into(), Value::String(same_site));
                }
                if let Some(expiry) = c.expiry {
                    obj.insert("expires".into(), serde_json::json!(expiry));
                }
                Value::Object(obj)
            })
            .collect();

        let page_state = self
            .driver
            .evaluate(
                "JSON.stringify({origin: location.origin, localStorage: Object.entries(localStorage).map(([name, value]) => ({name, value}))})",
            )
            .await?;
        let origin_state = page_state
            .as_str()
            .and_then(|encoded| serde_json::from_str::<Value>(encoded).ok())
            .filter(|value| {
                value
                    .get("origin")
                    .and_then(Value::as_str)
                    .is_some_and(|o| o != "null")
            });
        Ok(serde_json::json!({
            "cookies": exported_cookies,
            "origins": origin_state.into_iter().collect::<Vec<_>>(),
        }))
    }

    pub(in crate::session) async fn import_storage_state(
        &mut self,
        state: &Value,
    ) -> Result<String, CoreError> {
        self.capabilities.require(Feature::StorageState)?;
        flashbrowse_bidi::transport::validate_json_depth(state)?;
        let cookies = state
            .get("cookies")
            .and_then(Value::as_array)
            .ok_or_else(|| {
                CoreError::NavigationFailed("storage state must contain a cookies array".into())
            })?;
        let origins = state
            .get("origins")
            .and_then(Value::as_array)
            .ok_or_else(|| {
                CoreError::NavigationFailed("storage state must contain an origins array".into())
            })?;
        for c in cookies {
            let Some(name) = c.get("name").and_then(Value::as_str) else {
                continue;
            };
            let value = c.get("value").and_then(Value::as_str).unwrap_or("");
            let domain = c
                .get("domain")
                .and_then(Value::as_str)
                .unwrap_or("localhost");
            let path = c.get("path").and_then(Value::as_str).unwrap_or("/");
            let http_only = c.get("httpOnly").and_then(Value::as_bool).unwrap_or(false);
            let secure = c.get("secure").and_then(Value::as_bool).unwrap_or(false);
            let mut cookie = serde_json::Map::from_iter([
                ("name".into(), Value::String(name.to_string())),
                (
                    "value".into(),
                    serde_json::json!({ "type": "string", "value": value }),
                ),
                ("domain".into(), Value::String(domain.to_string())),
                ("path".into(), Value::String(path.to_string())),
                ("httpOnly".into(), Value::Bool(http_only)),
                ("secure".into(), Value::Bool(secure)),
            ]);
            if let Some(same_site) = c.get("sameSite").and_then(Value::as_str) {
                let normalized = same_site.to_ascii_lowercase();
                if matches!(normalized.as_str(), "strict" | "lax" | "none" | "default") {
                    cookie.insert("sameSite".into(), Value::String(normalized));
                }
            }
            if let Some(exp) = c.get("expires").and_then(Value::as_f64) {
                if exp > 0.0 {
                    cookie.insert("expiry".into(), serde_json::json!(exp.round() as i64));
                }
            }
            storage::set_cookie(
                &self.client,
                Value::Object(cookie),
                self.target_user_context.as_deref(),
            )
            .await?;
        }

        let encoded_origins = serde_json::to_string(origins)?;
        let preload = format!(
            "() => {{ const states = {encoded_origins}; const state = states.find(item => item.origin === location.origin); if (state && Array.isArray(state.localStorage)) {{ for (const item of state.localStorage) localStorage.setItem(item.name, item.value); }} }}"
        );
        script::add_preload_script(&self.client, &preload, Some(&[self.context_id.as_str()]))
            .await?;
        let current_url = if self.url.is_empty() {
            "about:blank".to_string()
        } else {
            self.url.clone()
        };
        let tree = self.open(&current_url).await?;
        let ready_script = crate::session::storage::local_storage_import_ready_script(origins)?;
        let driver = self.driver.clone();
        crate::session::storage::wait_for_local_storage_import_ready(|| {
            let driver = driver.clone();
            let ready_script = ready_script.clone();
            async move {
                let value = driver.evaluate(&ready_script).await?;
                Ok(value.as_bool() == Some(true))
            }
        })
        .await?;
        Ok(tree)
    }

    pub(in crate::session) async fn upload_files(
        &mut self,
        action_id: u32,
        files: &[PathBuf],
    ) -> Result<String, CoreError> {
        self.capabilities.require(Feature::FileUpload)?;
        if files.is_empty() {
            return Err(CoreError::NavigationFailed(
                "upload requires at least one file".into(),
            ));
        }
        let backend = *self
            .action_map
            .get(&action_id)
            .ok_or(CoreError::ActionNotFound(action_id))?;

        let target = self.driver.action_target(backend)?;
        let check = self
            .driver
            .call_backend_function(
                backend,
                "function(el) { return Boolean(el && el.tagName === 'INPUT' && el.type === 'file'); }",
                vec![],
            )
            .await?
            .value;
        if check.as_bool() != Some(true) {
            return Err(CoreError::NavigationFailed(format!(
                "action [{action_id}] is not a file input"
            )));
        }

        let mut canonical_files = Vec::with_capacity(files.len());
        for file in files {
            let canonical = std::fs::canonicalize(file).map_err(|error| {
                CoreError::NavigationFailed(format!(
                    "cannot access upload file {}: {error}",
                    file.display()
                ))
            })?;
            if !canonical.is_file() {
                return Err(CoreError::NavigationFailed(format!(
                    "upload path is not a file: {}",
                    canonical.display()
                )));
            }
            canonical_files.push(canonical.to_string_lossy().into_owned());
        }
        input::set_files(
            &self.client,
            &target.context_id,
            &target.shared_id,
            &canonical_files,
        )
        .await?;
        self.rebuild_tree().await
    }

    /// Whether this engine reports the downloads a page started.
    ///
    /// A gated engine answers with the directory the browser writes to, so a
    /// caller knows where the file is even though nothing reports it.
    pub(in crate::session) fn require_download_tracking(&self) -> Result<(), CoreError> {
        if self.capabilities.supports(Feature::DownloadTracking) {
            return Ok(());
        }
        let reason = if self.ladybird.is_some() {
            format!(
                "Ladybird emits no browsingContext.downloadWillBegin or downloadEnd event and does not implement browser.setDownloadBehavior; the browser writes downloads to {}",
                self.download_dir.display()
            )
        } else {
            "Ladybird emits no browsingContext.downloadWillBegin or downloadEnd event and does not implement browser.setDownloadBehavior; the browser writes downloads to its own download directory (XDG_DOWNLOAD_DIR, or ~/Downloads)".to_string()
        };
        Err(self
            .capabilities
            .refusal_because(Feature::DownloadTracking, &reason))
    }

    pub(in crate::session) fn downloads(&self) -> Vec<DownloadInfo> {
        let mut result = self
            .downloads
            .lock()
            .map(|downloads| downloads.values().cloned().collect::<Vec<_>>())
            .unwrap_or_default();
        result.sort_by(|left, right| left.guid.cmp(&right.guid));
        result
    }

    pub(in crate::session) fn download_dir(&self) -> &std::path::Path {
        &self.download_dir
    }
}
