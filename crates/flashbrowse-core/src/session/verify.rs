//! Read-only verification of what a page currently shows.
//!
//! A verification call answers questions about the page without touching it:
//! no focus, no typing, no scrolling, and no tree in the answer. It reads the
//! page once per call, so a tree the caller holds from an earlier moment
//! cannot produce a pass that the page no longer supports, and a call with
//! many checks costs one page read rather than one per check.
//!
//! Three checks are supported:
//!
//! * `visible` resolves a target to exactly one element and reports whether
//!   that element is rendered. An ambiguous target is an error, never a
//!   silent "no".
//! * `text_visible` searches the visible text of a freshly read tree and
//!   reports the match count and the first matching line. Text the page hides
//!   is not in the tree, so it never counts.
//! * `value` resolves a target and reads the live value of the element,
//!   then compares it with the expectation.
//!
//! A selector is searched in the main document and in every frame session the
//! freshly read tree knows, so it reaches the same ground the tree covers: a
//! selector that only matches inside a cross-site frame used to report that
//! no element matched, while an action id and a role with a name found it. A
//! selector that matches more than one element is an error; a selector that
//! matches none is a failed check, not an error.

use std::collections::HashMap;

use serde::Deserialize;
use serde_json::Value;

use crate::driver::{BrowserDriver, FrameSession};
use crate::tree::{compress, ActionMap, SemanticNode};

use super::targeting::{role_name_candidates, Target};
use super::{BidiSession, CdpSession, CoreError, EngineSession, SessionBackend};

/// What a check asks about.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum VerifyKind {
    /// Is the target element rendered?
    Visible,
    /// Does the visible text contain the given text or pattern?
    TextVisible,
    /// Does the target element hold the expected value?
    Value,
}

impl VerifyKind {
    /// The name of the kind, as it appears in a report.
    pub fn as_str(self) -> &'static str {
        match self {
            VerifyKind::Visible => "visible",
            VerifyKind::TextVisible => "text_visible",
            VerifyKind::Value => "value",
        }
    }
}

/// What a value check expects of the live value.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum ValueExpect {
    /// The value is exactly this text.
    Equals(String),
    /// The value contains this text.
    Contains(String),
    /// The value is not empty.
    NonEmpty,
    /// The value matches this regular expression.
    Regex(String),
}

/// One check.
#[derive(Debug, Clone)]
pub struct VerifyCheck {
    /// What the check asks about.
    pub kind: VerifyKind,
    /// The element the check is about, for the kinds that need one.
    pub target: Option<Target>,
    /// The text or pattern to look for, for `text_visible`.
    pub text: Option<String>,
    /// True when `text` is a regular expression.
    pub regex: bool,
    /// The expectation, for `value`.
    pub expect: Option<ValueExpect>,
}

impl VerifyCheck {
    /// A check about a rendered element.
    pub fn visible(target: Target) -> Self {
        Self {
            kind: VerifyKind::Visible,
            target: Some(target),
            text: None,
            regex: false,
            expect: None,
        }
    }

    /// A check about the visible text of the page.
    pub fn text_visible(text: impl Into<String>, regex: bool) -> Self {
        Self {
            kind: VerifyKind::TextVisible,
            target: None,
            text: Some(text.into()),
            regex,
            expect: None,
        }
    }

    /// A check about the live value of an element.
    pub fn value(target: Target, expect: ValueExpect) -> Self {
        Self {
            kind: VerifyKind::Value,
            target: Some(target),
            text: None,
            regex: false,
            expect: Some(expect),
        }
    }
}

/// The verdict of one check.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct CheckOutcome {
    /// What the check asked about.
    pub kind: VerifyKind,
    /// True when the check passed.
    pub ok: bool,
    /// A readable explanation of the verdict.
    pub detail: String,
    /// Whether the element is inside the visible viewport, when known.
    pub in_viewport: Option<bool>,
    /// How many lines matched, for `text_visible`.
    pub match_count: Option<usize>,
    /// The value that was read, for `value`.
    pub value: Option<String>,
}

impl CheckOutcome {
    fn new(kind: VerifyKind, ok: bool, detail: impl Into<String>) -> Self {
        Self {
            kind,
            ok,
            detail: detail.into(),
            in_viewport: None,
            match_count: None,
            value: None,
        }
    }
}

/// The verdicts of every check of one call.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct VerifyReport {
    /// One verdict per check, in the order the checks were given.
    pub checks: Vec<CheckOutcome>,
    /// True when every check passed.
    pub all_ok: bool,
}

/// The page state a verification call reads.
struct Snapshot {
    /// The compressed nodes of a freshly read tree.
    nodes: Vec<SemanticNode>,
    /// Action id to backend node id of that tree.
    map: ActionMap,
    /// Accessibility node id to backend node id.
    backend_by_node: HashMap<String, i64>,
    /// Accessibility node id to the frame session that owns it.
    sessions: HashMap<String, FrameSession>,
    /// The DOM sessions a selector probe searches, the main document first.
    selector_sessions: Vec<String>,
    /// Frames that share the process of their parent, as (session, frame id).
    in_process_frames: Vec<(String, String)>,
}

