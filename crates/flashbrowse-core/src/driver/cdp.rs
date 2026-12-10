//! Chromium CDP implementation of browser primitives used by [`BrowserSession`](crate::BrowserSession).

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use flashbrowse_cdp::protocol::{accessibility, dom, network, page, runtime, target};
use flashbrowse_cdp::CdpClient;
use futures_util::stream::{self, StreamExt};
use serde_json::Value;
use tokio::sync::OnceCell;

use crate::driver::frames::FrameRegistry;
use crate::driver::{AxTree, FrameSession, FrameWalk, MAX_CHILD_FRAMES};
use crate::interceptor;
use crate::resource_policy::ResourcePolicy;
use crate::CoreError;

/// How many frame owners are resolved at once.
///
/// Ownership is decided before the cap is applied, so every candidate needs
/// one answer from the browser. The answers are cheap and independent, so a
/// handful at a time keeps the page from stalling.
const MAX_OWNER_CONCURRENCY: usize = 8;

/// What the browser answered when the walk asked who owns a candidate frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OwnerAnswer {
    /// The browser named an owner, or the candidate already carried one.
    Named(Option<i64>),
    /// The browser could not name an owner for the frame.
    Unknown,
}

/// Decide what the walk reads, given every candidate and the answer the
/// browser gave for each.
///
/// The two steps are one decision and they are made in this order: a candidate
/// that is not content of this page is dropped first, and the cap is applied
/// to what is left. Applying the cap to every candidate was the defect,
/// because a page with a few frames of its own read nothing when thirty-two
/// frames of a page this session left came first in the candidate list.
///
/// This is the whole decision, so it is one pure function that the driver
/// calls and the tests exercise: a change that caps the candidates before
/// ownership has to change this function, and the tests below fail when it
/// does.
fn plan_frame_walk(
    candidates: Vec<FrameCandidate>,
    answers: Vec<OwnerAnswer>,
) -> (Vec<FrameCandidate>, usize) {
    let owned: Vec<FrameCandidate> = candidates
        .into_iter()
        .zip(answers)
        .filter_map(|(mut candidate, answer)| {
            let owner = match answer {
                OwnerAnswer::Named(owner) => owner,
                // The frame tree of this page lists it, so it is ours even
                // when the owner cannot be resolved yet.
                OwnerAnswer::Unknown if candidate.in_parent_tree => None,
                // Not content of this page. It is dropped before the cap, so
                // it never consumes the budget of the frames that are.
                OwnerAnswer::Unknown => return None,
            };
            if owner.is_none() && !candidate.in_parent_tree {
                return None;
            }
            candidate.owner_backend = owner;
            Some(candidate)
        })
        .collect();
    let reported = owned.len();
    let walkable: Vec<FrameCandidate> = owned.into_iter().take(MAX_CHILD_FRAMES).collect();
    let skipped = reported.saturating_sub(walkable.len());
    (walkable, skipped)
}

#[cfg(test)]
mod frame_plan_tests {
    use super::{plan_frame_walk, FrameCandidate, OwnerAnswer};
    use crate::driver::MAX_CHILD_FRAMES;

    fn candidate(id: &str, in_parent_tree: bool) -> FrameCandidate {
        FrameCandidate {
            frame_id: id.to_string(),
            session_id: None,
            url: String::new(),
            owner_backend: None,
            in_parent_tree,
        }
    }

    /// The browser names an owner only for the frames of this page.
    fn answers_for(candidates: &[FrameCandidate]) -> Vec<OwnerAnswer> {
        candidates
            .iter()
            .map(|candidate| {
                if candidate.frame_id.starts_with("own-") {
                    OwnerAnswer::Named(Some(1))
                } else {
                    OwnerAnswer::Unknown
                }
            })
            .collect()
    }

    #[test]
    fn a_frame_of_another_page_is_dropped_before_the_cap() {
        // The main session cannot name an owner for it, and the frame tree of
        // this page does not list it.
        let (walkable, skipped) = plan_frame_walk(
            vec![candidate("foreign", false)],
            vec![OwnerAnswer::Unknown],
        );
        assert!(walkable.is_empty(), "a frame of another page is not read");
        assert_eq!(
            skipped, 0,
            "and it is not counted as a frame this page lost to the cap"
        );
    }

    #[test]
    fn a_frame_of_this_page_keeps_its_owner() {
        let (walkable, _) = plan_frame_walk(
            vec![candidate("own", false)],
            vec![OwnerAnswer::Named(Some(42))],
        );
        assert_eq!(walkable.len(), 1);
        assert_eq!(walkable[0].owner_backend, Some(42));
        // A frame the frame tree of this page lists belongs to this page even
        // when the owner cannot be resolved yet.
        let (walkable, _) =
            plan_frame_walk(vec![candidate("listed", true)], vec![OwnerAnswer::Unknown]);
        assert_eq!(
            walkable.len(),
            1,
            "a listed frame is ours even without an owner"
        );
    }

    #[test]
    fn a_mixed_candidate_list_reads_every_frame_of_this_page() {
        // Thirty-six frames of a page this session left come first, then four
        // of the page it is on now. Applying the cap to the whole list would
        // read thirty-two frames of the other page and none of this one.
        let mut candidates: Vec<FrameCandidate> = (0..36)
            .map(|index| candidate(&format!("foreign-{index}"), false))
            .collect();
        candidates.extend((0..4).map(|index| candidate(&format!("own-{index}"), false)));
        let answers = answers_for(&candidates);
        let (walkable, skipped) = plan_frame_walk(candidates, answers);
        assert_eq!(walkable.len(), 4, "every frame of this page is read");
        assert_eq!(skipped, 0, "and the cap left out nothing");
        assert!(
            walkable
                .iter()
                .all(|candidate| candidate.frame_id.starts_with("own-")),
            "and no frame of the other page is read"
        );
    }

    #[test]
    fn the_cap_counts_only_the_frames_of_this_page() {
        let candidates: Vec<FrameCandidate> = (0..40)
            .map(|index| candidate(&format!("own-{index}"), false))
            .collect();
        let answers = answers_for(&candidates);
        let (walkable, skipped) = plan_frame_walk(candidates, answers);
        assert_eq!(walkable.len(), MAX_CHILD_FRAMES);
        assert_eq!(skipped, 8);
    }
}

/// The DOM probe that finds the elements the accessibility tree does not
/// describe on its own.
///
/// A file input reads as an ordinary button in the tree, and a draggable
/// element without a role has no entry at all, so neither can be told
/// apart from the tree alone. The page knows what they are, so the page
/// is asked: the probe returns the backend ids of the file inputs and of
/// the draggable elements, and the driver marks the matching tree nodes.
const DOM_ONLY_ELEMENTS_SCRIPT: &str = r#"(() => {
  const fileInputs = [];
  const draggables = [];
  const roots = [{ elements: document.querySelectorAll('*')[Symbol.iterator](), host: null }];
  while (roots.length) {
    const frame = roots[roots.length - 1];
    const next = frame.host ? { value: frame.host, done: false } : frame.elements.next();
    if (next.done) {
      roots.pop();
      continue;
    }
    const el = next.value;
    if (!frame.host && el.shadowRoot) {
      frame.host = el;
      roots.push({ elements: el.shadowRoot.querySelectorAll('*')[Symbol.iterator](), host: null });
      continue;
    }
    frame.host = null;
    if (el.tagName === 'INPUT' && (el.type || '').toLowerCase() === 'file') {
      fileInputs.push(el);
    }
    // A draggable element is a drag source only when it is really marked
    // as one, so the attribute is the test.
    if (el.getAttribute && el.getAttribute('draggable') === 'true') {
      const text = (el.innerText || el.textContent || '').trim();
      if (text && text.length <= 120) draggables.push(el);
    }
  }
  if (!fileInputs.length && !draggables.length) return null;
  return { fileInputs, draggables };
})()"#;

