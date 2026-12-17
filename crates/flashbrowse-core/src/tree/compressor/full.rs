use super::*;

/// Full tree: every non-ignored node, document order, standard action IDs.
pub(super) fn compress_full(nodes: &[AXNode]) -> (Vec<SemanticNode>, ActionMap) {
    let mut out: Vec<SemanticNode> = Vec::with_capacity(nodes.len());
    let mut map: ActionMap = HashMap::new();
    let mut next_id = Some(1u32);

    let mut parent_of: FastMap<&str, &str> = fast_map(0);
    let mut role_of: FastMap<&str, String> = fast_map(nodes.len());
    let mut children_of: FastMap<&str, Vec<&str>> = fast_map(0);
    let mut index: FastMap<&str, &AXNode> = fast_map(nodes.len());
    // Full mode renders every non-ignored node including `InlineTextBox`, so it
    // passes `prune: false` and keeps bailing on any visible-node duplicate.
    if has_ownership_breaking_duplicate(nodes, false) {
        return render_unlinked_nodes(nodes);
    }
    for n in nodes {
        role_of.insert(n.node_id.as_str(), ax_role(n));
        index.insert(n.node_id.as_str(), n);
        for child in &n.child_ids {
            parent_of.insert(child.as_str(), n.node_id.as_str());
            children_of
                .entry(n.node_id.as_str())
                .or_default()
                .push(child.as_str());
        }
    }

    let Some(depths) = forest_depths(nodes, &parent_of) else {
        return render_unlinked_nodes(nodes);
    };
    let ordered = document_order(nodes, &children_of, &parent_of, &index);

    let mut id_of_node: FastMap<&str, u32> = fast_map(0);
    for node in &ordered {
        if node.ignored {
            continue;
        }
        let role = role_of
            .get(node.node_id.as_str())
            .map(String::as_str)
            .unwrap_or("");
        if !ACTIONABLE_ROLES.contains(&role) {
            continue;
        }
        // A frame inside another frame is read but not actionable: an action
        // there needs the offset of the frame it lives in composed with its
        // own, so the node carries no action id.
        if node.prop_bool("nestedFrame") {
            continue;
        }
        let Some(backend_node_id) = node.backend_node_id else {
            continue;
        };
        let Some(id) = next_id else { break };
        next_id = id.checked_add(1);
        map.insert(id, backend_node_id);
        id_of_node.insert(node.node_id.as_str(), id);
    }

    for node in &ordered {
        if node.ignored {
            continue;
        }
        let role = role_of
            .get(node.node_id.as_str())
            .map(String::as_str)
            .unwrap_or("");
        let mut name = ax_name(node);
        if name.is_empty() && derives_name_from_children(role) {
            name = derive_name(node.node_id.as_str(), &children_of, &index, &role_of);
        }
        let depth = depths
            .get(node.node_id.as_str())
            .copied()
            .unwrap_or_default();
        let extras = ax_extras(node, role);
        if ACTIONABLE_ROLES.contains(&role) {
            if let Some(&id) = id_of_node.get(node.node_id.as_str()) {
                if name.is_empty() {
                    name = "(unlabeled)".to_string();
                }
                out.push(SemanticNode {
                    action_id: Some(id),
                    inline_refs: Vec::new(),
                    role: role.to_string(),
                    name,
                    extras,
                    level: ax_level(node),
                    node_id: node.node_id.clone(),
                    depth,
                });
                continue;
            }
        }
        out.push(SemanticNode {
            action_id: None,
            inline_refs: Vec::new(),
            level: ax_level(node),
            role: role.to_string(),
            name,
            extras,
            node_id: node.node_id.clone(),
            depth,
        });
    }

    let rendered = {
        let emitted: FastSet<&str> = out.iter().map(|n| n.node_id.as_str()).collect();
        rendered_depths(&ordered, &parent_of, &emitted)
    };
    for node in out.iter_mut() {
        node.depth = rendered.get(node.node_id.as_str()).copied().unwrap_or(0);
    }

    (out, map)
}
