//! A navigation that does not reach a new document must not report the
//! previous page's tree as its result, on Firefox either.
//!
//! The server answers `204 No Content`, or a body that is not a document,
//! and the browser stays on the page it was already showing. The tree that
//! comes back then belongs to the PREVIOUS page.

use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;

use flashbrowse_core::{
    BrowserEngine, CoreError, EngineSession, EngineSessionConfig, SessionConfig,
};

/// One Firefox at a time: the browser needs a lot of threads and the
/// machine cannot carry two of them at once.
static FIREFOX_SESSION_LOCK: std::sync::LazyLock<tokio::sync::Mutex<()>> =
    std::sync::LazyLock::new(|| tokio::sync::Mutex::new(()));

/// Serve one raw response, whatever it is, and answer every request with it.
fn raw_server(response: &'static str) -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = listener.local_addr().expect("addr").port();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
            {
                let mut reader = BufReader::new(stream.try_clone().expect("clone"));
                let mut line = String::new();
                while reader.read_line(&mut line).unwrap_or(0) > 0 {
                    if line.trim_end().is_empty() {
                        break;
                    }
                    line.clear();
                }
            }
            let _ = stream.write_all(response.as_bytes());
            let _ = stream.flush();
        }
    });
    port
}

/// A server that answers every request with the same page.
fn page_server(body: &'static str) -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = listener.local_addr().expect("addr").port();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
            {
                let mut reader = BufReader::new(stream.try_clone().expect("clone"));
                let mut line = String::new();
                while reader.read_line(&mut line).unwrap_or(0) > 0 {
                    if line.trim_end().is_empty() {
                        break;
                    }
                    line.clear();
                }
            }
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(response.as_bytes());
            let _ = stream.flush();
        }
    });
    port
}

const PAGE: &str = "<!doctype html><html><body><h1>Page A</h1><button>AAA</button></body></html>";

/// The Firefox session, or nothing when Firefox is not installed.
async fn firefox_session() -> Option<EngineSession> {
    let config = EngineSessionConfig {
        base: SessionConfig {
            engine: BrowserEngine::Firefox,
            ..SessionConfig::default()
        },
        ..EngineSessionConfig::default()
    };
    match EngineSession::launch(config).await {
        Ok(session) => Some(session),
        Err(error) => {
            if std::env::var("FLASHBROWSE_REQUIRE_FIREFOX").as_deref() == Ok("1") {
                panic!("Firefox is required but could not be launched: {error}");
            }
            eprintln!("skipping: Firefox could not be launched ({error})");
            None
        }
    }
}

#[tokio::test]
async fn firefox_refuses_a_navigation_that_never_left_the_page() {
    let _guard = FIREFOX_SESSION_LOCK.lock().await;
    let Some(mut session) = firefox_session().await else {
        return;
    };

    let page_port = page_server(PAGE);
    let first = session
        .open(&format!("http://127.0.0.1:{page_port}/"))
        .await
        .expect("the first page must open");
    assert!(
        first.contains("Page A"),
        "the first tree must show the page"
    );

    for (name, response) in [
        ("204", "HTTP/1.1 204 No Content\r\nConnection: close\r\n\r\n"),
        (
            "octet-stream",
            "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Length: 5\r\nConnection: close\r\n\r\nhello",
        ),
    ] {
        let port = raw_server(response);
        let url = format!("http://127.0.0.1:{port}/");
        match session.open(&url).await {
            Ok(tree) => panic!(
                "{name}: the navigation must not report the previous page's tree, got:\n{tree}"
            ),
            Err(CoreError::NavigationStale { requested, shown, .. }) => {
                assert_eq!(requested, url, "the error must name the requested URL");
                assert!(
                    shown.contains(&page_port.to_string()),
                    "the error must name the page the browser is still showing, got {shown}"
                );
            }
            // Firefox refuses some of these navigations itself, before the
            // session can compare the documents. That is an explicit
            // failure too, and it never reports the previous page.
            Err(other) => {
                eprintln!("{name}: Firefox refused the navigation itself: {other:?}");
            }
        }
    }
    session.shutdown().await;
}

#[tokio::test]
async fn firefox_reaches_a_new_page_and_keeps_the_fragment_navigation_working() {
    let _guard = FIREFOX_SESSION_LOCK.lock().await;
    let Some(mut session) = firefox_session().await else {
        return;
    };

    let first_port = page_server(PAGE);
    let second_port =
        page_server("<!doctype html><html><body><h1>Page B</h1><button>BBB</button></body></html>");
    session
        .open(&format!("http://127.0.0.1:{first_port}/"))
        .await
        .expect("the first page must open");
    let second = session
        .open(&format!("http://127.0.0.1:{second_port}/"))
        .await
        .expect("the second page must open");
    assert!(second.contains("Page B"), "the tree must show the new page");
    assert!(
        !second.contains("Page A"),
        "the tree must not show the previous page, got:\n{second}"
    );

    let fragment = session
        .open(&format!("http://127.0.0.1:{second_port}/#section"))
        .await
        .expect("a fragment navigation must not be refused");
    assert!(fragment.contains("Page B"), "the tree must show the page");
    session.shutdown().await;
}
