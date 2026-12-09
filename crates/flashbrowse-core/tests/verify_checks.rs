//! What a value check and a text check mean.
//!
//! A value check reads the value of an element, and an element that is not a
//! form control has no value: the check fails instead of passing on the text
//! the element happens to contain. A pattern is matched against the whole
//! visible text, so `^` and `$` anchor the text and not one line of it.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use flashbrowse_core::{
    BrowserEngine, EngineSession, EngineSessionConfig, ResourcePolicy, SessionConfig, Target,
    ValueExpect, VerifyCheck,
};

const PAGE: &str = r##"<!doctype html>
<html><body style="margin:0">
<p id="first">alpha</p>
<p id="second">beta</p>
<pre id="out">out</pre>
<input id="field" type="text" value="typed">
<div id="editable" contenteditable="true">edited</div>
</body></html>"##;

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

#[tokio::test]
async fn chrome_a_value_check_fails_on_an_element_that_has_no_value() {
    if !chrome_available() {
        return;
    }
    let (url, _stop) = start_server();
    let mut session = launch(BrowserEngine::Chrome).await;
    session.open(&url).await.expect("open");

    let checks = vec![
        VerifyCheck::value(Target::Selector("#out".to_string()), ValueExpect::NonEmpty),
        VerifyCheck::value(
            Target::Selector("#field".to_string()),
            ValueExpect::NonEmpty,
        ),
        VerifyCheck::value(
            Target::Selector("#editable".to_string()),
            ValueExpect::Equals("edited".to_string()),
        ),
    ];
    let report = session.verify(&checks).await.expect("verify");
    assert!(
        !report.checks[0].ok,
        "a pre is not a form control, so it has no value: {:?}",
        report.checks[0]
    );
    assert!(
        report.checks[0].value.is_none(),
        "the text of the element must not be reported as its value: {:?}",
        report.checks[0]
    );
    assert!(
        report.checks[1].ok,
        "an input holds a value: {:?}",
        report.checks[1]
    );
    assert!(
        report.checks[2].ok,
        "an editable element holds its text as its value: {:?}",
        report.checks[2]
    );
    assert!(!report.all_ok, "one failed check must fail the report");

    session.shutdown().await;
}

#[tokio::test]
async fn chrome_a_text_pattern_is_matched_against_the_whole_visible_text() {
    if !chrome_available() {
        return;
    }
    let (url, _stop) = start_server();
    let mut session = launch(BrowserEngine::Chrome).await;
    session.open(&url).await.expect("open");

    let checks = vec![
        VerifyCheck::text_visible("^alpha$", true),
        VerifyCheck::text_visible("alpha", false),
        VerifyCheck::text_visible("(?m)^alpha$", true),
    ];
    let report = session.verify(&checks).await.expect("verify");
    assert!(
        !report.checks[0].ok,
        "^alpha$ must not match one line of a longer text: {:?}",
        report.checks[0]
    );
    assert!(
        report.checks[1].ok,
        "plain text still counts the lines that contain it: {:?}",
        report.checks[1]
    );
    assert!(
        report.checks[2].ok,
        "a caller that wants a line anchor writes (?m): {:?}",
        report.checks[2]
    );

    session.shutdown().await;
}
