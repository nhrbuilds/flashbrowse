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
    /// Answer and announce the request, but commit nothing: the server
    /// answered `204 No Content`, so the browser stays on the document it
    /// was showing. The accessibility tree is complete, because nothing is
    /// loading.
    NoContent,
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
    /// The accessibility tree this browser serves, so a test can model a
    /// page that changed between two processes.
    tree: Mutex<Value>,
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
            "Accessibility.getFullAXTree" => (self.tree(), Vec::new()),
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

    fn tree(&self) -> Value {
        self.tree
            .lock()
            .map(|tree| tree.clone())
            .unwrap_or_else(|poisoned| poisoned.into_inner().clone())
    }

    fn set_tree(&self, tree: Value) {
        let mut current = self
            .tree
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *current = tree;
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
        if fate == Fate::RequestOnly || fate == Fate::LifecycleOnly {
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
        if fate == Fate::Served || fate == Fate::RequestOnly || fate == Fate::NoContent {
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
        if fate == Fate::NoContent {
            // Nothing is loading and the old document's tree is final, so
            // the settle can accept it. That is what makes the identity
            // check the thing that catches this navigation.
            events.push(event(
                "Accessibility.loadComplete",
                serde_json::json!({ "root": { "nodeId": "1" } }),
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
    fake_session_with(fates, open_deadline, ax_tree(), 1.0).await
}

/// The same, with the tree the browser serves and the document origin
/// scripted. Two calls with the same origin are two processes looking at one
/// document; a different origin is a different document.
async fn fake_session_with(
    fates: Vec<Fate>,
    open_deadline: Duration,
    tree: Value,
    origin: f64,
) -> (CdpSession, Arc<Fake>) {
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
            origin,
            loading: false,
        }),
        tree: Mutex::new(tree),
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

/// A page with one actionable link per name, in the order given.
///
/// The compressor numbers actionable elements in document order, so the
/// links are action ids 1..N of the document's block.
fn link_tree(names: &[&str]) -> Value {
    let child_ids: Vec<String> = (2..=names.len() + 1).map(|id| id.to_string()).collect();
    let mut nodes = vec![serde_json::json!({
        "nodeId": "1",
        "role": { "type": "role", "value": "RootWebArea" },
        "name": { "type": "computedString", "value": "Fake page" },
        "backendDOMNodeId": 1,
        "childIds": child_ids,
    })];
    for (index, name) in names.iter().enumerate() {
        let id = index + 2;
        nodes.push(serde_json::json!({
            "nodeId": id.to_string(),
            "role": { "type": "role", "value": "link" },
            "name": { "type": "computedString", "value": name },
            "backendDOMNodeId": id,
            "childIds": [],
        }));
    }
    serde_json::json!({ "nodes": nodes })
}

/// The first tree a detached `open` printed, and a second process attached to
/// the same page after it gained a link above the others.
///
/// FLAS-37 F3: the numbers are positional, so the link that was `[2]` is now
/// `[3]`. Rebuilding from the restored action space used to re-derive every
/// number and let the action land on the neighbour.
#[tokio::test]
async fn a_detached_action_space_refuses_a_page_that_gained_an_element() {
    let (mut printed, _browser) = fake_session_with(
        Vec::new(),
        Duration::from_secs(5),
        link_tree(&["Alpha", "Beta"]),
        1.0,
    )
    .await;
    let tree = printed.rebuild_tree().await.expect("the page reads");
    assert!(tree.contains("[1]") && tree.contains("[2]"), "{tree}");
    let snapshot = printed.action_space_snapshot();
    assert_eq!(
        snapshot.ids,
        vec![1, 2],
        "the printed tree handed out 1 and 2"
    );

    // The next process attaches to the same browser, where a promo link has
    // appeared above the two the caller saw.
    let (mut live, _browser) = fake_session_with(
        Vec::new(),
        Duration::from_secs(5),
        link_tree(&["Promo", "Alpha", "Beta"]),
        1.0,
    )
    .await;
    live.restore_action_space(snapshot);
    let error = live
        .rebuild_tree()
        .await
        .expect_err("a tree that grew cannot be acted on");
    let message = error.to_string();
    match &error {
        CoreError::ActionTreeMoved { detail } => {
            assert!(detail.contains('2'), "{detail}");
            assert!(detail.contains('3'), "{detail}");
        }
        other => panic!("expected an ActionTreeMoved refusal, got {other:?}"),
    }
    assert!(
        message.contains("Run open again"),
        "the refusal must name the way out: {message}"
    );
    // The rebuild could not vouch for the tree, so the map is empty and an
    // action fails immediately instead of reaching an element.
    assert!(
        matches!(
            live.click(2).await.expect_err("no id can resolve"),
            CoreError::ActionNotFound(2)
        ),
        "the tree that could not be vouched for must leave no id to act on"
    );
}

/// The same count in a different document is still a different mapping: every
/// number moved to the next block, so the action is refused the same way.
#[tokio::test]
async fn a_detached_action_space_refuses_a_tree_whose_numbers_moved() {
    let (mut printed, _browser) = fake_session_with(
        Vec::new(),
        Duration::from_secs(5),
        link_tree(&["Alpha", "Beta"]),
        1.0,
    )
    .await;
    printed.rebuild_tree().await.expect("the page reads");
    let snapshot = printed.action_space_snapshot();

    // A different document reports a new timeOrigin, so the ids move to a
    // fresh block: 3 and 4 instead of 1 and 2.
    let (mut live, _browser) = fake_session_with(
        Vec::new(),
        Duration::from_secs(5),
        link_tree(&["Other", "Page"]),
        2.0,
    )
    .await;
    live.restore_action_space(snapshot);
    match live
        .rebuild_tree()
        .await
        .expect_err("a moved block cannot be acted on")
    {
        CoreError::ActionTreeMoved { detail } => {
            assert!(
                detail.contains("position 1") && detail.contains("[1]") && detail.contains("[3]"),
                "{detail}"
            );
        }
        other => panic!("expected an ActionTreeMoved refusal, got {other:?}"),
    }
}

/// The check is about the page, not about the call: the same page passes, and
/// once the tree has been checked the rest of this process rebuilds freely
/// (the post-action tree of an `act` is legitimately a new tree).
#[tokio::test]
async fn a_detached_action_space_accepts_the_same_page_and_checks_only_once() {
    let (mut printed, _browser) = fake_session_with(
        Vec::new(),
        Duration::from_secs(5),
        link_tree(&["Alpha", "Beta"]),
        1.0,
    )
    .await;
    printed.rebuild_tree().await.expect("the page reads");
    let snapshot = printed.action_space_snapshot();

    let (mut live, browser) = fake_session_with(
        Vec::new(),
        Duration::from_secs(5),
        link_tree(&["Alpha", "Beta"]),
        1.0,
    )
    .await;
    live.restore_action_space(snapshot);
    live.rebuild_tree()
        .await
        .expect("the same page in the same order must pass");
    assert_eq!(live.action_map().get(&2), Some(&3));

    // The one check covers the tree the earlier process printed. A later
    // rebuild in this process is the session's own tree, so a page that
    // changed after the check must not refuse it.
    browser.set_tree(link_tree(&["Promo", "Alpha", "Beta"]));
    live.rebuild_tree()
        .await
        .expect("the check is consumed by the first rebuild");
}

/// A navigation the server answers with `204 No Content` leaves the browser
/// on the page it was showing, so it is refused as stale. FLAS-34 finding 5:
/// the requested URL carried a password and a token, and the refusal reaches
/// the model, the log and the metrics trail, so neither may survive in it.
#[tokio::test]
async fn a_204_navigation_is_refused_without_the_credential_in_the_message() {
    let (mut session, _browser) =
        fake_session(vec![Fate::NoContent], Duration::from_secs(10)).await;
    let error = session
        .open("https://alice:s3cr3t@b.test/private?token=abc123")
        .await
        .expect_err("a 204 leaves the old document in place");
    let message = error.to_string();
    for secret in ["s3cr3t", "abc123"] {
        assert!(
            !message.contains(secret),
            "the refusal kept {secret}: {message}"
        );
    }
    assert!(
        message.contains("b.test"),
        "the host must stay, or the refusal says nothing: {message}"
    );
    match error {
        CoreError::NavigationStale {
            requested, reason, ..
        } => {
            assert!(requested.contains("b.test"), "{requested}");
            assert!(!requested.contains("s3cr3t"), "{requested}");
            assert!(!reason.contains("abc123"), "{reason}");
        }
        other => panic!("expected a NavigationStale refusal, got {other:?}"),
    }
}

/// An action that names no element is not refused for a moved tree: the CLI
/// disarms the check for a key press, which cannot land on the wrong element.
#[tokio::test]
async fn a_disarmed_check_accepts_a_tree_that_grew() {
    let (mut printed, _browser) = fake_session_with(
        Vec::new(),
        Duration::from_secs(5),
        link_tree(&["Alpha", "Beta"]),
        1.0,
    )
    .await;
    printed.rebuild_tree().await.expect("the page reads");
    let snapshot = printed.action_space_snapshot();

    let (mut live, _browser) = fake_session_with(
        Vec::new(),
        Duration::from_secs(5),
        link_tree(&["Promo", "Alpha", "Beta"]),
        1.0,
    )
    .await;
    live.restore_action_space(snapshot);
    live.skip_action_id_check();
    live.rebuild_tree()
        .await
        .expect("a key press must not be refused for a tree that moved");
}
