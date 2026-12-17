//! Hidden text stays out of the Markdown, and visible text stays whole.
//!
//! The extractor walks the DOM itself, so every rule the accessibility tree
//! follows has to be repeated here: a `<style>` inside a `<pre>`, a hidden
//! table row, or a `visibility:hidden` wrapper must not leak, and a child
//! that turns visibility back on must not be lost. Code fences grow past any
//! backticks in the code, and two blocks inside one link do not run together.
//!
//! Requires system Chromium - skipped when absent.

use std::io::{BufRead, BufReader, Write};
use std::net::{Shutdown, TcpListener};
use std::time::Duration;

use flashbrowse_core::{BrowserSession, SessionConfig};

const PAGE: &str = r##"<!doctype html><html><head><title>Markdown visibility</title>
<style>.page-css{fill:red}</style></head><body>
<pre>code before
<style>.leaked_css{color:red}</style>
<span style="display:none">HIDDEN_PRE_SECRET</span>
fence run ``` inside the code
code after</pre>
<p>Visible after the code block.</p>
<table>
<caption style="display:none">HIDDEN_CAPTION</caption>
<tr><th>Name</th><th>Value</th></tr>
<tr aria-hidden="true"><td>HIDDEN_ROW_CELL</td><td>0</td></tr>
<tr><td>Alpha</td><td>1</td></tr>
</table>
<div style="visibility:hidden">
  text hidden by the wrapper
  <span style="visibility:visible">VISIBLE_IN_HIDDEN</span>
</div>
<a href="#card"><h2>CardTitle</h2><p>CardSummary</p></a>
<select><option>France</option><option>Japan</option><option>Germany</option></select>
</body></html>"##;

/// Serve the fixture on a throwaway port.
fn spawn_server() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = listener.local_addr().expect("addr").port();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            std::thread::spawn(move || {
                let mut stream = stream;
                let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                if let Ok(cloned) = stream.try_clone() {
                    let mut reader = BufReader::new(cloned);
                    let mut line = String::new();
                    while reader.read_line(&mut line).unwrap_or(0) > 0 {
                        if line == "\r\n" || line == "\n" {
                            break;
                        }
                        line.clear();
                    }
                }
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{PAGE}",
                    PAGE.len()
                );
                let _ = stream.write_all(response.as_bytes());
                let _ = stream.flush();
                let _ = stream.shutdown(Shutdown::Write);
            });
        }
    });
    port
}

#[tokio::test]
async fn hidden_text_stays_out_and_visible_text_stays_whole() {
    if flashbrowse_cdp::test_support::skip_no_chrome() {
        return;
    }

    let port = spawn_server();
    let mut session = BrowserSession::launch(SessionConfig::default())
        .await
        .expect("launch");
    session
        .open(&format!("http://127.0.0.1:{port}/"))
        .await
        .expect("open fixture");
    let md = session.extract_markdown().await.expect("markdown");

    assert!(
        md.contains("code before") && md.contains("code after"),
        "the code block lost its text:\n{md}"
    );
    assert!(
        !md.contains("HIDDEN_PRE_SECRET") && !md.contains("leaked_css"),
        "hidden text or a style rule leaked out of the code block:\n{md}"
    );
    // The code carries a run of three backticks, so the fence has to be
    // longer than three or the block closes in the middle.
    assert!(
        md.contains("````"),
        "the code block was fenced with a run shorter than its own:\n{md}"
    );
    assert!(
        !md.contains("HIDDEN_CAPTION") && !md.contains("HIDDEN_ROW_CELL"),
        "a hidden table row or caption leaked:\n{md}"
    );
    assert!(
        md.contains("VISIBLE_IN_HIDDEN"),
        "a child that overrides visibility:hidden was dropped:\n{md}"
    );
    assert!(
        !md.contains("CardTitleCardSummary"),
        "two blocks inside a link were glued together:\n{md}"
    );
    assert!(
        md.contains("France") && md.contains("Japan") && md.contains("Germany"),
        "an option was dropped:\n{md}"
    );
    assert!(
        !md.contains("FranceJapan"),
        "the options were glued into one word:\n{md}"
    );
}

/// A page whose only hidden text is a `visibility:hidden` wrapper with one
/// visible override, and one nested hidden block.
const HIDDEN_WORDS: &str = r##"<!doctype html><html><head><title>Hidden words</title></head>
<body><p>Visible body text.</p>
<div style="visibility:hidden">one two three four five
  <span style="visibility:visible">SHOWN</span>
  <div style="visibility:hidden">six seven</div>
</div></body></html>"##;

/// Serve one fixed page on a throwaway port.
fn spawn_page(page: &'static str) -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = listener.local_addr().expect("addr").port();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            std::thread::spawn(move || {
                let mut stream = stream;
                let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                if let Ok(cloned) = stream.try_clone() {
                    let mut reader = BufReader::new(cloned);
                    let mut line = String::new();
                    while reader.read_line(&mut line).unwrap_or(0) > 0 {
                        if line == "\r\n" || line == "\n" {
                            break;
                        }
                        line.clear();
                    }
                }
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{page}",
                    page.len()
                );
                let _ = stream.write_all(response.as_bytes());
                let _ = stream.flush();
                let _ = stream.shutdown(Shutdown::Write);
            });
        }
    });
    port
}

/// The hidden-word count is the halves' words added up, each counted once.
///
/// A `visibility:hidden` wrapper hides its own text and re-admits a
/// descendant that turns visibility back on. Counting the wrapper's whole
/// subtree reported the visible words as hidden, and a nested hidden element
/// was counted once per level it sat under, so the number a caller uses to
/// judge the payload was not the number of words missing from it.
#[tokio::test]
async fn the_hidden_word_count_is_the_text_the_payload_left_out() {
    if flashbrowse_cdp::test_support::skip_no_chrome() {
        return;
    }
    let port = spawn_page(HIDDEN_WORDS);
    let mut session = BrowserSession::launch(SessionConfig::default())
        .await
        .expect("launch");
    session
        .open(&format!("http://127.0.0.1:{port}/"))
        .await
        .expect("open fixture");
    let doc = session
        .extract_markdown_document()
        .await
        .expect("markdown document");
    // The wrapper's own five words plus the nested block's two. SHOWN is in
    // the payload, so it is not hidden; the nested block is not counted twice
    // for sitting inside the wrapper.
    assert_eq!(
        doc.stats.hidden_text_words_skipped,
        7,
        "the hidden-word count must be the words the payload left out: {}",
        doc.summary()
    );
    assert!(
        doc.markdown.contains("SHOWN"),
        "the visible override is carried: {}",
        doc.markdown
    );
    assert!(
        !doc.markdown.contains("one two three"),
        "the wrapper's text stays out: {}",
        doc.markdown
    );
    assert!(
        !doc.markdown.contains("six seven"),
        "the nested hidden text stays out: {}",
        doc.markdown
    );
}
