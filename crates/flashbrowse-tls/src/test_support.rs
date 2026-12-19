//! Test-only helpers: a local WebSocket server that terminates TLS.
//!
//! Enabled by the `test-support` feature, which only the workspace's test
//! targets turn on, so none of this reaches a released binary.
//!
//! The server exists so the `wss://` handshake can be tested for real
//! without a browser and without a certificate authority: the certificate is
//! generated in the test, and the authority is handed to the client as its
//! trust configuration.

// The crate denies `expect_used` and `unwrap_used` outside `cfg(test)`, and
// a dependent's test build compiles this crate as an ordinary dependency, so
// those denies are active here. The helpers exist to be called by a test, so
// the denies are lifted locally rather than at the crate root.
#![allow(clippy::expect_used, clippy::unwrap_used)]

use std::sync::Arc;

use futures_util::{SinkExt, StreamExt};
use rcgen::{BasicConstraints, CertificateParams, DnType, IsCa, KeyPair, KeyUsagePurpose};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use rustls::ServerConfig;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::TcpListener;
use tokio::task::JoinHandle;
use tokio_tungstenite::accept_async;
use tokio_tungstenite::tungstenite::Message;

/// A running test server.
pub struct TestServer {
    /// The endpoint the client connects to.
    pub url: String,
    /// The PEM of the certificate authority that signed the server certificate.
    pub ca_pem: String,
    /// The task that serves the endpoint.
    handle: JoinHandle<()>,
}

impl Drop for TestServer {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

/// A certificate authority and the server certificate it signed.
pub(crate) struct TestCertificates {
    /// The certificate chain of the server, leaf first.
    pub chain: Vec<CertificateDer<'static>>,
    /// The private key of the server certificate.
    pub key: PrivateKeyDer<'static>,
    /// The PEM of the certificate authority.
    pub ca_pem: String,
}

/// Generate a certificate authority and a `localhost` server certificate.
///
/// The authority is handed to the client as its trust configuration, which is
/// the case a deployment with a private certificate runs.
pub(crate) fn test_certificates() -> TestCertificates {
    let mut ca_params = CertificateParams::new(Vec::<String>::new())
        .expect("an empty subject alternative name list is valid");
    ca_params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    ca_params.key_usages = vec![
        KeyUsagePurpose::KeyCertSign,
        KeyUsagePurpose::CrlSign,
        KeyUsagePurpose::DigitalSignature,
    ];
    ca_params
        .distinguished_name
        .push(DnType::CommonName, "flashbrowse test authority");
    let ca_key = KeyPair::generate().expect("a key pair");
    let ca_cert = ca_params
        .self_signed(&ca_key)
        .expect("a self signed authority");

    let mut leaf_params = CertificateParams::new(vec!["localhost".to_string()])
        .expect("a hostname is a valid subject alternative name");
    leaf_params
        .distinguished_name
        .push(DnType::CommonName, "localhost");
    leaf_params.key_usages = vec![KeyUsagePurpose::DigitalSignature];
    let leaf_key = KeyPair::generate().expect("a key pair");
    let leaf_cert = leaf_params
        .signed_by(&leaf_key, &ca_cert, &ca_key)
        .expect("a certificate signed by the authority");

    let chain = vec![leaf_cert.der().clone(), ca_cert.der().clone()];
    let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(leaf_key.serialize_der()));
    let ca_pem = ca_cert.pem();
    TestCertificates { chain, key, ca_pem }
}

/// Start a server that terminates TLS and speaks the WebSocket protocol.
///
/// The endpoint is `wss://localhost:<port>/`, so a test can connect with a
/// certificate authority of its own.
pub async fn start_tls_server() -> TestServer {
    let certificates = test_certificates();
    let config = ServerConfig::builder()
        .with_no_client_auth()
        .with_single_cert(certificates.chain.clone(), certificates.key.clone_key())
        .expect("a server configuration");
    let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(config));
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("a loopback listener");
    let addr = listener.local_addr().expect("the listener address");
    let port = addr.port();
    let handle = tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let acceptor = acceptor.clone();
            tokio::spawn(async move {
                if let Ok(tls) = acceptor.accept(stream).await {
                    let _ = serve_websocket(tls).await;
                }
            });
        }
    });
    TestServer {
        url: format!("wss://localhost:{port}/"),
        ca_pem: certificates.ca_pem,
        handle,
    }
}

/// Start a server that speaks the WebSocket protocol without TLS.
///
/// The endpoint is `ws://localhost:<port>/`.
pub async fn start_plain_server() -> TestServer {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("a loopback listener");
    let addr = listener.local_addr().expect("the listener address");
    let port = addr.port();
    let handle = tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            tokio::spawn(async move {
                let _ = serve_websocket(stream).await;
            });
        }
    });
    TestServer {
        url: format!("ws://localhost:{port}/"),
        ca_pem: String::new(),
        handle,
    }
}

/// Serve one WebSocket connection.
///
/// Every text frame is answered with a JSON object that carries the same
/// identifier, which is enough for a client to see that the channel works.
async fn serve_websocket<S>(stream: S) -> Result<(), Box<tokio_tungstenite::tungstenite::Error>>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let mut websocket = accept_async(stream).await?;
    while let Some(Ok(message)) = websocket.next().await {
        let text = match message {
            Message::Text(text) => text,
            Message::Close(_) => break,
            _ => continue,
        };
        let identifier = serde_json::from_str::<serde_json::Value>(&text)
            .ok()
            .and_then(|value| value.get("id").cloned())
            .unwrap_or(serde_json::Value::Null);
        let reply = serde_json::json!({
            "id": identifier,
            "type": "success",
            "result": {},
        });
        websocket.send(Message::text(reply.to_string())).await?;
    }
    let _ = websocket.close(None).await;
    Ok(())
}
