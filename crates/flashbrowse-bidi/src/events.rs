//! Async WebDriver BiDi event dispatcher.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Weak};

use dashmap::DashMap;
use serde_json::Value;
use tokio::sync::broadcast;

const CHANNEL_CAPACITY: usize = 256;

/// Event envelope emitted for wildcard subscribers.
#[derive(Debug, Clone)]
pub struct BidiEvent {
    pub method: String,
    pub params: Value,
}

type ObserveFn = dyn Fn(&str, &Value) + Send + Sync;

/// Keeps an inline BiDi event observer registered while held.
pub struct BidiEventObserver {
    observe: Box<ObserveFn>,
}

impl std::fmt::Debug for BidiEventObserver {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BidiEventObserver").finish_non_exhaustive()
    }
}

type ObserverList = Arc<Vec<Weak<BidiEventObserver>>>;

/// Routes WebDriver BiDi events (`type == "event"`) to subscribers by method name.
pub struct BidiEventEmitter {
    subscribers: DashMap<String, Vec<broadcast::Sender<Value>>>,
    all_subscribers: std::sync::Mutex<Vec<broadcast::Sender<BidiEvent>>>,
    observers: DashMap<String, ObserverList>,
    counts: DashMap<String, AtomicU64>,
}

impl BidiEventEmitter {
    pub fn new() -> Self {
        Self {
            subscribers: DashMap::new(),
            all_subscribers: std::sync::Mutex::new(Vec::new()),
            observers: DashMap::new(),
            counts: DashMap::new(),
        }
    }

    /// Subscribe to a BiDi event method, e.g. `"log.entryAdded"`.
    pub fn subscribe(&self, method: &str) -> broadcast::Receiver<Value> {
        let (sender, receiver) = broadcast::channel(CHANNEL_CAPACITY);
        self.subscribers
            .entry(method.to_string())
            .or_default()
            .retain(|s| s.receiver_count() > 0);
        if let Some(mut senders) = self.subscribers.get_mut(method) {
            senders.push(sender);
        } else {
            self.subscribers.insert(method.to_string(), vec![sender]);
        }
        receiver
    }

    /// Subscribe to all BiDi events in wire order.
    #[allow(dead_code)] // every-event subscription kept for embedders
    pub(crate) fn subscribe_all(&self) -> broadcast::Receiver<BidiEvent> {
        let (sender, receiver) = broadcast::channel(CHANNEL_CAPACITY);
        if let Ok(mut list) = self.all_subscribers.lock() {
            list.retain(|s| s.receiver_count() > 0);
            list.push(sender);
        }
        receiver
    }

    /// Observe selected methods synchronously on the reader task.
    pub fn observe(
        &self,
        methods: &[&str],
        observe: impl Fn(&str, &Value) + Send + Sync + 'static,
    ) -> Arc<BidiEventObserver> {
        let observer = Arc::new(BidiEventObserver {
            observe: Box::new(observe),
        });
        for (index, &method) in methods.iter().enumerate() {
            if methods
                .get(..index)
                .is_some_and(|prior| prior.contains(&method))
            {
                continue;
            }
            let mut observers = self.observers.entry(method.to_string()).or_default();
            let observers = Arc::make_mut(&mut observers);
            observers.retain(|obs| obs.strong_count() != 0);
            observers.push(Arc::downgrade(&observer));
        }
        observer
    }

