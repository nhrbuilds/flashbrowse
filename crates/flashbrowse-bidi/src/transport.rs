//! WebSocket transport & request/event multiplexer for WebDriver BiDi.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use dashmap::DashMap;
use futures_util::{SinkExt, StreamExt};
use serde::de::DeserializeOwned;
use serde::Serialize;
use serde_json::Value;
use tokio::sync::{mpsc, oneshot};
use tokio_tungstenite::tungstenite::Message;

use crate::error::BidiError;
use crate::events::BidiEventEmitter;
use flashbrowse_tls::{client_config, is_encrypted, redact_detail, redact_url, TlsOptions};

/// Per-RPC timeout matching CDP transport.
pub const CALL_TIMEOUT: Duration = Duration::from_secs(15);
/// Budget for the commands that start a session.
///
/// The browser is still starting when these run, and the first accessibility
/// tree of a fresh session can take much longer than a normal command. On a
/// loaded machine the fifteen second budget of a normal call is not enough,
/// and the session failed to start although the browser was fine.
pub const STARTUP_TIMEOUT: Duration = Duration::from_secs(60);
/// Max accepted WebSocket text frame (32 MiB - screenshots / dumps).
const MAX_FRAME_BYTES: usize = 32 * 1024 * 1024;
/// WebSocket connect budget.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// How long the I/O tasks are given to finish the closing handshake before
/// they are aborted.
///
/// A peer that allows one client per session frees that slot only when the
/// closing handshake starts or completes, so a socket dropped without a close
/// frame can leave the session unreachable for the next client. The grace is
/// what lets the close frame leave and the peer's answer arrive.
const CLOSE_GRACE: Duration = Duration::from_millis(250);
/// The JSON nesting depth both transports accept.
///
/// The CDP transport reads its frames with the same number, so a message one
/// engine accepts is not refused by the other.
const MAX_JSON_DEPTH: usize = 120;

type PendingMap = DashMap<u64, (String, oneshot::Sender<Result<Value, BidiError>>)>;

pub(crate) fn require_runtime() -> Result<(), BidiError> {
    tokio::runtime::Handle::try_current()
        .map(|_| ())
        .map_err(|_| {
            std::io::Error::other("WebDriver BiDi requires a Tokio runtime with I/O and time")
                .into()
        })
}

/// Validate JSON nesting depth to prevent stack overflow on drop or traversal.
pub fn validate_json_depth(value: &Value) -> Result<(), BidiError> {
    let mut pending = vec![(value, 0usize)];
    while let Some((value, depth)) = pending.pop() {
        if depth >= MAX_JSON_DEPTH {
            return Err(BidiError::DepthLimitExceeded);
        }
        let child_depth = depth.saturating_add(1);
        match value {
            Value::Array(items) => pending.extend(items.iter().map(|item| (item, child_depth))),
            Value::Object(items) => pending.extend(items.values().map(|item| (item, child_depth))),
            _ => {}
        }
    }
    Ok(())
}

pub(crate) fn drop_json_iteratively(root: Value) {
    let mut pending = vec![root];
    while let Some(value) = pending.pop() {
        match value {
            Value::Array(items) => pending.extend(items),
            Value::Object(items) => pending.extend(items.into_values()),
            _ => {}
        }
    }
}

#[derive(Default)]
struct BoundedJsonWriter {
    bytes: Vec<u8>,
    depth: usize,
    in_string: bool,
    escaped: bool,
}

