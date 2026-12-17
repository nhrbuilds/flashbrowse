//! Opt-in geometry and a depth limit in the snapshot.
//!
//! Both are off by default. The tests below lock the three promises: the
//! default output does not move, a geometry box agrees with what the page
//! itself reports, and a depth limit says exactly how much it left out.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use flashbrowse_core::{
    render_with_options, BrowserEngine, EngineSession, EngineSessionConfig, GeometryMap, NodeBox,
    ResourcePolicy, SemanticNode, SessionConfig, SnapshotOptions,
};

/// A page with one button at a known position.
const PAGE: &str = r##"<!doctype html>
<html><body style="margin:0">
<button id="target" style="position:absolute;left:40px;top:60px;width:200px;height:60px">Target</button>
<div style="height:400px"></div>
<main><section><p>Nested paragraph text</p></section></main>
</body></html>"##;

fn node(id: Option<u32>, role: &str, name: &str, depth: usize) -> SemanticNode {
    SemanticNode {
        action_id: id,
        inline_refs: Vec::new(),
        role: role.to_string(),
        name: name.to_string(),
        extras: vec![],
        level: None,
        node_id: "1".to_string(),
        depth,
    }
}

/// The default rendering must not move, byte for byte.
#[test]
fn default_render_is_byte_identical() {
    let nodes = vec![
        node(Some(1), "button", "Go", 0),
        node(None, "heading", "Title", 1),
        node(None, "text", "Body", 2),
    ];
    let plain = flashbrowse_core::render("T", "u", &nodes);
    let rendered = render_with_options("T", "u", &nodes, &SnapshotOptions::default(), None);
    assert_eq!(plain, rendered.text);
    assert!(!rendered.meta.truncated);
    assert_eq!(rendered.meta.omitted_nodes, 0);
}

/// A depth limit has to say exactly how much it left out.
#[test]
fn depth_limit_reports_exact_omissions() {
    let nodes = vec![
        node(Some(1), "button", "Kept", 0),
        node(None, "text", "Second level", 1),
        node(Some(2), "button", "Too deep", 2),
        node(None, "text", "", 3),
    ];
    let options = SnapshotOptions {
        max_depth: Some(1),
        ..SnapshotOptions::default()
    };
    let rendered = render_with_options("T", "u", &nodes, &options, None);
    assert!(rendered.meta.truncated);
    assert_eq!(rendered.meta.omitted_nodes, 2);
    assert_eq!(rendered.meta.omitted_text_nodes, 1);
    assert!(
        rendered
            .text
            .contains("... 2 nodes below depth 1 omitted (1 with visible text)"),
        "{}",
        rendered.text
    );
    assert!(rendered.text.contains("[1] Button: \"Kept\""));
    assert!(!rendered.text.contains("Too deep"));
}

/// A generous depth limit omits nothing and does not claim to.
#[test]
fn a_generous_depth_limit_omits_nothing() {
    let nodes = vec![
        node(Some(1), "button", "Kept", 0),
        node(None, "text", "Deep", 9),
    ];
    let options = SnapshotOptions {
        max_depth: Some(64),
        ..SnapshotOptions::default()
    };
    let rendered = render_with_options("T", "u", &nodes, &options, None);
    assert!(!rendered.meta.truncated);
    assert_eq!(rendered.meta.omitted_nodes, 0);
    assert!(!rendered.text.contains("omitted"));
}

/// A geometry box is appended to the actionable line, and nowhere else.
#[test]
fn geometry_is_appended_to_actionable_lines() {
    let mut map = GeometryMap::new();
    map.insert(
        1,
        NodeBox {
            x: 40.0,
            y: 60.0,
            width: 200.0,
            height: 60.0,
        },
    );
    let nodes = vec![
        node(Some(1), "button", "Go", 0),
        node(None, "text", "Plain", 0),
    ];
    let options = SnapshotOptions {
        geometry: true,
        ..SnapshotOptions::default()
    };
    let rendered = render_with_options("T", "u", &nodes, &options, Some(&map));
    assert!(
        rendered
            .text
            .contains("[1] Button: \"Go\" @x=40,y=60,w=200,h=60"),
        "{}",
        rendered.text
    );
    assert!(!rendered.text.contains("Text: \"Plain\" @"));
    assert_eq!(rendered.meta.geometry_nodes, 1);
}

