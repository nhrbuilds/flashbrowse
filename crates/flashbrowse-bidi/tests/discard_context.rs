//! What Firefox really answers when the context to create against is gone.
//!
//! The launch retry in `protocol::browsing_context` exists for one error and
//! nothing else: `no such frame` whose message says `DiscardedBrowsingContext`,
//! which Firefox produces when it has unloaded the tab it would create against.
//! That state cannot be produced from outside the browser (see
//! `handoffs/1.11.0/launch-retry-limit.md`), so these tests pin the neighbouring
//! error shapes against a live browser instead. They are the reason a blanket
//! "retry any `no such frame`" fix would be wrong: a closed reference context
//! produces the same protocol error with a different message, and retrying it
//! cannot help because the context is gone for good.

use flashbrowse_bidi::launcher::{find_firefox, launch_connected_firefox, FirefoxLaunchOptions};
use flashbrowse_bidi::protocol::{browsing_context, session};

fn firefox_available(test_name: &str) -> bool {
    match find_firefox(None) {
        Ok(_) => true,
        Err(error) if std::env::var("FLASHBROWSE_REQUIRE_FIREFOX").as_deref() == Ok("1") => {
            panic!("{test_name} requires Firefox, but discovery failed: {error:?}");
        }
        Err(error) => {
            eprintln!("skipping {test_name}: Firefox not found ({error:?})");
            false
        }
    }
}

/// A context that was closed is `no such frame` with the not-found message, not
/// the discard message, and `create` returns it unchanged.
#[tokio::test]
async fn a_closed_reference_context_is_not_the_discard_error() {
    if !firefox_available("a_closed_reference_context_is_not_the_discard_error") {
        return;
    }
    let (mut firefox, client) = launch_connected_firefox(FirefoxLaunchOptions::default())
        .await
        .expect("launch Firefox");
    session::new(&client).await.expect("session.new");

    let created = browsing_context::create(&client, "tab", None, None)
        .await
        .expect("a plain tab");
    browsing_context::close(&client, &created)
        .await
        .expect("close");

    let error = browsing_context::create(&client, "tab", None, Some(&created))
        .await
        .expect_err("a closed context cannot be a reference");
    let message = error.to_string();
    assert!(
        message.contains("no such frame"),
        "a closed reference context is a protocol no such frame: {message}"
    );
    assert!(
        !message.contains("DiscardedBrowsingContext"),
        "a closed context is gone, not discarded, so this must not look like the error the launch \
         retry answers: {message}"
    );

    // The session still works: the failure was the reference, not the browser.
    let after = browsing_context::create(&client, "tab", None, None)
        .await
        .expect("a tab after the refused one");
    assert!(!after.is_empty());

    drop(client);
    firefox.shutdown().await;
}

/// The plain path still creates a tab on a live browser, so the tests above
/// are comparing against a session that works.
#[tokio::test]
async fn a_plain_create_returns_a_context() {
    if !firefox_available("a_plain_create_returns_a_context") {
        return;
    }
    let (mut firefox, client) = launch_connected_firefox(FirefoxLaunchOptions::default())
        .await
        .expect("launch Firefox");
    session::new(&client).await.expect("session.new");
    let created = browsing_context::create(&client, "tab", None, None)
        .await
        .expect("a plain tab");
    assert!(!created.is_empty(), "a created context has an id");
    drop(client);
    firefox.shutdown().await;
}
