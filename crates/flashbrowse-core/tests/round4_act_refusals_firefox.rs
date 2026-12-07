//! The same refusals, on Firefox over WebDriver BiDi.
//!
//! The guard reads the element's real state from the page, so it works the
//! same on both engines. What differs is the shape of the tree: Firefox
//! exposes a date input as one node rather than as the spinbuttons Chrome
//! shows, so the date case picks the node each engine actually exposes.
//!
//! Firefox launches are expensive and the launch handshake is the first
//! thing to starve, so the suite runs one browser at a time.

use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::thread::JoinHandle;

use flashbrowse_core::{
    BrowserEngine, CoreError, EngineSession, EngineSessionConfig, SessionConfig,
};

/// The fixture page, the same one the Chrome suite serves.
const PAGE: &str = r#"<!doctype html><html><head><title>Round 4 Actions</title></head><body>
<h1>Round 4 Actions</h1>
<label>Disabled Field
  <input id="disabled" type="text" aria-label="Disabled Field" value="disabled val" disabled>
</label>
<label>Readonly Field
  <input id="readonly" type="text" aria-label="Readonly Field" value="readonly val" readonly>
</label>
<fieldset disabled>
  <legend>Locked Group</legend>
  <label>Fieldset Field
    <input id="fieldset" type="text" aria-label="Fieldset Field" value="fieldset val">
  </label>
</fieldset>
<label>Range Field
  <input id="range" type="range" aria-label="Range Field" min="0" max="100" value="50">
</label>
<label>Date Field
  <input id="date" type="date" aria-label="Date Field" value="2024-01-01">
</label>
<button id="disabledButton" aria-label="Disabled Button" disabled>Disabled Button</button>
<button id="liveButton" aria-label="Live Button" onclick="document.getElementById('clicked').textContent='clicked'">Live Button</button>
<p id="clicked"></p>
<label>Good Field
  <input id="good" type="text" aria-label="Good Field" value="">
</label>
</body></html>"#;

/// Firefox launches must not race each other.
static FIREFOX_SESSION_LOCK: std::sync::LazyLock<tokio::sync::Mutex<()>> =
    std::sync::LazyLock::new(|| tokio::sync::Mutex::new(()));

fn firefox_available() -> bool {
    let available = flashbrowse_bidi::find_firefox(None).is_ok();
    if !available
        && matches!(
            std::env::var("FLASHBROWSE_REQUIRE_FIREFOX").as_deref(),
            Ok("1")
        )
    {
        panic!("FLASHBROWSE_REQUIRE_FIREFOX=1 but Firefox could not be discovered");
    }
    available
}

/// A local server that answers every request with the fixture page.
struct Fixture {
    port: u16,
    thread: Option<JoinHandle<()>>,
}

impl Fixture {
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
                let _ = write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    PAGE.len(),
                    PAGE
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

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = self.thread.take();
    }
}

/// The action id of the control whose tree line carries `needle`.
fn action_id(tree: &str, needle: &str) -> u32 {
    for line in tree.lines() {
        if !line.contains(needle) {
            continue;
        }
        let trimmed = line.trim();
        let Some(rest) = trimmed.strip_prefix('[') else {
            continue;
        };
        let Some((number, _)) = rest.split_once(']') else {
            continue;
        };
        if let Ok(id) = number.parse::<u32>() {
            return id;
        }
    }
    panic!("could not find an action id for '{needle}' in tree:\n{tree}");
}

/// The value the page currently holds for an element id.
async fn value_of(session: &mut EngineSession, element_id: &str) -> String {
    let expression = format!(
        "(document.getElementById('{}') || {{}}).value === undefined ? '' : String((document.getElementById('{}') || {{}}).value)",
        element_id, element_id
    );
    let value = session.evaluate(&expression).await.expect("evaluate");
    value.as_str().unwrap_or_default().to_string()
}

/// Open the fixture page in Firefox and return the session with its tree.
async fn open_fixture() -> (Fixture, EngineSession, String) {
    let fixture = Fixture::start();
    let config = EngineSessionConfig {
        base: SessionConfig {
            engine: BrowserEngine::Firefox,
            ..SessionConfig::default()
        },
        ..EngineSessionConfig::default()
    };
    let mut session = EngineSession::launch(config).await.expect("launch");
    let tree = session.open(&fixture.url("/")).await.expect("open fixture");
    (fixture, session, tree)
}

/// Firefox refuses the same fills Chrome refuses.
#[tokio::test]
async fn firefox_refuses_the_fills_that_cannot_take_effect() {
    if !firefox_available() {
        eprintln!("skipping firefox_refuses_the_fills_that_cannot_take_effect: Firefox not found");
        return;
    }
    let _guard = FIREFOX_SESSION_LOCK.lock().await;
    let (_fixture, mut session, tree) = open_fixture().await;

    for (needle, element_id, wanted_value) in [
        ("Disabled Field", "disabled", "disabled val"),
        ("Readonly Field", "readonly", "readonly val"),
        ("Fieldset Field", "fieldset", "fieldset val"),
        ("Range Field", "range", "50"),
    ] {
        let id = action_id(&tree, needle);
        let outcome = session.fill(id, "new value").await;
        let error = outcome.expect_err("the fill must be refused");
        let message = error.to_string();
        assert!(
            message.contains("cannot take effect"),
            "the error must say the action cannot take effect, got {message:?}"
        );
        assert!(
            message.contains(&id.to_string()),
            "the error must name the action id, got {message:?}"
        );
        assert_eq!(
            value_of(&mut session, element_id).await,
            wanted_value,
            "the value of {needle} must not change"
        );
    }
    session.shutdown().await;
}

