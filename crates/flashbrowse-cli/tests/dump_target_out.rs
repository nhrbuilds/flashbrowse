//! `dump --target` written to a file, and what happens when the id is not in
//! the tree.
//!
//! A targeted payload is the one a caller reads a region out of, so `--out`
//! has to write exactly the bytes the same call prints, and a stale id has to
//! fail instead of leaving a file that only says it rendered nothing.

use std::path::PathBuf;
use std::process::Command;

const PAGE: &str = "<html><body><h1>Shelf</h1><main><section><h2>Fruit</h2><p>Apples and pears</p><a href=\"/more\">More fruit</a></section><section><h2>Tools</h2><p>Hammers</p></section></main></body></html>";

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

/// The highest action id the page prints, which is the one to target.
fn last_action_id(tree: &str) -> u32 {
    tree.lines()
        .filter_map(|line| {
            let rest = line.trim_start().strip_prefix('[')?;
            let (id, _) = rest.split_once(']')?;
            id.trim().parse::<u32>().ok()
        })
        .max()
        .expect("the page has at least one actionable element")
}

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("flashbrowse-target-out-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("create scratch dir");
    dir.join(name)
}

/// `--target` plus `--out` writes exactly the payload the same call prints,
/// and the summary line goes to stdout in place of the tree.
#[test]
fn a_targeted_payload_and_its_file_are_the_same_bytes() {
    if flashbrowse_cdp::test_support::skip_no_chrome() {
        return;
    }
    let bin = env!("CARGO_BIN_EXE_flashbrowse");
    let port = spawn_page_server(PAGE);
    let url = format!("http://127.0.0.1:{port}/");

    let full = dump(bin, &url, &[]);
    assert!(full.status.success(), "a plain dump succeeds");
    let tree = String::from_utf8_lossy(&full.stdout).to_string();
    let id = last_action_id(&tree);

    let target = id.to_string();
    let path = scratch("target.txt");
    let _ = std::fs::remove_file(&path);
    let written = dump(
        bin,
        &url,
        &["--target", &target, "--out", path.to_str().unwrap()],
    );
    assert!(
        written.status.success(),
        "a targeted dump to a file succeeds: {}",
        String::from_utf8_lossy(&written.stderr)
    );
    let stdout = String::from_utf8_lossy(&written.stdout).to_string();
    assert!(
        stdout.contains("payload written to") && !stdout.contains("Title:"),
        "the summary line replaces the tree on stdout: {stdout}"
    );

    let file = std::fs::read_to_string(&path).expect("the payload file exists");
    assert!(
        file.contains("Title:") && file.contains("URL:"),
        "the header is written to the file: {file}"
    );
    assert!(
        file.contains("[") && file.contains("omitted (scope: one subtree)"),
        "the scoped payload says how much it left out: {file}"
    );

    let printed = dump(bin, &url, &["--target", &target]);
    assert!(printed.status.success());
    assert_eq!(
        file.trim_end(),
        String::from_utf8_lossy(&printed.stdout).trim_end(),
        "the file is the printed payload"
    );
    assert!(
        file.ends_with('\n'),
        "the file ends with a newline so a shell prompt after it is on its own line"
    );
}

/// A `target` the tree does not have is a failure with no file left behind.
#[test]
fn a_stale_target_fails_and_writes_no_file() {
    if flashbrowse_cdp::test_support::skip_no_chrome() {
        return;
    }
    let bin = env!("CARGO_BIN_EXE_flashbrowse");
    let port = spawn_page_server(PAGE);
    let url = format!("http://127.0.0.1:{port}/");

    let path = scratch("stale.txt");
    let _ = std::fs::remove_file(&path);
    let out = dump(
        bin,
        &url,
        &["--target", "999999", "--out", path.to_str().unwrap()],
    );
    assert!(
        !out.status.success(),
        "a target the tree does not have must not exit 0: {}",
        String::from_utf8_lossy(&out.stdout)
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("999999") && stderr.contains("not in current action map"),
        "the failure names the id: {stderr}"
    );
    assert!(
        !path.exists(),
        "a failed scoped dump leaves no payload file behind"
    );
}

/// `--target` with a format that renders no scoped tree is refused before a
/// browser starts, and no file is left behind.
///
/// The reviewer's finding: `dump --format markdown|raw --target N` exited 0
/// and printed the whole page, so the target looked applied.
#[test]
fn a_target_with_a_format_that_cannot_scope_is_refused() {
    let bin = env!("CARGO_BIN_EXE_flashbrowse");
    let port = spawn_page_server(PAGE);
    let url = format!("http://127.0.0.1:{port}/");
    for format in ["markdown", "raw", "fidelity"] {
        let path = scratch(&format!("inert-{format}.txt"));
        let _ = std::fs::remove_file(&path);
        let output = Command::new(bin)
            .args([
                "dump",
                &url,
                "--format",
                format,
                "--target",
                "1",
                "--out",
                path.to_str().expect("a path"),
            ])
            .output()
            .expect("run flashbrowse dump");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            !output.status.success(),
            "--format {format} --target must fail: {}",
            String::from_utf8_lossy(&output.stdout)
        );
        assert!(
            stderr.contains("--target applies to the tree formats"),
            "the refusal must name the option and the formats it applies to: {stderr}"
        );
        assert!(
            !path.exists(),
            "--format {format} --target must not write a file"
        );
    }
}
