//! The Markdown keeps the structure of the page.
//!
//! The round 4 audit found eight ways the Markdown lost the structure of
//! the page: the emphasis was flattened, a horizontal rule was dropped, the
//! blockquote markers were gone, an ordered list turned into bullets and
//! lost its start, the tables were not tables at all, the images lost their
//! alt text, the ruby text ran into its annotation and the form labels
//! ran into their fields.
//!
//! Requires system Chromium - skipped when absent.

use std::io::{BufRead, BufReader, Write};
use std::net::{Shutdown, TcpListener};
use std::sync::Arc;
use std::time::Duration;

use flashbrowse_core::{BrowserSession, SessionConfig};

const PAGE: &str = r#"<!doctype html><html><head><title>Markdown structure</title></head><body>
<h1>Structure</h1>
<p>Plain <em>emphasis</em> and <strong>strong</strong> text.</p>
<hr>
<blockquote><p>Quoted line</p></blockquote>
<ol start="3"><li>Third</li><li>Fourth</li></ol>
<table><thead><tr><th>Name</th><th>Value</th><th>Note</th></tr></thead>
<tbody><tr><td>Alpha</td><td>1</td><td>first</td></tr>
<tr><td colspan="2">Spans two</td><td>last</td></tr>
<tr><td>Beta</td><td rowspan="2">2</td><td>second</td></tr>
<tr><td>Gamma</td><td>third</td></tr></tbody></table>
<p><img src="/pic.png" alt="A picture of a cat"></p>
<p><ruby>漢字<rt>kanji</rt></ruby></p>
<p>Prefix <label>Nickname</label> Suffix</p>
<form><label>Nickname <input name="name"></label></form>
</body></html>"#;

/// Serve the fixture on a throwaway port.
fn spawn_server() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = listener.local_addr().expect("addr").port();
    let handle = Arc::new(0);
    let _ = handle;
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
                let body = PAGE;
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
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
async fn the_markdown_keeps_the_structure_of_the_page() {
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

    assert!(md.contains("*emphasis*"), "the emphasis is gone:\n{md}");
    assert!(md.contains("**strong**"), "the strong text is gone:\n{md}");
    assert!(
        md.lines()
            .any(|line| line.trim() == "---" || line.trim() == "***"),
        "the horizontal rule is gone:\n{md}"
    );
    assert!(
        md.lines().any(|line| line.trim_start().starts_with(">")),
        "the blockquote markers are gone:\n{md}"
    );
    assert!(
        md.contains("3. Third") && md.contains("4. Fourth"),
        "the ordered list lost its numbering:\n{md}"
    );
    assert!(
        md.contains("| Name") && md.contains("|---|") || md.contains("| --- |"),
        "the table is not a markdown table:\n{md}"
    );
    assert!(
        md.contains("![A picture of a cat]"),
        "the image lost its alt text:\n{md}"
    );
    assert!(
        md.contains("漢字(kanji)"),
        "the ruby text and its annotation run into each other:\n{md}"
    );
    // The label is its own box in the page, so its text is a word of its
    // own. It must not run into the text before it or after it. The word
    // "Name" cannot be the probe here, because the table header above
    // carries it too.
    assert!(
        md.contains("Prefix Nickname Suffix"),
        "the label runs into the text around it:\n{md}"
    );
    assert!(
        !md.contains("PrefixNickname") && !md.contains("NicknameSuffix"),
        "the label runs into the text around it:\n{md}"
    );
    // The marker that keeps a label apart is a private use character. It
    // is a placeholder, so it must never reach the output.
    assert!(
        !md.contains('\u{E002}'),
        "a label marker leaked into the markdown:\n{md}"
    );

    // Every row of the table carries the same number of cells, so the
    // table is readable.
    let table_rows: Vec<&str> = md
        .lines()
        .filter(|line| line.trim_start().starts_with('|'))
        .collect();
    let widths: Vec<usize> = table_rows
        .iter()
        .map(|row| row.split('|').count())
        .collect();
    assert!(
        widths.windows(2).all(|pair| pair[0] == pair[1]),
        "the rows of the table do not line up: {widths:?}\n{md}"
    );

    session.shutdown().await;
}
