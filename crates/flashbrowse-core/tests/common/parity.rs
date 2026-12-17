//! Helpers for comparing the trees of the two engines.
//!
//! Action ids are session scoped: the same page opened second in a session
//! carries higher ids than the first, and the two engines allocate ids in
//! their own order. Comparing the trees of two engines therefore compares
//! the ids' *roles* in the page: each distinct id is replaced by the rank of
//! its first appearance in the tree being compared.
//!
//! The rank is shared between a `[N]` line and a `Row: [N]` reference that
//! names the same element, so a row reference that points at a different
//! element still shows up as a difference.

#![allow(dead_code)]

use std::collections::HashMap;

/// Replace every `[N]` action reference with `[#rank]`, where the rank is the
/// position of that id's first appearance.
///
/// A bracketed group that is not all digits is page text and is copied
/// through untouched. A page that prints a literal `[0]` is normalized like an
/// action reference: the two are indistinguishable in a rendered line, and
/// both engines print the same page text anyway.
pub fn normalize_action_ids(tree: &str) -> String {
    let mut ranks: HashMap<&str, usize> = HashMap::new();
    let mut out = String::with_capacity(tree.len());
    let bytes = tree.as_bytes();
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'[' {
            let digits_start = index + 1;
            let mut end = digits_start;
            while end < bytes.len() && bytes[end].is_ascii_digit() {
                end += 1;
            }
            if end > digits_start && end < bytes.len() && bytes[end] == b']' {
                let raw = &tree[digits_start..end];
                let next = ranks.len() + 1;
                let rank = *ranks.entry(raw).or_insert(next);
                out.push_str(&format!("[#{rank}]"));
                index = end + 1;
                continue;
            }
        }
        // Copy a whole UTF-8 character, never one byte of one.
        let width = match bytes[index] {
            0x00..=0x7f => 1,
            0xc0..=0xdf => 2,
            0xe0..=0xef => 3,
            _ => 4,
        };
        out.push_str(&tree[index..index + width]);
        index += width;
    }
    out
}

/// The first line that differs, with both sides, so a failure reads like a
/// diff.
pub fn first_difference(left_label: &str, left: &str, right_label: &str, right: &str) -> String {
    let left_lines: Vec<&str> = left.lines().collect();
    let right_lines: Vec<&str> = right.lines().collect();
    for index in 0..left_lines.len().max(right_lines.len()) {
        let want = left_lines.get(index).copied().unwrap_or("<missing>");
        let got = right_lines.get(index).copied().unwrap_or("<missing>");
        if want != got {
            return format!(
                "  line {}: {left_label} {want:?}\n  line {}: {right_label} {got:?}\n  {left_label} {} line(s), {right_label} {}",
                index + 1,
                index + 1,
                left_lines.len(),
                right_lines.len()
            );
        }
    }
    "  the lines agree but the text differs in trailing whitespace".to_string()
}

/// The four numbers of a `@x=..,y=..,w=..,h=..` geometry suffix.
pub fn parse_geometry(line: &str) -> Option<(f64, f64, f64, f64)> {
    let start = line.find("@x=")?;
    let rest = &line[start + 3..];
    let end = rest.find(' ').unwrap_or(rest.len());
    let mut values = [0.0f64; 4];
    for (index, part) in rest[..end].split(',').enumerate() {
        let number = part.rsplit('=').next()?;
        let slot = values.get_mut(index)?;
        *slot = number.parse::<f64>().ok()?;
    }
    Some((values[0], values[1], values[2], values[3]))
}

#[cfg(test)]
mod tests {
    use super::{normalize_action_ids, parse_geometry};

    /// Two session-scoped ids of the same page normalize to the same ranks.
    #[test]
    fn action_ids_normalize_by_first_appearance() {
        let chrome = "  Row: [1] Note | x\n    [173] Link: \"Ana\"\n    [174] Link: \"Bo\"\n";
        let firefox = "  Row: [1] Note | x\n    [175] Link: \"Ana\"\n    [176] Link: \"Bo\"\n";
        assert_eq!(
            normalize_action_ids(chrome),
            normalize_action_ids(firefox),
            "a different session offset must not read as a difference"
        );
    }

    /// A row reference that points at a different element still differs.
    #[test]
    fn row_references_are_compared_by_target() {
        let right = "  Row: [1] Note | x\n    [1] Link: \"Ana\"\n";
        let wrong = "  Row: [1] Note | x\n    [2] Link: \"Ana\"\n";
        assert_ne!(normalize_action_ids(right), normalize_action_ids(wrong));
    }

    /// A bracketed group that is not a number is page text, not an id.
    #[test]
    fn non_numeric_brackets_are_left_alone() {
        assert_eq!(
            normalize_action_ids("  Text: code[a] and [12]\n"),
            "  Text: code[a] and [#1]\n"
        );
    }

    /// Non-ASCII text survives the id walk.
    #[test]
    fn unicode_text_is_copied_whole() {
        assert_eq!(
            normalize_action_ids("  Text: caf\u{e9} [12] - done\n"),
            "  Text: caf\u{e9} [#1] - done\n"
        );
    }

    #[test]
    fn geometry_suffix_parses() {
        let line = "[3] Button: \"Go\" @x=10,y=20,w=30,h=40";
        assert_eq!(parse_geometry(line), Some((10.0, 20.0, 30.0, 40.0)));
    }
}
