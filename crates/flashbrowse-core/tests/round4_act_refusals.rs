//! An action that cannot take effect must be an explicit error.
//!
//! The audit found flashbrowse reporting SUCCESS for actions that cannot
//! possibly have worked: a `fill` on a disabled, readonly or wrong-typed
//! input, and a `click` on a disabled button. The tree afterwards still
//! showed the old value, so the caller had no way to tell that nothing
//! happened.
//!
//! These tests serve a local fixture page that carries every confirmed
//! case, and assert that each one is refused, that the value really did not
//! change, and that the session stays usable afterwards.

use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::thread::JoinHandle;

use flashbrowse_core::{BrowserSession, CoreError, SessionConfig};

/// The fixture page.
///
/// Every control carries an `aria-label` so the tree names it, and every
/// one carries an `id` so the test can read its value back from the page.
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
<button id="noPointer" aria-label="No Pointer" style="pointer-events:none">No Pointer</button>
<button id="noSize" aria-label="No Size" style="width:0;height:0;padding:0;border:0">No Size</button>
<div style="position:relative;width:200px;height:40px">
  <button id="covered" aria-label="Covered Button" style="position:absolute;left:0;top:0;width:120px;height:40px">Covered Button</button>
  <div style="position:absolute;left:0;top:0;width:120px;height:40px;background:#eee;z-index:9"></div>
</div>
<div style="position:relative;width:200px;height:40px">
  <input id="customCheck" type="checkbox" aria-label="Custom Check" style="position:absolute;left:0;top:0;width:20px;height:20px;opacity:0">
  <span aria-hidden="true" style="position:absolute;left:0;top:0;width:20px;height:20px;border:1px solid #333;pointer-events:none"></span>
</div>
<button id="liveButton" aria-label="Live Button" onclick="document.getElementById('clicked').textContent='clicked'">Live Button</button>
<p id="clicked"></p>
<label>Good Field
  <input id="good" type="text" aria-label="Good Field" value="">
</label>
</body></html>"#;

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
        // The listener lives in the thread; dropping the handle detaches it.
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
async fn value_of(session: &mut BrowserSession, element_id: &str) -> String {
    let expression = format!(
        "(document.getElementById('{}') || {{}}).value === undefined ? '' : String((document.getElementById('{}') || {{}}).value)",
        element_id, element_id
    );
    let value = session.evaluate(&expression).await.expect("evaluate");
    value.as_str().unwrap_or_default().to_string()
}

/// The text the page currently holds for an element id.
async fn text_of(session: &mut BrowserSession, element_id: &str) -> String {
    let expression = format!(
        "String((document.getElementById('{}') || {{}}).textContent || '')",
        element_id
    );
    let value = session.evaluate(&expression).await.expect("evaluate");
    value.as_str().unwrap_or_default().to_string()
}

/// Open the fixture page and return the session with its first tree.
async fn open_fixture() -> (Fixture, BrowserSession, String) {
    let fixture = Fixture::start();
    let mut session = BrowserSession::launch(SessionConfig::default())
        .await
        .expect("launch");
    let tree = session.open(&fixture.url("/")).await.expect("open fixture");
    (fixture, session, tree)
}

/// A fill on a disabled input is an error, and the value does not change.
#[tokio::test]
async fn fill_on_a_disabled_input_is_refused() {
    if flashbrowse_cdp::test_support::skip_no_chrome() {
        return;
    }
    let (_fixture, mut session, tree) = open_fixture().await;
    let id = action_id(&tree, "Disabled Field");

    let outcome = session.fill(id, "new value").await;
    let error = outcome.expect_err("a fill on a disabled input must fail");
    let message = error.to_string();
    assert!(
        message.contains("disabled"),
        "the error must name the reason, got {message:?}"
    );
    assert!(
        message.contains(&id.to_string()),
        "the error must name the action id, got {message:?}"
    );

    assert_eq!(
        value_of(&mut session, "disabled").await,
        "disabled val",
        "the value of a disabled input must not change"
    );
    session.shutdown().await;
}

