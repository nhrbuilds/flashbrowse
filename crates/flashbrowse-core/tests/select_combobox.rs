//! `select` on framework comboboxes that are not native `<select>` elements.
//!
//! These drive the action the way a person would: a real click opens the
//! popup, the option list is read from the document and any open shadow root,
//! and the matching option gets a real click. Every test reads the page state
//! back afterwards, because a returned tree is not proof that the option
//! changed.

use std::path::PathBuf;

use flashbrowse_core::{BrowserSession, CoreError, SessionConfig};

/// The fixture pages are local files, so the session needs the explicit
/// local-file opt-in.
fn local_fixture_config() -> SessionConfig {
    SessionConfig {
        allow_file: true,
        ..Default::default()
    }
}

fn fixture_url(name: &str) -> String {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
    format!("file://{}", dir.join(name).display())
}

async fn open(name: &str) -> BrowserSession {
    let mut session = BrowserSession::launch(local_fixture_config())
        .await
        .expect("launch");
    session.open(&fixture_url(name)).await.expect("open");
    session
}

/// The action ID of the first numbered line whose role matches.
fn action_id_for(tree: &str, role: &str) -> u32 {
    for line in tree.lines() {
        let trimmed = line.trim_start();
        let Some(rest) = trimmed.strip_prefix('[') else {
            continue;
        };
        let Some((id, tail)) = rest.split_once(']') else {
            continue;
        };
        if tail.trim_start().starts_with(role) {
            return id.parse().expect("numeric action id");
        }
    }
    panic!("no [{role}] line in the tree:\n{tree}");
}

async fn selected(session: &BrowserSession) -> String {
    session
        .evaluate("window.__selected === undefined ? '' : String(window.__selected)")
        .await
        .expect("read selection")
        .as_str()
        .unwrap_or_default()
        .to_string()
}

/// A div-based combobox with a listbox in the same document.
#[tokio::test]
async fn portal_combobox_selects_by_visible_text() {
    if flashbrowse_cdp::test_support::skip_no_chrome() {
        return;
    }
    let mut session = open("combobox-portal.html").await;
    let id = action_id_for(session.last_tree(), "Combobox");

    session.select(id, "France").await.expect("select France");

    assert_eq!(selected(&session).await, "fr");
    let label = session
        .evaluate("document.getElementById('trigger').textContent")
        .await
        .expect("read trigger");
    assert_eq!(label.as_str(), Some("France"));
    let expanded = session
        .evaluate("document.getElementById('trigger').getAttribute('aria-expanded')")
        .await
        .expect("read aria-expanded");
    assert_eq!(expanded.as_str(), Some("false"), "the popup must close");
    session.shutdown().await;
}

/// Whitespace is collapsed the way the reference implementations do it.
#[tokio::test]
async fn portal_combobox_matches_a_collapsed_whitespace_label() {
    if flashbrowse_cdp::test_support::skip_no_chrome() {
        return;
    }
    let mut session = open("combobox-portal.html").await;
    let id = action_id_for(session.last_tree(), "Combobox");

    session
        .select(id, "Blue Label")
        .await
        .expect("the doubled space in the label must not block the match");

    assert_eq!(selected(&session).await, "nl");
    session.shutdown().await;
}

/// A disabled option is not selectable, and the error says what was available.
#[tokio::test]
async fn portal_combobox_refuses_a_disabled_option() {
    if flashbrowse_cdp::test_support::skip_no_chrome() {
        return;
    }
    let mut session = open("combobox-portal.html").await;
    let id = action_id_for(session.last_tree(), "Combobox");

    let error = session
        .select(id, "Germany")
        .await
        .expect_err("a disabled option must not be selectable");
    assert!(
        matches!(error, CoreError::SelectNoMatch { .. }),
        "expected SelectNoMatch, got {error:?}"
    );
    let message = error.to_string();
    assert!(
        message.contains("France"),
        "the error must list the selectable options: {message}"
    );
    assert_eq!(selected(&session).await, "", "nothing may be selected");
    session.shutdown().await;
}

