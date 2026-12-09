//! The startup probe for an attach endpoint.
//!
//! A server that was told to attach has to fail at startup: an endpoint that
//! cannot be reached, or a CA file that cannot be parsed, used to surface only
//! on the first tool call that needed the browser, so `initialize` and
//! `tools/list` succeeded against a browser that was never there.

use flashbrowse_core::{probe_attach_endpoint, SessionConfig};

/// Port 9 is the discard service: nothing answers a debugger there.
#[tokio::test]
async fn an_endpoint_that_does_not_answer_is_reported() {
    let config = SessionConfig {
        cdp_url: Some("http://127.0.0.1:9".to_string()),
        ..SessionConfig::default()
    };
    let error = probe_attach_endpoint(&config)
        .await
        .expect_err("an endpoint that does not answer");
    let message = error.to_string();
    assert!(
        message.contains("could not be reached"),
        "the message must say the endpoint could not be reached: {message}"
    );
}

#[tokio::test]
async fn a_ca_file_that_cannot_be_parsed_is_reported() {
    let dir = tempfile::tempdir().expect("a temporary directory");
    let path = dir.path().join("broken.pem");
    std::fs::write(&path, b"this is not a certificate").expect("write the file");
    let config = SessionConfig {
        wss_ca_file: Some(path),
        ..SessionConfig::default()
    };
    let error = probe_attach_endpoint(&config)
        .await
        .expect_err("a CA file that cannot be parsed");
    let message = error.to_string();
    assert!(message.contains("CA file"), "{message}");
    assert!(message.contains("broken.pem"), "{message}");
}

#[tokio::test]
async fn nothing_to_probe_is_not_an_error() {
    probe_attach_endpoint(&SessionConfig::default())
        .await
        .expect("no endpoint and no CA file");
}
