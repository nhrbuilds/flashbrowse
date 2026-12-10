use super::*;
use crate::observability_session::{
    body_fetch_refusal, refused_browser_owned_header, refused_header_message,
};

impl CdpSession {
    /// Captured console messages and uncaught page exceptions (bounded to 200 entries).
    pub fn console_entries(&self, level: Option<&str>) -> Vec<ConsoleEntry> {
        self.console.list(level)
    }

    /// How many console entries the cap dropped.
    pub fn console_dropped(&self) -> u64 {
        self.console.dropped()
    }

    /// Clear captured console entries.
    pub fn clear_console(&self) {
        self.console.clear();
    }

    /// Captured network request/response entries (bounded to 200 entries).
    pub fn network_entries(&self, failed_only: bool) -> Vec<NetworkEntry> {
        self.network_log.list(failed_only)
    }

    /// Fetch the response body for a captured `request_id` (capped at 64 KiB text).
    ///
    /// A request id that the session does not know, or one whose response
    /// carries no body the browser still holds, fails with an error that
    /// names the id and points at the network log. The raw protocol error
    /// would not say which id was wrong.
    pub async fn network_response_body(&self, request_id: &str) -> Result<String, CoreError> {
        if let Some(refusal) = body_fetch_refusal(&self.network_log.list(false), request_id) {
            return Err(CoreError::NavigationFailed(refusal));
        }
        let resp = match network::get_response_body(&self.client, &self.session_id, request_id)
            .await
        {
            Ok(resp) => resp,
            Err(error) => {
                // The browser drops the body of a response once the document
                // it belongs to is gone, so a request of an earlier document
                // has no body left to read. That is a sentence for the caller,
                // not a protocol error it has to decode.
                if error
                    .to_string()
                    .contains("No resource with given identifier")
                {
                    return Err(CoreError::NavigationFailed(format!(
                        "the browser no longer holds the body of request {request_id}: it belonged to a document this session has left, so its body cannot be read"
                    )));
                }
                return Err(error.into());
            }
        };
        let text = if resp.base64_encoded {
            match flashbrowse_cdp::protocol::fetch::decode_base64(&resp.body) {
                Ok(bytes) => String::from_utf8_lossy(&bytes).into_owned(),
                Err(_) => resp.body,
            }
        } else {
            resp.body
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

    /// Clear captured network log entries.
    pub fn clear_network(&self) {
        self.network_log.clear();
    }

    /// Set extra HTTP headers sent on every subsequent request in this session.
    ///
    /// A header the browser owns is refused before it is sent: Chrome would
    /// ignore it or reject the request, so a caller must learn that instead
    /// of seeing a header that never reaches the network.
    pub async fn set_extra_headers(
        &mut self,
        headers: HashMap<String, String>,
    ) -> Result<(), CoreError> {
        for name in headers.keys() {
            if let Some(canonical) = refused_browser_owned_header(name) {
                return Err(CoreError::NavigationFailed(refused_header_message(
                    canonical,
                )));
            }
        }
        network::set_extra_http_headers(&self.client, &self.session_id, &headers).await?;
        self.extra_headers = headers;
        Ok(())
    }

    /// Add a lazy `Fetch` route mock or abort rule.
    pub async fn add_route(&self, rule: RouteRule) -> Result<(), CoreError> {
        limits::check_request_size("route body", rule.body.len())?;
        self.routes
            .add_rule(&self.client, &self.session_id, rule)
            .await?;
        Ok(())
    }

    /// List active `Fetch` route rules.
    pub fn list_routes(&self) -> Vec<RouteRule> {
        self.routes.list_rules()
    }

    /// Clear all active `Fetch` route rules and disable `Fetch` interception.
    pub async fn clear_routes(&self) -> Result<(), CoreError> {
        self.routes
            .clear_rules(&self.client, &self.session_id)
            .await?;
        Ok(())
    }
}