/// What an in-page probe found about one element.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Probe {
    #[serde(default)]
    found: bool,
    #[serde(default)]
    connected: bool,
    #[serde(default)]
    hidden: bool,
    #[serde(default)]
    area: f64,
    #[serde(default)]
    in_viewport: bool,
    #[serde(default)]
    value: Option<String>,
    #[serde(default)]
    value_kind: String,
    #[serde(default)]
    selected_text: Option<String>,
}

/// What a selector probe found.
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SelectorProbe {
    #[serde(default)]
    invalid: bool,
    #[serde(default)]
    count: usize,
    #[serde(default)]
    found: bool,
    #[serde(default)]
    connected: bool,
    #[serde(default)]
    hidden: bool,
    #[serde(default)]
    area: f64,
    #[serde(default)]
    in_viewport: bool,
    #[serde(default)]
    value: Option<String>,
    #[serde(default)]
    value_kind: String,
    #[serde(default)]
    selected_text: Option<String>,
}

/// The statements every in-page probe shares.
const FIELDS_JS: &str = r#"
  const view = el.ownerDocument.defaultView;
  const rect = el.getBoundingClientRect();
  const style = view.getComputedStyle(el);
  const hidden = style.display === 'none' || style.visibility === 'hidden' ||
    style.visibility === 'collapse' || el.hasAttribute('hidden') ||
    el.getAttribute('aria-hidden') === 'true';
  const width = rect.width;
  const height = rect.height;
  const area = width > 0 && height > 0 ? width * height : 0;
  const connected = !!el.isConnected;
  const inViewport = connected && rect.bottom > 0 && rect.right > 0 &&
    rect.top < view.innerHeight && rect.left < view.innerWidth;
  let value = null;
  let valueKind = 'text';
  if (el.tagName === 'INPUT' || el.tagName === 'TEXTAREA' || el.tagName === 'SELECT') {
    valueKind = 'field';
    value = el.value === undefined || el.value === null ? '' : String(el.value);
  } else if (el.isContentEditable) {
    // An editable element holds its text as its value, so a value check on
    // one is meaningful.
    valueKind = 'editable';
    value = (el.textContent || '').trim();
  }
  // Anything else has no value at all: a value check on it must fail, not
  // pass on the text it happens to contain.
  let selectedText = null;
  if (el.tagName === 'SELECT') {
    const option = el.options[el.selectedIndex];
    selectedText = option ? (option.textContent || '').trim() : null;
  }
"#;

/// The probe for an element the caller already holds a handle for.
fn probe_element_script() -> String {
    let mut script = String::from(
        "function(a) { const el = (this && this.tagName) ? this : a; if (!el) return JSON.stringify({found:false, connected:false});",
    );
    script.push_str(FIELDS_JS);
    script.push_str(
        " return JSON.stringify({found:true, connected:connected, hidden:hidden, area:area, inViewport:inViewport, value:value, valueKind:valueKind, selectedText:selectedText}); }",
    );
    script
}

/// The probe for a selector: how many elements match, and the state of the
/// single match when there is exactly one.
fn probe_selector_script(selector: &str) -> Result<String, CoreError> {
    let encoded = serde_json::to_string(selector).unwrap_or_default();
    let mut script = String::from("(() => { const sel = ");
    script.push_str(&encoded);
    script.push_str("; let list; try { list = document.querySelectorAll(sel); } catch (error) { return JSON.stringify({invalid:true, count:0}); } if (list.length !== 1) return JSON.stringify({count:list.length}); const el = list[0];");
    script.push_str(FIELDS_JS);
    script.push_str(
        " return JSON.stringify({count:1, found:true, connected:connected, hidden:hidden, area:area, inViewport:inViewport, value:value, valueKind:valueKind, selectedText:selectedText}); })()",
    );
    Ok(script)
}

/// Read a fresh tree from Chrome, without touching the state of the session.
async fn snapshot_cdp(session: &CdpSession) -> Result<Snapshot, CoreError> {
    let tree = session.driver.get_full_ax_tree_with_sessions().await?;
    let raw = tree.nodes;
    let sessions = tree.node_sessions;
    let (nodes, map) = compress(&raw);
    let mut backend_by_node = HashMap::new();
    for node in &raw {
        if let Some(backend) = node.backend_node_id {
            backend_by_node.insert(node.node_id.clone(), backend);
        }
    }
    // The ground a selector probe searches is found once per call and not
    // once per check: the target list and every frame tree are the same for
    // every check of the call.
    let mut selector_sessions = vec![session.session_id.clone()];
    for frame in sessions.values() {
        if !selector_sessions.contains(&frame.session_id) {
            selector_sessions.push(frame.session_id.clone());
        }
    }
    let out_of_process: Vec<String> =
        flashbrowse_cdp::protocol::target::get_targets(&session.client)
            .await
            .ok()
            .map(|response| {
                response
                    .target_infos
                    .into_iter()
                    .filter(|info| info.kind == "iframe")
                    .map(|info| info.target_id)
                    .collect()
            })
            .unwrap_or_default();
    let mut in_process_frames: Vec<(String, String)> = Vec::new();
    for session_id in &selector_sessions {
        let Ok(tree) =
            flashbrowse_cdp::protocol::page::get_frame_tree(&session.client, session_id).await
        else {
            continue;
        };
        for child in &tree.frame_tree.child_frames {
            if !out_of_process.contains(&child.frame.id) {
                in_process_frames.push((session_id.clone(), child.frame.id.clone()));
            }
        }
    }
    Ok(Snapshot {
        nodes,
        map,
        backend_by_node,
        sessions,
        selector_sessions,
        in_process_frames,
    })
}

