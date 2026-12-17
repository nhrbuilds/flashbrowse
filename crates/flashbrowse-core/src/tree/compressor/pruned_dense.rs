//! The dense compressor: one pass over a flat, indexed copy of the tree.
//!
//! The crate denies `clippy::indexing_slicing` and
//! `clippy::arithmetic_side_effects` because most code here builds strings
//! from page data, where an unchecked index is a crash on a hostile page.
//! This module is the exception, and the reason is that every index it uses
//! comes from arrays the constructor built and validated: `child_offsets` is
//! `len + 1` long and non-decreasing, `parent` and `depths` are `len` long,
//! and a graph that does not fit those shapes makes `DenseTree::new` return
//! `None`, which sends the whole page through the sparse path. The module is
//! one data structure plus the walk over it, so the exemption is asserted at
//! the module and proven by the tests below (`a_malformed_graph_falls_back`
//! and `the_dense_and_sparse_paths_render_the_same_tree`).
#![allow(clippy::indexing_slicing, clippy::arithmetic_side_effects)]

use super::*;
use std::borrow::Cow;

struct DenseTree<'a> {
    nodes: &'a [AXNode],
    index: FastMap<&'a str, usize>,
    child_offsets: Vec<usize>,
    children: Vec<usize>,
    parent: Vec<Option<usize>>,
    roles: Vec<Cow<'a, str>>,
    names: Vec<Cow<'a, str>>,
    ordered: Vec<usize>,
    depths: Vec<usize>,
}

impl<'a> DenseTree<'a> {
    fn new(nodes: &'a [AXNode]) -> Option<Self> {
        let mut index: FastMap<&str, usize> = fast_map(nodes.len());
        for (i, node) in nodes.iter().enumerate() {
            if index.insert(node.node_id.as_str(), i).is_some() {
                return None;
            }
        }
        let mut child_offsets = Vec::with_capacity(nodes.len().saturating_add(1));
        child_offsets.push(0usize);
        for node in nodes {
            let next = child_offsets
                .last()
                .copied()
                .unwrap_or(0)
                .saturating_add(node.child_ids.len());
            child_offsets.push(next);
        }
        let mut children = vec![0usize; child_offsets[nodes.len()]];
        let mut parent: Vec<Option<usize>> = vec![None; nodes.len()];
        for (i, node) in nodes.iter().enumerate() {
            for (slot, child) in node.child_ids.iter().enumerate() {
                let child = *index.get(child.as_str())?;
                children[child_offsets[i] + slot] = child;
                parent[child] = Some(i);
            }
        }
        let mut roles = Vec::with_capacity(nodes.len());
        let mut names = Vec::with_capacity(nodes.len());
        for node in nodes {
            roles.push(ax_role_cow(node));
            names.push(ax_name_cow(node));
        }
        let ordered = document_order(nodes.len(), &child_offsets, &children, &parent);
        let depths = forest_depths(nodes.len(), &parent)?;
        Some(Self {
            nodes,
            index,
            child_offsets,
            children,
            parent,
            roles,
            names,
            ordered,
            depths,
        })
    }

    fn role(&self, i: usize) -> &str {
        self.roles.get(i).map(Cow::as_ref).unwrap_or("")
    }

    fn name(&self, i: usize) -> &str {
        self.names.get(i).map(Cow::as_ref).unwrap_or("")
    }

    fn node(&self, i: usize) -> &AXNode {
        &self.nodes[i]
    }

    fn children(&self, i: usize) -> &[usize] {
        &self.children[self.child_offsets[i]..self.child_offsets[i + 1]]
    }
}

