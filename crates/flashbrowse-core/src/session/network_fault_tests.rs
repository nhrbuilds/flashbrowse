//! Deterministic fault injection for a navigation that never reaches the
//! network, against a scripted browser instead of a real one.
//!
//! A real browser cannot be told to drop a navigation on demand. Killing or
//! freezing its network service is a race, and neither reproduces the
//! signature these tests need: `Page.navigate` answers with a loader id and
//! then nothing happens at all, no request, no lifecycle event for that
//! loader and no commit. That is what a browser whose network service crashed
//! and is still restarting leaves behind, and it is what the settle used to
//! wait out its whole deadline for.
//!
//! So these tests speak CDP over an in-memory pipe to a browser that answers
//! exactly that way, and assert what the session does about it: re-issue once,
//! early, with a fresh loader, and never when the browser reported a request
//! or a lifecycle event for the navigation.

use super::*;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

const SESSION_ID: &str = "fake-session";
const TARGET_ID: &str = "fake-target";
const FRAME_ID: &str = "fake-frame";
const URL: &str = "http://fake.test/page";

/// What the scripted browser does with one `Page.navigate`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Fate {
    /// Answer with a loader id and then do nothing at all: no request, no
    /// lifecycle event, no commit, and the document stays what it was.
    Dropped,
    /// Answer, announce the request and the lifecycle of that loader, and
    /// switch to the new document.
    Served,
    /// Answer and announce the request, but never commit: a server that holds
    /// the request open.
    RequestOnly,
    /// Answer and announce a lifecycle event for that loader, without a
    /// request and without a new document.
    LifecycleOnly,
}

struct Document {
    url: String,
    origin: f64,
    /// True while a navigation the browser accepted has not committed: the
    /// document it is replacing is going away, so nothing can settle.
    loading: bool,
}

/// The scripted browser: what it answers, and what it has been asked.
struct Fake {
    fates: Vec<Fate>,
    navigations: AtomicUsize,
    document: Mutex<Document>,
}

impl Fake {
    fn answer(&self, method: &str, params: &Value) -> (Value, Vec<Value>) {
        match method {
            "Target.getTargets" => (
                serde_json::json!({
                    "targetInfos": [{
                        "targetId": TARGET_ID,
                        "type": "page",
                        "url": self.document_url(),
                        "title": "",
                        "browserContextId": "fake-context",
                    }]
                }),
                Vec::new(),
            ),
            "Target.attachToTarget" => (serde_json::json!({ "sessionId": SESSION_ID }), Vec::new()),
            "Page.addScriptToEvaluateOnNewDocument" => {
                (serde_json::json!({ "identifier": "1" }), Vec::new())
            }
            "Browser.getVersion" => (
                serde_json::json!({
                    "protocolVersion": "1.3",
                    "product": "FakeChrome/1.0",
                    "userAgent": "FakeAgent/1.0",
                    "jsVersion": "1.0",
                }),
                Vec::new(),
            ),
            "Page.navigate" => self.navigate(params),
            "Runtime.evaluate" => (self.evaluate(params), Vec::new()),
            "Accessibility.getFullAXTree" => (ax_tree(), Vec::new()),
            "Page.getFrameTree" => (
                serde_json::json!({
                    "frameTree": {
                        "frame": { "id": FRAME_ID, "url": self.document_url() },
                        "childFrames": [],
                    }
                }),
                Vec::new(),
            ),
            _ => (serde_json::json!({}), Vec::new()),
        }
    }

    fn document_url(&self) -> String {
        self.document
            .lock()
            .map(|document| document.url.clone())
            .unwrap_or_else(|poisoned| poisoned.into_inner().url.clone())
    }

