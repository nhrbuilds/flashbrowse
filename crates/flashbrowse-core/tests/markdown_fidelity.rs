//! Markdown extraction oracle.
//!
//! The compressed tree has a fidelity oracle (tests/fidelity.rs). The Markdown
//! needs one for the same reason: a change that drops visible text must fail
//! here instead of shipping.
//!
//! What is checked:
//!
//! - text recall: every visible word of the page is in the Markdown
//! - document order: the Markdown follows the page
//! - no loss: nothing is truncated, however long the block is
//! - links: every href is kept, not only the first one of a block
//! - hidden text: `display:none`, `visibility:hidden`, `aria-hidden` and
//!   the `hidden` attribute stay out
//! - coverage: the extractor reports the page text it carried
//!
//! Skips gracefully when no Chromium binary is available.

use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::sync::Arc;

use flashbrowse_core::markdown::word_coverage;
use flashbrowse_core::{BrowserSession, SessionConfig};

/// Serve `tests/fixtures/*` on a throwaway port. One connection at a time is
/// enough: the browser only fetches the page and a favicon.
fn spawn_static_server() -> (u16, Arc<std::thread::JoinHandle<()>>) {
    use std::net::Shutdown;
    use std::time::Duration;

    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = listener.local_addr().expect("addr").port();
    let handle = std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(stream) = stream else { continue };
            let dir = dir.clone();
            std::thread::spawn(move || {
                let mut stream = stream;
                let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                let mut request = String::new();
                if let Ok(cloned) = stream.try_clone() {
                    let mut reader = BufReader::new(cloned);
                    if reader.read_line(&mut request).unwrap_or(0) == 0 {
                        return;
                    }
                    let mut line = String::new();
                    while reader.read_line(&mut line).unwrap_or(0) > 0 {
                        if line == "\r\n" || line == "\n" {
                            break;
                        }
                        line.clear();
                    }
                }
                let path = request.split_whitespace().nth(1).unwrap_or("/");
                let file = path.trim_start_matches('/');
                let file = if file.is_empty() { "index.html" } else { file };
                match std::fs::read(dir.join(file)) {
                    Ok(body) => {
                        let head = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            body.len()
                        );
                        let _ = stream.write_all(head.as_bytes());
                        let _ = stream.write_all(&body);
                    }
                    Err(_) => {
                        let _ = stream.write_all(
                            b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                        );
                    }
                }
                let _ = stream.flush();
                let _ = stream.shutdown(Shutdown::Write);
            });
        }
    });
    (port, Arc::new(handle))
}

/// Open a fixture and return the Markdown it produces.
async fn markdown_of(file: &str) -> String {
    let (port, _server) = spawn_static_server();
    let mut session = BrowserSession::launch(SessionConfig::default())
        .await
        .expect("launch Chrome");
    let url = format!("http://127.0.0.1:{port}/{file}");
    session
        .open(&url)
        .await
        .unwrap_or_else(|e| panic!("open {file}: {e}"));
    let md = session.extract_markdown().await.expect("markdown");
    session.shutdown().await;
    md
}

#[tokio::test]
async fn table_layout_markdown_carries_every_row() {
    if flashbrowse_cdp::test_support::skip_no_chrome() {
        return;
    }
    let md = markdown_of("markdown-table-layout.html").await;

    for needle in [
        "First story headline",
        "Second story headline",
        "42 points by",
        "alice",
        "3 hours ago",
        "17 comments",
        "7 points by",
        "bob",
        "1 hour ago",
        "2 comments",
        "Footer note text",
    ] {
        assert!(md.contains(needle), "markdown dropped {needle:?}:\n{md}");
    }

    // Every href is kept, not only the first anchor of a block.
    for href in [
        "https://example.test/story-one",
        "https://example.test/user/alice",
        "https://example.test/item?id=1",
        "https://example.test/story-two",
        "https://example.test/user/bob",
        "https://example.test/item?id=2",
    ] {
        assert!(md.contains(href), "markdown dropped the link {href}:\n{md}");
    }

    assert!(md.len() > 200, "markdown looks like the title only:\n{md}");
}

