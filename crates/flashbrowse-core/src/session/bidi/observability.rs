use super::*;
use flashbrowse_cdp::protocol::fetch;

impl BidiSession {
    pub(in crate::session) fn console_entries(&self, level: Option<&str>) -> Vec<ConsoleEntry> {
        let Ok(guard) = self.console_entries.lock() else {
            return Vec::new();
        };
        guard
            .iter()
            .filter(|e| level.is_none_or(|want| e.level.eq_ignore_ascii_case(want)))
            .cloned()
            .collect()
    }

    /// How many console entries the cap dropped.
    pub(in crate::session) fn console_dropped(&self) -> u64 {
        self.console_dropped.lock().map(|count| *count).unwrap_or(0)
    }

    pub(in crate::session) fn clear_console(&self) {
        if let Ok(mut guard) = self.console_entries.lock() {
            guard.clear();
        }
    }

    pub(in crate::session) fn network_entries(&self, failed_only: bool) -> Vec<NetworkEntry> {
        let Ok(guard) = self.network_entries.lock() else {
            return Vec::new();
        };
        guard
            .iter()
            .filter(|e| !failed_only || e.failed)
            .cloned()
            .collect()
    }

    pub(in crate::session) async fn network_response_body(
        &self,
        request_id: &str,
    ) -> Result<String, CoreError> {
        self.capabilities.require(Feature::NetworkBodies)?;
        // A stale request id is an explicit error, not a protocol failure
        // the caller has to decode.
        if let Some(reason) = crate::observability_session::body_fetch_refusal(
            &self.network_entries(false),
            request_id,
        ) {
            return Err(CoreError::NavigationFailed(reason));
        }
        let (body, is_base64) = network::get_data(&self.client, request_id, "response").await?;
        let text = if is_base64 {
            match fetch::decode_base64(&body) {
                Ok(bytes) => String::from_utf8_lossy(&bytes).into_owned(),
                Err(_) => body,
            }
        } else {
            body
        };
        const MAX_BODY_BYTES: usize = 64 * 1024;
        if text.len() > MAX_BODY_BYTES {
            let end = text.floor_char_boundary(MAX_BODY_BYTES);
            Ok(format!(
                "{}...(truncated)",
                text.get(..end).unwrap_or_default()
            ))
        } else {
            Ok(text)
        }
    }

    pub(in crate::session) fn clear_network(&self) {
        if let Ok(mut guard) = self.network_entries.lock() {
            guard.clear();
        }
    }

    pub(in crate::session) async fn set_extra_headers(
        &mut self,
        headers: HashMap<String, String>,
    ) -> Result<(), CoreError> {
        network::set_extra_headers(&self.client, Some(&[self.context_id.as_str()]), &headers)
            .await?;
        self.extra_headers = headers;
        Ok(())
    }

    pub(in crate::session) async fn add_route(&self, rule: RouteRule) -> Result<(), CoreError> {
        crate::session::limits::check_request_size("route body", rule.body.len())?;
        self.intercept.add_route(rule).await
    }

    pub(in crate::session) fn list_routes(&self) -> Vec<RouteRule> {
        self.intercept.list_routes()
    }

    pub(in crate::session) async fn clear_routes(&self) -> Result<(), CoreError> {
        self.intercept.clear_routes().await
    }
}
