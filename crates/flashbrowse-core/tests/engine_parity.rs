//! The two engines must render the same page the same way.
//!
//! Chrome reads Chromium's own accessibility tree and Firefox is walked by
//! `bidi_ax.js`. Both feed the same compressor, so one page has to
//! produce the same lines, the same action ids and the same indentation on
//! either engine.
//!
//! Every fixture of the corpus is compared, discovered the same way
//! `expected_trees.rs` discovers it, so a fixture cannot enter the corpus
//! without being compared here. A genuine browser-level difference would
//! have to be named in [`KNOWN_ENGINE_DIFFERENCES`] with the reason, and the
//! test fails when an entry stops differing, so the list cannot rot.
//!
//! Skips gracefully when a browser is missing.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

mod common;

use common::parity::{first_difference, normalize_action_ids};
use flashbrowse_core::{BrowserEngine, EngineSession, EngineSessionConfig, SessionConfig};

/// Firefox launches a full browser plus the BiDi handshake, so only one
/// Firefox session runs at a time.
static FIREFOX_SESSION_LOCK: std::sync::LazyLock<tokio::sync::Mutex<()>> =
    std::sync::LazyLock::new(|| tokio::sync::Mutex::new(()));

/// Differences that come from the browsers themselves, not from the
/// extraction. Each entry names the fixture and why the two engines cannot
/// agree.
///
/// The list is empty: every recorded fixture renders identically on both
/// engines. An entry added here is a promise that the difference is a browser
/// quirk, and the test fails when the fixture stops differing, so it cannot
/// quietly cover a new regression.
const KNOWN_ENGINE_DIFFERENCES: &[(&str, &str)] = &[];

/// One corpus page: the name its tree is recorded under, and its path
/// relative to the fixture root.
struct Fixture {
    name: String,
    rel: String,
}

/// The fixtures whose trees are recorded, sorted by name.
///
/// The same discovery `expected_trees.rs` uses: every `.html` file of the
/// fixture directory, then every page of its `review` directory under a
/// `review__` prefix.
fn fixtures() -> Vec<Fixture> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
    let mut found = Vec::new();
    let mut push = |name: String, path: PathBuf| {
        let rel = path
            .strip_prefix(&root)
            .expect("fixture under the fixture root")
            .to_string_lossy()
            .replace('\\', "/");
        found.push(Fixture { name, rel });
    };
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

/// How many trees of each grammar are recorded for an engine.
fn recorded_trees(engine: &str) -> usize {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/expected_trees")
        .join(engine)
        .join("text");
    std::fs::read_dir(&dir)
        .expect("read the recorded tree directory")
        .flatten()
        .filter(|entry| entry.path().extension().is_some_and(|ext| ext == "txt"))
        .count()
}

fn chrome_available() -> bool {
    !flashbrowse_cdp::test_support::skip_no_chrome()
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

/// Serve `tests/fixtures` over HTTP so both engines read the same bytes.
fn start_fixture_server() -> (String, Arc<AtomicBool>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind test server");
    listener.set_nonblocking(true).expect("set nonblocking");
    let port = listener.local_addr().unwrap().port();
    let stop = Arc::new(AtomicBool::new(false));
    let flag = stop.clone();
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
    std::thread::spawn(move || {
        while !flag.load(Ordering::Relaxed) {
            match listener.accept() {
                Ok((stream, _)) => {
                    let root = root.clone();
                    std::thread::spawn(move || serve_fixture(stream, &root));
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(_) => break,
            }
        }
    });
    (format!("http://127.0.0.1:{port}"), stop)
}

fn serve_fixture(mut stream: std::net::TcpStream, root: &Path) {
    // accept() can inherit O_NONBLOCK on some systems, and a non-blocking
    // read returns before the browser has sent its request.
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_read_timeout(Some(Duration::from_secs(10)));
    let mut req = Vec::new();
    let mut buf = [0u8; 4096];
    loop {
        match stream.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                req.extend_from_slice(&buf[..n]);
                if req.windows(4).any(|w| w == b"\r\n\r\n") {
                    break;
                }
            }
            Err(_) => break,
        }
    }
    let head = String::from_utf8_lossy(&req);
    let path = head
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .unwrap_or("/");
    let path = path.split('?').next().unwrap_or("/");
    let body = std::fs::read(root.join(path.trim_start_matches('/'))).unwrap_or_default();
    let status = if body.is_empty() {
        "404 Not Found"
    } else {
        "200 OK"
    };
    let header = format!(
        "HTTP/1.1 {status}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    let _ = stream.write_all(header.as_bytes());
    let _ = stream.write_all(&body);
    let _ = stream.flush();
}

/// Open every fixture on one engine and keep the rendered trees.
///
/// The fixtures are opened in one session, the way the recorded corpus is
/// recorded, so the run also covers what a second document of a session
/// looks like.
async fn render_all(engine: BrowserEngine, base: &str, pages: &[Fixture]) -> Vec<String> {
    let config = EngineSessionConfig {
        base: SessionConfig {
            engine,
            ..SessionConfig::default()
        },
        ..EngineSessionConfig::default()
    };
    let mut session = EngineSession::launch(config).await.expect("launch");
    let mut trees = Vec::new();
    for page in pages {
        let tree = session
            .open(&format!("{base}/{}", page.rel))
            .await
            .unwrap_or_else(|e| panic!("{} did not open: {e}", page.name));
        trees.push(tree);
    }
    session.shutdown().await;
    trees
}

#[tokio::test]
async fn both_engines_render_the_same_page_identically() {
    if !chrome_available() || !firefox_available() {
        return;
    }
    let pages = fixtures();
    // Every fixture of the corpus is compared: a page that was recorded but
    // is not in this list would be a silent hole in the parity gate.
    assert_eq!(
        pages.len(),
        recorded_trees("chrome"),
        "the fixture set and the recorded Chrome trees disagree"
    );
    assert_eq!(
        pages.len(),
        recorded_trees("firefox"),
        "the fixture set and the recorded Firefox trees disagree"
    );

    let _guard = FIREFOX_SESSION_LOCK.lock().await;
    let (base, _stop) = start_fixture_server();

    let chrome = render_all(BrowserEngine::Chrome, &base, &pages).await;
    let firefox = render_all(BrowserEngine::Firefox, &base, &pages).await;

    // Every differing fixture is reported in one run, so a single CI run
    // names all of them instead of only the first.
    let mut differences = Vec::new();
    let mut unexpected_agreement = Vec::new();
    for (page, (c, f)) in pages.iter().zip(chrome.iter().zip(firefox.iter())) {
        let name = &page.name;
        let c = normalize_action_ids(c);
        let f = normalize_action_ids(f);
        let known = KNOWN_ENGINE_DIFFERENCES
            .iter()
            .find(|(fixture, _)| fixture == name);
        if c == f {
            if let Some((_, reason)) = known {
                unexpected_agreement.push(format!(
                    "{name} is listed as a known difference ({reason}) but the engines agree now"
                ));
            }
            continue;
        }
        if known.is_some() {
            continue;
        }
        differences.push(format!(
            "{name} differs between the engines:\n{}",
            first_difference("chrome", &c, "firefox", &f)
        ));
    }
    assert!(
        unexpected_agreement.is_empty(),
        "the known-difference list is stale:\n\n{}",
        unexpected_agreement.join("\n\n")
    );
    assert!(
        differences.is_empty(),
        "{} of {} fixtures differ between the engines:\n\n{}",
        differences.len(),
        pages.len(),
        differences.join("\n\n")
    );
}
