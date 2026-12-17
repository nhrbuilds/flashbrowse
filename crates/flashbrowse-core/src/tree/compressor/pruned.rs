use super::*;

/// True when an actionable control sits above `start`.
///
/// Chromium exposes an editable inner wrapper inside ordinary text fields;
/// numbering that wrapper would add a second control for the same box.
fn has_actionable_ancestor(
    parent_of: &FastMap<&str, &str>,
    role_of: &FastMap<&str, String>,
    index: &FastMap<&str, &AXNode>,
    start: &str,
) -> bool {
    let mut cur = start;
    while let Some(parent) = parent_of.get(cur) {
        let role = role_of.get(*parent).map(String::as_str).unwrap_or("");
        if ACTIONABLE_ROLES.contains(&role) && index.get(*parent).is_some_and(|node| !node.ignored)
        {
            return true;
        }
        cur = parent;
    }
    false
}

pub(super) fn compress_pruned(nodes: &[AXNode], dedupe: bool) -> (Vec<SemanticNode>, ActionMap) {
    if let Some(compressed) = super::pruned_dense::compress_dense(nodes, dedupe) {
        return compressed;
    }
    compress_pruned_sparse(nodes, dedupe)
}

pub(super) fn compress_pruned_sparse(
    nodes: &[AXNode],
    dedupe: bool,
) -> (Vec<SemanticNode>, ActionMap) {
    let mut out: Vec<SemanticNode> = Vec::with_capacity(nodes.len() / 2);
    let mut map: ActionMap = HashMap::new();
    let mut next_id = Some(1u32);

    // Indexes (single pass, no per-node re-computation in the hot loop).
    let mut parent_of: FastMap<&str, &str> = fast_map(0);
    let mut role_of: FastMap<&str, String> = fast_map(nodes.len());
    let mut children_of: FastMap<&str, Vec<&str>> = fast_map(0);
    let mut index: FastMap<&str, &AXNode> = fast_map(nodes.len());
    // Accessible names are computed once. The pruning rules ask for an
    // ancestor's name at every parent step, and recomputing it there was the
    // dominant cost of compression on deep and table-heavy pages.
    // A duplicate `nodeId` only breaks ownership when a colliding node can
    // reach the output. Chromium repeats ids for `InlineTextBox` layout noise,
    // which is dropped unconditionally; bailing on that wiped every action ID.
    if has_ownership_breaking_duplicate(nodes, true) {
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
    // Chromium returns the AX tree breadth-first; restore document order so
    // the agent reads the page the way it is laid out.
    let ordered = document_order(nodes, &children_of, &parent_of, &index);

    // A contenteditable host with no role of its own. Chromium sets the
    // `editable` property on the inner editor wrappers of ordinary text
    // fields too, so only a generic node with no actionable ancestor is the
    // control an agent types into.
    let mut editable_hosts: FastSet<&str> = fast_set(0);
    for n in &ordered {
        if n.ignored || !is_editable(n) {
            continue;
        }
        let role = role_of
            .get(n.node_id.as_str())
            .map(String::as_str)
            .unwrap_or("");
        if !matches!(role, "generic" | "genericcontainer") {
            continue;
        }
        if !has_actionable_ancestor(&parent_of, &role_of, &index, n.node_id.as_str()) {
            editable_hosts.insert(n.node_id.as_str());
        }
    }

    // Parent roles that render their own name (so child StaticText is a dupe).
    let mut name_bearing_parent: FastMap<&str, bool> = fast_map(nodes.len());
    for n in nodes {
        let role = role_of
            .get(n.node_id.as_str())
            .map(String::as_str)
            .unwrap_or("");
        name_bearing_parent.insert(
            n.node_id.as_str(),
            NAME_FROM_CHILDREN_ROLES.contains(&role)
                || role == "statictext"
                // A contenteditable host renders the name derived from its
                // own text children, so those children are duplicates of it.
                || (editable_hosts.contains(n.node_id.as_str()) && ax_name_cow(n).is_empty()),
        );
    }

    let mut seen: FastSet<&str> = fast_set(nodes.len());

    let Some(depths) = forest_depths(nodes, &parent_of) else {
        return render_unlinked_nodes(nodes);
    };

    // Bottom-up pass: identify visible non-ARIA elements with explicit click
    // handlers (`clickable: true`), avoiding wrappers around already-actionable
    // descendants and recording which StaticText nodes they absorb.
    let mut clickable_non_aria: FastMap<&str, String> = fast_map(0);
    let mut suppressed_by_clickable: FastSet<&str> = fast_set(0);
    {
        let mut subtree_has_actionable: FastSet<&str> = fast_set(0);
        for node in ordered.iter().rev() {
            let id = node.node_id.as_str();
            let role = role_of.get(id).map(String::as_str).unwrap_or("");
            let self_aria_actionable = !node.ignored
                && ACTIONABLE_ROLES.contains(&role)
                && node.backend_node_id.is_some()
                // A frame inside another frame is read but not actionable.
                && !node.prop_bool("nestedFrame");
            let child_has_actionable = children_of
                .get(id)
                .is_some_and(|kids| kids.iter().any(|k| subtree_has_actionable.contains(*k)));
            // A draggable element without a role has no entry of its own in
            // the tree, so the page is asked whether it is draggable. It
            // becomes a target like any other element.
            let draggable = node.prop_bool("draggable");
            if !child_has_actionable
                && !self_aria_actionable
                && !node.ignored
                && node.backend_node_id.is_some()
                && is_clickable_non_aria_role(role)
                && !node.prop_bool("nestedFrame")
                && (node.prop_bool("clickable") || draggable)
            {
                let own = ax_name(node);
                if !own.is_empty() {
                    let (_, sources) = derive_name_with_sources(id, &children_of, &index, &role_of);
                    for src in sources {
                        if let Some(src_text) = index.get(src).map(|node| ax_name_cow(node)) {
                            if !src_text.is_empty() && own.contains(src_text.as_ref()) {
                                suppressed_by_clickable.insert(src);
                            }
                        }
                    }
                    clickable_non_aria.insert(id, own);
                    subtree_has_actionable.insert(id);
                } else {
                    let (derived, sources) =
                        derive_name_with_sources(id, &children_of, &index, &role_of);
                    if !derived.is_empty() {
                        for src in sources {
                            suppressed_by_clickable.insert(src);
                        }
                        clickable_non_aria.insert(id, derived);
                        subtree_has_actionable.insert(id);
                    }
                }
            } else if self_aria_actionable || child_has_actionable {
                subtree_has_actionable.insert(id);
            }
        }
    }

    // ---- Pass 1: assign action IDs -------------------------------------
    //
    // The IDs must be known before the tree is rendered, because a table
    // row renders an actionable cell as `[N]` (referencing the link's own
    // numbered line) instead of repeating its text.
    let mut id_of_node: FastMap<&str, u32> = fast_map(0);
    {
        let mut pass_seen: FastSet<&str> = fast_set(nodes.len());
        for node in &ordered {
            if node.ignored {
                continue;
            }
            if !pass_seen.insert(node.node_id.as_str()) {
                continue;
            }
            let role = role_of
                .get(node.node_id.as_str())
                .map(String::as_str)
                .unwrap_or("");
            if !ACTIONABLE_ROLES.contains(&role)
                && !clickable_non_aria.contains_key(node.node_id.as_str())
                && !editable_hosts.contains(node.node_id.as_str())
            {
                continue;
            }
            // An unnamed link renders no line and its map entry is removed
            // later, so numbering it would leave a dangling reference in a
            // table row. Its content is walked as visible text instead.
            if role == "link"
                && ax_name_cow(node).is_empty()
                && derive_name(node.node_id.as_str(), &children_of, &index, &role_of).is_empty()
            {
                continue;
            }
            // A frame inside another frame is read but not actionable.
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
    }

    // ---- Pass 2: render -------------------------------------------------
    //
    // Table rows are rendered as ONE line (`a | b | c`), so the cell nodes
    // themselves must not be emitted again.
    let mut row_texts: FastMap<&str, (String, Vec<InlineActionRef>)> = fast_map(0);
    let mut covered_by_row: FastSet<&str> = fast_set(0);
    for node in &ordered {
        if node.ignored {
            continue;
        }
        let role = role_of
            .get(node.node_id.as_str())
            .map(String::as_str)
            .unwrap_or("");
        if role != "row" {
            continue;
        }
        let Some((text, refs)) = row_text(node, &role_of, &index, &children_of, &id_of_node) else {
            continue;
        };
        if text.trim().is_empty() {
            continue;
        }
        for cid in &node.child_ids {
            let crole = role_of.get(cid.as_str()).map(String::as_str).unwrap_or("");
            if ROW_CELL_ROLES.contains(&crole) {
                covered_by_row.insert(cid.as_str());
            }
        }
        row_texts.insert(node.node_id.as_str(), (text, refs));
    }
    // A covered cell never emits its own line: the row line is the only thing
    // that prints it, and that line is built with a bounded walk. Pass 1.5
    // therefore has to ask what the row actually prints, not what the cell's
    // derived name would have been. The text is borrowed from the row, so the
    // ancestor walks do not copy it once per parent step.
    let covering_row_text: FastMap<&str, &str> = row_texts
        .iter()
        .flat_map(|(row, (text, _))| {
            let text = text.as_str();
            let mut cells: Vec<(&str, &str)> = Vec::new();
            if let Some(node) = index.get(row) {
                for cid in &node.child_ids {
                    let crole = role_of.get(cid.as_str()).map(String::as_str).unwrap_or("");
                    if ROW_CELL_ROLES.contains(&crole) {
                        cells.push((cid.as_str(), text));
                    }
                }
            }
            cells
        })
        .collect();

    // ---- Pass 1.5: text an ancestor's line already carries ---------------
    //
    // `derive_name` reaches past a node's direct children (inline code inside
    // a paragraph, a label inside a button), and the shallower rule below
    // only catches a StaticText whose *parent* is name-bearing. The deeper
    // runs were therefore rendered twice: once inside the ancestor's line and
    // again on their own line. The ancestor is emitted first and in document
    // order, so the words survive once; only the repeat goes.
    //
    // Actionable descendants are never marked here: `derive_name_with_sources`
    // stops at them, and their identifier has to keep working.
    let mut carried_by_ancestor: FastSet<&str> = fast_set(0);
    for node in ordered.iter().filter(|_| dedupe) {
        if node.ignored {
            continue;
        }
        let id = node.node_id.as_str();
        let role = role_of.get(id).map(String::as_str).unwrap_or("");
        if !NAME_FROM_CHILDREN_ROLES.contains(&role) && !derives_name_from_children(role) {
            continue;
        }
        // Landmarks, layout containers and structure-only roles never print
        // their name, so suppressing a child on their behalf would lose the
        // only copy of the text.
        if !ancestor_name_is_rendered(role) {
            continue;
        }
        let mut name = ax_name(node);
        if name.is_empty() && derives_name_from_children(role) {
            name = derive_name(id, &children_of, &index, &role_of);
        }
        // What this carrier actually prints. A row-covered cell prints nothing
        // of its own: the row line stands in for it, and that line is built by
        // `cell_text_with_refs`, which stops walking at nine levels. Using the
        // unbounded derived name here marked text as carried that the row line
        // never printed, so a deep cell lost its text entirely.
        let printed: &str = match covering_row_text.get(id) {
            Some(row_line) => row_line,
            None => name.as_str(),
        };
        if printed.len() < 3 {
            continue;
        }
        let (_, sources) = derive_name_with_sources(id, &children_of, &index, &role_of);
        for src in sources {
            if src == id {
                continue;
            }
            let Some(text) = index.get(src).map(|node| ax_name_cow(node)) else {
                continue;
            };
            // Three characters is the same floor `ancestor_contains` uses: a
            // shorter match says nothing about ownership.
            if text.len() >= 3 && word_contains(printed, &text) {
                carried_by_ancestor.insert(src);
            }
        }
    }

    for node in &ordered {
        if node.ignored {
            continue;
        }
        if !seen.insert(node.node_id.as_str()) {
            continue;
        }
        // A cell rendered as part of its row line: emitting it again would
        // duplicate the text.
        if covered_by_row.contains(node.node_id.as_str()) {
            continue;
        }
        let editable = editable_hosts.contains(node.node_id.as_str());
        let role = role_of
            .get(node.node_id.as_str())
            .map(String::as_str)
            .unwrap_or("");
        // A contenteditable host with no role of its own is a textbox: it is
        // the control an agent types into, and it has to be addressable.
        let role = if editable && !ACTIONABLE_ROLES.contains(&role) {
            "textbox"
        } else {
            role
        };
        let mut name = ax_name(node);
        if name.is_empty() && (derives_name_from_children(role) || editable) {
            // Chromium reports an empty accessible name for some links
            // whose text is owned by child nodes. Derive it so the agent
            // can see what the element actually opens.
            name = derive_name(node.node_id.as_str(), &children_of, &index, &role_of);
        }

        // An image that repeats an ancestor's accessible name (an icon link
        // whose only content is the image) adds a duplicate line, not content.
        // A clickable image is not decoration: it is a target, and pass 1
        // numbered it, so dropping it would leak an ID nothing renders.
        if role == "image"
            && !name.is_empty()
            && !clickable_non_aria.contains_key(node.node_id.as_str())
            && ancestor_contains(
                &parent_of,
                &index,
                &role_of,
                &covering_row_text,
                node.node_id.as_str(),
                &name,
                3,
            )
        {
            continue;
        }

        // InlineTextBox is pure layout noise - always drop.
        if role == "inlinetextbox" {
            continue;
        }
        if suppressed_by_clickable.contains(node.node_id.as_str()) {
            continue;
        }
        // Text already printed inside an ancestor's line is a duplicate.
        if carried_by_ancestor.contains(node.node_id.as_str()) {
            continue;
        }
        if let Some(clickable_name) = clickable_non_aria.get(node.node_id.as_str()) {
            if let Some(id) = id_of_node.get(node.node_id.as_str()) {
                let emit_role = if role == "image" {
                    "image".to_string()
                } else if node.prop_bool("draggable") {
                    // The element is a drag source, so the tree says so.
                    "draggable".to_string()
                } else {
                    "clickable".to_string()
                };
                out.push(SemanticNode {
                    action_id: Some(*id),
                    inline_refs: Vec::new(),
                    role: emit_role,
                    name: clickable_name.clone(),
                    extras: ax_extras(node, role),
                    level: None,
                    node_id: node.node_id.clone(),
                    depth: depths
                        .get(node.node_id.as_str())
                        .copied()
                        .unwrap_or_default(),
                });
                continue;
            }
        }
        // StaticText duplicating an ancestor's accessible name (e.g. a table
        // cell whose name is the concatenation of its children).
        if role == "statictext" {
            if let Some(pid) = parent_of.get(node.node_id.as_str()) {
                // A name-bearing parent prints its own name in place of its
                // text children, which is a duplicate only when that name was
                // assembled from them. A paragraph or heading named by
                // `aria-label` does not carry the child's words, so dropping
                // the child would drop the only copy of that text.
                // An ignored parent is never rendered, so its name cannot
                // stand in for the child's text.
                let parent_ignored = index.get(pid).is_some_and(|parent| parent.ignored);
                if !parent_ignored
                    && name_bearing_parent.get(pid).copied().unwrap_or(false)
                    && index
                        .get(pid)
                        .is_some_and(|parent| word_contains(&ax_name_cow(parent), name.as_str()))
                {
                    continue;
                }
                // A contenteditable host derives its name from these direct
                // text children, so the child is a duplicate of it.
                if !parent_ignored
                    && editable_hosts.contains(*pid)
                    && index
                        .get(pid)
                        .is_none_or(|parent| ax_name_cow(parent).is_empty())
                {
                    continue;
                }
                // The parent renders its own name and that name already
                // carries this text. Firefox exposes a blocked image's
                // `alt` as `::before` content, so the image and its text
                // child would otherwise print the same words twice.
                //
                // The parent must be a carrier whose name is assembled from
                // its children: a `dialog`, `figure` or `group` carries a
                // label it was given, and sharing a short word with it is a
                // coincidence, not a second copy.
                if !parent_ignored {
                    let prole = role_of.get(pid).map(String::as_str).unwrap_or("");
                    let pname = index
                        .get(pid)
                        .map(|parent| ax_name_cow(parent))
                        .unwrap_or_default();
                    if name.len() >= 3
                        && !pname.is_empty()
                        && word_contains(&pname, name.as_str())
                        && ancestor_name_is_rendered(prole)
                        && name_is_concatenated_from_children(prole)
                    {
                        continue;
                    }
                }
                // Text already present in an ancestor's name -> redundant.
                if ancestor_contains(
                    &parent_of,
                    &index,
                    &role_of,
                    &covering_row_text,
                    pid,
                    &name,
                    3,
                ) {
                    continue;
                }
                // The same, when the name-bearing ancestor sits deeper behind
                // ignored presentational wrappers (a button label five levels
                // up, not three). Part of the 1.9.0 duplicate-removal work, so
                // the A/B switch turns it off with the rest.
                if dedupe
                    && ancestor_renders_text(
                        &parent_of,
                        &index,
                        &role_of,
                        &covering_row_text,
                        node.node_id.as_str(),
                        &name,
                    )
                {
                    continue;
                }
                // A control's value is already rendered as `value="..."`.
                if ancestor_value_matches(
                    &parent_of,
                    &index,
                    &role_of,
                    node.node_id.as_str(),
                    &name,
                    3,
                ) {
                    continue;
                }
            }
        }

        // Table row: emit ONE line for the whole row (`a | b | c`).
        // The row's own accessible name is empty in Chromium, so without
        // this the cell text would be lost entirely.
        if role == "row" {
            if let Some((text, refs)) = row_texts.get(node.node_id.as_str()) {
                out.push(SemanticNode {
                    action_id: None,
                    inline_refs: refs.clone(),
                    level: None,
                    role: "row".to_string(),
                    name: text.clone(),
                    extras: Vec::new(),
                    node_id: node.node_id.clone(),
                    depth: depths
                        .get(node.node_id.as_str())
                        .copied()
                        .unwrap_or_default(),
                });
            }
            // The cells themselves are emitted as part of the row line.
            continue;
        }
        // A table's accessible name is the concatenation of all its rows;
        // the rows are emitted individually -> drop the duplicate.
        if role == "table" && !node.child_ids.is_empty() {
            continue;
        }
        // The root shell's name is the document title, which the header
        // already carries. Dropping it here keeps a body paragraph that
        // happens to repeat the title instead of dropping that instead.
        if role == "rootwebarea" {
            continue;
        }
        // `rowgroup` only groups rows - the rows carry the content.
        // (Chromium computes a rowgroup's name as the concatenation of its
        // rows, so keeping it would duplicate every row.)
        if role == "rowgroup" && !node.child_ids.is_empty() {
            continue;
        }
        // `listmarker` is a pure bullet glyph - decoration, not content.
        if role == "listmarker" {
            continue;
        }
        // An unnamed form is a landmark in some Chromium builds and not in
        // others, and the Firefox walk exposes a form only when it has an
        // accessible name. Dropping the unnamed one keeps the two engines
        // identical on every build, and nothing is lost: the line carries no
        // name at all, and the form's own text is emitted by its children.
        if role == "form" && name.is_empty() {
            continue;
        }
        // Landmark roles (main/banner/navigation/...) can carry a name the
        // author gave them (`aria-label`, `aria-labelledby`). That name is
        // not a concatenation of the subtree, so dropping it loses a label
        // nothing else repeats: `section aria-label="Billing"` came out as a
        // bare `Region` line. The children are emitted individually, so only
        // the label is kept here, never a derived name.
        if LANDMARK_ROLES.contains(&role) && !node.child_ids.is_empty() {
            out.push(SemanticNode {
                action_id: None,
                inline_refs: Vec::new(),
                level: None,
                role: role.to_string(),
                name: name.clone(),
                extras: Vec::new(),
                node_id: node.node_id.clone(),
                depth: depths
                    .get(node.node_id.as_str())
                    .copied()
                    .unwrap_or_default(),
            });
            continue;
        }
        // Layout containers (Chromium's internal table roles): their name is
        // just the concatenation of their children, which we emit
        // individually - emitting the container name duplicates every child.
        if LAYOUT_CONTAINER_ROLES.contains(&role) && !node.child_ids.is_empty() {
            continue;
        }
        // Pure structure: no label, no name - the children carry everything
        // worth emitting. A list the author labelled is the exception: the
        // label is not in its children, so it is emitted and the list keeps
        // one line. A table's name is the concatenation of its rows, which
        // are emitted on their own, so it stays dropped.
        if STRUCTURE_ONLY_ROLES.contains(&role)
            && !node.child_ids.is_empty()
            && (role != "list" || name.is_empty())
        {
            continue;
        }
        // A StaticText that owns *meaningful* children is a concatenation of
        // them (Chromium emits the whole subtree text on the container) - the
        // children are emitted individually, so the parent is a duplicate.
        //
        // The InlineTextBox child is excluded: in Chromium EVERY StaticText
        // owns one, so treating it as "has children" dropped every piece of
        // text on the page.
        if role == "statictext" && has_meaningful_child(node, &role_of) {
            continue;
        }
        // Pure punctuation (" | ", ".", "-") is decoration, not content.
        if role == "statictext"
            && !name.is_empty()
            && name
                .chars()
                .all(|c| c.is_ascii_punctuation() || c.is_whitespace())
            && name.chars().any(|c| c.is_ascii_punctuation())
        {
            continue;
        }

        let is_actionable_role = ACTIONABLE_ROLES.contains(&role);
        let is_structural = STRUCTURAL_ROLES.contains(&role);
        let is_content = CONTENT_ROLES.contains(&role);

        // Prune empty structural nodes entirely - no text, cannot be acted on.
        if is_structural && name.is_empty() {
            continue;
        }
        // Prune empty content shells (no name payload).
        if is_content && name.is_empty() && role != "heading" {
            continue;
        }
        // Whitespace-only names on unknown roles.
        if !is_actionable_role && name.is_empty() && !is_content && !is_structural {
            continue;
        }

        let mut extras = ax_extras(node, role);
        if editable {
            // A contenteditable host's name is its own text, so rendering
            // the same string as `value="..."` prints it twice. A host with
            // an author label keeps its value: that is different text.
            let same_value = format!("value=\"{name}\"");
            extras.retain(|extra| extra != &same_value);
        }

        // Actionable + backend handle -> numbered line.
        if is_actionable_role {
            if name.is_empty() {
                // An unnamed link cannot be reasoned about by an agent
                // (icon/anchor without text) -> drop it. Unnamed buttons
                // stay (icon buttons are meaningful) but are marked.
                if role == "link" {
                    if let Some(&id) = id_of_node.get(node.node_id.as_str()) {
                        map.remove(&id);
                    }
                    continue;
                }
                name = "(unlabeled)".to_string();
            }
            if let Some(id) = id_of_node.get(node.node_id.as_str()) {
                out.push(SemanticNode {
                    action_id: Some(*id),
                    inline_refs: Vec::new(),
                    role: role.to_string(),
                    name,
                    extras,
                    level: None,
                    node_id: node.node_id.clone(),
                    depth: depths
                        .get(node.node_id.as_str())
                        .copied()
                        .unwrap_or_default(),
                });
                continue;
            }
            // No backend id: fall through to unnumbered content (still useful text).
        }

        // Structural nodes that hold text become plain `text` lines.
        // `statictext` is plain text too - "Statictext: foo" would be noise
        // in the agent's prompt.
        let role = if is_structural || role == "statictext" {
            "text"
        } else {
            role
        };
        if name.is_empty() && role != "heading" {
            continue;
        }
        out.push(SemanticNode {
            action_id: None,
            inline_refs: Vec::new(),
            level: ax_level(node),
            role: role.to_string(),
            name,
            extras,
            node_id: node.node_id.clone(),
            depth: depths
                .get(node.node_id.as_str())
                .copied()
                .unwrap_or_default(),
        });
    }

    // Drop text a rendered ancestor already carries.
    //
    // Chromium computes the accessible name of a list item or a link from a
    // whole subtree, and that subtree is often reached through ignored
    // presentational wrappers (`none` spans, layout `generic` divs). The
    // shallower rules walk three parent links and miss those, so the same
    // sentence printed inside the ancestor's line and again on its own line.
    //
    // This pass looks at the lines that were actually emitted and drops a
    // plain text line whose words already appear in a real ancestor's line.
    // Nothing can be lost: the text is by definition present in the ancestor's
    // line, and actionable lines are never touched.
    //
    // Ancestry is taken from the raw parent links, NOT from the depth of the
    // emitted lines. A depth-based stack assumes every intermediate node was
    // emitted, so when a container between two subtrees is dropped (a `generic`
    // div that folds away), the stack treats the first subtree's line as an
    // ancestor of the second subtree's text and deletes a string the page
    // really shows. Walking `parent_of` spends the same work and cannot make
    // that mistake: a line is only a duplicate when an actual ancestor prints
    // it.
    if dedupe {
        let emitted: FastMap<&str, &SemanticNode> =
            out.iter().map(|n| (n.node_id.as_str(), n)).collect();
        let mut drop: Vec<bool> = vec![false; out.len()];
        for (i, n) in out.iter().enumerate() {
            if n.action_id.is_some() || n.role != "text" || n.name.is_empty() {
                continue;
            }
            let text = n.name.as_str();
            let mut cursor = n.node_id.as_str();
            let mut carried = false;
            while let Some(parent) = parent_of.get(cursor) {
                if let Some(anc) = emitted.get(parent) {
                    // Only count a carrier whose own role actually prints its
                    // name. The RootWebArea is emitted as a `text` line that
                    // duplicates the page title (the renderer drops it later),
                    // so counting it here deletes the descendant text while the
                    // carrier line itself never survives: a real string loss.
                    let anc_role = role_of.get(parent).map(String::as_str).unwrap_or("");
                    // The carrier's name must be assembled from its children,
                    // not merely non-empty. A `figure` whose `aria-label` says
                    // "Markup for a table with a caption" shares the word
                    // "table" with a code token four levels down, and that is a
                    // coincidence, not a second copy.
                    if ancestor_name_is_rendered(anc_role)
                        && name_is_concatenated_from_children(anc_role)
                        && !anc.name.is_empty()
                        && word_contains(&anc.name, text)
                    {
                        carried = true;
                        break;
                    }
                }
                cursor = parent;
            }
            if carried {
                if let Some(slot) = drop.get_mut(i) {
                    *slot = true;
                }
            }
        }
        if drop.iter().any(|&d| d) {
            let mut index = 0usize;
            out.retain(|_| {
                let keep = !drop.get(index).copied().unwrap_or(false);
                index = index.saturating_add(1);
                keep
            });
        }
    }

    // Indentation counts the ancestors that produced a line, not every
    // node in the raw tree: a wrapper the renderer dropped must not push
    // everything below it one level deeper.
    let rendered = {
        let mut emitted: FastSet<&str> = out.iter().map(|n| n.node_id.as_str()).collect();
        // The root shell is no longer emitted, but it still sat above every
        // line in the rendered tree before it was dropped. Counting it keeps
        // the indentation of every other line unchanged.
        for node in &ordered {
            let role = role_of
                .get(node.node_id.as_str())
                .map(String::as_str)
                .unwrap_or("");
            if role == "rootwebarea" {
                emitted.insert(node.node_id.as_str());
            }
        }
        rendered_depths(&ordered, &parent_of, &emitted)
    };
    for node in out.iter_mut() {
        node.depth = rendered.get(node.node_id.as_str()).copied().unwrap_or(0);
    }

    (out, map)
}
