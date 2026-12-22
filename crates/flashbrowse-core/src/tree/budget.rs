//! A token budget with a ceiling that holds, and the ladder that spends it.
//!
//! [`estimate_tokens`] is the number [`super::snapshot::SnapshotOptions::auto_outline_tokens`]
//! is compared against. It is a cost model, not a tokenizer: it charges every
//! character class at or above the highest cost measured for that class on a
//! corpus of recorded real pages, so the number it returns is never below the
//! `cl100k_base` count of the text it measured over that corpus, and the
//! caller's ceiling is a ceiling there. The bound, its corpus and its residual
//! risk are stated below and proven by `tests/token_budget.rs`.
//!
//! What it measures against, and why the classes are not a single constant:
//! characters per token spans 2.34 (a landing page of short links) to 4.49
//! (running English prose), and scripts differ by an order of magnitude
//! (Cyrillic 0.56 tokens per character, Ethiopic 3.08). A single
//! `characters / N` rounds the wrong way somewhere: at `characters / 4` the
//! Wikipedia article fixture measured 43,324 real tokens against an estimate
//! of 32,251, so every budget between the two was exceeded silently.
//!
//! The guarantee, stated as a bound the tests prove rather than assert: over
//! the calibration corpus (19 recorded pages in three grammars, plus one
//! synthetic page per script and per shape), `estimate_tokens` is never below
//! the real count and at most 1.49 times it on a recorded page. The same
//! check runs over every one of the 236 recorded rendered trees under
//! `tests/expected_trees` (`tests/estimator_corpus.rs`), where the dearest
//! case is a page written in a non-Latin script, at 2.25 times: a band
//! charges the dearest script it holds. Inside one line the model charges:
//!
//! - 1/4 token per ASCII letter, and 1 token per ASCII digit. Numbers do not
//!   merge into the surrounding token the way words do (`cl100k_base` encodes
//!   ` 1` as two tokens), so the whitespace beside one is charged in full.
//! - 3/4 token per ASCII punctuation character: the text grammar spends five
//!   of them on every line (`[12] Link: "x"`), and they are their own tokens.
//! - 1 token per line, the newline the tokenizer always charges.
//! - A run of letters and digits that is dense (at least a fifth digits, or
//!   case-alternating over 12 characters) costs 1.125 tokens per character:
//!   that is what a hash or a base64 blob costs, and it is the one shape where
//!   a word-shaped model under-counts by 4x.
//! - A run of six or more letters that is at least four fifths capitals is
//!   not a word to the tokenizer, whatever it looks like to a reader: a caps
//!   code word costs 0.45 token per character and a consonant cluster 0.88,
//!   against the 0.25 a word-shaped run is charged. Such a run is charged
//!   0.625 per character when it holds a vowel and 0.9375 when it holds none.
//!   The old word-shaped rate under-counted a page of licence keys, SKUs or
//!   base32 ids by 15 to 42 percent, so a budget between the estimate and the
//!   real count was exceeded with nothing in the payload saying so.
//! - A non-ASCII character costs what its script measured, in ten bands.
//!   Charging every script the dearest band would make a Chinese page deliver
//!   a third of its budget; charging them the cheapest would under-count a
//!   Sinhala page by 2.2x.

use super::node::SemanticNode;

/// Cost units in one token. Every class cost in this module is in these
/// units, so the table is integer arithmetic and the sum is exact.
pub(crate) const UNITS_PER_TOKEN: u64 = 16;

/// One ASCII letter.
const LETTER: u64 = 4;
/// One ASCII digit. `cl100k_base` splits digits into groups of at most three
/// and never merges a single one, so a digit costs a token on its own.
const DIGIT: u64 = 16;
/// One space or tab between words: the tokenizer merges it into the next word.
const SPACE: u64 = 2;
/// A space or tab beside a digit. The merge above does not happen: ` 1` is
/// two tokens, so the space has to be paid for.
const SPACE_NEAR_DIGIT: u64 = 16;
/// One ASCII punctuation or control character.
const PUNCT: u64 = 12;
/// One newline.
const LINE: u64 = 16;
/// One character of a dense run (a hash, a base64 blob, an id).
const DENSE: u64 = 18;
/// One letter of an uppercase run whose letters carry no vowels. `cl100k_base`
/// has no merged token for a consonant cluster, so such a run costs what a
/// hash costs: 0.88 token per character measured on random capitals.
const CAPS_SOLID: u64 = 15;
/// One letter of an uppercase run that has vowels. The tokenizer keeps the
/// word-shaped pieces it has seen there: 0.45 token per character on a
/// repeated caps code word and 0.58 on a vowel-rich run of visible capitals,
/// so it is dearer than a word and nothing like a hash.
const CAPS_WORDLIKE: u64 = 10;

