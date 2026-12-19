//! Per-session console log, network request/response log, and lazy Fetch route mocking.

use std::collections::VecDeque;
use std::future::Future;
use std::sync::{Arc, Mutex};

use flashbrowse_cdp::protocol::fetch;
use flashbrowse_cdp::CdpClient;
use futures_util::FutureExt;
use serde::{Deserialize, Serialize};
use serde_json::Value;

mod console;
mod network;
mod routing;

pub(crate) use console::recv_until_stop;
pub use network::NetworkLogTracker;

const MAX_LOG_ENTRIES: usize = 200;

/// One captured `console.*` call or uncaught JS exception.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[non_exhaustive]
pub struct ConsoleEntry {
    pub level: String,
    pub text: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub line: Option<i64>,
}

/// Bounded ring-buffer collector for `Runtime.consoleAPICalled` and `Runtime.exceptionThrown`.
#[derive(Debug, Clone)]
pub(crate) struct ConsoleTracker {
    entries: Arc<Mutex<VecDeque<ConsoleEntry>>>,
    /// How many entries the cap dropped.
    ///
    /// The log keeps the last entries, so a caller that reads a full log
    /// has to be told that earlier entries were left out. A count that is
    /// never reported is a count the caller cannot know about.
    dropped: Arc<Mutex<u64>>,
}

/// One captured network request/response entry.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NetworkEntry {
    pub request_id: String,
    pub url: String,
    pub method: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resource_type: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<u16>,
    pub failed: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error_text: Option<String>,
    /// Whether the response body of this request can still be fetched.
    ///
    /// False when the transfer never finished, when the transfer failed, when
    /// the response carried no body (a redirect, a not modified, a no
    /// content), or when the entry is too old for the browser to still hold
    /// the body. An HTTP error status is not a failed transfer: the body of
    /// a 404 or a 500 can still be fetched. The default keeps entries stored
    /// before this field existed readable.
    #[serde(default)]
    pub body_available: bool,
}

/// Remove the credentials from a URL.
///
/// A URL can carry a user name and a password in its authority, and the
/// network log is written to disk. The credentials are not needed to tell
/// two requests apart, so they are removed and the fact that the URL had
/// them is stated, rather than the secret being kept in the log.
#[doc(hidden)]
pub fn strip_url_credentials(url: &str) -> String {
    let Some(scheme_end) = url.find("://") else {
        // A string with no scheme can still carry a credential, as in
        // user:secret@host/p. The URL policy refuses it, but the string
        // is still recorded as the target of the operation, so the
        // password must not reach the trail.
        return strip_schemeless_credentials(url);
    };
    let authority_start = scheme_end.saturating_add("://".len());
    let rest = url.get(authority_start..).unwrap_or("");
    let authority_len = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = rest.get(..authority_len).unwrap_or("");
    let Some(at) = authority.rfind('@') else {
        return url.to_string();
    };
    let userinfo = authority.get(..at).unwrap_or("");
    let host = authority.get(at.saturating_add(1)..).unwrap_or("");
    let user = userinfo
        .split_once(':')
        .map(|(user, _)| user)
        .unwrap_or(userinfo);
    let mut out = String::with_capacity(url.len());
    out.push_str(url.get(..authority_start).unwrap_or(""));
    if user.is_empty() {
        out.push_str("[redacted]");
    } else {
        out.push_str(user);
        out.push_str(":[redacted]");
    }
    out.push('@');
    out.push_str(host);
    out.push_str(rest.get(authority_len..).unwrap_or(""));
    out
}

/// Remove the credentials of a string that carries no scheme.
///
/// The userinfo ends at the last at sign before the path, and the rule is
/// the one the scheme branch uses: the credentials are removed and the fact
/// that the URL carried them is stated, so a user name with no password is
/// reported the same way in both branches.
fn strip_schemeless_credentials(url: &str) -> String {
    let authority_len = url.find(['/', '?', '#']).unwrap_or(url.len());
    let authority = url.get(..authority_len).unwrap_or("");
    let Some(at) = authority.rfind('@') else {
        return url.to_string();
    };
    let userinfo = authority.get(..at).unwrap_or("");
    let user = userinfo
        .split_once(':')
        .map(|(user, _)| user)
        .unwrap_or(userinfo);
    let host = authority.get(at.saturating_add(1)..).unwrap_or("");
    let mut out = String::with_capacity(url.len());
    if user.is_empty() {
        out.push_str("[redacted]");
    } else {
        out.push_str(user);
        out.push_str(":[redacted]");
    }
    out.push('@');
    out.push_str(host);
    out.push_str(url.get(authority_len..).unwrap_or(""));
    out
}
/// Headers the browser owns and does not let a client set.
///
/// Chrome silently ignores or rejects these, so a caller that sets one gets
/// a request the browser did not ask for. The names are compared case
/// insensitively.
pub(crate) const BROWSER_OWNED_HEADERS: [&str; 5] = [
    "Host",
    "Content-Length",
    "Connection",
    "Transfer-Encoding",
    "Upgrade",
];

/// The refusal reason for a header the browser owns, or None when the header
/// is one a client may set.
pub fn refused_browser_owned_header(name: &str) -> Option<&'static str> {
    let lower = name.to_ascii_lowercase();
    BROWSER_OWNED_HEADERS
        .iter()
        .find(|header| header.to_ascii_lowercase() == lower)
        .copied()
}

