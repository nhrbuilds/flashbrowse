//! Expected accessibility trees for the fixture corpus, in both grammars.
//!
//! The promise this repository makes is that a page's visible text is never
//! dropped from the tree. The fidelity and token gates check counts and
//! coverage, but they cannot say what the tree of a given fixture looks like,
//! so a compressor change can reword or re-nest a tree without any gate
//! noticing. This corpus pins the rendered tree of every fixture, per engine
//! and per grammar, so any change to a tree is a diff somebody reads.
//!
//! Regenerate deliberately, then read the diff before committing:
//!
//! ```text
//! FLASHBROWSE_UPDATE_EXPECTED=1 cargo test -p flashbrowse-core \
//!     --test expected_trees -- --test-threads=1
//! git diff --stat crates/flashbrowse-core/tests/expected_trees
//! ```
//!
//! A missing expectation is a failure, not an update: a new fixture has to be
//! recorded with that command, so a page cannot enter the corpus unrecorded.
//!
//! Expectations are per engine, not normalized across engines. Chrome and
//! Firefox do not expose the same accessibility wrappers for the same page, so
//! a byte-identical expectation for both would either hide an engine-specific
//! drop or force a normalization loose enough to hide one. What is compared is
//! the rendered tree itself: depth, role, name and action id on every line.

use std::io::{BufRead, BufReader, Write};
use std::net::{Shutdown, TcpListener};
use std::path::{Path, PathBuf};
use std::time::Duration;

use flashbrowse_core::{
    BrowserEngine, EngineSession, EngineSessionConfig, SessionConfig, SnapshotOptions, TreeFormat,
};

/// The fixtures whose trees this corpus pins, sorted by name.
///
/// The first group is the fixture corpus the gates already use. The `review`
/// group is the set of pages independent reviewers wrote while finding the
/// 1.9.0 text-loss defects; they are in the repository now because a page that
/// found a defect is the page a future change has to keep passing.
fn fixtures() -> Vec<(String, PathBuf)> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
    let mut found = Vec::new();
    let mut push = |name: String, path: PathBuf| found.push((name, path));
    let mut top: Vec<PathBuf> = std::fs::read_dir(&root)
        .expect("read the fixture directory")
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "html"))
        .collect();
    top.sort();
    for path in top {
        let stem = path
            .file_stem()
            .expect("stem")
            .to_string_lossy()
            .to_string();
        push(stem, path);
    }
    let review = root.join("review");
    let mut pages: Vec<PathBuf> = std::fs::read_dir(&review)
        .expect("read the review fixture directory")
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "html"))
        .collect();
    pages.sort();
    for path in pages {
        let stem = path
            .file_stem()
            .expect("stem")
            .to_string_lossy()
            .to_string();
        push(format!("review__{stem}"), path);
    }
    assert!(
        found.len() >= 50,
        "the corpus should carry the fixture set and the review set, found {}",
        found.len()
    );
    found
}

/// Serve the fixture directory over a throwaway HTTP server.
///
/// Every request is answered from the directory the corpus lives in, so a
/// fixture that references a sibling page resolves without a live site. A
/// connection that sends no request is closed without an answer.
fn spawn_server(root: PathBuf) -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = listener.local_addr().expect("addr").port();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let root = root.clone();
            std::thread::spawn(move || {
                let mut stream = stream;
                // A browser that preconnected sends no request on this socket.
                // Waiting seconds for one holds the connection open, and the
                // page's network-idle settle waits for it, so every navigation
                // after the first pays that wait. A real request arrives at
                // once, so a short timeout costs a real request nothing.
                let _ = stream.set_read_timeout(Some(Duration::from_millis(300)));
                let mut request_line = String::new();
                if let Ok(cloned) = stream.try_clone() {
                    let mut reader = BufReader::new(cloned);
                    let mut line = String::new();
                    while reader.read_line(&mut line).unwrap_or(0) > 0 {
                        if line == "\r\n" || line == "\n" {
                            break;
                        }
                        if request_line.is_empty() {
                            request_line = line.trim().to_string();
                        }
                    }
                }
                if request_line.is_empty() {
                    return;
                }
                let path = request_line
                    .split_whitespace()
                    .nth(1)
                    .unwrap_or("/")
                    .split('?')
                    .next()
                    .unwrap_or("/")
                    .trim_start_matches('/')
                    .to_string();
                let body = std::fs::read(root.join(&path)).unwrap_or_default();
                let status = if body.is_empty() {
                    "HTTP/1.1 404 Not Found"
                } else {
                    "HTTP/1.1 200 OK"
                };
                let head = format!(
                    "{status}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(head.as_bytes());
                let _ = stream.write_all(&body);
                let _ = stream.flush();
                let _ = stream.shutdown(Shutdown::Write);
            });
        }
    });
    port
}

/// The port a fixture URL carries is not part of the tree: it changes on every
/// run, so it is replaced with a token before comparing.
fn normalize(tree: &str) -> String {
    let mut out = String::with_capacity(tree.len());
    let mut rest = tree;
    while let Some(start) = rest.find("127.0.0.1:") {
        out.push_str(&rest[..start]);
        out.push_str("127.0.0.1:PORT");
        let after = &rest[start + "127.0.0.1:".len()..];
        let digits = after
            .char_indices()
            .take_while(|(_, c)| c.is_ascii_digit())
            .count();
        rest = &after[digits..];
    }
    out.push_str(rest);
    out
}

fn expectations_root(engine: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/expected_trees")
        .join(engine)
}

fn grammar_name(format: TreeFormat) -> &'static str {
    match format {
        TreeFormat::Text => "text",
        TreeFormat::Compact => "compact",
        // A format this recording corpus has no directory for; the caller
        // then finds no expected tree and the test fails loudly.
        _ => "unsupported",
    }
}

