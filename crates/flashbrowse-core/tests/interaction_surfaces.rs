//! Focused regression tests for interaction fixtures.
//!
//! Each test names one surface (shadow, modal dialog, combobox in shadow,
//! native dialog trigger, closed shadow on BiDi). Tree shape for every fixture
//! is pinned separately in `expected_trees.rs`; here the page must accept the
//! interaction without hanging the session.

mod common;

use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::time::Duration;

use flashbrowse_core::{BrowserEngine, EngineSession, EngineSessionConfig, SessionConfig};

static FIREFOX_SESSION_LOCK: std::sync::LazyLock<tokio::sync::Mutex<()>> =
    std::sync::LazyLock::new(|| tokio::sync::Mutex::new(()));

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

fn fixture_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures")
}

fn start_fixture_server() -> (String, Arc<AtomicBool>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind test server");
    listener.set_nonblocking(true).expect("set nonblocking");
    let port = listener.local_addr().unwrap().port();
    let stop = Arc::new(AtomicBool::new(false));
    let root = fixture_root();
    flashbrowse_bidi::test_support::spawn_fixture_server(
        listener,
        stop.clone(),
        "interaction surfaces",
        move |stream| serve_fixture(stream, &root),
    );
    (format!("http://127.0.0.1:{port}"), stop)
}

