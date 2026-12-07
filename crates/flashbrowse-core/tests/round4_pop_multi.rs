//! Every popup a page opens has to be tracked and reachable.
//!
//! Chrome blocks the second and the later `window.open` of one click, so a
//! page that opens five windows at once lost four of them: the browser
//! never created them, so the tracker never saw them and the caller could
//! not reach them. The Chrome session now starts without the popup blocker,
//! and the tracker keeps the siblings of a popup it handed out, so every
//! window of the click is tracked on its own.

use std::collections::HashSet;
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::thread::JoinHandle;
use std::time::Duration;

use flashbrowse_core::{EngineSession, EngineSessionConfig, SessionConfig};

const OPENER_PAGE: &str = r#"<!doctype html><html><body>
<h1>Opener</h1>
<button id="open">Open five windows</button>
<script>
window.__results = [];
document.getElementById('open').addEventListener('click', function () {
  window.__results.push('click');
  for (var i = 0; i < 5; i++) {
    var w = window.open('/popup' + i, '_blank');
    window.__results.push(i + '=' + (w ? 'ok' : 'null'));
  }
});
</script>
</body></html>"#;

const POPUP_PAGE: &str = "<!doctype html><html><body><h1>Popup</h1></body></html>";

/// A local server that answers the opener page and the popup pages.
struct PopupServer {
    port: u16,
    thread: Option<JoinHandle<()>>,
}

impl PopupServer {
    fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = listener.local_addr().expect("addr").port();
        let thread = std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { break };
                let mut request = String::new();
                {
                    let mut reader = BufReader::new(stream.try_clone().expect("clone"));
                    let mut line = String::new();
                    while reader.read_line(&mut line).unwrap_or(0) > 0 {
                        let trimmed = line.trim_end();
                        if trimmed.is_empty() {
                            break;
                        }
                        request.push_str(trimmed);
                        request.push('\n');
                        line.clear();
                    }
                }
                let body = if request.starts_with("GET /popup") {
                    POPUP_PAGE
                } else {
                    OPENER_PAGE
                };
                let _ = write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = stream.flush();
            }
        });
        Self {
            port,
            thread: Some(thread),
        }
    }

    fn url(&self, path: &str) -> String {
        format!("http://127.0.0.1:{}{}", self.port, path)
    }
}

impl Drop for PopupServer {
    fn drop(&mut self) {
        let _ = self.thread.take();
    }
}

/// The action id of the first line that carries the given text.
fn action_id_for(tree: &str, needle: &str) -> Option<u32> {
    tree.lines()
        .filter(|line| line.contains(needle))
        .filter_map(|line| {
            let start = line.find('[')? + 1;
            let end = line[start..].find(']')? + start;
            line[start..end].parse::<u32>().ok()
        })
        .next()
}

/// The five popups of one click are created, tracked and reachable.
#[tokio::test]
async fn every_popup_of_one_click_is_tracked_and_reachable() {
    if flashbrowse_cdp::test_support::skip_no_chrome() {
        return;
    }
    let server = PopupServer::start();
    let config = EngineSessionConfig::from(SessionConfig::default());
    let mut session = EngineSession::launch(config.clone()).await.expect("launch");

    let page_url = server.url("/opener");
    let tree = session.open(&page_url).await.expect("open the opener page");
    let button = action_id_for(&tree, "Open five windows").expect("the opener button");

    session
        .click(button)
        .await
        .expect("click the opener button");

    // The popups appear one after the other, so the listing is polled.
    let mut opener_id = String::new();
    let mut popups: Vec<String> = Vec::new();
    for _ in 0..150 {
        let tabs = session.list_tabs().await.expect("list tabs");
        let page_tab = tabs
            .iter()
            .find(|tab| tab.url == page_url)
            .expect("the opener page is still a tab");
        opener_id = page_tab.target_id.clone();
        popups = tabs
            .iter()
            .filter(|tab| tab.opener_id.as_deref() == Some(opener_id.as_str()))
            .map(|tab| tab.target_id.clone())
            .collect();
        if popups.len() >= 5 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(
        popups.len(),
        5,
        "Chrome must create every popup the page opened, got {popups:?}"
    );

    // The page itself must see five windows, so the browser did not block
    // the calls.
    let results = session
        .evaluate("window.__results ? window.__results.join(',') : 'missing'")
        .await
        .expect("evaluate the opener page");
    assert_eq!(
        results.as_str(),
        Some("click,0=ok,1=ok,2=ok,3=ok,4=ok"),
        "the page must open all five windows"
    );

    // Every popup is tracked on its own. The tracker hands out one popup at
    // a time, so the siblings have to survive the first hand out.
    let mut existing: HashSet<String> = HashSet::new();
    existing.insert(opener_id.clone());
    let mut tracked: Vec<String> = Vec::new();
    for _ in 0..5 {
        let popup = session
            .take_popup_for(&opener_id, &existing)
            .expect("the tracker must hold the next popup");
        existing.insert(popup.target_id.clone());
        tracked.push(popup.target_id.clone());
    }
    let unique: HashSet<&String> = tracked.iter().collect();
    assert_eq!(
        unique.len(),
        5,
        "every popup must be tracked on its own, got {tracked:?}"
    );
    let popup_set: HashSet<String> = popups.iter().cloned().collect();
    let tracked_set: HashSet<String> = tracked.iter().cloned().collect();
    assert_eq!(
        tracked_set, popup_set,
        "the tracker must hold exactly the popups the browser created"
    );

    // A tracked popup is reachable: the session can attach to it.
    let first = tracked.first().expect("a tracked popup").clone();
    session
        .select_tab(&first, &config)
        .await
        .expect("select the popup tab");
    assert!(
        session.current_url().contains("/popup"),
        "the session must sit on the popup, got {:?}",
        session.current_url()
    );

    session.shutdown().await;
}