/// Estimated tokens in `text`.
///
/// Rounds up: the number is a ceiling the caller can hold, never a best guess
/// that can be exceeded. See the module documentation for the measured bound.
pub fn estimate_tokens(text: &str) -> usize {
    let units = cost_units(text);
    let tokens = units.div_ceil(UNITS_PER_TOKEN);
    usize::try_from(tokens).unwrap_or(usize::MAX)
}

/// The cost of one rendered line, in units: its characters plus the newline
/// the tokenizer charges for it.
pub(crate) fn line_units(text: &str) -> u64 {
    cost_units(text).saturating_add(LINE)
}

/// The cost of one non-ASCII character, in units.
///
/// The bands are measurements, not guesses: each holds the dearest script
/// inside it with margin, and the split exists because charging one band for
/// everything would either under-count the dearest script by 2.2x or charge
/// the cheapest one four times what it costs.
fn non_ascii_units(c: char) -> u64 {
    match u32::from(c) {
        // Cyrillic: 0.56 tokens per character, the cheapest script measured.
        0x0400..=0x04FF => 10,
        // CJK, kana, Hangul and Thai: 0.67 to 1.12 tokens per character.
        0x1100..=0x11FF | 0x3040..=0x30FF | 0x2E80..=0x9FFF | 0xAC00..=0xD7AF | 0xF900..=0xFAFF => {
            21
        }
        // Greek, Arabic and Thai: 0.90 to 1.07.
        0x0370..=0x03FF | 0x0600..=0x06FF | 0x0E00..=0x0E7F => 21,
        // Hebrew: 1.36.
        0x0590..=0x05FF => 24,
        // Accented Latin (French, German, Polish, Vietnamese): 2.4 to 3.4 when
        // the character is inside a word of otherwise ASCII letters, because
        // the merge breaks there.
        0x00A0..=0x024F | 0x1E00..=0x1EFF => 28,
        // Fullwidth and halfwidth forms: 2.0.
        0xFF00..=0xFFEF => 34,
        // General punctuation, arrows, mathematical operators, box drawing:
        // 1.64 to 1.75.
        0x2000..=0x2BFF => 29,
        // Ethiopic: 3.08, the dearest script measured.
        0x1200..=0x137F => 55,
        // Devanagari and Bengali: 1.27 and 1.48.
        0x0900..=0x09FF => 27,
        // The rest of the BMP: Indic and South-East Asian scripts, Georgian,
        // Armenian, Khmer, Tibetan, Myanmar, from 1.6 to 2.3.
        _ if u32::from(c) < 0x1_0000 => 40,
        // Astral planes: emoji measured 2.67, and nothing there is cheaper.
        _ => 64,
    }
}

/// What one alphanumeric run costs, in units.
///
/// A word-shaped run is charged four units a letter because the tokenizer
/// merges it. A run that is not word-shaped is not: an all-caps code, a
/// consonant cluster or a base32 id costs between 0.5 and 1 token per
/// character, so charging 0.25 there under-counts by up to 3.5 times and lets
/// a budget through. `upper` and `vowels` decide which band a run is in.
fn run_units(letters: u64, digits: u64, case_changes: u64, upper: u64, vowels: u64) -> u64 {
    let len = letters.saturating_add(digits);
    if len == 0 {
        return 0;
    }
    let base = letters
        .saturating_mul(LETTER)
        .saturating_add(digits.saturating_mul(DIGIT));
    let digit_heavy = len >= 6 && digits.saturating_mul(5) >= len;
    let case_heavy = len >= 12 && case_changes.saturating_mul(3) >= len;
    if digit_heavy || case_heavy {
        return base.max(len.saturating_mul(DENSE));
    }
    // Four fifths of the letters capitals, over at least six of them: an
    // acronym or a code rather than a word. A run with no vowel at all is the
    // dearer of the two measured bands.
    if letters >= 6 && upper.saturating_mul(5) >= letters.saturating_mul(4) {
        let per_letter = if vowels == 0 {
            CAPS_SOLID
        } else {
            CAPS_WORDLIKE
        };
        let caps = letters
            .saturating_mul(per_letter)
            .saturating_add(digits.saturating_mul(DIGIT));
        return base.max(caps);
    }
    base
}