/// Firefox refuses a fill on the date input.
#[tokio::test]
async fn firefox_refuses_a_fill_on_a_date_input() {
    if !firefox_available() {
        eprintln!("skipping firefox_refuses_a_fill_on_a_date_input: Firefox not found");
        return;
    }
    let _guard = FIREFOX_SESSION_LOCK.lock().await;
    let (_fixture, mut session, tree) = open_fixture().await;

    // Firefox exposes the date input itself, where Chrome exposes the
    // spinbuttons it keeps in a shadow root.
    let id = action_id(&tree, "Date Field");
    let outcome = session.fill(id, "not a date").await;
    let error = outcome.expect_err("the fill must be refused");
    let message = error.to_string();
    assert!(
        message.contains("date"),
        "the error must name the reason, got {message:?}"
    );
    assert_eq!(
        value_of(&mut session, "date").await,
        "2024-01-01",
        "the value of the date input must not change"
    );
    session.shutdown().await;
}

/// Firefox refuses a click on a disabled button.
#[tokio::test]
async fn firefox_refuses_a_click_on_a_disabled_button() {
    if !firefox_available() {
        eprintln!("skipping firefox_refuses_a_click_on_a_disabled_button: Firefox not found");
        return;
    }
    let _guard = FIREFOX_SESSION_LOCK.lock().await;
    let (_fixture, mut session, tree) = open_fixture().await;

    let id = action_id(&tree, "Disabled Button");
    let outcome = session.click(id).await;
    let error = outcome.expect_err("the click must be refused");
    let message = error.to_string();
    assert!(
        message.contains("disabled"),
        "the error must name the reason, got {message:?}"
    );
    session.shutdown().await;
}

/// The batch reports the field it stopped at, with the reason.
#[tokio::test]
async fn firefox_fill_form_reports_the_failing_field() {
    if !firefox_available() {
        eprintln!("skipping firefox_fill_form_reports_the_failing_field: Firefox not found");
        return;
    }
    let _guard = FIREFOX_SESSION_LOCK.lock().await;
    let (_fixture, mut session, tree) = open_fixture().await;

    let good = action_id(&tree, "Good Field");
    let disabled = action_id(&tree, "Disabled Field");
    let outcome = session
        .fill_form(&[(good, "Ada".to_string()), (disabled, "Hopper".to_string())])
        .await
        .expect("fill_form reports the failure in its outcome");
    let (failed_id, reason) = outcome.failed.expect("the batch must report a failure");
    assert_eq!(
        failed_id, disabled,
        "the batch must name the field it stopped at"
    );
    assert!(
        reason.contains("disabled"),
        "the reason must name why the field was refused, got {reason:?}"
    );
    assert_eq!(value_of(&mut session, "good").await, "Ada");
    session.shutdown().await;
}

/// A normal fill still works, and a no-op fill stays a success.
#[tokio::test]
async fn firefox_a_normal_fill_still_works() {
    if !firefox_available() {
        eprintln!("skipping firefox_a_normal_fill_still_works: Firefox not found");
        return;
    }
    let _guard = FIREFOX_SESSION_LOCK.lock().await;
    let (_fixture, mut session, tree) = open_fixture().await;

    let id = action_id(&tree, "Good Field");
    session
        .fill(id, "Ada")
        .await
        .expect("a fill on an enabled input must succeed");
    assert_eq!(value_of(&mut session, "good").await, "Ada");
    session
        .fill(id, "Ada")
        .await
        .expect("a fill with the value the field already holds must succeed");
    assert_eq!(value_of(&mut session, "good").await, "Ada");
    session.shutdown().await;
}

/// The error names the action, the action id and the reason.
#[tokio::test]
async fn firefox_the_error_names_the_action_the_action_id_and_the_reason() {
    if !firefox_available() {
        eprintln!("skipping firefox_the_error_names_the_action_the_action_id_and_the_reason: Firefox not found");
        return;
    }
    let _guard = FIREFOX_SESSION_LOCK.lock().await;
    let (_fixture, mut session, tree) = open_fixture().await;

    let id = action_id(&tree, "Readonly Field");
    let error = session
        .fill(id, "new value")
        .await
        .expect_err("the fill must fail");
    match error {
        CoreError::ActionRefused {
            action,
            action_id,
            reason,
        } => {
            assert_eq!(action, "fill", "the error must name the action");
            assert_eq!(action_id, id, "the error must name the action id");
            assert!(
                reason.contains("readonly"),
                "the error must name the reason, got {reason:?}"
            );
        }
        other => panic!("the error must be an ActionRefused, got {other:?}"),
    }
    session.shutdown().await;
}

/// The session stays usable after a refusal.
#[tokio::test]
async fn firefox_the_session_stays_usable_after_a_refusal() {
    if !firefox_available() {
        eprintln!("skipping firefox_the_session_stays_usable_after_a_refusal: Firefox not found");
        return;
    }
    let _guard = FIREFOX_SESSION_LOCK.lock().await;
    let (_fixture, mut session, tree) = open_fixture().await;

    let disabled = action_id(&tree, "Disabled Field");
    let good = action_id(&tree, "Good Field");
    assert!(
        session.fill(disabled, "nope").await.is_err(),
        "the disabled fill must fail"
    );
    session
        .fill(good, "Grace")
        .await
        .expect("the session must still fill after a refusal");
    assert_eq!(value_of(&mut session, "good").await, "Grace");
    session.shutdown().await;
}
