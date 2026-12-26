//! Fault injection at the page level: a server that hangs or truncates.
//!
//! The point is not what the tree looks like for a broken page, it is that a
//! broken page cannot hang the session or leave it unusable. Every test also
//! asserts the fault really was injected, because a test that never reached the
//! server would pass for the wrong reason.
//!
//! Each server serves a body only it serves, so a response identifies its
//! origin. That was added after a flake that failed five runs in six under
//! parallel load and never alone: the fixture used to answer sockets that had
//! sent no request, and Chrome could match a stale buffered response to a
//! later navigation, so a stopped server appeared to serve a URL it never
//! received. The fixture no longer answers a socket that sent nothing, and a
//! distinct body per server means any other responder is caught rather than
//! mistaken for ours.

mod common;

use std::time::{Duration, Instant};

use common::fault_server::{FaultServer, Mode};
use flashbrowse_core::{BrowserSession, SessionConfig};

/// Worst case for one `open` against a server that never answers, derived from
/// the transport rather than guessed: `Page.navigate` can burn one
/// `CALL_TIMEOUT`, the joined title/url evaluates another, the settle loop its
/// own deadline, and one trailing in-flight AX fetch one more, each 15 s. The
/// margin absorbs scheduling noise so this stays a bound on hanging rather
/// than a wall-clock race.
const OPEN_BUDGET: Duration = Duration::from_secs(90);

/// Each server serves a body only it serves, so a response identifies its
/// origin. One shared body let a stale response pass as our own.
const HANG_HTML: &str =
    "<!doctype html><html><body><h1>Fault hang</h1><button>Press</button></body></html>";
const TRUNCATED_HTML: &str =
    "<!doctype html><html><body><h1>Fault truncated</h1><button>Press</button></body></html>";
const SERVE_HTML: &str =
    "<!doctype html><html><body><h1>Fault served</h1><button>Press</button></body></html>";

/// A page that never answers must not hang `open`, and the session must stay
/// usable afterwards.
#[tokio::test]
async fn a_hanging_server_does_not_hang_the_session() {
    if flashbrowse_cdp::test_support::skip_no_chrome() {
        return;
    }
    let server = FaultServer::start(Mode::Hang, HANG_HTML);
    let mut session = BrowserSession::launch(SessionConfig::default())
        .await
        .expect("launch");

    let started = Instant::now();
    let outcome = session.open(&server.url()).await;
    let elapsed = started.elapsed();
    assert!(
        elapsed < OPEN_BUDGET,
        "open against a hanging server must be bounded, took {elapsed:?}"
    );
    assert!(
        server.hits() >= 1,
        "the browser must have reached the hanging server"
    );
    assert!(
        elapsed >= Duration::from_secs(5),
        "a hanging server cannot answer in {elapsed:?}; this looks like a refused connection, not a hang"
    );
    if let Err(error) = &outcome {
        eprintln!("hanging open reported: {error}");
    }

    let recovered = session
        .open("data:text/html,<p>recovered</p>")
        .await
        .expect("the session must still open a good page");
    assert!(
        recovered.contains("recovered"),
        "the recovered tree must show the new page: {recovered}"
    );

    server.stop();
    session.shutdown().await;
}

/// A response that ends early must not hang `open` either.
#[tokio::test]
async fn a_truncated_response_does_not_hang_the_session() {
    if flashbrowse_cdp::test_support::skip_no_chrome() {
        return;
    }
    let server = FaultServer::start(Mode::Truncated, TRUNCATED_HTML);
    let mut session = BrowserSession::launch(SessionConfig::default())
        .await
        .expect("launch");

    let started = Instant::now();
    let outcome = session.open(&server.url()).await;
    let elapsed = started.elapsed();
    assert!(
        elapsed < OPEN_BUDGET,
        "open against a truncated response must be bounded, took {elapsed:?}"
    );
    assert!(
        server.hits() >= 1,
        "the browser must have reached the truncating server"
    );
    if let Err(error) = &outcome {
        eprintln!("truncated open reported: {error}");
    }

    let recovered = session
        .open("data:text/html,<p>recovered</p>")
        .await
        .expect("the session must still open a good page");
    assert!(recovered.contains("recovered"));

    server.stop();
    session.shutdown().await;
}

