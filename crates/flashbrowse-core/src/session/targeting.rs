//! Stable targeting: an element addressed by an action id, a CSS selector,
//! or a role and a name, plus a locator that is verified before it is
//! handed out.
//!
//! Ambiguity is always an error. A selector that matches two elements is
//! an error even when only one of them is actionable, because a silent
//! first pick is how an agent ends up clicking the wrong thing.

use std::collections::HashMap;

use crate::driver::{BrowserDriver, SelectorMatches};
use crate::tree::node::SemanticNode;

use super::{ActionMap, BidiSession, CdpSession, CoreError, FrameSession};

/// How an element is addressed.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum Target {
    /// A numbered action id from the current tree.
    ActionId(u32),
    /// A CSS selector.
    Selector(String),
    /// A role and an accessible name.
    RoleName {
        /// The role of the element, for example button.
        role: String,
        /// The accessible name of the element.
        name: String,
        /// Match the name exactly. When false the name is matched as a
        /// case-insensitive substring.
        exact: bool,
    },
}

impl Target {
    /// A short description of the target, used in error messages.
    pub fn describe(&self) -> String {
        match self {
            Target::ActionId(id) => format!("action id {id}"),
            Target::Selector(selector) => format!("selector {selector:?}"),
            Target::RoleName { role, name, .. } => {
                format!("role {role:?} named {name:?}")
            }
        }
    }
}

/// An element a target resolved to.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct ResolvedTarget {
    /// The action id of the element in the current tree.
    pub action_id: u32,
    /// The role of the element.
    pub role: String,
    /// The accessible name of the element.
    pub name: String,
    /// The frame the element lives in, when it is not the main one.
    pub frame: Option<String>,
}

/// A locator for an element, and whether it identifies exactly one.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct LocatorInfo {
    /// The locator itself.
    pub locator: String,
    /// True when the locator was verified to match exactly one element,
    /// and that element is the one it was generated for.
    pub unique: bool,
    /// How many elements the locator matches.
    pub match_count: usize,
}

/// One locator candidate and what the page said about it.
#[derive(Debug, Clone)]
pub(crate) struct LocatorCandidate {
    /// The candidate itself.
    pub locator: String,
    /// How many elements it matches. A negative count means the candidate
    /// could not be evaluated.
    pub match_count: i64,
    /// True when the single match is the element the locator was made for.
    pub same_element: bool,
}

/// Every child frame of a frame tree, at every depth.
///
/// The tree of a document names its direct children, and each child names
/// its own, so a frame inside a frame is only reachable by walking down.
fn descendant_frames(
    root: &flashbrowse_cdp::protocol::page::FrameTree,
) -> Vec<flashbrowse_cdp::protocol::page::FrameInfo> {
    let mut out = Vec::new();
    let mut stack: Vec<&flashbrowse_cdp::protocol::page::FrameTree> = vec![root];
    while let Some(node) = stack.pop() {
        for child in &node.child_frames {
            out.push(child.frame.clone());
            stack.push(child);
        }
    }
    out
}

/// The frame an action lives in, when it is not the main one.
fn frame_of(
    frames: Option<&HashMap<u32, FrameSession>>,
    action_id: u32,
    main_session: &str,
) -> Option<String> {
    frames
        .and_then(|frames| frames.get(&action_id))
        .and_then(|frame| {
            if frame.session_id == main_session {
                None
            } else {
                Some(frame.session_id.clone())
            }
        })
}

/// The action id a selector match belongs to.
///
/// The backend node id alone is not enough: it is unique inside one CDP
/// session, so the same number can name an element of the main frame and an
/// unrelated element of an out-of-process frame. The session the match was
/// found in has to agree with the session the action lives in, or the match
/// is not the action and the answer is "not actionable" rather than a click
/// on the wrong element.
fn action_id_for_match(
    map: &ActionMap,
    frames: Option<&HashMap<u32, FrameSession>>,
    main_session: &str,
    session_id: Option<&str>,
    backend_node_id: i64,
) -> Option<u32> {
    map.iter()
        .find(|(action_id, backend)| {
            **backend == backend_node_id
                && session_id.is_none_or(|session| {
                    let owner = frames
                        .and_then(|frames| frames.get(action_id))
                        .map(|frame| frame.session_id.as_str())
                        .unwrap_or(main_session);
                    owner == session
                })
        })
        .map(|(id, _)| *id)
}

