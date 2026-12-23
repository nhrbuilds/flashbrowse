//! Shared TLS trust configuration for `wss://` endpoints.
//!
//! One place decides how an encrypted endpoint is authenticated, so the CDP
//! transport and the WebDriver BiDi transport cannot drift apart.
//!
//! The trust model is strict by default: the system certificate roots, the
//! bundled web roots and an optional CA file for a private certificate. The
//! insecure mode exists for a self-signed development endpoint and is only
//! reached when it is asked for explicitly.

#![forbid(unsafe_code)]
#![cfg_attr(
    not(test),
    deny(
        clippy::arithmetic_side_effects,
        clippy::expect_used,
        clippy::indexing_slicing,
        clippy::print_stderr,
        clippy::print_stdout,
        clippy::string_slice,
        clippy::panic,
        clippy::todo,
        clippy::unimplemented,
        clippy::unreachable,
        clippy::unwrap_used
    )
)]

#[cfg(feature = "test-support")]
pub mod test_support;

use std::path::{Path, PathBuf};
use std::sync::Arc;

use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::{verify_tls12_signature, verify_tls13_signature, CryptoProvider};
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{ClientConfig, DigitallySignedStruct, RootCertStore, SignatureScheme};

/// Trust configuration for an encrypted WebSocket endpoint.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TlsOptions {
    /// Extra certificate authorities to trust, as a PEM file.
    pub ca_file: Option<PathBuf>,
    /// Accept any certificate and any host name.
    ///
    /// This switches the authentication of the server off, so it belongs to
    /// a self-signed development endpoint and nowhere else.
    pub insecure: bool,
}

impl TlsOptions {
    /// Trust the certificates of `ca_file` in addition to the public roots.
    pub fn with_ca_file(path: impl Into<PathBuf>) -> Self {
        Self {
            ca_file: Some(path.into()),
            insecure: false,
        }
    }
}

/// Errors of the TLS configuration.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum TlsError {
    /// The CA file could not be opened.
    #[error("cannot read the CA file {path}: {detail}")]
    CaFileUnreadable { path: PathBuf, detail: String },
    /// The CA file holds no certificate.
    #[error("the CA file {path} holds no certificate")]
    CaFileEmpty { path: PathBuf },
    /// The CA file holds a certificate that could not be read.
    #[error("the CA file {path} holds an unreadable certificate: {detail}")]
    CaFileInvalid { path: PathBuf, detail: String },
    /// The client configuration could not be built.
    #[error("the TLS configuration could not be built: {detail}")]
    Config { detail: String },
}

/// `true` when the endpoint speaks TLS.
pub fn is_encrypted(url: &str) -> bool {
    url.trim_start().to_ascii_lowercase().starts_with("wss://")
}

/// The host of an endpoint, without its credentials.
pub fn host_of(url: &str) -> Option<String> {
    let without_scheme = url.split_once("://").map_or(url, |(_, rest)| rest);
    let authority = without_scheme.split(['/', '?', '#']).next().unwrap_or("");
    let host = authority
        .rsplit_once('@')
        .map_or(authority, |(_, host)| host);
    if host.is_empty() {
        None
    } else {
        Some(host.to_string())
    }
}