const CLICKABLE_NON_ARIA_SCRIPT: &str = r#"(() => {
  const skipTags = new Set(['HTML', 'BODY', 'A', 'BUTTON', 'INPUT', 'SELECT', 'TEXTAREA', 'SUMMARY', 'LABEL', 'OPTION']);
  const direct = [];
  const pointer = [];
  const hasReactClick = (el) => {
    for (const k of Object.keys(el)) {
      if (k.startsWith('__reactProps$') && el[k] && typeof el[k].onClick === 'function') {
        return true;
      }
    }
    return false;
  };
  const roots = [{ elements: document.querySelectorAll('*')[Symbol.iterator](), host: null }];
  while (roots.length) {
      const frame = roots[roots.length - 1];
      const next = frame.host ? { value: frame.host, done: false } : frame.elements.next();
      if (next.done || (direct.length >= 48 && pointer.length >= 48)) {
        roots.pop();
        continue;
      }
      const el = next.value;
      if (!frame.host && el.shadowRoot) {
        frame.host = el;
        roots.push({ elements: el.shadowRoot.querySelectorAll('*')[Symbol.iterator](), host: null });
        continue;
      }
      frame.host = null;
      if (skipTags.has(el.tagName)) continue;
      if (el.hasAttribute('role')) continue;
      const st = getComputedStyle(el);
      if (st.display === 'none' || st.visibility === 'hidden') continue;
      if (el.getClientRects().length === 0) continue;
      if (el.hasAttribute('onclick') || typeof el.onclick === 'function' || hasReactClick(el)) {
        if (direct.length < 48) direct.push(el);
        continue;
      }
      if (pointer.length < 48 && st.cursor === 'pointer') {
        const text = (el.innerText || el.textContent || '').trim();
        if (!text || text.length > 120) continue;
        const parentCursor = el.parentElement ? getComputedStyle(el.parentElement).cursor : '';
        if (parentCursor === 'pointer') continue;
        pointer.push(el);
      }
  }
  if (!direct.length && !pointer.length) return null;
  return { direct, pointer };
})()"#;

async fn extract_array_element_object_ids(
    client: &Arc<CdpClient>,
    session_id: &str,
    array_object_id: &str,
) -> Vec<String> {
    let Ok(props) = client
        .send(
            Some(session_id),
            "Runtime.getProperties",
            serde_json::json!({
                "objectId": array_object_id,
                "ownProperties": true,
            }),
        )
        .await
    else {
        return Vec::new();
    };
    props
        .get("result")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|entry| {
            entry
                .get("name")
                .and_then(Value::as_str)
                .is_some_and(|name| name.chars().all(|c| c.is_ascii_digit()))
        })
        .filter_map(|entry| {
            entry
                .get("value")
                .and_then(|v| v.get("objectId"))
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .collect()
}

async fn has_click_event_listener(
    client: &Arc<CdpClient>,
    session_id: &str,
    object_id: &str,
) -> bool {
    let Ok(resp) = client
        .send(
            Some(session_id),
            "DOMDebugger.getEventListeners",
            serde_json::json!({
                "objectId": object_id,
                "depth": 1,
                "pierce": false,
            }),
        )
        .await
    else {
        return false;
    };
    resp.get("listeners")
        .and_then(Value::as_array)
        .is_some_and(|list| {
            list.iter().any(|l| {
                matches!(
                    l.get("type").and_then(Value::as_str),
                    Some("click" | "mousedown" | "pointerdown")
                )
            })
        })
}

/// The elements the accessibility tree does not describe on its own.
///
/// A file input reads as an ordinary button, and a draggable element
/// without a role has no entry at all, so the tree cannot tell either of
/// them apart. The page knows what they are, so the page is asked.
#[derive(Debug, Default)]
struct DomOnlyElements {
    /// The backend ids of the file inputs.
    file_inputs: HashSet<i64>,
    /// The backend ids of the draggable elements.
    draggables: HashSet<i64>,
}

/// Collect the backend ids of the elements only the page can describe.
async fn collect_dom_only_elements(client: &Arc<CdpClient>, session_id: &str) -> DomOnlyElements {
    const OBJECT_GROUP: &str = "fb-dom-only";
    let mut out = DomOnlyElements::default();
    let Ok(eval) = client
        .send(
            Some(session_id),
            "Runtime.evaluate",
            serde_json::json!({
                "expression": DOM_ONLY_ELEMENTS_SCRIPT,
                "returnByValue": false,
                "objectGroup": OBJECT_GROUP,
            }),
        )
        .await
    else {
        return out;
    };
    let Some(root_object_id) = eval
        .get("result")
        .and_then(|r| r.get("objectId"))
        .and_then(Value::as_str)
        .map(str::to_string)
    else {
        return out;
    };
    let Ok(root_props) = client
        .send(
            Some(session_id),
            "Runtime.getProperties",
            serde_json::json!({
                "objectId": root_object_id,
                "ownProperties": true,
            }),
        )
        .await
    else {
        return out;
    };
    let mut files_id: Option<String> = None;
    let mut draggables_id: Option<String> = None;
    for entry in root_props
        .get("result")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let name = entry.get("name").and_then(Value::as_str);
        let oid = entry
            .get("value")
            .and_then(|v| v.get("objectId"))
            .and_then(Value::as_str)
            .map(str::to_string);
        match name {
            Some("fileInputs") => files_id = oid,
            Some("draggables") => draggables_id = oid,
            _ => {}
        }
    }
    if let Some(oid) = files_id {
        out.file_inputs = backend_ids_of_elements(client, session_id, &oid).await;
    }
    if let Some(oid) = draggables_id {
        out.draggables = backend_ids_of_elements(client, session_id, &oid).await;
    }
    // Release the group unconditionally: every early return inside the
    // helper would otherwise leave V8 remote objects alive until navigation.
    let _ = client
        .send(
            Some(session_id),
            "Runtime.releaseObjectGroup",
            serde_json::json!({ "objectGroup": OBJECT_GROUP }),
        )
        .await;
    out
}