fn start_server() -> (String, Arc<AtomicBool>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    listener.set_nonblocking(true).expect("nonblocking");
    let port = listener.local_addr().expect("addr").port();
    let stop = Arc::new(AtomicBool::new(false));
    let stop_flag = stop.clone();
    std::thread::spawn(move || {
        while !stop_flag.load(Ordering::Relaxed) {
            match listener.accept() {
                Ok((stream, _)) => {
                    std::thread::spawn(move || serve(stream));
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(_) => break,
            }
        }
    });
    (format!("http://127.0.0.1:{port}/"), stop)
}

fn serve(mut stream: std::net::TcpStream) {
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_read_timeout(Some(Duration::from_secs(10)));
    let mut buf = [0u8; 4096];
    let mut req = String::new();
    loop {
        let n = match stream.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(_) => break,
        };
        req.push_str(&String::from_utf8_lossy(&buf[..n]));
        if req.contains("\r\n\r\n") || req.contains("\n\n") {
            break;
        }
    }
    if req.is_empty() {
        return;
    }
    let head = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        PAGE.len()
    );
    let _ = stream.write_all(head.as_bytes());
    let _ = stream.write_all(PAGE.as_bytes());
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

/// Firefox launches a full browser plus the BiDi handshake, so only one
/// Firefox session runs at a time.
static FIREFOX_SESSION_LOCK: std::sync::LazyLock<tokio::sync::Mutex<()>> =
    std::sync::LazyLock::new(|| tokio::sync::Mutex::new(()));

async fn launch(engine: BrowserEngine) -> EngineSession {
    let config = EngineSessionConfig {
        base: SessionConfig {
            engine,
            resource_policy: ResourcePolicy::FullRender,
            ..SessionConfig::default()
        },
        ..EngineSessionConfig::default()
    };
    EngineSession::launch(config).await.expect("launch")
}

/// The four numbers of a `@x=..,y=..,w=..,h=..` suffix.
fn parse_geometry(line: &str) -> Option<(f64, f64, f64, f64)> {
    let start = line.find("@x=")?;
    let rest = &line[start + 3..];
    let end = rest.find(' ').unwrap_or(rest.len());
    let mut values = [0.0f64; 4];
    for (index, part) in rest[..end].split(',').enumerate() {
        let number = part.rsplit('=').next()?;
        let slot = values.get_mut(index)?;
        *slot = number.parse::<f64>().ok()?;
    }
    Some((values[0], values[1], values[2], values[3]))
}

/// The measured box must agree with the page itself, within one pixel.
async fn geometry_matches_the_page_rect(engine: BrowserEngine) {
    let (url, _stop) = start_server();
    let mut session = launch(engine).await;
    session.open(&url).await.expect("open");

    let plain = session.rebuild_tree().await.expect("plain tree");
    session.set_snapshot_options(SnapshotOptions {
        geometry: true,
        ..SnapshotOptions::default()
    });
    let measured = session.rebuild_tree().await.expect("measured tree");
    let line = measured
        .lines()
        .find(|line| line.contains("Button: \"Target\""))
        .expect("the target line");
    let (x, y, w, h) = parse_geometry(line).expect("a geometry suffix");

    let reported = session
        .evaluate("JSON.stringify(document.getElementById('target').getBoundingClientRect())")
        .await
        .expect("rect");
    let text = reported.as_str().unwrap_or("{}").to_string();
    let rect: serde_json::Value = serde_json::from_str(&text).expect("rect json");
    let expect_x = rect.get("x").and_then(|v| v.as_f64()).expect("rect x");
    let expect_y = rect.get("y").and_then(|v| v.as_f64()).expect("rect y");
    let expect_w = rect
        .get("width")
        .and_then(|v| v.as_f64())
        .expect("rect width");
    let expect_h = rect
        .get("height")
        .and_then(|v| v.as_f64())
        .expect("rect height");
    assert!(
        (x - expect_x).abs() <= 1.0,
        "x must agree with the page: {x} vs {expect_x} in {line}"
    );
    assert!(
        (y - expect_y).abs() <= 1.0,
        "y must agree with the page: {y} vs {expect_y} in {line}"
    );
    assert!(
        (w - expect_w).abs() <= 1.0,
        "width must agree with the page: {w} vs {expect_w} in {line}"
    );
    assert!(
        (h - expect_h).abs() <= 1.0,
        "height must agree with the page: {h} vs {expect_h} in {line}"
    );

    // Asking for nothing extra must give the tree back unchanged.
    session.set_snapshot_options(SnapshotOptions::default());
    let plain_again = session.rebuild_tree().await.expect("plain tree again");
    assert_eq!(plain, plain_again);

    session.shutdown().await;
}

