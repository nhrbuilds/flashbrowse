//! The stealth script must not fight the browser.
//!
//! Two of the evasions the script used to apply were wrong: the plugins
//! and the mime types were plain arrays, and the webdriver property was
//! left on Navigator.prototype where a detector finds it. The locale and
//! the touch points were overwritten with fixed values, so a session that
//! emulated a locale or a touch device lost the emulation.
//!
//! Requires system Chromium - skipped when absent.

use flashbrowse_cdp::protocol::runtime;
use flashbrowse_core::{BrowserSession, EmulationOptions, SessionConfig};

/// Read one value from the page.
async fn evaluate(session: &BrowserSession, expression: &str) -> serde_json::Value {
    let sid = session.session_id().to_string();
    let client = session.client();
    runtime::evaluate(&client, &sid, expression)
        .await
        .expect("evaluate")
        .result
        .value
        .unwrap_or(serde_json::Value::Null)
}

#[tokio::test]
async fn the_plugins_carry_the_tag_of_a_real_browser() {
    if flashbrowse_cdp::test_support::skip_no_chrome() {
        return;
    }

    let mut session = BrowserSession::launch(SessionConfig::default())
        .await
        .expect("launch session");
    session
        .open("data:text/html,<html><body><h1>stealth</h1></body></html>")
        .await
        .expect("open data url");

    let tag = evaluate(
        &session,
        "Object.prototype.toString.call(navigator.plugins)",
    )
    .await;
    assert_eq!(
        tag,
        serde_json::Value::String("[object PluginArray]".to_string()),
        "navigator.plugins does not carry the PluginArray tag"
    );

    let is_array = evaluate(&session, "Array.isArray(navigator.plugins)").await;
    assert_eq!(
        is_array,
        serde_json::Value::Bool(false),
        "navigator.plugins is still a plain array"
    );

    let mime_tag = evaluate(
        &session,
        "Object.prototype.toString.call(navigator.mimeTypes)",
    )
    .await;
    assert_eq!(
        mime_tag,
        serde_json::Value::String("[object MimeTypeArray]".to_string()),
        "navigator.mimeTypes does not carry the MimeTypeArray tag"
    );

    let named = evaluate(
        &session,
        "navigator.plugins.namedItem('Chrome PDF Plugin') ? true : false",
    )
    .await;
    assert_eq!(
        named,
        serde_json::Value::Bool(true),
        "navigator.plugins.namedItem does not find a plugin"
    );

    session.shutdown().await;
}

#[tokio::test]
async fn the_webdriver_property_is_gone_from_the_prototype() {
    if flashbrowse_cdp::test_support::skip_no_chrome() {
        return;
    }

    let mut session = BrowserSession::launch(SessionConfig::default())
        .await
        .expect("launch session");
    session
        .open("data:text/html,<html><body><h1>stealth</h1></body></html>")
        .await
        .expect("open data url");

    let descriptor = evaluate(
        &session,
        "Object.getOwnPropertyDescriptor(Navigator.prototype, 'webdriver') === undefined",
    )
    .await;
    assert_eq!(
        descriptor,
        serde_json::Value::Bool(true),
        "Navigator.prototype still carries a webdriver descriptor"
    );

    let in_navigator = evaluate(&session, "'webdriver' in navigator").await;
    assert_eq!(
        in_navigator,
        serde_json::Value::Bool(false),
        "navigator still carries a webdriver property"
    );

    session.shutdown().await;
}

#[tokio::test]
async fn an_emulated_locale_and_touch_device_win_over_the_stealth_script() {
    if flashbrowse_cdp::test_support::skip_no_chrome() {
        return;
    }

    let mut session = BrowserSession::launch(SessionConfig::default())
        .await
        .expect("launch session");
    session
        .open("data:text/html,<html><body><h1>stealth</h1></body></html>")
        .await
        .expect("open data url");

    // The stealth script must not define the locale and the touch points on
    // the navigator: an own property would sit in front of the value the
    // browser reports and undo the emulation.
    for name in ["language", "languages", "maxTouchPoints"] {
        let own = evaluate(
            &session,
            &format!("Object.getOwnPropertyDescriptor(navigator, '{name}') === undefined"),
        )
        .await;
        assert_eq!(
            own,
            serde_json::Value::Bool(true),
            "the stealth script overrides navigator.{name}"
        );
    }

    session
        .emulate(EmulationOptions {
            locale: Some("de-DE".to_string()),
            ..EmulationOptions::default()
        })
        .await
        .expect("emulate locale");
    let language = evaluate(&session, "navigator.language").await;
    assert_eq!(
        language,
        serde_json::Value::String("de-DE".to_string()),
        "the emulated locale is not visible to the page"
    );

    session.shutdown().await;
}
