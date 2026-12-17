//! Search the compressed tree for text or a pattern.
//!
//! The point is to find an element without reading the whole tree, so a
//! search returns the matching lines with their action ids, and says how
//! many matches there were in total.

use regex::Regex;

use crate::tree::node::SemanticNode;

/// What to search for.
#[derive(Debug, Clone)]
pub struct SearchOptions {
    /// The text or the pattern to look for.
    pub query: String,
    /// Treat the query as a regular expression instead of plain text.
    pub regex: bool,
    /// Only match nodes with this role.
    pub role: Option<String>,
    /// The most hits to return.
    ///
    /// A limit is a maximum, not a switch: 0 returns no hits at all, and
    /// `usize::MAX` is the value that means no limit.
    pub limit: usize,
}

impl Default for SearchOptions {
    /// A search that returns every hit.
    fn default() -> Self {
        Self {
            query: String::new(),
            regex: false,
            role: None,
            limit: usize::MAX,
        }
    }
}

/// One matching node.
#[derive(Debug, Clone)]
pub struct SearchHit {
    /// The action id of the node, when it has one.
    pub action_id: Option<u32>,
    /// The role of the node.
    pub role: String,
    /// The accessible name of the node.
    pub name: String,
    /// The depth of the node in the tree.
    pub depth: usize,
}

/// The hits, and how many there were.
#[derive(Debug, Clone, Default)]
pub struct SearchResults {
    /// The hits that were returned.
    pub hits: Vec<SearchHit>,
    /// Every match, even the ones a limit cut off.
    pub total_matches: usize,
    /// True when a limit cut the hits short.
    pub truncated: bool,
}

/// A search pattern that could not be compiled.
#[derive(Debug, thiserror::Error)]
#[error("invalid regular expression: {reason}")]
pub struct InvalidPattern {
    /// The pattern that failed.
    pub pattern: String,
    /// Why it failed.
    pub reason: String,
}

/// Search the tree.
///
/// A plain text search is a case-insensitive substring of the node name. A
/// regular expression search is a regular expression over the node name, and
/// an invalid pattern is an error, never a silent empty result.
pub fn search_tree(
    nodes: &[SemanticNode],
    options: &SearchOptions,
) -> Result<SearchResults, InvalidPattern> {
    let pattern = if options.regex {
        Some(Regex::new(&options.query).map_err(|error| InvalidPattern {
            pattern: options.query.clone(),
            reason: error.to_string(),
        })?)
    } else {
        None
    };
    let needle = options.query.to_lowercase();
    let role_filter = options.role.as_ref().map(|role| role.to_lowercase());

    let mut results = SearchResults::default();
    for node in nodes {
        if let Some(role) = &role_filter {
            if !node.role.to_lowercase().eq_ignore_ascii_case(role) {
                continue;
            }
        }
        let matched = match &pattern {
            Some(pattern) => pattern.is_match(&node.name),
            None => node.name.to_lowercase().contains(&needle),
        };
        if !matched {
            continue;
        }
        results.total_matches = results.total_matches.saturating_add(1);
        if results.hits.len() >= options.limit {
            results.truncated = true;
            continue;
        }
        results.hits.push(SearchHit {
            action_id: node.action_id,
            role: node.role.clone(),
            name: node.name.clone(),
            depth: node.depth,
        });
    }
    Ok(results)
}

#[cfg(test)]
mod tests {
    use super::{search_tree, SearchOptions};
    use crate::tree::node::SemanticNode;

    fn node(id: Option<u32>, role: &str, name: &str) -> SemanticNode {
        SemanticNode {
            action_id: id,
            inline_refs: Vec::new(),
            role: role.to_string(),
            name: name.to_string(),
            extras: vec![],
            level: None,
            node_id: "1".to_string(),
            depth: 0,
        }
    }

    #[test]
    fn a_text_search_is_a_case_insensitive_substring() {
        let nodes = vec![
            node(Some(1), "button", "Sign In"),
            node(Some(2), "link", "Documentation"),
        ];
        let options = SearchOptions {
            query: "sign".to_string(),
            ..SearchOptions::default()
        };
        let results = search_tree(&nodes, &options).expect("search");
        assert_eq!(results.total_matches, 1);
        assert_eq!(results.hits.len(), 1);
        assert_eq!(results.hits[0].action_id, Some(1));
    }

    #[test]
    fn a_role_filter_narrows_the_search() {
        let nodes = vec![
            node(Some(1), "button", "Save"),
            node(Some(2), "link", "Save"),
        ];
        let options = SearchOptions {
            query: "save".to_string(),
            role: Some("button".to_string()),
            ..SearchOptions::default()
        };
        let results = search_tree(&nodes, &options).expect("search");
        assert_eq!(results.total_matches, 1);
        assert_eq!(results.hits[0].role, "button");
    }

    #[test]
    fn a_limit_truncates_and_says_so() {
        let nodes = vec![
            node(Some(1), "button", "Save"),
            node(Some(2), "button", "Save"),
            node(Some(3), "button", "Save"),
        ];
        let options = SearchOptions {
            query: "save".to_string(),
            limit: 2,
            ..SearchOptions::default()
        };
        let results = search_tree(&nodes, &options).expect("search");
        assert_eq!(results.total_matches, 3);
        assert_eq!(results.hits.len(), 2);
        assert!(results.truncated);
    }

    #[test]
    fn a_limit_of_zero_returns_no_hits_and_still_counts_the_matches() {
        let nodes = vec![
            node(Some(1), "button", "Save"),
            node(Some(2), "button", "Save"),
        ];
        let options = SearchOptions {
            query: "save".to_string(),
            limit: 0,
            ..SearchOptions::default()
        };
        let results = search_tree(&nodes, &options).expect("search");
        assert_eq!(results.total_matches, 2, "the matches are still counted");
        assert!(results.hits.is_empty(), "a limit of 0 returns no hits");
        assert!(results.truncated, "the result says the hits were cut short");
    }

    #[test]
    fn an_invalid_pattern_is_an_error() {
        let nodes = vec![node(Some(1), "button", "Save")];
        let options = SearchOptions {
            query: "(".to_string(),
            regex: true,
            ..SearchOptions::default()
        };
        let error = search_tree(&nodes, &options).expect_err("an invalid pattern");
        assert_eq!(error.pattern, "(");
    }

    #[test]
    fn a_pattern_matches_a_regular_expression() {
        let nodes = vec![
            node(Some(1), "button", "Order 42"),
            node(Some(2), "button", "Order 7"),
        ];
        let options = SearchOptions {
            query: "Order [0-9]+".to_string(),
            regex: true,
            ..SearchOptions::default()
        };
        let results = search_tree(&nodes, &options).expect("search");
        assert_eq!(results.total_matches, 2);
    }
}
