//! `Browser` domain types.

use serde::{Deserialize, Serialize};

use crate::error::CdpError;
use crate::transport::CdpClient;
use flashbrowse_tls::{ca_certificates, redact_url, TlsOptions};

/// Empty params for `Browser.getVersion`.
#[derive(Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GetVersionParams {}

/// Response of `Browser.getVersion`.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GetVersionResponse {
    pub protocol_version: String,
    pub product: String,
    #[serde(default)]
    pub revision: Option<String>,
    #[serde(default)]
    pub user_agent: Option<String>,
    #[serde(default)]
    pub js_version: Option<String>,
}

/// `Browser.getVersion` - verifies handshake against a fresh Chromium.
pub async fn get_version(client: &CdpClient) -> Result<GetVersionResponse, CdpError> {
    client
        .send_typed(None, "Browser.getVersion", &GetVersionParams::default())
        .await
}

/// Resolve a Chrome debugging endpoint (`http(s)://host[:port]`) or accept a
/// direct `ws(s)://` browser WebSocket URL.
pub async fn resolve_websocket_url(endpoint: &str) -> Result<String, CdpError> {
    crate::runtime::run(resolve_websocket_url_inner(
        endpoint,
        &TlsOptions::default(),
    ))
    .await?
}

/// Resolve an endpoint with an explicit trust configuration.
///
/// The discovery request shares the trust of the WebSocket handshake, so an
/// endpoint with a private certificate is accepted in both steps or in
/// neither.
pub async fn resolve_websocket_url_with_tls(
    endpoint: &str,
    tls: &TlsOptions,
) -> Result<String, CdpError> {
    crate::runtime::run(resolve_websocket_url_inner(endpoint, tls)).await?
}

async fn resolve_websocket_url_inner(endpoint: &str, tls: &TlsOptions) -> Result<String, CdpError> {
    if endpoint.starts_with("ws://") || endpoint.starts_with("wss://") {
        return Ok(endpoint.to_string());
    }
    let trimmed = endpoint.trim_end_matches('/');
    if !trimmed.starts_with("http://") && !trimmed.starts_with("https://") {
        return Err(CdpError::InvalidCdpEndpoint {
            endpoint: redact_url(endpoint),
            detail: "expected http(s) debugging address or ws(s) browser URL".into(),
        });
    }
    let url = format!("{trimmed}/json/version");
    let client = discovery_client(tls).map_err(|error| CdpError::InvalidCdpEndpoint {
        endpoint: redact_url(endpoint),
        detail: error.to_string(),
    })?;
    crate::transport::require_runtime()?;
    let response = client
        .get(&url)
        .send()
        .await
        .map_err(|error| CdpError::InvalidCdpEndpoint {
            endpoint: redact_url(endpoint),
            detail: error.to_string(),
        })?;
    if !response.status().is_success() {
        return Err(CdpError::InvalidCdpEndpoint {
            endpoint: redact_url(endpoint),
            detail: format!("debug endpoint returned HTTP {}", response.status()),
        });
    }
    let value: serde_json::Value =
        response
            .json()
            .await
            .map_err(|error| CdpError::InvalidCdpEndpoint {
                endpoint: redact_url(endpoint),
                detail: format!("invalid /json/version response: {error}"),
            })?;
    value
        .get("webSocketDebuggerUrl")
        .and_then(serde_json::Value::as_str)
        .filter(|url| url.starts_with("ws://") || url.starts_with("wss://"))
        .map(str::to_string)
        .ok_or_else(|| CdpError::InvalidCdpEndpoint {
            endpoint: redact_url(endpoint),
            detail: "response has no browser WebSocket URL".into(),
        })
}

/// Read a CA file and report how many certificates it holds.
///
/// A file that exists is not a file that works: this is what the doctor asks,
/// so a CA file that cannot be parsed is reported before a connection is
/// attempted. The error is a string so a caller that does not depend on the
/// TLS crate can still read it.
pub fn ca_file_certificates(path: &std::path::Path) -> Result<usize, String> {
    ca_certificates(path)
        .map(|certificates| certificates.len())
        .map_err(|error| error.to_string())
}

