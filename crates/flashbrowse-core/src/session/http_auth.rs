//! Answering an HTTP basic auth challenge.
//!
//! A server that asks for basic auth answers with `401` and a
//! `WWW-Authenticate` header, and the browser stops until someone types into
//! its dialog. Nothing can type into it here, so the navigation stalls. The
//! session answers the challenge itself when the caller gave credentials.

use super::*;

/// Open a URL, answering every HTTP auth challenge with these credentials.
///
/// The credentials never leave this call: they are not logged and they are
/// not written to the metrics trail. Chrome answers the challenge over the
/// DevTools protocol; Firefox has no WebDriver BiDi command for it, so it
/// says so instead of stalling.
impl CdpSession {
    pub(in crate::session) async fn open_with_http_auth(
        &mut self,
        url: &str,
        username: &str,
        password: &str,
    ) -> Result<String, CoreError> {
        flashbrowse_cdp::protocol::fetch::enable_with_auth(&self.client, &self.session_id).await?;
        let client = self.client.clone();
        let session_id = self.session_id.clone();
        let username = username.to_string();
        let password = password.to_string();
        let mut challenges = self
            .client
            .events()
            .subscribe_envelopes("Fetch.authRequired");
        // The challenge arrives while the navigation is in flight, so it is
        // answered by a task that lives as long as the client does.
        let _answerer = tokio::spawn(async move {
            while let Ok(envelope) = challenges.recv().await {
                if envelope.session_id.as_deref() != Some(session_id.as_str()) {
                    continue;
                }
                let Some(request_id) = envelope
                    .params
                    .get("requestId")
                    .and_then(serde_json::Value::as_str)
                else {
                    continue;
                };
                if let Err(error) = flashbrowse_cdp::protocol::fetch::continue_with_auth(
                    &client,
                    &session_id,
                    request_id,
                    &username,
                    &password,
                )
                .await
                {
                    tracing::warn!(target: "flashbrowse_core::session", %error, "could not answer an auth challenge");
                }
            }
        });
        self.open(url).await
    }
}

impl BidiSession {
    pub(in crate::session) async fn open_with_http_auth(
        &mut self,
        _url: &str,
        _username: &str,
        _password: &str,
    ) -> Result<String, CoreError> {
        Err(CoreError::UnsupportedOnEngine {
            feature:
                "answering an HTTP auth challenge (Firefox has no WebDriver BiDi command for it)"
                    .to_string(),
        })
    }
}
