(() => {
  // Tag names are compared in their namespace form. An HTML element's
  // `tagName` is uppercase but an SVG element's is lowercase, so a set of
  // uppercase names missed `<svg><style>` and printed its CSS rules as page
  // text. `localName` is lowercase for both namespaces, so one set covers
  // every element.
  const tagOf = (el) => (el && el.localName) || "";
  const SKIP_TAGS = new Set([
    "script", "style", "noscript", "template", "head", "meta", "link", "base",
  ]);
  const ACTIONABLE_TAG_ROLES = new Set([
    "button", "link", "menuitem", "menuitemcheckbox", "menuitemradio",
    "tab", "checkbox", "radio", "switch", "textbox", "searchbox",
    "combobox", "spinbutton", "slider", "color", "fileinput",
    "disclosuretriangle",
  ]);
  const SUBTREE_SKIP_NAME_TAGS = new Set(["script", "style", "noscript", "template"]);
  const NON_ARIA_SKIP_TAGS = new Set([
    "html", "body", "a", "button", "input", "select", "textarea", "summary", "label", "option",
  ]);
  // Roles a non-interactive element may carry and still be treated as a
  // click target of its own.
  const NON_ARIA_CLICKABLE_ROLES = new Set([
    "generic", "none", "presentation", "group", "section", "paragraph", "image",
  ]);
  // Every WAI-ARIA 1.2 role (plus the `img`/`image` spelling) so an unknown
  // token in a role list is skipped for the next one instead of being
  // exposed as a role no browser computes. Chromium ignores unknown tokens.
  const VALID_ARIA_ROLES = new Set([
    "alert", "alertdialog", "application", "article", "banner", "blockquote",
    "button", "caption", "cell", "checkbox", "code", "columnheader", "combobox",
    "complementary", "contentinfo", "definition", "deletion", "dialog",
    "directory", "document", "emphasis", "feed", "figure", "form", "generic",
    "grid", "gridcell", "group", "heading", "image", "insertion", "link",
    "list", "listbox", "listitem", "log", "main", "mark", "marquee", "math",
    "menu", "menubar", "menuitem", "menuitemcheckbox", "menuitemradio", "meter",
    "navigation", "none", "note", "option", "paragraph", "presentation",
    "progressbar", "radio", "radiogroup", "region", "row", "rowgroup",
    "rowheader", "scrollbar", "search", "searchbox", "separator", "slider",
    "spinbutton", "status", "strong", "subscript", "suggestion", "superscript",
    "switch", "tab", "table", "tablist", "tabpanel", "term", "textbox", "time",
    "timer", "toolbar", "tooltip", "tree", "treegrid", "treeitem",
  ]);
  // Roles whose accessible name Chromium computes from their content.
  const NAME_FROM_CONTENT_ROLES = new Set([
    "heading", "button", "link", "tab", "menuitem", "menuitemcheckbox",
    "menuitemradio", "option", "checkbox", "radio", "switch", "columnheader",
    "rowheader", "cell", "gridcell", "fileinput", "draggable",
    "disclosuretriangle",
  ]);

  let nextAxId = 1;
  let nextBackendId = 1;
  const axNodes = [];
  const targetNodes = [];

  // One computed style per element. The walk used to ask for the same
  // element's style up to nine times (hidden checks, generated content,
  // cursor, white-space), and every answer is the same for the life of this
  // synchronous walk. Generated content is computed once per pseudo too.
  const styleCache = new WeakMap();
  const pseudoCache = new WeakMap();
  const layoutTableCache = new WeakMap();

  // The optional selector of a targeting call. When it is set, every
  // element the walk reaches is tested against it, including the ones the
  // walk prunes as hidden: the caller decides what to do with a match it
  // cannot act on, so the count has to be the count of the DOM.
  const SELECTOR = __FLASHBROWSE_SELECTOR__;
  const selectorMatchIndex = new Map();
  let selectorMatchCount = 0;
  const selectorMatchedBackendIds = [];

  function countSelectorMatch(el) {
    if (!SELECTOR || !el || el.nodeType !== 1) return false;
    if (selectorMatchIndex.has(el)) return false;
    let matched = false;
    try { matched = el.matches(SELECTOR); } catch (_) { matched = false; }
    if (matched) {
      selectorMatchIndex.set(el, selectorMatchCount);
      selectorMatchCount += 1;
    }
    return matched;
  }

  function styleOf(el, win) {
    if (!el) return null;
    let style = styleCache.get(el);
    if (style === undefined) {
      try {
        style = win.getComputedStyle(el);
      } catch (_) {
        style = null;
      }
      styleCache.set(el, style);
    }
    return style;
  }

  function normSpace(s) {
    return (s || "").replace(/\s+/g, " ").trim();
  }

  // Text of a document preformatted by its white-space value. Newlines are
  // content there (a code block, a log line): collapsing them glued
  // separate lines together and lost the line breaks the page shows.
  function normPreformatted(s) {
    return (s || "")
      .replace(/\r\n?/g, "\n")
      .replace(/[ \t\f\v]+/g, " ")
      .replace(/^[ \t\n]+|[ \t\n]+$/g, "");
  }

  function isPreformatted(el, win) {
    const cs = styleOf(el, win);
    if (!cs || !cs.whiteSpace) return false;
    return cs.whiteSpace.indexOf("pre") === 0;
  }

  // Closed shadow roots are recorded on their host by the `attachShadow`
  // preload hook (`bidi_closed_shadow.js`); open roots are reachable through
  // `el.shadowRoot`. Chromium exposes both in its accessibility tree, so both
  // must be walked here or visible text is lost.
  const CLOSED_SHADOW_KEY = Symbol.for("flashbrowse.closedShadowRoot");

  function shadowRootOf(el) {
    if (!el) return null;
    if (el.shadowRoot) return el.shadowRoot;
    try {
      return el[CLOSED_SHADOW_KEY] || null;
    } catch (_) {
      return null;
    }
  }

  function computedGeneratedContent(el, win, which) {
    try {
      const cs = win.getComputedStyle(el, which);
      if (!cs || cs.display === "none") return "";
      // A pseudo-element that is not visible is not in Chromium's tree.
      if (cs.visibility === "hidden" || cs.visibility === "collapse") return "";
      const raw = cs.content;
      if (!raw || raw === "none" || raw === "normal") return "";
      // Drop url(...) tokens: those are images, not text.
      const withoutUrls = raw.replace(/url\((?:[^()]|\([^()]*\))*\)/g, "");
      const parts = [];
      const re = /"(?:[^"\\]|\\.)*"/g;
      let match;
      while ((match = re.exec(withoutUrls)) !== null) {
        const text = normSpace(
          match[0].slice(1, -1).replace(/\\(["\\])/g, "$1"),
        );
        if (text) parts.push(text);
      }
      return parts.join(" ");
    } catch (_) {
      return "";
    }
  }

  // Text rendered by a `::before` / `::after` rule. Chromium includes generated
  // content in the AX tree (and in accessible names); a DOM walk must read it
  // from computed style or the visible text is lost.
  function generatedContent(el, win, which) {
    let entry = pseudoCache.get(el);
    if (!entry) {
      entry = { "::before": null, "::after": null };
      pseudoCache.set(el, entry);
    }
    if (entry[which] === null) {
      entry[which] = computedGeneratedContent(el, win, which);
    }
    return entry[which];
  }

  // An `inert` subtree cannot be focused, clicked or read by assistive
  // technology, and Chromium leaves it out of the accessibility tree. A
  // modal `<dialog>` makes everything outside it inert in the same way.
  let modalDialog;
  let modalDialogRead = false;

  function activeModalDialog() {
    if (!modalDialogRead) {
      modalDialogRead = true;
      modalDialog = null;
      try {
        modalDialog = document.querySelector("dialog:modal");
      } catch (_) {
        modalDialog = null;
      }
    }
    return modalDialog;
  }

  function inInertSubtree(el) {
    if (el.inert === true || el.hasAttribute("inert")) return true;
    const modal = activeModalDialog();
    if (modal && el !== modal) {
      // `contains` does not cross a shadow boundary, so the modal rule only
      // speaks for elements of the modal's own document tree.
      const root = el.getRootNode ? el.getRootNode() : document;
      if (root === document && !modal.contains(el)) return true;
    }
    return false;
  }

  function isElementHidden(el, win) {
    if (!el || el.nodeType !== 1) return true;
    if (SKIP_TAGS.has(tagOf(el))) return true;
    if (el.hasAttribute("hidden")) return true;
    if (el.getAttribute("aria-hidden") === "true") return true;
    if (inInertSubtree(el)) return true;
    if (tagOf(el) === "input" && (el.type || "").toLowerCase() === "hidden") return true;
    const cs = styleOf(el, win);
    if (cs) {
      if (cs.display === "none") return true;
      if (cs.visibility === "hidden" || cs.visibility === "collapse") return true;
    }
    return false;
  }

  function subtreeIsHidden(el, win) {
    if (!el || el.nodeType !== 1) return true;
    if (SKIP_TAGS.has(tagOf(el))) return true;
    if (el.hasAttribute("hidden")) return true;
    if (el.getAttribute("aria-hidden") === "true") return true;
    if (inInertSubtree(el)) return true;
    const cs = styleOf(el, win);
    if (cs && cs.display === "none") return true;
    return false;
  }

  function registerElement(el) {
    const id = nextBackendId++;
    targetNodes.push({ backendId: id, el });
    return id;
  }

  function explicitRole(el) {
    const raw = el.getAttribute("role");
    if (!raw) return null;
    for (const part of raw.trim().toLowerCase().split(/\s+/)) {
      if (!part) continue;
      if (part === "img") return "image";
      if (VALID_ARIA_ROLES.has(part)) return part;
    }
    return null;
  }

  // A landmark needs an accessible name to be exposed as one.
  function hasLandmarkName(el) {
    if (normSpace(el.getAttribute("aria-label") || "")) return true;
    if (normSpace(el.getAttribute("aria-labelledby") || "")) return true;
    if (normSpace(el.getAttribute("title") || "")) return true;
    return false;
  }

  // Chromium keeps a table in the accessibility tree as a data table only
  // when it says it is one. A `<table>` used for layout (no caption, no
  // header cells, no header group, no border) becomes `LayoutTable`, whose
  // scaffolding the compressor folds away, and the cell text is emitted by
  // the cells' children. Without this, a layout table produced a `Row:` line
  // Chrome never shows.
  function hasCellBorder(cs) {
    if (!cs) return false;
    return (parseFloat(cs.borderTopWidth) || 0) > 0
      || (parseFloat(cs.borderRightWidth) || 0) > 0
      || (parseFloat(cs.borderBottomWidth) || 0) > 0
      || (parseFloat(cs.borderLeftWidth) || 0) > 0;
  }

  function isLayoutTable(table) {
    const cached = layoutTableCache.get(table);
    if (cached !== undefined) return cached;
    let layout = false;
    if (!table.hasAttribute("role")) {
      layout = true;
      if (table.querySelector("caption, thead, tfoot, th, colgroup, col")) {
        layout = false;
      } else if (table.hasAttribute("summary") || table.hasAttribute("headers")) {
        layout = false;
      } else if (table.hasAttribute("border") && table.getAttribute("border") !== "0") {
        layout = false;
      } else if (table.querySelector("[headers]")) {
        layout = false;
      } else {
        const win = table.ownerDocument ? table.ownerDocument.defaultView : null;
        for (const cell of table.querySelectorAll("td")) {
          if (hasCellBorder(styleOf(cell, win))) {
            layout = false;
            break;
          }
        }
      }
    }
    layoutTableCache.set(table, layout);
    return layout;
  }

  function insideLayoutTable(el) {
    const table = el.closest ? el.closest("table") : null;
    return table ? isLayoutTable(table) : false;
  }

  // Sectioning content scopes a `<header>`/`<footer>`: only a page-level one
  // is a landmark, one inside an article, aside, main, nav or section is a
  // plain container.
  function hasSectioningAncestor(el) {
    for (let node = el.parentElement; node; node = node.parentElement) {
      const tag = tagOf(node);
      if (tag === "article" || tag === "aside" || tag === "main"
          || tag === "nav" || tag === "section") {
        return true;
      }
    }
    return false;
  }

  // Attributes that do not give a wrapper a meaning of its own.
  const PRESENTATION_ATTRIBUTES = new Set(["class", "style", "id", "dir", "lang", "slot", "part"]);

  function hasOnlyPresentationAttributes(el) {
    const attrs = el.attributes;
    for (let i = 0; i < attrs.length; i += 1) {
      const name = attrs[i].name;
      if (PRESENTATION_ATTRIBUTES.has(name) || name.indexOf("data-") === 0) continue;
      return false;
    }
    return true;
  }

  // An inline element Chromium does not make a node for. Chromium keeps a
  // block wrapper in the tree but folds an inline one (`span`, `b`, `code`)
  // into its parent, so the same text sits one level shallower there. The
  // Firefox walk used to emit a `generic` node for every inline wrapper,
  // which pushed a table cell's text past the row renderer's depth bound and
  // lost it.
  function isFoldableWrapper(el, role, win) {
    if (role !== "generic") return false;
    if (shadowRootOf(el)) return false;
    if (!hasOnlyPresentationAttributes(el)) return false;
    const cs = styleOf(el, win);
    if (!cs || cs.display !== "inline") return false;
    if (isNonAriaClickable(el, role, win)) return false;
    if (generatedContent(el, win, "::before") || generatedContent(el, win, "::after")) {
      return false;
    }
    return true;
  }

  function implicitRole(el) {
    const tag = tagOf(el);
    if (/^h[1-6]$/.test(tag)) return "heading";
    if (tag === "a" && el.hasAttribute("href")) return "link";
    if (tag === "button") return "button";
    // Chromium reports a <summary> as a disclosure triangle, so both
    // engines name the same control the same way.
    if (tag === "summary") return "disclosuretriangle";
    if (tag === "input") {
      const t = (el.type || "text").toLowerCase();
      if (t === "checkbox") return "checkbox";
      if (t === "radio") return "radio";
      if (t === "search") return "searchbox";
      if (t === "number") return "spinbutton";
      if (t === "range") return "slider";
      if (t === "button" || t === "submit" || t === "reset" || t === "image") {
        return "button";
      }
      // A file input reads as an ordinary button, so the tree says what it
      // is instead.
      if (t === "file") {
        return "fileinput";
      }
      if (t === "color") {
        return "color";
      }
      return "textbox";
    }
    if (tag === "textarea") return "textbox";
    if (tag === "select") return el.multiple || el.size > 1 ? "listbox" : "combobox";
    if (tag === "option") return "option";
    if (tag === "ul" || tag === "ol" || tag === "menu") return "list";
    if (tag === "li") return "listitem";
    if (tag === "table") return isLayoutTable(el) ? "LayoutTable" : "table";
    if (tag === "tr") return insideLayoutTable(el) ? "LayoutTableRow" : "row";
    if (tag === "th") {
      if (insideLayoutTable(el)) return "LayoutTableCell";
      // Chromium reports a row header as `rowheader`; the scope attribute is
      // how the author asks for one.
      return el.getAttribute("scope") === "row" ? "rowheader" : "columnheader";
    }
    if (tag === "td") return insideLayoutTable(el) ? "LayoutTableCell" : "cell";
    if (tag === "img") return "image";
    // Chromium exposes the SVG root under its own internal role.
    if (tag === "svg") return "SvgRoot";
    if (tag === "p") return "paragraph";
    if (tag === "iframe") return "Iframe";
    if (tag === "main") return "main";
    if (tag === "nav") return "navigation";
    if (tag === "header") return hasSectioningAncestor(el) ? "generic" : "banner";
    if (tag === "footer") return hasSectioningAncestor(el) ? "generic" : "contentinfo";
    if (tag === "aside") return "complementary";
    if (tag === "article") return "article";
    // A form is a landmark only when it has an accessible name; Chromium
    // exposes an unnamed one as a plain container.
    if (tag === "form") return hasLandmarkName(el) ? "form" : "generic";
    // A section with an accessible name is a region; without one it is a
    // plain container, exactly as Chromium computes it.
    if (tag === "section") return hasLandmarkName(el) ? "region" : "generic";
    if (tag === "dialog") return "dialog";
    if (tag === "label") return "LabelText";
    // Chromium reports a fieldset as a group named after its legend, and
    // the legend itself as its own node.
    if (tag === "fieldset") return "group";
    if (tag === "legend") return "legend";
    // A draggable element without a role has no entry of its own in the
    // tree, so it gets a role of its own and becomes a target.
    if (el.getAttribute && el.getAttribute("draggable") === "true") {
      const text = (el.textContent || "").trim();
      if (text && text.length <= 120) return "draggable";
    }
    return "generic";
  }

  // Maximum element depth the accessibility walk descends into.
  //
  // A page can nest elements arbitrarily deep. Walking every level can
  // exhaust the script stack and the settle budget, so the walk stops at
  // this depth and states what it left out. Nothing is dropped in silence.
  const MAX_AX_DEPTH = 100;

  // Maximum depth the name-text walk descends into.
  //
  // The name of an element is derived from the text of its subtree. That
  // walk has to stop somewhere too, and what it could not read is counted
  // with the nodes the AX walk left out.
  const MAX_NAME_TEXT_DEPTH = 200;

  // Elements the AX walk did not read because it hit its depth limit.
  let omittedNodes = 0;
  // Elements whose derived name could not be read completely because the
  // name-text walk hit its depth limit, plus the text carriers the AX walk
  // left out at its own depth limit.
  let omittedTextNodes = 0;
  // The accessible name a wrapping <label> already gave its control. Text
  // inside that label which the name already carries is not emitted again.
  let suppressName = null;

  // Count the element descendants of a node without building AX nodes for
  // them, and how many of them carry visible text. The counts are what the
  // tree reports as left out.
  function countSubtree(node) {
    let elements = 0;
    let textCarriers = 0;
    const stack = [];
    const pushChildren = (parent) => {
      const children = parent && parent.childNodes;
      if (!children) return;
      for (let i = 0; i < children.length; i += 1) stack.push(children[i]);
    };
    // Descend the way the walk descends: a shadow host renders its shadow
    // tree and not its light children, and a slot with assigned nodes renders
    // those and not its fallback. Counting only `childNodes` under-reported
    // what a depth cut left out, and counting fallback beside the assigned
    // nodes over-reported it.
    const pushRendered = (el) => {
      const shadow = el && el.nodeType === 1 ? shadowRootOf(el) : null;
      if (shadow) {
        pushChildren(shadow);
        return;
      }
      if (el && tagOf(el) === "slot" && typeof el.assignedNodes === "function") {
        const assigned = el.assignedNodes({ flatten: true });
        if (assigned.length > 0) {
          for (let i = 0; i < assigned.length; i += 1) stack.push(assigned[i]);
          return;
        }
      }
      pushChildren(el);
    };
    pushRendered(node);
    while (stack.length > 0) {
      const child = stack.pop();
      if (!child) continue;
      if (child.nodeType === 3) {
        if (child.nodeValue && normSpace(child.nodeValue)) textCarriers += 1;
        continue;
      }
      if (child.nodeType !== 1) continue;
      elements += 1;
      if (tagOf(child) === "img" && normSpace(child.getAttribute("alt") || "")) {
        textCarriers += 1;
      }
      pushRendered(child);
    }
    return { elements, textCarriers };
  }

  function textFromSubtree(node, win, skipSelfHidden, depth, preformatted) {
    if (!node) return "";
    const level = depth || 0;
    if (level > MAX_NAME_TEXT_DEPTH) {
      const counted = countSubtree(node);
      omittedTextNodes += 1;
      omittedNodes += counted.elements;
      return "";
    }
    if (node.nodeType === 3) {
      return preformatted ? normPreformatted(node.nodeValue) : normSpace(node.nodeValue);
    }
    if (node.nodeType !== 1) return "";
    const tag = tagOf(node);
    if (SUBTREE_SKIP_NAME_TAGS.has(tag)) return "";
    if (!skipSelfHidden && subtreeIsHidden(node, win)) return "";
    if (tag === "img") {
      return normSpace(node.getAttribute("alt") || "");
    }
    if (tag === "input") {
      const t = (node.type || "").toLowerCase();
      if (t === "button" || t === "submit" || t === "reset") {
        return normSpace(node.value);
      }
      return "";
    }
    if (tag === "select" || tag === "textarea") {
      return "";
    }
    const pre = preformatted || tag === "pre" || isPreformatted(node, win);
    const parts = [];
    const beforeText = generatedContent(node, win, "::before");
    if (beforeText) parts.push(beforeText);
    const nodeShadow = shadowRootOf(node);
    if (nodeShadow) {
      for (const child of nodeShadow.childNodes) {
        const t = textFromSubtree(child, win, false, level + 1, pre);
        if (t) parts.push(t);
      }
    }
    // A shadow host renders its light DOM through the slots of its shadow
    // root, never directly: an unslotted light child is not rendered at all.
    if (tag === "slot" && typeof node.assignedNodes === "function") {
      const assigned = node.assignedNodes({ flatten: true });
      const projected = assigned.length > 0 ? assigned : node.childNodes;
      for (const child of projected) {
        const t = textFromSubtree(child, win, false, level + 1, pre);
        if (t) parts.push(t);
      }
    } else {
      for (const child of node.childNodes) {
        const t = textFromSubtree(child, win, false, level + 1, pre);
        if (t) parts.push(t);
      }
    }
    const afterText = generatedContent(node, win, "::after");
    if (afterText) parts.push(afterText);
    return normSpace(parts.join(" "));
  }

  // The text a `<label>` gives to its control, without the control's own
  // subtree. A wrapping label owns everything around the control; a `for`
  // label owns its whole content.
  function labelText(label, control, win) {
    if (!label.contains || !control || !label.contains(control)) {
      return textFromSubtree(label, win, true);
    }
    const parts = [];
    for (const child of label.childNodes) {
      if (child === control || (child.contains && child.contains(control))) continue;
      const t = textFromSubtree(child, win, false);
      if (t) parts.push(t);
    }
    return normSpace(parts.join(" "));
  }

  // A control's labels: its own `for` labels and the label that wraps it, in
  // tree order. `el.labels` answers that without scanning every label in the
  // document per control.
  function labelForControl(el, win) {
    const labels = [];
    if (el.labels) {
      for (const label of el.labels) labels.push(label);
    } else {
      const ancestor = el.closest ? el.closest("label") : null;
      if (ancestor) labels.push(ancestor);
    }
    const parts = [];
    for (const label of labels) {
      const text = labelText(label, el, win);
      if (text) parts.push(text);
    }
    return normSpace(parts.join(" "));
  }

  function computeName(el, role, doc, win) {
    const labelledBy = el.getAttribute("aria-labelledby");
    if (labelledBy) {
      const root = el.getRootNode ? el.getRootNode() : doc;
      const parts = [];
      for (const id of labelledBy.trim().split(/\s+/)) {
        const ref = (root && root.getElementById ? root.getElementById(id) : null) || doc.getElementById(id);
        if (ref) {
          // A reference that carries its own `aria-label` is named by it:
          // Chromium reads the target's accessible name, not its text.
          const own = normSpace(ref.getAttribute("aria-label") || "");
          const t = own || textFromSubtree(ref, win, true);
          if (t) parts.push(t);
        }
      }
      const joined = normSpace(parts.join(" "));
      if (joined) return joined;
    }
    const ariaLabel = el.getAttribute("aria-label");
    if (ariaLabel && normSpace(ariaLabel)) {
      return normSpace(ariaLabel);
    }
    const tag = tagOf(el);
    if (tag === "input") {
      const t = (el.type || "text").toLowerCase();
      if (t === "image") {
        // Chromium's order for image buttons: alt, then value, then title.
        const alt = normSpace(el.getAttribute("alt") || "");
        if (alt) return alt;
        const value = normSpace(el.value || "");
        if (value) return value;
        const title = normSpace(el.getAttribute("title") || "");
        if (title) return title;
        return "Submit";
      }
      if (t === "button" || t === "submit" || t === "reset") {
        const v = normSpace(el.value);
        if (v) return v;
        if (t === "submit") return "Submit";
        if (t === "reset") return "Reset";
      }
      const lbl = labelForControl(el, win);
      if (lbl) return lbl;
      const ph = normSpace(el.getAttribute("placeholder") || "");
      if (ph) return ph;
      const title = normSpace(el.getAttribute("title") || "");
      if (title) return title;
      if (t === "file") return "Choose File";
      return "";
    }
    if (tag === "textarea" || tag === "select") {
      const lbl = labelForControl(el, win);
      if (lbl) return lbl;
      const ph = normSpace(el.getAttribute("placeholder") || "");
      if (ph) return ph;
      return normSpace(el.getAttribute("title") || "");
    }
    if (tag === "img") {
      return normSpace(el.getAttribute("alt") || el.getAttribute("title") || "");
    }
    if (NAME_FROM_CONTENT_ROLES.has(role)) {
      const txt = textFromSubtree(el, win, true);
      if (txt) return txt;
      return normSpace(el.getAttribute("title") || "");
    }
    if (role === "Iframe") {
      return normSpace(el.getAttribute("title") || "");
    }
    if (tag === "fieldset") {
      // Chromium names a fieldset after its legend.
      const legend = el.querySelector ? el.querySelector("legend") : null;
      if (legend) {
        const text = textFromSubtree(legend, win, true);
        if (text) return text;
      }
      return "";
    }
    if (role === "form") {
      return normSpace(el.getAttribute("title") || "");
    }
    return "";
  }

  function hasReactClick(el) {
    try {
      for (const k of Object.keys(el)) {
        if (k.startsWith("__reactProps$") && el[k] && typeof el[k].onClick === "function") {
          return true;
        }
      }
    } catch (_) {}
    return false;
  }

  // The element's parent as the page renders it. A slotted light-DOM node is
  // drawn inside the slot's parent, not next to the shadow host, so the
  // inherited cursor comes from the shadow tree.
  function renderedParent(el) {
    if (el.assignedSlot) return el.assignedSlot.parentElement;
    return el.parentElement;
  }

  function isNonAriaClickable(el, role, win) {
    if (NON_ARIA_SKIP_TAGS.has(tagOf(el)) || el.hasAttribute("role")) return false;
    if (!NON_ARIA_CLICKABLE_ROLES.has(role)) return false;
    if (el.hasAttribute("onclick") || typeof el.onclick === "function") return true;
    const cs = styleOf(el, win);
    if (cs && cs.cursor === "pointer" && el.getClientRects().length > 0) {
      const text = normSpace(el.textContent || "");
      if (!text || text.length > 120) return false;
      const parent = renderedParent(el);
      const parentCursor = parent ? styleOf(parent, win) : null;
      return !parentCursor || parentCursor.cursor !== "pointer";
    }
    // React attaches its handler as a property, not an attribute, so this is
    // the only way to see it. It is checked last because enumerating an
    // element's properties is the expensive part of this function.
    return hasReactClick(el);
  }

  function collectProperties(el, role, win) {
    const props = [];
    const addBool = (name, val) => {
      if (val) props.push({ name, value: { type: "boolean", value: true } });
    };
    if (role === "heading") {
      let level = 1;
      const ariaLevel = parseInt(el.getAttribute("aria-level") || "", 10);
      if (ariaLevel >= 1 && ariaLevel <= 6) {
        level = ariaLevel;
      } else if (/^h[1-6]$/.test(tagOf(el))) {
        level = parseInt(tagOf(el).slice(1), 10);
      }
      props.push({ name: "level", value: { type: "integer", value: level } });
    }
    addBool("disabled", Boolean(el.disabled) || el.getAttribute("aria-disabled") === "true");
    if (role === "checkbox" || role === "radio" || role === "switch" ||
        role === "menuitemcheckbox" || role === "menuitemradio") {
      const ariaChecked = el.getAttribute("aria-checked");
      const checked = ariaChecked !== null ? ariaChecked === "true" : Boolean(el.checked);
      addBool("checked", checked);
    }
    if (el.getAttribute("aria-expanded") === "true" || (tagOf(el) === "details" && el.open)) {
      addBool("expanded", true);
    }
    if (tagOf(el) === "summary" && el.parentElement && tagOf(el.parentElement) === "details") {
      addBool("expanded", Boolean(el.parentElement.open));
    }
    addBool("readonly", Boolean(el.readOnly) || el.getAttribute("aria-readonly") === "true");
    if (el.isContentEditable) {
      const mode = el.getAttribute("contenteditable") === "plaintext-only" ? "plaintext" : "richtext";
      props.push({ name: "editable", value: { type: "string", value: mode } });
    }
    addBool("required", Boolean(el.required) || el.getAttribute("aria-required") === "true");
    if (el.getAttribute("aria-selected") === "true" || (tagOf(el) === "option" && el.selected)) {
      addBool("selected", true);
    }
    if (isNonAriaClickable(el, role, win)) {
      addBool("clickable", true);
    }
    // A draggable element without a role has no entry of its own in the
    // tree, so the page is asked whether it is draggable.
    if (el.getAttribute && el.getAttribute("draggable") === "true") {
      addBool("draggable", true);
    }
    if (role === "link" && el.href) {
      props.push({ name: "url", value: { type: "string", value: el.href } });
    }
    return props.length ? props : null;
  }

  function ariaValue(el) {
    // Chromium reports the numeric `aria-valuenow` as the value and keeps
    // `aria-valuetext` for the spoken form, so the number comes first.
    const now = el.getAttribute("aria-valuenow");
    if (now !== null && normSpace(now)) return normSpace(now);
    const text = normSpace(el.getAttribute("aria-valuetext") || "");
    if (text) return text;
    return "";
  }

  function controlValue(el, role) {
    if (tagOf(el) === "input" && (el.type || "").toLowerCase() === "password") {
      // Chromium masks password values per UTF-16 unit; never expose the secret.
      const secret = el.value !== undefined ? String(el.value) : "";
      return secret
        ? { type: "string", value: "\u2022".repeat(secret.length) }
        : null;
    }
    if (
      role === "textbox" || role === "searchbox" || role === "spinbutton" ||
      role === "slider" || role === "color"
    ) {
      // An ARIA widget states its value in ARIA attributes; a custom slider
      // has no `value` property at all.
      const aria = ariaValue(el);
      if (aria) return { type: "string", value: aria };
      const v = el.value !== undefined ? String(el.value) : normSpace(el.textContent);
      return v ? { type: "string", value: v } : null;
    }
    if (role === "combobox") {
      const tag = tagOf(el);
      if (tag === "select") {
        const opt = el.selectedOptions && el.selectedOptions[0];
        const v = opt ? normSpace(opt.textContent || opt.value) : "";
        return v ? { type: "string", value: v } : null;
      }
      // A custom combobox is a `<button>` or a `<div>`. A `<button>` has a
      // `value` property (an empty string unless the author set one), so the
      // property is only trusted on the elements that own a real one; the
      // rest report the text the user reads as the value.
      const ownsValue = tag === "input" || tag === "textarea";
      const v = ownsValue && el.value !== undefined
        ? String(el.value)
        : normSpace(el.textContent);
      return v ? { type: "string", value: v } : null;
    }
    return null;
  }

  function makeAxNode(role, name, value, backendId, properties) {
    const node = {
      nodeId: String(nextAxId++),
      ignored: false,
      role: { type: "role", value: role },
      childIds: [],
    };
    if (name !== null && name !== undefined) {
      node.name = { type: "computedString", value: name };
    }
    if (value) node.value = value;
    if (backendId !== null && backendId !== undefined) {
      node.backendDOMNodeId = backendId;
    }
    if (properties) node.properties = properties;
    axNodes.push(node);
    return node;
  }

  function walkChildren(parentNode, childList, doc, win, frameChain, inArticle, slottedSeen, skipText, depth, preformatted) {
    for (const child of childList) {
      if (slottedSeen && slottedSeen.has(child)) continue;
      if (child.nodeType === 3) {
        if (skipText) continue;
        const txt = preformatted ? normPreformatted(child.nodeValue) : normSpace(child.nodeValue);
        if (!txt) continue;
        // Chromium puts a wrapping label's text on the control's name and
        // exposes it nowhere else, so the same words must not appear twice.
        // Only the exact text the control was named with is a repeat: a
        // substring match deleted distinct words that merely occurred inside
        // a longer name.
        if (suppressName !== null && suppressName === txt) continue;
        const textNode = makeAxNode("StaticText", txt, null, null, null);
        parentNode.childIds.push(textNode.nodeId);
        continue;
      }
      if (child.nodeType !== 1) continue;
      if (tagOf(child) === "slot" && typeof child.assignedNodes === "function") {
        const assigned = child.assignedNodes({ flatten: true });
        if (assigned.length > 0) {
          for (const a of assigned) {
            if (slottedSeen) slottedSeen.add(a);
          }
          walkChildren(parentNode, assigned, doc, win, frameChain, inArticle, null, skipText, depth, preformatted);
          continue;
        }
      }
      countSelectorMatch(child);
      if (subtreeIsHidden(child, win)) continue;
      walkElement(parentNode, child, doc, win, frameChain, inArticle, depth);
    }
  }

  // The label-name suppression is scoped to the element's own subtree.
  function walkElement(parentNode, el, doc, win, frameChain, inArticle, depth) {
    const previousSuppressName = suppressName;
    try {
      walkElementInner(parentNode, el, doc, win, frameChain, inArticle, depth);
    } finally {
      suppressName = previousSuppressName;
    }
  }

  function walkElementInner(parentNode, el, doc, win, frameChain, inArticle, depth) {
    const level = depth || 0;
    if (level > MAX_AX_DEPTH) {
      // The page nests deeper than the walk reads. The subtree is counted
      // as left out, and the tree says how much, so nothing is dropped in
      // silence.
      const counted = countSubtree(el);
      omittedNodes += 1 + counted.elements;
      omittedTextNodes += counted.textCarriers;
      return;
    }
    countSelectorMatch(el);
    const pre = tagOf(el) === "pre" || isPreformatted(el, win);
    const hiddenSelf = isElementHidden(el, win);
    if (hiddenSelf) {
      // If display:none or aria-hidden, subtreeIsHidden already pruned;
      // if visibility:hidden, descendants might override visibility:visible,
      // but text nodes directly inside inherit the hidden value and must not
      // be emitted.
      walkChildren(parentNode, el.childNodes, doc, win, frameChain, inArticle, null, true, level + 1, pre);
      return;
    }

    const role = explicitRole(el) || implicitRole(el);
    if (isFoldableWrapper(el, role, win)) {
      // Chromium has no node for this wrapper: its children sit where the
      // page put them, at the wrapper's own depth.
      walkChildren(parentNode, el.childNodes, doc, win, frameChain, inArticle, null, false, level, pre);
      return;
    }
    const name = computeName(el, role, doc, win);
    const props = collectProperties(el, role, win);
    const val = controlValue(el, role);
    const tag = tagOf(el);
    if (tag === "label") {
      // Only a label that WRAPS its control: Chromium keeps the text of a
      // separate `<label for>` in the tree next to the control it names.
      const control = el.querySelector ? el.querySelector("input, select, textarea, button") : null;
      if (control && !isElementHidden(control, win)) {
        const controlRole = explicitRole(control) || implicitRole(control);
        const controlName = computeName(control, controlRole, doc, win);
        // The suppression exists because the name and the label's text are
        // the same words. A control named by `aria-label` or by a
        // placeholder is named by something else, and the label's text is
        // then the only copy of it.
        const labelWords = labelText(el, control, win);
        if (controlName && labelWords && controlName === labelWords) {
          suppressName = controlName;
        }
      }
    }
    const needsBackend =
      ACTIONABLE_TAG_ROLES.has(role) ||
      role === "Iframe" ||
      role === "option" ||
      role === "color" ||
      role === "fileinput" ||
      (el.isContentEditable && (role === "generic" || role === "genericcontainer")) ||
      (props !== null && props.some((p) => p.name === "clickable" || p.name === "draggable"));
    const backendId = needsBackend ? registerElement(el) : null;
    if (backendId !== null && SELECTOR && selectorMatchIndex.has(el)) {
      selectorMatchedBackendIds.push(backendId);
    }

    const axNode = makeAxNode(role, name, val, backendId, props);
    parentNode.childIds.push(axNode.nodeId);

    const addPseudo = (text) => {
      if (!text) return;
      const node = makeAxNode("StaticText", text, null, null, null);
      axNode.childIds.push(node.nodeId);
    };
    addPseudo(generatedContent(el, win, "::before"));
    const afterText = generatedContent(el, win, "::after");
    const finish = () => addPseudo(afterText);

    // A collapsed <select> still lists its options: Chromium exposes
    // them in the accessibility tree, so both engines report the same
    // choices.
    // <textarea> internal text is already in `value`.
    if (tag === "textarea") {
      finish();
      return;
    }

    const nextInArticle = inArticle || role === "article" || role === "region";

    // Each browsing context is collected independently by the BiDi driver.
    if (tag === "iframe") {
      finish();
      return;
    }

    // Closed <details> only renders <summary>.
    if (tag === "details" && !el.open) {
      const summaries = Array.from(el.children).filter((c) => tagOf(c) === "summary");
      walkChildren(axNode, summaries, doc, win, frameChain, nextInArticle, null, false, level + 1, pre);
      finish();
      return;
    }

    // A shadow host renders its light DOM through the shadow root's slots.
    // Walking the light children as well drew every slotted node twice, and
    // drew unslotted light children the page never shows.
    const hostShadow = shadowRootOf(el);
    if (hostShadow) {
      const slottedSeen = new Set();
      walkChildren(axNode, hostShadow.childNodes, doc, win, frameChain, nextInArticle, slottedSeen, false, level + 1, pre);
      finish();
      return;
    }

    if (el.childNodes && el.childNodes.length > 0) {
      walkChildren(axNode, el.childNodes, doc, win, frameChain, nextInArticle, null, false, level + 1, pre);
    }
    finish();
  }

  const rootTitle = normSpace(document.title || "");
  const rootNode = makeAxNode(
    "RootWebArea",
    rootTitle || (location.href === "about:blank" ? "about:blank" : ""),
    null,
    registerElement(document.documentElement || document),
    null,
  );
  const startNode = document.body || document.documentElement;
  if (startNode) {
    walkChildren(rootNode, startNode.childNodes, document, window, [], false, null, false, 0, false);
  }
  return {
    nodes: axNodes,
    targets: targetNodes,
    selectorMatchCount: selectorMatchCount,
    selectorMatchedBackendIds: selectorMatchedBackendIds,
    omittedNodes: omittedNodes,
    omittedTextNodes: omittedTextNodes,
  };
})()
