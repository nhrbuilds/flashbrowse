//! Session-scoped action IDs.
//!
//! The compressor numbers a tree 1..N. Those numbers are local to one
//! tree: the next tree starts at 1 again, and Chromium recycles its
//! backend node ids across navigations. An agent that kept the number 3
//! from a previous page therefore acted on a completely different element,
//! silently.
//!
//! This module gives every document its own block of action IDs. A document
//! that is not the first one of the session therefore starts above the IDs
//! the previous document used, so an ID from an earlier document is simply
//! not in the map any more and acting on it fails with ActionNotFound
//! instead of writing into a different element.

use std::collections::HashMap;

/// The session ran out of action IDs.
///
/// This is an explicit failure, never a wrap and never a panic: a wrapped ID
/// would silently point at another element, which is the bug this block
/// allocator exists to prevent.
#[derive(Debug, thiserror::Error)]
pub enum ActionIdError {
    /// No action ID is left for the session.
    #[error("the session action id space is exhausted")]
    Exhausted,
}

/// The action ID space of one session.
///
/// Each document gets its own block of IDs. The block of the first document
/// starts at 1, so a single-page session keeps the familiar numbering; every
/// later document starts above everything the previous documents used.
#[derive(Debug, Clone, Default)]
pub struct ActionIdSpace {
    /// The identity of the document the current block belongs to.
    document: Option<u64>,
    /// The URL of that document, used when the identity is only a fallback.
    document_url: Option<String>,
    /// The number of IDs used before the current block starts.
    ///
    /// A local ID 1 becomes the session ID base + 1.
    base: u32,
    /// The number of IDs used before the next block starts.
    next_base: u32,
    /// The block of every document the session has seen.
    ///
    /// A document that is left and later opened again keeps its block, so
    /// the action IDs of that document still resolve. Without this, a tab
    /// that is switched away from and back would get a new block, and every
    /// ID printed for it would stop working.
    blocks: HashMap<u64, u32>,
}

/// The state of the action ID space, as a caller has to remember it.
///
/// The CLI detaches the browser after open and re-attaches it in a later
/// process for act. The space therefore has to survive the process
/// boundary, or the IDs printed by open would not resolve in act.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ActionIdSpaceState {
    /// The identity of the document the current block belongs to.
    pub document: Option<u64>,
    /// The URL of that document.
    #[serde(default)]
    pub document_url: Option<String>,
    /// The number of IDs used before the current block starts.
    pub base: u32,
    /// The number of IDs used before the next block starts.
    pub next_base: u32,
}

impl ActionIdSpace {
    /// A fresh space. The first document starts at local ID 1.
    pub fn new() -> Self {
        Self {
            document: None,
            document_url: None,
            base: 0,
            next_base: 0,
            blocks: HashMap::new(),
        }
    }

    /// The state a later process has to restore.
    pub fn state(&self) -> ActionIdSpaceState {
        ActionIdSpaceState {
            document: self.document,
            document_url: self.document_url.clone(),
            base: self.base,
            next_base: self.next_base,
        }
    }

    /// Restore a space from a remembered state.
    pub fn from_state(state: ActionIdSpaceState) -> Self {
        let mut blocks = HashMap::new();
        if let Some(document) = state.document {
            blocks.insert(document, state.base);
        }
        Self {
            document: state.document,
            document_url: state.document_url,
            base: state.base,
            next_base: state.next_base,
            blocks,
        }
    }

