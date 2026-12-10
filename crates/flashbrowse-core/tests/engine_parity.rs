//! The two engines must render the same page the same way.
//!
//! Chrome reads Chromium's own accessibility tree and Firefox is walked by
//! `bidi_ax.js`. Both feed the same compressor, so one page has to
//! produce the same lines, the same action ids and the same indentation on
//! either engine. Skips gracefully when a browser is missing.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use flashbrowse_core::{BrowserEngine, EngineSession, EngineSessionConfig, SessionConfig};

/// Firefox launches a full browser plus the BiDi handshake, so only one
/// Firefox session runs at a time.
static FIREFOX_SESSION_LOCK: std::sync::LazyLock<tokio::sync::Mutex<()>> =
    std::sync::LazyLock::new(|| tokio::sync::Mutex::new(()));

/// Fixtures that cover the shapes the two engines used to disagree on:
/// labels, a fieldset, a collapsed select, a disclosure, images with alt
/// text, a deep nest and a shadow root.
const FIXTURES: &[&str] = &[
    "a11y.html",
    "forms.html",
    "index.html",
    "table.html",
    "spatial.html",
    "nested-depth.html",
    "shadow.html",
    "unicode.html",
    "heavy-table.html",
];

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
async fn render_all(engine: BrowserEngine, base: &str) -> Vec<String> {
    let config = EngineSessionConfig {
        base: SessionConfig {
            engine,
            ..SessionConfig::default()
        },
        ..EngineSessionConfig::default()
    };
    let mut session = EngineSession::launch(config).await.expect("launch");
    let mut trees = Vec::new();
    for fixture in FIXTURES {
        let tree = session
            .open(&format!("{base}/{fixture}"))
            .await
            .unwrap_or_else(|e| panic!("{fixture} did not open: {e}"));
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
    let _guard = FIREFOX_SESSION_LOCK.lock().await;
    let (base, _stop) = start_fixture_server();

    let chrome = render_all(BrowserEngine::Chrome, &base).await;
    let firefox = render_all(BrowserEngine::Firefox, &base).await;

    // Every differing fixture is reported in one run, so a single CI run
    // names all of them instead of only the first.
    let mut differences = Vec::new();
    for (fixture, (c, f)) in FIXTURES.iter().zip(chrome.iter().zip(firefox.iter())) {
        if c == f {
            continue;
        }
        let first = c
            .lines()
            .zip(f.lines())
            .find(|(a, b)| a != b)
            .map(|(a, b)| format!("chrome : {a}\nfirefox: {b}"))
            .unwrap_or_else(|| "one tree is a prefix of the other".to_string());
        differences.push(format!("{fixture} differs between the engines:\n{first}"));
    }
    assert!(
        differences.is_empty(),
        "{} of {} fixtures differ between the engines:\n\n{}",
        differences.len(),
        FIXTURES.len(),
        differences.join("\n\n")
    );
}
