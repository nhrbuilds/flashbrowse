//! Out-of-process iframe registry (Chrome CDP).
//!
//! Why this exists: the parent page session's Page.getFrameTree does not list
//! an out-of-process frame. Measured against the Chrome this project pins: a
//! page with a cross-site iframe reports zero child frames on the parent
//! session, so a walk that starts from the frame tree can never see the frame
//! at all.
//!
//! The parent session does report the frame three other ways, and this
//! registry keeps what they say:
//!
//! - Page.frameAttached carries the frame id and the id of the frame it
//!   belongs to,
//! - Target.getTargets lists the frame as a target of type iframe, and for an
//!   out-of-process frame the target id is the frame id,
//! - Target.setAutoAttach on the page session, filtered to iframe, delivers
//!   Target.attachedToTarget with the session id of the frame.
//!
//! Ownership is not decided here. A frame from another page can reach the
//! registry, so the walk asks the parent session for the owner of every
//! candidate (DOM.getFrameOwner) and drops the ones it does not own.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};

use flashbrowse_cdp::CdpClient;
use serde_json::Value;

use crate::observability_session::{recv_until_stop, spawn_supervised};

/// One child frame as the page reported it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FrameEntry {
    /// The frame id, which is also the target id of an out-of-process frame.
    pub frame_id: String,
    /// The frame it belongs to, when the page reported one.
    pub parent_frame_id: Option<String>,
    /// The session the frame was auto-attached with, when it was.
    pub session_id: Option<String>,
    /// The last url the frame reported.
    pub url: String,
}

#[derive(Debug, Default)]
struct RegistryState {
    /// Frame ids in the order the page reported them.
    order: Vec<String>,
    frames: HashMap<String, FrameEntry>,
    /// Sessions whose domains were already enabled.
    prepared: HashSet<String>,
}

/// The child frames of a page, kept from the events the page emits.
#[derive(Clone, Default)]
pub struct FrameRegistry {
    inner: Arc<Mutex<RegistryState>>,
}

impl FrameRegistry {
    /// Start recording the frame events of one page session.
    pub fn install(client: &Arc<CdpClient>, stop: tokio::sync::watch::Receiver<()>) -> Self {
        let registry = Self::default();

        let mut attached_rx = client
            .events()
            .subscribe_envelopes("Target.attachedToTarget");
        let r_attached = registry.clone();
        let mut stop_attached = stop.clone();
        spawn_supervised(client, async move {
            while let Some(envelope) = recv_until_stop(&mut attached_rx, &mut stop_attached).await {
                r_attached.record_attached(&envelope.params);
            }
        });

        let mut detached_rx = client
            .events()
            .subscribe_envelopes("Target.detachedFromTarget");
        let r_detached = registry.clone();
        let mut stop_detached = stop.clone();
        spawn_supervised(client, async move {
            while let Some(envelope) = recv_until_stop(&mut detached_rx, &mut stop_detached).await {
                r_detached.record_detached(&envelope.params);
            }
        });

        let mut destroyed_rx = client
            .events()
            .subscribe_envelopes("Target.targetDestroyed");
        let r_destroyed = registry.clone();
        let mut stop_destroyed = stop.clone();
        spawn_supervised(client, async move {
            while let Some(envelope) = recv_until_stop(&mut destroyed_rx, &mut stop_destroyed).await
            {
                r_destroyed.record_destroyed(&envelope.params);
            }
        });

        let mut frame_attached_rx = client.events().subscribe_envelopes("Page.frameAttached");
        let r_frame = registry.clone();
        let mut stop_frame = stop.clone();
        spawn_supervised(client, async move {
            while let Some(envelope) =
                recv_until_stop(&mut frame_attached_rx, &mut stop_frame).await
            {
                r_frame.record_frame_attached(&envelope.params);
            }
        });

        let mut frame_detached_rx = client.events().subscribe_envelopes("Page.frameDetached");
        let r_frame_detached = registry.clone();
        let mut stop_frame_detached = stop.clone();
        spawn_supervised(client, async move {
            while let Some(envelope) =
                recv_until_stop(&mut frame_detached_rx, &mut stop_frame_detached).await
            {
                r_frame_detached.record_frame_detached(&envelope.params);
            }
        });

        let mut navigated_rx = client.events().subscribe_envelopes("Page.frameNavigated");
        let r_navigated = registry.clone();
        let mut stop_navigated = stop;
        spawn_supervised(client, async move {
            while let Some(envelope) = recv_until_stop(&mut navigated_rx, &mut stop_navigated).await
            {
                r_navigated.record_frame_navigated(&envelope.params);
            }
        });

        registry
    }

    /// The frames the page reported, in the order it reported them.
    pub fn frames(&self) -> Vec<FrameEntry> {
        let Ok(state) = self.inner.lock() else {
            return Vec::new();
        };
        state
            .order
            .iter()
            .filter_map(|id| state.frames.get(id).cloned())
            .collect()
    }

