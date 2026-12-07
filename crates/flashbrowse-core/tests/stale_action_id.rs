//! A stale action ID must never act on another element.
//!
//! The compressor numbered every tree 1..N, so an ID kept from an earlier
//! page pointed at a completely different element of the current one, and
//! the click went through silently. Every document now has its own block of
//! action IDs, so an ID from an earlier document is not in the map any more
//! and the action fails with ActionNotFound.

use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::thread::JoinHandle;

use flashbrowse_core::{BrowserSession, CoreError, SessionConfig};

const PAGE_A: &str = "<!doctype html><html><body><h1>Page A</h1><button>AAA</button></body></html>";
const PAGE_B: &str = "<!doctype html><html><body><h1>Page B</h1><button>BBB</button></body></html>";

/// A local server that answers /a with one page and /b with another.
struct TwoPages {
    port: u16,
    thread: Option<JoinHandle<()>>,
}

impl TwoPages {
    fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = listener.local_addr().expect("addr").port();
        let thread = std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { break };
                let mut request = String::new();
                {
                    let mut reader = BufReader::new(stream.try_clone().expect("clone"));
                    let mut line = String::new();
                    while reader.read_line(&mut line).unwrap_or(0) > 0 {
                        let trimmed = line.trim_end();
                        if trimmed.is_empty() {
                            break;
                        }
                        request.push_str(trimmed);
                        request.push('\n');
                        line.clear();
                    }
                }
                let body = if request.starts_with("GET /b ") {
                    PAGE_B
                } else {
                    PAGE_A
                };
                let _ = write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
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

impl Drop for TwoPages {
    fn drop(&mut self) {
        // The listener lives in the thread; dropping the handle detaches it.
        let _ = self.thread.take();
    }
}

/// The action ID of the first actionable line of a tree, if the tree has one.
fn first_action_id(tree: &str) -> Option<u32> {
    tree.lines()
        .filter_map(|line| {
            let start = line.find('[')? + 1;
            let end = line[start..].find(']')? + start;
            line[start..end].parse::<u32>().ok()
        })
        .next()
}

/// After a navigation, an ID from the previous document must not resolve.
#[tokio::test]
async fn a_stale_action_id_does_not_act_on_another_element() {
    if flashbrowse_cdp::test_support::skip_no_chrome() {
        return;
    }
    let server = TwoPages::start();
    let mut session = BrowserSession::launch(SessionConfig::default())
        .await
        .expect("launch");

    let tree_a = session.open(&server.url("/a")).await.expect("open page A");
    let stale = first_action_id(&tree_a).expect("page A must have an action");
    assert!(
        tree_a.contains("AAA"),
        "page A must show its button, got {tree_a:?}"
    );

    // Navigate to another document.
    let tree_b = session.open(&server.url("/b")).await.expect("open page B");
    assert!(
        tree_b.contains("BBB"),
        "page B must show its own button, got {tree_b:?}"
    );

    // The ID from page A must not resolve on page B.
    let outcome = session.click(stale).await;
    assert!(
        matches!(outcome, Err(CoreError::ActionNotFound(id)) if id == stale),
        "a stale action ID must fail with ActionNotFound, got {outcome:?}"
    );

    // The current document keeps its own IDs.
    let current = first_action_id(&tree_b).expect("page B must have an action");
    assert!(
        session.click(current).await.is_ok(),
        "the current document must still be actionable"
    );
    session.shutdown().await;
}

/// The same document keeps its IDs, so an ID does not go stale on a rebuild.
#[tokio::test]
async fn the_same_document_keeps_its_action_ids() {
    if flashbrowse_cdp::test_support::skip_no_chrome() {
        return;
    }
    let server = TwoPages::start();
    let mut session = BrowserSession::launch(SessionConfig::default())
        .await
        .expect("launch");
    let tree = session.open(&server.url("/a")).await.expect("open page A");
    let id = first_action_id(&tree).expect("page A must have an action");

    // A rebuild of the same document must not move the IDs.
    let rebuilt = session.rebuild_tree().await.expect("rebuild");
    assert_eq!(
        first_action_id(&rebuilt),
        Some(id),
        "a rebuild of the same document must keep the action IDs"
    );
    assert!(
        session.click(id).await.is_ok(),
        "the action must still resolve after a rebuild"
    );
    session.shutdown().await;
}
