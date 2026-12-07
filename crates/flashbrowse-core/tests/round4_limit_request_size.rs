//! An oversized request must fail fast instead of hanging.
//!
//! The transport reads a request line with a cap. A line that is longer than
//! the cap is dropped without an answer, so the caller waits forever for a
//! reply that never comes. The session refuses such a value before it
//! reaches the transport and names the limit and the refused size.

use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::thread::JoinHandle;
use std::time::Duration;

use flashbrowse_core::session::limits::MAX_REQUEST_BYTES;
use flashbrowse_core::{CoreError, EngineSession, EngineSessionConfig, RouteRule, SessionConfig};

const FORM_PAGE: &str = concat!(
    "<!doctype html><html><body><h1>Form</h1>",
    "<input id=q type=text aria-label=Query>",
    "</body></html>"
);

/// A local server that answers with a form.
struct FormServer {
    port: u16,
    thread: Option<JoinHandle<()>>,
}

impl FormServer {
    fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = listener.local_addr().expect("addr").port();
        let thread = std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { break };
                {
                    let mut reader = BufReader::new(stream.try_clone().expect("clone"));
                    let mut line = String::new();
                    while reader.read_line(&mut line).unwrap_or(0) > 0 {
                        if line.trim_end().is_empty() {
                            break;
                        }
                        line.clear();
                    }
                }
                let _ = write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    FORM_PAGE.len(),
                    FORM_PAGE
                );
                let _ = stream.flush();
            }
        });
        Self {
            port,
            thread: Some(thread),
        }
    }

    fn url(&self, path: &str) -> String {
        format!("http://127.0.0.1:{}{}", self.port, path)
    }
}

impl Drop for FormServer {
    fn drop(&mut self) {
        let _ = self.thread.take();
    }
}

/// The action id of the first line that carries the given text.
fn action_id_for(tree: &str, needle: &str) -> Option<u32> {
    tree.lines()
        .filter(|line| line.contains(needle))
        .filter_map(|line| {
            let start = line.find('[')? + 1;
            let end = line[start..].find(']')? + start;
            line[start..end].parse::<u32>().ok()
        })
        .next()
}

/// An oversized fill is refused at once, and the session stays usable.
#[tokio::test]
async fn an_oversized_fill_is_refused_instead_of_hanging() {
    if flashbrowse_cdp::test_support::skip_no_chrome() {
        return;
    }
    let server = FormServer::start();
    let config = EngineSessionConfig::from(SessionConfig::default());
    let mut session = EngineSession::launch(config.clone()).await.expect("launch");

    let tree = session.open(&server.url("/form")).await.expect("open");
    let input = action_id_for(&tree, "Query").expect("the text field");

    let oversized = "x".repeat(2 * 1024 * 1024);
    let outcome = tokio::time::timeout(Duration::from_secs(20), session.fill(input, &oversized))
        .await
        .expect("an oversized fill must not hang");
    match outcome {
        Err(CoreError::RequestTooLarge { kind, size, limit }) => {
            assert_eq!(kind, "fill text");
            assert_eq!(size, oversized.len());
            assert_eq!(limit, MAX_REQUEST_BYTES);
        }
        other => panic!("an oversized fill must be refused, got {other:?}"),
    }

    // The session survives the refusal.
    session
        .fill(input, "short")
        .await
        .expect("the session stays usable after the refusal");
    let value = session
        .evaluate("document.getElementById('q').value")
        .await
        .expect("evaluate after the refusal");
    assert_eq!(value.as_str(), Some("short"));

    session.shutdown().await;
}

/// An oversized evaluate expression is refused at once.
#[tokio::test]
async fn an_oversized_evaluate_expression_is_refused_instead_of_hanging() {
    if flashbrowse_cdp::test_support::skip_no_chrome() {
        return;
    }
    let config = EngineSessionConfig::from(SessionConfig::default());
    let session = EngineSession::launch(config.clone()).await.expect("launch");

    let oversized = "x".repeat(2 * 1024 * 1024);
    let outcome = tokio::time::timeout(Duration::from_secs(20), session.evaluate(&oversized))
        .await
        .expect("an oversized expression must not hang");
    match outcome {
        Err(CoreError::RequestTooLarge { kind, size, limit }) => {
            assert_eq!(kind, "evaluate expression");
            assert_eq!(size, oversized.len());
            assert_eq!(limit, MAX_REQUEST_BYTES);
        }
        other => panic!("an oversized expression must be refused, got {other:?}"),
    }

    // The session survives the refusal.
    let value = session.evaluate("1 + 1").await.expect("evaluate");
    assert_eq!(value.as_i64(), Some(2));

    session.shutdown().await;
}

/// An oversized route body is refused at once.
#[tokio::test]
async fn an_oversized_route_body_is_refused_instead_of_hanging() {
    if flashbrowse_cdp::test_support::skip_no_chrome() {
        return;
    }
    let config = EngineSessionConfig::from(SessionConfig::default());
    let session = EngineSession::launch(config.clone()).await.expect("launch");

    let oversized = "x".repeat(2 * 1024 * 1024);
    let rule = RouteRule {
        url_pattern: "**/mocked".to_string(),
        status: 200,
        content_type: "text/plain".to_string(),
        body: oversized.clone(),
        abort: false,
    };
    let outcome = tokio::time::timeout(Duration::from_secs(20), session.add_route(rule))
        .await
        .expect("an oversized route body must not hang");
    match outcome {
        Err(CoreError::RequestTooLarge { kind, size, limit }) => {
            assert_eq!(kind, "route body");
            assert_eq!(size, oversized.len());
            assert_eq!(limit, MAX_REQUEST_BYTES);
        }
        other => panic!("an oversized route body must be refused, got {other:?}"),
    }

    // A rule that fits is still accepted.
    let rule = RouteRule {
        url_pattern: "**/mocked".to_string(),
        status: 200,
        content_type: "text/plain".to_string(),
        body: "small".to_string(),
        abort: false,
    };
    session
        .add_route(rule)
        .await
        .expect("a rule that fits must be accepted");

    session.shutdown().await;
}