    /// The offset the given document IDs start at.
    ///
    /// A document the session has not seen before starts a new block, above
    /// every ID the previous documents used. The same document keeps its
    /// block, so an element keeps its number for as long as its document
    /// lives.
    pub fn offset_for(&mut self, document: u64, url: &str) -> u32 {
        if self.same_document(document, url) {
            return self.base;
        }
        // A document the session has seen before keeps the block it had, so
        // the IDs printed for it still resolve when it is opened again.
        if let Some(&base) = self.blocks.get(&document) {
            self.document = Some(document);
            self.document_url = Some(url.to_string());
            self.base = base;
            return base;
        }
        if self.blocks.len() >= MAX_TRACKED_DOCUMENTS {
            // The session has seen a lot of documents. The blocks of the
            // oldest ones are dropped, so the memory of a long session
            // stays bounded. A document that is opened again after this
            // gets a new block, and its old IDs stop working.
            self.blocks.clear();
        }
        let base = self.next_base;
        // The block reserves at least one ID, so a document that has no
        // actionable element still keeps its own range and two documents
        // never hand out the same ID.
        self.next_base = self.next_base.max(base.saturating_add(1));
        self.blocks.insert(document, base);
        self.document = Some(document);
        self.document_url = Some(url.to_string());
        self.base = base;
        base
    }

    /// Whether the given document is the one the current block belongs to.
    fn same_document(&self, document: u64, url: &str) -> bool {
        let Some(current) = self.document else {
            return false;
        };
        if current == document {
            return true;
        }
        // A fallback identity (the page could not be read) is only good for
        // the URL it was made for. Two processes that read the same page
        // agree on the URL, so the block survives the process boundary.
        is_fallback(current) && is_fallback(document) && self.document_url.as_deref() == Some(url)
    }

    /// The offset a local ID has to be shifted by.
    pub fn offset(&self) -> u32 {
        self.base
    }

    /// Reserve the IDs the tree just used.
    ///
    /// count is the highest local action ID the tree carried. The next
    /// document starts above it, so no ID is ever handed out twice.
    pub fn commit(&mut self, count: u32) -> Result<(), ActionIdError> {
        let used = self
            .base
            .checked_add(count)
            .ok_or(ActionIdError::Exhausted)?;
        // A rebuild of the same document can carry fewer IDs than the one
        // before it. The next block must still start above every ID this
        // document has ever used, so an ID is never handed out twice.
        if used > self.next_base {
            self.next_base = used;
        }
        Ok(())
    }
}

/// Shift the action IDs of a compressed tree onto the session blocks.
///
/// The compressor numbers a tree 1..N. Every local ID is shifted by the
/// block offset of the document the tree belongs to, so the IDs of two
/// documents never overlap and an ID from an earlier document is not in the
/// map any more.
///
/// The shift is uniform, so an element keeps its ID for as long as its
/// document lives, and the numbering of the first document of a session
/// stays the familiar 1..N.
pub fn shift_node_ids(
    nodes: &mut [crate::tree::SemanticNode],
    offset: u32,
) -> Result<(), ActionIdError> {
    for node in nodes.iter_mut() {
        if let Some(id) = node.action_id.as_mut() {
            *id = id.checked_add(offset).ok_or(ActionIdError::Exhausted)?;
        }
    }
    Ok(())
}

/// Shift a compressed tree and its action map onto the session blocks.
pub fn shift_action_ids(
    nodes: &mut [crate::tree::SemanticNode],
    map: &mut crate::tree::ActionMap,
    offset: u32,
) -> Result<(), ActionIdError> {
    shift_node_ids(nodes, offset)?;
    let previous = std::mem::take(map);
    for (id, backend) in previous {
        let shifted = id.checked_add(offset).ok_or(ActionIdError::Exhausted)?;
        map.insert(shifted, backend);
    }
    Ok(())
}

/// The highest local action ID a tree carries.
pub fn highest_local_id(nodes: &[crate::tree::SemanticNode]) -> u32 {
    nodes
        .iter()
        .filter_map(|node| node.action_id)
        .max()
        .unwrap_or(0)
}

/// The state of the document keyer, as a caller has to remember it.
///
/// The keyer keeps the last origin it could read, so a page that cannot be
/// evaluated keeps the identity of the document it was on. A process that
/// re-attaches has to start from that state, or it would hand the document a
/// new identity and the action IDs would move.
#[derive(Debug, Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct DocumentKeyerState {
    /// The last document origin that could be read.
    pub last_origin: Option<f64>,
    /// The URL the last origin was read at.
    pub last_url: String,
}