impl std::io::Write for BoundedJsonWriter {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        for byte in bytes {
            if self.in_string {
                if self.escaped {
                    self.escaped = false;
                } else if *byte == b'\\' {
                    self.escaped = true;
                } else if *byte == b'"' {
                    self.in_string = false;
                }
            } else {
                match byte {
                    b'"' => self.in_string = true,
                    b'{' | b'[' => {
                        self.depth = self.depth.saturating_add(1);
                        if self.depth >= MAX_JSON_DEPTH {
                            return Err(std::io::Error::new(
                                std::io::ErrorKind::InvalidData,
                                "JSON nesting exceeds WebDriver BiDi depth limit",
                            ));
                        }
                    }
                    b'}' | b']' => self.depth = self.depth.saturating_sub(1),
                    _ => {}
                }
            }
        }
        self.bytes.extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn next_request_id(counter: &AtomicU64, method: &str) -> Result<u64, BidiError> {
    let mut current = counter.load(Ordering::Relaxed);
    loop {
        let Some(next) = current.checked_add(1) else {
            return Err(BidiError::ProtocolError {
                method: method.to_string(),
                error: "request_id_exhausted".to_string(),
                message: "WebDriver BiDi request id space exhausted".to_string(),
            });
        };
        match counter.compare_exchange_weak(current, next, Ordering::Relaxed, Ordering::Relaxed) {
            Ok(_) => return Ok(current),
            Err(actual) => current = actual,
        }
    }
}

fn fail_pending_oversize(pending: &PendingMap) {
    let keys: Vec<u64> = pending.iter().map(|e| *e.key()).collect();
    for key in keys {
        if let Some((_, (method, sender))) = pending.remove(&key) {
            let _ = sender.send(Err(BidiError::ProtocolError {
                method,
                error: "oversize_frame".to_string(),
                message: format!("WebDriver BiDi response exceeded {MAX_FRAME_BYTES} byte limit"),
            }));
        }
    }
}

fn fail_pending_disconnected(pending: &PendingMap) {
    let keys: Vec<u64> = pending.iter().map(|e| *e.key()).collect();
    for key in keys {
        if let Some((_, (method, sender))) = pending.remove(&key) {
            let _ = sender.send(Err(BidiError::Disconnected { method }));
        }
    }
}

struct TransportTask {
    connected: Arc<AtomicBool>,
    pending: Arc<PendingMap>,
    stop: tokio::sync::watch::Sender<bool>,
}

impl Drop for TransportTask {
    fn drop(&mut self) {
        self.connected.store(false, Ordering::SeqCst);
        let _ = self.stop.send_replace(true);
        fail_pending_disconnected(&self.pending);
    }
}

/// Asynchronous WebDriver BiDi client over a single WebSocket (`/session`).
pub struct BidiClient {
    next_id: AtomicU64,
    pending: Arc<PendingMap>,
    sender: Mutex<Option<mpsc::Sender<String>>>,
    events: Arc<BidiEventEmitter>,
    tasks: Mutex<Vec<tokio::task::JoinHandle<()>>>,
    connected: Arc<AtomicBool>,
    /// Asks the I/O tasks to stop. The writer answers with a WebSocket close
    /// frame, so a peer that allows one client per session frees the slot.
    stop: tokio::sync::watch::Sender<bool>,
}

impl BidiClient {
    /// Connect to a WebDriver BiDi WebSocket endpoint (`ws://127.0.0.1:<port>/session`).
    ///
    /// An encrypted endpoint (`wss://`) is authenticated against the system
    /// certificate roots, the bundled web roots and an optional CA file.
    pub async fn connect(ws_url: &str) -> Result<Self, BidiError> {
        crate::runtime::run(Self::connect_inner(ws_url, &TlsOptions::default())).await?
    }

    /// Connect with an explicit trust configuration.
    ///
    /// The endpoint keeps its own scheme: a `wss://` URL is never rewritten
    /// to `ws://`, so a failed handshake stays a failure.
    pub async fn connect_with_tls(ws_url: &str, tls: &TlsOptions) -> Result<Self, BidiError> {
        crate::runtime::run(Self::connect_inner(ws_url, tls)).await?
    }

