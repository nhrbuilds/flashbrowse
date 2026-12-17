//! A click must not wait for a viewport the session is not showing.
//!
//! The actionability poll used to stop at a hard-coded 1280x800 rectangle:
//! any target past x=1280 or y=800 could never look visible, so the poll ran
//! to its five second deadline and only then clicked. `browser_emulate` makes
//! the real viewport arbitrary, so the rectangle is not the session's
//! viewport at all. The regression was measured at 61x (82 ms to 5049 ms) on
//! an 1800x1000 viewport.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::time::{Duration, Instant};

use flashbrowse_core::{BrowserSession, EmulationOptions, SessionConfig, ViewportOptions};

/// A button that sits past 1280x800 of an 1800x1000 viewport.
const PAGE: &str = r#"<!doctype html><html><body style="margin:0">
<button id="far" style="position:absolute;left:1700px;top:920px;width:60px;height:40px"
  onclick="document.getElementById('hit').textContent='hit'">Far</button>
<p id="hit"></p>
</body></html>"#;

fn spawn_server() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = listener.local_addr().expect("addr").port();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let mut buf = [0u8; 4096];
            let mut request = String::new();
            loop {
                let n = match stream.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => n,
                    Err(_) => break,
                };
                request.push_str(&String::from_utf8_lossy(&buf[..n]));
                if request.contains("\r\n\r\n") || request.contains("\n\n") {
                    break;
                }
            }
            if request.is_empty() {
                continue;
            }
            let body = PAGE.as_bytes();
            let head = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            let _ = stream.write_all(head.as_bytes());
            let _ = stream.write_all(body);
            let _ = stream.flush();
        }
    });
    port
}

/// The action ID of the button named "Far".
fn far_button(tree: &str) -> u32 {
    tree.lines()
        .find_map(|line| {
            let start = line.find('[')? + 1;
            let end = line[start..].find(']')? + start;
            let id: u32 = line[start..end].parse().ok()?;
            line.contains("Far").then_some(id)
        })
        .expect("the page must expose the far button")
}

/// A click past 1280x800 in an emulated 1800x1000 viewport lands at once.
#[tokio::test]
async fn an_emulated_viewport_click_is_not_held_for_a_stale_limit() {
    if flashbrowse_cdp::test_support::skip_no_chrome() {
        return;
    }
    let port = spawn_server();
    let mut session = BrowserSession::launch(SessionConfig::default())
        .await
        .expect("launch");
    let tree = session
        .open(&format!("http://127.0.0.1:{port}/"))
        .await
        .expect("open the page");
    let id = far_button(&tree);

    session
        .emulate(EmulationOptions {
            viewport: Some(ViewportOptions {
                width: 1800,
                height: 1000,
                device_scale_factor: 1.0,
                mobile: false,
            }),
            ..EmulationOptions::default()
        })
        .await
        .expect("emulate the viewport");
    let tree = session.rebuild_tree().await.expect("tree after emulate");
    let id_after = far_button(&tree);

    let started = Instant::now();
    session.click(id_after).await.expect("the far click");
    let elapsed = started.elapsed();

    // The element is inside the real viewport, so there is nothing to wait
    // for. The old predicate could only be satisfied by timing out, which
    // cost about five seconds.
    assert!(
        elapsed < Duration::from_millis(2500),
        "a click inside the emulated viewport must not wait out the actionability deadline: {elapsed:?}"
    );
    assert_eq!(
        session
            .evaluate("document.getElementById('hit').textContent")
            .await
            .ok()
            .and_then(|value| value.as_str().map(str::to_string))
            .unwrap_or_default(),
        "hit",
        "the click must reach the element, not merely return"
    );

    // The button keeps its id across the rebuild that follows the click.
    let _ = id;
    session.shutdown().await;
}