/// A fill on a readonly input is an error, and the value does not change.
#[tokio::test]
async fn fill_on_a_readonly_input_is_refused() {
    if flashbrowse_cdp::test_support::skip_no_chrome() {
        return;
    }
    let (_fixture, mut session, tree) = open_fixture().await;
    let id = action_id(&tree, "Readonly Field");

    let outcome = session.fill(id, "new value").await;
    let error = outcome.expect_err("a fill on a readonly input must fail");
    let message = error.to_string();
    assert!(
        message.contains("readonly"),
        "the error must name the reason, got {message:?}"
    );

    assert_eq!(
        value_of(&mut session, "readonly").await,
        "readonly val",
        "the value of a readonly input must not change"
    );
    session.shutdown().await;
}

/// A fill on an input inside a disabled fieldset is an error.
#[tokio::test]
async fn fill_on_an_input_in_a_disabled_fieldset_is_refused() {
    if flashbrowse_cdp::test_support::skip_no_chrome() {
        return;
    }
    let (_fixture, mut session, tree) = open_fixture().await;
    let id = action_id(&tree, "Fieldset Field");

    let outcome = session.fill(id, "new value").await;
    let error = outcome.expect_err("a fill on an input in a disabled fieldset must fail");
    let message = error.to_string();
    assert!(
        message.contains("fieldset"),
        "the error must name the reason, got {message:?}"
    );

    assert_eq!(
        value_of(&mut session, "fieldset").await,
        "fieldset val",
        "the value of an input in a disabled fieldset must not change"
    );
    session.shutdown().await;
}

/// A fill on a range input is an error: it takes a number, not free text.
#[tokio::test]
async fn fill_on_a_range_input_is_refused() {
    if flashbrowse_cdp::test_support::skip_no_chrome() {
        return;
    }
    let (_fixture, mut session, tree) = open_fixture().await;
    let id = action_id(&tree, "Range Field");

    let outcome = session.fill(id, "not a number").await;
    let error = outcome.expect_err("a fill on a range input must fail");
    let message = error.to_string();
    assert!(
        message.contains("range"),
        "the error must name the reason, got {message:?}"
    );

    assert_eq!(
        value_of(&mut session, "range").await,
        "50",
        "the value of a range input must not change"
    );
    session.shutdown().await;
}

/// A fill on a date input is an error: it takes a date, not free text.
#[tokio::test]
async fn fill_on_a_date_input_is_refused() {
    if flashbrowse_cdp::test_support::skip_no_chrome() {
        return;
    }
    let (_fixture, mut session, tree) = open_fixture().await;
    let id = action_id(&tree, "Month");

    let outcome = session.fill(id, "not a date").await;
    let error = outcome.expect_err("a fill on a date input must fail");
    let message = error.to_string();
    assert!(
        message.contains("date"),
        "the error must name the reason, got {message:?}"
    );

    assert_eq!(
        value_of(&mut session, "date").await,
        "2024-01-01",
        "the value of a date input must not change"
    );
    session.shutdown().await;
}

/// A click on a disabled button is an error, and nothing happened.
#[tokio::test]
async fn click_on_a_disabled_button_is_refused() {
    if flashbrowse_cdp::test_support::skip_no_chrome() {
        return;
    }
    let (_fixture, mut session, tree) = open_fixture().await;
    let id = action_id(&tree, "Disabled Button");

    let outcome = session.click(id).await;
    let error = outcome.expect_err("a click on a disabled button must fail");
    let message = error.to_string();
    assert!(
        message.contains("disabled"),
        "the error must name the reason, got {message:?}"
    );
    assert!(
        message.contains(&id.to_string()),
        "the error must name the action id, got {message:?}"
    );

    assert_eq!(
        text_of(&mut session, "clicked").await,
        "",
        "a disabled button must not run its handler"
    );
    session.shutdown().await;
}

/// The batch reports the field it stopped at, with the reason.
#[tokio::test]
async fn fill_form_reports_the_failing_field() {
    if flashbrowse_cdp::test_support::skip_no_chrome() {
        return;
    }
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
    assert!(
        outcome.completed.contains(&good),
        "the field before the failing one must still be filled"
    );

    assert_eq!(
        value_of(&mut session, "good").await,
        "Ada",
        "the fields before the failing one must keep their value"
    );
    assert_eq!(
        value_of(&mut session, "disabled").await,
        "disabled val",
        "the refused field must not change"
    );
    session.shutdown().await;
}

