//! `dump --max-depth` and `dump --geometry` on the tree formats.
//!
//! A depth limit removes visible text, so the payload has to say so and
//! `--strict` has to fail on it: a caller that asked for a complete
//! extraction must not get a truncated tree with exit code 0.

use std::process::Command;

/// A page with nested content, so a depth limit has something to drop.
const PAGE: &str = "<html><body><a href=\"/next\">Next page</a><main><section><h1>Deep</h1><p>Inner paragraph text</p><ul><li>One</li></ul></section></main></body></html>";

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
    cmd.args(["dump", url, "--format", "axtree"]);
    cmd.args(extra);
    cmd.output().expect("run flashbrowse dump")
}

/// A depth-limited dump must say what it left out.
#[test]
fn a_depth_limited_dump_reports_the_omissions() {
    if flashbrowse_cdp::test_support::skip_no_chrome() {
        return;
    }
    let bin = env!("CARGO_BIN_EXE_flashbrowse");
    let port = spawn_page_server(PAGE);
    let url = format!("http://127.0.0.1:{port}/");

    let out = dump(bin, &url, &["--max-depth", "0"]);
    assert!(
        out.status.success(),
        "a depth-limited dump still writes its payload"
    );
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(
        text.contains("nodes below depth 0 omitted"),
        "the payload must say what it left out:\n{text}"
    );

    // Without --strict the payload is still delivered.
    let full = dump(bin, &url, &[]);
    assert!(full.status.success());
    let full_text = String::from_utf8_lossy(&full.stdout);
    assert!(
        !full_text.contains("nodes below depth"),
        "a default dump is not depth limited:\n{full_text}"
    );
}

/// A depth-limited extraction is incomplete, so --strict must fail on it.
#[test]
fn strict_fails_on_a_depth_limited_dump() {
    if flashbrowse_cdp::test_support::skip_no_chrome() {
        return;
    }
    let bin = env!("CARGO_BIN_EXE_flashbrowse");
    let port = spawn_page_server(PAGE);
    let url = format!("http://127.0.0.1:{port}/");

    let out = dump(bin, &url, &["--max-depth", "0", "--strict"]);
    assert!(
        !out.status.success(),
        "a depth-limited extraction is incomplete, so --strict must fail"
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("strict check failed"),
        "the failure must say why:\n{stderr}"
    );
}

/// `--geometry` adds a box to every actionable line.
#[test]
fn geometry_adds_a_box_to_the_tree() {
    if flashbrowse_cdp::test_support::skip_no_chrome() {
        return;
    }
    let bin = env!("CARGO_BIN_EXE_flashbrowse");
    let port = spawn_page_server(PAGE);
    let url = format!("http://127.0.0.1:{port}/");

    let out = dump(bin, &url, &["--geometry"]);
    assert!(out.status.success());
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(text.contains("@x="), "the tree must carry boxes:\n{text}");

    let plain = dump(bin, &url, &[]);
    let plain_text = String::from_utf8_lossy(&plain.stdout);
    assert!(
        !plain_text.contains("@x="),
        "a default dump carries no boxes:\n{plain_text}"
    );
}
