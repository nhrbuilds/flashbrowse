//! Live `press_key` against `data:` pages. Requires system Chromium -
//! skipped when absent.

use flashbrowse_core::{BrowserSession, SessionConfig};

/// The page has exactly one actionable element; return its action id.
fn only_action_id(session: &BrowserSession, tree: &str) -> u32 {
    let ids: Vec<u32> = session.action_map().keys().copied().collect();
    assert_eq!(
        ids.len(),
        1,
        "expected one action, tree:
{tree}"
    );
    ids[0]
}

#[tokio::test]
async fn press_key_types_printable_char_into_focused_input() {
    if flashbrowse_cdp::find_chrome(None).is_err() {
        eprintln!("SKIP: no Chromium binary found");
        return;
    }
    let mut session = BrowserSession::launch(SessionConfig::default())
        .await
        .expect("launch");
    let tree = session
        .open("data:text/html,<html><body><input type='text' aria-label='Name'></body></html>")
        .await
        .expect("open");
    let id = only_action_id(&session, &tree);
    session.click(id).await.expect("click");

    session.press_key("a").await.expect("press a");

    let value = session
        .evaluate("document.querySelector('input').value")
        .await
        .expect("evaluate");
    assert_eq!(value.as_str(), Some("a"));
    session.shutdown().await;
}

#[tokio::test]
async fn press_key_enter_submits_single_input_form() {
    if flashbrowse_cdp::find_chrome(None).is_err() {
        eprintln!("SKIP: no Chromium binary found");
        return;
    }
    let mut session = BrowserSession::launch(SessionConfig::default())
        .await
        .expect("launch");
    // The form target is a data: URL so no server is needed.
    let tree = session
        .open("data:text/html,<html><body><form action='data:text/html,submitted'><input type='text' name='q' aria-label='Query'></form></body></html>")
        .await
        .expect("open");
    let id = only_action_id(&session, &tree);
    session.click(id).await.expect("click");

    session.press_key("Enter").await.expect("press Enter");
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;

    let href = session.evaluate("location.href").await.expect("evaluate");
    let href = href.as_str().unwrap_or_default().to_string();
    assert!(
        href.contains("submitted"),
        "Enter must submit the form, href: {href}"
    );
    session.shutdown().await;
}