    async fn connect_inner(ws_url: &str, tls: &TlsOptions) -> Result<Self, BidiError> {
        require_runtime()?;
        const ATTEMPTS: u32 = 8;
        // The endpoint can carry credentials, so it is redacted before it
        // reaches an error message.
        let redacted = redact_url(ws_url);
        let mut last_err = BidiError::WsConnectFailed {
            url: redacted.clone(),
            detail: "connect failed".to_string(),
        };
        let mut socket = None;
        // An encrypted endpoint always speaks TLS. The plain connector is
        // never used for it, so the handshake cannot fall back to an
        // unencrypted connection.
        let tls_config = if is_encrypted(ws_url) {
            Some(
                client_config(tls).map_err(|error| BidiError::WsConnectFailed {
                    url: redacted.clone(),
                    detail: error.to_string(),
                })?,
            )
        } else {
            None
        };
        for attempt in 0..ATTEMPTS {
            let websocket_config = tokio_tungstenite::tungstenite::protocol::WebSocketConfig {
                max_message_size: Some(MAX_FRAME_BYTES),
                max_frame_size: Some(MAX_FRAME_BYTES),
                ..Default::default()
            };
            let connector = match tls_config.as_ref() {
                Some(config) => Some(tokio_tungstenite::Connector::Rustls(config.clone())),
                None => Some(tokio_tungstenite::Connector::Plain),
            };
            match tokio::time::timeout(
                CONNECT_TIMEOUT,
                tokio_tungstenite::connect_async_tls_with_config(
                    ws_url,
                    Some(websocket_config),
                    false,
                    connector,
                ),
            )
            .await
            {
                Ok(Ok(pair)) => {
                    socket = Some(pair.0);
                    break;
                }
                Ok(Err(e)) => {
                    last_err = BidiError::WsConnectFailed {
                        url: redacted.clone(),
                        detail: redact_detail(&e.to_string(), ws_url),
                    };
                }
                Err(_) => {
                    last_err = BidiError::WsConnectFailed {
                        url: redacted.clone(),
                        detail: "connect timed out".to_string(),
                    };
                }
            }
            let completed = attempt.saturating_add(1);
            if completed < ATTEMPTS {
                tokio::time::sleep(Duration::from_millis(
                    150u64.saturating_mul(completed.into()),
                ))
                .await;
            }
        }
        let socket = socket.ok_or(last_err)?;

        let pending: Arc<PendingMap> = Arc::new(DashMap::new());
        let events = Arc::new(BidiEventEmitter::new());
        let (out_tx, mut out_rx) = mpsc::channel::<String>(256);

        let (mut write, mut read) = socket.split();
        let mut tasks = Vec::new();
        let connected = Arc::new(AtomicBool::new(true));
        let (stop_tx, stop_rx) = tokio::sync::watch::channel(false);
        let client_stop = stop_tx.clone();

        let writer = TransportTask {
            connected: connected.clone(),
            pending: pending.clone(),
            stop: stop_tx.clone(),
        };
        let mut writer_stop = stop_rx.clone();
        let _ = *writer_stop.borrow_and_update();
        tasks.push(tokio::spawn(async move {
            let _writer = writer;
            loop {
                let text = tokio::select! {
                    biased;
                    _ = writer_stop.changed() => {
                        // The close frame is what tells a peer the client is
                        // gone; without it a session that allows one client
                        // stays taken.
                        let _ = write.send(Message::Close(None)).await;
                        break;
                    }
                    text = out_rx.recv() => text,
                };
                let Some(text) = text else {
                    let _ = write.send(Message::Close(None)).await;
                    break;
                };
                let result = tokio::select! {
                    biased;
                    _ = writer_stop.changed() => break,
                    result = write.send(Message::Text(text)) => result,
                };
                if result.is_err() {
                    tracing::warn!("WebDriver BiDi WebSocket writer disconnected");
                    break;
                }
            }
        }));

        let reader = TransportTask {
            connected: connected.clone(),
            pending: pending.clone(),
            stop: stop_tx,
        };
        let events_rx = events.clone();
        let mut reader_stop = stop_rx;
        let _ = *reader_stop.borrow_and_update();
        tasks.push(tokio::spawn(async move {
            loop {
                let frame = tokio::select! {
                    biased;
                    _ = reader_stop.changed() => break,
                    frame = read.next() => frame,
                };
                let Some(frame) = frame else {
                    break;
                };
                let text = match frame {
                    Ok(Message::Text(t)) => t,
                    Ok(Message::Close(_)) => break,
                    Ok(_) => continue,
                    Err(tokio_tungstenite::tungstenite::Error::Capacity(_)) => {
                        reader.connected.store(false, Ordering::SeqCst);
                        fail_pending_oversize(&reader.pending);
                        break;
                    }
                    Err(_) => break,
                };
                if text.len() > MAX_FRAME_BYTES {
                    tracing::warn!(
                        bytes = text.len(),
                        "oversize BiDi frame - failing pending calls"
                    );
                    reader.connected.store(false, Ordering::SeqCst);
                    fail_pending_oversize(&reader.pending);
                    break;
                }
                let value: Value = match serde_json::from_str(&text) {
                    Ok(v) => v,
                    Err(_) => continue,
                };
                dispatch_frame(&value, &reader.pending, &events_rx);
            }
        }));

        Ok(Self {
            next_id: AtomicU64::new(1),
            pending,
            sender: Mutex::new(Some(out_tx)),
            events,
            tasks: Mutex::new(tasks),
            connected,
            stop: client_stop,
        })
    }