/// The node a section handle starts at, if the handle is in the tree.
pub(crate) fn section_node(nodes: &[SemanticNode], handle: u32) -> Option<&SemanticNode> {
    crate::tree::outline::section_indices(nodes)
        .get(handle.saturating_sub(1) as usize)
        .and_then(|index| nodes.get(*index))
}

/// The node of an action id.
pub(crate) fn node_for_action(nodes: &[SemanticNode], action_id: u32) -> Option<&SemanticNode> {
    nodes.iter().find(|node| node.action_id == Some(action_id))
}

/// The nodes whose role and name match.
///
/// The role is compared for equality, ignoring case. The name is compared
/// for equality when exact is true, and as a case-insensitive substring
/// otherwise.
pub(crate) fn role_name_candidates<'a>(
    nodes: &'a [SemanticNode],
    role: &str,
    name: &str,
    exact: bool,
) -> Vec<&'a SemanticNode> {
    let needle = name.to_lowercase();
    nodes
        .iter()
        .filter(|node| node.role.eq_ignore_ascii_case(role))
        .filter(|node| {
            if exact {
                node.name == name
            } else {
                node.name.to_lowercase().contains(&needle)
            }
        })
        .collect()
}

/// Resolve a role and a name to exactly one node.
///
/// `frames` and `main_session` name the frame the resolved element lives in,
/// when it is not the main one, so a caller can tell an element of a
/// cross-site frame from an element of the page.
pub(crate) fn resolve_role_name(
    nodes: &[SemanticNode],
    role: &str,
    name: &str,
    exact: bool,
    frames: Option<&HashMap<u32, FrameSession>>,
    main_session: &str,
) -> Result<ResolvedTarget, CoreError> {
    let query = format!("role {role:?} named {name:?}");
    let candidates = role_name_candidates(nodes, role, name, exact);
    match candidates.len() {
        0 => Err(CoreError::TargetNotFound { query }),
        1 => {
            let Some(node) = candidates.first() else {
                return Err(CoreError::TargetNotFound { query });
            };
            let Some(action_id) = node.action_id else {
                return Err(CoreError::TargetNotActionable { query });
            };
            Ok(ResolvedTarget {
                action_id,
                role: node.role.clone(),
                name: node.name.clone(),
                frame: frame_of(frames, action_id, main_session),
            })
        }
        _ => Err(CoreError::AmbiguousTarget {
            query,
            candidates: describe_candidates(&candidates),
        }),
    }
}