/// A server that goes away mid-session must not poison later navigations.
#[tokio::test]
async fn a_server_that_stops_does_not_poison_later_navigations() {
    if flashbrowse_cdp::test_support::skip_no_chrome() {
        return;
    }
    let server = FaultServer::start(Mode::Serve, SERVE_HTML);
    let mut session = BrowserSession::launch(SessionConfig::default())
        .await
        .expect("launch");
    let first = session
        .open(&server.url())
        .await
        .expect("open the served page");
    assert!(
        first.contains("Fault served"),
        "the first page must load: {first}"
    );
    assert!(
        server.hits() >= 1,
        "the served page must have been requested"
    );

    // `stop` joins the accept thread, so the port is really gone by now.
    server.stop();
    let hits_before_reopen = server.hits();

    // Reopen a path this server never served. Reopening the identical URL
    // proves nothing, because Chrome can answer it from its own cache without
    // contacting anyone; a path that was never requested cannot be cached.
    let never_served = session.open(&format!("{}never-served", server.url())).await;
    assert_eq!(
        server.hits(),
        hits_before_reopen,
        "a stopped server must not be contacted again"
    );
    match &never_served {
        Ok(tree) => assert!(
            !tree.contains("Fault served"),
            "a stopped server must not serve its page again: {tree}"
        ),
        Err(error) => eprintln!("dead-server open reported: {error}"),
    }

    let recovered = session
        .open("data:text/html,<p>recovered</p>")
        .await
        .expect("the session must still open a good page");
    assert!(recovered.contains("recovered"));

    session.shutdown().await;
}

/// A document that arrives late still settles.
///
/// The deadline is for the settle, not for the server: a response delayed by
/// two seconds is slow, not broken, and must not be reported as a failure or
/// accepted before its content is there.
#[tokio::test]
async fn a_delayed_document_still_settles() {
    if flashbrowse_cdp::test_support::skip_no_chrome() {
        return;
    }
    let server = FaultServer::start(Mode::Delay(2000), SERVE_HTML);
    let mut session = BrowserSession::launch(SessionConfig::default())
        .await
        .expect("launch");

    let started = Instant::now();
    let tree = session
        .open(&server.url())
        .await
        .expect("a delayed document must still open");
    assert!(
        started.elapsed() >= Duration::from_millis(2000),
        "the open returned before the server answered"
    );
    assert!(
        tree.contains("Fault served"),
        "the delayed document must be in the tree: {tree}"
    );
    assert!(
        server.hits() >= 1,
        "the browser must have reached the server"
    );

    session.shutdown().await;
    server.stop();
}

/// Opening the same URL twice is a new navigation, not a stale acceptance.
///
/// The second open must reach the server again and render the same document:
/// a settle that accepted the previous tree would not have contacted anyone,
/// and one that accepted a half-arrived document would not match.
#[tokio::test]
async fn the_same_url_twice_is_not_stale() {
    if flashbrowse_cdp::test_support::skip_no_chrome() {
        return;
    }
    let server = FaultServer::start(Mode::Serve, SERVE_HTML);
    let mut session = BrowserSession::launch(SessionConfig::default())
        .await
        .expect("launch");

    let first = session.open(&server.url()).await.expect("first open");
    let hits_after_first = server.hits();
    let second = session.open(&server.url()).await.expect("second open");
    assert!(
        server.hits() > hits_after_first,
        "the second open must reach the server ({hits_after_first} hits before it)"
    );
    // Action ids are session-scoped and advance with every document, so the
    // two trees are compared without them: the content must be identical.
    fn without_action_ids(tree: &str) -> String {
        tree.lines()
            .map(|line| match line.trim_start().strip_prefix('[') {
                Some(rest) => match rest.split_once(']') {
                    Some((_, tail)) => format!("{}{}", " ".repeat(line.len() - rest.len()), tail),
                    None => line.to_string(),
                },
                None => line.to_string(),
            })
            .collect::<Vec<_>>()
            .join("\n")
    }
    assert_eq!(
        without_action_ids(&first),
        without_action_ids(&second),
        "the same document renders the same tree"
    );

    session.shutdown().await;
    server.stop();
}