    pub fn events(&self) -> Arc<BidiEventEmitter> {
        self.events.clone()
    }

    pub fn is_connected(&self) -> bool {
        self.connected.load(Ordering::SeqCst)
    }

    /// Fail all pending calls, drop sender, and stop the I/O tasks.
    ///
    /// The writer sends a WebSocket close frame before it leaves, and the
    /// tasks are aborted only after [`CLOSE_GRACE`], so a peer that allows one
    /// client per session sees the closing handshake and frees the slot.
    pub fn shutdown(&self) {
        self.connected.store(false, Ordering::SeqCst);
        let handles = self.take_io_state();
        let _ = self.stop.send_replace(true);
        if handles.is_empty() {
            tracing::debug!("BidiClient shutdown: pending calls drained");
            return;
        }
        let abort_later = async move {
            tokio::time::sleep(CLOSE_GRACE).await;
            for handle in handles {
                handle.abort();
            }
        };
        if let Err(error) = crate::runtime::spawn(abort_later) {
            tracing::debug!(%error, "BidiClient shutdown could not schedule the close grace");
        }
        tracing::debug!("BidiClient shutdown: pending calls drained, closing handshake requested");
    }

    /// Close the connection with a WebSocket closing handshake.
    ///
    /// Waits for the I/O tasks to finish on their own, up to [`CLOSE_GRACE`],
    /// and aborts whatever is left. A caller that wants the peer to see a
    /// clean close (an attach probe, an adopted session it does not own) uses
    /// this instead of [`BidiClient::shutdown`].
    pub async fn close(&self) {
        self.connected.store(false, Ordering::SeqCst);
        let handles = self.take_io_state();
        let _ = self.stop.send_replace(true);
        let now = tokio::time::Instant::now();
        let deadline = now.checked_add(CLOSE_GRACE).unwrap_or(now);
        for mut handle in handles {
            if tokio::time::timeout_at(deadline, &mut handle)
                .await
                .is_err()
            {
                handle.abort();
            }
        }
    }

    /// Drop the sender, fail every pending call and take the I/O task handles.
    ///
    /// The locks are released inside this call, so no guard is alive across
    /// the awaits of [`BidiClient::close`].
    fn take_io_state(&self) -> Vec<tokio::task::JoinHandle<()>> {
        {
            let mut slot = match self.sender.lock() {
                Ok(slot) => slot,
                Err(poisoned) => poisoned.into_inner(),
            };
            let _ = slot.take();
        }
        fail_pending_disconnected(&self.pending);
        let mut tasks = match self.tasks.lock() {
            Ok(tasks) => tasks,
            Err(poisoned) => poisoned.into_inner(),
        };
        tasks.drain(..).collect()
    }

    fn shutdown_during_unwind(&mut self) {
        self.connected.store(false, Ordering::SeqCst);
        match self.sender.get_mut() {
            Ok(sender) => {
                drop(sender.take());
            }
            Err(poisoned) => {
                drop(poisoned.into_inner().take());
            }
        }
        match self.tasks.get_mut() {
            Ok(tasks) => {
                for task in tasks.drain(..) {
                    task.abort();
                }
            }
            Err(poisoned) => {
                for task in poisoned.into_inner().drain(..) {
                    task.abort();
                }
            }
        }
    }

    /// Send a WebDriver BiDi command `{id, method, params}` and await its `result`.
    pub async fn send(&self, method: &str, params: Value) -> Result<Value, BidiError> {
        let params = match validate_json_depth(&params) {
            Ok(()) => params,
            Err(error) => {
                drop_json_iteratively(params);
                return Err(error);
            }
        };
        crate::runtime::run(self.send_inner(method, params, CALL_TIMEOUT)).await?
    }