    fn navigate(&self, params: &Value) -> (Value, Vec<Value>) {
        let index = self.navigations.fetch_add(1, Ordering::SeqCst);
        let fate = self.fates.get(index).copied().unwrap_or(Fate::Served);
        let loader = format!("loader-{index}");
        let url = params
            .get("url")
            .and_then(Value::as_str)
            .unwrap_or(URL)
            .to_string();
        let result = serde_json::json!({ "frameId": FRAME_ID, "loaderId": loader });
        let mut events = Vec::new();
        if fate != Fate::Served {
            // The browser accepted the navigation, so the document it is
            // replacing is on its way out: nothing can settle until the new
            // one commits, which is exactly what never happens here.
            let mut document = self
                .document
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            document.loading = true;
        }
        if fate == Fate::Dropped {
            return (result, events);
        }
        if fate == Fate::Served || fate == Fate::RequestOnly {
            events.push(event(
                "Network.requestWillBeSent",
                serde_json::json!({
                    "requestId": format!("request-{index}"),
                    "loaderId": loader,
                    "documentURL": url,
                    "request": { "url": url, "method": "GET" },
                    "timestamp": 1.0,
                    "wallTime": 1.0,
                    "type": "Document",
                }),
            ));
        }
        if fate == Fate::Served || fate == Fate::LifecycleOnly {
            events.push(event(
                "Page.lifecycleEvent",
                serde_json::json!({
                    "frameId": FRAME_ID,
                    "loaderId": loader,
                    "name": "commit",
                    "timestamp": 1.0,
                }),
            ));
        }
        if fate == Fate::Served {
            let origin = {
                let mut document = self
                    .document
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                document.url = url.clone();
                document.origin += 1.0;
                document.loading = false;
                document.origin
            };
            let _ = origin;
            events.push(event(
                "Page.frameNavigated",
                serde_json::json!({
                    "frame": {
                        "id": FRAME_ID,
                        "loaderId": loader,
                        "url": url,
                        "mimeType": "text/html",
                        "securityOrigin": "http://fake.test",
                    }
                }),
            ));
            events.push(event(
                "Page.lifecycleEvent",
                serde_json::json!({
                    "frameId": FRAME_ID,
                    "loaderId": loader,
                    "name": "load",
                    "timestamp": 1.0,
                }),
            ));
            events.push(event(
                "Accessibility.loadComplete",
                serde_json::json!({ "root": { "nodeId": "1" } }),
            ));
        }
        (result, events)
    }

    fn evaluate(&self, params: &Value) -> Value {
        let expression = params
            .get("expression")
            .and_then(Value::as_str)
            .unwrap_or("");
        let (url, origin, loading) = {
            let document = self
                .document
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            (document.url.clone(), document.origin, document.loading)
        };
        let ready_state = if loading { "loading" } else { "complete" };
        if expression.contains("performance.timeOrigin") && expression.contains("location.href") {
            return string_result(&format!("{origin}\u{0}{url}"));
        }
        if expression == "performance.timeOrigin" {
            return serde_json::json!({ "result": { "type": "number", "value": origin } });
        }
        if expression == "document.title" {
            return string_result("Fake page");
        }
        if expression == "location.href" {
            return string_result(&url);
        }
        if expression.contains("location.href") {
            // The settle's cheap poll: readyState | element count | text
            // length | provably static | href.
            return string_result(&format!("{ready_state}|3|20|true|{url}"));
        }
        if expression.contains("document.readyState") {
            // The same statistics on their own, which is what an attach waits
            // on before it builds its first tree.
            return string_result(&format!("{ready_state}|3|20"));
        }
        if params.get("objectGroup").is_some() {
            // The DOM probe reads its answer through an object id. Without one
            // it finds nothing, which is the honest answer for a page this
            // browser never rendered.
            return serde_json::json!({ "result": { "type": "object", "value": {} } });
        }
        string_result("")
    }
}

fn event(method: &str, params: Value) -> Value {
    serde_json::json!({ "method": method, "params": params })
}

fn string_result(value: &str) -> Value {
    serde_json::json!({ "result": { "type": "string", "value": value } })
}

