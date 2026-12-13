//! Answering an HTTP basic auth challenge.
//!
//! A server that asks for basic auth answers with `401` and a
//! `WWW-Authenticate` header, and the browser stops until someone types into
//! its dialog. Nothing can type into it here, so the navigation stalls. The
//! session answers the challenge itself when the caller gave credentials.

use std::collections::HashMap;
use std::sync::atomic::AtomicUsize;
use std::sync::Arc;

use super::*;

/// How many challenges one request may receive when the scheme is not Basic.
///
/// A Digest nonce refresh asks again once and an NTLM handshake asks a few
/// times, so four answers cover both. The bound is what stops a server that
/// keeps asking from looping; without it the count ran to 31 and Chrome gave
/// up with a retry limit error that named neither the request nor the
/// credentials.
const NON_BASIC_CHALLENGE_BOUND: u32 = 4;

/// Open a URL, answering the HTTP auth challenges that belong to it.
///
/// Only a challenge Chrome reports as coming from the server, and only one
/// whose origin is the origin of `url`, is answered. That is the protocol-level
/// rule, not a rule about which entry point asked: a navigation to another
/// origin never receives these credentials, including a plain `open` that
/// carries none and a subresource that belongs to a different site. A challenge
/// reported as coming from a proxy is left unanswered, because the proxy is a
/// different recipient and these credentials belong to the page's origin.
///
/// A challenge is answered once per request under `Basic`, because a second one
/// is the server refusing the credentials rather than a new step. Any other
/// scheme is answered up to `NON_BASIC_CHALLENGE_BOUND` times for the same
/// request, which is what a Digest nonce refresh and an NTLM handshake need.
///
/// The credentials are held by the answering task for the life of the session,
/// are sent only to that origin, and are never logged. The next
/// `open_with_http_auth` replaces them and the shutdown stops them. A later
/// plain `open` of the same origin is still answered with them, which is what
/// keeps a reload and a late subresource of that origin working.
///
/// Chrome answers the challenge over the DevTools protocol; Firefox has no
/// WebDriver BiDi command for it, so it says so instead of stalling.
impl CdpSession {
    pub(in crate::session) async fn open_with_http_auth(
        &mut self,
        url: &str,
        username: &str,
        password: &str,
    ) -> Result<String, CoreError> {
        if let Some(previous) = self.http_auth_answerer.take() {
            previous.abort();
        }
        flashbrowse_cdp::protocol::fetch::enable_with_auth(&self.client, &self.session_id).await?;
        let client = self.client.clone();
        let session_id = self.session_id.clone();
        let username = username.to_string();
        let password = password.to_string();
        let target_origin = origin_of(url);
        let mut challenges = self
            .client
            .events()
            .subscribe_envelopes("Fetch.authRequired");
        // A request that is challenged again after it was answered means the
        // credentials were refused, unless the scheme is one that really does
        // ask again. The count is what the caller is told.
        let refusals = Arc::new(AtomicUsize::new(0));
        let refusals_task = refusals.clone();
        // The challenge arrives while the navigation is in flight, so it is
        // answered by a task that is aborted by the next auth call and by the
        // shutdown.
        let answerer = tokio::spawn(async move {
            let mut answered: HashMap<(String, String), u32> = HashMap::new();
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
                let Some(challenge) = envelope.params.get("authChallenge") else {
                    continue;
                };
                if challenge.get("source").and_then(serde_json::Value::as_str) != Some("Server") {
                    continue;
                }
                let Some(challenge_origin) =
                    challenge.get("origin").and_then(serde_json::Value::as_str)
                else {
                    continue;
                };
                let matches_target = match (&target_origin, origin_of(challenge_origin)) {
                    (Some(target), Some(origin)) => *target == origin,
                    _ => false,
                };
                if !matches_target {
                    continue;
                }
                let scheme = challenge
                    .get("scheme")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or_default()
                    .to_ascii_lowercase();
                let key = (request_id.to_string(), scheme.clone());
                let seen = answered.entry(key).or_insert(0);
                *seen = seen.saturating_add(1);
                let seen = *seen;
                if answers_challenge(&scheme, seen) {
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
                } else {
                    refusals_task.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    let _ = flashbrowse_cdp::protocol::fetch::cancel_auth(
                        &client,
                        &session_id,
                        request_id,
                    )
                    .await;
                }
            }
        });
        self.http_auth_answerer = Some(answerer);
        let opened = self.open(url).await;
        let refused = refusals.load(std::sync::atomic::Ordering::SeqCst);
        if refused > 0 {
            // The navigation failure is a consequence of the refusal, so the
            // refusal is what the caller is told.
            return Err(CoreError::HttpAuthRefused { refusals: refused });
        }
        opened
    }
}