fn document_order(
    len: usize,
    offsets: &[usize],
    children: &[usize],
    parent: &[Option<usize>],
) -> Vec<usize> {
    let mut visited = vec![false; len];
    let mut ordered = Vec::with_capacity(len);
    let mut stack: Vec<usize> = (0..len).filter(|i| parent[*i].is_none()).collect();
    stack.reverse();
    while let Some(i) = stack.pop() {
        if visited[i] {
            continue;
        }
        visited[i] = true;
        ordered.push(i);
        for child in children[offsets[i]..offsets[i + 1]].iter().rev() {
            if !visited[*child] {
                stack.push(*child);
            }
        }
    }
    for (i, seen) in visited.iter_mut().enumerate() {
        if !*seen {
            *seen = true;
            ordered.push(i);
        }
    }
    ordered
}

fn forest_depths(len: usize, parent: &[Option<usize>]) -> Option<Vec<usize>> {
    let mut depths: Vec<Option<usize>> = vec![None; len];
    let mut path = Vec::new();
    for start in 0..len {
        let mut current = start;
        let mut depth = loop {
            if let Some(depth) = depths[current] {
                break depth;
            }
            let Some(next) = parent[current] else {
                depths[current] = Some(0);
                break 0;
            };
            if path.len() >= len {
                return None;
            }
            path.push(current);
            current = next;
        };
        while let Some(i) = path.pop() {
            depth = depth.checked_add(1)?;
            depths[i] = Some(depth);
        }
    }
    depths.into_iter().collect()
}

fn derive_parts(tree: &DenseTree, start: usize) -> (String, Vec<usize>) {
    let mut text = String::new();
    let mut sources = Vec::with_capacity(4);
    let mut stack: Vec<(usize, bool)> = tree
        .children(start)
        .iter()
        .rev()
        .map(|i| (*i, true))
        .collect();
    let mut deep_parts = 0usize;
    let mut deep_visited = 0usize;
    let mut deep_done = false;
    while let Some((i, direct)) = stack.pop() {
        if !direct {
            if deep_done {
                continue;
            }
            deep_visited = deep_visited.saturating_add(1);
            if deep_visited > DEEP_VISIT_LIMIT {
                deep_done = true;
                continue;
            }
        }
        let role = tree.role(i);
        let node = tree.node(i);
        if node.ignored && !is_transparent_ignored_wrapper(node, role) {
            continue;
        }
        if ACTIONABLE_ROLES.contains(&role) {
            continue;
        }
        if role == "statictext" {
            let part = tree.name(i);
            if !part.is_empty() && (direct || deep_parts < DEEP_PART_LIMIT) {
                if !text.is_empty() {
                    text.push(' ');
                }
                text.push_str(part);
                sources.push(i);
                if !direct {
                    deep_parts = deep_parts.saturating_add(1);
                    if deep_parts >= DEEP_PART_LIMIT {
                        deep_done = true;
                    }
                }
            }
        } else if role != "inlinetextbox" {
            for child in tree.children(i).iter().rev() {
                stack.push((*child, false));
            }
        }
    }
    (text.trim().to_string(), sources)
}

fn derive_name(tree: &DenseTree, start: usize) -> String {
    derive_parts(tree, start).0
}

fn has_actionable_ancestor(tree: &DenseTree, start: usize) -> bool {
    let mut current = start;
    while let Some(parent) = tree.parent[current] {
        if ACTIONABLE_ROLES.contains(&tree.role(parent)) && !tree.node(parent).ignored {
            return true;
        }
        current = parent;
    }
    false
}

fn ancestor_contains(
    tree: &DenseTree,
    covering_row_text: &[Option<&str>],
    start: usize,
    text: &str,
    depth: Option<usize>,
) -> bool {
    if text.len() < 3 {
        return false;
    }
    let mut current = start;
    let mut remaining = depth;
    while let Some(parent) = tree.parent[current] {
        if remaining == Some(0) {
            return false;
        }
        let node = tree.node(parent);
        if !node.ignored {
            let role = tree.role(parent);
            let name = covering_row_text[parent].unwrap_or_else(|| tree.name(parent));
            if !name.is_empty()
                && word_contains(name, text)
                && ancestor_name_is_rendered(role)
                && name_is_concatenated_from_children(role)
            {
                return true;
            }
        }
        current = parent;
        if let Some(left) = remaining.as_mut() {
            *left = left.saturating_sub(1);
        }
    }
    false
}

