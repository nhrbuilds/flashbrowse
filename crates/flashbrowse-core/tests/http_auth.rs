//! A basic auth challenge is answered with the credentials the caller gave.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use flashbrowse_core::{BrowserEngine, EngineSession, EngineSessionConfig, SessionConfig};

const PAGE: &str = "<!doctype html><html><body><p>PROTECTED PAGE</p></body></html>";

/// The base64 of "user:pass", which is what a basic auth header carries.
const CREDENTIALS: &str = "Basic dXNlcjpwYXNz";

fn start_server() -> (String, Arc<AtomicBool>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    listener.set_nonblocking(true).expect("nonblocking");
    let port = listener.local_addr().expect("addr").port();
    let stop = Arc::new(AtomicBool::new(false));
    let stop_flag = stop.clone();
    std::thread::spawn(move || {
        while !stop_flag.load(Ordering::Relaxed) {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    let _ = stream.set_nonblocking(false);
                    let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                    let mut buf = [0u8; 4096];
                    let mut seen = 0usize;
                    while seen < buf.len() {
                        match stream.read(&mut buf[seen..]) {
                            Ok(0) => break,
                            Ok(n) => {
                                seen += n;
                                if buf[..seen].windows(4).any(|w| w == b"\r\n\r\n") {
                                    break;
                                }
                            }
                            Err(_) => break,
                        }
                    }
                    if seen == 0 {
                        continue;
                    }
                    let request = String::from_utf8_lossy(&buf[..seen]).to_string();
                    let authorized = request.contains(CREDENTIALS);
                    let (status, headers, body) = if authorized {
                        ("200 OK", "", PAGE)
                    } else {
                        (
                            "401 Unauthorized",
                            "WWW-Authenticate: Basic realm=\"flashbrowse\"\r\n",
                            "<!doctype html><html><body><p>denied</p></body></html>",
                        )
                    };
                    let head = format!(
                        "HTTP/1.1 {status}\r\nContent-Type: text/html; charset=utf-8\r\n{headers}Content-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    );
                    let _ = stream.write_all(head.as_bytes());
                    let _ = stream.write_all(body.as_bytes());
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

#[tokio::test]
async fn a_basic_auth_challenge_is_answered() {
    if flashbrowse_cdp::test_support::skip_no_chrome() {
        return;
    }
    let (url, _stop) = start_server();
    let config = EngineSessionConfig {
        base: SessionConfig {
            engine: BrowserEngine::Chrome,
            ..SessionConfig::default()
        },
        ..EngineSessionConfig::default()
    };
    let mut session = EngineSession::launch(config).await.expect("launch");
    let tree = session
        .open_with_http_auth(&url, "user", "pass")
        .await
        .expect("open behind basic auth");
    assert!(
        tree.contains("PROTECTED PAGE"),
        "the protected page must be reached: {tree}"
    );
    session.shutdown().await;
}