/// A small, stable accessibility tree: a document with a heading.
fn ax_tree() -> Value {
    serde_json::json!({
        "nodes": [
            {
                "nodeId": "1",
                "role": { "type": "role", "value": "RootWebArea" },
                "name": { "type": "computedString", "value": "Fake page" },
                "backendDOMNodeId": 1,
                "childIds": ["2", "3"],
            },
            {
                "nodeId": "2",
                "role": { "type": "role", "value": "heading" },
                "name": { "type": "computedString", "value": "Hello" },
                "backendDOMNodeId": 2,
                "childIds": ["4"],
            },
            {
                "nodeId": "3",
                "role": { "type": "role", "value": "paragraph" },
                "name": { "type": "computedString", "value": "Body" },
                "backendDOMNodeId": 3,
                "childIds": [],
            },
            {
                "nodeId": "4",
                "role": { "type": "role", "value": "StaticText" },
                "name": { "type": "computedString", "value": "Hello" },
                "backendDOMNodeId": 4,
                "childIds": [],
            },
        ]
    })
}

async fn run_fake<R, W>(read: R, mut write: W, state: Arc<Fake>)
where
    R: tokio::io::AsyncRead + Unpin,
    W: tokio::io::AsyncWrite + Unpin,
{
    let mut reader = BufReader::new(read);
    let mut buffer = Vec::new();
    loop {
        buffer.clear();
        let read = match reader.read_until(0, &mut buffer).await {
            Ok(read) => read,
            Err(_) => break,
        };
        if read == 0 {
            break;
        }
        while buffer.last() == Some(&0) {
            buffer.pop();
        }
        let Ok(frame) = serde_json::from_slice::<Value>(&buffer) else {
            continue;
        };
        let Some(id) = frame.get("id").and_then(Value::as_u64) else {
            continue;
        };
        let method = frame
            .get("method")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let params = frame.get("params").cloned().unwrap_or(Value::Null);
        let (result, events) = state.answer(&method, &params);
        let mut response = serde_json::json!({ "id": id, "result": result });
        if let Some(session) = frame.get("sessionId").and_then(Value::as_str) {
            response["sessionId"] = Value::String(session.to_string());
        }
        if write_frame(&mut write, &response).await.is_err() {
            break;
        }
        for event in events {
            let mut event = event;
            event["sessionId"] = Value::String(SESSION_ID.to_string());
            if write_frame(&mut write, &event).await.is_err() {
                return;
            }
        }
    }
}

async fn write_frame<W: tokio::io::AsyncWrite + Unpin>(
    write: &mut W,
    value: &Value,
) -> std::io::Result<()> {
    let mut text = value.to_string();
    text.push('\0');
    write.write_all(text.as_bytes()).await?;
    write.flush().await
}

/// A session attached to the scripted browser, and the browser's own state.
async fn fake_session(fates: Vec<Fate>, open_deadline: Duration) -> (CdpSession, Arc<Fake>) {
    let (client_write, peer_read) = tokio::io::duplex(64 * 1024);
    let (peer_write, client_read) = tokio::io::duplex(64 * 1024);
    let client = Arc::new(
        CdpClient::connect_pipe(client_read, client_write)
            .await
            .expect("connect to the scripted browser"),
    );
    let state = Arc::new(Fake {
        fates,
        navigations: AtomicUsize::new(0),
        document: Mutex::new(Document {
            url: "about:blank".to_string(),
            origin: 1.0,
            loading: false,
        }),
    });
    let worker = Arc::clone(&state);
    flashbrowse_cdp::runtime::spawn(async move {
        run_fake(peer_read, peer_write, worker).await;
    })
    .expect("start the scripted browser");
    let config = SessionConfig {
        timeouts: Timeouts {
            open: open_deadline,
            ..Timeouts::PRODUCTION
        },
        ..SessionConfig::default()
    };
    let session = CdpSession::attach_with_client(
        client,
        "ws://fake.invalid/devtools/browser/fake".to_string(),
        Some(TARGET_ID.to_string()),
        &config,
    )
    .await
    .expect("attach to the scripted browser");
    (session, state)
}