fn ancestor_value_matches(tree: &DenseTree, start: usize, text: &str, depth: usize) -> bool {
    if text.is_empty() {
        return false;
    }
    let mut current = start;
    for _ in 0..depth {
        let Some(parent) = tree.parent[current] else {
            return false;
        };
        let node = tree.node(parent);
        if !node.ignored
            && role_renders_value(tree.role(parent))
            && node
                .value
                .as_ref()
                .is_some_and(|value| value.as_text().trim() == text)
        {
            return true;
        }
        current = parent;
    }
    false
}

fn collect_names(
    tree: &DenseTree,
    start: usize,
    out: &mut String,
    depth: usize,
    budget: &mut usize,
) {
    if depth > 64 || *budget == 0 {
        return;
    }
    *budget = budget.saturating_sub(1);
    if tree.role(start) == "inlinetextbox" {
        return;
    }
    let name = tree.name(start);
    if !name.is_empty() {
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(name);
    }
    for child in tree.children(start) {
        collect_names(tree, *child, out, depth.saturating_add(1), budget);
    }
}

fn cell_name_comes_from_contents(tree: &DenseTree, cell: usize, own: &str) -> bool {
    let mut content = String::new();
    let mut budget = 512usize;
    for child in tree.children(cell) {
        collect_names(tree, *child, &mut content, 0, &mut budget);
    }
    own.split_whitespace()
        .all(|word| word_contains(&content, word))
}

fn collect_refs(
    tree: &DenseTree,
    start: usize,
    ids: &[Option<u32>],
    out: &mut RefText,
    refs: &mut usize,
    depth: usize,
) {
    if depth > 8 {
        return;
    }
    for child in tree.children(start) {
        let role = tree.role(*child);
        if role == "inlinetextbox" {
            continue;
        }
        if ACTIONABLE_ROLES.contains(&role) {
            if role == "link" && tree.name(*child).is_empty() {
                collect_refs(tree, *child, ids, out, refs, depth.saturating_add(1));
                continue;
            }
            if let Some(id) = ids[*child] {
                out.push_ref(id);
                *refs = refs.saturating_add(1);
            }
            continue;
        }
        if role == "statictext" {
            out.push_text(tree.name(*child));
            out.sources.push(*child);
            continue;
        }
        collect_refs(tree, *child, ids, out, refs, depth.saturating_add(1));
    }
}

fn cell_text_with_refs(tree: &DenseTree, cell: usize, ids: &[Option<u32>]) -> Option<RefText> {
    let mut out = RefText::default();
    let mut refs = 0usize;
    collect_refs(tree, cell, ids, &mut out, &mut refs, 0);
    if refs == 0 {
        return None;
    }
    let own = tree.name(cell);
    if !own.is_empty() && !cell_name_comes_from_contents(tree, cell, own) {
        let mut labelled = RefText::default();
        labelled.push_text(own);
        labelled.text.push(' ');
        let base = labelled.text.len();
        for mut reference in out.refs {
            reference.offset = reference.offset.saturating_add(base);
            labelled.refs.push(reference);
        }
        labelled.text.push_str(&out.text);
        labelled.sources = out.sources;
        return Some(labelled);
    }
    Some(out)
}

