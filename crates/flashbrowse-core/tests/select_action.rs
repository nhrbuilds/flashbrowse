//! `select` action regression tests.
//!
//! `browser_act {action: "select"}` was broken in v1.6.0 and nothing caught it,
//! because `select` was the only action with no test. Two independent defects
//! made it fail every time:
//!
//! 1. `Runtime.callFunctionOn`'s `arguments` were sent as bare JSON values.
//!    Chrome requires a `CallArgument` object per argument, so the call was
//!    rejected with `-32602 Invalid parameters (CBOR: map start expected)`.
//! 2. The match text was JSON-encoded and then wrapped again, so the page
//!    received the literal `"France"` (quotes included) and matched nothing.
//!
//! Shipped together in v1.6.0, the two defects made the action fail loudly:
//! Chrome rejected the call with `-32602` before any matching happened, so a
//! success-code assertion would have caught it. Defect 2 is the silent one on
//! its own, because that call succeeds and matches nothing. Neither was caught
//! because `select` had no test at all, not because an assertion was fooled.
//!
//! Every test here therefore **reads the element's value back** after the
//! action: a returned tree is not proof that the option changed. The no-match
//! test is the negative control for the silent half of the bug.

use flashbrowse_core::{BrowserSession, CoreError, SessionConfig};

/// A page with two options, so "did it change" is observable: `jp` is selected
/// initially and `fr` is the target.
const SELECT_HTML: &str = "<html><body>\
<label for=\"country\">Country</label>\
<select id=\"country\" name=\"country\">\
<option value=\"fr\">France</option>\
<option value=\"jp\" selected>Japan</option>\
</select>\
</body></html>";

/// A page with a select that takes many choices.
///
/// A multiple select builds its selection over more than one call, so the
/// second call must keep the first choice instead of replacing it.
const MULTI_SELECT_HTML: &str = "<html><body><label for=\"langs\">Languages</label><select id=\"langs\" name=\"langs\" multiple><option value=\"en\">English</option><option value=\"fr\">French</option><option value=\"de\">German</option></select></body></html>";

/// The `action_id` of the combobox in the rendered tree.
fn combobox_id(tree: &str) -> u32 {
    tree.lines()
        .find_map(|line| {
            let line = line.trim_start();
            if !line.contains("Combobox") {
                return None;
            }
            let start = line.find('[')? + 1;
            let end = line[start..].find(']')? + start;
            line[start..end].parse().ok()
        })
        .expect("the fixture must expose a numbered Combobox in the tree")
}

/// The select element's current value, read from the live page.
async fn current_value(session: &BrowserSession) -> String {
    session
        .evaluate("document.getElementById('country').value")
        .await
        .expect("read value")
        .as_str()
        .unwrap_or_default()
        .to_string()
}

async fn open_fixture() -> BrowserSession {
    let mut session = BrowserSession::launch(SessionConfig::default())
        .await
        .expect("launch");
    session
        .open(&format!(
            "data:text/html,{}",
            SELECT_HTML.replace('#', "%23")
        ))
        .await
        .expect("open");
    session
}

/// Open the page with a multiple select.
async fn open_multi_fixture() -> BrowserSession {
    let mut session = BrowserSession::launch(SessionConfig::default())
        .await
        .expect("launch");
    session
        .open(&format!(
            "data:text/html,{}",
            MULTI_SELECT_HTML.replace('#', "%23")
        ))
        .await
        .expect("open");
    session
}

/// The `action_id` of the listbox in the rendered tree.
///
/// A select that takes one choice reads as a combobox, and one that takes
/// many reads as a listbox.
fn listbox_id(tree: &str) -> u32 {
    tree.lines()
        .find_map(|line| {
            let line = line.trim_start();
            if !line.contains("Listbox") {
                return None;
            }
            let start = line.find('[')? + 1;
            let end = line[start..].find(']')? + start;
            line[start..end].parse().ok()
        })
        .expect("the fixture must expose a numbered Listbox in the tree")
}

/// The values a multiple select currently holds, read from the live page.
async fn selected_values(session: &BrowserSession) -> Vec<String> {
    let value = session
        .evaluate(
            "JSON.stringify(Array.from(document.getElementById('langs').selectedOptions).map(function (o) { return o.value; }))",
        )
        .await
        .expect("read the selected options");
    let text = value.as_str().unwrap_or_default().to_string();
    serde_json::from_str(&text).unwrap_or_default()
}