/// A navigation the browser dropped is re-issued once, early, and the second
/// one loads.
///
/// The commit window is still given (the loop must not act on a navigation
/// that is merely slow to start), but the deadline must not be: with a 30 s
/// deadline the whole open has to finish in well under half of it.
#[tokio::test]
async fn a_navigation_that_never_reached_the_network_is_reissued_once_and_then_loads() {
    let (mut session, fake) =
        fake_session(vec![Fate::Dropped, Fate::Served], Duration::from_secs(30)).await;
    let started = std::time::Instant::now();
    let tree = session
        .open(URL)
        .await
        .expect("the re-issued navigation must load the page");
    let elapsed = started.elapsed();
    assert_eq!(
        fake.navigations.load(Ordering::SeqCst),
        2,
        "a dropped navigation must be re-issued exactly once"
    );
    assert!(
        tree.contains("Hello"),
        "the re-issued navigation must produce the new document: {tree}"
    );
    assert!(
        elapsed >= Duration::from_secs(3),
        "the commit window must still be given to the first attempt, took {elapsed:?}"
    );
    assert!(
        elapsed < Duration::from_secs(15),
        "the dropped attempt must not wait out its 30 s deadline, took {elapsed:?}"
    );
}

/// A navigation the browser reported a request for is never re-issued: the
/// server already holds it, and a second navigation would race the first.
#[tokio::test]
async fn a_navigation_the_browser_reported_a_request_for_is_not_reissued() {
    let (mut session, fake) = fake_session(vec![Fate::RequestOnly], Duration::from_secs(5)).await;
    let error = session
        .open(URL)
        .await
        .expect_err("a document that never commits cannot settle");
    assert_eq!(
        fake.navigations.load(Ordering::SeqCst),
        1,
        "a request was observed, so the navigation must not be sent again"
    );
    let message = error.to_string();
    assert!(
        message.contains("did not reach a stable accessibility tree"),
        "the failure must be the settle deadline: {message}"
    );
    assert!(
        message.contains("requests since navigate: 1"),
        "the evidence must say the browser reported a request: {message}"
    );
}

/// A navigation that got a lifecycle event is never re-issued either: the
/// browser is demonstrably working on it.
#[tokio::test]
async fn a_navigation_with_a_lifecycle_event_is_not_reissued() {
    let (mut session, fake) = fake_session(vec![Fate::LifecycleOnly], Duration::from_secs(5)).await;
    let error = session
        .open(URL)
        .await
        .expect_err("a document that never arrives cannot settle");
    assert_eq!(
        fake.navigations.load(Ordering::SeqCst),
        1,
        "a lifecycle event arrived, so the navigation must not be sent again"
    );
    let message = error.to_string();
    assert!(
        message.contains("last_lifecycle: Some"),
        "the evidence must name the lifecycle event it saw: {message}"
    );
}

/// The re-issue is bounded: a browser that drops every navigation is asked
/// twice, never more, and the failure keeps the first attempt's evidence.
#[tokio::test]
async fn a_dropped_navigation_is_reissued_at_most_once() {
    let (mut session, fake) =
        fake_session(vec![Fate::Dropped, Fate::Dropped], Duration::from_secs(5)).await;
    let error = session
        .open(URL)
        .await
        .expect_err("a browser that drops every navigation cannot settle");
    assert_eq!(
        fake.navigations.load(Ordering::SeqCst),
        2,
        "the re-issue must happen at most once"
    );
    let message = error.to_string();
    assert!(
        message.contains("the attempt before the re-issue"),
        "the failure must keep the first attempt's evidence: {message}"
    );
    assert!(
        message.contains("requests since navigate: 0"),
        "the evidence must say no request was ever observed: {message}"
    );
}
