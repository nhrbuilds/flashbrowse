//! Page scripts shared by the Chrome and Firefox `select` implementations.
//!
//! Both engines run the same JavaScript, so every function starts by resolving
//! its element and optional argument from either calling convention:
//!
//! * Chrome `Runtime.callFunctionOn` binds the element to `this` and passes
//!   the remaining arguments positionally;
//! * WebDriver BiDi `script.callFunction` passes the element as the first
//!   argument, followed by the rest.
//!
//! The `el` / `want` pair below therefore works unchanged on both.
//!
//! Every option rectangle is reported in the coordinate space the engine's own
//! click helper uses. `getBoundingClientRect` is relative to the frame the
//! script runs in, so a combobox inside a same-process iframe has to add the
//! iframe's own offset, which the script walks itself and reports through
//! `offsetApplied`. A cross-origin frame cannot be walked from here, which is
//! why the Rust side still adds the owner frame offset when the script reports
//! that it applied none.

/// Classify the target: native `<select>`, a framework combobox, or neither.
pub(super) const CLASSIFY_JS: &str = r#"function(a) {
  const el = (this && this.tagName) ? this : a;
  if (!el || !el.tagName) return 'other';
  if (el.tagName === 'SELECT') return 'native';
  const role = (el.getAttribute && el.getAttribute('role')) || '';
  const popup = (el.getAttribute && el.getAttribute('aria-haspopup')) || '';
  if (role === 'combobox' || popup === 'listbox' || popup === 'menu' || popup === 'true') {
    return 'combobox';
  }
  if (el.tagName === 'INPUT' && el.getAttribute('aria-expanded') !== null) return 'combobox';
  if (el.querySelector && el.querySelector('[role="combobox"], input[aria-expanded], [aria-haspopup="listbox"]')) {
    return 'combobox';
  }
  return 'other';
}"#;

/// Native `<select>`: match and set the value without opening the popup.
pub(super) const NATIVE_SELECT_JS: &str = r#"function(a, b) {
  const el = (this && this.tagName) ? this : a;
  const want = (this && this.tagName) ? a : b;
  if (!el || el.tagName !== 'SELECT') return JSON.stringify({ status: 'not-a-select' });
  const norm = (s) => String(s == null ? '' : s).replace(/[\u200B\u00AD]/g, '').trim().replace(/\s+/g, ' ');
  const wanted = norm(want);
  const options = Array.from(el.options);
  const labelOf = (o) => (o.label !== undefined && o.label !== '' ? o.label : o.text);
  const disabled = (o) => o.disabled || !!(o.closest && o.closest('optgroup[disabled]'));
  const matches = options.filter((o) => !disabled(o) && (norm(labelOf(o)) === wanted || norm(o.value) === wanted));
  if (!matches.length) {
    return JSON.stringify({
      status: 'no-match',
      available: options.filter((o) => !disabled(o)).map(labelOf)
    });
  }
  // A select that takes one choice replaces the old one. A select that
  // takes many keeps what is already chosen, so a caller can build a
  // selection with more than one call instead of losing the earlier
  // choices every time.
  if (!el.multiple) {
    for (const o of options) o.selected = false;
  }
  const chosen = el.multiple ? matches : [matches[0]];
  for (const o of chosen) o.selected = true;
  el.dispatchEvent(new Event('input', { bubbles: true, composed: true }));
  el.dispatchEvent(new Event('change', { bubbles: true, composed: true }));
  const selected = options.filter((o) => o.selected).map((o) => o.value);
  return JSON.stringify({ status: 'ok', values: selected });
}"#;