/// The cost of `text` in units of [`UNITS_PER_TOKEN`], the sum
/// [`estimate_tokens`] rounds up from.
pub(crate) fn cost_units(text: &str) -> u64 {
    let mut total: u64 = 0;
    let mut letters: u64 = 0;
    let mut digits: u64 = 0;
    let mut case_changes: u64 = 0;
    let mut upper: u64 = 0;
    let mut vowels: u64 = 0;
    let mut run_has_letter = false;
    let mut last_upper = false;
    let mut prev_digit = false;
    // Spaces already charged at the word rate. A digit on the far side of
    // them turns each into a full token, so the difference is added then.
    let mut pending_spaces: u64 = 0;

    for c in text.chars() {
        if c.is_ascii_alphanumeric() {
            if c.is_ascii_digit() {
                if pending_spaces > 0 {
                    total = total
                        .saturating_add(pending_spaces.saturating_mul(SPACE_NEAR_DIGIT - SPACE));
                    pending_spaces = 0;
                }
                digits = digits.saturating_add(1);
                prev_digit = true;
                run_has_letter = false;
            } else {
                let upper_case = c.is_ascii_uppercase();
                if upper_case {
                    upper = upper.saturating_add(1);
                }
                if matches!(c.to_ascii_lowercase(), 'a' | 'e' | 'i' | 'o' | 'u' | 'y') {
                    vowels = vowels.saturating_add(1);
                }
                if run_has_letter && upper_case != last_upper {
                    case_changes = case_changes.saturating_add(1);
                }
                last_upper = upper_case;
                run_has_letter = true;
                letters = letters.saturating_add(1);
                prev_digit = false;
                pending_spaces = 0;
            }
            continue;
        }
        if letters > 0 || digits > 0 {
            total = total.saturating_add(run_units(letters, digits, case_changes, upper, vowels));
            letters = 0;
            digits = 0;
            case_changes = 0;
            upper = 0;
            vowels = 0;
            run_has_letter = false;
        }
        if c == '\n' {
            total = total.saturating_add(LINE);
            pending_spaces = 0;
            prev_digit = false;
        } else if c == ' ' || c == '\t' {
            total = total.saturating_add(if prev_digit { SPACE_NEAR_DIGIT } else { SPACE });
            pending_spaces = if prev_digit {
                0
            } else {
                pending_spaces.saturating_add(1)
            };
        } else if c.is_ascii() {
            total = total.saturating_add(PUNCT);
            pending_spaces = 0;
            prev_digit = false;
        } else {
            total = total.saturating_add(non_ascii_units(c));
            pending_spaces = 0;
            prev_digit = false;
        }
    }
    total.saturating_add(run_units(letters, digits, case_changes, upper, vowels))
}

/// How a plan asks the renderer for one node's line: the node's index and the
/// node, or `None` when nothing about it renders.
pub(crate) type LineFn<'a> = dyn Fn(usize, &SemanticNode) -> Option<(String, usize)> + 'a;

/// One rendered line and what it costs.
pub(crate) struct PlanLine {
    pub(crate) text: String,
    pub(crate) units: u64,
}

/// Every line a render of the tree emits, indexed by node, with the running
/// totals a page needs to cut at a subtree boundary without re-rendering.
pub(crate) struct LinePlan {
    lines: Vec<Option<PlanLine>>,
    prefix_units: Vec<u64>,
    prefix_lines: Vec<usize>,
    subtree_end: Vec<usize>,
    len: usize,
}