fn append_simple_cell(tree: &DenseTree, cell: usize, out: &mut RefText) -> bool {
    if !tree.name(cell).is_empty() {
        return false;
    }
    if tree
        .children(cell)
        .iter()
        .any(|child| !matches!(tree.role(*child), "statictext" | "inlinetextbox"))
    {
        return false;
    }
    // The sparse path builds a cell's text through `derive_name_parts`, which
    // skips an ignored descendant. A cell that carries one is left to that
    // path: concatenating here would print text the page hides, so the two
    // paths would render the same page differently.
    if tree.children(cell).iter().any(|child| {
        let node = tree.node(*child);
        node.ignored && !super::is_transparent_ignored_wrapper(node, tree.role(*child))
    }) {
        return false;
    }
    let mut wrote = false;
    for child in tree.children(cell) {
        if tree.role(*child) != "statictext" {
            continue;
        }
        let text = tree.name(*child);
        if !text.is_empty() {
            if wrote {
                out.text.push(' ');
            }
            out.text.push_str(text);
            out.sources.push(*child);
            wrote = true;
        }
    }
    true
}

fn row_text(tree: &DenseTree, row: usize, ids: &[Option<u32>]) -> Option<RefText> {
    let mut out = RefText {
        text: String::with_capacity(tree.children(row).len().saturating_mul(24)),
        ..RefText::default()
    };
    let mut any_cell = false;
    for child in tree.children(row) {
        if !ROW_CELL_ROLES.contains(&tree.role(*child)) {
            continue;
        }
        if any_cell {
            out.text.push_str(" | ");
        }
        any_cell = true;
        if append_simple_cell(tree, *child, &mut out) {
            continue;
        }
        match cell_text_with_refs(tree, *child, ids) {
            Some(cell) => {
                let base = out.text.len();
                for mut reference in cell.refs {
                    reference.offset = reference.offset.saturating_add(base);
                    out.refs.push(reference);
                }
                out.text.push_str(&cell.text);
                out.sources.extend(cell.sources);
            }
            None => {
                let own = tree.name(*child);
                if own.is_empty() {
                    let (text, sources) = derive_parts(tree, *child);
                    out.text.push_str(&text);
                    out.sources.extend(sources);
                } else {
                    out.text.push_str(own);
                }
            }
        }
    }
    any_cell.then_some(out)
}

fn has_meaningful_child(tree: &DenseTree, i: usize) -> bool {
    tree.children(i)
        .iter()
        .any(|child| !matches!(tree.role(*child), "inlinetextbox" | "none"))
}

#[allow(clippy::too_many_arguments)]
fn semantic(
    tree: &DenseTree,
    i: usize,
    action_id: Option<u32>,
    inline_refs: Vec<InlineActionRef>,
    role: String,
    name: String,
    extras: Vec<String>,
    level: Option<u32>,
) -> SemanticNode {
    SemanticNode {
        action_id,
        inline_refs,
        role,
        name,
        extras,
        level,
        node_id: tree.node(i).node_id.clone(),
        depth: tree.depths[i],
    }
}