/// The backend ids of the elements an array of DOM objects holds.
async fn backend_ids_of_elements(
    client: &Arc<CdpClient>,
    session_id: &str,
    array_object_id: &str,
) -> HashSet<i64> {
    let object_ids = extract_array_element_object_ids(client, session_id, array_object_id).await;
    stream::iter(object_ids)
        .map(|object_id| {
            let client = client.clone();
            let sid = session_id.to_string();
            async move {
                client
                    .send(
                        Some(&sid),
                        "DOM.describeNode",
                        serde_json::json!({ "objectId": object_id }),
                    )
                    .await
                    .ok()
                    .and_then(|res| {
                        res.get("node")
                            .and_then(|n| n.get("backendNodeId"))
                            .and_then(Value::as_i64)
                    })
            }
        })
        .buffer_unordered(8)
        .filter_map(|b| async move { b })
        .collect()
        .await
}

async fn collect_clickable_non_aria_backends(
    client: &Arc<CdpClient>,
    session_id: &str,
) -> HashSet<i64> {
    let backends = collect_clickable_non_aria_backends_inner(client, session_id).await;
    // Release the group unconditionally: every early return inside the inner
    // helper would otherwise leave V8 remote objects alive until navigation.
    let _ = client
        .send(
            Some(session_id),
            "Runtime.releaseObjectGroup",
            serde_json::json!({ "objectGroup": "fb-clickables" }),
        )
        .await;
    backends
}

async fn collect_clickable_non_aria_backends_inner(
    client: &Arc<CdpClient>,
    session_id: &str,
) -> HashSet<i64> {
    const OBJECT_GROUP: &str = "fb-clickables";
    let Ok(eval) = client
        .send(
            Some(session_id),
            "Runtime.evaluate",
            serde_json::json!({
                "expression": CLICKABLE_NON_ARIA_SCRIPT,
                "returnByValue": false,
                "objectGroup": OBJECT_GROUP,
            }),
        )
        .await
    else {
        return HashSet::new();
    };
    let Some(root_object_id) = eval
        .get("result")
        .and_then(|r| r.get("objectId"))
        .and_then(Value::as_str)
        .map(str::to_string)
    else {
        return HashSet::new();
    };
    let Ok(root_props) = client
        .send(
            Some(session_id),
            "Runtime.getProperties",
            serde_json::json!({
                "objectId": root_object_id,
                "ownProperties": true,
            }),
        )
        .await
    else {
        return HashSet::new();
    };
    let mut direct_arr_id: Option<String> = None;
    let mut pointer_arr_id: Option<String> = None;
    for entry in root_props
        .get("result")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let name = entry.get("name").and_then(Value::as_str);
        let oid = entry
            .get("value")
            .and_then(|v| v.get("objectId"))
            .and_then(Value::as_str)
            .map(str::to_string);
        match name {
            Some("direct") => direct_arr_id = oid,
            Some("pointer") => pointer_arr_id = oid,
            _ => {}
        }
    }

    let mut confirmed_ids = if let Some(ref oid) = direct_arr_id {
        extract_array_element_object_ids(client, session_id, oid).await
    } else {
        Vec::new()
    };

    if let Some(ref oid) = pointer_arr_id {
        let pointer_ids = extract_array_element_object_ids(client, session_id, oid).await;
        if !pointer_ids.is_empty() {
            let verified: Vec<String> = stream::iter(pointer_ids)
                .map(|elem_oid| {
                    let client = client.clone();
                    let sid = session_id.to_string();
                    async move {
                        if has_click_event_listener(&client, &sid, &elem_oid).await {
                            Some(elem_oid)
                        } else {
                            None
                        }
                    }
                })
                .buffer_unordered(8)
                .filter_map(|opt| async move { opt })
                .collect()
                .await;
            confirmed_ids.extend(verified);
        }
    }

    let backends: Vec<i64> = stream::iter(confirmed_ids)
        .map(|object_id| {
            let client = client.clone();
            let sid = session_id.to_string();
            async move {
                client
                    .send(
                        Some(&sid),
                        "DOM.describeNode",
                        serde_json::json!({ "objectId": object_id }),
                    )
                    .await
                    .ok()
                    .and_then(|res| {
                        res.get("node")
                            .and_then(|n| n.get("backendNodeId"))
                            .and_then(Value::as_i64)
                    })
            }
        })
        .buffer_unordered(8)
        .filter_map(|b| async move { b })
        .collect()
        .await;
    backends.into_iter().collect()
}

/// One child frame the walk may read.
#[derive(Debug, Clone)]
struct FrameCandidate {
    frame_id: String,
    /// The session the frame was auto-attached with, when it was.
    session_id: Option<String>,
    url: String,
    /// The owner element, when the frame was found through the accessibility
    /// tree of the page and the owner is therefore already known.
    owner_backend: Option<i64>,
    /// True when the parent frame tree lists the frame, which means the
    /// parent process can read it. A frame the tree leaves out is out of
    /// process, whatever its content is at this moment.
    in_parent_tree: bool,
}

/// What reading one frame produced.
#[derive(Debug)]
enum FrameOutcome {
    /// The frame belongs to this page and its content was read.
    Walked {
        nodes: Vec<accessibility::AXNode>,
        session_id: String,
        out_of_process: bool,
    },
    /// The frame belongs to this page and its content could not be read.
    Failed(String),
    /// The frame belongs to this page and has no content yet.
    Pending,
    /// The frame belongs to this page and had no content when the walk
    /// stopped waiting for it.
    Empty,
    /// The frame belongs to another page.
    NotOurs,
}

/// How long a frame may be seen without content before the walk stops
/// waiting for it and reports it.
///
/// A frame that is loading commits within a moment; a frame that never
/// commits must not make every later tree fetch wait for it.
const PENDING_WAIT_MS: u64 = 2_000;

/// True when a frame tree carries something a reader would see.
///
/// A frame whose document has not started answers with its root and a few
/// structural nodes, none of which carries an accessible name. Requiring a
/// name is what keeps a frame that is still loading from being spliced into
/// the tree as an empty frame.
fn frame_has_content(nodes: &[accessibility::AXNode]) -> bool {
    nodes.iter().any(|node| {
        if node.ignored {
            return false;
        }
        let role = node
            .role
            .as_ref()
            .map(|role| role.as_text().to_string())
            .unwrap_or_default();
        if role.eq_ignore_ascii_case("rootwebarea") {
            return false;
        }
        node.name
            .as_ref()
            .map(|name| !name.as_text().trim().is_empty())
            .unwrap_or(false)
    })
}

/// A frame after its read, with where its content belongs.
struct FetchedFrame {
    idx: usize,
    frame_id: String,
    owner_backend: Option<i64>,
    owner_index: Option<usize>,
    outcome: FrameOutcome,
}

/// The frame a fetched entry belongs to.
fn candidate_frame_id(frame: &FetchedFrame) -> String {
    frame.frame_id.clone()
}

/// CDP-backed browser operations for one flattened page target.
#[derive(Clone)]
pub struct CdpDriver {
    client: Arc<CdpClient>,
    session_id: String,
    /// The child frames the page reported, including the ones its own frame
    /// tree leaves out.
    frames: FrameRegistry,
    /// When each frame was first seen without content.
    pending_since: Arc<std::sync::Mutex<HashMap<String, std::time::Instant>>>,
}