fn config(engine: BrowserEngine) -> EngineSessionConfig {
    EngineSessionConfig {
        base: SessionConfig {
            engine,
            ..SessionConfig::default()
        },
        ..EngineSessionConfig::default()
    }
}

fn updating() -> bool {
    match std::env::var("FLASHBROWSE_UPDATE_EXPECTED") {
        Ok(value) if value == "1" => true,
        Ok(value) => panic!(
            "FLASHBROWSE_UPDATE_EXPECTED is '{value}'; set it to 1 to regenerate the expectations"
        ),
        Err(_) => false,
    }
}

fn firefox_available() -> bool {
    let available = flashbrowse_bidi::find_firefox(None).is_ok();
    if !available
        && matches!(
            std::env::var("FLASHBROWSE_REQUIRE_FIREFOX").as_deref(),
            Ok("1")
        )
    {
        panic!("FLASHBROWSE_REQUIRE_FIREFOX=1 but Firefox could not be discovered");
    }
    available
}

/// Firefox launches a full browser plus the BiDi handshake, so only one
/// Firefox session runs at a time.
static FIREFOX_SESSION_LOCK: std::sync::LazyLock<tokio::sync::Mutex<()>> =
    std::sync::LazyLock::new(|| tokio::sync::Mutex::new(()));

/// Render every fixture in both grammars and compare it with what is recorded.
async fn check_engine(engine: BrowserEngine, engine_name: &str) {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
    let port = spawn_server(root.clone());
    let update = updating();
    let mut session = EngineSession::launch(config(engine)).await.expect("launch");
    let mut failures: Vec<String> = Vec::new();
    let mut written = 0usize;
    let pages = fixtures();
    for (name, path) in &pages {
        let rel = path
            .strip_prefix(&root)
            .expect("fixture under the fixture root")
            .to_string_lossy()
            .replace('\\', "/");
        let url = format!("http://127.0.0.1:{port}/{rel}");
        let started = std::time::Instant::now();
        session.open(&url).await.expect("open the fixture");
        if update {
            eprintln!("opened {rel} in {}ms", started.elapsed().as_millis());
        }
        let rendered = session.last_tree().to_string();
        let rendered = normalize(rendered.trim_end());
        let nodes = session.last_nodes().to_vec();
        let map = session.action_map().clone();
        for format in [TreeFormat::Text, TreeFormat::Compact] {
            let text = if format == TreeFormat::Text {
                rendered.clone()
            } else {
                let options = SnapshotOptions {
                    format,
                    ..SnapshotOptions::default()
                };
                let (text, _) = session
                    .render_nodes_with_options(&nodes, &map, &options, true)
                    .await;
                normalize(text.trim_end())
            };
            let path = expectations_root(engine_name)
                .join(grammar_name(format))
                .join(format!("{name}.txt"));
            if update {
                if let Some(parent) = path.parent() {
                    std::fs::create_dir_all(parent).expect("create the expectation directory");
                }
                let body = format!("{text}\n");
                let existing = std::fs::read_to_string(&path).unwrap_or_default();
                if existing != body {
                    std::fs::write(&path, &body).expect("write the expectation");
                    written += 1;
                }
                continue;
            }
            let expected = match std::fs::read_to_string(&path) {
                // A checkout that rewrote the file with CRLF is a line-ending
                // difference, not a tree difference, so the fold happens here
                // rather than failing the page on the platform it was read on.
                Ok(expected) => expected.replace("\r\n", "\n"),
                Err(_) => {
                    failures.push(format!(
                        "{} {}: no expectation at {}",
                        name,
                        grammar_name(format),
                        path.display()
                    ));
                    continue;
                }
            };
            if expected.trim_end() != text {
                failures.push(format!(
                    "{} {}: the tree changed\n{}",
                    name,
                    grammar_name(format),
                    first_difference(expected.trim_end(), &text)
                ));
            }
        }
    }
    session.shutdown().await;
    if update {
        eprintln!(
            "updated {written} expectation file(s) for {engine_name} over {} fixture(s)",
            pages.len()
        );
        return;
    }
    assert!(
        failures.is_empty(),
        "{} of {} fixture(s) no longer match their recorded tree. If the change is intended, \
         regenerate with FLASHBROWSE_UPDATE_EXPECTED=1 and read the diff.\n\n{}",
        failures.len(),
        pages.len(),
        failures.join("\n\n")
    );
}

/// The first line that differs, with both sides, so a failure reads like a diff.
fn first_difference(expected: &str, actual: &str) -> String {
    let expected_lines: Vec<&str> = expected.lines().collect();
    let actual_lines: Vec<&str> = actual.lines().collect();
    for index in 0..expected_lines.len().max(actual_lines.len()) {
        let want = expected_lines.get(index).copied().unwrap_or("<missing>");
        let got = actual_lines.get(index).copied().unwrap_or("<missing>");
        if want != got {
            return format!(
                "  line {}: recorded {want:?}\n  line {}: rendered {got:?}\n  recorded {} line(s), rendered {}",
                index + 1,
                index + 1,
                expected_lines.len(),
                actual_lines.len()
            );
        }
    }
    "  the lines agree but the text differs in trailing whitespace".to_string()
}

#[tokio::test]
async fn chrome_matches_the_recorded_trees() {
    if flashbrowse_cdp::test_support::skip_no_chrome() {
        return;
    }
    check_engine(BrowserEngine::Chrome, "chrome").await;
}

#[tokio::test]
async fn firefox_matches_the_recorded_trees() {
    if !firefox_available() {
        return;
    }
    let _guard = FIREFOX_SESSION_LOCK.lock().await;
    check_engine(BrowserEngine::Firefox, "firefox").await;
}