impl LinePlan {
    /// Build the plan for one tree.
    ///
    /// `line` is the renderer's per-node function, so a plan and a render say
    /// the same thing about the same node; `indent` is the string one level of
    /// nesting adds (empty for a flat render).
    pub(crate) fn new(nodes: &[SemanticNode], line: &LineFn<'_>, indent: &str) -> Self {
        let len = nodes.len();
        let mut lines: Vec<Option<PlanLine>> = Vec::with_capacity(len);
        let mut prefix_units: Vec<u64> = Vec::with_capacity(len.saturating_add(1));
        let mut prefix_lines: Vec<usize> = Vec::with_capacity(len.saturating_add(1));
        prefix_units.push(0);
        prefix_lines.push(0);
        for (index, node) in nodes.iter().enumerate() {
            let rendered = line(index, node).map(|(text, _)| {
                let text = if indent.is_empty() {
                    text
                } else {
                    let mut indented = String::new();
                    for _ in 0..node.depth.min(128) {
                        indented.push_str(indent);
                    }
                    indented.push_str(&text);
                    indented
                };
                let units = line_units(&text);
                PlanLine { text, units }
            });
            let units = rendered.as_ref().map(|l| l.units).unwrap_or(0);
            let last_units = prefix_units.last().copied().unwrap_or(0);
            let last_lines = prefix_lines.last().copied().unwrap_or(0);
            prefix_units.push(last_units.saturating_add(units));
            prefix_lines.push(last_lines.saturating_add(usize::from(rendered.is_some())));
            lines.push(rendered);
        }
        let subtree_end = subtree_ends(nodes);
        Self {
            lines,
            prefix_units,
            prefix_lines,
            subtree_end,
            len,
        }
    }

    /// The number of nodes the plan covers.
    pub(crate) fn len(&self) -> usize {
        self.len
    }

    /// The first node after the subtree rooted at `index`.
    pub(crate) fn subtree_end(&self, index: usize) -> usize {
        self.subtree_end.get(index).copied().unwrap_or(self.len)
    }

    /// The rendered line of one node.
    pub(crate) fn line(&self, index: usize) -> Option<&PlanLine> {
        self.lines.get(index).and_then(|l| l.as_ref())
    }

    /// The cost of the nodes in `start..end`.
    pub(crate) fn units(&self, start: usize, end: usize) -> u64 {
        let end = end.min(self.len);
        let start = start.min(end);
        let after = self.prefix_units.get(end).copied().unwrap_or(0);
        let before = self.prefix_units.get(start).copied().unwrap_or(0);
        after.saturating_sub(before)
    }

    /// The 1-based line number of the first rendered line at or after
    /// `index`, which is what a page cursor names.
    pub(crate) fn line_number(&self, index: usize) -> usize {
        let before = self
            .prefix_lines
            .get(index.min(self.len))
            .copied()
            .unwrap_or(0);
        before.saturating_add(1)
    }

    /// The first node at or after `index` whose line renders, if any.
    pub(crate) fn next_rendered(&self, index: usize) -> Option<usize> {
        (index.min(self.len)..self.len)
            .find(|i| self.lines.get(*i).is_some_and(|line| line.is_some()))
    }

    /// The node index a 1-based line number starts at.
    pub(crate) fn node_at_line(&self, line: usize) -> usize {
        if line <= 1 {
            return 0;
        }
        // The first index whose prefix count reaches `line - 1`.
        let target = line.saturating_sub(1);
        let mut low = 0usize;
        let mut high = self.len;
        while low < high {
            let mid = low.saturating_add(high) / 2;
            let seen = self.prefix_lines.get(mid).copied().unwrap_or(0);
            if seen < target {
                low = mid.saturating_add(1);
            } else {
                high = mid;
            }
        }
        low.min(self.len)
    }

    /// The number of rendered lines in `start..end`.
    pub(crate) fn line_count(&self, start: usize, end: usize) -> usize {
        let end = end.min(self.len);
        let start = start.min(end);
        let after = self.prefix_lines.get(end).copied().unwrap_or(0);
        let before = self.prefix_lines.get(start).copied().unwrap_or(0);
        after.saturating_sub(before)
    }
}

/// The end index of every node's subtree, in one pass.
fn subtree_ends(nodes: &[SemanticNode]) -> Vec<usize> {
    let len = nodes.len();
    let mut ends = vec![len; len];
    let mut open: Vec<usize> = Vec::new();
    for (index, node) in nodes.iter().enumerate() {
        while let Some(top) = open.last().copied() {
            let top_depth = nodes.get(top).map(|n| n.depth).unwrap_or(0);
            if top_depth >= node.depth {
                if let Some(slot) = ends.get_mut(top) {
                    *slot = index;
                }
                open.pop();
            } else {
                break;
            }
        }
        open.push(index);
    }
    ends
}