fn serve_fixture(mut stream: std::net::TcpStream, root: &Path) {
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

fn session_config(engine: BrowserEngine) -> EngineSessionConfig {
    EngineSessionConfig {
        base: SessionConfig {
            engine,
            ..SessionConfig::default()
        },
        ..EngineSessionConfig::default()
    }
}

fn find_action_id(tree: &str, name: &str) -> u32 {
    for line in tree.lines() {
        if !line.contains(name) {
            continue;
        }
        if let Some(open) = line.find('[') {
            if let Some(close) = line[open + 1..].find(']') {
                if let Ok(id) = line[open + 1..open + 1 + close].parse::<u32>() {
                    return id;
                }
            }
        }
    }
    panic!("no action id for {name:?} in tree:\n{tree}");
}

async fn launch_chrome() -> Option<(String, EngineSession)> {
    if !chrome_available() {
        return None;
    }
    let (base, _stop) = start_fixture_server();
    let session = EngineSession::launch(session_config(BrowserEngine::Chrome))
        .await
        .expect("launch chrome");
    Some((base, session))
}

struct FirefoxRun {
    _guard: tokio::sync::MutexGuard<'static, ()>,
    base: String,
    session: EngineSession,
}

async fn launch_firefox() -> Option<FirefoxRun> {
    if !firefox_available() {
        return None;
    }
    let guard = FIREFOX_SESSION_LOCK.lock().await;
    let (base, _stop) = start_fixture_server();
    let session = EngineSession::launch(session_config(BrowserEngine::Firefox))
        .await
        .expect("launch firefox");
    Some(FirefoxRun {
        _guard: guard,
        base,
        session,
    })
}

#[tokio::test]
async fn chrome_shadow_fixture_accepts_a_shadow_button_click() {
    let Some((base, mut session)) = launch_chrome().await else {
        return;
    };
    let tree = session
        .open(&format!("{base}/shadow.html"))
        .await
        .expect("open shadow");
    assert!(tree.contains("Shadow button"), "tree:\n{tree}");
    let id = find_action_id(&tree, "Shadow button");
    let after = session.click(id).await.expect("click shadow button");
    assert!(
        after.contains("shadow-clicked"),
        "click did not update the mirror:\n{after}"
    );
    session.shutdown().await;
}

#[tokio::test]
async fn firefox_shadow_fixture_accepts_a_shadow_button_click() {
    let Some(mut run) = launch_firefox().await else {
        return;
    };
    let tree = run
        .session
        .open(&format!("{}/shadow.html", run.base))
        .await
        .expect("open shadow");
    assert!(tree.contains("Shadow button"), "tree:\n{tree}");
    let id = find_action_id(&tree, "Shadow button");
    let after = run.session.click(id).await.expect("click shadow button");
    assert!(
        after.contains("shadow-clicked"),
        "click did not update the mirror:\n{after}"
    );
    run.session.shutdown().await;
}

#[tokio::test]
async fn chrome_modal_dialog_fixture_accepts_fill_and_save() {
    let Some((base, mut session)) = launch_chrome().await else {
        return;
    };
    let tree = session
        .open(&format!("{base}/modal-dialog.html"))
        .await
        .expect("open modal-dialog");
    let open_id = find_action_id(&tree, "Open dialog");
    let _ = session.click(open_id).await.expect("open modal");
    let after_open = session.last_tree().to_string();
    let name_id = find_action_id(&after_open, "Name in modal");
    let _ = session
        .fill(name_id, "Ada")
        .await
        .expect("fill modal field");
    let save_id = find_action_id(&after_open, "Save");
    let after = session.click(save_id).await.expect("save modal");
    assert!(
        after.contains("saved:Ada"),
        "modal save did not land:\n{after}"
    );
    session.shutdown().await;
}

#[tokio::test]
async fn firefox_modal_dialog_fixture_accepts_fill_and_save() {
    let Some(mut run) = launch_firefox().await else {
        return;
    };
    let tree = run
        .session
        .open(&format!("{}/modal-dialog.html", run.base))
        .await
        .expect("open modal-dialog");
    let open_id = find_action_id(&tree, "Open dialog");
    let _ = run.session.click(open_id).await.expect("open modal");
    let after_open = run.session.last_tree().to_string();
    let name_id = find_action_id(&after_open, "Name in modal");
    let _ = run
        .session
        .fill(name_id, "Ada")
        .await
        .expect("fill modal field");
    let save_id = find_action_id(&after_open, "Save");
    let after = run.session.click(save_id).await.expect("save modal");
    assert!(
        after.contains("saved:Ada"),
        "modal save did not land:\n{after}"
    );
    run.session.shutdown().await;
}

#[tokio::test]
async fn chrome_combobox_shadow_fixture_exposes_the_trigger() {
    let Some((base, mut session)) = launch_chrome().await else {
        return;
    };
    let tree = session
        .open(&format!("{base}/combobox-shadow.html"))
        .await
        .expect("open combobox-shadow");
    assert!(
        tree.contains("Pick a fruit"),
        "open shadow combobox trigger must be actionable:\n{tree}"
    );
    session.shutdown().await;
}

#[tokio::test]
async fn firefox_combobox_shadow_fixture_exposes_the_trigger() {
    let Some(mut run) = launch_firefox().await else {
        return;
    };
    let tree = run
        .session
        .open(&format!("{}/combobox-shadow.html", run.base))
        .await
        .expect("open combobox-shadow");
    assert!(
        tree.contains("Pick a fruit"),
        "open shadow combobox trigger must be actionable:\n{tree}"
    );
    run.session.shutdown().await;
}

#[tokio::test]
async fn chrome_native_dialog_fixture_exposes_the_prompt_trigger() {
    let Some((base, mut session)) = launch_chrome().await else {
        return;
    };
    let tree = session
        .open(&format!("{base}/dialog.html"))
        .await
        .expect("open dialog");
    assert!(
        tree.contains("Enter code"),
        "native prompt trigger must be in the tree:\n{tree}"
    );
    session.shutdown().await;
}

#[tokio::test]
async fn firefox_native_dialog_fixture_exposes_the_prompt_trigger() {
    let Some(mut run) = launch_firefox().await else {
        return;
    };
    let tree = run
        .session
        .open(&format!("{}/dialog.html", run.base))
        .await
        .expect("open dialog");
    assert!(
        tree.contains("Enter code"),
        "native prompt trigger must be in the tree:\n{tree}"
    );
    run.session.shutdown().await;
}

#[tokio::test]
async fn firefox_bidi_closed_shadow_fixture_surfaces_inner_text() {
    let Some(mut run) = launch_firefox().await else {
        return;
    };
    let tree = run
        .session
        .open(&format!("{}/bidi-closed-shadow.html", run.base))
        .await
        .expect("open bidi-closed-shadow");
    assert!(
        tree.contains("Closed shadow paragraph."),
        "Firefox BiDi must surface closed shadow text in the tree:\n{tree}"
    );
    assert!(
        tree.contains("Closed shadow button"),
        "closed shadow control must stay actionable:\n{tree}"
    );
    run.session.shutdown().await;
}

#[tokio::test]
async fn chrome_bidi_closed_shadow_fixture_opens_with_host_and_status() {
    let Some((base, mut session)) = launch_chrome().await else {
        return;
    };
    let tree = session
        .open(&format!("{base}/bidi-closed-shadow.html"))
        .await
        .expect("open bidi-closed-shadow");
    assert!(
        tree.contains("Closed shadow host"),
        "closed shadow baseline must name the host:\n{tree}"
    );
    assert!(
        tree.contains("idle"),
        "light DOM status must settle:\n{tree}"
    );
    session.shutdown().await;
}