    /// Record a session for a frame, or add the frame when it is new.
    pub fn record_session(&self, frame_id: &str, session_id: &str) {
        let Ok(mut state) = self.inner.lock() else {
            return;
        };
        if !state.frames.contains_key(frame_id) {
            state.frames.insert(
                frame_id.to_string(),
                FrameEntry {
                    frame_id: frame_id.to_string(),
                    parent_frame_id: None,
                    session_id: None,
                    url: String::new(),
                },
            );
        }
        if let Some(entry) = state.frames.get_mut(frame_id) {
            entry.session_id = Some(session_id.to_string());
        }
        if !state.order.iter().any(|id| id == frame_id) {
            state.order.push(frame_id.to_string());
        }
    }

    /// Forget a frame, for example when its target was destroyed.
    pub fn remove_frame(&self, frame_id: &str) {
        let Ok(mut state) = self.inner.lock() else {
            return;
        };
        state.frames.remove(frame_id);
        state.order.retain(|id| id != frame_id);
    }

    /// Forget every frame that used a session.
    pub fn remove_session(&self, session_id: &str) {
        let Ok(mut state) = self.inner.lock() else {
            return;
        };
        let gone: Vec<String> = state
            .frames
            .iter()
            .filter(|(_, entry)| entry.session_id.as_deref() == Some(session_id))
            .map(|(id, _)| id.clone())
            .collect();
        for id in gone {
            state.frames.remove(&id);
            state.order.retain(|other| other != &id);
        }
        state.prepared.remove(session_id);
    }

    /// True when the domains of this session were enabled already.
    pub fn is_prepared(&self, session_id: &str) -> bool {
        self.inner
            .lock()
            .map(|state| state.prepared.contains(session_id))
            .unwrap_or(false)
    }

    /// Remember that the domains of this session were enabled.
    pub fn mark_prepared(&self, session_id: &str) {
        if let Ok(mut state) = self.inner.lock() {
            state.prepared.insert(session_id.to_string());
        }
    }

    fn record_attached(&self, params: &Value) {
        let Some(session_id) = params.get("sessionId").and_then(Value::as_str) else {
            return;
        };
        let Some(info) = params.get("targetInfo") else {
            return;
        };
        if info.get("type").and_then(Value::as_str) != Some("iframe") {
            return;
        }
        let Some(target_id) = info.get("targetId").and_then(Value::as_str) else {
            return;
        };
        self.record_session(target_id, session_id);
        if let Some(url) = info.get("url").and_then(Value::as_str) {
            if let Ok(mut state) = self.inner.lock() {
                if let Some(entry) = state.frames.get_mut(target_id) {
                    entry.url = url.to_string();
                }
            }
        }
    }

    fn record_detached(&self, params: &Value) {
        if let Some(session_id) = params.get("sessionId").and_then(Value::as_str) {
            self.remove_session(session_id);
        }
    }

    fn record_destroyed(&self, params: &Value) {
        if let Some(target_id) = params.get("targetId").and_then(Value::as_str) {
            self.remove_frame(target_id);
        }
    }

    fn record_frame_attached(&self, params: &Value) {
        let Some(frame_id) = params.get("frameId").and_then(Value::as_str) else {
            return;
        };
        let parent = params
            .get("parentFrameId")
            .and_then(Value::as_str)
            .map(str::to_string);
        let Ok(mut state) = self.inner.lock() else {
            return;
        };
        if !state.frames.contains_key(frame_id) {
            state.frames.insert(
                frame_id.to_string(),
                FrameEntry {
                    frame_id: frame_id.to_string(),
                    parent_frame_id: None,
                    session_id: None,
                    url: String::new(),
                },
            );
        }
        if let Some(entry) = state.frames.get_mut(frame_id) {
            entry.parent_frame_id = parent;
        }
        if !state.order.iter().any(|id| id == frame_id) {
            state.order.push(frame_id.to_string());
        }
    }

    fn record_frame_detached(&self, params: &Value) {
        if let Some(frame_id) = params.get("frameId").and_then(Value::as_str) {
            self.remove_frame(frame_id);
        }
    }

    fn record_frame_navigated(&self, params: &Value) {
        let Some(frame) = params.get("frame") else {
            return;
        };
        let Some(frame_id) = frame.get("id").and_then(Value::as_str) else {
            return;
        };
        let url = frame
            .get("url")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let parent = frame
            .get("parentId")
            .and_then(Value::as_str)
            .map(str::to_string);
        let Ok(mut state) = self.inner.lock() else {
            return;
        };
        if let Some(entry) = state.frames.get_mut(frame_id) {
            entry.url = url;
            if parent.is_some() {
                entry.parent_frame_id = parent;
            }
        }
    }
}