/// Read a fresh tree from Firefox, without touching the state of the session.
async fn snapshot_bidi(session: &BidiSession) -> Result<Snapshot, CoreError> {
    let raw = session.driver.get_full_ax_tree().await?;
    let (nodes, map) = compress(&raw);
    let mut backend_by_node = HashMap::new();
    for node in &raw {
        if let Some(backend) = node.backend_node_id {
            backend_by_node.insert(node.node_id.clone(), backend);
        }
    }
    Ok(Snapshot {
        nodes,
        map,
        backend_by_node,
        sessions: HashMap::new(),
        selector_sessions: Vec::new(),
        in_process_frames: Vec::new(),
    })
}

/// Whether the visible text of a freshly read tree contains the needle.
///
/// The tree carries the frames of the page spliced in, so this answers for
/// the whole page and not only for the main document, and it uses the rule a
/// `text_visible` check and `browser_find` use.
pub(super) async fn tree_contains_text_cdp(session: &CdpSession, needle: &str) -> bool {
    // The wait polls this every 50 ms, so it reads the tree and compresses it
    // without building the selector ground, which no text check uses.
    let Ok(tree) = session.driver.get_full_ax_tree_with_sessions().await else {
        return false;
    };
    let (nodes, _map) = compress(&tree.nodes);
    nodes.iter().any(|node| name_contains(&node.name, needle))
}

/// The DOM session that owns a backend node, when the tree knows one.
fn session_for_backend(snapshot: &Snapshot, backend: i64, fallback: &str) -> String {
    snapshot
        .backend_by_node
        .iter()
        .find(|(_, value)| **value == backend)
        .and_then(|(node_id, _)| snapshot.sessions.get(node_id))
        .map(|frame| frame.session_id.clone())
        .unwrap_or_else(|| fallback.to_string())
}

/// The DOM session that owns a node of the tree, when the tree knows one.
fn session_for_node(snapshot: &Snapshot, node_id: &str, fallback: &str) -> String {
    snapshot
        .sessions
        .get(node_id)
        .map(|frame| frame.session_id.clone())
        .unwrap_or_else(|| fallback.to_string())
}

/// Probe one element in Chrome.
async fn probe_element_cdp(
    session: &CdpSession,
    snapshot: &Snapshot,
    backend: i64,
) -> Result<Option<Probe>, CoreError> {
    probe_element_cdp_in(session, snapshot, backend, None).await
}

/// Probe one element in Chrome, in the session of the node it belongs to.
///
/// Backend node ids are per session, so an element of a frame and an element
/// of the page can carry the same id. The node id says which one is meant;
/// without it the probe falls back to the id, which is all an action id
/// carries.
async fn probe_element_cdp_in(
    session: &CdpSession,
    snapshot: &Snapshot,
    backend: i64,
    node_id: Option<&str>,
) -> Result<Option<Probe>, CoreError> {
    let dom_sid = match node_id.map(|id| session_for_node(snapshot, id, &session.session_id)) {
        Some(session_id) => session_id,
        None => session_for_backend(snapshot, backend, &session.session_id),
    };
    let Ok(resolved) =
        flashbrowse_cdp::protocol::dom::resolve_node(&session.client, &dom_sid, backend).await
    else {
        return Ok(None);
    };
    let Some(object_id) = resolved.object.object_id else {
        return Ok(None);
    };
    let script = probe_element_script();
    let response = flashbrowse_cdp::protocol::runtime::call_function_on(
        &session.client,
        &dom_sid,
        &object_id,
        &script,
        Vec::new(),
    )
    .await?;
    if response.exception_details.is_some() {
        return Ok(None);
    }
    let Some(text) = response.result.value.as_ref().and_then(Value::as_str) else {
        return Ok(None);
    };
    Ok(serde_json::from_str::<Probe>(text).ok())
}

/// Probe one element in Firefox.
async fn probe_element_bidi(
    session: &BidiSession,
    backend: i64,
) -> Result<Option<Probe>, CoreError> {
    let script = probe_element_script();
    match session
        .driver
        .call_backend_function(backend, &script, Vec::new())
        .await
    {
        Ok(result) => {
            let Some(text) = result.value.as_str() else {
                return Ok(None);
            };
            Ok(serde_json::from_str::<Probe>(text).ok())
        }
        Err(_) => Ok(None),
    }
}