    /// Send a WebDriver BiDi command with a custom timeout.
    pub async fn send_with_timeout(
        &self,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value, BidiError> {
        let params = match validate_json_depth(&params) {
            Ok(()) => params,
            Err(error) => {
                drop_json_iteratively(params);
                return Err(error);
            }
        };
        crate::runtime::run(self.send_inner(method, params, timeout)).await?
    }

    async fn send_inner(
        &self,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value, BidiError> {
        require_runtime()?;
        let id = next_request_id(&self.next_id, method)?;
        let (tx, rx) = oneshot::channel();
        self.pending.insert(id, (method.to_string(), tx));

        struct PendingGuard<'a> {
            pending: &'a PendingMap,
            id: u64,
            armed: bool,
        }
        impl Drop for PendingGuard<'_> {
            fn drop(&mut self) {
                if self.armed {
                    self.pending.remove(&self.id);
                }
            }
        }
        let mut guard = PendingGuard {
            pending: &self.pending,
            id,
            armed: true,
        };

        let frame = serde_json::json!({
            "id": id,
            "method": method,
            "params": params,
        });
        if !self.connected.load(Ordering::SeqCst) {
            return Err(BidiError::Disconnected {
                method: method.to_string(),
            });
        }
        let tx = match self.sender.lock() {
            Ok(slot) => slot.clone(),
            Err(_) => None,
        };
        let Some(tx) = tx else {
            return Err(BidiError::Disconnected {
                method: method.to_string(),
            });
        };
        // One deadline for the whole call. The writer task can block on a
        // half-open socket, so the send needs a bound of its own, but the send
        // and the response must share a single budget: two independent timeouts
        // would let one call take twice its timeout.
        let now = tokio::time::Instant::now();
        let deadline = now.checked_add(timeout).unwrap_or(now);
        match tokio::time::timeout_at(deadline, tx.send(frame.to_string())).await {
            Ok(Ok(())) => {}
            Ok(Err(_)) => {
                return Err(BidiError::Disconnected {
                    method: method.to_string(),
                })
            }
            Err(_) => {
                return Err(BidiError::Timeout {
                    method: method.to_string(),
                    detail: String::new(),
                })
            }
        }

        let rx_result = tokio::time::timeout_at(deadline, rx).await;
        match rx_result {
            Err(_) => Err(BidiError::Timeout {
                method: method.to_string(),
                detail: String::new(),
            }),
            Ok(Err(_)) => Err(BidiError::Disconnected {
                method: method.to_string(),
            }),
            Ok(Ok(inner)) => {
                guard.armed = false;
                inner.map_err(|e| match e {
                    BidiError::ProtocolError { error, message, .. } => BidiError::ProtocolError {
                        method: method.to_string(),
                        error,
                        message,
                    },
                    BidiError::Disconnected { .. } => BidiError::Disconnected {
                        method: method.to_string(),
                    },
                    other => other,
                })
            }
        }
    }

    pub(crate) async fn send_typed<P, R>(&self, method: &str, params: &P) -> Result<R, BidiError>
    where
        P: Serialize,
        R: DeserializeOwned,
    {
        self.send_typed_with_timeout(method, params, CALL_TIMEOUT)
            .await
    }

    /// Send a typed command with a custom timeout.
    pub(crate) async fn send_typed_with_timeout<P, R>(
        &self,
        method: &str,
        params: &P,
        timeout: Duration,
    ) -> Result<R, BidiError>
    where
        P: Serialize,
        R: DeserializeOwned,
    {
        let mut writer = BoundedJsonWriter::default();
        let serialized = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            serde_json::to_writer(&mut writer, params)
        }));
        let serialized = match serialized {
            Ok(result) => result,
            Err(payload) => {
                crate::runtime::discard_panic_payload(payload);
                return Err(BidiError::Io(std::io::Error::other(
                    "BiDi parameter serialization failed unexpectedly",
                )));
            }
        };
        serialized?;
        let params_value = serde_json::from_slice(&writer.bytes)?;
        let result = self
            .send_with_timeout(method, params_value, timeout)
            .await?;
        let deserialized =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| R::deserialize(&result)));
        match deserialized {
            Ok(Ok(value)) => Ok(value),
            Ok(Err(error)) => {
                // A shape mismatch names neither the command nor the payload.
                // Naming both turns the next unexpected `null` from a source
                // dive into one log line.
                tracing::error!(
                    target: "flashbrowse_bidi::transport",
                    method,
                    %error,
                    response = %response_excerpt(&result),
                    "BiDi response did not match the expected shape"
                );
                Err(BidiError::from(error))
            }
            Err(payload) => {
                crate::runtime::discard_panic_payload(payload);
                Err(BidiError::Io(std::io::Error::other(
                    "BiDi response deserialization failed unexpectedly",
                )))
            }
        }
    }
}