/// An option that does not exist is an error, not a silent success.
#[tokio::test]
async fn portal_combobox_no_match_is_an_error() {
    if flashbrowse_cdp::test_support::skip_no_chrome() {
        return;
    }
    let mut session = open("combobox-portal.html").await;
    let id = action_id_for(session.last_tree(), "Combobox");

    let error = session
        .select(id, "Atlantis")
        .await
        .expect_err("a no-match select must be an error");
    assert!(matches!(error, CoreError::SelectNoMatch { .. }));
    assert_eq!(selected(&session).await, "");
    session.shutdown().await;
}

/// The option list lives inside an open shadow root.
#[tokio::test]
async fn shadow_combobox_selects_an_option_in_an_open_shadow_root() {
    if flashbrowse_cdp::test_support::skip_no_chrome() {
        return;
    }
    let mut session = open("combobox-shadow.html").await;
    let id = action_id_for(session.last_tree(), "Combobox");

    session.select(id, "Banana").await.expect("select Banana");

    assert_eq!(selected(&session).await, "banana");
    session.shutdown().await;
}

/// A filtering combobox only renders options after typing.
#[tokio::test]
async fn typeahead_combobox_types_before_selecting() {
    if flashbrowse_cdp::test_support::skip_no_chrome() {
        return;
    }
    let mut session = open("combobox-typeahead.html").await;
    let id = action_id_for(session.last_tree(), "Combobox");

    session.select(id, "Banana").await.expect("select Banana");

    assert_eq!(selected(&session).await, "Banana");
    let value = session
        .evaluate("document.getElementById('combo').value")
        .await
        .expect("read input value");
    assert_eq!(value.as_str(), Some("Banana"));
    session.shutdown().await;
}

/// A filtering combobox with no match still reports an error.
#[tokio::test]
async fn typeahead_combobox_no_match_is_an_error() {
    if flashbrowse_cdp::test_support::skip_no_chrome() {
        return;
    }
    let mut session = open("combobox-typeahead.html").await;
    let id = action_id_for(session.last_tree(), "Combobox");

    let error = session
        .select(id, "Zucchini")
        .await
        .expect_err("a no-match select must be an error");
    assert!(matches!(error, CoreError::SelectNoMatch { .. }));
    assert_eq!(selected(&session).await, "");
    session.shutdown().await;
}

/// `input` fires before `change`, and `input` crosses a shadow boundary.
#[tokio::test]
async fn native_select_dispatches_input_before_change() {
    if flashbrowse_cdp::test_support::skip_no_chrome() {
        return;
    }
    let mut session = BrowserSession::launch(local_fixture_config())
        .await
        .expect("launch");
    let html = "<html><body><select id='s'>\
<option value='a'>Alpha</option><option value='b'>Beta</option></select>\
<script>window.__events=[];const s=document.getElementById('s');\
s.addEventListener('input',()=>window.__events.push('input'));\
s.addEventListener('change',()=>window.__events.push('change'));</script>\
</body></html>";
    session
        .open(&format!("data:text/html,{}", html.replace('#', "%23")))
        .await
        .expect("open");
    let id = action_id_for(session.last_tree(), "Combobox");

    session.select(id, "Beta").await.expect("select Beta");

    let events = session
        .evaluate("window.__events.join(',')")
        .await
        .expect("read events");
    assert_eq!(
        events.as_str(),
        Some("input,change"),
        "input must be dispatched before change"
    );
    session.shutdown().await;
}