/// Redact the credentials of an endpoint so it can be logged.
///
/// The userinfo of the URL is replaced and the value of a query parameter
/// that carries a credential is replaced. The scheme, the host, the port and
/// the path stay readable, because a reader needs to know which endpoint a
/// message is about.
/// Redact the credentials of an endpoint so it can be logged.
///
/// The userinfo of the URL is replaced and the value of a query parameter
/// that carries a credential is replaced. The scheme, the host, the port and
/// the path stay readable, because a reader needs to know which endpoint a
/// message is about.
///
/// The endpoint is split by hand rather than parsed, because an endpoint that
/// a URL parser rejects is exactly the endpoint a reader must still be able
/// to see without its credential.
pub fn redact_url(url: &str) -> String {
    let (scheme, rest) = match url.split_once("://") {
        Some((scheme, rest)) => (format!("{scheme}://"), rest),
        None => (String::new(), url),
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let tail = rest.strip_prefix(authority).unwrap_or("");
    let (tail, fragment) = match tail.split_once('#') {
        Some((tail, fragment)) => (tail, Some(fragment)),
        None => (tail, None),
    };
    let (path, query) = match tail.split_once('?') {
        Some((path, query)) => (path, Some(query)),
        None => (tail, None),
    };
    let authority = match authority.rsplit_once('@') {
        Some((_userinfo, host)) => format!("***@{host}"),
        None => authority.to_string(),
    };
    let query = query.map(|query| {
        let pairs: Vec<String> = query
            .split('&')
            .map(|pair| match pair.split_once('=') {
                Some((key, _)) if is_secret_key(key) => format!("{key}=***"),
                _ => pair.to_string(),
            })
            .collect();
        pairs.join("&")
    });
    let mut redacted = format!("{scheme}{authority}{path}");
    if let Some(query) = query {
        redacted.push('?');
        redacted.push_str(&query);
    }
    if let Some(fragment) = fragment {
        redacted.push('#');
        redacted.push_str(fragment);
    }
    redacted
}

/// `true` when a query parameter name looks like it carries a credential.
///
/// Signed endpoints name the secret by vendor convention rather than by the
/// word "secret": `X-Amz-Signature`, `X-Amz-Credential`, `X-Goog-Signature`.
/// Matching the whole normalised name against a fixed list missed all of
/// them, so a presigned endpoint was neither redacted nor refused. The
/// fragments cover the conventions; the exact names cover the short ones
/// that would otherwise over-redact ordinary query parameters.
fn is_secret_key(key: &str) -> bool {
    let normalized: String = key
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .collect::<String>()
        .to_ascii_lowercase();
    const FRAGMENTS: [&str; 10] = [
        "token",
        "secret",
        "password",
        "signature",
        "credential",
        "apikey",
        // Vendor spellings of the same thing: an access key, a key id and a
        // secret pair. A name that carries one of these is a credential even
        // when the value itself is short.
        "accesskey",
        "keyid",
        "apisecret",
        "sigv4",
    ];
    FRAGMENTS
        .iter()
        .any(|fragment| normalized.contains(fragment))
        || matches!(
            normalized.as_str(),
            "key"
                | "auth"
                | "authorization"
                | "sig"
                | "sigv4"
                | "sid"
                | "passwd"
                | "session"
                | "sessionid"
                | "jwt"
        )
}

/// `true` when the endpoint carries a credential.
///
/// A credential is userinfo in the URL or a query parameter whose name looks
/// like it holds a secret. Such an endpoint must never be written to a
/// plaintext file.
pub fn has_credentials(url: &str) -> bool {
    let rest = match url.split_once("://") {
        Some((_scheme, rest)) => rest,
        None => url,
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if authority.contains('@') {
        return true;
    }
    let tail = rest.strip_prefix(authority).unwrap_or("");
    let tail = match tail.split_once('#') {
        Some((tail, _fragment)) => tail,
        None => tail,
    };
    match tail.split_once('?') {
        Some((_path, query)) => query.split('&').any(|pair| {
            pair.split_once('=')
                .map(|(key, _)| is_secret_key(key))
                .unwrap_or(false)
        }),
        None => false,
    }
}

/// The credential values of an endpoint, taken from the userinfo and from
/// the query parameters whose name looks like a secret.
///
/// The values are returned so that a message that quotes the endpoint can be
/// scrubbed even when the message echoes the endpoint in a normalized form.
pub(crate) fn secret_values(url: &str) -> Vec<String> {
    let rest = match url.split_once("://") {
        Some((_scheme, rest)) => rest,
        None => url,
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let mut values = Vec::new();
    if let Some((userinfo, _host)) = authority.rsplit_once('@') {
        for part in userinfo.split(':') {
            if !part.is_empty() {
                values.push(part.to_string());
            }
        }
    }
    let tail = rest.strip_prefix(authority).unwrap_or("");
    let tail = match tail.split_once('#') {
        Some((tail, _fragment)) => tail,
        None => tail,
    };
    if let Some((_path, query)) = tail.split_once('?') {
        for pair in query.split('&') {
            if let Some((key, value)) = pair.split_once('=') {
                if is_secret_key(key) && !value.is_empty() {
                    values.push(value.to_string());
                }
            }
        }
    }
    values
}

/// `true` when the URL addresses a browser endpoint rather than a page.
///
/// A page URL is the reader's own input and is kept as it was typed. An
/// endpoint URL is redacted, because its query parameters can carry a
/// credential for the browser.
pub fn is_endpoint(url: &str) -> bool {
    let trimmed = url.trim_start().to_ascii_lowercase();
    trimmed.starts_with("ws://") || trimmed.starts_with("wss://")
}

/// Scrub the credentials of an endpoint out of a message.
///
/// The message may quote the endpoint in a normalized form, so the values
/// themselves are replaced rather than the whole endpoint. A value of one or
/// two characters is left alone: replacing every occurrence of it would
/// destroy the message without protecting the credential.
pub fn redact_detail(detail: &str, url: &str) -> String {
    let mut scrubbed = detail.to_string();
    for value in secret_values(url) {
        if value.chars().count() < 3 {
            continue;
        }
        if scrubbed.contains(&value) {
            scrubbed = scrubbed.replace(&value, "***");
        }
    }
    scrubbed
}

/// Read the certificates of a PEM file.
pub fn ca_certificates(path: &Path) -> Result<Vec<CertificateDer<'static>>, TlsError> {
    let contents = std::fs::read(path).map_err(|error| TlsError::CaFileUnreadable {
        path: path.to_path_buf(),
        detail: error.to_string(),
    })?;
    let mut certificates = Vec::new();
    for item in CertificateDer::pem_slice_iter(&contents) {
        let certificate = item.map_err(|error| TlsError::CaFileInvalid {
            path: path.to_path_buf(),
            detail: error.to_string(),
        })?;
        certificates.push(certificate);
    }
    if certificates.is_empty() {
        return Err(TlsError::CaFileEmpty {
            path: path.to_path_buf(),
        });
    }
    Ok(certificates)
}

/// Build the client configuration for an encrypted endpoint.
///
/// The roots are the system certificate roots, the bundled web roots and the
/// certificates of the CA file. The insecure mode replaces the certificate
/// check entirely, so the server is not authenticated at all.
pub fn client_config(options: &TlsOptions) -> Result<Arc<ClientConfig>, TlsError> {
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    if options.insecure {
        let verifier = Arc::new(NoServerVerification {
            provider: provider.clone(),
        });
        let config = ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .map_err(|error| TlsError::Config {
                detail: error.to_string(),
            })?
            .dangerous()
            .with_custom_certificate_verifier(verifier)
            .with_no_client_auth();
        return Ok(Arc::new(config));
    }

    let mut roots = RootCertStore::empty();
    let native = rustls_native_certs::load_native_certs();
    for error in native.errors {
        tracing::warn!(%error, "a system certificate root could not be read");
    }
    let (added, ignored) = roots.add_parsable_certificates(native.certs);
    if ignored > 0 {
        tracing::warn!(
            added,
            ignored,
            "some system certificate roots could not be used"
        );
    }
    roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    if let Some(path) = options.ca_file.as_deref() {
        for certificate in ca_certificates(path)? {
            if let Err(error) = roots.add(certificate) {
                tracing::warn!(%error, "a certificate of the CA file could not be used");
            }
        }
    }

    let config = ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|error| TlsError::Config {
            detail: error.to_string(),
        })?
        .with_root_certificates(roots)
        .with_no_client_auth();
    Ok(Arc::new(config))
}

/// A verifier that accepts any certificate.
///
/// It disables the authentication of the server completely, so it is only
/// reachable through the explicit insecure mode.
#[derive(Debug)]
struct NoServerVerification {
    provider: Arc<CryptoProvider>,
}

impl ServerCertVerifier for NoServerVerification {
    fn verify_server_cert(
        &self,
        _end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls12_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls13_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider
            .signature_verification_algorithms
            .supported_schemes()
    }
}

#[cfg(test)]
mod tests {
    use super::{
        ca_certificates, client_config, host_of, is_encrypted, redact_url, TlsError, TlsOptions,
    };

    #[test]
    fn an_encrypted_endpoint_is_recognized() {
        assert!(is_encrypted("wss://example.com/session"));
        assert!(is_encrypted("  WSS://example.com/session"));
        assert!(!is_encrypted("ws://example.com/session"));
        assert!(!is_encrypted("https://example.com"));
    }

    #[test]
    fn a_plain_endpoint_is_unchanged_by_the_redaction() {
        let url = "https://example.com/page?page=2";
        assert_eq!(redact_url(url), url);
    }

    #[test]
    fn the_userinfo_of_an_endpoint_is_redacted() {
        let redacted = redact_url("wss://user:secret@example.com/session");
        assert!(!redacted.contains("secret"), "{redacted}");
        assert!(!redacted.contains("user"), "{redacted}");
        assert!(redacted.contains("example.com"), "{redacted}");
    }

    #[test]
    fn a_credential_in_the_query_is_redacted() {
        let redacted = redact_url("wss://example.com/session?token=abcdef123&page=2");
        assert!(!redacted.contains("abcdef123"), "{redacted}");
        assert!(redacted.contains("page=2"), "{redacted}");
    }

    #[test]
    fn a_credential_in_an_endpoint_is_recognized() {
        assert!(super::has_credentials(
            "wss://user:secret@example.com/session"
        ));
        assert!(super::has_credentials(
            "wss://example.com/session?token=abc"
        ));
        assert!(!super::has_credentials("wss://example.com/session"));
        assert!(!super::has_credentials("ws://127.0.0.1:9222"));
    }

    #[test]
    fn the_host_of_an_endpoint_has_no_credentials() {
        assert_eq!(
            host_of("wss://user:secret@example.com:8443/session"),
            Some("example.com:8443".to_string())
        );
        assert_eq!(
            host_of("ws://127.0.0.1:9222"),
            Some("127.0.0.1:9222".to_string())
        );
        assert_eq!(host_of(""), None);
    }

    #[test]
    fn the_default_configuration_is_built() {
        let _config = client_config(&TlsOptions::default()).expect("a default configuration");
    }

    #[test]
    fn the_insecure_configuration_is_built() {
        let options = TlsOptions {
            ca_file: None,
            insecure: true,
        };
        let _config = client_config(&options).expect("an insecure configuration");
    }

    #[test]
    fn a_credential_under_any_of_its_names_is_recognized() {
        for key in [
            "token",
            "access_token",
            "api_key",
            "key",
            "secret",
            "password",
            "auth",
            "authorization",
            "signature",
            "sig",
            "session",
            "session_id",
            "sid",
            "jwt",
            "credential",
            "credentials",
            "X-Amz-Signature",
            "X-Amz-Credential",
            "X-Goog-Signature",
            "sigv4",
            "sigv4_id",
            "csrf_token",
            "access_key",
            "access_key_id",
            "key_id",
            "api_secret",
        ] {
            let url = format!("wss://example.com/session?{key}=value");
            assert!(
                super::has_credentials(&url),
                "the {key} parameter must count as a credential"
            );
            let redacted = super::redact_url(&url);
            assert!(
                !redacted.contains("value"),
                "the {key} value must be redacted: {redacted}"
            );
        }
    }

    #[test]
    fn a_page_parameter_is_not_a_credential() {
        let url = "https://example.com/page?page=2&lang=en";
        assert!(!super::has_credentials(url));
        assert_eq!(super::redact_url(url), url);
    }

    #[test]
    fn a_presigned_endpoint_is_refused_and_redacted() {
        // AWS names the secret by convention, so the value of a presigned
        // endpoint used to be neither recognised nor redacted.
        let url = "wss://example.com/session?X-Amz-Signature=abcdef123456&X-Amz-Credential=AKIAEXAMPLE&X-Amz-Expires=900";
        assert!(
            super::has_credentials(url),
            "a presigned endpoint carries a credential"
        );
        let redacted = super::redact_url(url);
        assert!(!redacted.contains("abcdef123456"), "{redacted}");
        assert!(!redacted.contains("AKIAEXAMPLE"), "{redacted}");
        assert!(
            redacted.contains("X-Amz-Expires=900"),
            "the parameters that are not the credential stay readable: {redacted}"
        );
    }

    #[test]
    fn a_detail_that_quotes_the_endpoint_is_scrubbed() {
        let url = "wss://example.com/session?token=abcdef123";
        let detail = "failed to connect WebSocket to wss://example.com/session?token=abcdef123";
        let scrubbed = super::redact_detail(detail, url);
        assert!(!scrubbed.contains("abcdef123"), "{scrubbed}");
        assert!(scrubbed.contains("token=***"), "{scrubbed}");
    }

    #[test]
    fn a_detail_that_quotes_a_normalized_endpoint_is_scrubbed() {
        let url = "wss://example.com/session?token=abcdef123";
        let detail = "failed to connect WebSocket to wss://example.com/session/?token=abcdef123";
        let scrubbed = super::redact_detail(detail, url);
        assert!(!scrubbed.contains("abcdef123"), "{scrubbed}");
    }

    #[test]
    fn a_password_in_the_userinfo_is_scrubbed() {
        let url = "wss://user:hunter2@example.com/session";
        let detail = "failed to connect to wss://user:hunter2@example.com/session";
        let scrubbed = super::redact_detail(detail, url);
        assert!(!scrubbed.contains("hunter2"), "{scrubbed}");
    }

    #[test]
    fn a_missing_ca_file_is_an_error() {
        let missing = std::env::temp_dir().join("flashbrowse-tls-missing-ca.pem");
        let error = ca_certificates(&missing).expect_err("a missing CA file is an error");
        assert!(matches!(error, TlsError::CaFileUnreadable { .. }));
    }

    #[test]
    fn an_empty_ca_file_is_an_error() {
        let path = std::env::temp_dir().join(format!(
            "flashbrowse-tls-empty-ca-{}.pem",
            std::process::id()
        ));
        std::fs::write(&path, b"").expect("write the empty CA file");
        let error = ca_certificates(&path).expect_err("an empty CA file is an error");
        let _ = std::fs::remove_file(&path);
        assert!(matches!(error, TlsError::CaFileEmpty { .. }));
    }
}
