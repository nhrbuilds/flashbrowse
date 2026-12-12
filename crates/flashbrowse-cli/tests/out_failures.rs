//! What `--out` does when it cannot write where the caller asked.
//!
//! Two rules from the review:
//!
//! - `open --session-id X --out <unwritable>` used to exit 1 and leave the
//!   browser running with no mention of it. An error that hides a live
//!   process is worse than the write failure itself.
//! - `--out <symlink>` used to replace the link with a regular file and leave
//!   the link's target untouched, which looks like a successful write. A link
//!   is refused and named instead.

use std::path::PathBuf;
use std::process::Command;

const PAGE: &str = "<html><body><h1>Out</h1><a href=\"/next\">Next</a></body></html>";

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

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("flashbrowse-out-failures-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("create scratch dir");
    dir.join(name)
}

/// A write that cannot land closes the browser it launched and says so.
#[test]
fn a_failed_out_closes_the_persistent_session_and_says_so() {
    if flashbrowse_cdp::test_support::skip_no_chrome() {
        return;
    }
    let bin = env!("CARGO_BIN_EXE_flashbrowse");
    let port = spawn_page_server(PAGE);
    let url = format!("http://127.0.0.1:{port}/");
    let session = format!("out-fail-{}", std::process::id());

    let opened = Command::new(bin)
        .args([
            "open",
            &url,
            "--session-id",
            &session,
            "--out",
            "/proc/nope/x.txt",
        ])
        .output()
        .expect("run flashbrowse open");
    let stderr = String::from_utf8_lossy(&opened.stderr).to_string();
    assert!(!opened.status.success(), "an unwritable --out must fail");
    assert!(
        stderr.contains("could not write"),
        "the error must say what failed: {stderr}"
    );
    assert!(
        stderr.contains("browser session was closed"),
        "the error must say the browser was closed: {stderr}"
    );

    // Nothing is left running for that id: the next call on it starts no
    // browser and reports the id as unknown.
    let after = Command::new(bin)
        .args(["act", "--session-id", &session, "--action", "click", "1"])
        .output()
        .expect("run flashbrowse act");
    let after_err = String::from_utf8_lossy(&after.stderr).to_string();
    assert!(
        !after.status.success(),
        "the session must be gone; stdout: {}",
        String::from_utf8_lossy(&after.stdout)
    );
    assert!(
        after_err.contains("session") || after_err.contains("no live browser"),
        "the session must be reported as gone: {after_err}"
    );
    let _ = Command::new(bin)
        .args(["close", "--session-id", &session])
        .output();
}
/// `--out` onto a symbolic link is refused, and both the link and its target
/// are left exactly as they were.
#[test]
fn out_refuses_a_symbolic_link_instead_of_replacing_it() {
    if flashbrowse_cdp::test_support::skip_no_chrome() {
        return;
    }
    let bin = env!("CARGO_BIN_EXE_flashbrowse");
    let port = spawn_page_server(PAGE);
    let url = format!("http://127.0.0.1:{port}/");

    let target = scratch("real-tree.txt");
    std::fs::write(&target, b"original\n").expect("write the link target");
    let link = scratch("link-tree.txt");
    let _ = std::fs::remove_file(&link);
    std::os::unix::fs::symlink(&target, &link).expect("create the symlink");

    let out = Command::new(bin)
        .args([
            "dump",
            &url,
            "--format",
            "axtree",
            "--out",
            link.to_str().unwrap(),
        ])
        .output()
        .expect("run flashbrowse dump");
    let stderr = String::from_utf8_lossy(&out.stderr).to_string();
    assert!(
        !out.status.success(),
        "writing over a link must fail: {stderr}"
    );
    assert!(
        stderr.contains("symbolic link"),
        "the refusal must name the link: {stderr}"
    );

    let meta = std::fs::symlink_metadata(&link).expect("the link is still there");
    assert!(
        meta.file_type().is_symlink(),
        "the link must not be replaced by a regular file"
    );
    assert_eq!(
        std::fs::read_to_string(&target).expect("the target is readable"),
        "original\n",
        "the link's target must not be modified"
    );
    let _ = std::fs::remove_file(&link);
    let _ = std::fs::remove_file(&target);
}