/// A settle that expires says which phase it was in.
///
/// The page answers at once and then never stops changing, so the failure is
/// genuinely the settle deadline (a server that never answers fails earlier,
/// at `Page.navigate`). The message is the only artifact a Windows-only
/// failure leaves behind, so it must name the requested document, whether it
/// committed, the predicate still false, and the counters.
#[tokio::test]
async fn an_expired_settle_reports_its_phase() {
    if flashbrowse_cdp::test_support::skip_no_chrome() {
        return;
    }
    // The message is the evidence, so the trace is on for this test: it says
    // the fixture answered and the settle, not the fixture, expired.
    std::env::set_var("FLASHBROWSE_FIXTURE_TRACE", "1");
    let endless_change = "<!doctype html><html><body><h1 id='h'>Never quiet</h1><script>\
setInterval(function () { document.getElementById('h').textContent = String(Math.random()); }, 50);\
</script></body></html>";
    let server = FaultServer::start(Mode::Serve, endless_change);
    let mut session = BrowserSession::launch(SessionConfig::default())
        .await
        .expect("launch");

    let error = session
        .open(&server.url())
        .await
        .expect_err("a page that never stops changing cannot settle");
    let message = error.to_string();
    for needle in [
        "did not reach a stable accessibility tree",
        "committed:",
        "predicate:",
        "poll_errors:",
        "pending_frames:",
    ] {
        assert!(
            message.contains(needle),
            "the failure must carry {needle:?}: {message}"
        );
    }

    session.shutdown().await;
    server.stop();
}

/// A browser whose network service cannot serve a request is refused at
/// launch, with the probe's own words, instead of stalling the first open.
///
/// Fault injection: every request is forced through a dead proxy, so CDP
/// answers but no request can reach the probe's own loopback server. Chrome
/// bypasses a proxy for loopback by default; `<-loopback>` removes that
/// bypass, which is what makes the fault deterministic.
#[tokio::test]
async fn a_browser_that_cannot_reach_the_network_fails_the_launch() {
    if flashbrowse_cdp::test_support::skip_no_chrome() {
        return;
    }
    let config = SessionConfig {
        extra_args: vec![
            "--proxy-server=127.0.0.1:1".to_string(),
            "--proxy-bypass-list=<-loopback>".to_string(),
        ],
        ..SessionConfig::default()
    };
    let started = Instant::now();
    let error = match BrowserSession::launch(config).await {
        Ok(_) => panic!("a browser that cannot serve a request must not be handed out"),
        Err(error) => error,
    };
    let text = error.to_string();
    assert!(
        text.contains("network service did not serve a request"),
        "the failure must be the network probe, not a later settle: {text}"
    );
    // The probe answers a definite error at once and the launch is retried
    // exactly once, so this must not take anything like a settle deadline.
    assert!(
        started.elapsed() < Duration::from_secs(30),
        "a refused probe must fail fast, took {:?}",
        started.elapsed()
    );
}

/// A navigation the server received is never re-issued.
///
/// The re-issue is only for a navigation that provably never left the
/// browser. A hanging server already holds the request, so a second
/// navigation would race the first one: the server must see exactly one.
#[tokio::test]
async fn a_hanging_server_is_not_reissued() {
    if flashbrowse_cdp::test_support::skip_no_chrome() {
        return;
    }
    let server = FaultServer::start(Mode::Hang, SERVE_HTML);
    let mut session = BrowserSession::launch(SessionConfig::default())
        .await
        .expect("launch");
    let error = session
        .open(&server.url())
        .await
        .expect_err("a hanging page cannot settle");
    eprintln!("hanging server open reported: {error}");
    assert_eq!(
        server.hits(),
        1,
        "the navigation reached the server, so it must not be sent again"
    );
    session.shutdown().await;
    server.stop();
}