/// Build the HTTP client for the debugging endpoint discovery.
///
/// It shares the trust configuration with the WebSocket handshake, so a
/// private certificate is accepted in both steps or in neither.
fn discovery_client(tls: &TlsOptions) -> Result<reqwest::Client, flashbrowse_tls::TlsError> {
    let mut builder = reqwest::Client::builder();
    if let Some(path) = tls.ca_file.as_deref() {
        for certificate in ca_certificates(path)? {
            let certificate =
                reqwest::Certificate::from_der(certificate.as_ref()).map_err(|error| {
                    flashbrowse_tls::TlsError::Config {
                        detail: error.to_string(),
                    }
                })?;
            builder = builder.add_root_certificate(certificate);
        }
    }
    if tls.insecure {
        builder = builder.danger_accept_invalid_certs(true);
    }
    builder
        .build()
        .map_err(|error| flashbrowse_tls::TlsError::Config {
            detail: error.to_string(),
        })
}

/// Configure browser-context downloads and enable Browser download events.
pub async fn set_download_behavior(
    client: &CdpClient,
    download_path: &str,
) -> Result<(), CdpError> {
    let _: serde_json::Value = client
        .send(
            None,
            "Browser.setDownloadBehavior",
            serde_json::json!({
                "behavior": "allow",
                "downloadPath": download_path,
                "eventsEnabled": true,
            }),
        )
        .await?;
    Ok(())
}

/// Grant browser permissions (e.g. `geolocation`, `notifications`, `clipboardReadWrite`).
pub async fn grant_permissions(
    client: &CdpClient,
    origin: Option<&str>,
    permissions: &[String],
    browser_context_id: Option<&str>,
) -> Result<(), CdpError> {
    let mut params =
        serde_json::Map::from_iter([("permissions".into(), serde_json::to_value(permissions)?)]);
    if let Some(o) = origin {
        params.insert("origin".into(), serde_json::Value::String(o.to_string()));
    }
    if let Some(cid) = browser_context_id {
        params.insert(
            "browserContextId".into(),
            serde_json::Value::String(cid.to_string()),
        );
    }
    let _: serde_json::Value = client
        .send(
            None,
            "Browser.grantPermissions",
            serde_json::Value::Object(params),
        )
        .await?;
    Ok(())
}

/// Reset granted permissions for the default or isolated browser context.
pub async fn reset_permissions(
    client: &CdpClient,
    browser_context_id: Option<&str>,
) -> Result<(), CdpError> {
    let mut params = serde_json::Map::new();
    if let Some(cid) = browser_context_id {
        params.insert(
            "browserContextId".into(),
            serde_json::Value::String(cid.to_string()),
        );
    }
    let _: serde_json::Value = client
        .send(
            None,
            "Browser.resetPermissions",
            serde_json::Value::Object(params),
        )
        .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::resolve_websocket_url_with_tls;
    use flashbrowse_tls::TlsOptions;

    #[tokio::test]
    async fn a_direct_websocket_endpoint_is_taken_as_it_is() {
        let url = resolve_websocket_url_with_tls(
            "wss://example.com/devtools/browser/abc",
            &TlsOptions::default(),
        )
        .await
        .expect("a direct endpoint is accepted");
        assert_eq!(url, "wss://example.com/devtools/browser/abc");
    }

    #[tokio::test]
    async fn an_invalid_endpoint_is_reported_without_its_credential() {
        let error = resolve_websocket_url_with_tls(
            "ftp://user:secret@example.com:9222",
            &TlsOptions::default(),
        )
        .await
        .expect_err("an endpoint with an unknown scheme is invalid");
        let text = error.to_string();
        assert!(!text.contains("secret"), "{text}");
        assert!(text.contains("example.com"), "{text}");
    }

    #[test]
    fn a_ca_file_that_cannot_be_parsed_is_reported() {
        let path =
            std::env::temp_dir().join(format!("flashbrowse-ca-check-{}.pem", std::process::id()));
        std::fs::write(&path, b"this is not a certificate").expect("write the file");
        let error = super::ca_file_certificates(&path).expect_err("a file that is not a CA file");
        assert!(!error.is_empty(), "the reason must be readable: {error}");
        let _ = std::fs::remove_file(&path);

        let missing = std::env::temp_dir().join("flashbrowse-ca-check-missing.pem");
        assert!(
            super::ca_file_certificates(&missing).is_err(),
            "a missing CA file is an error too"
        );
    }

    #[tokio::test]
    async fn an_unreadable_ca_file_is_reported() {
        let missing = std::env::temp_dir().join("flashbrowse-discovery-missing-ca.pem");
        let options = TlsOptions::with_ca_file(&missing);
        let error = resolve_websocket_url_with_tls("https://example.com:9222", &options)
            .await
            .expect_err("a missing CA file is an error");
        assert!(error.to_string().contains("CA file"), "{error}");
    }
}
