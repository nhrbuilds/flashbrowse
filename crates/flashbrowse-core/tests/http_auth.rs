//! An HTTP basic auth challenge is issued, answered, and refused.
//!
//! Both directions are proved against a local server that really challenges:
//! the test with the right credentials asserts that a `401` was issued before
//! the page was reached, and the test with the wrong ones asserts that the
//! protected content is never shown and that the session does not hang while
//! the browser loops on the challenge.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use flashbrowse_core::{BrowserEngine, EngineSession, EngineSessionConfig, SessionConfig};

const PAGE: &str = "<!doctype html><html><body><p>PROTECTED PAGE</p></body></html>";
const DENIED: &str = "<!doctype html><html><body><p>denied</p></body></html>";

/// The base64 of "user:pass", which is what a correct basic auth header carries.
const CREDENTIALS: &str = "Basic dXNlcjpwYXNz";

/// The base64 of "user:wrong", a pair this file's server refuses.
const WRONG_CREDENTIALS: &str = "Basic dXNlcjp3cm9uZw==";

/// A pair no fixture server accepts, for a server that must refuse everything.
const NEVER_ACCEPTED: &str = "Basic bmV2ZXI6bWF0Y2hlcw==";

/// What the server saw, so a test can prove the exchange really happened.
#[derive(Default)]
struct Seen {
    /// Requests without an `Authorization` header, each answered with a challenge.
    challenged: AtomicUsize,
    /// Requests carrying the right credentials, answered with the page.
    authorized: AtomicUsize,
    /// Requests carrying credentials that are not the right ones.
    refused: AtomicUsize,
    /// Every `Authorization` header value that arrived, in order, so a test can
    /// say which pair reached which origin rather than only how many did.
    headers: std::sync::Mutex<Vec<String>>,
}

impl Seen {
    fn headers(&self) -> Vec<String> {
        self.headers.lock().expect("headers lock").clone()
    }
}

fn start_server() -> (String, Arc<Seen>, Arc<AtomicBool>) {
    start_server_accepting(CREDENTIALS)
}

/// A server that only answers the page to `accepted`, refusal to every other
/// pair, so a test can tell which credentials arrived.
fn start_server_accepting(accepted: &'static str) -> (String, Arc<Seen>, Arc<AtomicBool>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    listener.set_nonblocking(true).expect("nonblocking");
    let port = listener.local_addr().expect("addr").port();
    let seen = Arc::new(Seen::default());
    let stop = Arc::new(AtomicBool::new(false));
    let seen_flag = seen.clone();
    let stop_flag = stop.clone();
    std::thread::spawn(move || {
        while !stop_flag.load(Ordering::Relaxed) {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    let _ = stream.set_nonblocking(false);
                    let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                    let mut buf = [0u8; 4096];
                    let mut seen_bytes = 0usize;
                    while seen_bytes < buf.len() {
                        match stream.read(&mut buf[seen_bytes..]) {
                            Ok(0) => break,
                            Ok(n) => {
                                seen_bytes += n;
                                if buf[..seen_bytes].windows(4).any(|w| w == b"\r\n\r\n") {
                                    break;
                                }
                            }
                            Err(_) => break,
                        }
                    }
                    if seen_bytes == 0 {
                        continue;
                    }
                    let request = String::from_utf8_lossy(&buf[..seen_bytes]).to_string();
                    let authorization = request
                        .lines()
                        .find(|line| line.to_ascii_lowercase().starts_with("authorization:"))
                        .map(|line| {
                            line.split_once(':')
                                .map(|(_, value)| value.trim().to_string())
                        })
                        .unwrap_or_default();
                    let (status, headers, body) = if authorization.is_none() {
                        seen_flag.challenged.fetch_add(1, Ordering::SeqCst);
                        (
                            "401 Unauthorized",
                            "WWW-Authenticate: Basic realm=\"flashbrowse\"\r\n",
                            DENIED,
                        )
                    } else if authorization
                        .as_deref()
                        .is_some_and(|value| value == accepted)
                    {
                        seen_flag
                            .headers
                            .lock()
                            .expect("headers lock")
                            .push(authorization.clone().unwrap_or_default());
                        seen_flag.authorized.fetch_add(1, Ordering::SeqCst);
                        ("200 OK", "", PAGE)
                    } else {
                        seen_flag
                            .headers
                            .lock()
                            .expect("headers lock")
                            .push(authorization.clone().unwrap_or_default());
                        seen_flag.refused.fetch_add(1, Ordering::SeqCst);
                        (
                            "401 Unauthorized",
                            "WWW-Authenticate: Basic realm=\"flashbrowse\"\r\n",
                            DENIED,
                        )
                    };
                    let head = format!(
                        "HTTP/1.1 {status}\r\nContent-Type: text/html; charset=utf-8\r\n{headers}Content-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    );
                    let _ = stream.write_all(head.as_bytes());
                    let _ = stream.write_all(body.as_bytes());
                }
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(_) => break,
            }
        }
    });
    (format!("http://127.0.0.1:{port}/"), seen, stop)
}

fn config() -> EngineSessionConfig {
    EngineSessionConfig {
        base: SessionConfig {
            engine: BrowserEngine::Chrome,
            ..SessionConfig::default()
        },
        ..EngineSessionConfig::default()
    }
}

