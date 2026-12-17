//! A navigation whose load event waits for a child frame.
//!
//! The top-level `load` event waits for subframes, so a page whose frame is slow
//! makes `browsingContext.navigate` outlast its budget even though the document
//! itself is there. Accepting that timeout without looking would return a tree
//! with the frame's text missing, so the navigate probes the document and its
//! frames before it accepts, and a page that never commits is still a timeout.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::time::Duration;

use flashbrowse_bidi::error::BidiError;
use flashbrowse_bidi::launcher::{find_firefox, launch_connected_firefox, FirefoxLaunchOptions};
use flashbrowse_bidi::protocol::{browsing_context, script, session};

const PAGE: &str = "<!doctype html><html><body><p>PAGE-TEXT</p><iframe src=\"/slow-frame.html\"></iframe></body></html>";
const FRAME: &str = "<!doctype html><html><body><p>FRAME-TEXT</p></body></html>";

/// How long the frame's document takes to arrive. It is well past the navigate
/// budget this test passes, so the load event really is deferred by the frame,
/// and it fits inside the probe's three second frame grace, so a machine that
/// commits slowly still accepts the document once the frame settles instead of
/// reporting a timeout for a page that committed.
const FRAME_DELAY: Duration = Duration::from_millis(2_500);

fn serve() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = listener.local_addr().expect("addr").port();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(stream) = stream else { continue };
            std::thread::spawn(move || handle(stream));
        }
    });
    format!("http://127.0.0.1:{port}")
}

fn handle(mut stream: std::net::TcpStream) {
    let mut buf = [0u8; 4096];
    let mut request = String::new();
    loop {
        match stream.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                request.push_str(&String::from_utf8_lossy(&buf[..n]));
                if request.contains("\r\n\r\n") {
                    break;
                }
            }
            Err(_) => break,
        }
    }
    let path = request
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .unwrap_or("/");
    match path {
        "/slow-frame.html" => {
            std::thread::sleep(FRAME_DELAY);
            respond(&mut stream, FRAME);
        }
        // Never answers, so the navigation never commits.
        "/never.html" => std::thread::sleep(Duration::from_secs(30)),
        // A page with no frames, used to warm the browser first.
        "/warm.html" => respond(
            &mut stream,
            "<!doctype html><html><body><p>WARM</p></body></html>",
        ),
        _ => respond(&mut stream, PAGE),
    }
}

fn respond(stream: &mut std::net::TcpStream, body: &str) {
    let head = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    let _ = stream.write_all(head.as_bytes());
    let _ = stream.write_all(body.as_bytes());
    let _ = stream.flush();
}

fn firefox_available(test_name: &str) -> bool {
    match find_firefox(None) {
        Ok(_) => true,
        Err(error) if std::env::var("FLASHBROWSE_REQUIRE_FIREFOX").as_deref() == Ok("1") => {
            panic!("{test_name} requires Firefox, but discovery failed: {error:?}");
        }
        Err(error) => {
            eprintln!("skipping {test_name}: Firefox not found ({error:?})");
            false
        }
    }
}

/// The load event is still pending when the budget expires because the frame is
/// slow, and the navigation is accepted with the frame's text present.
#[tokio::test]
async fn a_deferred_load_event_is_not_a_navigation_failure() {
    if !firefox_available("a_deferred_load_event_is_not_a_navigation_failure") {
        return;
    }
    let base = serve();
    let (mut firefox, client) = launch_connected_firefox(FirefoxLaunchOptions::default())
        .await
        .expect("launch Firefox");
    session::new(&client).await.expect("session.new");
    let tab = browsing_context::create(&client, "tab", None, None)
        .await
        .expect("a tab");

    // Warm the browser first. A cold first navigation can outlast any budget
    // on a slow runner, and that cold start is what the retry exists for; this
    // test is about the deferred load event, so the browser must be warm before
    // the navigation it measures.
    browsing_context::navigate_with_timeout(
        &client,
        &tab,
        &format!("{base}/warm.html"),
        "complete",
        Duration::from_secs(10),
    )
    .await
    .expect("warm the browser");

    // The frame needs FRAME_DELAY, so a one second budget expires first.
    let result = browsing_context::navigate_with_timeout(
        &client,
        &tab,
        &format!("{base}/page.html"),
        "complete",
        Duration::from_secs(1),
    )
    .await;
    assert!(
        result.is_ok(),
        "a committed document must not be reported as a navigation failure: {result:?}"
    );

    let read = script::evaluate(
        &client,
        &tab,
        "JSON.stringify({page: document.body.innerText, \
         frame: (document.querySelector('iframe')?.contentDocument?.body?.innerText ?? null)})",
        false,
    )
    .await
    .expect("read the page and its frame");
    let text = read.value.as_str().expect("a JSON string").to_string();
    assert!(
        text.contains("PAGE-TEXT"),
        "the page's own text must be there: {text}"
    );
    assert!(
        text.contains("FRAME-TEXT"),
        "the frame's text must be there, or the accept dropped it silently: {text}"
    );

    drop(client);
    firefox.shutdown().await;
}

/// A navigation that never commits is still a timeout, because the probe finds
/// nothing of the requested document to accept.
#[tokio::test]
async fn a_page_that_never_commits_is_still_a_timeout() {
    if !firefox_available("a_page_that_never_commits_is_still_a_timeout") {
        return;
    }
    let base = serve();
    let (mut firefox, client) = launch_connected_firefox(FirefoxLaunchOptions::default())
        .await
        .expect("launch Firefox");
    session::new(&client).await.expect("session.new");
    let tab = browsing_context::create(&client, "tab", None, None)
        .await
        .expect("a tab");

    let result = browsing_context::navigate_with_timeout(
        &client,
        &tab,
        &format!("{base}/never.html"),
        "complete",
        Duration::from_millis(300),
    )
    .await;
    assert!(
        matches!(result, Err(BidiError::Timeout { .. })),
        "a page that never commits is a timeout, not an accepted navigation: {result:?}"
    );

    drop(client);
    firefox.shutdown().await;
}