/// Framework combobox: read the visible option list and locate the wanted one.
///
/// Candidates are scoped to the popup this combobox owns: the element named by
/// `aria-controls` / `aria-owns`, else a visible listbox or menu, else
/// `role="option"` anywhere. A whole-document scan would let a navigation menu
/// or an unrelated `data-value` element win over the real popup.
///
/// The matched option is scrolled into view before its rectangle is read, so
/// the returned coordinates are the ones a real click must use. Options are
/// only collected from the combobox's own document and its open shadow roots.
pub(super) const FIND_OPTIONS_JS: &str = r#"function(a, b, c) {
  const native = !!(this && this.tagName);
  const el = native ? this : a;
  const want = native ? a : b;
  const applyOffset = native ? b : c;
  const norm = (s) => String(s == null ? '' : s).replace(/[\u200B\u00AD]/g, '').trim().replace(/\s+/g, ' ');
  const wanted = norm(want);

  // Offset from this frame's viewport to the top frame's viewport, for a
  // same-process iframe the script can walk itself. Chrome needs it because its
  // click helper works in the top frame's viewport; Firefox clicks inside the
  // combobox's own context, so it passes `false`.
  let offsetX = 0, offsetY = 0, offsetApplied = false;
  if (applyOffset) {
    try {
      let win = window;
      while (win && win.parent && win !== win.parent) {
        const fe = win.frameElement;
        if (!fe) break;
        const r = fe.getBoundingClientRect();
        const cs = win.parent.getComputedStyle(fe);
        offsetX += r.left + (parseFloat(cs.borderLeftWidth) || 0) + (parseFloat(cs.paddingLeft) || 0);
        offsetY += r.top + (parseFloat(cs.borderTopWidth) || 0) + (parseFloat(cs.paddingTop) || 0);
        offsetApplied = true;
        win = win.parent;
      }
    } catch (_) {}
  }

  const visibleRoot = (node) => {
    let cur = node;
    while (cur && cur.nodeType === 1) {
      if (cur.getAttribute && cur.getAttribute('aria-hidden') === 'true') return false;
      let cs = null;
      try { cs = getComputedStyle(cur); } catch (_) { cs = null; }
      if (cs && (cs.visibility === 'hidden' || cs.display === 'none' || cs.pointerEvents === 'none')) return false;
      cur = cur.parentElement || (cur.getRootNode && cur.getRootNode().host) || null;
    }
    return true;
  };

  const shadowRoots = [];
  const collectShadow = (root) => {
    if (!root || !root.querySelectorAll) return;
    for (const node of root.querySelectorAll('*')) {
      if (node.shadowRoot) { shadowRoots.push(node.shadowRoot); collectShadow(node.shadowRoot); }
    }
  };
  collectShadow(document);

  const scopeRoots = [];
  const linked = String((el && el.getAttribute && (el.getAttribute('aria-controls') || el.getAttribute('aria-owns'))) || '').trim();
  if (linked) {
    for (const id of linked.split(/\s+/)) {
      const node = document.getElementById(id);
      if (node && visibleRoot(node)) scopeRoots.push(node);
    }
  }
  if (!scopeRoots.length) {
    const findPopups = (root) => {
      if (!root || !root.querySelectorAll) return;
      for (const node of root.querySelectorAll('[role="listbox"], [role="menu"]')) {
        if (visibleRoot(node)) scopeRoots.push(node);
      }
    };
    findPopups(document);
    for (const sr of shadowRoots) findPopups(sr);
  }
  const scoped = scopeRoots.length > 0;
  const searchRoots = scoped ? scopeRoots : [document].concat(shadowRoots);
  const selector = scoped
    ? '[role="option"], [role="menuitem"], [role="menuitemradio"], [data-value]'
    : '[role="option"]';

  const seen = new Set();
  const candidates = [];
  const collect = (root) => {
    if (!root || !root.querySelectorAll) return;
    for (const node of root.querySelectorAll(selector)) {
      if (seen.has(node)) continue;
      seen.add(node);
      candidates.push(node);
    }
    if (scoped) return;
    for (const node of root.querySelectorAll('*')) {
      if (node.shadowRoot) collect(node.shadowRoot);
    }
  };
  for (const root of searchRoots) collect(root);

  const labelOf = (node) => norm(node.textContent || node.getAttribute('aria-label') || '');
  const valueOf = (node) => node.getAttribute('data-value') || node.getAttribute('value') || '';
  const disabled = (node) => node.getAttribute('aria-disabled') === 'true'
    || node.hasAttribute('disabled')
    || !!(node.closest && node.closest('[aria-disabled="true"]'));
  const rectOf = (node) => {
    if (!visibleRoot(node)) return null;
    const r = node.getBoundingClientRect();
    if (r.width <= 0 || r.height <= 0) return null;
    return { x: r.left, y: r.top, width: r.width, height: r.height };
  };

  const rows = [];
  for (const node of candidates) {
    const rect = rectOf(node);
    if (!rect) continue;
    rows.push({ node: node, label: labelOf(node), value: norm(valueOf(node)), disabled: disabled(node), rect: rect });
  }
  const usable = rows.filter((row) => !row.disabled);
  const hits = usable.filter((row) => row.label === wanted || row.value === wanted);
  let hit = null;
  if (hits.length) {
    // Several matches means several popups or a duplicated list: take the one
    // nearest the combobox rather than whichever came first in the document.
    const er = el && el.getBoundingClientRect ? el.getBoundingClientRect() : { left: 0, top: 0 };
    const dist = (r) => Math.abs(r.x - er.left) + Math.abs(r.y - er.top);
    hits.sort((p, q) => dist(p.rect) - dist(q.rect));
    hit = hits[0];
  }
  let match = null;
  if (hit) {
    try { hit.node.scrollIntoView({ block: 'nearest', inline: 'nearest', behavior: 'instant' }); } catch (_) {}
    const rect = rectOf(hit.node) || hit.rect;
    match = {
      x: rect.x + offsetX,
      y: rect.y + offsetY,
      width: rect.width,
      height: rect.height,
      label: hit.label,
      value: hit.value
    };
  }
  const input = el && el.matches && el.matches('input')
    ? el
    : (el && el.querySelector
      ? el.querySelector('input:not([type="hidden"]):not([type="checkbox"]):not([type="radio"]):not([type="button"]):not([type="submit"])')
      : null);
  const hasInput = !!input && visibleRoot(input);
  return JSON.stringify({
    count: rows.length,
    match: match,
    available: usable.map((row) => row.label || row.value),
    hasInput: hasInput,
    offsetApplied: offsetApplied
  });
}"#;