/// Probe a selector in Chrome.
///
/// The main document and every frame session the freshly read tree knows are
/// searched, so a selector reaches the same ground the tree covers. The
/// count is the count across all of them: two matches in two frames are as
/// ambiguous as two matches in the main document.
async fn probe_selector_cdp(
    session: &CdpSession,
    snapshot: &Snapshot,
    selector: &str,
) -> Result<SelectorProbe, CoreError> {
    let script = probe_selector_script(selector)?;
    let mut total = 0usize;
    let mut invalid = false;
    let mut single: Option<SelectorProbe> = None;
    for session_id in &snapshot.selector_sessions {
        let Ok(response) =
            flashbrowse_cdp::protocol::runtime::evaluate(&session.client, session_id, &script)
                .await
        else {
            continue;
        };
        let Some(text) = response.result.value.as_ref().and_then(Value::as_str) else {
            continue;
        };
        let probe: SelectorProbe = serde_json::from_str(text).unwrap_or_default();
        if probe.invalid {
            invalid = true;
            continue;
        }
        total = total.saturating_add(probe.count);
        if probe.count == 1 {
            single = Some(probe);
        }
    }
    // The frames inside a document that share its process have no session of
    // their own, and a script evaluated in the parent document does not see
    // into them: a selector that matches only inside such a frame used to be
    // answered with "no element matches the selector". A frame in another
    // process is a target of its own and was probed in its own session. The
    // list of those frames was found once for the whole call.
    for (session_id, frame_id) in &snapshot.in_process_frames {
        let Ok(Some(probe)) =
            probe_selector_in_frame_cdp(session, session_id, frame_id, &script).await
        else {
            continue;
        };
        if probe.invalid {
            invalid = true;
            continue;
        }
        total = total.saturating_add(probe.count);
        if probe.count == 1 {
            single = Some(probe);
        }
    }
    if invalid {
        return Ok(SelectorProbe {
            invalid: true,
            count: 0,
            ..SelectorProbe::default()
        });
    }
    match (total, single) {
        (1, Some(mut probe)) => {
            probe.count = 1;
            Ok(probe)
        }
        _ => Ok(SelectorProbe {
            count: total,
            ..SelectorProbe::default()
        }),
    }
}

/// Probe a selector inside one frame that shares the process of its parent.
///
/// The frame has no session of its own, and a script evaluated in the parent
/// document does not see into it, so the probe runs in an isolated world of
/// the frame, and the world is disposed again afterwards.
async fn probe_selector_in_frame_cdp(
    session: &CdpSession,
    session_id: &str,
    frame_id: &str,
    script: &str,
) -> Result<Option<SelectorProbe>, CoreError> {
    let world: Value = session
        .client
        .send(
            Some(session_id),
            "Page.createIsolatedWorld",
            serde_json::json!({ "frameId": frame_id, "worldName": "flashbrowse-verify" }),
        )
        .await?;
    let Some(context_id) = world.get("executionContextId").and_then(Value::as_i64) else {
        return Ok(None);
    };
    let response: Value = session
        .client
        .send(
            Some(session_id),
            "Runtime.evaluate",
            serde_json::json!({
                "expression": script,
                "contextId": context_id,
                "returnByValue": true,
            }),
        )
        .await?;
    let _ = session
        .client
        .send(
            Some(session_id),
            "Page.disposeIsolatedWorld",
            serde_json::json!({ "executionContextId": context_id }),
        )
        .await;
    let Some(text) = response.pointer("/result/value").and_then(Value::as_str) else {
        return Ok(None);
    };
    Ok(Some(serde_json::from_str(text).unwrap_or_default()))
}

/// Probe a selector in Firefox.
async fn probe_selector_bidi(
    session: &BidiSession,
    selector: &str,
) -> Result<SelectorProbe, CoreError> {
    let script = probe_selector_script(selector)?;
    let value = session.driver.evaluate(&script).await?;
    let Some(text) = value.as_str() else {
        return Err(CoreError::NavigationFailed(
            "the selector probe returned no result".to_string(),
        ));
    };
    Ok(serde_json::from_str::<SelectorProbe>(text).unwrap_or_default())
}

/// The name of a role, as the tree writes it.
fn role_title(role: &str) -> String {
    let mut chars = role.chars();
    match chars.next() {
        None => String::new(),
        Some(first) => first.to_ascii_uppercase().to_string() + chars.as_str(),
    }
}

/// One line of the tree, as the reader would see it.
fn tree_line(node: &SemanticNode) -> String {
    let title = role_title(&node.role);
    match node.action_id {
        Some(id) => format!("[{id}] {title}: {:?}", node.name),
        None => format!("{title}: {:?}", node.name),
    }
}

