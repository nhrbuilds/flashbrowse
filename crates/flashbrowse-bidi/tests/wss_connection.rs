//! Verifies the `wss://` handshake of the WebDriver BiDi transport.
//!
//! The tests need no browser: a local server terminates TLS with a
//! certificate the test generates, so the trust configuration can be
//! exercised for real.

use std::path::PathBuf;

use flashbrowse_bidi::transport::BidiClient;
use flashbrowse_tls::test_support::{start_plain_server, start_tls_server};
use flashbrowse_tls::TlsOptions;

/// Write a PEM file that the client trusts.
fn write_ca_file(ca_pem: &str) -> PathBuf {
    let path = std::env::temp_dir().join(format!(
        "flashbrowse-bidi-wss-ca-{}-{}.pem",
        std::process::id(),
        ca_pem.len()
    ));
    std::fs::write(&path, ca_pem).expect("write the CA file");
    path
}

#[tokio::test]
async fn a_trusted_certificate_authority_connects() {
    let server = start_tls_server().await;
    let ca_file = write_ca_file(&server.ca_pem);
    let options = TlsOptions::with_ca_file(&ca_file);

    let result = BidiClient::connect_with_tls(&server.url, &options)
        .await
        .map(|_| ());

    let _ = std::fs::remove_file(&ca_file);
    assert!(
        result.is_ok(),
        "the trusted endpoint must connect: {result:?}"
    );
}

#[tokio::test]
async fn an_untrusted_certificate_fails_without_a_downgrade() {
    let server = start_tls_server().await;

    let result = BidiClient::connect_with_tls(&server.url, &TlsOptions::default())
        .await
        .map(|_| ());

    let error = result.expect_err("an unknown authority must fail");
    let text = error.to_string();
    assert!(
        text.contains("certificate") || text.contains("Certificate"),
        "the error must name the certificate problem: {text}"
    );
    assert!(
        !text.contains("TLS support not compiled in"),
        "the endpoint must not fall back to a plain connector: {text}"
    );
}

#[tokio::test]
async fn the_insecure_mode_connects() {
    let server = start_tls_server().await;
    let options = TlsOptions {
        ca_file: None,
        insecure: true,
    };

    let result = BidiClient::connect_with_tls(&server.url, &options)
        .await
        .map(|_| ());

    assert!(result.is_ok(), "the insecure mode must connect: {result:?}");
}

#[tokio::test]
async fn a_plain_endpoint_still_connects() {
    let server = start_plain_server().await;

    let result = BidiClient::connect_with_tls(&server.url, &TlsOptions::default())
        .await
        .map(|_| ());

    assert!(result.is_ok(), "a plain endpoint must connect: {result:?}");
}

#[tokio::test]
async fn the_error_text_carries_no_credential() {
    let server = start_tls_server().await;
    let url = format!("{}?token=s3cr3tvalue", server.url);

    let result = BidiClient::connect_with_tls(&url, &TlsOptions::default())
        .await
        .map(|_| ());

    let text = result
        .expect_err("an unknown authority must fail")
        .to_string();
    assert!(
        !text.contains("s3cr3tvalue"),
        "the token must be redacted: {text}"
    );
    assert!(
        text.contains("token=***"),
        "the query key must stay readable: {text}"
    );
}