/// Focus the editable control inside a combobox, for a filtering popup that
/// only renders options after typing. Returns `'ok'` or `'none'`.
///
/// This deliberately does not click: the popup is already open, and clicking a
/// toggle-style combobox again would close it.
pub(super) const FOCUS_INPUT_JS: &str = r#"function(a) {
  const el = (this && this.tagName) ? this : a;
  if (!el) return 'none';
  const input = el.matches && el.matches('input')
    ? el
    : (el.querySelector
      ? el.querySelector('input:not([type="hidden"]):not([type="checkbox"]):not([type="radio"]):not([type="button"]):not([type="submit"])')
      : null);
  if (!input) return 'none';
  try { input.focus(); } catch (_) { return 'none'; }
  return document.activeElement === input ? 'ok' : 'none';
}"#;

/// The script that selects the text of the editable input of a combobox.
///
/// The keyboard shortcut that selects all is the platform's own and Chrome
/// only recognises it on some platforms, so the selection is made on the
/// input itself.
pub(super) const SELECT_INPUT_TEXT_JS: &str = r#"function(a) {
  const el = (this && this.tagName) ? this : a;
  if (!el) return 'none';
  const input = el.matches && el.matches('input')
    ? el
    : (el.querySelector
      ? el.querySelector('input:not([type="hidden"])')
      : null);
  if (!input) return 'none';
  try { input.focus(); } catch (_) { return 'none'; }
  if (typeof input.select === 'function') {
    try { input.select(); return 'ok'; } catch (_) { return 'none'; }
  }
  return 'none';
}"#;

/// A short description of what the target actually is, for the error message.
pub(super) const DESCRIBE_JS: &str = r#"function(a) {
  const el = (this && this.tagName) ? this : a;
  const tag = el && el.tagName ? el.tagName.toLowerCase() : 'unknown';
  const role = el && el.getAttribute ? el.getAttribute('role') : null;
  return role ? tag + ' (role=' + role + ')' : tag;
}"#;

/// The combobox state used to tell a real selection from a missed click.
pub(super) const VERIFY_JS: &str = r#"function(a) {
  const el = (this && this.tagName) ? this : a;
  const expanded = el && el.getAttribute ? el.getAttribute('aria-expanded') : null;
  const input = el && el.matches && el.matches('input') ? el : (el && el.querySelector ? el.querySelector('input') : null);
  const text = el && el.textContent ? String(el.textContent).replace(/\s+/g, ' ').trim() : '';
  const value = input && input.value !== undefined ? String(input.value) : text;
  return JSON.stringify({ expanded: expanded, value: value });
}"#;