/// Does a name contain the wanted text? A plain text check is a
/// case-insensitive substring of the name.
fn name_contains(name: &str, wanted: &str) -> bool {
    name.to_lowercase().contains(&wanted.to_lowercase())
}

/// Compare a value with the expectation of a value check.
fn value_matches(value: Option<&str>, expect: &ValueExpect) -> Result<bool, CoreError> {
    match expect {
        ValueExpect::Equals(wanted) => Ok(value == Some(wanted.as_str())),
        ValueExpect::Contains(wanted) => Ok(value.is_some_and(|value| value.contains(wanted))),
        ValueExpect::NonEmpty => Ok(value.is_some_and(|value| !value.trim().is_empty())),
        ValueExpect::Regex(pattern) => {
            let pattern =
                regex::Regex::new(pattern).map_err(|error| CoreError::InvalidPattern {
                    pattern: pattern.clone(),
                    reason: error.to_string(),
                })?;
            Ok(value.is_some_and(|value| pattern.is_match(value)))
        }
    }
}

/// A readable description of the expectation.
fn expectation_text(expect: &ValueExpect) -> String {
    match expect {
        ValueExpect::Equals(wanted) => format!("equals {wanted:?}"),
        ValueExpect::Contains(wanted) => format!("contains {wanted:?}"),
        ValueExpect::NonEmpty => "is not empty".to_string(),
        ValueExpect::Regex(pattern) => format!("matches {pattern:?}"),
    }
}

/// Judge the shape of a check before the page is read.
fn check_shape(check: &VerifyCheck) -> Result<(), CoreError> {
    match check.kind {
        VerifyKind::TextVisible => {
            let missing = match check.text.as_ref() {
                Some(text) => text.trim().is_empty(),
                None => true,
            };
            if missing {
                return Err(CoreError::TargetNotFound {
                    query: "a text check without text".to_string(),
                });
            }
        }
        VerifyKind::Visible | VerifyKind::Value => {
            if check.target.is_none() {
                return Err(CoreError::TargetNotFound {
                    query: "a visibility check without a target".to_string(),
                });
            }
            if check.kind == VerifyKind::Value && check.expect.is_none() {
                return Err(CoreError::TargetNotFound {
                    query: "a value check without an expectation".to_string(),
                });
            }
        }
    }
    Ok(())
}

/// The verdict of a visibility check, from a probe.
fn visible_outcome(probe: &Probe) -> CheckOutcome {
    if !probe.found || !probe.connected {
        return CheckOutcome::new(
            VerifyKind::Visible,
            false,
            "the element is no longer in the page",
        );
    }
    if probe.hidden {
        return CheckOutcome::new(
            VerifyKind::Visible,
            false,
            "the element is hidden by the page",
        );
    }
    if probe.area <= 0.0 {
        return CheckOutcome::new(VerifyKind::Visible, false, "the element has no layout area");
    }
    let mut outcome = CheckOutcome::new(VerifyKind::Visible, true, "the element is visible");
    outcome.in_viewport = Some(probe.in_viewport);
    outcome
}

/// The verdict of a visibility check for a target that names an element.
async fn visible_for_target_cdp(
    session: &CdpSession,
    snapshot: &Snapshot,
    target: &Target,
) -> Result<CheckOutcome, CoreError> {
    match target {
        Target::Selector(selector) => {
            let probe = probe_selector_cdp(session, snapshot, selector).await?;
            if probe.invalid {
                return Err(CoreError::InvalidSelector {
                    selector: selector.clone(),
                    reason: "the browser rejected the selector".to_string(),
                });
            }
            if probe.count > 1 {
                return Err(CoreError::AmbiguousTarget {
                    query: format!("selector {selector:?}"),
                    candidates: format!("{} elements match the selector", probe.count),
                });
            }
            if probe.count == 0 {
                return Ok(CheckOutcome::new(
                    VerifyKind::Visible,
                    false,
                    "no element matches the selector",
                ));
            }
            Ok(visible_outcome(&Probe {
                found: probe.found,
                connected: probe.connected,
                hidden: probe.hidden,
                area: probe.area,
                in_viewport: probe.in_viewport,
                value: probe.value,
                value_kind: probe.value_kind,
                selected_text: probe.selected_text,
            }))
        }
        Target::RoleName { role, name, exact } => {
            let candidates = role_name_candidates(&snapshot.nodes, role, name, *exact);
            if candidates.len() > 1 {
                return Err(CoreError::AmbiguousTarget {
                    query: format!("role {role:?} named {name:?}"),
                    candidates: super::targeting::describe_candidates(&candidates),
                });
            }
            let Some(node) = candidates.first() else {
                return Ok(CheckOutcome::new(
                    VerifyKind::Visible,
                    false,
                    format!("no node with role {role:?} named {name:?} is in the page"),
                ));
            };
            let Some(backend) = snapshot.backend_by_node.get(&node.node_id).copied() else {
                // The node is in the tree, but there is no element behind it
                // to probe, so its visibility cannot be confirmed. A check
                // that cannot confirm must not report a pass.
                return Ok(CheckOutcome::new(
                    VerifyKind::Visible,
                    false,
                    "the node is in the tree, but the page gives it no element to check",
                ));
            };
            match probe_element_cdp_in(session, snapshot, backend, Some(&node.node_id)).await? {
                Some(probe) => Ok(visible_outcome(&probe)),
                None => Ok(CheckOutcome::new(
                    VerifyKind::Visible,
                    false,
                    "the element is no longer in the page",
                )),
            }
        }
        Target::ActionId(action_id) => {
            let Some(&backend) = session.action_map.get(action_id) else {
                return Err(CoreError::ActionNotFound(*action_id));
            };
            match probe_element_cdp(session, snapshot, backend).await? {
                Some(probe) => Ok(visible_outcome(&probe)),
                None => Ok(CheckOutcome::new(
                    VerifyKind::Visible,
                    false,
                    "the element is no longer in the page",
                )),
            }
        }
    }
}