impl CdpDriver {
    pub fn new(client: Arc<CdpClient>, session_id: String, frames: FrameRegistry) -> Self {
        Self {
            client,
            session_id,
            frames,
            pending_since: Arc::new(std::sync::Mutex::new(HashMap::new())),
        }
    }

    pub fn client(&self) -> Arc<CdpClient> {
        self.client.clone()
    }

    pub fn session_id(&self) -> &str {
        &self.session_id
    }

    pub async fn set_resource_policy(&self, policy: ResourcePolicy) -> Result<(), CoreError> {
        network::set_blocked_urls(
            &self.client,
            &self.session_id,
            interceptor::blocked_patterns(policy),
        )
        .await?;
        Ok(())
    }

    pub async fn set_blocklist(&self, patterns: Vec<String>) -> Result<(), CoreError> {
        network::set_blocked_urls(&self.client, &self.session_id, patterns).await?;
        Ok(())
    }

    pub async fn evaluate(&self, expression: &str) -> Result<Value, CoreError> {
        let r = runtime::evaluate(&self.client, &self.session_id, expression).await?;
        if let Some(details) = r.exception_details {
            return Err(CoreError::EvaluationFailed(details.to_string()));
        }
        Ok(r.result.value.unwrap_or(Value::Null))
    }

    /// Like [`Self::evaluate`], but resolves a returned promise first.
    pub async fn evaluate_awaiting_promise(&self, expression: &str) -> Result<Value, CoreError> {
        let r =
            runtime::evaluate_awaiting_promise(&self.client, &self.session_id, expression).await?;
        if let Some(details) = r.exception_details {
            return Err(CoreError::EvaluationFailed(details.to_string()));
        }
        Ok(r.result.value.unwrap_or(Value::Null))
    }

    pub async fn get_full_ax_tree(&self) -> Result<Vec<accessibility::AXNode>, CoreError> {
        Ok(self.get_full_ax_tree_with_sessions().await?.nodes)
    }