/// The whole action ID state of a session, as it survives a process boundary.
///
/// The CLI detaches the browser after open and re-attaches it in a later
/// process for act. The action IDs the first process printed have to resolve
/// in the second one, so the space and the keyer have to be remembered.
#[derive(Debug, Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct ActionSpaceSnapshot {
    /// The blocks of action IDs the session handed out.
    pub space: ActionIdSpaceState,
    /// The identity of the document the session is on.
    pub keyer: DocumentKeyerState,
}

/// The identity of the document a tree was taken from.
///
/// The key must be stable for one document and different for the next one.
/// It is read from performance.timeOrigin, which every document reports and
/// which changes on every document load. It does NOT change on an in-page
/// route change, because that is the same document.
///
/// The key depends only on what the page reports, never on a counter that
/// lives in the process. Two processes that attach to the same browser and
/// read the same document therefore compute the same key, so a session that
/// is detached and re-attached recognizes the document it was on.
#[derive(Debug, Default)]
pub struct DocumentKeyer {
    /// The last document origin that could be read.
    last_origin: Option<f64>,
    /// The URL the last origin was read at.
    last_url: String,
}

impl DocumentKeyer {
    /// A fresh keyer.
    pub fn new() -> Self {
        Self {
            last_origin: None,
            last_url: String::new(),
        }
    }

    /// The state a later process has to restore.
    pub fn state(&self) -> DocumentKeyerState {
        DocumentKeyerState {
            last_origin: self.last_origin,
            last_url: self.last_url.clone(),
        }
    }

    /// Restore a keyer from a remembered state.
    pub fn from_state(state: DocumentKeyerState) -> Self {
        Self {
            last_origin: state.last_origin,
            last_url: state.last_url,
        }
    }

    /// The key of the current document.
    ///
    /// time_origin is performance.timeOrigin, when the page could be
    /// evaluated. url is the current page URL.
    ///
    /// When the page cannot be evaluated, the last origin that could be read
    /// is reused for the same URL, so a transient evaluation failure does not
    /// make the session think it is on a new document. A URL that was never
    /// seen with a readable origin gets a key of its own, derived from the
    /// URL alone, so two processes agree on it.
    pub fn key(&mut self, time_origin: Option<f64>, url: &str) -> u64 {
        match time_origin {
            Some(origin) => {
                self.last_origin = Some(origin);
                self.last_url = url.to_string();
                origin_key(origin)
            }
            None => match self.last_origin {
                Some(origin) if self.last_url == url => origin_key(origin),
                _ => fallback_key(url),
            },
        }
    }
}

/// Domain separator for a timeOrigin based key.
const DOMAIN_TIME_ORIGIN: u8 = 0x01;
/// Domain separator for a fallback key.
const DOMAIN_FALLBACK: u8 = 0x02;

/// How many documents the session remembers the block of.
///
/// A long session can open thousands of documents, and every one of them
/// would otherwise keep its block forever.
const MAX_TRACKED_DOCUMENTS: usize = 256;

/// The bit that marks a key as a fallback identity.
const FALLBACK_BIT: u64 = 1 << 63;

/// Whether a key is a fallback identity.
pub fn is_fallback(key: u64) -> bool {
    key & FALLBACK_BIT != 0
}

/// The key of a document that reported its origin.
fn origin_key(origin: f64) -> u64 {
    let bits = origin.to_bits();
    // The fallback bit is cleared, so a key that happens to hash into it is
    // never mistaken for a fallback identity.
    mix(&[&[DOMAIN_TIME_ORIGIN], &bits.to_le_bytes()]) & !FALLBACK_BIT
}

/// The key of a document that could not be read.
///
/// It is derived from the URL alone, so two processes that look at the same
/// URL agree on it, and it never collides with an origin based key.
fn fallback_key(url: &str) -> u64 {
    mix(&[&[DOMAIN_FALLBACK], url.as_bytes()]) | FALLBACK_BIT
}