/// The verdict of a visibility check for a target that names an element.
async fn visible_for_target_bidi(
    session: &BidiSession,
    snapshot: &Snapshot,
    target: &Target,
) -> Result<CheckOutcome, CoreError> {
    match target {
        Target::Selector(selector) => {
            let probe = probe_selector_bidi(session, selector).await?;
            if probe.invalid {
                return Err(CoreError::InvalidSelector {
                    selector: selector.clone(),
                    reason: "the browser rejected the selector".to_string(),
                });
            }
            if probe.count > 1 {
                return Err(CoreError::AmbiguousTarget {
                    query: format!("selector {selector:?}"),
                    candidates: format!("{} elements match the selector", probe.count),
                });
            }
            if probe.count == 0 {
                return Ok(CheckOutcome::new(
                    VerifyKind::Visible,
                    false,
                    "no element matches the selector",
                ));
            }
            Ok(visible_outcome(&Probe {
                found: probe.found,
                connected: probe.connected,
                hidden: probe.hidden,
                area: probe.area,
                in_viewport: probe.in_viewport,
                value: probe.value,
                value_kind: probe.value_kind,
                selected_text: probe.selected_text,
            }))
        }
        Target::RoleName { role, name, exact } => {
            let candidates = role_name_candidates(&snapshot.nodes, role, name, *exact);
            if candidates.len() > 1 {
                return Err(CoreError::AmbiguousTarget {
                    query: format!("role {role:?} named {name:?}"),
                    candidates: super::targeting::describe_candidates(&candidates),
                });
            }
            let Some(node) = candidates.first() else {
                return Ok(CheckOutcome::new(
                    VerifyKind::Visible,
                    false,
                    format!("no node with role {role:?} named {name:?} is in the page"),
                ));
            };
            // A node without an action id still has an element: the tree
            // carries no id for it because it is not actionable, or because
            // it lives inside a frame nested in another frame. The backend
            // node id of the tree answers for both.
            let backend = node
                .action_id
                .and_then(|id| snapshot.map.get(&id))
                .copied()
                .or_else(|| snapshot.backend_by_node.get(&node.node_id).copied());
            let Some(backend) = backend else {
                // Same rule as the Chrome path: without an element there is
                // nothing to probe, so the check cannot pass.
                return Ok(CheckOutcome::new(
                    VerifyKind::Visible,
                    false,
                    "the node is in the tree, but the page gives it no element to check",
                ));
            };
            match probe_element_bidi(session, backend).await? {
                Some(probe) => Ok(visible_outcome(&probe)),
                None => Ok(CheckOutcome::new(
                    VerifyKind::Visible,
                    false,
                    "the element is no longer in the page",
                )),
            }
        }
        Target::ActionId(action_id) => {
            let Some(&backend) = session.action_map.get(action_id) else {
                return Err(CoreError::ActionNotFound(*action_id));
            };
            match probe_element_bidi(session, backend).await? {
                Some(probe) => Ok(visible_outcome(&probe)),
                None => Ok(CheckOutcome::new(
                    VerifyKind::Visible,
                    false,
                    "the element is no longer in the page",
                )),
            }
        }
    }
}