/// A readable list of candidate elements, for an ambiguity error.
pub(crate) fn describe_candidates(candidates: &[&SemanticNode]) -> String {
    candidates
        .iter()
        .map(|node| {
            let name = node.name.trim();
            if name.is_empty() {
                format!("{} (no name)", node.role)
            } else {
                format!("{} {:?}", node.role, name)
            }
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// Resolve the DOM matches of a selector against the current tree.
///
/// The decision is made on the DOM matches, not on the actionable ones:
/// two matching elements are ambiguous even when only one of them carries
/// an action id.
pub(crate) fn resolve_selector_matches(
    matches: &SelectorMatches,
    action_map: &ActionMap,
    nodes: &[SemanticNode],
    frames: Option<&HashMap<u32, FrameSession>>,
    main_session: &str,
    selector: &str,
) -> Result<ResolvedTarget, CoreError> {
    let query = format!("selector {selector:?}");
    match matches.count {
        0 => Err(CoreError::TargetNotFound { query }),
        1 => {
            let Some((session, backend)) = matches.with_sessions().next() else {
                return Err(CoreError::TargetNotActionable { query });
            };
            let Some(action_id) =
                action_id_for_match(action_map, frames, main_session, session, backend)
            else {
                return Err(CoreError::TargetNotActionable { query });
            };
            let node = node_for_action(nodes, action_id);
            let frame = frame_of(frames, action_id, main_session);
            Ok(ResolvedTarget {
                action_id,
                role: node.map(|node| node.role.clone()).unwrap_or_default(),
                name: node.map(|node| node.name.clone()).unwrap_or_default(),
                frame,
            })
        }
        _ => {
            let mut described: Vec<String> = Vec::new();
            for (session, backend) in matches.with_sessions() {
                let Some(action_id) =
                    action_id_for_match(action_map, frames, main_session, session, backend)
                else {
                    described.push("an element that is not in the action tree".to_string());
                    continue;
                };
                let node = node_for_action(nodes, action_id);
                let role = node.map(|node| node.role.clone()).unwrap_or_default();
                let name = node.map(|node| node.name.clone()).unwrap_or_default();
                let frame = frame_of(frames, action_id, main_session);
                described.push(match frame {
                    Some(frame) => format!("{role} {name:?} in frame {frame}"),
                    None => format!("{role} {name:?}"),
                });
            }
            if described.is_empty() {
                described.push(format!(
                    "{} elements match, none of them is in the action tree",
                    matches.count
                ));
            }
            Err(CoreError::AmbiguousTarget {
                query,
                candidates: described.join(", "),
            })
        }
    }
}

/// Pick the locator to hand out.
///
/// The first candidate that the page verified to match exactly the element
/// wins. When no candidate verifies, the best one is returned with
/// unique false: an unverified locator is never presented as unique.
pub(crate) fn choose_locator(candidates: &[LocatorCandidate]) -> Option<LocatorInfo> {
    for candidate in candidates {
        if candidate.match_count == 1 && candidate.same_element {
            return Some(LocatorInfo {
                locator: candidate.locator.clone(),
                unique: true,
                match_count: 1,
            });
        }
    }
    let best = candidates
        .iter()
        .find(|candidate| candidate.match_count > 0)
        .or_else(|| candidates.first())?;
    Some(LocatorInfo {
        locator: best.locator.clone(),
        unique: false,
        match_count: usize::try_from(best.match_count).unwrap_or(0),
    })
}

/// The first candidate the page verified to match exactly one element.
pub(crate) fn first_verified(candidates: &[LocatorCandidate]) -> Option<&LocatorCandidate> {
    candidates
        .iter()
        .find(|candidate| candidate.match_count == 1 && candidate.same_element)
}

/// The in-page function that collects and verifies locator candidates.
///
/// The element is marked with a temporary attribute, so the check is
/// against the element itself and not against a look-alike. Candidates are
/// counted against the root the element actually lives in: a document query
/// cannot see inside a shadow root, so an element of a shadow tree would
/// never verify there.
pub(crate) const LOCATOR_CANDIDATES_JS: &str = r##"function(el) {
  // Chrome calls the function with the element as "this", Firefox with the
  // element as the first argument.
  if (!el) el = this;
  if (!el || el.nodeType !== 1) return { ok: false, candidates: [] };
  const escapeValue = (value) => {
    if (window.CSS && typeof CSS.escape === "function") return CSS.escape(value);
    return String(value).replace(/[^a-zA-Z0-9_-]/g, (ch) => "\\" + ch);
  };
  const escapeAttribute = (value) =>
    String(value).replace(/\\/g, "\\\\").replace(/"/g, "\\\"");
  const attribute = (name) => {
    const value = el.getAttribute(name);
    if (value === null || value === "") return null;
    return "[" + name + "=\"" + escapeAttribute(value) + "\"]";
  };
  const root = (el.getRootNode && el.getRootNode()) || document;
  const candidates = [];
  if (el.id) candidates.push("#" + escapeValue(el.id));
  for (const name of ["data-testid", "data-test", "data-test-id", "aria-label"]) {
    const candidate = attribute(name);
    if (candidate) candidates.push(candidate);
  }
  const named = el.getAttribute("name");
  if (named) {
    candidates.push(el.tagName.toLowerCase() + "[name=\"" + escapeAttribute(named) + "\"]");
  }
  const parts = [];
  let node = el;
  while (node && node.nodeType === 1 && parts.length < 12) {
    let part = node.tagName.toLowerCase();
    const parent = node.parentElement;
    if (parent) {
      const sameTag = Array.prototype.filter.call(
        parent.children,
        (child) => child.tagName === node.tagName
      );
      if (sameTag.length > 1) {
        part += ":nth-of-type(" + (sameTag.indexOf(node) + 1) + ")";
      }
    }
    parts.unshift(part);
    if (node === el.ownerDocument.documentElement) break;
    node = node.parentElement;
  }
  if (parts.length) candidates.push(parts.join(" > "));
  const marker = "data-flashbrowse-probe";
  el.setAttribute(marker, "1");
  const results = candidates.map((candidate) => {
    let count = 0;
    let same = false;
    try {
      const found = root.querySelectorAll(candidate);
      count = found.length;
      for (const element of found) {
        if (element.getAttribute(marker) === "1") { same = true; break; }
      }
    } catch (error) {
      count = -1;
    }
    return { locator: candidate, count: count, same: same };
  });
  el.removeAttribute(marker);
  return { ok: true, candidates: results };
}"##;

/// The expression that tells whether a selector is valid.
fn selector_validation_js(selector: &str) -> String {
    let encoded = serde_json::to_string(selector).unwrap_or_else(|_| "\"\"".to_string());
    let mut expression = String::from("(() => { try { document.querySelectorAll(");
    expression.push_str(&encoded);
    expression.push_str("); return 1; } catch (e) { return 0; } })()");
    expression
}

/// Read the locator candidates out of the in-page answer.
fn parse_locator_candidates(value: &serde_json::Value) -> Vec<LocatorCandidate> {
    let Some(list) = value
        .get("candidates")
        .and_then(serde_json::Value::as_array)
    else {
        return Vec::new();
    };
    list.iter()
        .map(|item| LocatorCandidate {
            locator: item
                .get("locator")
                .and_then(serde_json::Value::as_str)
                .unwrap_or_default()
                .to_string(),
            match_count: item
                .get("count")
                .and_then(serde_json::Value::as_i64)
                .unwrap_or(-1),
            same_element: item
                .get("same")
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(false),
        })
        .collect()
}

impl CdpSession {
    /// Ask the page whether a selector is valid.
    pub(super) async fn validate_selector(&self, selector: &str) -> Result<(), CoreError> {
        let expression = selector_validation_js(selector);
        let response = flashbrowse_cdp::protocol::runtime::evaluate(
            &self.client,
            &self.session_id,
            &expression,
        )
        .await?;
        let valid = response
            .result
            .value
            .as_ref()
            .and_then(serde_json::Value::as_f64)
            .is_some_and(|value| value == 1.0);
        if valid {
            return Ok(());
        }
        Err(CoreError::InvalidSelector {
            selector: selector.to_string(),
            reason: "the browser rejected the selector".to_string(),
        })
    }

    /// Every element of the page that matches a CSS selector.
    ///
    /// The main document and every frame the session knows about are
    /// searched, so a selector reaches the same ground the tree covers.
    pub(super) async fn selector_matches(
        &self,
        selector: &str,
    ) -> Result<crate::driver::SelectorMatches, CoreError> {
        let mut matches = crate::driver::SelectorMatches::default();
        // Every frame of the last tree is searched, including the frames that
        // carry no action id: a frame inside another frame is read but cannot
        // be acted on, and a selector that matches only inside it must not be
        // answered with "no element matches the selector".
        let mut sessions = vec![self.session_id.clone()];
        for session_id in &self.frame_sessions {
            if !sessions.contains(session_id) {
                sessions.push(session_id.clone());
            }
        }
        for session_id in sessions {
            self.matches_in_session(&session_id, selector, &mut matches)
                .await;
        }
        Ok(matches)
    }

    /// Every element of one session that matches the selector, including the
    /// frames that share the document's process.
    async fn matches_in_session(
        &self,
        session_id: &str,
        selector: &str,
        out: &mut crate::driver::SelectorMatches,
    ) {
        if let Ok(root) =
            flashbrowse_cdp::protocol::dom::get_document(&self.client, session_id).await
        {
            self.matches_under(session_id, root.root.node_id, selector, out)
                .await;
        }
        // The frames inside this document that share its process have no
        // session of their own, and a query on the parent document does not
        // cross into them: a selector that matches only inside such a frame
        // used to be answered with "no element matches the selector". A frame
        // in another process has no content document here, so it is skipped
        // and searched in its own session.
        //
        // The frame tree names the frames at every depth, so a frame inside a
        // frame of this process is searched too: the walk used to stop at the
        // children of the main frame.
        let Ok(tree) =
            flashbrowse_cdp::protocol::page::get_frame_tree(&self.client, session_id).await
        else {
            return;
        };
        for child in descendant_frames(&tree.frame_tree) {
            let Ok(owner) = flashbrowse_cdp::protocol::dom::get_frame_owner(
                &self.client,
                session_id,
                &child.id,
            )
            .await
            else {
                continue;
            };
            let Some(owner_backend) = owner.backend_node_id else {
                continue;
            };
            let Ok(Some(document)) =
                flashbrowse_cdp::protocol::dom::describe_frame_owner_content_document(
                    &self.client,
                    session_id,
                    owner_backend,
                )
                .await
            else {
                continue;
            };
            self.matches_under(session_id, document, selector, out)
                .await;
        }
    }

    /// Every element under a node of a session that matches a selector.
    async fn matches_under(
        &self,
        session_id: &str,
        node_id: i64,
        selector: &str,
        out: &mut crate::driver::SelectorMatches,
    ) {
        let Ok(found) = flashbrowse_cdp::protocol::dom::query_selector_all(
            &self.client,
            session_id,
            node_id,
            selector,
        )
        .await
        else {
            return;
        };
        for node_id in found.node_ids {
            out.count = out.count.saturating_add(1);
            let Ok(described) =
                flashbrowse_cdp::protocol::dom::describe_node(&self.client, session_id, node_id)
                    .await
            else {
                continue;
            };
            if let Some(backend) = described.node.backend_node_id {
                // The session is carried with the backend id: the same
                // number names a different element in another session, so
                // the pair is what identifies the match.
                out.push_match(Some(session_id), backend);
            }
        }
    }

    /// The locator candidates of an element, verified in the page.
    pub(super) async fn locator_candidates(
        &self,
        action_id: u32,
    ) -> Result<Vec<LocatorCandidate>, CoreError> {
        let Some(&backend) = self.action_map.get(&action_id) else {
            return Err(CoreError::ActionNotFound(action_id));
        };
        let (dom_session_id, _owner, _out_of_process) = self.frame_for_action(action_id);
        let resolved =
            flashbrowse_cdp::protocol::dom::resolve_node(&self.client, &dom_session_id, backend)
                .await?;
        let Some(object_id) = resolved.object.object_id else {
            return Ok(Vec::new());
        };
        let response = flashbrowse_cdp::protocol::runtime::call_function_on(
            &self.client,
            &dom_session_id,
            &object_id,
            LOCATOR_CANDIDATES_JS,
            Vec::new(),
        )
        .await?;
        let value = response.result.value.unwrap_or(serde_json::Value::Null);
        Ok(parse_locator_candidates(&value))
    }
}

impl BidiSession {
    /// Ask the page whether a selector is valid.
    pub(super) async fn validate_selector(&self, selector: &str) -> Result<(), CoreError> {
        let expression = selector_validation_js(selector);
        let value = self.driver.evaluate(&expression).await?;
        let valid = value.as_f64().is_some_and(|value| value == 1.0);
        if valid {
            return Ok(());
        }
        Err(CoreError::InvalidSelector {
            selector: selector.to_string(),
            reason: "the browser rejected the selector".to_string(),
        })
    }

    /// The matches the accessibility walk found for the pending selector.
    ///
    /// The walk reports every element of the document that matches, and the
    /// ones that are also actionable.
    pub(super) async fn selector_matches(
        &self,
        _selector: &str,
    ) -> Result<crate::driver::SelectorMatches, CoreError> {
        Ok(self.driver.take_selector_matches().await)
    }

    /// The locator candidates of an element, verified in the page.
    pub(super) async fn locator_candidates(
        &self,
        action_id: u32,
    ) -> Result<Vec<LocatorCandidate>, CoreError> {
        let Some(&backend) = self.action_map.get(&action_id) else {
            return Err(CoreError::ActionNotFound(action_id));
        };
        let result = self
            .driver
            .call_backend_function(backend, LOCATOR_CANDIDATES_JS, Vec::new())
            .await?;
        Ok(parse_locator_candidates(&result.value))
    }
}

#[cfg(test)]
mod selector_match_tests {
    use super::resolve_selector_matches;
    use crate::driver::{FrameSession, SelectorMatches};
    use crate::tree::SemanticNode;
    use crate::CoreError;
    use std::collections::HashMap;

    fn node(action_id: u32, role: &str, name: &str) -> SemanticNode {
        SemanticNode {
            action_id: Some(action_id),
            inline_refs: Vec::new(),
            role: role.to_string(),
            name: name.to_string(),
            extras: vec![],
            level: None,
            node_id: action_id.to_string(),
            depth: 0,
        }
    }

    fn frame(session: &str) -> FrameSession {
        FrameSession {
            session_id: session.to_string(),
            owner_backend: Some(7),
            out_of_process: true,
        }
    }

    /// The main frame and the cross-site frame both number a node 42. They
    /// are different elements: the number is only unique inside its own
    /// session, so the session decides which action a match names.
    fn two_frames_with_one_backend_id() -> (
        HashMap<u32, i64>,
        HashMap<u32, FrameSession>,
        Vec<SemanticNode>,
    ) {
        let mut map: HashMap<u32, i64> = HashMap::new();
        map.insert(1, 42);
        map.insert(2, 42);
        let mut frames: HashMap<u32, FrameSession> = HashMap::new();
        frames.insert(2, frame("oopif"));
        let nodes = vec![
            node(1, "link", "Main frame link"),
            node(2, "button", "Frame button"),
        ];
        (map, frames, nodes)
    }

    #[test]
    fn a_frame_match_names_the_action_of_its_own_frame() {
        let (map, frames, nodes) = two_frames_with_one_backend_id();
        let mut matches = SelectorMatches {
            count: 1,
            ..SelectorMatches::default()
        };
        matches.push_match(Some("oopif"), 42);
        let resolved =
            resolve_selector_matches(&matches, &map, &nodes, Some(&frames), "main", "#in")
                .expect("the frame match resolves");
        assert_eq!(
            resolved.action_id, 2,
            "the match belongs to the frame that reported it, not to the main frame action that happens to carry the same number"
        );
        assert_eq!(resolved.name, "Frame button");
        assert_eq!(resolved.frame.as_deref(), Some("oopif"));
    }

    #[test]
    fn a_match_whose_session_has_no_action_is_not_actionable() {
        let (map, frames, nodes) = two_frames_with_one_backend_id();
        let mut matches = SelectorMatches {
            count: 1,
            ..SelectorMatches::default()
        };
        // The number exists, but only in the main frame: a frame match with
        // this number is a different element, and clicking the main frame
        // action instead would act on the wrong element.
        matches.push_match(Some("oopif"), 99);
        let error = resolve_selector_matches(&matches, &map, &nodes, Some(&frames), "main", "#x")
            .expect_err("a frame match with no action of its own");
        assert!(
            matches!(error, CoreError::TargetNotActionable { .. }),
            "unexpected error: {error}"
        );
    }

    #[test]
    fn a_match_without_a_session_is_matched_by_its_backend_id() {
        // Firefox ids are unique across the session, so its matches carry no
        // session and resolve exactly as before.
        let mut map: HashMap<u32, i64> = HashMap::new();
        map.insert(5, 77);
        let nodes = vec![node(5, "button", "Only")];
        let mut matches = SelectorMatches {
            count: 1,
            ..SelectorMatches::default()
        };
        matches.push_match(None, 77);
        let resolved = resolve_selector_matches(&matches, &map, &nodes, None, "main", "#only")
            .expect("the match resolves");
        assert_eq!(resolved.action_id, 5);
        assert!(resolved.frame.is_none());
    }

    #[test]
    fn a_main_frame_match_does_not_borrow_a_frame_action() {
        let (map, frames, nodes) = two_frames_with_one_backend_id();
        let mut matches = SelectorMatches {
            count: 1,
            ..SelectorMatches::default()
        };
        matches.push_match(Some("main"), 42);
        let resolved =
            resolve_selector_matches(&matches, &map, &nodes, Some(&frames), "main", "#m")
                .expect("the main frame match resolves");
        assert_eq!(resolved.action_id, 1);
        assert!(resolved.frame.is_none());
    }
}