/// Bounded excerpt of a response for a diagnostic log line.
fn response_excerpt(value: &Value) -> String {
    const MAX_CHARS: usize = 512;
    let text = value.to_string();
    if text.chars().count() <= MAX_CHARS {
        return text;
    }
    let mut excerpt: String = text.chars().take(MAX_CHARS).collect();
    excerpt.push_str("...");
    excerpt
}

impl Drop for BidiClient {
    fn drop(&mut self) {
        if std::thread::panicking() {
            self.shutdown_during_unwind();
            return;
        }
        if let Err(payload) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            self.shutdown();
        })) {
            if let Err(secondary_payload) =
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(payload)))
            {
                std::mem::forget(secondary_payload);
            }
        }
    }
}

pub(crate) fn dispatch_frame(value: &Value, pending: &PendingMap, events: &BidiEventEmitter) {
    if let Some(id) = value.get("id").and_then(Value::as_u64) {
        if let Some((_, (method, sender))) = pending.remove(&id) {
            let msg_type = value.get("type").and_then(Value::as_str).unwrap_or("");
            if msg_type == "error" || value.get("error").is_some() {
                let error = value
                    .get("error")
                    .and_then(Value::as_str)
                    .unwrap_or("unknown error")
                    .to_string();
                let message = value
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let _ = sender.send(Err(BidiError::ProtocolError {
                    method,
                    error,
                    message,
                }));
            } else if let Some(result) = value.get("result") {
                let _ = sender.send(Ok(result.clone()));
            } else {
                let _ = sender.send(Err(BidiError::ProtocolError {
                    method,
                    error: "invalid_response".to_string(),
                    message: "BiDi response missing result and error".to_string(),
                }));
            }
            return;
        }
        return;
    }

    if let Some(method) = value.get("method").and_then(Value::as_str) {
        let params = value.get("params").cloned().unwrap_or(Value::Null);
        events.emit(method, params);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn dispatch_routes_success_and_error_and_events() {
        let pending: PendingMap = DashMap::new();
        let events = BidiEventEmitter::new();
        let mut rx_ev = events.subscribe("log.entryAdded");

        let (tx1, mut rx1) = oneshot::channel();
        pending.insert(1, ("browsingContext.getTree".to_string(), tx1));
        dispatch_frame(
            &json!({"type": "success", "id": 1, "result": {"contexts": []}}),
            &pending,
            &events,
        );
        let res1 = rx1.try_recv().unwrap().unwrap();
        assert_eq!(res1["contexts"], json!([]));

        let (tx2, mut rx2) = oneshot::channel();
        pending.insert(2, ("script.evaluate".to_string(), tx2));
        dispatch_frame(
            &json!({"type": "error", "id": 2, "error": "no such frame", "message": "gone"}),
            &pending,
            &events,
        );
        let err2 = rx2.try_recv().unwrap().unwrap_err();
        assert!(matches!(err2, BidiError::ProtocolError { .. }));

        dispatch_frame(
            &json!({"type": "event", "method": "log.entryAdded", "params": {"text": "hi"}}),
            &pending,
            &events,
        );
        assert_eq!(rx_ev.try_recv().unwrap()["text"], "hi");
    }

    #[test]
    fn the_depth_limit_is_the_number_the_cdp_transport_uses() {
        // Both transports accept the same nesting depth, so a frame one
        // engine accepts is not refused by the other. The matching test lives
        // in flashbrowse-cdp.
        let nested = |depth: usize| (0..depth).fold(Value::Null, |v, _| Value::Array(vec![v]));
        // The scalar at the bottom of the chain counts as the last level, so
        // MAX_JSON_DEPTH - 1 arrays are the deepest value that passes.
        assert!(
            validate_json_depth(&nested(MAX_JSON_DEPTH - 1)).is_ok(),
            "{} levels are accepted",
            MAX_JSON_DEPTH - 1
        );
        assert!(
            validate_json_depth(&nested(MAX_JSON_DEPTH)).is_err(),
            "one level past the limit is refused"
        );
    }

    #[test]
    fn validate_json_depth_rejects_excessive_nesting() {
        let deep = (0..150).fold(Value::Null, |v, _| Value::Array(vec![v]));
        let err = validate_json_depth(&deep).unwrap_err();
        drop_json_iteratively(deep);
        assert!(matches!(err, BidiError::DepthLimitExceeded));
    }
}