/// The value of the element a target names, and whether the target resolved.
async fn value_for_target_cdp(
    session: &CdpSession,
    snapshot: &Snapshot,
    target: &Target,
) -> Result<(Option<String>, String), CoreError> {
    match target {
        Target::Selector(selector) => {
            let probe = probe_selector_cdp(session, snapshot, selector).await?;
            if probe.invalid {
                return Err(CoreError::InvalidSelector {
                    selector: selector.clone(),
                    reason: "the browser rejected the selector".to_string(),
                });
            }
            if probe.count > 1 {
                return Err(CoreError::AmbiguousTarget {
                    query: format!("selector {selector:?}"),
                    candidates: format!("{} elements match the selector", probe.count),
                });
            }
            if probe.count == 0 {
                return Ok((None, "no element matches the selector".to_string()));
            }
            Ok((
                probe.value,
                describe_value(&probe.value_kind, &probe.selected_text),
            ))
        }
        Target::RoleName { role, name, exact } => {
            let candidates = role_name_candidates(&snapshot.nodes, role, name, *exact);
            if candidates.len() > 1 {
                return Err(CoreError::AmbiguousTarget {
                    query: format!("role {role:?} named {name:?}"),
                    candidates: super::targeting::describe_candidates(&candidates),
                });
            }
            let Some(node) = candidates.first() else {
                return Ok((
                    None,
                    format!("no node with role {role:?} named {name:?} is in the page"),
                ));
            };
            let Some(backend) = snapshot.backend_by_node.get(&node.node_id).copied() else {
                return Ok((None, "the node has no element handle".to_string()));
            };
            match probe_element_cdp_in(session, snapshot, backend, Some(&node.node_id)).await? {
                Some(probe) => Ok((
                    probe.value,
                    describe_value(&probe.value_kind, &probe.selected_text),
                )),
                None => Ok((None, "the element is no longer in the page".to_string())),
            }
        }
        Target::ActionId(action_id) => {
            let Some(&backend) = session.action_map.get(action_id) else {
                return Err(CoreError::ActionNotFound(*action_id));
            };
            match probe_element_cdp(session, snapshot, backend).await? {
                Some(probe) => Ok((
                    probe.value,
                    describe_value(&probe.value_kind, &probe.selected_text),
                )),
                None => Ok((None, "the element is no longer in the page".to_string())),
            }
        }
    }
}

/// The value of the element a target names, and whether the target resolved.
async fn value_for_target_bidi(
    session: &BidiSession,
    snapshot: &Snapshot,
    target: &Target,
) -> Result<(Option<String>, String), CoreError> {
    match target {
        Target::Selector(selector) => {
            let probe = probe_selector_bidi(session, selector).await?;
            if probe.invalid {
                return Err(CoreError::InvalidSelector {
                    selector: selector.clone(),
                    reason: "the browser rejected the selector".to_string(),
                });
            }
            if probe.count > 1 {
                return Err(CoreError::AmbiguousTarget {
                    query: format!("selector {selector:?}"),
                    candidates: format!("{} elements match the selector", probe.count),
                });
            }
            if probe.count == 0 {
                return Ok((None, "no element matches the selector".to_string()));
            }
            Ok((
                probe.value,
                describe_value(&probe.value_kind, &probe.selected_text),
            ))
        }
        Target::RoleName { role, name, exact } => {
            let candidates = role_name_candidates(&snapshot.nodes, role, name, *exact);
            if candidates.len() > 1 {
                return Err(CoreError::AmbiguousTarget {
                    query: format!("role {role:?} named {name:?}"),
                    candidates: super::targeting::describe_candidates(&candidates),
                });
            }
            let Some(node) = candidates.first() else {
                return Ok((
                    None,
                    format!("no node with role {role:?} named {name:?} is in the page"),
                ));
            };
            let backend = node.action_id.and_then(|id| snapshot.map.get(&id)).copied();
            let Some(backend) = backend else {
                return Ok((None, "the node has no element handle".to_string()));
            };
            match probe_element_bidi(session, backend).await? {
                Some(probe) => Ok((
                    probe.value,
                    describe_value(&probe.value_kind, &probe.selected_text),
                )),
                None => Ok((None, "the element is no longer in the page".to_string())),
            }
        }
        Target::ActionId(action_id) => {
            let Some(&backend) = session.action_map.get(action_id) else {
                return Err(CoreError::ActionNotFound(*action_id));
            };
            match probe_element_bidi(session, backend).await? {
                Some(probe) => Ok((
                    probe.value,
                    describe_value(&probe.value_kind, &probe.selected_text),
                )),
                None => Ok((None, "the element is no longer in the page".to_string())),
            }
        }
    }
}

/// A readable description of the value that was read.
fn describe_value(kind: &str, selected_text: &Option<String>) -> String {
    match (kind, selected_text) {
        ("field", Some(text)) if !text.is_empty() => {
            format!("the field holds {text:?}")
        }
        ("field", _) => "the field holds a value".to_string(),
        ("editable", Some(text)) => format!("the editable element holds {text:?}"),
        ("editable", _) => "the editable element holds no text".to_string(),
        _ => "the element is not a form control, so it has no value".to_string(),
    }
}

impl EngineSession {
    /// Run every check against the page as it is right now.
    ///
    /// The call reads the page and never changes it: no focus, no typing and
    /// no scrolling. It returns one verdict per check and no tree.
    pub async fn verify(&self, checks: &[VerifyCheck]) -> Result<VerifyReport, CoreError> {
        // The shape of every check is judged before the page is read, so a
        // malformed call costs nothing.
        for check in checks {
            check_shape(check)?;
        }
        if checks.is_empty() {
            return Ok(VerifyReport {
                checks: Vec::new(),
                all_ok: true,
            });
        }
        // One read of the page answers every check of the call. Reading it
        // once per check made a bulk verification cost a full tree read for
        // every check, which is the opposite of the small call the tool asks
        // for.
        let snapshot = match &self.backend {
            SessionBackend::Cdp(session) => snapshot_cdp(session).await?,
            SessionBackend::Bidi(session) => snapshot_bidi(session).await?,
        };
        let mut outcomes = Vec::with_capacity(checks.len());
        for check in checks {
            outcomes.push(self.verify_one(&snapshot, check).await?);
        }
        let all_ok = outcomes.iter().all(|outcome| outcome.ok);
        Ok(VerifyReport {
            checks: outcomes,
            all_ok,
        })
    }