/// The message a caller gets when a header it may not set is refused.
///
/// It names the header and says what the caller can do next, in one short
/// sentence.
pub fn refused_header_message(canonical: &str) -> String {
    format!(
        "refusing header '{canonical}': the browser owns this header and does not let a client set it"
    )
}

/// The message a caller gets when a response body cannot be fetched.
///
/// It names the request id and points at the network log, which is where the
/// ids whose bodies are available are listed.
pub(crate) fn request_body_unavailable_message(request_id: &str, reason: &str) -> String {
    format!(
        "request id '{request_id}' has no response body that can be fetched ({reason}); read the network log for the request ids whose bodies are available"
    )
}

/// Why the body of a request cannot be fetched, or None when it can.
///
/// The reason is decided from the network log alone, so it is available
/// without a browser.
pub fn body_fetch_refusal(entries: &[NetworkEntry], request_id: &str) -> Option<String> {
    match latest_entry_for(entries, request_id) {
        None => Some(request_body_unavailable_message(
            request_id,
            "it is not a known request in this session",
        )),
        Some(entry) if !entry.body_available => Some(request_body_unavailable_message(
            request_id,
            "the request failed, carried no body, or the browser no longer holds it",
        )),
        Some(_) => None,
    }
}

/// Whether a response with this status carries a body a client can fetch.
///
/// A redirect, a not modified and a no content response have no body of
/// their own.
pub fn status_has_body(status: u16) -> bool {
    if status == 204 || status == 304 {
        return false;
    }
    !(300..400).contains(&status)
}

/// The most recent log entry for a request id, if the log still holds one.
///
/// The log keeps the newest entry per hop, so the last match is the entry a
/// caller means.
pub(crate) fn latest_entry_for<'a>(
    entries: &'a [NetworkEntry],
    request_id: &str,
) -> Option<&'a NetworkEntry> {
    entries
        .iter()
        .rev()
        .find(|entry| entry.request_id == request_id)
}

/// One route mock or abort rule for `Fetch.requestPaused`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RouteRule {
    pub url_pattern: String,
    pub status: u16,
    pub content_type: String,
    pub body: String,
    pub abort: bool,
}

/// Lazy `Fetch` domain interceptor scoped to one `session_id`.
#[derive(Debug, Clone)]
pub(crate) struct RouteInterceptor {
    state: Arc<Mutex<RouteState>>,
}

#[derive(Debug, Default)]
struct RouteState {
    rules: Vec<RouteRule>,
    failed: bool,
}

pub(crate) fn spawn_supervised(
    client: &Arc<CdpClient>,
    task: impl Future<Output = ()> + Send + 'static,
) {
    let worker_client = client.clone();
    let result = flashbrowse_cdp::runtime::spawn(async move {
        if let Err(payload) = std::panic::AssertUnwindSafe(task).catch_unwind().await {
            flashbrowse_cdp::runtime::discard_panic_payload(payload);
            tracing::error!("browser event task failed; disconnecting browser session");
            worker_client.shutdown();
        }
    });
    if let Err(error) = result {
        tracing::error!(%error, "could not start browser event task");
        client.shutdown();
    }
}

fn push_bounded<T>(buf: &Mutex<VecDeque<T>>, item: T) {
    push_bounded_counting(buf, None, item);
}

/// Push an entry into a bounded log and count what the cap left out.
///
/// The log keeps the last entries, so a caller that reads a full log has
/// to be told that earlier entries were dropped. A count that is never
/// reported is a count the caller cannot know about.
fn push_bounded_counting<T>(buf: &Mutex<VecDeque<T>>, dropped: Option<&Mutex<u64>>, item: T) {
    let mut left_out = false;
    if let Ok(mut guard) = buf.lock() {
        if guard.len() >= MAX_LOG_ENTRIES {
            guard.pop_front();
            left_out = true;
        }
        guard.push_back(item);
    }
    if left_out {
        if let Some(counter) = dropped {
            if let Ok(mut count) = counter.lock() {
                *count = count.saturating_add(1);
            }
        }
    }
}

/// Wildcard (`*`) or substring URL pattern matching.
pub(crate) fn url_matches(pattern: &str, url: &str) -> bool {
    if pattern.is_empty() {
        return false;
    }
    if !pattern.contains('*') {
        return url.contains(pattern);
    }
    let pat: Vec<char> = pattern.chars().collect();
    let txt: Vec<char> = url.chars().collect();
    let (mut pi, mut ti) = (0usize, 0usize);
    let (mut star_pi, mut star_ti) = (None::<usize>, 0usize);
    while ti < txt.len() {
        if pat.get(pi) == Some(&'*') {
            star_pi = Some(pi);
            star_ti = ti;
            pi = pi.saturating_add(1);
        } else if pat.get(pi) == txt.get(ti) {
            pi = pi.saturating_add(1);
            ti = ti.saturating_add(1);
        } else if let Some(sp) = star_pi {
            pi = sp.saturating_add(1);
            star_ti = star_ti.saturating_add(1);
            ti = star_ti;
        } else {
            return false;
        }
    }
    while pat.get(pi) == Some(&'*') {
        pi = pi.saturating_add(1);
    }
    pi == pat.len()
}

#[cfg(test)]
#[path = "observability_session/tests.rs"]
mod tests;