    /// Fetch the main AX tree and splice the child frames into it.
    ///
    /// A child frame is read from the parent session when the parent can read
    /// it, and from the frame's own session when it cannot. The parent frame
    /// tree is not the list of frames: it leaves out every out-of-process
    /// frame, so the frames the page reported are the source of truth.
    pub async fn get_full_ax_tree_with_sessions(&self) -> Result<AxTree, CoreError> {
        let (main_res, clickable_backends, dom_only, frame_res) = tokio::join!(
            accessibility::get_full_ax_tree(&self.client, &self.session_id),
            collect_clickable_non_aria_backends(&self.client, &self.session_id),
            collect_dom_only_elements(&self.client, &self.session_id),
            page::get_frame_tree(&self.client, &self.session_id)
        );
        let mut all_nodes = main_res?.nodes;
        if !clickable_backends.is_empty() {
            for node in &mut all_nodes {
                if node
                    .backend_node_id
                    .is_some_and(|id| clickable_backends.contains(&id))
                {
                    let props = node.properties.get_or_insert_with(Vec::new);
                    if !props.iter().any(|p| p.name == "clickable") {
                        props.push(accessibility::AXProperty {
                            name: "clickable".to_string(),
                            value: Some(accessibility::AXValue {
                                type_: Some("boolean".to_string()),
                                value: Some(Value::Bool(true)),
                            }),
                        });
                    }
                }
            }
        }
        // A file input reads as an ordinary button in the tree, and a
        // draggable element without a role has no entry at all. The page
        // knows what they are, so the nodes are marked with what the page
        // reported.
        for node in &mut all_nodes {
            let Some(backend) = node.backend_node_id else {
                continue;
            };
            let mark = |name: &str, props: &mut Option<Vec<accessibility::AXProperty>>| {
                let props = props.get_or_insert_with(Vec::new);
                if !props.iter().any(|p| p.name == name) {
                    props.push(accessibility::AXProperty {
                        name: name.to_string(),
                        value: Some(accessibility::AXValue {
                            type_: Some("boolean".to_string()),
                            value: Some(Value::Bool(true)),
                        }),
                    });
                }
            };
            if dom_only.file_inputs.contains(&backend) {
                mark("fileInput", &mut node.properties);
            }
            if dom_only.draggables.contains(&backend) {
                mark("draggable", &mut node.properties);
            }
        }
        let mut node_sessions: HashMap<String, FrameSession> = HashMap::new();
        let mut frames = FrameWalk::default();

        // The candidate frames, in the order they were reported. The parent
        // frame tree comes first because it is already in document order; the
        // frames the page reported that the tree left out follow it.
        let mut candidates: Vec<FrameCandidate> = Vec::new();
        if let Ok(ft) = frame_res {
            for frame in collect_child_frames(&ft.frame_tree) {
                candidates.push(FrameCandidate {
                    frame_id: frame.id,
                    session_id: None,
                    url: frame.url,
                    owner_backend: None,
                    in_parent_tree: true,
                });
            }
        }
        for entry in self.frames.frames() {
            if candidates.iter().any(|c| c.frame_id == entry.frame_id) {
                continue;
            }
            candidates.push(FrameCandidate {
                frame_id: entry.frame_id,
                session_id: entry.session_id,
                url: entry.url,
                owner_backend: None,
                in_parent_tree: false,
            });
        }
        // A registry that missed an event still finds the frame through the
        // target list: an out-of-process frame is a target of type iframe
        // whose id is the frame id.
        let cached_targets: OnceCell<Option<Vec<target::TargetInfo>>> = OnceCell::new();
        if let Some(targets) = cached_targets
            .get_or_init(|| async {
                target::get_targets(&self.client)
                    .await
                    .ok()
                    .map(|r| r.target_infos)
            })
            .await
        {
            for info in targets.iter().filter(|t| t.kind == "iframe") {
                if candidates.iter().any(|c| c.frame_id == info.target_id) {
                    continue;
                }
                candidates.push(FrameCandidate {
                    frame_id: info.target_id.clone(),
                    session_id: None,
                    url: info.url.clone(),
                    owner_backend: None,
                    in_parent_tree: false,
                });
            }
        }
        // The accessibility tree of the page names every iframe element, and
        // an iframe element names the frame it owns. This is the source that
        // does not depend on an event having arrived or a target existing
        // yet, so a frame the page has attached but not committed is still
        // found.
        let iframe_backends: Vec<i64> = all_nodes
            .iter()
            .filter(|node| {
                node.role
                    .as_ref()
                    .map(|role| role.as_text().eq_ignore_ascii_case("iframe"))
                    .unwrap_or(false)
            })
            .filter_map(|node| node.backend_node_id)
            .collect();
        let described =
            futures_util::future::join_all(iframe_backends.into_iter().map(|backend| {
                let client = self.client.clone();
                let session_id = self.session_id.clone();
                async move {
                    let frame_id = dom::describe_node_by_backend(&client, &session_id, backend)
                        .await
                        .ok()
                        .and_then(|response| response.node.frame_id);
                    (backend, frame_id)
                }
            }))
            .await;
        for (backend, frame_id) in described {
            let Some(frame_id) = frame_id else {
                continue;
            };
            if candidates.iter().any(|c| c.frame_id == frame_id) {
                continue;
            }
            candidates.push(FrameCandidate {
                frame_id,
                session_id: None,
                url: String::new(),
                owner_backend: Some(backend),
                in_parent_tree: false,
            });
        }
        if candidates.is_empty() {
            return Ok(AxTree {
                nodes: all_nodes,
                node_sessions,
                frames,
            });
        }

        // Ownership is decided before the cap is applied.
        //
        // The candidates come from four sources, and two of them are not
        // scoped to this page: the target list names every iframe target in
        // the browser, and the registry keeps what the events reported,
        // including a frame of a page this session left. A frame of another
        // page is not content of this page, so it must not consume the budget
        // of the frames that are: a page with eight frames of its own used to
        // read nothing when thirty-two foreign frames came first.
        // The answers are collected in candidate order, because the decision
        // pairs each candidate with its own answer.
        let owner_requests: Vec<(String, Option<i64>)> = candidates
            .iter()
            .map(|candidate| (candidate.frame_id.clone(), candidate.owner_backend))
            .collect();
        let answers: Vec<OwnerAnswer> = stream::iter(owner_requests)
            .map(|(frame_id, known)| async move {
                if let Some(owner) = known {
                    return OwnerAnswer::Named(Some(owner));
                }
                match dom::get_frame_owner(&self.client, &self.session_id, &frame_id).await {
                    Ok(response) => OwnerAnswer::Named(response.backend_node_id),
                    Err(_) => OwnerAnswer::Unknown,
                }
            })
            .buffered(MAX_OWNER_CONCURRENCY)
            .collect()
            .await;

        // Cap the walk so an ad-heavy page cannot stall a navigation, and say
        // how many frames of this page the cap left out. The whole decision is
        // one pure function, so the tests exercise the code the driver runs.
        const MAX_FRAME_CONCURRENCY: usize = 4;
        let candidate_id_list: Vec<String> = candidates
            .iter()
            .map(|candidate| candidate.frame_id.clone())
            .collect();
        let (walkable, skipped) = plan_frame_walk(candidates, answers);
        frames.skipped = skipped;
        // A candidate the cap left out was counted here, so the second pass
        // must not read it again and count it a second time.
        let walkable_ids: std::collections::HashSet<String> = walkable
            .iter()
            .map(|candidate| candidate.frame_id.clone())
            .collect();
        let skipped_ids: Vec<String> = candidate_id_list
            .into_iter()
            .filter(|id| !walkable_ids.contains(id))
            .collect();
        let mut fetched: Vec<FetchedFrame> = stream::iter(walkable.into_iter().enumerate())
            .map(|(idx, candidate)| async move {
                let (owner_backend, outcome) = self.fetch_frame(&candidate).await;
                FetchedFrame {
                    idx,
                    frame_id: candidate.frame_id.clone(),
                    owner_backend,
                    owner_index: None,
                    outcome,
                }
            })
            .buffer_unordered(MAX_FRAME_CONCURRENCY)
            .collect()
            .await;

        // The position of every owner is read before the first splice, so the
        // order is the document order of the parent tree and not the order
        // the frame calls happened to finish in.
        //
        // A frame that was still loading when the walk started has no owner
        // yet: the owner is asked for again now that the frame has been read.
        for frame in &mut fetched {
            if frame.owner_backend.is_none() && matches!(frame.outcome, FrameOutcome::Walked { .. })
            {
                frame.owner_backend = dom::get_frame_owner(
                    &self.client,
                    &self.session_id,
                    &candidate_frame_id(frame),
                )
                .await
                .ok()
                .and_then(|response| response.backend_node_id);
            }
            frame.owner_index = frame.owner_backend.and_then(|owner| {
                all_nodes
                    .iter()
                    .position(|node| node.backend_node_id == Some(owner) && !node.ignored)
                    .or_else(|| {
                        all_nodes
                            .iter()
                            .position(|node| node.backend_node_id == Some(owner))
                    })
            });
        }
        fetched.sort_by_key(|f| (f.owner_index.unwrap_or(usize::MAX), f.idx));

        // The frames that were read, with the session they were read from and
        // the prefix their nodes carry, so a frame nested inside one of them
        // can be read and spliced into the right block.
        let mut walked_sessions: Vec<(String, String, String)> = Vec::new();
        // The frames the main walk reported: read, or counted as missing. A
        // frame it could not name an owner for is not reported here, because
        // the second pass may still find it inside a frame of this page.
        let mut reported: std::collections::HashSet<String> = std::collections::HashSet::new();

        for frame in fetched {
            let frame_id = frame.frame_id.clone();
            let (nodes, session_id, out_of_process) = match frame.outcome {
                FrameOutcome::Walked {
                    nodes,
                    session_id,
                    out_of_process,
                } => {
                    reported.insert(frame_id.clone());
                    (nodes, session_id, out_of_process)
                }
                FrameOutcome::Failed(reason) => {
                    reported.insert(frame_id.clone());
                    frames.failed = frames.failed.saturating_add(1);
                    tracing::warn!(target: "flashbrowse_core::driver", reason, "a child frame could not be read");
                    continue;
                }
                FrameOutcome::Pending => {
                    reported.insert(frame_id.clone());
                    frames.pending = frames.pending.saturating_add(1);
                    continue;
                }
                FrameOutcome::Empty => {
                    reported.insert(frame_id.clone());
                    frames.empty = frames.empty.saturating_add(1);
                    continue;
                }
                // The main session could not name its owner, which is what a
                // frame inside another frame looks like from here. The second
                // pass decides; dropping it here would leave it uncounted.
                FrameOutcome::NotOurs => continue,
            };
            frames.walked = frames.walked.saturating_add(1);
            if nodes.is_empty() {
                continue;
            }
            let prefix = format!("f{}:", frame.idx.saturating_add(1));
            // Every child frame is recorded, not only the out-of-process ones.
            // An in-process cross-origin frame cannot walk its own frame chain
            // from inside the page, so its owner offset has to come from here.
            let fs = FrameSession {
                session_id: session_id.clone(),
                owner_backend: frame.owner_backend,
                out_of_process,
            };
            walked_sessions.push((frame.frame_id.clone(), session_id, prefix.clone()));
            for n in &nodes {
                node_sessions.insert(format!("{prefix}{}", n.node_id), fs.clone());
            }
            splice_frame_nodes(&mut all_nodes, nodes, &prefix, frame.owner_backend);
        }

        // Second pass: the frames of this page that live inside a frame of
        // this page.
        //
        // Their content is read and spliced under the element that owns them,
        // in document order, so no visible text of the page is dropped. They
        // carry no action id: an action inside such a frame needs the offset
        // of the frame it lives in composed with its own, and until that is
        // composed a click would land somewhere else and be reported as a
        // success. A frame that is read and named is better than one that is
        // read and then missed.
        //
        // The frames of another page cannot reach this list: a nested frame is
        // named by the frame tree of the frame it lives in, and that tree
        // belongs to a frame of this page. The earlier version looked at every
        // candidate the main session could not name an owner for, and a page
        // with many foreign frames in that list spent the whole budget on
        // them and never reached its own nested frames.
        let mut seen: std::collections::HashSet<String> = reported;
        seen.extend(skipped_ids);
        let mut stack: Vec<(String, String, Vec<NestedFrame>)> = Vec::new();
        for (_frame_id, session_id, prefix) in &walked_sessions {
            let Ok(tree) = page::get_frame_tree(&self.client, session_id).await else {
                continue;
            };
            stack.push((
                session_id.clone(),
                prefix.clone(),
                nested_frames(&tree.frame_tree),
            ));
        }
        let mut nested_read = 0usize;
        while let Some((parent_session, parent_prefix, children)) = stack.pop() {
            for child in children {
                let frame_id = child.id.clone();
                // A frame the main walk already reported was read or counted
                // there, so only a frame this page has not seen is nested.
                if !seen.insert(frame_id.clone()) {
                    continue;
                }
                if nested_read >= MAX_CHILD_FRAMES {
                    // The same cap the top-level walk uses: a page that nests
                    // hundreds of frames must not stall a navigation, and the
                    // note says how many the cap left out.
                    frames.skipped = frames.skipped.saturating_add(1);
                    continue;
                }
                let outcome = self.read_nested_frame(&frame_id, &parent_session).await;
                let (mut nodes, session_id, out_of_process) = match outcome {
                    FrameOutcome::Walked {
                        nodes,
                        session_id,
                        out_of_process,
                    } => (nodes, session_id, out_of_process),
                    FrameOutcome::Failed(reason) => {
                        frames.failed = frames.failed.saturating_add(1);
                        tracing::warn!(target: "flashbrowse_core::driver", frame = %frame_id, reason, "a frame inside another frame could not be read");
                        continue;
                    }
                    FrameOutcome::Pending => {
                        frames.pending = frames.pending.saturating_add(1);
                        continue;
                    }
                    FrameOutcome::Empty => {
                        frames.empty = frames.empty.saturating_add(1);
                        continue;
                    }
                    FrameOutcome::NotOurs => {
                        // The frame tree of a frame of this page named it, so it
                        // belongs to this page and nothing read it. Without a
                        // count the caller sees an empty iframe and no reason.
                        frames.failed = frames.failed.saturating_add(1);
                        continue;
                    }
                };
                if nodes.is_empty() {
                    // Nothing was spliced, so the frame is not in the tree
                    // and the note has to count it.
                    frames.empty = frames.empty.saturating_add(1);
                    continue;
                }
                nested_read = nested_read.saturating_add(1);
                frames.nested = frames.nested.saturating_add(1);
                // The element that owns this frame lives in the document of
                // the frame it lives in, so that session names the owner and
                // the splice is scoped to that block: backend node ids are
                // per session.
                let owner_backend = dom::get_frame_owner(&self.client, &parent_session, &frame_id)
                    .await
                    .ok()
                    .and_then(|response| response.backend_node_id);
                let prefix = format!("{parent_prefix}n{nested_read}:");
                let fs = FrameSession {
                    session_id: session_id.clone(),
                    owner_backend: None,
                    out_of_process,
                };
                for node in &nodes {
                    node_sessions.insert(format!("{prefix}{}", node.node_id), fs.clone());
                }
                mark_nested_frame_nodes(&mut nodes);
                splice_frame_nodes_within(
                    &mut all_nodes,
                    nodes,
                    &prefix,
                    owner_backend,
                    Some(&parent_prefix),
                );
                // The frames inside this one are read the same way, and the
                // frame tree of the parent already names them.
                stack.push((session_id, prefix, child.children));
            }
        }

        Ok(AxTree {
            nodes: all_nodes,
            node_sessions,
            frames,
        })
    }

