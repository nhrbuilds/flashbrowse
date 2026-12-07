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
async fn press_key_types_a_punctuation_character() {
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

    // A punctuation character needs the shift key on a US layout. Before
    // the fix every symbol was refused as an unsupported key.
    session.press_key("!").await.expect("press !");

    let value = session
        .evaluate("document.querySelector('input').value")
        .await
        .expect("evaluate");
    assert_eq!(
        value.as_str(),
        Some("!"),
        "the punctuation character must reach the field"
    );
    session.shutdown().await;
}

#[tokio::test]
async fn press_key_sends_a_function_key() {
    if flashbrowse_cdp::find_chrome(None).is_err() {
        eprintln!("SKIP: no Chromium binary found");
        return;
    }
    let mut session = BrowserSession::launch(SessionConfig::default())
        .await
        .expect("launch");
    let tree = session
        .open(
        "data:text/html,<html><body><input type='text' aria-label='Name'><script>window.__keys=[];document.addEventListener('keydown',function(e){window.__keys.push(e.key);});</script></body></html>"
    )
        .await
        .expect("open");
    let id = only_action_id(&session, &tree);
    session.click(id).await.expect("click");

    // F2 has no default action in the browser, so the page can report it.
    session.press_key("F2").await.expect("press F2");

    let keys = session
        .evaluate("window.__keys.join(',')")
        .await
        .expect("evaluate");
    assert_eq!(
        keys.as_str(),
        Some("F2"),
        "the function key must reach the page"
    );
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
    // The form target is a data: URL so no server is needed. The submit
    // handler records the submit in the title and cancels the navigation.
    let tree = session
        .open(r#"data:text/html,<html><body><form action="data:text/html,submitted" onsubmit="document.title='submitted';return false"><input type="text" name="q" aria-label="Query"></form></body></html>"#)
        .await
        .expect("open");
    let id = only_action_id(&session, &tree);
    session.click(id).await.expect("click");

    session.press_key("Enter").await.expect("press Enter");

    let title = session.evaluate("document.title").await.expect("evaluate");
    assert_eq!(
        title.as_str(),
        Some("submitted"),
        "Enter must submit the form"
    );
    session.shutdown().await;
}