/// A normal fill still works, and so does a fill that changes nothing.
#[tokio::test]
async fn a_normal_fill_still_works_and_a_no_op_fill_is_a_success() {
    if flashbrowse_cdp::test_support::skip_no_chrome() {
        return;
    }
    let (_fixture, mut session, tree) = open_fixture().await;
    let id = action_id(&tree, "Good Field");

    session
        .fill(id, "Ada")
        .await
        .expect("a fill on an enabled input must succeed");
    assert_eq!(
        value_of(&mut session, "good").await,
        "Ada",
        "the value of an enabled input must change"
    );

    // Filling the value the field already holds is a legitimate no-op and
    // must stay a success.
    session
        .fill(id, "Ada")
        .await
        .expect("a fill with the value the field already holds must succeed");
    assert_eq!(
        value_of(&mut session, "good").await,
        "Ada",
        "the value of an enabled input must still be there"
    );
    session.shutdown().await;
}

/// The session stays usable after every refusal.
#[tokio::test]
async fn the_session_stays_usable_after_a_refusal() {
    if flashbrowse_cdp::test_support::skip_no_chrome() {
        return;
    }
    let (_fixture, mut session, tree) = open_fixture().await;
    let disabled = action_id(&tree, "Disabled Field");
    let good = action_id(&tree, "Good Field");

    assert!(
        session.fill(disabled, "nope").await.is_err(),
        "the disabled fill must fail"
    );

    // The session must still work: a normal fill, a normal click and a
    // fresh tree.
    session
        .fill(good, "Grace")
        .await
        .expect("the session must still fill after a refusal");
    assert_eq!(value_of(&mut session, "good").await, "Grace");

    let live = action_id(session.last_tree(), "Live Button");
    session
        .click(live)
        .await
        .expect("the session must still click after a refusal");
    assert_eq!(
        text_of(&mut session, "clicked").await,
        "clicked",
        "the click after a refusal must reach the page"
    );
    session.shutdown().await;
}

/// The error names the action, the action id and the reason.
#[tokio::test]
async fn the_error_names_the_action_the_action_id_and_the_reason() {
    if flashbrowse_cdp::test_support::skip_no_chrome() {
        return;
    }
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

/// A zero-opacity control still takes a click.
///
/// A custom checkbox keeps the native input at `opacity: 0` at full size and
/// draws its visual elsewhere, which is the mainstream pattern. The element
/// keeps its box and its hit testing, so a click reaches it exactly as it
/// reaches an opaque one. Treating the opacity as "not rendered" refused a
/// whole class of real form controls with an error that said the opposite of
/// what the page showed.
#[tokio::test]
async fn a_click_on_a_zero_opacity_control_checks_it() {
    if flashbrowse_cdp::test_support::skip_no_chrome() {
        return;
    }
    let (_fixture, mut session, tree) = open_fixture().await;
    let id = action_id(&tree, "Custom Check");

    session
        .click(id)
        .await
        .expect("a zero-opacity checkbox is rendered and takes the click");
    let checked = session
        .evaluate("String(document.getElementById('customCheck').checked)")
        .await
        .expect("evaluate");
    assert_eq!(
        checked.as_str().unwrap_or_default(),
        "true",
        "the click must have flipped the checkbox"
    );

    session.shutdown().await;
}

/// A click on an element the browser cannot deliver to is an error.
///
/// The disabled case was already refused. The geometric cases were not: an
/// element that takes no pointer events, an element with no size and an
/// element with another element on top of it all reported success, so the
/// caller could not tell that nothing happened.
#[tokio::test]
async fn a_click_on_an_element_the_browser_cannot_deliver_to_is_refused() {
    if flashbrowse_cdp::test_support::skip_no_chrome() {
        return;
    }
    let (_fixture, mut session, tree) = open_fixture().await;

    for (label, needle, reason) in [
        ("No Pointer", "No Pointer", "pointer events"),
        ("No Size", "No Size", "no size"),
        ("Covered Button", "Covered Button", "on top"),
    ] {
        let id = action_id(&tree, needle);
        let error = session
            .click(id)
            .await
            .expect_err("a click that cannot take effect must fail");
        let message = error.to_string();
        assert!(
            message.contains(reason),
            "the error for {label} must name the reason, got {message:?}"
        );
    }

    // The session must still work after the refusals.
    let live = action_id(session.last_tree(), "Live Button");
    session
        .click(live)
        .await
        .expect("the session must still click after a refusal");
    assert_eq!(
        text_of(&mut session, "clicked").await,
        "clicked",
        "the click after a refusal must reach the page"
    );
    session.shutdown().await;
}
