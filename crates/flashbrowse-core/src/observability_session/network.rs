use flashbrowse_cdp::events::SessionEventObserver;
use flashbrowse_cdp::EventEmitter;

use super::*;

const REQUEST: &str = "Network.requestWillBeSent";
const RESPONSE: &str = "Network.responseReceived";
const FAILED: &str = "Network.loadingFailed";
const FINISHED: &str = "Network.loadingFinished";

/// Bounded ring buffer of network events for one CDP session.
#[derive(Debug, Clone)]
pub struct NetworkLogTracker {
    entries: Arc<Mutex<VecDeque<NetworkEntry>>>,
    _observer: Arc<SessionEventObserver>,
}

impl NetworkLogTracker {
    pub fn install(
        client: &Arc<CdpClient>,
        session_id: &str,
        stop: tokio::sync::watch::Receiver<()>,
    ) -> Self {
        Self::observe(&client.events(), session_id, stop)
    }

    fn observe(
        events: &EventEmitter,
        session_id: &str,
        stop: tokio::sync::watch::Receiver<()>,
    ) -> Self {
        let entries = Arc::new(Mutex::new(VecDeque::with_capacity(64)));
        let observed_entries = entries.clone();
        // Record on the CDP reader so request and response events cannot be
        // reordered by task scheduling or dropped by a lagging subscriber.
        let observer = events.observe_session_events(
            session_id,
            &[REQUEST, RESPONSE, FAILED, FINISHED],
            move |method, params| {
                if matches!(stop.has_changed(), Ok(false)) {
                    record_event(&observed_entries, method, params);
                }
            },
        );
        Self {
            entries,
            _observer: observer,
        }
    }

    pub fn list(&self, failed_only: bool) -> Vec<NetworkEntry> {
        let Ok(guard) = self.entries.lock() else {
            return Vec::new();
        };
        guard
            .iter()
            .filter(|e| !failed_only || e.failed)
            .cloned()
            .collect()
    }

    pub fn clear(&self) {
        if let Ok(mut guard) = self.entries.lock() {
            guard.clear();
        }
    }
}