#[tokio::test]
async fn a_basic_auth_challenge_is_answered() {
    if flashbrowse_cdp::test_support::skip_no_chrome() {
        return;
    }
    let (url, seen, stop) = start_server();
    let mut session = EngineSession::launch(config()).await.expect("launch");
    let tree = session
        .open_with_http_auth(&url, "user", "pass")
        .await
        .expect("open behind basic auth");
    assert!(
        tree.contains("PROTECTED PAGE"),
        "the protected page must be reached: {tree}"
    );
    assert!(
        seen.authorized.load(Ordering::SeqCst) >= 1,
        "the server must have answered the protected page to a request with credentials"
    );
    assert!(
        seen.challenged.load(Ordering::SeqCst) >= 1,
        "the challenge must really have been issued: no request arrived without credentials, so the \
         page was never protected and this test proves nothing"
    );
    session.shutdown().await;
    stop.store(true, Ordering::Relaxed);
}

#[tokio::test]
async fn wrong_credentials_are_refused_without_hanging() {
    if flashbrowse_cdp::test_support::skip_no_chrome() {
        return;
    }
    let (url, seen, stop) = start_server();
    let mut session = EngineSession::launch(config()).await.expect("launch");
    let outcome = tokio::time::timeout(
        Duration::from_secs(30),
        session.open_with_http_auth(&url, "user", "wrong"),
    )
    .await
    .expect("the session must not hang on a challenge it cannot answer");

    assert!(
        seen.challenged.load(Ordering::SeqCst) >= 1,
        "the challenge must really have been issued before the refusal is judged"
    );
    assert_eq!(
        seen.authorized.load(Ordering::SeqCst),
        0,
        "the server must never have answered the protected page, wrong credentials were sent"
    );
    // Answering a re-challenged request again repeats the same refusal, so the
    // session stops at the second challenge and tells the browser to cancel.
    // Without that bound Chrome spends 31 round trips and ends with a retry
    // limit error that names neither the request nor the credentials, so the
    // server must see the wrong pair exactly once.
    let refused = seen.refused.load(Ordering::SeqCst);
    assert_eq!(
        refused, 1,
        "the session must stop answering a refused challenge after one refusal, saw {refused}"
    );
    let message = match outcome {
        Ok(tree) => {
            panic!("wrong credentials must be reported, not answered with a page: {tree}")
        }
        Err(error) => error.to_string(),
    };
    assert!(
        message.contains("credentials refused"),
        "the refusal must name the credentials rather than the navigation: {message}"
    );
    session.shutdown().await;
    stop.store(true, Ordering::Relaxed);
}

/// A second authenticated call on the same session answers with its own
/// credentials, and the first call's pair is never sent again.
///
/// The first call's pair is refused, so the server answers a challenge and
/// there is no race to lose: the first call's answerer always sends its pair
/// when that challenge arrives. With the abort removed it sends it a second
/// time, which fails the header count below every time. The origin rule does
/// not filter here, because both calls name the same origin.
#[tokio::test]
async fn a_second_call_answers_with_its_own_credentials() {
    if flashbrowse_cdp::test_support::skip_no_chrome() {
        return;
    }
    let (url, seen, stop) = start_server();
    let mut session = EngineSession::launch(config()).await.expect("launch");

    let first = session.open_with_http_auth(&url, "user", "wrong").await;
    assert!(
        first.is_err(),
        "the first pair is refused by this server, so the call reports it"
    );

    let tree = session
        .open_with_http_auth(&url, "user", "pass")
        .await
        .expect("the second call must be answered with its own credentials");
    assert!(
        tree.contains("PROTECTED PAGE"),
        "the second pair must reach the page: {tree}"
    );
    let sent = seen.headers();
    let wrong_pair_sends = sent
        .iter()
        .filter(|value| *value == WRONG_CREDENTIALS)
        .count();
    assert_eq!(
        wrong_pair_sends, 1,
        "the first call's answerer must be stopped, so its pair is sent once and not again: {sent:?}"
    );
    assert!(
        sent.iter().any(|value| value == CREDENTIALS),
        "the second call's pair must have reached the server: {sent:?}"
    );
    session.shutdown().await;
    stop.store(true, Ordering::Relaxed);
}

/// Credentials belong to the origin the caller named, so a plain `open` of
/// another origin is never answered with them, whatever entry point did the
/// open. This is the protocol-level rule: no code path that forgets to stop the
/// answerer can leak the pair to another site.
#[tokio::test]
async fn credentials_are_not_sent_to_another_origin() {
    if flashbrowse_cdp::test_support::skip_no_chrome() {
        return;
    }
    let (authed_url, authed_seen, stop_authed) = start_server();
    let (other_url, other_seen, stop_other) = start_server_accepting(NEVER_ACCEPTED);
    let mut session = EngineSession::launch(config()).await.expect("launch");

    let tree = session
        .open_with_http_auth(&authed_url, "user", "pass")
        .await
        .expect("the protected page");
    assert!(
        tree.contains("PROTECTED PAGE"),
        "the authenticated origin must really have been reached: {tree}"
    );

    let other = tokio::time::timeout(Duration::from_secs(40), session.open(&other_url))
        .await
        .expect("a plain open must not hang for ever");
    if let Ok(other_tree) = &other {
        assert!(
            !other_tree.contains("PROTECTED PAGE"),
            "the other origin serves its own page: {other_tree}"
        );
    }
    assert!(
        other_seen.challenged.load(Ordering::SeqCst) >= 1,
        "the other origin must really have challenged"
    );
    let sent = other_seen.headers();
    assert!(
        sent.is_empty(),
        "the other origin must never receive credentials: {sent:?}"
    );
    assert!(
        authed_seen.authorized.load(Ordering::SeqCst) >= 1,
        "the authenticated origin's page must have been served"
    );
    session.shutdown().await;
    stop_authed.store(true, Ordering::Relaxed);
    stop_other.store(true, Ordering::Relaxed);
}
