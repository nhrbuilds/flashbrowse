//! Structural section discovery for opt-in outline snapshots.
//!
//! Handles are derived from the compressed document order, so rendering an
//! outline and drilling into one of its sections use the same mapping without
//! changing the full action map.

use super::SemanticNode;

pub(crate) fn is_section(role: &str) -> bool {
    matches!(
        role,
        "main"
            | "navigation"
            | "banner"
            | "contentinfo"
            | "complementary"
            | "region"
            | "article"
            | "form"
            | "dialog"
            | "table"
            | "iframe"
    )
}

pub(crate) fn section_indices(nodes: &[SemanticNode]) -> Vec<usize> {
    nodes
        .iter()
        .enumerate()
        .filter_map(|(index, node)| is_section(&node.role).then_some(index))
        .collect()
}

pub(crate) fn subtree_end(nodes: &[SemanticNode], start: usize) -> usize {
    let Some(base) = nodes.get(start).map(|node| node.depth) else {
        return start;
    };
    let mut end = start.saturating_add(1);
    while let Some(node) = nodes.get(end) {
        if node.depth <= base {
            break;
        }
        end = end.saturating_add(1);
    }
    end
}

pub(crate) fn scope_range(
    nodes: &[SemanticNode],
    target: Option<u32>,
    section: Option<u32>,
) -> Option<(usize, usize)> {
    if let Some(target) = target {
        return Some(
            nodes
                .iter()
                .position(|node| node.action_id == Some(target))
                .map(|start| (start, subtree_end(nodes, start)))
                .unwrap_or((0, 0)),
        );
    }
    section.map(|handle| {
        section_indices(nodes)
            .get(handle.saturating_sub(1) as usize)
            .copied()
            .map(|start| (start, subtree_end(nodes, start)))
            .unwrap_or((0, 0))
    })
}

pub(crate) fn scope_path(nodes: &[SemanticNode], scope: Option<(usize, usize)>) -> Vec<usize> {
    let Some((start, _)) = scope.filter(|(start, _)| *start > 0) else {
        return Vec::new();
    };
    let mut path = Vec::new();
    let mut limit = nodes.get(start).map(|node| node.depth).unwrap_or(0);
    let mut index = start;
    while index > 0 {
        index = index.saturating_sub(1);
        let Some(candidate) = nodes.get(index) else {
            break;
        };
        if candidate.depth < limit {
            path.push(index);
            limit = candidate.depth;
            if limit == 0 {
                break;
            }
        }
    }
    path
}

#[cfg(test)]
mod tests {
    use super::{scope_path, scope_range, section_indices};
    use crate::tree::SemanticNode;

    fn node(role: &str, depth: usize, action_id: Option<u32>) -> SemanticNode {
        SemanticNode {
            action_id,
            inline_refs: Vec::new(),
            role: role.to_string(),
            name: role.to_string(),
            extras: Vec::new(),
            level: None,
            node_id: format!("{role}-{depth}"),
            depth,
        }
    }

    #[test]
    fn handles_and_scopes_follow_compressed_document_order() {
        let nodes = vec![
            node("navigation", 0, None),
            node("link", 1, Some(4)),
            node("main", 0, None),
            node("heading", 1, None),
            node("table", 1, None),
            node("button", 2, Some(8)),
            node("text", 0, None),
        ];
        assert_eq!(section_indices(&nodes), vec![0, 2, 4]);
        assert_eq!(scope_range(&nodes, None, Some(2)), Some((2, 6)));
        assert_eq!(scope_range(&nodes, Some(8), None), Some((5, 6)));
        assert_eq!(scope_range(&nodes, None, Some(4)), Some((0, 0)));
        assert_eq!(scope_path(&nodes, Some((5, 6))), vec![4, 2]);
    }
}
