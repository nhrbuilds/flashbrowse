(() => {
  const SKIP_TAGS = new Set([
    "SCRIPT", "STYLE", "NOSCRIPT", "TEMPLATE", "HEAD", "META", "LINK", "BASE",
  ]);
  const ACTIONABLE_TAG_ROLES = new Set([
    "button", "link", "menuitem", "menuitemcheckbox", "menuitemradio",
    "tab", "checkbox", "radio", "switch", "textbox", "searchbox",
    "combobox", "spinbutton", "slider", "color", "fileinput",
    "disclosuretriangle",
  ]);
  const SUBTREE_SKIP_NAME_TAGS = new Set(["SCRIPT", "STYLE", "NOSCRIPT", "TEMPLATE"]);
  const NON_ARIA_SKIP_TAGS = new Set([
    "HTML", "BODY", "A", "BUTTON", "INPUT", "SELECT", "TEXTAREA", "SUMMARY", "LABEL", "OPTION",
  ]);

  let nextAxId = 1;
  let nextBackendId = 1;
  const axNodes = [];
  const targetNodes = [];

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

  function normSpace(s) {
    return (s || "").replace(/\s+/g, " ").trim();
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

  // Text rendered by a `::before` / `::after` rule. Chromium includes generated
  // content in the AX tree (and in accessible names); a DOM walk must read it
  // from computed style or the visible text is lost.
  function generatedContent(el, win, which) {
    try {
      const cs = win.getComputedStyle(el, which);
      if (!cs || cs.display === "none") return "";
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

  function isElementHidden(el, win) {
    if (!el || el.nodeType !== 1) return true;
    if (SKIP_TAGS.has(el.tagName)) return true;
    if (el.hasAttribute("hidden")) return true;
    if (el.getAttribute("aria-hidden") === "true") return true;
    if (el.tagName === "INPUT" && (el.type || "").toLowerCase() === "hidden") return true;
    try {
      const cs = win.getComputedStyle(el);
      if (cs.display === "none") return true;
      if (cs.visibility === "hidden" || cs.visibility === "collapse") return true;
    } catch (_) {}
    return false;
  }

  function subtreeIsHidden(el, win) {
    if (!el || el.nodeType !== 1) return true;
    if (SKIP_TAGS.has(el.tagName)) return true;
    if (el.hasAttribute("hidden")) return true;
    if (el.getAttribute("aria-hidden") === "true") return true;
    try {
      if (win.getComputedStyle(el).display === "none") return true;
    } catch (_) {}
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
      if (part === "img") return "image";
      if (part) return part;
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

  function implicitRole(el, ancestorsInsideArticle) {
    const tag = el.tagName;
    if (/^H[1-6]$/.test(tag)) return "heading";
    if (tag === "A" && el.hasAttribute("href")) return "link";
    if (tag === "BUTTON") return "button";
    // Chromium reports a <summary> as a disclosure triangle, so both
    // engines name the same control the same way.
    if (tag === "SUMMARY") return "disclosuretriangle";
    if (tag === "INPUT") {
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
    if (tag === "TEXTAREA") return "textbox";
    if (tag === "SELECT") return el.multiple || el.size > 1 ? "listbox" : "combobox";
    if (tag === "OPTION") return "option";
    if (tag === "UL" || tag === "OL" || tag === "MENU") return "list";
    if (tag === "LI") return "listitem";
    if (tag === "TABLE") return "table";
    if (tag === "TR") return "row";
    if (tag === "TH") return "columnheader";
    if (tag === "TD") return "cell";
    if (tag === "IMG") return "image";
    if (tag === "P") return "paragraph";
    if (tag === "IFRAME") return "Iframe";
    if (tag === "MAIN") return "main";
    if (tag === "NAV") return "navigation";
    if (tag === "HEADER") return ancestorsInsideArticle ? "generic" : "banner";
    if (tag === "FOOTER") return ancestorsInsideArticle ? "generic" : "contentinfo";
    if (tag === "ASIDE") return "complementary";
    if (tag === "ARTICLE") return "article";
    // A form is a landmark only when it has an accessible name; Chromium
    // exposes an unnamed one as a plain container.
    if (tag === "FORM") return hasLandmarkName(el) ? "form" : "generic";
    if (tag === "DIALOG") return "dialog";
    if (tag === "LABEL") return "LabelText";
    // Chromium reports a fieldset as a group named after its legend, and
    // the legend itself as its own node.
    if (tag === "FIELDSET") return "group";
    if (tag === "LEGEND") return "legend";
    // A draggable element without a role has no entry of its own in the
    // tree, so it gets a role of its own and becomes a target.
    if (el.getAttribute && el.getAttribute("draggable") === "true") {
      const text = (el.innerText || el.textContent || "").trim();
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
  // name-text walk hit its depth limit.
  let omittedTextNodes = 0;
  // The accessible name a wrapping <label> already gave its control. Text
  // inside that label which the name already carries is not emitted again.
  let suppressName = null;

  // Count the element descendants of a node without building AX nodes for
  // them. The count is what the tree reports as left out.
  function countSubtreeElements(el) {
    let count = 0;
    const stack = el && el.childNodes ? Array.prototype.slice.call(el.childNodes) : [];
    while (stack.length > 0) {
      const node = stack.pop();
      if (!node || node.nodeType !== 1) continue;
      count += 1;
      const children = node.childNodes;
      if (!children) continue;
      for (let i = 0; i < children.length; i += 1) stack.push(children[i]);
    }
    return count;
  }

  function textFromSubtree(node, win, skipSelfHidden, depth) {
    if (!node) return "";
    const level = depth || 0;
    if (level > MAX_NAME_TEXT_DEPTH) {
      omittedTextNodes += 1;
      omittedNodes += countSubtreeElements(node);
      return "";
    }
    if (node.nodeType === 3) {
      return normSpace(node.nodeValue);
    }
    if (node.nodeType !== 1) return "";
    if (SUBTREE_SKIP_NAME_TAGS.has(node.tagName)) return "";
    if (!skipSelfHidden && subtreeIsHidden(node, win)) return "";
    if (node.tagName === "IMG") {
      return normSpace(node.getAttribute("alt") || "");
    }
    if (node.tagName === "INPUT") {
      const t = (node.type || "").toLowerCase();
      if (t === "button" || t === "submit" || t === "reset") {
        return normSpace(node.value);
      }
      return "";
    }
    if (node.tagName === "SELECT" || node.tagName === "TEXTAREA") {
      return "";
    }
    const parts = [];
    const beforeText = generatedContent(node, win, "::before");
    if (beforeText) parts.push(beforeText);
    const nodeShadow = shadowRootOf(node);
    if (nodeShadow) {
      for (const child of nodeShadow.childNodes) {
        const t = textFromSubtree(child, win, false, level + 1);
        if (t) parts.push(t);
      }
    }
    for (const child of node.childNodes) {
      const t = textFromSubtree(child, win, false, level + 1);
      if (t) parts.push(t);
    }
    const afterText = generatedContent(node, win, "::after");
    if (afterText) parts.push(afterText);
    return normSpace(parts.join(" "));
  }

  function labelForControl(el, doc, win) {
    const root = el.getRootNode ? el.getRootNode() : doc;
    if (el.id) {
      const labels = (root && root.querySelectorAll ? root : doc).querySelectorAll("label[for]");
      for (const lbl of labels) {
        if (lbl.htmlFor === el.id) {
          const text = textFromSubtree(lbl, win, true);
          if (text) return text;
        }
      }
    }
    const ancestorLabel = el.closest ? el.closest("label") : null;
    if (ancestorLabel) {
      const cloneParts = [];
      for (const ch of ancestorLabel.childNodes) {
        if (ch === el || (ch.contains && ch.contains(el))) continue;
        const t = textFromSubtree(ch, win, false);
        if (t) cloneParts.push(t);
      }
      const joined = normSpace(cloneParts.join(" "));
      if (joined) return joined;
    }
    return "";
  }

  function computeName(el, role, doc, win) {
    const labelledBy = el.getAttribute("aria-labelledby");
    if (labelledBy) {
      const root = el.getRootNode ? el.getRootNode() : doc;
      const parts = [];
      for (const id of labelledBy.trim().split(/\s+/)) {
        const ref = (root && root.getElementById ? root.getElementById(id) : null) || doc.getElementById(id);
        if (ref) {
          const t = textFromSubtree(ref, win, true);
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
    if (el.tagName === "INPUT") {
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
      const lbl = labelForControl(el, doc, win);
      if (lbl) return lbl;
      const ph = normSpace(el.getAttribute("placeholder") || "");
      if (ph) return ph;
      const title = normSpace(el.getAttribute("title") || "");
      if (title) return title;
      if (t === "file") return "Choose File";
      return "";
    }
    if (el.tagName === "TEXTAREA" || el.tagName === "SELECT") {
      const lbl = labelForControl(el, doc, win);
      if (lbl) return lbl;
      const ph = normSpace(el.getAttribute("placeholder") || "");
      if (ph) return ph;
      return normSpace(el.getAttribute("title") || "");
    }
    if (el.tagName === "IMG") {
      return normSpace(el.getAttribute("alt") || el.getAttribute("title") || "");
    }
    if (
      role === "heading" || role === "button" || role === "link" ||
      role === "tab" || role === "menuitem" || role === "option" ||
      role === "checkbox" || role === "radio" || role === "switch" ||
      role === "columnheader" || role === "rowheader" || role === "cell" ||
      role === "fileinput" || role === "draggable" ||
      role === "disclosuretriangle"
    ) {
      const txt = textFromSubtree(el, win, true);
      if (txt) return txt;
      return normSpace(el.getAttribute("title") || "");
    }
    if (role === "Iframe") {
      return normSpace(el.getAttribute("title") || "");
    }
    if (el.tagName === "FIELDSET") {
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

  function isNonAriaClickable(el, role, win) {
    if (NON_ARIA_SKIP_TAGS.has(el.tagName) || el.hasAttribute("role")) return false;
    if (!["generic", "none", "presentation", "group", "section", "paragraph", "image"].includes(role)) {
      return false;
    }
    if (el.hasAttribute("onclick") || typeof el.onclick === "function" || hasReactClick(el)) {
      return true;
    }
    try {
      const cs = win.getComputedStyle(el);
      if (cs.cursor === "pointer" && el.getClientRects().length > 0) {
        const text = normSpace(el.innerText || el.textContent || "");
        if (!text || text.length > 120) return false;
        const parentCursor = el.parentElement ? win.getComputedStyle(el.parentElement).cursor : "";
        return parentCursor !== "pointer";
      }
    } catch (_) {}
    return false;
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
      } else if (/^H([1-6])$/.test(el.tagName)) {
        level = parseInt(el.tagName.slice(1), 10);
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
    if (el.getAttribute("aria-expanded") === "true" || (el.tagName === "DETAILS" && el.open)) {
      addBool("expanded", true);
    }
    if (el.tagName === "SUMMARY" && el.parentElement && el.parentElement.tagName === "DETAILS") {
      addBool("expanded", Boolean(el.parentElement.open));
    }
    addBool("readonly", Boolean(el.readOnly) || el.getAttribute("aria-readonly") === "true");
    addBool("required", Boolean(el.required) || el.getAttribute("aria-required") === "true");
    if (el.getAttribute("aria-selected") === "true" || (el.tagName === "OPTION" && el.selected)) {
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

  function controlValue(el, role) {
    if (el.tagName === "INPUT" && (el.type || "").toLowerCase() === "password") {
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
      const v = el.value !== undefined ? String(el.value) : normSpace(el.textContent);
      return v ? { type: "string", value: v } : null;
    }
    if (role === "combobox") {
      if (el.tagName === "SELECT") {
        const opt = el.selectedOptions && el.selectedOptions[0];
        const v = opt ? normSpace(opt.textContent || opt.value) : "";
        return v ? { type: "string", value: v } : null;
      }
      const v = el.value !== undefined ? String(el.value) : normSpace(el.textContent);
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

  function walkChildren(parentNode, childList, doc, win, frameChain, inArticle, slottedSeen, skipText, depth) {
    for (const child of childList) {
      if (slottedSeen && slottedSeen.has(child)) continue;
      if (child.nodeType === 3) {
        if (skipText) continue;
        const txt = normSpace(child.nodeValue);
        // Chromium puts a wrapping label's text on the control's name and
        // exposes it nowhere else, so the same words must not appear twice.
        if (txt && !(suppressName && suppressName.indexOf(txt) !== -1)) {
          const textNode = makeAxNode("StaticText", txt, null, null, null);
          parentNode.childIds.push(textNode.nodeId);
        }
        continue;
      }
      if (child.nodeType !== 1) continue;
      if (child.tagName === "SLOT" && typeof child.assignedNodes === "function") {
        const assigned = child.assignedNodes({ flatten: true });
        if (assigned.length > 0) {
          for (const a of assigned) {
            if (slottedSeen) slottedSeen.add(a);
          }
          walkChildren(parentNode, assigned, doc, win, frameChain, inArticle, null, skipText, depth);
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
      omittedNodes += 1 + countSubtreeElements(el);
      return;
    }
    countSelectorMatch(el);
    const hiddenSelf = isElementHidden(el, win);
    if (hiddenSelf) {
      // If display:none or aria-hidden, subtreeIsHidden already pruned;
      // if visibility:hidden, descendants might override visibility:visible,
      // but text nodes directly inside inherit the hidden value and must not
      // be emitted.
      walkChildren(parentNode, el.childNodes, doc, win, frameChain, inArticle, null, true, level + 1);
      return;
    }

    if (el.tagName === "INPUT" && (el.type || "").toLowerCase() === "file") {
      // Ensure file inputs stay actionable in the AX tree even when styled small.
    }

    const role = explicitRole(el) || implicitRole(el, inArticle);
    const name = computeName(el, role, doc, win);
    const props = collectProperties(el, role, win);
    const val = controlValue(el, role);
    if (el.tagName === "LABEL") {
      // Only a label that WRAPS its control: Chromium keeps the text of a
      // separate `<label for>` in the tree next to the control it names.
      const control = el.querySelector ? el.querySelector("input, select, textarea, button") : null;
      if (control && !isElementHidden(control, win)) {
        const controlRole = explicitRole(control) || implicitRole(control, inArticle);
        const controlName = computeName(control, controlRole, doc, win);
        if (controlName) suppressName = controlName;
      }
    }
    const needsBackend =
      ACTIONABLE_TAG_ROLES.has(role) ||
      role === "Iframe" ||
      role === "option" ||
      role === "color" ||
      role === "fileinput" ||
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
    if (el.tagName === "TEXTAREA") {
      finish();
      return;
    }

    const nextInArticle = inArticle || role === "article" || role === "region";

    // Each browsing context is collected independently by the BiDi driver.
    if (el.tagName === "IFRAME") {
      finish();
      return;
    }

    // Closed <details> only renders <summary>.
    if (el.tagName === "DETAILS" && !el.open) {
      const summaries = Array.from(el.children).filter((c) => c.tagName === "SUMMARY");
      walkChildren(axNode, summaries, doc, win, frameChain, nextInArticle, null, false, level + 1);
      finish();
      return;
    }

    // Shadow root (open or closed) + light DOM
    const hostShadow = shadowRootOf(el);
    if (hostShadow) {
      const slottedSeen = new Set();
      walkChildren(axNode, hostShadow.childNodes, doc, win, frameChain, nextInArticle, slottedSeen, false, level + 1);
      if (el.childNodes.length > 0) {
        walkChildren(axNode, el.childNodes, doc, win, frameChain, nextInArticle, slottedSeen, false, level + 1);
      }
      finish();
      return;
    }

    if (el.childNodes && el.childNodes.length > 0) {
      walkChildren(axNode, el.childNodes, doc, win, frameChain, nextInArticle, null, false, level + 1);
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
    walkChildren(rootNode, startNode.childNodes, document, window, [], false, null, false, 0);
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