#[tokio::test]
async fn chrome_geometry_matches_the_page_rect() {
    if !chrome_available() {
        return;
    }
    geometry_matches_the_page_rect(BrowserEngine::Chrome).await;
}

#[tokio::test]
async fn firefox_geometry_matches_the_page_rect() {
    if !firefox_available() {
        return;
    }
    let _guard = FIREFOX_SESSION_LOCK.lock().await;
    geometry_matches_the_page_rect(BrowserEngine::Firefox).await;
}

/// A page whose button sits under a transformed ancestor.
///
/// The transform is on the parent, which is the case the old measurement
/// got wrong: it read the box of the button itself and only looked for a
/// transform on the button.
const TRANSFORMED: &str = r##"<!doctype html><html><body style="margin:0">
<div style="position:absolute;left:100px;top:100px;transform:rotate(20deg) scale(1.4);transform-origin:0 0;width:200px;height:120px">
<button id="spun" style="position:absolute;left:20px;top:30px;width:120px;height:40px">Spun</button>
</div></body></html>"##;

/// A `data:` url for a page, so a test needs no server.
fn data_url(html: &str) -> String {
    let mut out = String::from("data:text/html;charset=utf-8,");
    for byte in html.bytes() {
        match byte {
            b'A'..=b'Z'
            | b'a'..=b'z'
            | b'0'..=b'9'
            | b'-'
            | b'_'
            | b'.'
            | b'~'
            | b' '
            | b'!'
            | b'('
            | b')'
            | b'*'
            | b'\'' => out.push(byte as char),
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

/// A box under a transformed ancestor must describe where the element is
/// drawn.
///
/// The quad is turned by the ancestor's transform, so the box is the
/// smallest one that holds all four corners. Two corners of the quad would
/// describe the transformed edges instead, which is not the box a reader or
/// a click sees.
#[tokio::test]
async fn chrome_geometry_follows_a_transformed_ancestor() {
    if !chrome_available() {
        return;
    }
    let mut session = launch(BrowserEngine::Chrome).await;
    session
        .open(&data_url(TRANSFORMED))
        .await
        .expect("open the transformed page");
    session.set_snapshot_options(SnapshotOptions {
        geometry: true,
        ..SnapshotOptions::default()
    });
    let measured = session.rebuild_tree().await.expect("measured tree");
    let line = measured
        .lines()
        .find(|line| line.contains("Button: \"Spun\""))
        .unwrap_or_else(|| panic!("the spun button must be in the tree: {measured}"));
    let (x, y, w, h) = parse_geometry(line).expect("a geometry suffix");

    let reported = session
        .evaluate("JSON.stringify(document.getElementById('spun').getBoundingClientRect())")
        .await
        .expect("rect");
    let text = reported.as_str().unwrap_or("{}").to_string();
    let rect: serde_json::Value = serde_json::from_str(&text).expect("rect json");
    let expect_x = rect.get("x").and_then(|v| v.as_f64()).expect("rect x");
    let expect_y = rect.get("y").and_then(|v| v.as_f64()).expect("rect y");
    let expect_w = rect
        .get("width")
        .and_then(|v| v.as_f64())
        .expect("rect width");
    let expect_h = rect
        .get("height")
        .and_then(|v| v.as_f64())
        .expect("rect height");
    for (name, measured, expected) in [
        ("x", x, expect_x),
        ("y", y, expect_y),
        ("width", w, expect_w),
        ("height", h, expect_h),
    ] {
        assert!(
            (measured - expected).abs() <= 1.0,
            "{name} must agree with the drawn box: {measured} vs {expected} in {line}"
        );
    }

    session.shutdown().await;
}

/// A depth limit on a real page must report what it left out.
async fn depth_limit_reports_omissions_on_a_page(engine: BrowserEngine) {
    let (url, _stop) = start_server();
    let mut session = launch(engine).await;
    session.open(&url).await.expect("open");
    let full = session.rebuild_tree().await.expect("full tree");

    session.set_snapshot_options(SnapshotOptions {
        max_depth: Some(0),
        ..SnapshotOptions::default()
    });
    let limited = session.rebuild_tree().await.expect("limited tree");
    let meta = session.snapshot_meta();
    assert!(meta.truncated, "a depth limit must be reported");
    assert!(meta.omitted_nodes > 0);
    assert!(
        limited.contains(&format!(
            "omitted ({} with visible text)",
            meta.omitted_text_nodes
        )),
        "{limited}"
    );
    // The report line is not part of the tree, so the comparison counts the
    // lines the page itself produced.
    let tree_lines = |tree: &str| {
        tree.lines()
            .filter(|line| !line.starts_with("... "))
            .count()
    };
    assert!(
        tree_lines(&limited) < tree_lines(&full),
        "a depth limit must shrink the tree"
    );

    session.shutdown().await;
}

#[tokio::test]
async fn chrome_depth_limit_reports_omissions() {
    if !chrome_available() {
        return;
    }
    depth_limit_reports_omissions_on_a_page(BrowserEngine::Chrome).await;
}

#[tokio::test]
async fn firefox_depth_limit_reports_omissions() {
    if !firefox_available() {
        return;
    }
    let _guard = FIREFOX_SESSION_LOCK.lock().await;
    depth_limit_reports_omissions_on_a_page(BrowserEngine::Firefox).await;
}

/// A page whose structure changes under a section scope.
const RENAMED: &str = r##"<!doctype html><html><body>
<nav><a href="#top">Nav link</a></nav>
<main><button id="go" onclick="document.querySelector('nav').remove();document.getElementById('out').textContent='action ran'">Go</button><p id="out"></p></main>
</body></html>"##;

/// A section the action removed answers with the page and a note, not with a
/// success that carries no tree.
///
/// Handles are positional, so the same action also renames every section
/// after the one it removed. Either way the caller asked for a region of the
/// page the action produced, and a tree with nothing in it would read as "the
/// action did nothing".
#[tokio::test]
async fn chrome_act_with_a_section_the_action_removed_returns_the_page() {
    if !chrome_available() {
        return;
    }
    let mut session = launch(BrowserEngine::Chrome).await;
    session
        .open(&data_url(RENAMED))
        .await
        .expect("open the rename page");
    // `s1` is the nav, `s2` the main. Removing the nav makes `s2` vanish and
    // renames main to `s1`.
    session.set_snapshot_options(SnapshotOptions {
        section: Some(2),
        ..SnapshotOptions::default()
    });
    let scoped = session.rebuild_tree().await.expect("the scoped tree");
    assert!(
        scoped.contains("Go"),
        "the section holds the button: {scoped}"
    );
    let id = scoped
        .lines()
        .find_map(|line| {
            let start = line.find('[')? + 1;
            let end = line[start..].find(']')? + start;
            line.contains("Go")
                .then(|| line[start..end].parse::<u32>().ok())?
        })
        .expect("the button carries an action id");
    let after = session.click(id).await.expect("the click");
    assert!(
        after.contains("the whole page"),
        "a scope the action removed must say so and hand back the page: {after}"
    );
    assert!(
        after.contains("action ran"),
        "the page the action produced is the tree: {after}"
    );
    assert!(
        !after.contains("nothing is scoped. The action itself ran to completion. The tree above is the whole page.]["),
        "the note is printed once: {after}"
    );
    session.shutdown().await;
}