#[tokio::test]
async fn div_layout_markdown_carries_every_row() {
    if flashbrowse_cdp::test_support::skip_no_chrome() {
        return;
    }
    let md = markdown_of("markdown-div-layout.html").await;

    for needle in [
        "Label text",
        "Value text",
        "Second label",
        "Second value link",
        "Third label",
        "Third value",
    ] {
        assert!(md.contains(needle), "markdown dropped {needle:?}:\n{md}");
    }
    assert!(md.contains("https://example.test/second-value"), "{md}");
}

#[tokio::test]
async fn markdown_follows_document_order() {
    if flashbrowse_cdp::test_support::skip_no_chrome() {
        return;
    }
    let md = markdown_of("markdown-table-layout.html").await;

    let first = md.find("First story headline").expect("first story");
    let second = md.find("Second story headline").expect("second story");
    let footer = md.find("Footer note text").expect("footer");
    assert!(
        first < second && second < footer,
        "markdown is out of document order:\n{md}"
    );
}

#[tokio::test]
async fn hidden_text_stays_out_of_the_markdown() {
    if flashbrowse_cdp::test_support::skip_no_chrome() {
        return;
    }
    let md = markdown_of("markdown-hidden.html").await;

    for hidden in [
        "HIDDEN_DISPLAY_TEXT",
        "HIDDEN_VISIBILITY_TEXT",
        "HIDDEN_ARIA_TEXT",
        "HIDDEN_ATTRIBUTE_TEXT",
    ] {
        assert!(!md.contains(hidden), "markdown leaked {hidden}:\n{md}");
    }
    assert!(md.contains("Visible first paragraph text"), "{md}");
    assert!(md.contains("Visible second paragraph text"), "{md}");
}

#[tokio::test]
async fn slotted_shadow_content_is_extracted() {
    if flashbrowse_cdp::test_support::skip_no_chrome() {
        return;
    }
    let md = markdown_of("markdown-shadow-slots.html").await;

    assert!(
        md.contains("Slotted heading text"),
        "markdown dropped the slotted heading:\n{md}"
    );
    assert!(
        md.contains("Slotted paragraph text"),
        "markdown dropped the slotted paragraph:\n{md}"
    );
    assert!(
        md.contains("Slotted link text"),
        "markdown dropped the text projected into a link:\n{md}"
    );
    assert!(
        md.contains("https://example.test/slotted"),
        "markdown dropped the link that wraps the slot:\n{md}"
    );
}

#[tokio::test]
async fn a_long_block_is_not_truncated() {
    if flashbrowse_cdp::test_support::skip_no_chrome() {
        return;
    }
    let md = markdown_of("markdown-long-block.html").await;

    assert!(
        md.contains("LONG_BLOCK_TAIL_MARKER"),
        "the long block lost its tail"
    );
    assert_eq!(
        md.matches("LOREMTOKENA").count(),
        600,
        "the long block was cut short"
    );
}

#[tokio::test]
async fn coverage_measures_the_page_text_the_markdown_carries() {
    if flashbrowse_cdp::test_support::skip_no_chrome() {
        return;
    }
    let md = markdown_of("markdown-table-layout.html").await;
    let visible = "First story headline 42 points by alice 3 hours ago 17 comments                    Second story headline 7 points by bob 1 hour ago 2 comments                    Footer note text";

    let coverage = word_coverage(&md, visible);
    assert_eq!(coverage.browser_words, coverage.matched_words);
    assert_eq!(coverage.ratio(), 1.0, "{coverage:?}");
    assert!(!coverage.should_warn());
}

#[tokio::test]
async fn the_session_reports_the_extraction_coverage() {
    if flashbrowse_cdp::test_support::skip_no_chrome() {
        return;
    }
    let (port, _server) = spawn_static_server();
    let mut session = BrowserSession::launch(SessionConfig::default())
        .await
        .expect("launch Chrome");
    let url = format!("http://127.0.0.1:{port}/markdown-table-layout.html");
    session.open(&url).await.expect("open");

    let doc = session.extract_markdown_document().await.expect("markdown");
    assert!(doc.coverage.browser_words > 0, "{doc:?}");
    assert!(
        !doc.coverage.should_warn(),
        "the extractor reported a gap on a page it reads completely: {}",
        doc.coverage.summary()
    );

    session.shutdown().await;
}