    /// Read one child frame and decide where its content came from.
    ///
    /// The owner decides whether the frame belongs to this page: a frame of
    /// another page has no owner here, and is dropped without being counted.
    async fn fetch_frame(&self, candidate: &FrameCandidate) -> (Option<i64>, FrameOutcome) {
        // A frame found through the accessibility tree of the page already
        // comes with its owner, and a frame the parent frame tree lists
        // belongs to this page by construction. Every other frame has to
        // prove it: a frame of another page has no owner here, and is dropped
        // without being counted.
        let owner_backend = match candidate.owner_backend {
            Some(owner) => Some(owner),
            None => match dom::get_frame_owner(&self.client, &self.session_id, &candidate.frame_id)
                .await
            {
                Ok(response) => response.backend_node_id,
                // The frame tree lists it, so it is ours even when the owner
                // cannot be resolved yet.
                Err(_) if candidate.in_parent_tree => None,
                Err(_) => return (None, FrameOutcome::NotOurs),
            },
        };
        if owner_backend.is_none() && !candidate.in_parent_tree {
            return (None, FrameOutcome::NotOurs);
        }

        // A session the frame was auto-attached with is the one to read from.
        if let Some(session_id) = candidate.session_id.as_deref() {
            let outcome = self.read_from_session(session_id, true).await;
            return (owner_backend, outcome);
        }

        // A frame the parent frame tree lists is in process, and the parent
        // session reads it. An empty answer is only the frame's real content
        // when the frame is not still loading, so an empty answer falls
        // through to the out-of-process path below.
        if candidate.in_parent_tree {
            if let Ok(response) = accessibility::get_full_ax_tree_for_frame(
                &self.client,
                &self.session_id,
                &candidate.frame_id,
            )
            .await
            {
                if frame_has_content(&response.nodes) {
                    self.clear_pending(&candidate.frame_id);
                    return (
                        owner_backend,
                        FrameOutcome::Walked {
                            nodes: response.nodes,
                            session_id: self.session_id.clone(),
                            out_of_process: false,
                        },
                    );
                }
            }
        }

        // Out of process, or still loading. A session the frame was attached
        // with is read directly.
        if let Some(session_id) = self
            .frames
            .frames()
            .into_iter()
            .find(|entry| entry.frame_id == candidate.frame_id)
            .and_then(|entry| entry.session_id)
        {
            let outcome = self.read_from_session(&session_id, true).await;
            return (owner_backend, self.judge(&candidate.frame_id, outcome));
        }
        let targets = target::get_targets(&self.client)
            .await
            .ok()
            .map(|response| response.target_infos);
        let matched = targets.as_ref().and_then(|infos| {
            infos
                .iter()
                .find(|t| t.kind == "iframe" && t.target_id == candidate.frame_id)
                .or_else(|| {
                    if candidate.url.is_empty() || candidate.url == "about:blank" {
                        None
                    } else {
                        infos
                            .iter()
                            .find(|t| t.kind == "iframe" && t.url == candidate.url)
                    }
                })
                .cloned()
        });
        let Some(target_info) = matched else {
            // Nothing to read and no session of its own: the frame is either
            // still loading or empty. The walk waits a bounded number of
            // times, and then says the frame is empty, so a frame that never
            // loads is never left out in silence.
            return (owner_backend, self.pending_or_empty(&candidate.frame_id));
        };
        let attached = match target::attach_to_target(&self.client, &target_info.target_id).await {
            Ok(attached) => attached,
            Err(error) => {
                return (
                    owner_backend,
                    FrameOutcome::Failed(format!("attach failed: {error}")),
                )
            }
        };
        let session_id = attached.session_id;
        self.frames.record_session(&candidate.frame_id, &session_id);
        let outcome = self.read_from_session(&session_id, true).await;
        (owner_backend, self.judge(&candidate.frame_id, outcome))
    }