/// A disabled native option is not selectable either.
#[tokio::test]
async fn native_select_refuses_a_disabled_option() {
    if flashbrowse_cdp::test_support::skip_no_chrome() {
        return;
    }
    let mut session = BrowserSession::launch(local_fixture_config())
        .await
        .expect("launch");
    let html = "<html><body><select id='s'>\
<option value='a'>Alpha</option>\
<option value='b' disabled>Beta</option></select></body></html>";
    session
        .open(&format!("data:text/html,{}", html.replace('#', "%23")))
        .await
        .expect("open");
    let id = action_id_for(session.last_tree(), "Combobox");

    let error = session
        .select(id, "Beta")
        .await
        .expect_err("a disabled option must not be selectable");
    assert!(matches!(error, CoreError::SelectNoMatch { .. }));
    let value = session
        .evaluate("document.getElementById('s').value")
        .await
        .expect("read value");
    assert_eq!(value.as_str(), Some("a"), "the selection must not change");
    session.shutdown().await;
}

/// A combobox inside a same-process iframe must click its own option.
///
/// `getBoundingClientRect` is relative to the frame the script runs in, while
/// `Input.dispatchMouseEvent` coordinates are in the top frame's viewport. The
/// fixture pushes the frame 140 px down, so a click at frame-local coordinates
/// would land on the spacer paragraph, leave the popup open, and now fail the
/// post-click verification.
#[tokio::test]
async fn an_iframe_combobox_selects_its_own_option() {
    if flashbrowse_cdp::test_support::skip_no_chrome() {
        return;
    }
    let mut session = open("combobox-iframe.html").await;
    let id = action_id_for(session.last_tree(), "Combobox");

    let tree = session
        .select(id, "France")
        .await
        .expect("selecting inside a same-process iframe must click the option");

    assert!(
        tree.contains("France"),
        "the frame combobox must show the selection:\n{tree}"
    );
    assert!(
        !tree.contains("Choose a country"),
        "the trigger must no longer read as unset:\n{tree}"
    );
    session.shutdown().await;
}

/// An option outside the popup this combobox owns must not be clicked.
///
/// The fixture puts a `role="menuitem"` decoy earlier in the document than the
/// real listbox. A whole-document scan would take the decoy first.
#[tokio::test]
async fn a_decoy_outside_the_popup_is_not_selected() {
    if flashbrowse_cdp::test_support::skip_no_chrome() {
        return;
    }
    let mut session = open("combobox-scoped.html").await;
    let id = action_id_for(session.last_tree(), "Combobox");

    session.select(id, "France").await.expect("select France");

    assert_eq!(
        selected(&session).await,
        "fr",
        "the real option was clicked"
    );
    let decoy = session
        .evaluate("window.__decoy === undefined ? '' : String(window.__decoy)")
        .await
        .expect("read decoy");
    assert_eq!(
        decoy.as_str(),
        Some(""),
        "the decoy outside the popup must never be clicked"
    );
    session.shutdown().await;
}

/// A failed `select` must leave the page in a known state and refresh the ids.
///
/// The popup the attempt opened has to be dismissed, and the action map has to
/// describe the page as it is now, so the ids the caller holds are still valid.
#[tokio::test]
async fn a_failed_select_dismisses_the_popup_and_refreshes_the_ids() {
    if flashbrowse_cdp::test_support::skip_no_chrome() {
        return;
    }
    let mut session = open("combobox-portal.html").await;
    let id = action_id_for(session.last_tree(), "Combobox");

    let error = session
        .select(id, "Atlantis")
        .await
        .expect_err("a no-match select must be an error");
    assert!(matches!(error, CoreError::SelectNoMatch { .. }));

    let expanded = session
        .evaluate("document.getElementById('trigger').getAttribute('aria-expanded')")
        .await
        .expect("read aria-expanded");
    assert_eq!(
        expanded.as_str(),
        Some("false"),
        "a failed select must dismiss the popup it opened"
    );

    // The tree must describe the page as it is now: the closed popup's options
    // are gone, so the ids the caller holds cannot be stale.
    let tree = session.last_tree().to_string();
    assert!(
        !tree.contains("Japan"),
        "the dismissed popup's options must not still be in the tree:\n{tree}"
    );

    // And the session must still be usable through the ids it already had.
    session
        .select(id, "France")
        .await
        .expect("the same id must still work after a failed select");
    assert_eq!(selected(&session).await, "fr");
    session.shutdown().await;
}