/// Whether this challenge is answered rather than refused.
///
/// `Basic` asks once per request and a second ask is a refusal. Every other
/// scheme may ask again as part of its own exchange, so it is answered until
/// the bound.
fn answers_challenge(scheme: &str, seen: u32) -> bool {
    if scheme == "basic" {
        seen == 1
    } else {
        seen <= NON_BASIC_CHALLENGE_BOUND
    }
}

/// The scheme, host and port of a URL, lowercased, with a default port dropped.
///
/// Chrome reports a challenge's origin in this shape, with the default port
/// dropped too, so comparing the two normalized strings is an origin
/// comparison rather than a string comparison of whatever the caller typed.
fn origin_of(value: &str) -> Option<String> {
    let parsed = url::Url::parse(value).ok()?;
    let scheme = parsed.scheme().to_ascii_lowercase();
    let host = parsed.host_str()?.to_ascii_lowercase();
    match parsed.port_or_known_default() {
        Some(port) if !is_default_port(&scheme, port) => Some(format!("{scheme}://{host}:{port}")),
        _ => Some(format!("{scheme}://{host}")),
    }
}

fn is_default_port(scheme: &str, port: u16) -> bool {
    (scheme == "http" && port == 80) || (scheme == "https" && port == 443)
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

#[cfg(test)]
mod tests {
    use super::{answers_challenge, origin_of, NON_BASIC_CHALLENGE_BOUND};

    #[test]
    fn a_second_basic_challenge_is_a_refusal() {
        assert!(answers_challenge("basic", 1));
        assert!(!answers_challenge("basic", 2));
        assert!(!answers_challenge("basic", 3));
    }

    #[test]
    fn another_scheme_may_ask_again_up_to_the_bound() {
        assert!(answers_challenge("digest", 1));
        assert!(answers_challenge("digest", 2));
        assert!(answers_challenge("ntlm", 3));
        assert!(answers_challenge("ntlm", NON_BASIC_CHALLENGE_BOUND));
        assert!(!answers_challenge("ntlm", NON_BASIC_CHALLENGE_BOUND + 1));
    }

    #[test]
    fn an_origin_drops_the_default_port_and_the_path() {
        assert_eq!(
            origin_of("https://Example.com:443/a/b?c=d").as_deref(),
            Some("https://example.com")
        );
        assert_eq!(
            origin_of("http://example.com:80/").as_deref(),
            Some("http://example.com")
        );
        assert_eq!(
            origin_of("http://127.0.0.1:8099/index.html").as_deref(),
            Some("http://127.0.0.1:8099")
        );
        assert_eq!(
            origin_of("http://example.com:8080").as_deref(),
            Some("http://example.com:8080")
        );
    }

    #[test]
    fn a_different_port_or_scheme_is_a_different_origin() {
        assert_ne!(
            origin_of("http://127.0.0.1:8099/"),
            origin_of("http://127.0.0.1:8100/")
        );
        assert_ne!(
            origin_of("http://example.com/"),
            origin_of("https://example.com/")
        );
        assert_ne!(
            origin_of("http://example.com/"),
            origin_of("http://sub.example.com/")
        );
    }

    #[test]
    fn an_unparseable_url_has_no_origin() {
        assert!(origin_of("not a url").is_none());
    }
}
