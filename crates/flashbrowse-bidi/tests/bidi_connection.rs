use flashbrowse_bidi::launcher::{find_firefox, launch_connected_firefox, FirefoxLaunchOptions};
use flashbrowse_bidi::protocol::{browsing_context, script, session};
use flashbrowse_bidi::BidiClient;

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

#[tokio::test]
async fn live_firefox_bidi_round_trip_and_reattach() -> anyhow::Result<()> {
    if !firefox_available("live_firefox_bidi_round_trip_and_reattach") {
        return Ok(());
    }

    let (mut firefox, client) = launch_connected_firefox(FirefoxLaunchOptions {
        headless: true,
        persistent: true,
        ..Default::default()
    })
    .await?;

    let status = session::status(&client).await?;
    assert!(status.ready);

    let new_sess = session::new(&client).await?;
    assert!(!new_sess.session_id.is_empty());

    let tree = browsing_context::get_tree(&client, None, None).await?;
    let ctx = tree.first().expect("initial Firefox tab").context.clone();

    browsing_context::navigate(
        &client,
        &ctx,
        "data:text/html,<h1 id='h'>BiDi Works</h1>",
        "complete",
    )
    .await?;

    let eval = script::evaluate(
        &client,
        &ctx,
        "document.getElementById('h').textContent",
        false,
    )
    .await?;
    assert_eq!(eval.value, "BiDi Works");

    // Simulate persistent detach + re-attach across CLI invocations.
    let ws_url = firefox.ws_url().to_string();
    session::end(&client).await?;
    client.shutdown();

    let client2 = BidiClient::connect(&ws_url).await?;
    session::new(&client2).await?;
    let tree2 = browsing_context::get_tree(&client2, None, None).await?;
    assert_eq!(tree2.len(), 1);
    let eval2 = script::evaluate(
        &client2,
        &tree2[0].context,
        "document.getElementById('h').textContent",
        false,
    )
    .await?;
    assert_eq!(eval2.value, "BiDi Works");

    session::end(&client2).await?;
    client2.shutdown();
    firefox.shutdown().await;
    Ok(())
}

/// One Firefox at a time: each test launches a whole browser, and a loaded
/// runner cannot feed two at once.
static FIREFOX_SESSION_LOCK: std::sync::LazyLock<tokio::sync::Mutex<()>> =
    std::sync::LazyLock::new(|| tokio::sync::Mutex::new(()));

/// Attaching must leave the document alone.
///
/// A session that attaches to an already running Firefox has no target
/// context, so it takes the browser's first context as it is. Probing that
/// context by navigating it to `about:blank` (the earlier liveness check) would
/// erase the page the caller attached to.
#[tokio::test]
async fn live_attach_keeps_the_open_document() -> anyhow::Result<()> {
    if !firefox_available("live_attach_keeps_the_open_document") {
        return Ok(());
    }
    let _guard = FIREFOX_SESSION_LOCK.lock().await;

    let (mut firefox, client) = launch_connected_firefox(FirefoxLaunchOptions {
        headless: true,
        persistent: true,
        ..Default::default()
    })
    .await?;

    session::new(&client).await?;
    let tree = browsing_context::get_tree(&client, None, None).await?;
    let ctx = tree.first().expect("initial Firefox tab").context.clone();
    browsing_context::navigate(
        &client,
        &ctx,
        "data:text/html,<h1 id='kept'>Kept document</h1>",
        "complete",
    )
    .await?;

    let (attached, _) = browsing_context::context_for_attach(&client).await?;
    assert_eq!(attached, ctx, "the attach keeps the existing tab");
    let eval = script::evaluate(&client, &attached, "document.body.textContent", false).await?;
    assert_eq!(
        eval.value, "Kept document",
        "the attached document must not have been navigated away"
    );

    session::end(&client).await?;
    client.shutdown();
    firefox.shutdown().await;
    Ok(())
}

/// A fresh launch yields a context the session can actually address, after
/// the read-only liveness probe.
#[tokio::test]
async fn live_fresh_startup_yields_a_usable_context() -> anyhow::Result<()> {
    if !firefox_available("live_fresh_startup_yields_a_usable_context") {
        return Ok(());
    }
    let _guard = FIREFOX_SESSION_LOCK.lock().await;

    let (mut firefox, client) = launch_connected_firefox(FirefoxLaunchOptions {
        headless: true,
        ..Default::default()
    })
    .await?;

    session::new(&client).await?;
    let (ctx, _) = browsing_context::context_for_startup(&client).await?;
    let eval = script::evaluate(&client, &ctx, "1", false).await?;
    assert_eq!(eval.value, serde_json::json!(1));

    session::end(&client).await?;
    client.shutdown();
    firefox.shutdown().await;
    Ok(())
}
