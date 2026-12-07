//! A page under the coverage floor is exempt from `--strict`, and says so.
//!
//! The coverage check needs enough page text for a ratio to mean anything.
//! A page under the floor is exempt, and a caller that asked for a check and
//! got none has to know that. The note goes to stderr, so the payload on
//! stdout stays clean for the reader that consumes it.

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

/// A page with fewer than 30 words of page text, and an extraction that
/// does not carry all of them.
///
/// The `aria-hidden` paragraph is rendered, so the browser reports its words
/// as page text, but the extractor leaves them out, so the coverage ratio is
/// below the warn ratio on a page that is under the floor.
fn thin_page() -> String {
    "<html><body><p>Short page.</p><div aria-hidden=\"true\">hidden one two three four five six seven</div></body></html>"
        .to_string()
}

#[test]
fn a_page_under_the_floor_is_exempt_and_the_note_goes_to_stderr() {
    if flashbrowse_cdp::test_support::skip_no_chrome() {
        return;
    }
    let bin = env!("CARGO_BIN_EXE_flashbrowse");
    let port = spawn_page_server(&thin_page());
    let url = format!("http://127.0.0.1:{port}/");

    let out = dump(bin, &url, &["--strict"]);
    let stderr = String::from_utf8_lossy(&out.stderr);
    let stdout = String::from_utf8_lossy(&out.stdout);

    assert!(
        stderr.contains("strict coverage check was skipped"),
        "the exemption was not reported:\n{stderr}"
    );
    assert!(
        stderr.contains("30-word floor"),
        "the note did not name the floor:\n{stderr}"
    );
    assert!(
        !stdout.contains("strict coverage check was skipped"),
        "the note reached stdout:\n{stdout}"
    );
    assert!(
        !stdout.contains("flashbrowse: note:"),
        "a note reached the payload:\n{stdout}"
    );
}