    /// Read the content of a frame that lives inside another frame.
    ///
    /// The main session cannot name the owner of such a frame, so the owner
    /// is not resolved here: the content is all this pass needs, because a
    /// frame inside another frame carries no action id.
    async fn read_nested_frame(&self, frame_id: &str, parent_session: &str) -> FrameOutcome {
        // A session the frame was attached with is the one to read from.
        if let Some(session_id) = self
            .frames
            .frames()
            .into_iter()
            .find(|entry| entry.frame_id == frame_id)
            .and_then(|entry| entry.session_id)
        {
            let outcome = self.read_from_session(&session_id, true).await;
            return self.judge(frame_id, outcome);
        }
        // In process: the session of the frame it lives in reads it.
        if let Ok(response) =
            accessibility::get_full_ax_tree_for_frame(&self.client, parent_session, frame_id).await
        {
            if frame_has_content(&response.nodes) {
                self.clear_pending(frame_id);
                return FrameOutcome::Walked {
                    nodes: response.nodes,
                    session_id: parent_session.to_string(),
                    out_of_process: false,
                };
            }
        }
        // Out of process without a session yet: the target list names it.
        let matched = target::get_targets(&self.client)
            .await
            .ok()
            .map(|response| response.target_infos)
            .and_then(|infos| {
                infos
                    .into_iter()
                    .find(|info| info.kind == "iframe" && info.target_id == frame_id)
            });
        let Some(target_info) = matched else {
            // Nothing to read and no session of its own: the frame is either
            // still loading or empty, and the walk says which.
            return self.pending_or_empty(frame_id);
        };
        let attached = match target::attach_to_target(&self.client, &target_info.target_id).await {
            Ok(attached) => attached,
            Err(error) => return FrameOutcome::Failed(format!("attach failed: {error}")),
        };
        let session_id = attached.session_id;
        self.frames.record_session(frame_id, &session_id);
        let outcome = self.read_from_session(&session_id, true).await;
        self.judge(frame_id, outcome)
    }

    /// Decide what a read from a frame's own session means.
    ///
    /// A frame whose document has not started answers with its root and
    /// nothing else. That is not an empty frame, it is a frame that is still
    /// loading, so it waits for a bounded number of polls and is then
    /// reported instead of being left out in silence.
    fn judge(&self, frame_id: &str, outcome: FrameOutcome) -> FrameOutcome {
        match outcome {
            FrameOutcome::Walked {
                nodes,
                session_id,
                out_of_process,
            } => {
                if frame_has_content(&nodes) {
                    self.clear_pending(frame_id);
                    FrameOutcome::Walked {
                        nodes,
                        session_id,
                        out_of_process,
                    }
                } else {
                    self.pending_or_empty(frame_id)
                }
            }
            other => other,
        }
    }

    /// Wait for a frame, or report it once the wait is spent.
    ///
    /// The report does not claim an error: the frame simply has no content,
    /// and the tree says so.
    fn pending_or_empty(&self, frame_id: &str) -> FrameOutcome {
        if self.note_pending(frame_id) {
            FrameOutcome::Pending
        } else {
            FrameOutcome::Empty
        }
    }

    /// Note that a frame was seen without content.
    ///
    /// True while the walk should keep waiting for it.
    fn note_pending(&self, frame_id: &str) -> bool {
        let Ok(mut since) = self.pending_since.lock() else {
            return false;
        };
        let first = since
            .entry(frame_id.to_string())
            .or_insert_with(std::time::Instant::now);
        first.elapsed() < std::time::Duration::from_millis(PENDING_WAIT_MS)
    }

    /// Forget that a frame was waiting for content.
    fn clear_pending(&self, frame_id: &str) {
        if let Ok(mut since) = self.pending_since.lock() {
            since.remove(frame_id);
        }
    }

    /// Read the tree of a frame from its own session.
    ///
    /// The domains are enabled once per session: the accessibility domain is
    /// what answers the tree, and the DOM domain is what resolves a box for
    /// an action inside the frame.
    async fn read_from_session(&self, session_id: &str, out_of_process: bool) -> FrameOutcome {
        if !self.frames.is_prepared(session_id) {
            for domain in ["Accessibility.enable", "DOM.enable"] {
                if let Err(error) = self
                    .client
                    .send(Some(session_id), domain, serde_json::json!({}))
                    .await
                {
                    return FrameOutcome::Failed(format!("{domain} failed: {error}"));
                }
            }
            self.frames.mark_prepared(session_id);
        }
        match accessibility::get_full_ax_tree(&self.client, session_id).await {
            Ok(response) => FrameOutcome::Walked {
                nodes: response.nodes,
                session_id: session_id.to_string(),
                out_of_process,
            },
            Err(error) => FrameOutcome::Failed(format!("the accessibility tree failed: {error}")),
        }
    }

    pub async fn capture_screenshot(&self, full_page: bool) -> Result<String, CoreError> {
        let resp = page::capture_screenshot(&self.client, &self.session_id, full_page).await?;
        Ok(resp.data)
    }

    pub async fn capture_screenshot_clipped(
        &self,
        full_page: bool,
        clip: Option<page::Viewport>,
    ) -> Result<String, CoreError> {
        let resp =
            page::capture_screenshot_clipped(&self.client, &self.session_id, full_page, clip)
                .await?;
        Ok(resp.data)
    }
}

fn collect_child_frames(root: &page::FrameTree) -> Vec<page::FrameInfo> {
    let mut out = Vec::new();
    let mut stack: Vec<&page::FrameTree> = root.child_frames.iter().rev().collect();
    while let Some(ft) = stack.pop() {
        out.push(ft.frame.clone());
        for child in ft.child_frames.iter().rev() {
            stack.push(child);
        }
    }
    out
}

/// A frame of a frame tree, with the frames inside it.
struct NestedFrame {
    id: String,
    children: Vec<NestedFrame>,
}

/// The frames under a frame tree node, as owned values.
fn nested_frames(tree: &page::FrameTree) -> Vec<NestedFrame> {
    tree.child_frames
        .iter()
        .map(|child| NestedFrame {
            id: child.frame.id.clone(),
            children: nested_frames(child),
        })
        .collect()
}

/// Mark every node of a frame that lives inside another frame.
///
/// The compressor gives no action id to a marked node: an action inside such a
/// frame needs the offset of the frame it lives in composed with its own, and
/// until that is composed an action would be a silent wrong result.
fn mark_nested_frame_nodes(nodes: &mut [accessibility::AXNode]) {
    for node in nodes {
        let props = node.properties.get_or_insert_with(Vec::new);
        if !props.iter().any(|property| property.name == "nestedFrame") {
            props.push(accessibility::AXProperty {
                name: "nestedFrame".to_string(),
                value: Some(accessibility::AXValue {
                    type_: Some("boolean".to_string()),
                    value: Some(Value::Bool(true)),
                }),
            });
        }
    }
}