fn record_event(entries: &Mutex<VecDeque<NetworkEntry>>, event: &str, params: &Value) {
    let Some(request_id) = params
        .get("requestId")
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty())
    else {
        return;
    };

    if event == REQUEST {
        let request = params.get("request");
        push_bounded(
            entries,
            NetworkEntry {
                request_id: request_id.to_string(),
                // The log is written to disk, so the credentials a URL
                // carries are removed before the entry is kept.
                url: request
                    .and_then(|req| req.get("url"))
                    .and_then(Value::as_str)
                    .map(super::strip_url_credentials)
                    .unwrap_or_default(),
                method: request
                    .and_then(|req| req.get("method"))
                    .and_then(Value::as_str)
                    .unwrap_or("GET")
                    .to_string(),
                resource_type: params
                    .get("type")
                    .and_then(Value::as_str)
                    .map(str::to_string),
                status: None,
                failed: false,
                error_text: None,
                body_available: false,
            },
        );
        return;
    }

    let Ok(mut entries) = entries.lock() else {
        return;
    };
    // Redirects reuse request IDs. An update belongs to the latest hop.
    let Some(entry) = entries
        .iter_mut()
        .rev()
        .find(|e| e.request_id == request_id)
    else {
        return;
    };
    match event {
        RESPONSE => {
            if let Some(status) = params
                .get("response")
                .and_then(|response| response.get("status"))
                .and_then(Value::as_u64)
                .and_then(|n| u16::try_from(n).ok())
            {
                entry.status = Some(status);
                entry.failed |= status >= 400;
            }
        }
        FAILED => {
            entry.failed = true;
            entry.body_available = false;
            entry.error_text = params
                .get("errorText")
                .and_then(Value::as_str)
                .map(str::to_string);
        }
        FINISHED => {
            // The body is fetchable once the transfer finished and the
            // response carries one. A redirect or a bodiless status has no
            // body to fetch, and a failed transfer has none either.
            //
            // An HTTP error status is not a failed transfer: the body of a
            // 404 or a 500 can still be fetched, so the transfer error is
            // what decides, not the status.
            entry.body_available =
                entry.error_text.is_none() && entry.status.is_some_and(status_has_body);
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn network_log_records_a_burst_in_wire_order_without_a_worker() {
        let events = EventEmitter::new();
        let (stop, stop_rx) = tokio::sync::watch::channel(());
        let tracker = NetworkLogTracker::observe(&events, "target-a", stop_rx);
        let emit = |method, session: &str, params| {
            events.emit_with_session(method, Some(session.to_string()), params);
        };

        // More events than both the log capacity and the CDP broadcast capacity.
        for index in 0..300 {
            let id = index.to_string();
            emit(REQUEST, "target-a", json!({"requestId": id}));
            emit(
                RESPONSE,
                "target-a",
                json!({"requestId": id, "response": {"status": 200}}),
            );
        }
        emit(
            REQUEST,
            "target-a",
            json!({"requestId": "http", "request": {"url": "/redirect"}}),
        );
        emit(
            REQUEST,
            "target-a",
            json!({"requestId": "http", "request": {"url": "/api/fail"}}),
        );
        emit(
            RESPONSE,
            "target-a",
            json!({"requestId": "http", "response": {"status": 500}}),
        );
        emit(
            FAILED,
            "target-b",
            json!({"requestId": "http", "errorText": "wrong session"}),
        );
        emit(REQUEST, "target-a", json!({"requestId": "transport"}));
        emit(
            FAILED,
            "target-a",
            json!({"requestId": "transport", "errorText": "net::ERR_FAILED"}),
        );

        let all = tracker.list(false);
        assert_eq!(all.len(), MAX_LOG_ENTRIES);
        assert_eq!(all[0].request_id, "103");
        assert!(all[..197].iter().all(|entry| entry.status == Some(200)));
        let failed = tracker.list(true);
        assert_eq!(failed.len(), 2);
        assert_eq!(failed[0].url, "/api/fail");
        assert_eq!(failed[0].status, Some(500));
        assert_eq!(failed[0].error_text, None);
        assert_eq!(failed[1].status, None);
        assert_eq!(failed[1].error_text.as_deref(), Some("net::ERR_FAILED"));

        tracker.clear();
        emit(
            RESPONSE,
            "target-a",
            json!({"requestId": "http", "response": {"status": 500}}),
        );
        assert!(tracker.list(false).is_empty());
        drop(stop);
        emit(REQUEST, "target-a", json!({"requestId": "stopped"}));
        assert!(tracker.list(false).is_empty());
    }

    /// A body is fetchable when the transfer finished and the response
    /// carries one. An HTTP error status is not a failed transfer: the body
    /// of a 404 or a 500 can still be fetched.
    #[test]
    fn a_body_is_fetchable_when_the_transfer_finished() {
        let events = EventEmitter::new();
        let (_stop, stop_rx) = tokio::sync::watch::channel(());
        let tracker = NetworkLogTracker::observe(&events, "target-a", stop_rx);
        let emit = |method, params| {
            events.emit_with_session(method, Some("target-a".to_string()), params);
        };

        emit(REQUEST, json!({"requestId": "ok"}));
        emit(
            RESPONSE,
            json!({"requestId": "ok", "response": {"status": 200}}),
        );
        emit(FINISHED, json!({"requestId": "ok"}));

        emit(REQUEST, json!({"requestId": "error"}));
        emit(
            RESPONSE,
            json!({"requestId": "error", "response": {"status": 404}}),
        );
        emit(FINISHED, json!({"requestId": "error"}));

        emit(REQUEST, json!({"requestId": "empty"}));
        emit(
            RESPONSE,
            json!({"requestId": "empty", "response": {"status": 204}}),
        );
        emit(FINISHED, json!({"requestId": "empty"}));

        emit(REQUEST, json!({"requestId": "transport"}));
        emit(
            FAILED,
            json!({"requestId": "transport", "errorText": "net::ERR_FAILED"}),
        );

        let all = tracker.list(false);
        let body_of = |id: &str| {
            all.iter()
                .find(|entry| entry.request_id == id)
                .map(|entry| entry.body_available)
        };
        assert_eq!(body_of("ok"), Some(true));
        assert_eq!(body_of("error"), Some(true));
        assert_eq!(body_of("empty"), Some(false));
        assert_eq!(body_of("transport"), Some(false));
    }
}
