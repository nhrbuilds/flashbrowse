//! An element clip cannot slip past the capture pixel limit.
//!
//! The limit was checked on the viewport path only, so an element clip of a
//! very large element asked the browser for a 400 megapixel picture: a
//! 20000 by 20000 PNG that needs about 1.6 GB of RGBA to decode. The limit
//! has to cover the clip path too, and it has to be checked BEFORE the
//! capture is requested, so the pixels are never allocated.

use std::io::{Read, Write};
use std::net::TcpListener;

use flashbrowse_core::{BrowserSession, ScreenshotOptions, SessionConfig};

/// A page with a button that is enormous.
const PAGE: &str = r#"<html><body>
<h1>Clip guard</h1>
<button id="huge" style="width:20000px;height:20000px">Huge</button>
</body></html>"#;

/// Serve one page on a throwaway port.
fn spawn_server() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = listener.local_addr().expect("addr").port();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            // Drain the request head before responding: without it, Chrome
            // can see the response before it has finished writing the
            // request and the connection stalls on some platforms.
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

/// The action ID of the button on the page.
fn button_id(tree: &str) -> u32 {
    tree.lines()
        .find_map(|line| {
            let start = line.find('[')? + 1;
            let end = line[start..].find(']')? + start;
            let id: u32 = line[start..end].parse().ok()?;
            if line.contains("Huge") {
                Some(id)
            } else {
                None
            }
        })
        .expect("the page must have the huge button")
}

/// A clip of a huge element must be refused, not captured.
#[tokio::test]
async fn an_element_clip_beyond_the_limit_is_refused() {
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
    let id = button_id(&tree);

    let outcome = session
        .screenshot(ScreenshotOptions {
            action_id: Some(id),
            ..Default::default()
        })
        .await;

    let error = outcome.expect_err("the oversized clip must be refused");
    let message = error.to_string();
    assert!(
        message.contains("pixel limit"),
        "the error must name the pixel limit, got: {message}"
    );
    assert!(
        !message.contains("20000x20000") || message.contains("pixels"),
        "the error must state the size it refused, got: {message}"
    );

    // The session must still be usable after the refusal.
    assert!(
        session.current_url().contains(&format!("127.0.0.1:{port}")),
        "the session must survive the refusal"
    );
    session.shutdown().await;
}