/// FNV-1a over the parts of a key.
fn mix(parts: &[&[u8]]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for part in parts {
        for &byte in *part {
            hash ^= u64::from(byte);
            hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        }
    }
    hash
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_first_document_keeps_the_familiar_numbering() {
        let mut space = ActionIdSpace::new();
        assert_eq!(space.offset_for(7, "https://a/"), 0);
    }

    #[test]
    fn a_second_document_starts_above_the_first() {
        let mut space = ActionIdSpace::new();
        space.offset_for(7, "https://a/");
        space.commit(3).expect("commit");
        assert_eq!(space.offset_for(8, "https://b/"), 3);
    }

    #[test]
    fn the_same_document_keeps_its_block() {
        let mut space = ActionIdSpace::new();
        space.offset_for(7, "https://a/");
        space.commit(3).expect("commit");
        assert_eq!(space.offset_for(7, "https://a/"), 0);
    }

    #[test]
    fn a_state_survives_a_process_boundary() {
        let mut space = ActionIdSpace::new();
        space.offset_for(7, "https://a/");
        space.commit(3).expect("commit");
        let state = space.state();
        let mut restored = ActionIdSpace::from_state(state);
        assert_eq!(restored.offset_for(7, "https://a/"), 0);
    }

    #[test]
    fn a_restored_space_starts_a_new_document_above_the_old_one() {
        let mut space = ActionIdSpace::new();
        space.offset_for(7, "https://a/");
        space.commit(3).expect("commit");
        let state = space.state();
        let mut restored = ActionIdSpace::from_state(state);
        assert_eq!(restored.offset_for(8, "https://b/"), 3);
    }

    #[test]
    fn a_fallback_document_keeps_its_block_across_a_process_boundary() {
        let mut space = ActionIdSpace::new();
        let key = fallback_key("https://a/");
        space.offset_for(key, "https://a/");
        space.commit(3).expect("commit");
        let state = space.state();
        let mut restored = ActionIdSpace::from_state(state);
        assert_eq!(
            restored.offset_for(fallback_key("https://a/"), "https://a/"),
            0
        );
    }

    #[test]
    fn a_fallback_document_of_another_url_gets_its_own_block() {
        let mut space = ActionIdSpace::new();
        space.offset_for(fallback_key("https://a/"), "https://a/");
        space.commit(3).expect("commit");
        assert_eq!(
            space.offset_for(fallback_key("https://b/"), "https://b/"),
            3
        );
    }

    #[test]
    fn one_document_keeps_its_key_across_reads() {
        let mut keyer = DocumentKeyer::new();
        let first = keyer.key(Some(1234.5), "https://example.com/");
        let second = keyer.key(Some(1234.5), "https://example.com/");
        assert_eq!(first, second);
    }

    #[test]
    fn a_new_document_gets_a_new_key() {
        let mut keyer = DocumentKeyer::new();
        let first = keyer.key(Some(1234.5), "https://example.com/");
        let second = keyer.key(Some(9999.5), "https://example.com/");
        assert_ne!(first, second);
    }

    #[test]
    fn a_second_process_reading_the_same_document_gets_the_same_key() {
        let mut first = DocumentKeyer::new();
        let mut second = DocumentKeyer::new();
        assert_eq!(
            first.key(Some(1234.5), "https://example.com/"),
            second.key(Some(1234.5), "https://example.com/")
        );
    }

    #[test]
    fn a_failed_read_does_not_renumber_the_same_page() {
        let mut keyer = DocumentKeyer::new();
        let first = keyer.key(Some(1234.5), "https://example.com/");
        let second = keyer.key(None, "https://example.com/");
        assert_eq!(first, second);
    }

    #[test]
    fn a_failed_read_on_a_new_page_gets_its_own_key() {
        let mut keyer = DocumentKeyer::new();
        let first = keyer.key(None, "https://example.com/one");
        let second = keyer.key(None, "https://example.com/two");
        assert_ne!(first, second);
    }

    #[test]
    fn a_fallback_key_never_collides_with_an_origin_key() {
        let mut keyer = DocumentKeyer::new();
        let origin = keyer.key(Some(1234.5), "https://example.com/");
        let fallback = keyer.key(None, "https://example.com/other");
        assert!(!is_fallback(origin));
        assert!(is_fallback(fallback));
    }
}