#[tokio::test]
async fn select_changes_the_option_by_visible_text() {
    if flashbrowse_cdp::test_support::skip_no_chrome() {
        return;
    }
    let mut session = open_fixture().await;
    let id = combobox_id(session.last_tree());

    // Precondition: the fixture starts on Japan, so a passing test cannot be an
    // accidental no-op.
    assert_eq!(
        current_value(&session).await,
        "jp",
        "the fixture must start on Japan for this test to mean anything"
    );

    session.select(id, "France").await.expect("select France");

    assert_eq!(
        current_value(&session).await,
        "fr",
        "selecting by visible text must change the element's value to fr"
    );
    session.shutdown().await;
}

#[tokio::test]
async fn select_changes_the_option_by_value() {
    if flashbrowse_cdp::test_support::skip_no_chrome() {
        return;
    }
    let mut session = open_fixture().await;
    let id = combobox_id(session.last_tree());

    session.select(id, "fr").await.expect("select by value");

    assert_eq!(
        current_value(&session).await,
        "fr",
        "selecting by option value must also work"
    );
    session.shutdown().await;
}

/// A text that matches no option must report an error and leave the element
/// alone.
///
/// This is the negative control for the encoding bug: with the double-encoded
/// argument, `"France"` matched nothing and the value silently stayed `jp`.
/// The caller has to be able to tell that from a success, so a no-match is an
/// error rather than a silent `Ok`.
/// A second selection on a multiple select keeps the first one.
///
/// A multiple select is chosen over more than one call, so a call that
/// replaced the earlier choice would make a multi-selection impossible to
/// build.
#[tokio::test]
async fn a_second_select_on_a_multiple_select_keeps_the_first_choice() {
    if flashbrowse_cdp::test_support::skip_no_chrome() {
        return;
    }
    let mut session = open_multi_fixture().await;
    let id = listbox_id(session.last_tree());

    session.select(id, "English").await.expect("select English");
    session.select(id, "French").await.expect("select French");

    let selected = selected_values(&session).await;
    assert!(
        selected.contains(&"en".to_string()),
        "the first choice must survive: {selected:?}"
    );
    assert!(
        selected.contains(&"fr".to_string()),
        "the second choice must be there too: {selected:?}"
    );
    session.shutdown().await;
}

#[tokio::test]
async fn select_with_no_match_reports_an_error_and_changes_nothing() {
    if flashbrowse_cdp::test_support::skip_no_chrome() {
        return;
    }
    let mut session = open_fixture().await;
    let id = combobox_id(session.last_tree());

    let error = session
        .select(id, "Atlantis")
        .await
        .expect_err("a no-match select must be an error");
    assert!(
        matches!(error, CoreError::SelectNoMatch { .. }),
        "expected SelectNoMatch, got {error:?}"
    );
    let message = error.to_string();
    assert!(
        message.contains("France") && message.contains("Japan"),
        "the error must list what was available: {message}"
    );

    assert_eq!(
        current_value(&session).await,
        "jp",
        "an unmatched option must not change the selection"
    );
    session.shutdown().await;
}

/// Surrounding whitespace is trimmed before matching, as documented.
#[tokio::test]
async fn select_trims_whitespace_around_the_text() {
    if flashbrowse_cdp::test_support::skip_no_chrome() {
        return;
    }
    let mut session = open_fixture().await;
    let id = combobox_id(session.last_tree());

    session
        .select(id, "  France  ")
        .await
        .expect("select padded");

    assert_eq!(
        current_value(&session).await,
        "fr",
        "the match text is trimmed before comparison"
    );
    session.shutdown().await;
}

/// A target that is neither a `<select>` nor a combobox must be refused.
///
/// `select` on a button has no options, so the value cannot change. The action
/// reports it as an error instead of silently returning a tree, and the page
/// must be untouched.
#[tokio::test]
async fn select_on_a_non_combobox_target_is_refused_and_leaves_it_unchanged() {
    if flashbrowse_cdp::test_support::skip_no_chrome() {
        return;
    }
    let mut session = BrowserSession::launch(SessionConfig::default())
        .await
        .expect("launch");
    let tree = session
        .open("data:text/html,<html><body><button id=\"b\">Press</button></body></html>")
        .await
        .expect("open");
    let id = tree
        .lines()
        .find_map(|line| {
            let line = line.trim_start();
            if !line.contains("Button") {
                return None;
            }
            let start = line.find('[')? + 1;
            let end = line[start..].find(']')? + start;
            line[start..end].parse().ok()
        })
        .expect("a numbered Button");

    let error = session
        .select(id, "Anything")
        .await
        .expect_err("select on a button must be refused");
    assert!(
        matches!(error, CoreError::NotACombobox { .. }),
        "expected NotACombobox, got {error:?}"
    );

    let still_present = session
        .evaluate("document.getElementById('b').textContent")
        .await
        .expect("read button");
    assert_eq!(still_present.as_str(), Some("Press"));
    session.shutdown().await;
}