pub(super) fn compress_dense(
    nodes: &[AXNode],
    dedupe: bool,
) -> Option<(Vec<SemanticNode>, ActionMap)> {
    let tree = DenseTree::new(nodes)?;
    let len = nodes.len();
    let mut out = Vec::with_capacity(len / 2);
    let mut map = HashMap::new();
    let mut next_id = Some(1u32);

    let mut editable_hosts = vec![false; len];
    for &i in &tree.ordered {
        let node = tree.node(i);
        if !node.ignored
            && matches!(tree.role(i), "generic" | "genericcontainer")
            && is_editable(node)
            && !has_actionable_ancestor(&tree, i)
        {
            editable_hosts[i] = true;
        }
    }

    let mut name_bearing_parent = vec![false; len];
    for i in 0..len {
        let role = tree.role(i);
        name_bearing_parent[i] = NAME_FROM_CHILDREN_ROLES.contains(&role)
            || role == "statictext"
            || (editable_hosts[i] && tree.name(i).is_empty());
    }

    let mut clickable_non_aria: Vec<Option<String>> = vec![None; len];
    let mut suppressed_by_clickable = vec![false; len];
    let mut subtree_has_actionable = vec![false; len];
    for &i in tree.ordered.iter().rev() {
        let node = tree.node(i);
        if node.backend_node_id.is_none() && tree.children(i).is_empty() {
            continue;
        }
        let role = tree.role(i);
        let self_actionable = !node.ignored
            && ACTIONABLE_ROLES.contains(&role)
            && node.backend_node_id.is_some()
            && !node.prop_bool("nestedFrame");
        let child_actionable = tree
            .children(i)
            .iter()
            .any(|child| subtree_has_actionable[*child]);
        let draggable = node.prop_bool("draggable");
        if !child_actionable
            && !self_actionable
            && !node.ignored
            && node.backend_node_id.is_some()
            && is_clickable_non_aria_role(role)
            && !node.prop_bool("nestedFrame")
            && (node.prop_bool("clickable") || draggable)
        {
            let own = tree.name(i);
            let derived = if own.is_empty() {
                derive_name(&tree, i)
            } else {
                own.to_string()
            };
            if !derived.is_empty() {
                let (_, sources) = derive_parts(&tree, i);
                for source in sources {
                    let text = tree.name(source);
                    if !text.is_empty() && derived.contains(text) {
                        suppressed_by_clickable[source] = true;
                    }
                }
                clickable_non_aria[i] = Some(derived);
                subtree_has_actionable[i] = true;
            }
        } else if self_actionable || child_actionable {
            subtree_has_actionable[i] = true;
        }
    }

    let mut ids = vec![None; len];
    for &i in &tree.ordered {
        let node = tree.node(i);
        if node.ignored {
            continue;
        }
        let role = tree.role(i);
        if !ACTIONABLE_ROLES.contains(&role)
            && clickable_non_aria[i].is_none()
            && !editable_hosts[i]
        {
            continue;
        }
        if role == "link" && tree.name(i).is_empty() && derive_name(&tree, i).is_empty() {
            continue;
        }
        if node.prop_bool("nestedFrame") {
            continue;
        }
        let Some(backend) = node.backend_node_id else {
            continue;
        };
        let Some(id) = next_id else {
            break;
        };
        next_id = id.checked_add(1);
        map.insert(id, backend);
        ids[i] = Some(id);
    }

    let mut row_texts: Vec<Option<RefText>> = std::iter::repeat_with(|| None).take(len).collect();
    let mut covered_by_row = vec![false; len];
    for &i in &tree.ordered {
        if tree.node(i).ignored || tree.role(i) != "row" {
            continue;
        }
        let Some(row) = row_text(&tree, i, &ids) else {
            continue;
        };
        if row.text.trim().is_empty() {
            continue;
        }
        for child in tree.children(i) {
            if ROW_CELL_ROLES.contains(&tree.role(*child)) {
                covered_by_row[*child] = true;
            }
        }
        row_texts[i] = Some(row);
    }
    let mut covering_row_text: Vec<Option<&str>> = vec![None; len];
    for (i, row) in row_texts.iter().enumerate() {
        let Some(row) = row.as_ref() else {
            continue;
        };
        for child in tree.children(i) {
            if ROW_CELL_ROLES.contains(&tree.role(*child)) {
                covering_row_text[*child] = Some(row.text.as_str());
            }
        }
    }

    let mut carried_by_ancestor = vec![false; len];
    if dedupe {
        for row in row_texts.iter().flatten() {
            for source in &row.sources {
                let text = tree.name(*source);
                // The sparse path keeps a text run shorter than three
                // characters on its own line: a match that short says nothing
                // about ownership, and it never suppressed one. Marking every
                // source unconditionally made the two paths render the same
                // page differently, which is the one thing the dense path
                // must not do.
                if text.len() >= 3 && word_contains(&row.text, text) {
                    carried_by_ancestor[*source] = true;
                }
            }
        }
    }
    if dedupe {
        for &i in &tree.ordered {
            if tree.node(i).ignored {
                continue;
            }
            let role = tree.role(i);
            if role == "row" || covered_by_row[i] {
                continue;
            }
            if (!NAME_FROM_CHILDREN_ROLES.contains(&role) && !derives_name_from_children(role))
                || !ancestor_name_is_rendered(role)
            {
                continue;
            }
            let own = tree.name(i);
            let derived;
            let name = if own.is_empty() && derives_name_from_children(role) {
                derived = derive_name(&tree, i);
                derived.as_str()
            } else {
                own
            };
            let printed = covering_row_text[i].unwrap_or(name);
            if printed.len() < 3 {
                continue;
            }
            let (_, sources) = derive_parts(&tree, i);
            for source in sources {
                if source == i {
                    continue;
                }
                let text = tree.name(source);
                if text.len() >= 3 && word_contains(printed, text) {
                    carried_by_ancestor[source] = true;
                }
            }
        }
    }

    for &i in &tree.ordered {
        let node = tree.node(i);
        if node.ignored || covered_by_row[i] {
            continue;
        }
        let editable = editable_hosts[i];
        let raw_role = tree.role(i);
        let role = if editable && !ACTIONABLE_ROLES.contains(&raw_role) {
            "textbox"
        } else {
            raw_role
        };
        let mut name = tree.name(i).to_string();
        if name.is_empty() && (derives_name_from_children(role) || editable) {
            name = derive_name(&tree, i);
        }

        if role == "image"
            && !name.is_empty()
            && clickable_non_aria[i].is_none()
            && ancestor_contains(&tree, &covering_row_text, i, &name, Some(3))
        {
            continue;
        }
        if role == "inlinetextbox" || suppressed_by_clickable[i] || carried_by_ancestor[i] {
            continue;
        }
        if let Some(clickable_name) = clickable_non_aria[i].as_ref() {
            if let Some(id) = ids[i] {
                let emit_role = if role == "image" {
                    "image"
                } else if node.prop_bool("draggable") {
                    "draggable"
                } else {
                    "clickable"
                };
                out.push(semantic(
                    &tree,
                    i,
                    Some(id),
                    Vec::new(),
                    emit_role.to_string(),
                    clickable_name.clone(),
                    ax_extras(node, role),
                    None,
                ));
                continue;
            }
        }
        if role == "statictext" {
            if let Some(parent) = tree.parent[i] {
                let parent_node = tree.node(parent);
                if !parent_node.ignored
                    && name_bearing_parent[parent]
                    && word_contains(tree.name(parent), &name)
                {
                    continue;
                }
                if !parent_node.ignored && editable_hosts[parent] && tree.name(parent).is_empty() {
                    continue;
                }
                if !parent_node.ignored {
                    let prole = tree.role(parent);
                    let pname = tree.name(parent);
                    if name.len() >= 3
                        && !pname.is_empty()
                        && word_contains(pname, &name)
                        && ancestor_name_is_rendered(prole)
                        && name_is_concatenated_from_children(prole)
                    {
                        continue;
                    }
                }
                if ancestor_contains(&tree, &covering_row_text, parent, &name, Some(3)) {
                    continue;
                }
                if dedupe && ancestor_contains(&tree, &covering_row_text, i, &name, None) {
                    continue;
                }
                if ancestor_value_matches(&tree, i, &name, 3) {
                    continue;
                }
            }
        }

        if role == "row" {
            if let Some(row) = row_texts[i].as_ref() {
                out.push(semantic(
                    &tree,
                    i,
                    None,
                    row.refs.clone(),
                    "row".to_string(),
                    row.text.clone(),
                    Vec::new(),
                    None,
                ));
            }
            continue;
        }
        if (role == "table" && !node.child_ids.is_empty())
            || role == "rootwebarea"
            || (role == "rowgroup" && !node.child_ids.is_empty())
            || role == "listmarker"
            || (role == "form" && name.is_empty())
        {
            continue;
        }
        if LANDMARK_ROLES.contains(&role) && !node.child_ids.is_empty() {
            out.push(semantic(
                &tree,
                i,
                None,
                Vec::new(),
                role.to_string(),
                name,
                Vec::new(),
                None,
            ));
            continue;
        }
        if LAYOUT_CONTAINER_ROLES.contains(&role) && !node.child_ids.is_empty() {
            continue;
        }
        if STRUCTURE_ONLY_ROLES.contains(&role)
            && !node.child_ids.is_empty()
            && (role != "list" || name.is_empty())
        {
            continue;
        }
        if role == "statictext" && has_meaningful_child(&tree, i) {
            continue;
        }
        if role == "statictext"
            && !name.is_empty()
            && name
                .chars()
                .all(|c| c.is_ascii_punctuation() || c.is_whitespace())
            && name.chars().any(|c| c.is_ascii_punctuation())
        {
            continue;
        }

        let actionable = ACTIONABLE_ROLES.contains(&role);
        let structural = STRUCTURAL_ROLES.contains(&role);
        let content = CONTENT_ROLES.contains(&role);
        if (structural && name.is_empty())
            || (content && name.is_empty() && role != "heading")
            || (!actionable && name.is_empty() && !content && !structural)
        {
            continue;
        }
        let mut extras = ax_extras(node, role);
        if editable {
            extras.retain(|extra| extra != &format!("value=\"{name}\""));
        }
        if actionable {
            if name.is_empty() {
                if role == "link" {
                    if let Some(id) = ids[i] {
                        map.remove(&id);
                    }
                    continue;
                }
                name = "(unlabeled)".to_string();
            }
            if let Some(id) = ids[i] {
                out.push(semantic(
                    &tree,
                    i,
                    Some(id),
                    Vec::new(),
                    role.to_string(),
                    name,
                    extras,
                    None,
                ));
                continue;
            }
        }
        let role = if structural || role == "statictext" {
            "text"
        } else {
            role
        };
        if name.is_empty() && role != "heading" {
            continue;
        }
        out.push(semantic(
            &tree,
            i,
            None,
            Vec::new(),
            role.to_string(),
            name,
            extras,
            ax_level(node),
        ));
    }

    if dedupe {
        let mut emitted = vec![None; len];
        for (i, node) in out.iter().enumerate() {
            if let Some(&raw) = tree.index.get(node.node_id.as_str()) {
                emitted[raw] = Some(i);
            }
        }
        let mut drop = vec![false; out.len()];
        for (i, node) in out.iter().enumerate() {
            if node.action_id.is_some() || node.role != "text" || node.name.is_empty() {
                continue;
            }
            let Some(&raw) = tree.index.get(node.node_id.as_str()) else {
                continue;
            };
            let mut current = raw;
            while let Some(parent) = tree.parent[current] {
                if let Some(ancestor) = emitted[parent] {
                    let role = tree.role(parent);
                    let ancestor_name = &out[ancestor].name;
                    if ancestor_name_is_rendered(role)
                        && name_is_concatenated_from_children(role)
                        && !ancestor_name.is_empty()
                        && word_contains(ancestor_name, &node.name)
                    {
                        drop[i] = true;
                        break;
                    }
                }
                current = parent;
            }
        }
        if drop.iter().any(|d| *d) {
            let mut index = 0usize;
            out.retain(|_| {
                let keep = !drop[index];
                index = index.saturating_add(1);
                keep
            });
        }
    }

    let mut emitted = vec![false; len];
    for node in &out {
        if let Some(&raw) = tree.index.get(node.node_id.as_str()) {
            emitted[raw] = true;
        }
    }
    for &i in &tree.ordered {
        if tree.role(i) == "rootwebarea" {
            emitted[i] = true;
        }
    }
    let mut depths = vec![0usize; len];
    for &i in &tree.ordered {
        depths[i] = match tree.parent[i] {
            Some(parent) => depths[parent].saturating_add(usize::from(emitted[parent])),
            None => 0,
        };
    }
    for node in &mut out {
        if let Some(&raw) = tree.index.get(node.node_id.as_str()) {
            node.depth = depths[raw];
        }
    }
    Some((out, map))
}