/// Prefix a child frame's `nodeId`/`childIds` and splice its content under the
/// matching `<iframe>` owner node in `parent_nodes`.
pub(crate) fn splice_frame_nodes(
    parent_nodes: &mut Vec<accessibility::AXNode>,
    child_nodes: Vec<accessibility::AXNode>,
    prefix: &str,
    owner_backend: Option<i64>,
) {
    splice_frame_nodes_within(parent_nodes, child_nodes, prefix, owner_backend, None);
}

/// The same splice, scoped to the nodes of one frame.
///
/// `within` is the prefix of the frame the owner element lives in. Backend
/// node ids are per session, so a frame nested inside another frame has to
/// look for its owner among the nodes of that frame only: a search across the
/// whole tree could match an element of another document that happens to
/// carry the same id.
pub(crate) fn splice_frame_nodes_within(
    parent_nodes: &mut Vec<accessibility::AXNode>,
    mut child_nodes: Vec<accessibility::AXNode>,
    prefix: &str,
    owner_backend: Option<i64>,
    within: Option<&str>,
) {
    if child_nodes.is_empty() {
        return;
    }
    let mut referenced: HashSet<String> = HashSet::new();
    for n in &mut child_nodes {
        n.node_id = format!("{prefix}{}", n.node_id);
        for cid in &mut n.child_ids {
            *cid = format!("{prefix}{cid}");
            referenced.insert(cid.clone());
        }
    }

    let in_scope = |node: &accessibility::AXNode| match within {
        Some(scope) => node.node_id.starts_with(scope),
        None => true,
    };
    let has_owner = owner_backend.is_some_and(|owner_id| {
        parent_nodes
            .iter()
            .any(|n| in_scope(n) && n.backend_node_id == Some(owner_id))
    });

    // Collect the child frame's top-level content ids (children of its RootWebArea).
    let mut root_children: Vec<String> = Vec::new();
    for n in &mut child_nodes {
        if !referenced.contains(&n.node_id) {
            let role = n
                .role
                .as_ref()
                .map(|r| r.as_text().trim().to_ascii_lowercase())
                .unwrap_or_default();
            if role == "rootwebarea" {
                if has_owner {
                    // Drain child_ids so `parent_of` points to the parent `Iframe`
                    // node rather than this suppressed RootWebArea shell.
                    root_children.append(&mut n.child_ids);
                } else {
                    root_children.extend(n.child_ids.iter().cloned());
                }
                // Suppress the child RootWebArea shell so its <title> is not
                // emitted as duplicate text in the parent tree.
                n.ignored = true;
            } else {
                root_children.push(n.node_id.clone());
            }
        }
    }

    if let Some(owner_id) = owner_backend {
        // The accessibility tree can carry an ignored twin of the owner
        // element. The children belong under the node the tree renders, so
        // the rendered one is preferred.
        let rendered = parent_nodes
            .iter()
            .position(|n| in_scope(n) && n.backend_node_id == Some(owner_id) && !n.ignored);
        let any = parent_nodes
            .iter()
            .position(|n| in_scope(n) && n.backend_node_id == Some(owner_id));
        if let Some(index) = rendered.or(any) {
            if let Some(owner) = parent_nodes.get_mut(index) {
                owner.child_ids.extend(root_children);
            }
        }
    }
    parent_nodes.extend(child_nodes);
}

#[cfg(test)]
mod tests {
    use super::splice_frame_nodes;
    use flashbrowse_cdp::protocol::accessibility::{AXNode, AXValue};

    fn ax(id: &str, role: &str, name: &str, backend: Option<i64>, children: &[&str]) -> AXNode {
        AXNode {
            node_id: id.to_string(),
            ignored: false,
            role: Some(AXValue {
                type_: Some("role".to_string()),
                value: Some(serde_json::Value::String(role.to_string())),
            }),
            name: Some(AXValue {
                type_: Some("computedString".to_string()),
                value: Some(serde_json::Value::String(name.to_string())),
            }),
            value: None,
            backend_node_id: backend,
            child_ids: children.iter().map(|s| s.to_string()).collect(),
            ignored_reasons: None,
            properties: None,
        }
    }

    #[test]
    fn splices_child_frame_under_iframe_owner_in_document_order() {
        let mut parent = vec![
            ax("1", "RootWebArea", "Parent", Some(1), &["2", "3", "4"]),
            ax("2", "StaticText", "Before", Some(2), &[]),
            ax("3", "Iframe", "Inner", Some(14), &[]),
            ax("4", "StaticText", "After", Some(4), &[]),
        ];
        let child = vec![
            ax("1", "RootWebArea", "ChildTitle", Some(1), &["2", "3"]),
            ax("2", "StaticText", "Inside frame", Some(20), &[]),
            ax("3", "button", "Frame btn", Some(21), &[]),
        ];
        splice_frame_nodes(&mut parent, child, "f1:", Some(14));

        let (out, map) = crate::tree::compress(&parent);
        let rendered = crate::tree::render("Parent", "https://x", &out);
        let before_pos = rendered.find("Before").unwrap();
        let inside_pos = rendered.find("Inside frame").unwrap();
        let btn_pos = rendered.find("[1] Button: \"Frame btn\"").unwrap();
        let after_pos = rendered.find("After").unwrap();
        assert!(before_pos < inside_pos && inside_pos < btn_pos && btn_pos < after_pos);
        assert_eq!(map.get(&1), Some(&21));
        // Child nodes spliced under `Iframe` (depth 1) must have depth 2.
        let inside_node = out.iter().find(|n| n.name == "Inside frame").unwrap();
        assert_eq!(inside_node.depth, 2);
    }

    #[test]
    fn splices_multiple_frames_in_document_order_after_index_sort() {
        let mut parent = vec![
            ax("1", "RootWebArea", "Parent", Some(1), &["2", "3"]),
            ax("2", "Iframe", "Frame1", Some(14), &[]),
            ax("3", "Iframe", "Frame2", Some(15), &[]),
        ];
        // Simulate frame 2 finishing before frame 1, then sorted by idx.
        let mut fetched = vec![
            (
                1usize,
                Some(15i64),
                vec![
                    ax("1", "RootWebArea", "F2", Some(1), &["2"]),
                    ax("2", "StaticText", "Second Frame", Some(30), &[]),
                ],
            ),
            (
                0usize,
                Some(14i64),
                vec![
                    ax("1", "RootWebArea", "F1", Some(1), &["2"]),
                    ax("2", "StaticText", "First Frame", Some(20), &[]),
                ],
            ),
        ];
        fetched.sort_by_key(|(idx, _, _)| *idx);
        for (idx, owner_backend, child_nodes) in fetched {
            splice_frame_nodes(
                &mut parent,
                child_nodes,
                &format!("f{}:", idx + 1),
                owner_backend,
            );
        }
        let (out, _) = crate::tree::compress(&parent);
        let rendered = crate::tree::render("Parent", "https://x", &out);
        let first = rendered.find("First Frame").unwrap();
        let second = rendered.find("Second Frame").unwrap();
        assert!(first < second, "{rendered}");
    }
}