    /// Emit a BiDi event to registered observers and subscribers.
    pub fn emit(&self, method: &str, params: Value) {
        if crate::transport::validate_json_depth(&params).is_err() {
            crate::transport::drop_json_iteratively(params);
            tracing::warn!(method, "discarded BiDi event with excessive JSON nesting");
            return;
        }
        let observers = self.observers.get(method).map(|entry| entry.clone());
        if let Some(observers) = observers {
            for observer in observers.iter().filter_map(Weak::upgrade) {
                if let Err(payload) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    (observer.observe)(method, &params);
                })) {
                    crate::runtime::discard_panic_payload(payload);
                    tracing::error!(method, "BiDi event observer panicked");
                }
            }
        }
        if let Some(mut senders) = self.subscribers.get_mut(method) {
            senders.retain(|s| s.receiver_count() > 0);
            for sender in senders.iter() {
                let _ = sender.send(params.clone());
            }
            if senders.is_empty() {
                drop(senders);
                self.subscribers.remove_if(method, |_, v| v.is_empty());
            }
        }
        if let Ok(mut senders) = self.all_subscribers.lock() {
            senders.retain(|s| s.receiver_count() > 0);
            if !senders.is_empty() {
                let evt = BidiEvent {
                    method: method.to_string(),
                    params,
                };
                for sender in senders.iter() {
                    let _ = sender.send(evt.clone());
                }
            }
        }
        self.counts
            .entry(method.to_string())
            .or_insert_with(|| AtomicU64::new(0))
            .fetch_add(1, Ordering::Relaxed);
    }

    #[allow(dead_code)] // per-method counter for diagnostics
    pub(crate) fn event_count(&self, method: &str) -> u64 {
        self.counts
            .get(method)
            .map(|c| c.load(Ordering::Relaxed))
            .unwrap_or(0)
    }

    /// True when at least one live receiver is subscribed to `method`.
    ///
    /// Lets a caller assert that its receivers exist before it switches the
    /// server-side event stream on: an event emitted before a subscriber exists
    /// is dropped, never replayed.
    pub fn has_subscriber(&self, method: &str) -> bool {
        self.subscribers
            .get(method)
            .is_some_and(|senders| senders.iter().any(|sender| sender.receiver_count() > 0))
    }
}

impl Default for BidiEventEmitter {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::BidiEventEmitter;
    use serde_json::json;

    #[test]
    fn emits_to_method_and_wildcard_subscribers() {
        let emitter = BidiEventEmitter::new();
        let mut specific = emitter.subscribe("log.entryAdded");
        let mut all = emitter.subscribe_all();
        emitter.emit("log.entryAdded", json!({"text": "hello"}));
        assert_eq!(specific.try_recv().unwrap()["text"], "hello");
        let ev = all.try_recv().unwrap();
        assert_eq!(ev.method, "log.entryAdded");
        assert_eq!(ev.params["text"], "hello");
        assert_eq!(emitter.event_count("log.entryAdded"), 1);
    }

    #[test]
    fn deeply_nested_event_is_discarded() {
        let emitter = BidiEventEmitter::new();
        let mut rx = emitter.subscribe("deep");
        let value = (0..10_000).fold(serde_json::Value::Null, |v, _| {
            serde_json::Value::Array(vec![v])
        });
        emitter.emit("deep", value);
        assert!(rx.try_recv().is_err());
    }

    /// An event emitted before a subscriber exists is dropped, never replayed.
    ///
    /// This is why `build_on_client` registers its local receivers before it
    /// switches the server-side event stream on: a receiver created afterwards
    /// misses everything the browser emitted in between, and a blocked request
    /// whose `beforeRequestSent` lands in that window is never answered.
    #[test]
    fn an_event_emitted_before_a_subscriber_exists_is_not_replayed() {
        let emitter = BidiEventEmitter::new();
        emitter.emit("network.beforeRequestSent", json!({"text": "before"}));
        let mut rx = emitter.subscribe("network.beforeRequestSent");
        emitter.emit("network.beforeRequestSent", json!({"text": "after"}));

        let received = rx.try_recv().expect("the event emitted after subscribe");
        assert_eq!(received["text"], "after");
        assert!(
            rx.try_recv().is_err(),
            "the event emitted before subscribe must not be replayed"
        );
        assert_eq!(
            emitter.event_count("network.beforeRequestSent"),
            2,
            "both events were seen by the emitter even though one had no receiver"
        );
    }
}
