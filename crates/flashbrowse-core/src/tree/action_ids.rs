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

/// One document's reserved block of session IDs.
///
/// `base` is the offset the document's local IDs are shifted by and
/// `capacity` the number of local IDs the block can absorb. A local ID L of
/// this document becomes the session ID `base + L`; that stays inside the
/// block only while `L <= capacity`. Beyond the capacity the IDs would
/// overlap the block of the next document, so a document that grows past
/// its block is moved to a fresh one instead.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct BlockAllocation {
    base: u32,
    capacity: u32,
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
    /// The block of every document the session has seen, oldest first.
    ///
    /// A document that is left and later opened again keeps its block, so
    /// the action IDs of that document still resolve. Without this, a tab
    /// that is switched away from and back would get a new block, and every
    /// ID printed for it would stop working.
    ///
    /// The order is also the eviction order: the current document is always
    /// the last entry, and the oldest one is dropped first when the session
    /// has tracked more documents than it keeps blocks for.
    blocks: Vec<(u64, BlockAllocation)>,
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
    /// The block of every tracked document, oldest first.
    ///
    /// One entry is `(document, base, capacity)`. A record written before
    /// the field existed simply carries none, and the reader rebuilds the
    /// single block it can know from `document`, `base` and `next_base`.
    #[serde(default)]
    pub blocks: Vec<(u64, u32, u32)>,
}

impl ActionIdSpace {
    /// A fresh space. The first document starts at local ID 1.
    pub fn new() -> Self {
        Self {
            document: None,
            document_url: None,
            base: 0,
            next_base: 0,
            blocks: Vec::new(),
        }
    }

    /// The state a later process has to restore.
    pub fn state(&self) -> ActionIdSpaceState {
        ActionIdSpaceState {
            document: self.document,
            document_url: self.document_url.clone(),
            base: self.base,
            next_base: self.next_base,
            blocks: self
                .blocks
                .iter()
                .map(|(document, block)| (*document, block.base, block.capacity))
                .collect(),
        }
    }

