//! A Markdown dump reports what it carries, and can fail when it looks thin.
//!
//! The release notes promise that the extractor reports how much of the page
//! text it carried. A reader that only sees the payload cannot judge a short
//! extraction, and a page that lost its text arrived quietly: the command
//! exited 0 and the output looked like a valid page. These tests lock the
//! report on stderr, the size check, and the note about hidden text.

use std::process::Command;

/// Serve one page and answer every request with it.
fn spawn_page_server(body: &str) -> u16 {
    use std::io::{BufRead, BufReader, Write};
    use std::net::{Shutdown, TcpListener};
    use std::time::Duration;
    let body = body.to_string();
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let body = body.clone();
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

fn dump(bin: &str, url: &str, extra: &[&str]) -> std::process::Output {
    let mut cmd = Command::new(bin);
    cmd.args(["dump", url, "--format", "markdown"]);
    cmd.args(extra);
    cmd.output().expect("run flashbrowse dump")
}

#[test]
fn the_dump_reports_what_the_payload_carries() {
    if flashbrowse_cdp::test_support::skip_no_chrome() {
        return;
    }
    let bin = env!("CARGO_BIN_EXE_flashbrowse");
    let port = spawn_page_server(
        "<html><body><h1>Readable page</h1><p>One paragraph of visible text.</p></body></html>",
    );
    let url = format!("http://127.0.0.1:{port}/");

    let out = dump(bin, &url, &[]);
    assert!(out.status.success(), "markdown dump failed");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("markdown carries"),
        "the dump did not report the extraction:\n{stderr}"
    );
    assert!(
        stderr.contains("words of the page text"),
        "the dump did not report the page word coverage:\n{stderr}"
    );
    assert!(
        stderr.contains("hidden words skipped"),
        "the dump did not report the hidden words:\n{stderr}"
    );
    assert!(
        stderr.contains("collapsed sections"),
        "the dump did not report the collapsed sections:\n{stderr}"
    );
}

#[test]
fn a_thin_payload_fails_the_min_words_check() {
    if flashbrowse_cdp::test_support::skip_no_chrome() {
        return;
    }
    let bin = env!("CARGO_BIN_EXE_flashbrowse");
    let port = spawn_page_server("<html><body><h1>Short</h1><p>Few words here.</p></body></html>");
    let url = format!("http://127.0.0.1:{port}/");

    let out = dump(bin, &url, &["--min-words", "500"]);
    assert!(
        !out.status.success(),
        "a payload below the word limit must fail the command"
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("strict check failed"),
        "the failure was not explained:\n{stderr}"
    );
}

#[test]
fn a_collapsed_section_is_reported_with_the_way_to_read_it() {
    if flashbrowse_cdp::test_support::skip_no_chrome() {
        return;
    }
    let bin = env!("CARGO_BIN_EXE_flashbrowse");
    let port = spawn_page_server(
        "<html><body><p>Visible text.</p><details><summary>Details</summary><p>Behind the fold.</p></details></body></html>",
    );
    let url = format!("http://127.0.0.1:{port}/");

    let out = dump(bin, &url, &[]);
    assert!(out.status.success(), "markdown dump failed");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("collapsed sections"),
        "the dump did not report the collapsed section:\n{stderr}"
    );
    assert!(
        stderr.contains("click the control that reveals them"),
        "the dump did not say how to read the collapsed text:\n{stderr}"
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        !stdout.contains("Behind the fold."),
        "the text behind the collapsed section reached the payload:\n{stdout}"
    );
}

#[test]
fn a_page_that_hides_text_says_so() {
    if flashbrowse_cdp::test_support::skip_no_chrome() {
        return;
    }
    let bin = env!("CARGO_BIN_EXE_flashbrowse");
    let port = spawn_page_server(
        "<html><body><p>Visible text.</p><p style=\"display:none\">Hidden text.</p></body></html>",
    );
    let url = format!("http://127.0.0.1:{port}/");

    let out = dump(bin, &url, &[]);
    assert!(out.status.success(), "markdown dump failed");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("2 hidden words skipped"),
        "the dump did not count the hidden words:\n{stderr}"
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        !stdout.contains("Hidden text."),
        "hidden text reached the payload:\n{stdout}"
    );
}
