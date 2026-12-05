//! `dump --format axtree` is the flat list and `axtree-nested` is indented.
//!
//! The help text documents that difference, and the eval harness uses the two
//! as separate observation arms (flat vs nested). A short-circuit had made
//! `axtree` return the session's nested rendering, so the two formats were
//! byte-identical and the arms measured the same thing. These tests lock the
//! documented contract: same semantic content, different indentation.

use std::process::Command;

/// Body lines after the `---` header.
fn body(out: &std::process::Output) -> String {
    let text = String::from_utf8_lossy(&out.stdout);
    text.split_once("---\n")
        .map(|(_, rest)| rest.to_string())
        .unwrap_or_else(|| panic!("no --- header in dump output:\n{text}"))
}

fn dump(bin: &str, url: &str, format: &str) -> std::process::Output {
    Command::new(bin)
        .args(["dump", url, "--format", format])
        .output()
        .expect("run flashbrowse dump")
}

/// A nested page whose indentation is meaningful.
///
/// Drains the request head before responding, matching the server used by the
/// other integration tests. Without draining, Chrome sees the response before
/// it has finished writing the request and the connection can stall on some
/// platforms.
fn spawn_html_server() -> u16 {
    use std::io::{BufRead, BufReader, Write};
    use std::net::{Shutdown, TcpListener};
    use std::time::Duration;
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = listener.local_addr().unwrap().port();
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
                let body = "<html><body><main><section><h1>Deep</h1>\
<p>Inner paragraph text</p></section></main></body></html>";
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(resp.as_bytes());
                let _ = stream.flush();
                let _ = stream.shutdown(Shutdown::Write);
            });
        }
    });
    port
}

/// A table based layout: the old Markdown extractor matched no element on it
/// and returned the page title only, with exit code 0.
fn spawn_table_server() -> u16 {
    use std::io::{BufRead, BufReader, Write};
    use std::net::{Shutdown, TcpListener};
    use std::time::Duration;
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = listener.local_addr().unwrap().port();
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
                let body = "<html><head><title>Table layout</title></head><body>\
<table><tr><td>1.</td><td><span class=\"titleline\"><a href=\"https://example.test/one\">First story headline</a></span>\
<span class=\"subtext\">42 points by <a href=\"https://example.test/user/alice\">alice</a></span></td></tr>\
<tr><td>2.</td><td><span class=\"titleline\"><a href=\"https://example.test/two\">Second story headline</a></span>\
<span class=\"subtext\">7 points by <a href=\"https://example.test/user/bob\">bob</a></span></td></tr></table></body></html>";
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(resp.as_bytes());
                let _ = stream.flush();
                let _ = stream.shutdown(Shutdown::Write);
            });
        }
    });
    port
}

#[test]
fn markdown_carries_a_table_layout() {
    if flashbrowse_cdp::test_support::skip_no_chrome() {
        return;
    }
    let bin = env!("CARGO_BIN_EXE_flashbrowse");
    let port = spawn_table_server();
    let url = format!("http://127.0.0.1:{port}/");

    let out = dump(bin, &url, "markdown");
    assert!(out.status.success(), "markdown dump failed");
    let text = String::from_utf8_lossy(&out.stdout);

    assert!(
        text.contains("First story headline"),
        "markdown dropped the story title:\n{text}"
    );
    assert!(
        text.contains("42 points by"),
        "markdown dropped the row metadata:\n{text}"
    );
    assert!(
        text.contains("https://example.test/user/alice"),
        "markdown dropped the link:\n{text}"
    );
    assert!(
        text.len() > 150,
        "markdown looks like the page title only:\n{text}"
    );
}

#[test]
fn axtree_is_flat_and_axtree_nested_is_indented() {
    if flashbrowse_cdp::test_support::skip_no_chrome() {
        return;
    }
    let bin = env!("CARGO_BIN_EXE_flashbrowse");
    let port = spawn_html_server();
    let url = format!("http://127.0.0.1:{port}/");

    let flat = dump(bin, &url, "axtree");
    let nested = dump(bin, &url, "axtree-nested");
    assert!(flat.status.success(), "flat dump failed");
    assert!(nested.status.success(), "nested dump failed");

    let flat_body = body(&flat);
    let nested_body = body(&nested);

    // The regression was that these were byte-identical.
    assert_ne!(
        flat_body, nested_body,
        "axtree and axtree-nested must not be the same payload"
    );

    // Flat: no line is indented.
    assert!(
        flat_body.lines().all(|l| !l.starts_with(' ')),
        "flat output must not be indented:\n{flat_body}"
    );
    // Nested: at least one line is indented.
    assert!(
        nested_body.lines().any(|l| l.starts_with("  ")),
        "nested output must be indented:\n{nested_body}"
    );

    // Same content, only indentation differs: every trimmed flat line appears.
    for line in flat_body.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        assert!(
            nested_body.lines().any(|n| n.trim() == trimmed),
            "nested output is missing flat line {trimmed:?}"
        );
    }
}