    /// Restore a space from a remembered state.
    ///
    /// A state without a block list (a record written before the blocks were
    /// persisted) still restores the one block it described: the current
    /// document, spanning everything below `next_base`.
    pub fn from_state(state: ActionIdSpaceState) -> Self {
        let mut blocks: Vec<(u64, BlockAllocation)> = state
            .blocks
            .into_iter()
            .map(|(document, base, capacity)| {
                (
                    document,
                    BlockAllocation {
                        base,
                        capacity: capacity.max(1),
                    },
                )
            })
            .collect();
        if blocks.is_empty() {
            if let Some(document) = state.document {
                let capacity = state.next_base.saturating_sub(state.base).max(1);
                blocks.push((
                    document,
                    BlockAllocation {
                        base: state.base,
                        capacity,
                    },
                ));
            }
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
    ///
    /// `local_ids` is the highest local action ID the tree of this document
    /// carries. A document that has grown past the capacity its block
    /// reserved would hand out IDs that overlap the block of the next
    /// document, so it is moved to a fresh block above everything the
    /// session has used instead.
    pub fn offset_for(&mut self, document: u64, url: &str, local_ids: u32) -> u32 {
        if self.same_document(document, url) {
            let capacity = self
                .blocks
                .last()
                .map(|(_, block)| block.capacity)
                .unwrap_or(u32::MAX);
            if local_ids > capacity {
                // The stale entry is replaced by the fresh block, so the
                // old extent is forgotten and never handed out again.
                if let Some(position) = self
                    .blocks
                    .iter()
                    .rposition(|(tracked, _)| *tracked == document)
                {
                    self.blocks.remove(position);
                }
                return self.allocate_fresh_block(document, url);
            }
            return self.base;
        }
        // A document the session has seen before keeps the block it had, so
        // the IDs printed for it still resolve when it is opened again.
        if let Some(position) = self
            .blocks
            .iter()
            .position(|(tracked, _)| *tracked == document)
        {
            match self.blocks.get(position).map(|(_, block)| *block) {
                Some(block) if local_ids <= block.capacity => {
                    // Touch the entry: the current document is the last one,
                    // so a recently used block outlives an unused one when
                    // the session runs out of tracked documents.
                    let entry = self.blocks.remove(position);
                    self.blocks.push(entry);
                    self.document = Some(document);
                    self.document_url = Some(url.to_string());
                    self.base = block.base;
                    return block.base;
                }
                // The document grew past the block it had. Its new IDs would
                // overlap the block of the document after it, so it moves to
                // a fresh block above everything the session has used. The
                // IDs it printed before stop resolving, which is the safe
                // direction: they fail with ActionNotFound instead of
                // reaching a foreign element.
                Some(_) => {
                    let _ = self.blocks.remove(position);
                    return self.allocate_fresh_block(document, url);
                }
                // The position came from this vector, so this cannot happen;
                // a fresh block is still the safe answer.
                None => {}
            }
        }
        self.evict_oldest_blocks();
        self.allocate_fresh_block(document, url)
    }

    /// Reserve a fresh block for `document` above every ID the session used.
    fn allocate_fresh_block(&mut self, document: u64, url: &str) -> u32 {
        let base = self.next_base;
        // The block reserves at least one ID, so a document that has no
        // actionable element still keeps its own range and two documents
        // never hand out the same ID.
        self.next_base = self.next_base.max(base.saturating_add(1));
        self.blocks
            .push((document, BlockAllocation { base, capacity: 1 }));
        self.document = Some(document);
        self.document_url = Some(url.to_string());
        self.base = base;
        base
    }

    /// Drop the oldest blocks until a new document can be tracked.
    ///
    /// The session remembers the block of every document it has seen, and a
    /// long session opens thousands of them. The oldest block is dropped
    /// one at a time, so the documents an agent recently worked with keep
    /// their IDs; the current document is the last entry and outlives the
    /// rest.
    fn evict_oldest_blocks(&mut self) {
        while self.blocks.len() >= MAX_TRACKED_DOCUMENTS {
            self.blocks.remove(0);
        }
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
    #[allow(dead_code)] // the block's base, part of the persisted shape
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
        // The current document's block is the last entry, and it now spans
        // `count` local IDs. The capacity is what a later revisit compares
        // the tree against: growth past it moves the document to a fresh
        // block instead of overlapping the next document's IDs.
        if let Some((_, block)) = self.blocks.last_mut() {
            block.capacity = block.capacity.max(count);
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
        shift_inline_refs(node, offset)?;
    }
    Ok(())
}

/// Shift the `[N]` references embedded in a row's text.
///
/// The references are recorded structurally, so a `[1]` the page itself
/// prints in a cell stays a literal `[1]` while the number this tree handed
/// out moves with the rest of its document.
fn shift_inline_refs(
    node: &mut crate::tree::SemanticNode,
    offset: u32,
) -> Result<(), ActionIdError> {
    use std::fmt::Write as _;

    if node.inline_refs.is_empty() || offset == 0 {
        return Ok(());
    }
    let mut name = String::with_capacity(node.name.len().saturating_add(16));
    let mut refs = Vec::with_capacity(node.inline_refs.len());
    let mut cursor = 0usize;
    for reference in &node.inline_refs {
        let old_id = reference.id;
        let new_id = old_id.checked_add(offset).ok_or(ActionIdError::Exhausted)?;
        // `[`, the digits, and `]`.
        let width = 2usize.saturating_add(decimal_digits(old_id));
        let Some(end) = reference.offset.checked_add(width) else {
            return Ok(());
        };
        // The name and the offsets are written together, so a mismatch means
        // the name was changed by something other than this renderer. Leave
        // it alone rather than rewrite the wrong characters.
        let expected = format!("[{old_id}]");
        if node.name.get(reference.offset..end) != Some(expected.as_str()) {
            return Ok(());
        }
        let Some(prefix) = node.name.get(cursor..reference.offset) else {
            return Ok(());
        };
        name.push_str(prefix);
        let new_offset = name.len();
        name.push('[');
        write!(name, "{new_id}").map_err(|_| ActionIdError::Exhausted)?;
        name.push(']');
        refs.push(crate::tree::InlineActionRef {
            offset: new_offset,
            id: new_id,
        });
        cursor = end;
    }
    let Some(rest) = node.name.get(cursor..) else {
        return Ok(());
    };
    name.push_str(rest);
    node.name = name;
    node.inline_refs = refs;
    Ok(())
}

/// Digits in a decimal action ID (`0` has one).
fn decimal_digits(id: u32) -> usize {
    let mut value = id;
    let mut digits = 1usize;
    while value >= 10 {
        value /= 10;
        digits = digits.saturating_add(1);
    }
    digits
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

/// Every action ID a tree hands out, in document order.
///
/// A node that is rendered on its own contributes its own ID; a cell that is
/// folded into a row line contributes the `[N]` reference in that line. Both
/// are IDs an agent can act on, so both belong in the order.
pub fn ordered_action_ids(nodes: &[crate::tree::SemanticNode]) -> Vec<u32> {
    let mut ids = Vec::new();
    for node in nodes {
        if let Some(id) = node.action_id {
            ids.push(id);
        }
        ids.extend(node.inline_refs.iter().map(|reference| reference.id));
    }
    ids
}

/// How the action IDs of a live page differ from the ones a tree printed.
///
/// The numbers are positional, so a page that gained or lost an actionable
/// element hands the same numbers to different elements: every ID below the
/// change now names its neighbour. The two shapes below are the two ways a
/// printed list can stop describing the page.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActionOrderChange {
    /// The page has a different number of action IDs.
    Count {
        /// How many the printed tree carried.
        printed: usize,
        /// How many the live page carries.
        live: usize,
    },
    /// One position in the list names a different action ID.
    Order {
        /// The position (1 based) where the two lists disagree.
        position: usize,
        /// The action ID the printed tree had there.
        printed: u32,
        /// The action ID the live page has there.
        live: u32,
    },
}

impl ActionOrderChange {
    /// The sentence that tells a caller what moved.
    pub fn detail(&self) -> String {
        match self {
            Self::Count { printed, live } => format!(
                "the page carried {printed} action id(s) when the tree was printed and carries {live} now"
            ),
            Self::Order {
                position,
                printed,
                live,
            } => format!(
                "position {position} of the tree held action id [{printed}] and holds [{live}] now, so the numbers name other elements"
            ),
        }
    }
}

/// Compare the IDs a printed tree handed out with the IDs of the live page.
///
/// `printed` is [`ordered_action_ids`] of the tree the caller saw; `live` is
/// the same list rebuilt from the page just before an action. The order is
/// what makes the comparison mean something: an insertion above an element
/// moves that element's number, so the two lists disagree even when the
/// element itself is unchanged.
///
/// Only the IDs are compared, never page text: a ticker or a live feed row
/// changes text constantly without moving a single ID, and a check that
/// refused those would refuse legitimate actions. An insertion and a removal
/// that cancel each other out (same count, same positions) is the one change
/// this cannot see; an engine gives no cheaper evidence for it, and the
/// alternative, hashing the text, would refuse the legitimate case instead.
pub fn check_action_id_order(printed: &[u32], live: &[u32]) -> Result<(), ActionOrderChange> {
    if printed.len() != live.len() {
        return Err(ActionOrderChange::Count {
            printed: printed.len(),
            live: live.len(),
        });
    }
    for (position, (printed_id, live_id)) in printed.iter().zip(live).enumerate() {
        if printed_id != live_id {
            return Err(ActionOrderChange::Order {
                position: position.saturating_add(1),
                printed: *printed_id,
                live: *live_id,
            });
        }
    }
    Ok(())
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
#[non_exhaustive]
pub struct ActionSpaceSnapshot {
    /// The blocks of action IDs the session handed out.
    pub space: ActionIdSpaceState,
    /// The identity of the document the session is on.
    pub keyer: DocumentKeyerState,
    /// The action IDs of the tree this snapshot was taken with, in document
    /// order.
    ///
    /// A later process rebuilds the tree before it acts, and compares the IDs
    /// it derives against this list. The cloned browser keeps the same
    /// document, so the same list means every printed ID still names the
    /// element it named; a different list means the page moved under the
    /// numbers and the action is refused. A record written before the field
    /// existed carries none, and then no comparison is made.
    #[serde(default)]
    pub ids: Vec<u32>,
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
        assert_eq!(space.offset_for(7, "https://a/", 0), 0);
    }

    #[test]
    fn a_second_document_starts_above_the_first() {
        let mut space = ActionIdSpace::new();
        space.offset_for(7, "https://a/", 0);
        space.commit(3).expect("commit");
        assert_eq!(space.offset_for(8, "https://b/", 0), 3);
    }

    #[test]
    fn the_same_document_keeps_its_block() {
        let mut space = ActionIdSpace::new();
        space.offset_for(7, "https://a/", 0);
        space.commit(3).expect("commit");
        assert_eq!(space.offset_for(7, "https://a/", 3), 0);
    }

    #[test]
    fn a_state_survives_a_process_boundary() {
        let mut space = ActionIdSpace::new();
        space.offset_for(7, "https://a/", 0);
        space.commit(3).expect("commit");
        let state = space.state();
        let mut restored = ActionIdSpace::from_state(state);
        assert_eq!(restored.offset_for(7, "https://a/", 3), 0);
    }

    #[test]
    fn a_restored_space_starts_a_new_document_above_the_old_one() {
        let mut space = ActionIdSpace::new();
        space.offset_for(7, "https://a/", 0);
        space.commit(3).expect("commit");
        let state = space.state();
        let mut restored = ActionIdSpace::from_state(state);
        assert_eq!(restored.offset_for(8, "https://b/", 0), 3);
    }

    #[test]
    fn a_revisited_document_that_grew_gets_a_fresh_block() {
        // FLAS-4 Bug 3.2: document A commits 3 IDs, document B takes 4..8,
        // and a revisit of A that now renders 5 interactive elements used to
        // shift onto 1..5, colliding with B's 4 and 5. The grown document
        // has to move above everything the session used instead.
        let mut space = ActionIdSpace::new();
        space.offset_for(1, "https://a/", 0);
        space.commit(3).expect("commit");
        space.offset_for(2, "https://b/", 0);
        space.commit(5).expect("commit");
        assert_eq!(space.offset_for(1, "https://a/", 5), 8);
        space.commit(5).expect("commit");
        // The next document starts above the fresh block too.
        assert_eq!(space.offset_for(3, "https://c/", 0), 13);
    }

    #[test]
    fn a_revisited_document_that_still_fits_keeps_its_block() {
        let mut space = ActionIdSpace::new();
        space.offset_for(1, "https://a/", 0);
        space.commit(3).expect("commit");
        space.offset_for(2, "https://b/", 0);
        space.commit(5).expect("commit");
        assert_eq!(space.offset_for(1, "https://a/", 3), 0);
    }

    #[test]
    fn a_grown_document_never_overlaps_the_neighbor_ids() {
        let mut space = ActionIdSpace::new();
        space.offset_for(1, "https://a/", 0);
        space.commit(3).expect("commit");
        space.offset_for(2, "https://b/", 0);
        space.commit(5).expect("commit");
        let base = space.offset_for(1, "https://a/", 5);
        // Document B owns session IDs 4..=8; the grown document A may not
        // use any of them.
        for local in 1..=5u32 {
            let session_id = base + local;
            assert!(
                !(4..=8).contains(&session_id),
                "local {local} shifted to {session_id}, which document B owns"
            );
        }
    }

    #[test]
    fn a_restored_space_keeps_every_document_block() {
        // FLAS-4 Bug 3.2, part 2: the block table used to be dropped at the
        // process boundary, so a tab that was switched away from and back
        // got a new block and every ID printed for it stopped working.
        let mut space = ActionIdSpace::new();
        space.offset_for(1, "https://a/", 0);
        space.commit(3).expect("commit");
        space.offset_for(2, "https://b/", 0);
        space.commit(5).expect("commit");
        space.offset_for(3, "https://c/", 0);
        space.commit(2).expect("commit");
        let mut restored = ActionIdSpace::from_state(space.state());
        assert_eq!(restored.offset_for(2, "https://b/", 5), 3);
        assert_eq!(restored.offset_for(1, "https://a/", 3), 0);
        assert_eq!(restored.offset_for(3, "https://c/", 2), 8);
    }

    #[test]
    fn a_state_without_a_block_list_still_restores_the_current_block() {
        // A record written before the blocks were persisted carries only the
        // current document. Its extent is everything below next_base.
        let state = ActionIdSpaceState {
            document: Some(7),
            document_url: Some("https://a/".to_string()),
            base: 0,
            next_base: 3,
            blocks: Vec::new(),
        };
        let mut restored = ActionIdSpace::from_state(state);
        assert_eq!(restored.offset_for(7, "https://a/", 3), 0);
        assert_eq!(restored.offset_for(8, "https://b/", 0), 3);
    }

    #[test]
    fn eviction_drops_the_oldest_block_first() {
        // FLAS-4 Bug 3.2, part 3: the block table used to be cleared all at
        // once at the document cap, evicting recently active tabs too.
        let mut space = ActionIdSpace::new();
        for document in 0..MAX_TRACKED_DOCUMENTS as u64 {
            space.offset_for(document, "https://x/", 1);
            space.commit(1).expect("commit");
        }
        // Touch the first document so it is the most recently used one.
        space.offset_for(0, "https://x/", 1);
        space.offset_for(MAX_TRACKED_DOCUMENTS as u64, "https://x/", 0);
        space.commit(1).expect("commit");
        // The recently used block survived; the oldest one did not.
        assert_eq!(space.offset_for(0, "https://x/", 1), 0);
        assert_eq!(
            space.offset_for(1, "https://x/", 1) + 1,
            space.next_base,
            "an evicted document gets a fresh block above the current one"
        );
        assert_eq!(space.blocks.len(), MAX_TRACKED_DOCUMENTS);
    }

    #[test]
    fn a_fallback_document_keeps_its_block_across_a_process_boundary() {
        let mut space = ActionIdSpace::new();
        let key = fallback_key("https://a/");
        space.offset_for(key, "https://a/", 0);
        space.commit(3).expect("commit");
        let state = space.state();
        let mut restored = ActionIdSpace::from_state(state);
        assert_eq!(
            restored.offset_for(fallback_key("https://a/"), "https://a/", 3),
            0
        );
    }

    #[test]
    fn a_fallback_document_of_another_url_gets_its_own_block() {
        let mut space = ActionIdSpace::new();
        space.offset_for(fallback_key("https://a/"), "https://a/", 0);
        space.commit(3).expect("commit");
        assert_eq!(
            space.offset_for(fallback_key("https://b/"), "https://b/", 0),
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

    #[test]
    fn the_ordered_ids_are_the_ids_the_tree_hands_out() {
        let nodes = vec![
            node(Some(1), &[]),
            node(None, &[]),
            node(Some(2), &[(3, 3)]),
        ];
        assert_eq!(ordered_action_ids(&nodes), vec![1, 2, 3]);
    }

    #[test]
    fn the_same_ordered_ids_pass() {
        assert_eq!(check_action_id_order(&[1, 2, 3], &[1, 2, 3]), Ok(()));
        assert_eq!(check_action_id_order(&[], &[]), Ok(()));
    }

    #[test]
    fn an_id_that_was_added_is_a_count_change() {
        // FLAS-37 F3: a promo link in a rotating banner appeared above the
        // element, so the published number now names its neighbour.
        let change = check_action_id_order(&[1, 2, 3], &[1, 2, 3, 4]).expect_err("the tree grew");
        assert_eq!(
            change,
            ActionOrderChange::Count {
                printed: 3,
                live: 4
            }
        );
        let detail = change.detail();
        assert!(detail.contains('3') && detail.contains('4'), "{detail}");
        let refusal = crate::session::CoreError::ActionTreeMoved { detail };
        let message = refusal.to_string();
        assert!(
            message.contains("moved") && message.contains("open"),
            "the refusal must say the tree moved and name the way out: {message}"
        );
    }

    #[test]
    fn an_id_that_was_removed_is_a_count_change() {
        let change = check_action_id_order(&[1, 2, 3], &[1, 2]).expect_err("the tree shrank");
        assert_eq!(
            change,
            ActionOrderChange::Count {
                printed: 3,
                live: 2
            }
        );
    }

    #[test]
    fn a_position_that_names_another_id_is_an_order_change() {
        // The same count, a different document block: every number moved.
        let change = check_action_id_order(&[1, 2], &[3, 4]).expect_err("the block moved");
        assert_eq!(
            change,
            ActionOrderChange::Order {
                position: 1,
                printed: 1,
                live: 3
            }
        );
        assert!(
            change.detail().contains("[1]") && change.detail().contains("[3]"),
            "{}",
            change.detail()
        );
    }

    #[test]
    fn the_snapshot_carries_the_ordered_ids_across_the_wire() {
        let snapshot = ActionSpaceSnapshot {
            space: ActionIdSpaceState::default(),
            keyer: DocumentKeyerState::default(),
            ids: vec![1, 2, 3],
        };
        let json = serde_json::to_string(&snapshot).expect("serialize");
        let restored: ActionSpaceSnapshot = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(restored, snapshot);
        assert_eq!(restored.ids, vec![1, 2, 3]);
    }

    #[test]
    fn a_snapshot_written_without_ids_restores_with_none() {
        let json = r#"{"space":{"document":null,"base":0,"next_base":0},"keyer":{"last_origin":null,"last_url":""}}"#;
        let restored: ActionSpaceSnapshot = serde_json::from_str(json).expect("deserialize");
        assert!(restored.ids.is_empty());
    }

    fn node(action_id: Option<u32>, refs: &[(u32, usize)]) -> crate::tree::SemanticNode {
        crate::tree::SemanticNode {
            action_id,
            inline_refs: refs
                .iter()
                .map(|(id, offset)| crate::tree::InlineActionRef {
                    id: *id,
                    offset: *offset,
                })
                .collect(),
            role: "link".to_string(),
            name: String::new(),
            extras: Vec::new(),
            level: None,
            node_id: String::new(),
            depth: 0,
        }
    }
}
