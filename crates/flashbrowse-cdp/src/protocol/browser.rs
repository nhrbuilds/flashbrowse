//! `Browser` domain types.

use serde::{Deserialize, Serialize};

use crate::error::CdpError;
use crate::transport::CdpClient;
use flashbrowse_tls::{ca_certificates, redact_url, TlsOptions};

/// Empty params for `Browser.getVersion`.
#[derive(Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct GetVersionParams {}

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
pub(crate) async fn resolve_websocket_url(endpoint: &str) -> Result<String, CdpError> {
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

/// The descriptor `Browser.setPermission` takes for one permission.
///
/// The command names permissions the way the Permissions API does, while the
/// names a caller grants are the ones `Browser.grantPermissions` takes. The
/// table below is Chromium's own mapping, from
/// `PermissionDescriptorToPermissionType` in
/// `content/browser/devtools/protocol/browser_handler.cc`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PermissionDescriptor {
    /// The Permissions API name of the permission.
    pub name: &'static str,
    /// `midi` with system exclusive access, which is `midiSysex`.
    pub sysex: bool,
    /// `clipboard-write` without sanitization, which is `clipboardReadWrite`.
    pub allow_without_sanitization: bool,
    /// `camera` with pan and tilt, which this build does not grant.
    pub pan_tilt_zoom: bool,
}

/// The descriptor for a permission name, or `None` when the command has none.
///
/// `accessibilityEvents`, `protectedMediaIdentifier` and
/// `top-level-storage-access` have no descriptor, so they cannot be set one
/// at a time.
pub fn permission_descriptor(name: &str) -> Option<PermissionDescriptor> {
    let plain = |name: &'static str| PermissionDescriptor {
        name,
        sysex: false,
        allow_without_sanitization: false,
        pan_tilt_zoom: false,
    };
    Some(match name {
        "geolocation" => plain("geolocation"),
        "notifications" => plain("notifications"),
        "midi" => plain("midi"),
        "midiSysex" => PermissionDescriptor {
            sysex: true,
            ..plain("midi")
        },
        "audioCapture" => plain("microphone"),
        "videoCapture" | "camera" => plain("camera"),
        "durableStorage" => plain("persistent-storage"),
        "backgroundSync" => plain("background-sync"),
        "backgroundFetch" => plain("background-fetch"),
        "periodicBackgroundSync" => plain("periodic-background-sync"),
        "paymentHandler" => plain("payment-handler"),
        "idleDetection" => plain("idle-detection"),
        "nfc" => plain("nfc"),
        "window-management" | "windowManagement" => plain("window-management"),
        "localFonts" => plain("local-fonts"),
        "displayCapture" => plain("display-capture"),
        "storageAccess" => plain("storage-access"),
        "pointerLock" => plain("pointer-lock"),
        "clipboardReadWrite" => plain("clipboard-read"),
        "clipboardSanitizedWrite" => plain("clipboard-write"),
        // Every sensor name maps to the one sensor permission.
        "sensors" => plain("accelerometer"),
        _ => return None,
    })
}

/// Set one permission of an origin.
///
/// `Browser.grantPermissions` replaces the whole set of an origin, so every
/// permission the caller did not name becomes a denial. Setting one
/// permission leaves the others as the browser had them.
pub async fn set_permission(
    client: &CdpClient,
    descriptor: &PermissionDescriptor,
    setting: &str,
    origin: Option<&str>,
    browser_context_id: Option<&str>,
) -> Result<(), CdpError> {
    let mut permission = serde_json::Map::from_iter([(
        "name".into(),
        serde_json::Value::String(descriptor.name.to_string()),
    )]);
    if descriptor.sysex {
        permission.insert("sysex".into(), serde_json::Value::Bool(true));
    }
    if descriptor.allow_without_sanitization {
        permission.insert(
            "allowWithoutSanitization".into(),
            serde_json::Value::Bool(true),
        );
    }
    if descriptor.pan_tilt_zoom {
        permission.insert("panTiltZoom".into(), serde_json::Value::Bool(true));
    }
    let mut params = serde_json::Map::from_iter([
        ("permission".into(), serde_json::Value::Object(permission)),
        (
            "setting".into(),
            serde_json::Value::String(setting.to_string()),
        ),
    ]);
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
            "Browser.setPermission",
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
    use super::{permission_descriptor, resolve_websocket_url_with_tls};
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

    #[test]
    fn a_browser_permission_name_maps_to_its_descriptor() {
        assert_eq!(
            permission_descriptor("durableStorage").map(|d| d.name),
            Some("persistent-storage")
        );
        assert_eq!(
            permission_descriptor("audioCapture").map(|d| d.name),
            Some("microphone")
        );
        assert_eq!(
            permission_descriptor("videoCapture").map(|d| d.name),
            Some("camera")
        );
        assert_eq!(
            permission_descriptor("clipboardReadWrite").map(|d| d.name),
            Some("clipboard-read")
        );
        assert_eq!(
            permission_descriptor("clipboardSanitizedWrite").map(|d| d.name),
            Some("clipboard-write")
        );
        let sysex = permission_descriptor("midiSysex").expect("midi sysex");
        assert_eq!(sysex.name, "midi");
        assert!(
            sysex.sysex,
            "midiSysex must ask for system exclusive access"
        );
    }

    #[test]
    fn a_name_the_command_cannot_set_has_no_descriptor() {
        for name in [
            "accessibilityEvents",
            "protectedMediaIdentifier",
            "top-level-storage-access",
            "not-a-permission",
        ] {
            assert!(
                permission_descriptor(name).is_none(),
                "{name} must have no descriptor"
            );
        }
    }
}