    /// Run one check against the page state the call read.
    async fn verify_one(
        &self,
        snapshot: &Snapshot,
        check: &VerifyCheck,
    ) -> Result<CheckOutcome, CoreError> {
        match check.kind {
            VerifyKind::TextVisible => self.verify_text(snapshot, check).await,
            VerifyKind::Visible => {
                let Some(target) = check.target.as_ref() else {
                    return Err(CoreError::TargetNotFound {
                        query: "a visibility check without a target".to_string(),
                    });
                };
                match &self.backend {
                    SessionBackend::Cdp(session) => {
                        visible_for_target_cdp(session, snapshot, target).await
                    }
                    SessionBackend::Bidi(session) => {
                        visible_for_target_bidi(session, snapshot, target).await
                    }
                }
            }
            VerifyKind::Value => {
                let Some(target) = check.target.as_ref() else {
                    return Err(CoreError::TargetNotFound {
                        query: "a value check without a target".to_string(),
                    });
                };
                let Some(expect) = check.expect.as_ref() else {
                    return Err(CoreError::TargetNotFound {
                        query: "a value check without an expectation".to_string(),
                    });
                };
                let (value, detail) = match &self.backend {
                    SessionBackend::Cdp(session) => {
                        value_for_target_cdp(session, snapshot, target).await?
                    }
                    SessionBackend::Bidi(session) => {
                        value_for_target_bidi(session, snapshot, target).await?
                    }
                };
                let ok = value_matches(value.as_deref(), expect)?;
                let mut outcome = CheckOutcome::new(
                    VerifyKind::Value,
                    ok,
                    format!(
                        "{detail}, and the check wants a value that {}",
                        expectation_text(expect)
                    ),
                );
                outcome.value = value;
                Ok(outcome)
            }
        }
    }

    /// Search the visible text of the tree the call read.
    async fn verify_text(
        &self,
        snapshot: &Snapshot,
        check: &VerifyCheck,
    ) -> Result<CheckOutcome, CoreError> {
        let Some(wanted) = check.text.as_ref() else {
            return Err(CoreError::TargetNotFound {
                query: "a text check without text".to_string(),
            });
        };
        if wanted.trim().is_empty() {
            return Err(CoreError::TargetNotFound {
                query: "a text check without text".to_string(),
            });
        }
        let nodes = &snapshot.nodes;
        if check.regex {
            // A pattern is matched against the whole visible text, so `^` and
            // `$` anchor the text and not one line of it. A caller that wants
            // a line anchor writes `(?m)`.
            let text = nodes
                .iter()
                .map(|node| node.name.as_str())
                .collect::<Vec<_>>()
                .join("\n");
            let pattern = regex::Regex::new(wanted).map_err(|error| CoreError::InvalidPattern {
                pattern: wanted.clone(),
                reason: error.to_string(),
            })?;
            let count = pattern.find_iter(&text).count();
            let first = pattern.find(&text).map(|found| {
                // The line the first match starts in. The lines are walked
                // with a running offset, so the text is never sliced at a
                // byte offset that was computed here.
                let mut offset = 0usize;
                for line in text.split('\n') {
                    let line_end = offset.saturating_add(line.len());
                    if found.start() <= line_end {
                        return line.to_string();
                    }
                    offset = line_end.saturating_add(1);
                }
                String::new()
            });
            let mut outcome = CheckOutcome::new(
                VerifyKind::TextVisible,
                count > 0,
                if count > 0 {
                    format!("{count} matches in the visible text")
                } else {
                    "no visible text matches".to_string()
                },
            );
            outcome.match_count = Some(count);
            if let Some(line) = first {
                outcome.detail =
                    format!("{count} matches in the visible text, first line: {line:?}");
            }
            return Ok(outcome);
        }
        let mut count = 0usize;
        let mut first: Option<String> = None;
        for node in nodes {
            if !name_contains(&node.name, wanted) {
                continue;
            }
            count = count.saturating_add(1);
            if first.is_none() {
                first = Some(tree_line(node));
            }
        }
        let mut outcome = CheckOutcome::new(
            VerifyKind::TextVisible,
            count > 0,
            if count > 0 {
                format!("{count} lines of visible text match")
            } else {
                "no visible text matches".to_string()
            },
        );
        outcome.match_count = Some(count);
        if let Some(line) = first {
            outcome.detail = format!("{count} lines of visible text match, first: {line}");
        }
        Ok(outcome)
    }
}