/// One page of a tree: the ancestor lines above it, a contiguous run of
/// complete subtrees, and where the next page starts.
#[derive(Debug, Default, Clone)]
pub(crate) struct PagePlan {
    /// Ancestor nodes whose lines are printed above the page for context.
    pub(crate) path: Vec<usize>,
    /// The first node of the contiguous body.
    pub(crate) body_start: usize,
    /// The node after the last node of the body.
    pub(crate) body_end: usize,
    /// The first node the next page delivers, if any is left.
    pub(crate) next: Option<usize>,
}

/// The ancestors of `index`, outermost first.
///
/// A page that starts in the middle of a tree prints the containers above it
/// so the region keeps its place: a table row with no table heading is not
/// readable.
fn ancestor_path(nodes: &[SemanticNode], index: usize) -> Vec<usize> {
    let mut path: Vec<usize> = Vec::new();
    let Some(start) = nodes.get(index) else {
        return path;
    };
    let mut limit = start.depth;
    let mut cursor = index;
    while cursor > 0 {
        cursor = cursor.saturating_sub(1);
        let Some(candidate) = nodes.get(cursor) else {
            break;
        };
        if candidate.depth < limit {
            path.push(cursor);
            limit = candidate.depth;
            if limit == 0 {
                break;
            }
        }
    }
    path.reverse();
    path
}

/// The cost of the container lines a page has to print above its body when it
/// starts at `start`.
pub(crate) fn context_units(nodes: &[SemanticNode], plan: &LinePlan, start: usize) -> u64 {
    ancestor_path(nodes, start)
        .into_iter()
        .map(|index| plan.units(index, index.saturating_add(1)))
        .fold(0u64, u64::saturating_add)
}

/// Cut one page out of the plan, in `budget` units.
///
/// The page takes whole subtrees in document order. A subtree that does not
/// fit on its own is walked into: its line becomes context and its children
/// are tried instead, so a page always delivers complete subtrees and a page
/// of a tree that cannot fit anything still says what it saw. `None` when not
/// one line fits.
pub(crate) fn plan_page(
    nodes: &[SemanticNode],
    plan: &LinePlan,
    start: usize,
    budget: u64,
) -> Option<PagePlan> {
    if plan.len() == 0 {
        return None;
    }
    let body_start = start.min(plan.len());
    // The containers above the page are context; they are printed above it
    // because they are outside the body range.
    let path: Vec<usize> = ancestor_path(nodes, body_start);
    let mut used: u64 = 0;
    for index in path.iter().copied() {
        used = used.saturating_add(plan.units(index, index.saturating_add(1)));
    }
    if used > budget {
        return None;
    }
    let mut cursor = body_start;
    let mut delivered = false;
    while cursor < plan.len() {
        let end = plan.subtree_end(cursor);
        let whole = plan.units(cursor, end);
        if used.saturating_add(whole) <= budget {
            used = used.saturating_add(whole);
            cursor = end;
            delivered = true;
            continue;
        }
        // The whole subtree does not fit. If it has children, take its own
        // line (it sits inside the body range, so its children follow it in
        // document order) and try them one at a time: a page that can hold
        // part of a section is worth more than a page that holds none of it.
        if end > cursor.saturating_add(1) {
            let own = plan.units(cursor, cursor.saturating_add(1));
            if used.saturating_add(own) > budget {
                break;
            }
            used = used.saturating_add(own);
            cursor = cursor.saturating_add(1);
            // A page made only of container lines is still a page: the
            // descent happens exactly when no complete subtree fits, and the
            // old code reported the whole cut as empty here, which is how a
            // pager could deliver nothing for a budget that had room.
            delivered = true;
            continue;
        }
        break;
    }
    if !delivered {
        return None;
    }
    let next = if cursor < plan.len() {
        Some(cursor)
    } else {
        None
    };
    Some(PagePlan {
        path,
        body_start,
        body_end: cursor,
        next,
    })
}

/// The lines a page renders, in document order.
pub(crate) fn page_lines<'a>(plan: &'a LinePlan, page: &PagePlan) -> Vec<(usize, &'a str)> {
    let mut out: Vec<(usize, &'a str)> = Vec::new();
    for index in page.path.iter().copied() {
        if index >= page.body_start {
            continue;
        }
        if let Some(line) = plan.line(index) {
            out.push((index, line.text.as_str()));
        }
    }
    for index in page.body_start..page.body_end {
        if let Some(line) = plan.line(index) {
            out.push((index, line.text.as_str()));
        }
    }
    out
}
