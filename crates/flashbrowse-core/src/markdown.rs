//! Markdown extraction.
//!
//! One in-page script turns the visible text of a page into Markdown. Both
//! engines evaluate the same script, so the CLI `dump --format markdown` and
//! the MCP `browser_extract_markdown` tool share one implementation.
//!
//! The script walks the document in document order and emits one block per
//! leaf block, so every visible text node survives:
//!
//! - text outside the usual heading and paragraph tags is kept, which is what
//!   table and div layouts need;
//! - nothing is truncated, and nothing is dropped by a text keyed dedupe;
//! - every anchor in a block is emitted in place, not just the first one;
//! - hidden text (`display:none`, `visibility:hidden`, `aria-hidden`, the
//!   `hidden` attribute) stays out;
//! - open shadow roots and same-origin frames are walked in place.
//!
//! The script also reports how much of the page's rendered text the Markdown
//! actually carries. The reference is the browser's own `innerText`, which is
//! an independent view of the same page: it knows what is rendered and it is
//! not produced by this script. See [`Coverage`].

/// In-page extraction script; returns `{title, url, markdown, stats}`.
pub(crate) const EXTRACT_SCRIPT: &str = r#"
(() => {
  const title = document.title || '';
  const url = location.href || '';

  const SKIP_TAGS = new Set(['script', 'style', 'noscript', 'template', 'head', 'meta', 'link', 'title', 'base', 'param', 'source', 'track']);
  const BLOCK_TAGS = new Set([
    'address', 'article', 'aside', 'blockquote', 'body', 'caption', 'center', 'dd', 'details',
    'dialog', 'div', 'dl', 'dt', 'fieldset', 'figcaption', 'figure', 'footer', 'form',
    'h1', 'h2', 'h3', 'h4', 'h5', 'h6', 'header', 'hgroup', 'hr', 'html', 'legend', 'li',
    'main', 'nav', 'ol', 'p', 'pre', 'section', 'summary', 'table', 'tbody', 'td', 'tfoot',
    'th', 'thead', 'tr', 'ul'
  ]);
  const LIST_TAGS = new Set(['ul', 'ol']);
  const HEADING_TAGS = new Set(['h1', 'h2', 'h3', 'h4', 'h5', 'h6']);
  const CELL_TAGS = new Set(['td', 'th']);
  const EMPH_TAGS = new Set(['em', 'i']);
  const STRONG_TAGS = new Set(['strong', 'b']);
  // The emphasis markers are placeholders until the Markdown is assembled.
  // A placeholder is not a markdown character, so a paragraph that starts
  // with emphasis is not read as a list marker by the block escaper.
  const EMPH_MARK = '\uE000';
  const STRONG_MARK = '\uE001';
  // A label is a box of its own, so its text is a word of its own. The
  // markers around it keep it from running into the text around it, and
  // resolveLabels turns each marker pair into exactly one space.
  const LABEL_MARK = '\uE002';
  const resolveLabels = (s) => {
    if (!s || s.indexOf(LABEL_MARK) < 0) return s || '';
    const parts = String(s).split(LABEL_MARK);
    let out = '';
    for (let i = 0; i < parts.length; i++) {
      const part = parts[i];
      if (i % 2 === 1) {
        const label = part.trim();
        if (!label) continue;
        if (out) out = out.replace(/[ \t]+$/, '') + ' ';
        out += label + ' ';
      } else {
        // A label already left a space behind it, so the text that
        // follows it does not start with one of its own.
        out += (i > 0 && out.endsWith(' ')) ? part.replace(/^[ \t]+/, '') : part;
      }
    }
    return out;
  };
  const BLOCK_ROLES = new Set([
    'heading', 'listitem', 'list', 'row', 'cell', 'columnheader', 'rowheader', 'article',
    'region', 'group', 'table', 'definition', 'term'
  ]);

  const blocks = [];
  let visibleChars = 0;
  let hiddenSkipped = 0;
  let hiddenWords = 0;
  let linkCount = 0;
  const ariaCounts = new Map();
  const noteAriaHidden = (el) => {
    for (const w of wordsOf(el.textContent || '')) {
      ariaCounts.set(w, (ariaCounts.get(w) || 0) + 1);
    }
  };

  // The words an element's own text nodes carry, not its descendants'.
  const ownTextWords = (el) => {
    let words = 0;
    for (const node of el.childNodes || []) {
      if (node.nodeType === 3) words += wordsOf(node.nodeValue || '').length;
    }
    return words;
  };
  const wordsOf = (s) => {
    const m = s.toLowerCase().match(/[\p{L}\p{N}]+/gu);
    return m || [];
  };
  const normSpace = (s) => (s || '').replace(/\s+/g, ' ');
  const escMd = (s) => (s || '')
    .replace(/\\/g, '\\\\')
    .replace(/`/g, '\\`')
    .replace(/\[/g, '\\[')
    .replace(/\]/g, '\\]');
  const escUrl = (u) => {
    const s = String(u || '');
    if (/[\s()<>]/.test(s)) return '<' + s.replace(/>/g, '%3E') + '>';
    return s;
  };
  const isVisible = (el) => {
    try {
      const tag = (el.tagName || '').toLowerCase();
      // The options of a closed select are not rendered, but the
      // accessibility tree exposes them, so they are part of the page.
      if (tag === 'option' || tag === 'optgroup') return true;
      if (el.hasAttribute('hidden')) return false;
      if (typeof el.checkVisibility === 'function') {
        return el.checkVisibility({ checkVisibilityCSS: true, checkOpacity: false });
      }
      const cs = getComputedStyle(el);
      return cs.display !== 'none' && cs.visibility !== 'hidden';
    } catch (_) {
      return true;
    }
  };
  // `visibility:hidden` hides an element's own text, but a descendant can
  // turn visibility back on. `display:none` hides the whole subtree, and a
  // hidden child of a visible parent is handled by `isVisible` alone.
  const hidesOwnTextOnly = (el) => {
    try {
      const tag = (el.tagName || '').toLowerCase();
      if (tag === 'option' || tag === 'optgroup') return false;
      if (el.hasAttribute('hidden')) return false;
      const cs = getComputedStyle(el);
      if (cs.display === 'none') return false;
      return cs.visibility === 'hidden' || cs.visibility === 'collapse';
    } catch (_) {
      return false;
    }
  };
  // The children of a block or an option are separate words, not one run.
  const separates = (node) => {
    if (!node || node.nodeType !== 1) return false;
    const tag = (node.tagName || '').toLowerCase();
    const role = (node.getAttribute('role') || '').toLowerCase();
    return tag === 'option' || tag === 'optgroup' || BLOCK_TAGS.has(tag) || BLOCK_ROLES.has(role);
  };
  // Visible text of a subtree, in reading order. Hidden text, scripts and
  // styles are left out, which is what `<pre>` needs as much as a paragraph.
  const visibleText = (el) => {
    let out = '';
    const walk = (node) => {
      if (node.nodeType === 3) {
        out += node.nodeValue || '';
        return;
      }
      if (node.nodeType !== 1) return;
      const tag = (node.tagName || '').toLowerCase();
      if (SKIP_TAGS.has(tag)) return;
      if (node.getAttribute('aria-hidden') === 'true') return;
      if (!isVisible(node)) return;
      for (const child of node.childNodes) walk(child);
    };
    for (const child of el.childNodes) walk(child);
    return out;
  };
  // A fence longer than any run of backticks in the code, so code that
  // contains a fence of its own stays one block.
  const fenced = (text) => {
    let longest = 0;
    const runs = text.match(/`+/g) || [];
    for (const run of runs) longest = Math.max(longest, run.length);
    const fence = '`'.repeat(Math.max(3, longest + 1));
    return fence + '\n' + text.replace(/\s+$/, '') + '\n' + fence;
  };
  const flexContainers = new WeakSet();
  const isFlexContainer = (el) => {
    if (flexContainers.has(el)) return true;
    let display = '';
    try {
      display = getComputedStyle(el).display || '';
    } catch (_) {
      display = '';
    }
    const isFlex = display === 'flex' || display === 'inline-flex'
      || display === 'grid' || display === 'inline-grid';
    if (isFlex) flexContainers.add(el);
    return isFlex;
  };
  const pushBlock = (out, kind, text) => {
    if (!text || !text.trim()) return;
    out.push({ kind: kind, text: text });
  };
  const flush = (buf, ctx) => {
    const raw = buf.join('');
    buf.length = 0;
    const text = resolveLabels(raw).trim();
    if (!text) return;
    let body = text;
    if (/^[#>\-*+=]/.test(body)) body = '\\' + body;
    else if (/^\d+\./.test(body)) body = body.replace(/^(\d+)\./, '$1\\.');
    let prefix = '';
    let kind = 'para';
    if (ctx.markerDepth > 0) {
      const indent = '  '.repeat(Math.max(0, ctx.markerDepth - 1));
      if (ctx.state.first) {
        // An ordered list numbers its items, an unordered one marks them.
        const marker = ctx.ordered ? (ctx.listCounter.n++) + '. ' : '- ';
        prefix = indent + marker;
        kind = 'list';
        ctx.state.first = false;
      } else {
        // The continuation lines line up under the text of the item.
        prefix = indent + ' '.repeat(ctx.ordered ? 3 : 2);
      }
    }
    pushBlock(ctx.out, kind, prefix + body);
  };
  // An image keeps its alt text and its source, so a reader learns what
  // the picture shows and where it comes from.
  const imageMd = (el) => {
    const alt = el.getAttribute('alt') || '';
    const src = el.getAttribute('src') || '';
    return '![' + escMd(alt) + '](' + escUrl(src) + ')';
  };
  // Ruby text and its annotation are two words, so the annotation is
  // written in parentheses instead of being glued to the text.
  const rubyMd = (el) => {
    let base = '';
    let ann = '';
    for (const child of el.childNodes) {
      if (child.nodeType === 1) {
        const ctag = (child.tagName || '').toLowerCase();
        if (ctag === 'rt') {
          ann += collectInline(child).trim();
          continue;
        }
        if (ctag === 'rp') continue;
      }
      base += collectNode(child);
    }
    base = base.trim();
    ann = ann.trim();
    if (!base) return ann;
    if (!ann) return base;
    return base + '(' + ann + ')';
  };
  // The text of a table cell, on one line, with the blocks it holds
  // separated so two of them do not run into each other.
  const cellText = (cell) => {
    let out = '';
    const children = cell.childNodes;
    for (let i = 0; i < children.length; i++) {
      const child = children[i];
      if (child.nodeType !== 1) {
        out += collectNode(child);
        continue;
      }
      const tag = (child.tagName || '').toLowerCase();
      const role = (child.getAttribute('role') || '').toLowerCase();
      out += collectNode(child);
      if (BLOCK_TAGS.has(tag) || BLOCK_ROLES.has(role)) out += ' ';
    }
    return resolveLabels(out).replace(/\s+/g, ' ').trim();
  };
  // The rows of a table, in document order, without the rows of a table
  // that is nested inside one of its cells.
  const tableRowEls = (el) => {
    const rows = [];
    const walk = (node) => {
      const kids = node.children;
      for (let i = 0; i < kids.length; i++) {
        const child = kids[i];
        const tag = (child.tagName || '').toLowerCase();
        const role = (child.getAttribute('role') || '').toLowerCase();
        if (tag === 'table' || role === 'table') continue;
        if (tag === 'tr' || role === 'row') {
          rows.push(child);
          continue;
        }
        walk(child);
      }
    };
    walk(el);
    return rows;
  };
  const tableCellEls = (row) => {
    const cells = [];
    const kids = row.children;
    for (let i = 0; i < kids.length; i++) {
      const child = kids[i];
      const tag = (child.tagName || '').toLowerCase();
      const role = (child.getAttribute('role') || '').toLowerCase();
      if (tag === 'td' || tag === 'th') {
        cells.push(child);
        continue;
      }
      if (role === 'cell' || role === 'gridcell' || role === 'columnheader' || role === 'rowheader') {
        cells.push(child);
      }
    }
    return cells;
  };
  // The cells of a table laid out in a grid. A cell that spans several
  // columns or several rows keeps its own place in the grid, and the
  // places it covers are filled with empty cells, so every row of the
  // table ends up with the same number of cells.
  const tableGrid = (rowEls) => {
    const rows = [];
    const spanning = new Map();
    for (let r = 0; r < rowEls.length; r++) {
      const rowEl = rowEls[r];
      if (rowEl.getAttribute('aria-hidden') === 'true') {
        hiddenSkipped += 1;
        noteAriaHidden(rowEl);
        continue;
      }
      if (!isVisible(rowEl)) {
        hiddenSkipped += 1;
        hiddenWords += wordsOf(rowEl.textContent || '').length;
        continue;
      }
      const row = [];
      const ensure = (i) => {
        while (row.length <= i) row.push('');
      };
      let col = 0;
      let visibleCells = 0;
      const taken = spanning.get(r);
      const cells = tableCellEls(rowEl);
      for (const cell of cells) {
        if (cell.getAttribute('aria-hidden') === 'true') {
          hiddenSkipped += 1;
          noteAriaHidden(cell);
          continue;
        }
        if (!isVisible(cell)) {
          hiddenSkipped += 1;
          hiddenWords += wordsOf(cell.textContent || '').length;
          continue;
        }
        visibleCells += 1;
        const colspan = Math.max(1, parseInt(cell.getAttribute('colspan') || '1', 10) || 1);
        const rowspan = Math.max(1, parseInt(cell.getAttribute('rowspan') || '1', 10) || 1);
        while (taken && taken.has(col)) {
          ensure(col);
          row[col] = '';
          col += 1;
        }
        ensure(col);
        row[col] = cellText(cell);
        for (let k = 1; k < colspan; k++) {
          ensure(col + k);
          row[col + k] = '';
        }
        if (rowspan > 1) {
          for (let rr = r + 1; rr < r + rowspan; rr++) {
            if (!spanning.has(rr)) spanning.set(rr, new Set());
            const set = spanning.get(rr);
            for (let k = 0; k < colspan; k++) set.add(col + k);
          }
        }
        col += colspan;
      }
      // A row whose every cell was hidden renders nothing; emitting it
      // would add a bogus `|  |` line to the table.
      if (cells.length > 0 && visibleCells === 0) continue;
      rows.push(row);
    }
    let width = 0;
    for (const row of rows) width = Math.max(width, row.length);
    for (const row of rows) {
      while (row.length < width) row.push('');
    }
    return { rows: rows, width: width };
  };
  // The caption of a table, if it carries visible text.
  //
  // The text is collected the way the rest of the page is: a script or a
  // style inside the caption is not visible text and must not be emitted.
  const tableCaption = (el) => {
    for (const child of el.children) {
      const tag = (child.tagName || '').toLowerCase();
      const role = (child.getAttribute('role') || '').toLowerCase();
      if (tag === 'caption' || role === 'caption') {
        if (child.getAttribute('aria-hidden') === 'true') {
          hiddenSkipped += 1;
          noteAriaHidden(child);
          continue;
        }
        if (!isVisible(child)) {
          hiddenSkipped += 1;
          hiddenWords += wordsOf(child.textContent || '').length;
          continue;
        }
        const text = normSpace(collectInline(child)).trim();
        if (text) return text;
      }
    }
    return '';
  };
  const tableMarkdown = (grid) => {
    const line = (row) => {
      const cells = [];
      for (const cell of row) cells.push(String(cell).replace(/\s+/g, ' ').replace(/\|/g, '\\|').trim());
      return '| ' + cells.join(' | ') + ' |';
    };
    const lines = [];
    lines.push(line(grid.rows[0]));
    const rule = [];
    for (let i = 0; i < grid.width; i++) rule.push('---');
    lines.push('| ' + rule.join(' | ') + ' |');
    for (let r = 1; r < grid.rows.length; r++) lines.push(line(grid.rows[r]));
    return lines.join('\n');
  };
  const hasBlockContent = (el) => {
    const children = el.children;
    for (let i = 0; i < children.length; i++) {
      const child = children[i];
      const tag = (child.tagName || '').toLowerCase();
      const role = (child.getAttribute('role') || '').toLowerCase();
      if ((BLOCK_TAGS.has(tag) || BLOCK_ROLES.has(role)) && (child.textContent || '').trim()) {
        return true;
      }
      if (hasBlockContent(child)) return true;
    }
    return false;
  };
  const collectNode = (child) => {
    let out = '';
    if (child.nodeType === 3) {
      const t = normSpace(child.nodeValue);
      if (!t) return '';
      if (t.trim()) {
        out += escMd(t);
        visibleChars += t.trim().length;
      } else {
        out += ' ';
      }
      return out;
    }
    if (child.nodeType !== 1) return '';
    const tag = (child.tagName || '').toLowerCase();
    if (SKIP_TAGS.has(tag) || tag === 'br') return '';
    if (tag === 'slot') {
      // A slot has no box of its own, so the visibility check would drop it
      // before the content it projects is read.
      const assigned = child.assignedNodes ? child.assignedNodes({ flatten: true }) : [];
      if (assigned.length) {
        for (const node of assigned) out += collectNode(node);
        return out;
      }
      return collectInline(child);
    }
    if (child.getAttribute('aria-hidden') === 'true') {
      hiddenSkipped += 1;
      noteAriaHidden(child);
      return '';
    }
    if (!isVisible(child)) {
      hiddenSkipped += 1;
      // Count only the words this branch actually leaves out. A
      // `visibility:hidden` element hides its own text and re-admits a
      // descendant that turns visibility back on, so counting its whole
      // subtree reported words the payload carries, and a nested hidden
      // element was counted once per level it sat under.
      hiddenWords += hidesOwnTextOnly(child)
        ? ownTextWords(child)
        : wordsOf(child.textContent || '').length;
      // Only the hidden element's own text is hidden; a descendant can
      // override `visibility:hidden` with `visibility:visible`.
      if (hidesOwnTextOnly(child)) {
        let visible = '';
        for (const grandchild of child.children) {
          if (grandchild.getAttribute('aria-hidden') === 'true') {
            hiddenSkipped += 1;
            noteAriaHidden(grandchild);
            continue;
          }
          visible += collectNode(grandchild);
        }
        return visible;
      }
      return '';
    }
    if (EMPH_TAGS.has(tag) || STRONG_TAGS.has(tag)) {
      const mark = STRONG_TAGS.has(tag) ? STRONG_MARK : EMPH_MARK;
      const inner = collectInline(child).trim();
      return inner ? mark + inner + mark : '';
    }
    if (tag === 'img') return imageMd(child);
    if (tag === 'ruby') return rubyMd(child);
    if (tag === 'label') {
      // The label is a box of its own, so its text is a word of its own.
      // The markers keep it from running into the text around it, and the
      // flush turns each marker into exactly one space.
      const inner = collectInline(child).trim();
      return inner ? LABEL_MARK + inner + LABEL_MARK : '';
    }
    const role = (child.getAttribute('role') || '').toLowerCase();
    if (tag === 'a' && child.hasAttribute('href')) {
      const inner = collectInline(child).trim();
      if (inner) {
        linkCount += 1;
        return '[' + inner + '](' + escUrl(child.href || child.getAttribute('href') || '') + ')';
      }
      return '';
    }
    if (tag === 'iframe' || tag === 'frame') {
      let doc = null;
      try { doc = child.contentDocument; } catch (_) { doc = null; }
      if (doc && doc.body) return collectInline(doc.body);
      return '';
    }
    if (child.shadowRoot) return collectInline(child.shadowRoot);
    return collectInline(child);
  };
  const collectInline = (el) => {
    let out = '';
    const children = el.childNodes;
    // The children of a flex or grid container are separate boxes, so the
    // browser puts a line between them.
    const separated = isFlexContainer(el);
    for (let i = 0; i < children.length; i++) {
      const child = children[i];
      // Block children inside an inline run (`<a><h2>Title</h2><p>Body</p></a>`)
      // are separate boxes: without a space their words run together.
      if (out && separates(child) && !/[ \t\n]$/.test(out)) out += ' ';
      out += collectNode(child);
      if (separates(child)) out += ' ';
      else if (separated && i + 1 < children.length) out += ' ';
    }
    return resolveLabels(out);
  };
  const renderNode = (child, ctx, buf, blockParent) => {
    if (child.nodeType === 3) {
      const t = normSpace(child.nodeValue);
      if (!t) return;
      if (t.trim()) {
        buf.push(escMd(t));
        visibleChars += t.trim().length;
      } else {
        // A whitespace only text node separates inline elements. Dropping
        // it would glue two words together.
        buf.push(' ');
      }
      return;
    }
    if (child.nodeType !== 1) return;
    const tag = (child.tagName || '').toLowerCase();
    if (SKIP_TAGS.has(tag)) return;
    if (tag === 'br') {
      buf.push('\n');
      return;
    }
    if (tag === 'slot') {
      // A slot shows the light DOM content it was given. Walking the slot
      // element itself would find only its fallback, and the projected
      // content is what the reader sees.
      const assigned = child.assignedNodes ? child.assignedNodes({ flatten: true }) : [];
      if (assigned.length) {
        for (const node of assigned) renderNode(node, ctx, buf, blockParent);
      } else {
        renderInline(child, ctx, buf, false);
      }
      return;
    }
    if (child.getAttribute('aria-hidden') === 'true') {
      hiddenSkipped += 1;
      noteAriaHidden(child);
      return;
    }
    if (!isVisible(child)) {
      hiddenSkipped += 1;
      // The same accounting as the inline collector: the words this branch
      // leaves out, counted once.
      hiddenWords += hidesOwnTextOnly(child)
        ? ownTextWords(child)
        : wordsOf(child.textContent || '').length;
      // A descendant of a `visibility:hidden` element can turn visibility
      // back on; its text is visible and belongs in the payload.
      if (hidesOwnTextOnly(child)) {
        for (const grandchild of child.children) {
          if (grandchild.getAttribute('aria-hidden') === 'true') {
            hiddenSkipped += 1;
            noteAriaHidden(grandchild);
            continue;
          }
          renderNode(grandchild, ctx, buf, blockParent);
        }
      }
      return;
    }
    const role = (child.getAttribute('role') || '').toLowerCase();
    if (tag === 'iframe' || tag === 'frame') {
      let doc = null;
      try { doc = child.contentDocument; } catch (_) { doc = null; }
      if (doc && doc.body) {
        flush(buf, ctx);
        const frameBuf = [];
        const frameCtx = { listDepth: 0, markerDepth: 0, state: { first: true }, out: ctx.out };
        renderInline(doc.body, frameCtx, frameBuf, true);
        flush(frameBuf, frameCtx);
      }
      return;
    }
    if (tag === 'code' && /\n/.test(child.textContent || '')) {
      flush(buf, ctx);
      renderBlock(child, ctx);
      return;
    }
    const isBlock = BLOCK_TAGS.has(tag) || BLOCK_ROLES.has(role);
    if (!isBlock) {
      if (EMPH_TAGS.has(tag) || STRONG_TAGS.has(tag)) {
        const mark = STRONG_TAGS.has(tag) ? STRONG_MARK : EMPH_MARK;
        const sub = [];
        renderInline(child, ctx, sub, false);
        const text = sub.join('').trim();
        if (text) buf.push(mark + text + mark);
        return;
      }
      if (tag === 'img') {
        buf.push(imageMd(child));
        return;
      }
      if (tag === 'ruby') {
        buf.push(rubyMd(child));
        return;
      }
      if (tag === 'label') {
        // The label is a box of its own, so its text is a word of its own.
        // The markers keep it from running into the text around it, and
        // the flush turns each marker into exactly one space.
        const sub = [];
        renderInline(child, ctx, sub, false);
        const text = resolveLabels(sub.join('')).trim();
        if (text) buf.push(LABEL_MARK + text + LABEL_MARK);
        return;
      }
      if (tag === 'a' && child.hasAttribute('href')) {
        const inner = collectInline(child).trim();
        if (inner) {
          buf.push('[' + inner + '](' + escUrl(child.href || child.getAttribute('href') || '') + ')');
          linkCount += 1;
        }
        return;
      }
      if (child.shadowRoot) {
        renderInline(child.shadowRoot, ctx, buf, blockParent);
        return;
      }
      renderInline(child, ctx, buf, false);
      return;
    }
    if (child.shadowRoot) {
      flush(buf, ctx);
      renderInline(child.shadowRoot, ctx, buf, blockParent);
      flush(buf, ctx);
      return;
    }
    flush(buf, ctx);
    renderBlock(child, ctx);
  };
  const renderInline = (node, ctx, buf, blockParent) => {
    const children = node.childNodes;
    // The children of a flex or grid container are separate boxes, so the
    // browser puts a line between them. Without a separator the words of
    // two items run into each other.
    const separated = node.nodeType === 1 && isFlexContainer(node);
    for (let i = 0; i < children.length; i++) {
      const child = children[i];
      const separating = separates(child);
      if (separating && buf.length) buf.push(' ');
      renderNode(child, ctx, buf, blockParent);
      if (separating) buf.push(' ');
      else if (separated && i + 1 < children.length) buf.push(' ');
    }
  };
  const renderBlock = (el, ctx) => {
    const tag = (el.tagName || '').toLowerCase();
    const role = (el.getAttribute('role') || '').toLowerCase();

    // A horizontal rule is a rule in Markdown, not a missing line.
    if (tag === 'hr') {
      pushBlock(ctx.out, 'rule', '---');
      return;
    }

    // A table is a Markdown table: every row carries the same number of
    // cells and a separator row names the columns.
    if (tag === 'table' || role === 'table') {
      const rows = tableRowEls(el);
      if (rows.length) {
        const grid = tableGrid(rows);
        if (grid.rows.length && grid.width > 0) {
          // The caption is visible text of the table, so it is kept. It is
          // rendered before the table, the way a reader sees it. A table
          // that does not render as a Markdown table is walked normally,
          // and the walk emits the caption itself, so it is not emitted
          // here as well.
          const caption = tableCaption(el);
          if (caption) pushBlock(ctx.out, 'caption', caption);
          pushBlock(ctx.out, 'table', tableMarkdown(grid));
          return;
        }
      }
    }

    // A quote keeps its markers, so the reader sees what is quoted.
    if (tag === 'blockquote') {
      const quoted = [];
      const inner = { listDepth: ctx.listDepth, markerDepth: ctx.markerDepth, state: ctx.state, out: quoted };
      const buf = [];
      renderInline(el, inner, buf, true);
      flush(buf, inner);
      for (const block of quoted) {
        const text = block.text.split('\n').map((line) => '> ' + line).join('\n');
        pushBlock(ctx.out, 'quote', text);
      }
      return;
    }

    if (HEADING_TAGS.has(tag) || role === 'heading') {
      const buf = [];
      renderInline(el, ctx, buf, true);
      const text = resolveLabels(buf.join('')).trim();
      if (text) {
        let level = 1;
        if (HEADING_TAGS.has(tag)) level = parseInt(tag.slice(1), 10) || 1;
        else level = parseInt(el.getAttribute('aria-level') || '1', 10) || 1;
        if (level < 1) level = 1;
        if (level > 6) level = 6;
        pushBlock(ctx.out, 'heading', '#'.repeat(level) + ' ' + text);
      }
      return;
    }

    if (tag === 'pre' || tag === 'code') {
      // The code block is text a reader sees, so hidden subtrees and
      // `<style>`/`<script>` inside it stay out, and the fence is longer
      // than any run of backticks in the code itself.
      const text = visibleText(el);
      if (text.trim()) pushBlock(ctx.out, 'pre', fenced(text));
      return;
    }

    if (tag === 'tr' || role === 'row') {
      const cells = [];
      let blockContent = false;
      const children = el.children;
      for (let i = 0; i < children.length; i++) {
        const cell = children[i];
        const cellTag = (cell.tagName || '').toLowerCase();
        if (!CELL_TAGS.has(cellTag)) continue;
        if (!isVisible(cell)) {
          hiddenSkipped += 1;
          hiddenWords += wordsOf(cell.textContent || '').length;
          continue;
        }
        if (hasBlockContent(cell)) blockContent = true;
        const text = collectInline(cell).trim();
        if (text) cells.push(text);
      }
      if (blockContent) {
        // A cell holds blocks of its own, so the row is a container, not a
        // line of cells. Rendering it as one would flatten a nested table
        // into a single line of text.
        const inner = { listDepth: ctx.listDepth, markerDepth: ctx.markerDepth, state: ctx.state, out: ctx.out };
        const buf = [];
        renderInline(el, inner, buf, true);
        flush(buf, inner);
        return;
      }
      if (cells.length) pushBlock(ctx.out, 'row', cells.join(' | '));
      return;
    }

    if (LIST_TAGS.has(tag) || role === 'list') {
      // An ordered list numbers its items, an unordered one marks them.
      const ordered = tag === 'ol';
      let start = 1;
      if (ordered) {
        const raw = parseInt(el.getAttribute('start') || '1', 10);
        if (!isNaN(raw) && raw > 0) start = raw;
      }
      const inner = {
        listDepth: ctx.listDepth + 1,
        markerDepth: 0,
        state: { first: true },
        out: ctx.out,
        ordered: ordered,
        listCounter: { n: start }
      };
      const buf = [];
      renderInline(el, inner, buf, true);
      flush(buf, inner);
      return;
    }

    if (tag === 'li' || role === 'listitem') {
      const depth = Math.max(1, ctx.listDepth);
      const inner = {
        listDepth: depth,
        markerDepth: depth,
        state: { first: true },
        out: ctx.out,
        ordered: ctx.ordered === true,
        listCounter: ctx.listCounter || { n: 1 }
      };
      const buf = [];
      renderInline(el, inner, buf, true);
      flush(buf, inner);
      return;
    }

    const inner = { listDepth: ctx.listDepth, markerDepth: ctx.markerDepth, state: ctx.state, out: ctx.out };
    const buf = [];
    renderInline(el, inner, buf, true);
    flush(buf, inner);
  };

  pushBlock(blocks, 'heading', '# ' + escMd(title || 'Untitled'));
  const ctx = { listDepth: 0, markerDepth: 0, state: { first: true }, out: blocks };
  const buf = [];
  const body = document.body || document.documentElement;
  if (body) renderInline(body, ctx, buf, true);
  flush(buf, ctx);

  const parts = [];
  let prevKind = null;
  for (const b of blocks) {
    if (prevKind !== null) {
      const sameList = b.kind === 'list' && prevKind === 'list';
      const sameRow = b.kind === 'row' && prevKind === 'row';
      if (!sameList && !sameRow) parts.push('');
    }
    parts.push(b.text);
    prevKind = b.kind;
  }
  // The emphasis markers are placeholders until the Markdown is assembled.
  // A placeholder is not a Markdown character, so a paragraph that starts
  // with emphasis is not read as a list marker by the block escaper.
  let markdown = parts.join('\n') + '\n';
  markdown = markdown.split(EMPH_MARK).join('*').split(STRONG_MARK).join('**');
  // A marker that reached this point was not resolved where the text was
  // built, so it is resolved here instead of leaking into the output.
  markdown = resolveLabels(markdown);

  // The synthetic `# Title` heading and link destinations are not page
  // text: counting them would let the title or a URL stand in for body words
  // the extractor never wrote.
  const bodyMarkdown = parts.length > 1 ? parts.slice(1).join('\n') : '';
  const plain = bodyMarkdown.replace(/\\(.)/g, '$1').replace(/\]\([^)]*\)/g, ']');
  const browserText = (document.body && document.body.innerText) || '';
  const refCounts = new Map();
  for (const w of wordsOf(browserText)) refCounts.set(w, (refCounts.get(w) || 0) + 1);
  for (const pair of ariaCounts) {
    const have = refCounts.get(pair[0]) || 0;
    const take = Math.min(have, pair[1]);
    refCounts.set(pair[0], have - take);
  }
  const refWords = [];
  for (const pair of refCounts) {
    for (let i = 0; i < pair[1]; i++) refWords.push(pair[0]);
  }
  // The Markdown and the page text can draw the word boundaries in
  // different places. A ruby annotation is one word to the browser and
  // two words to the Markdown, and a label is two words to the browser
  // and one to the Markdown. A word of the page text that the Markdown
  // carries as several neighbouring words is carried, so it is not
  // missing.
  const mdWords = [];
  const mdLine = [];
  const mdCell = [];
  let lineNo = 0;
  for (const line of plain.split('\n')) {
    let cellNo = 0;
    for (const segment of line.split('|')) {
      for (const w of wordsOf(segment)) {
        mdWords.push(w);
        mdLine.push(lineNo);
        mdCell.push(cellNo);
      }
      cellNo += 1;
    }
    lineNo += 1;
  }
  const mdIndex = new Map();
  for (let i = 0; i < mdWords.length; i++) {
    const w = mdWords[i];
    const entry = mdIndex.get(w);
    if (entry) entry.list.push(i);
    else mdIndex.set(w, { list: [i], pos: 0 });
  }
  const mdUsed = [];
  for (let i = 0; i < mdWords.length; i++) mdUsed.push(false);
  // A run is a set of neighbouring words of one line that the Markdown
  // puts next to each other. The browser can read such a run as a single
  // word, so a page word that the Markdown carries as a run is carried.
  const runs = new Map();
  for (let i = 0; i < mdWords.length; i++) {
    let run = '';
    for (let k = 1; k <= 4 && i + k <= mdWords.length; k++) {
      if (mdLine[i + k - 1] !== mdLine[i]) break;
      if (mdCell[i + k - 1] !== mdCell[i]) break;
      run += mdWords[i + k - 1];
      if (k >= 2) {
        if (!runs.has(run)) runs.set(run, []);
        runs.get(run).push([i, k]);
      }
    }
  }
  const claimRun = (word) => {
    const entries = runs.get(word);
    if (!entries) return false;
    for (let n = 0; n < entries.length; n++) {
      const start = entries[n][0];
      const len = entries[n][1];
      let free = true;
      for (let j = 0; j < len; j++) {
        if (mdUsed[start + j]) { free = false; break; }
      }
      if (!free) continue;
      for (let j = 0; j < len; j++) mdUsed[start + j] = true;
      entries.splice(n, 1);
      return true;
    }
    return false;
  };
  let matched = 0;
  const unmatched = [];
  for (const w of refWords) {
    // A cursor, not `shift()`: consuming the next free occurrence is O(1),
    // and a long article no longer spends quadratic time here.
    const entry = mdIndex.get(w);
    if (entry && entry.pos < entry.list.length) {
      mdUsed[entry.list[entry.pos]] = true;
      entry.pos += 1;
      matched += 1;
    } else {
      unmatched.push(w);
    }
  }
  const missing = [];
  for (const w of unmatched) {
    if (claimRun(w)) {
      matched += 1;
    } else if (missing.length < 8 && missing.indexOf(w) < 0) {
      missing.push(w);
    }
  }

  // A collapsed section is a control that reveals more text when it is
  // clicked. Its text is not rendered, so the accessibility tree never
  // carried it and neither does the Markdown. The count tells the caller
  // that a click is the way to read it.
  let collapsedSections = 0;
  try {
    collapsedSections = document.querySelectorAll('details:not([open]), [aria-expanded="false"]').length;
  } catch (_) {
    collapsedSections = 0;
  }

  return {
    title: title,
    url: url,
    markdown: markdown,
    stats: {
      blocks: blocks.length,
      visible_text_chars: visibleChars,
      hidden_text_nodes_skipped: hiddenSkipped,
      hidden_text_words_skipped: hiddenWords,
      collapsed_sections: collapsedSections,
      links: linkCount,
      browser_words: refWords.length,
      matched_words: matched,
      missing: missing
    }
  };
})()
"#;

/// Word coverage of the page's rendered text inside a Markdown payload.
///
/// The in-page script compares the Markdown against `document.body.innerText`
/// and reports how many words of that rendered text it carries. A low value
/// means the extractor dropped text the browser itself shows, which is the
/// failure mode this guards against.
#[derive(Debug, Clone, Default, PartialEq, serde::Deserialize, serde::Serialize)]
#[doc(hidden)]
pub struct Coverage {
    /// Words in the browser's rendered text for the page.
    pub browser_words: usize,
    /// Those words that the Markdown contains.
    pub matched_words: usize,
    /// A sample of words the Markdown is missing.
    #[serde(default)]
    pub missing: Vec<String>,
}

/// Words below this count are too few to judge coverage on.
pub const COVERAGE_MIN_WORDS: usize = 30;

/// Coverage below this ratio is reported as a warning.
pub(crate) const COVERAGE_WARN_RATIO: f64 = 0.95;

impl Coverage {
    /// Share of the rendered text the Markdown carries, from 0.0 to 1.0.
    pub fn ratio(&self) -> f64 {
        if self.browser_words == 0 {
            return 1.0;
        }
        self.matched_words as f64 / self.browser_words as f64
    }

    /// `true` when the Markdown is missing enough of the rendered text to be
    /// worth telling the caller about.
    pub fn should_warn(&self) -> bool {
        self.browser_words >= COVERAGE_MIN_WORDS && self.ratio() < COVERAGE_WARN_RATIO
    }

    /// One line describing the gap, for a log or a tool result.
    ///
    /// The missing words are named, so the reader can see what the
    /// extraction left out instead of only how much.
    pub fn summary(&self) -> String {
        let mut line = format!(
            "markdown covers {}/{} words of the page text ({:.1}%)",
            self.matched_words,
            self.browser_words,
            self.ratio() * 100.0
        );
        if !self.missing.is_empty() {
            line.push_str("; missing: ");
            line.push_str(&self.missing.join(", "));
        }
        line
    }
}

/// What the in-page extractor saw while it walked the page.
///
/// These counters describe the extraction itself, not the page. They let a
/// caller say what happened: how many blocks were emitted, how many links
/// were rendered in place, and how many hidden text nodes were left out
/// because the page hides them (a collapsed section, a hidden tab panel).
#[derive(Debug, Clone, Default, PartialEq, serde::Deserialize, serde::Serialize)]
#[doc(hidden)]
pub struct ExtractionStats {
    /// Leaf blocks emitted into the Markdown.
    #[serde(default)]
    pub blocks: usize,
    /// Characters of visible text the walk read.
    #[serde(default)]
    pub visible_text_chars: usize,
    /// Text nodes left out because the page hides them.
    #[serde(default)]
    pub hidden_text_nodes_skipped: usize,
    /// Words of text left out because the page hides them.
    #[serde(default)]
    pub hidden_text_words_skipped: usize,
    /// Collapsed sections on the page, the kind a click reveals.
    #[serde(default)]
    pub collapsed_sections: usize,
    /// Links rendered in place.
    #[serde(default)]
    pub links: usize,
}

/// A Markdown payload plus the coverage of the page text it carries.
#[derive(Debug, Clone, Default)]
#[doc(hidden)]
pub struct MarkdownDocument {
    /// The Markdown itself.
    pub markdown: String,
    /// How much of the rendered page text the Markdown carries.
    pub coverage: Coverage,
    /// What the extractor saw while it walked the page.
    pub stats: ExtractionStats,
}

impl MarkdownDocument {
    /// Words in the Markdown payload.
    pub(crate) fn word_count(&self) -> usize {
        words(&self.markdown).len()
    }

    /// Words of the page text the payload carries.
    ///
    /// The page words are the ones the browser itself renders. The payload
    /// word count is different, because a link contributes its URL words
    /// too, so the two are not comparable.
    pub fn page_words_carried(&self) -> usize {
        if self.coverage.browser_words == 0 {
            // The extractor did not report a reference, so the payload word
            // count is the only number there is.
            self.word_count()
        } else {
            self.coverage.matched_words
        }
    }

    /// One line describing the extraction, for a log or a tool result.
    ///
    /// The line is always safe to print: it states how much of the page text
    /// the payload carries, so a reader can judge a short payload without
    /// guessing.
    pub fn summary(&self) -> String {
        let mut line = String::new();
        if self.coverage.browser_words > 0 {
            line.push_str(&format!(
                "markdown carries {}/{} words of the page text ({:.1}%)",
                self.coverage.matched_words,
                self.coverage.browser_words,
                self.coverage.ratio() * 100.0
            ));
        } else {
            line.push_str(&format!("markdown carries {} words", self.word_count()));
        }
        line.push_str(&format!(", {} links", self.stats.links));
        line.push_str(&format!(
            ", {} hidden words skipped",
            self.stats.hidden_text_words_skipped
        ));
        line.push_str(&format!(
            ", {} collapsed sections",
            self.stats.collapsed_sections
        ));
        line
    }
}

/// Remove the Markdown escapes, the way the in-page script removes them.
///
/// A backslash and the character after it become the character alone, so
/// an escaped bracket reads as the bracket it escapes.
fn strip_escapes(markdown: &str) -> String {
    let mut out = String::with_capacity(markdown.len());
    let mut chars = markdown.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            match chars.next() {
                Some(next) => out.push(next),
                None => out.push(c),
            }
            continue;
        }
        out.push(c);
    }
    out
}

/// Split a string into lowercase word tokens.
///
/// Alphanumeric runs are words; everything else separates them. This is the
/// same tokenization the in-page script uses, so the unit tests can predict
/// what the script reports.
pub fn words(text: &str) -> Vec<String> {
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(|w| w.to_lowercase())
        .collect()
}

/// Word coverage of `reference` inside `markdown`.
///
/// The Markdown is compared with its escapes removed, so a payload that
/// escapes Markdown syntax still matches the page text it carries.
pub fn word_coverage(markdown: &str, reference: &str) -> Coverage {
    // The escapes are removed the way the in-page script removes them: a
    // backslash and the character after it become the character alone.
    let plain = strip_escapes(markdown);
    // The Markdown and the page text can draw the word boundaries in
    // different places: a ruby annotation is one word to the browser and
    // two words to the Markdown, and a label is two words to the browser
    // and one to the Markdown. A word of the page text that the Markdown
    // carries as several neighbouring words is carried, so it is not
    // missing.
    let md_words: Vec<String> = words(&plain);
    // The line and the table cell of every word, so a run of neighbouring
    // words stays inside one cell of one line. A run cannot join two
    // unrelated blocks, and it cannot join two cells of a table row.
    let mut md_line: Vec<usize> = Vec::with_capacity(md_words.len());
    let mut md_cell: Vec<usize> = Vec::with_capacity(md_words.len());
    for (n, line) in plain.split('\n').enumerate() {
        for (c, segment) in line.split('|').enumerate() {
            for _ in words(segment) {
                md_line.push(n);
                md_cell.push(c);
            }
        }
    }
    let mut md_index: std::collections::HashMap<String, Vec<usize>> =
        std::collections::HashMap::new();
    for (i, word) in md_words.iter().enumerate() {
        md_index.entry(word.clone()).or_default().push(i);
    }
    let mut used: Vec<bool> = vec![false; md_words.len()];
    // A run is a set of neighbouring words of one line that the Markdown
    // puts next to each other. The browser can read such a run as a single
    // word, so a page word that the Markdown carries as a run is carried.
    let mut runs: std::collections::HashMap<String, Vec<(usize, usize)>> =
        std::collections::HashMap::new();
    for (i, _word) in md_words.iter().enumerate() {
        let Some(this_line) = md_line.get(i) else {
            break;
        };
        let Some(this_cell) = md_cell.get(i) else {
            break;
        };
        let mut run = String::new();
        for k in 1..=4usize {
            let end = i.saturating_add(k);
            let Some(word) = md_words.get(end.saturating_sub(1)) else {
                break;
            };
            let Some(line) = md_line.get(end.saturating_sub(1)) else {
                break;
            };
            let Some(cell) = md_cell.get(end.saturating_sub(1)) else {
                break;
            };
            if *line != *this_line || *cell != *this_cell {
                break;
            }
            run.push_str(word);
            if k >= 2 {
                runs.entry(run.clone()).or_default().push((i, k));
            }
        }
    }
    let ref_words = words(reference);
    let browser_words = ref_words.len();
    let mut matched = 0usize;
    let mut missing: Vec<String> = Vec::new();
    let mut unmatched: Vec<String> = Vec::new();
    // Each word's occurrences are visited in index order with a cursor, so
    // consuming one is O(1); rescanning the list per occurrence was
    // quadratic on a long page.
    let mut cursor: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    for word in ref_words {
        let mut taken = false;
        if let Some(list) = md_index.get(&word) {
            let next = cursor.entry(word.clone()).or_insert(0);
            if let Some(index) = list.get(*next).copied() {
                *next = next.saturating_add(1);
                if let Some(slot) = used.get_mut(index) {
                    *slot = true;
                }
                matched = matched.saturating_add(1);
                taken = true;
            }
        }
        if !taken {
            unmatched.push(word);
        }
    }
    for word in unmatched {
        let mut claimed = false;
        if let Some(entries) = runs.get_mut(&word) {
            let mut pick: Option<usize> = None;
            for (n, (start, len)) in entries.iter().enumerate() {
                let free = (0..*len).all(|j| {
                    let index = start.saturating_add(j);
                    !used.get(index).copied().unwrap_or(true)
                });
                if free {
                    pick = Some(n);
                    break;
                }
            }
            if let Some(n) = pick {
                if let Some((start, len)) = entries.get(n).copied() {
                    for j in 0..len {
                        let index = start.saturating_add(j);
                        if let Some(slot) = used.get_mut(index) {
                            *slot = true;
                        }
                    }
                    claimed = true;
                }
            }
        }
        if claimed {
            matched = matched.saturating_add(1);
        } else if missing.len() < COVERAGE_MIN_WORDS && !missing.contains(&word) {
            missing.push(word);
        }
    }
    Coverage {
        browser_words,
        matched_words: matched,
        missing,
    }
}

#[cfg(test)]
mod tests {
    use super::{
        word_coverage, words, Coverage, ExtractionStats, MarkdownDocument, COVERAGE_MIN_WORDS,
        COVERAGE_WARN_RATIO, EXTRACT_SCRIPT,
    };

    #[test]
    fn script_reads_the_page_and_reports_coverage() {
        assert!(EXTRACT_SCRIPT.contains("document.title"));
        assert!(EXTRACT_SCRIPT.contains("stats"));
        assert!(EXTRACT_SCRIPT.contains("checkVisibility"));
        assert!(EXTRACT_SCRIPT.contains("innerText"));
    }

    #[test]
    fn script_walks_more_than_headings_and_paragraphs() {
        // The old selector set missed every table and div layout.
        assert!(EXTRACT_SCRIPT.contains("'td'"));
        assert!(EXTRACT_SCRIPT.contains("'div'"));
    }

    #[test]
    fn words_are_lowercased_alphanumeric_runs() {
        assert_eq!(
            words("Hello, World 42!"),
            vec!["hello".to_string(), "world".to_string(), "42".to_string()]
        );
    }

    #[test]
    fn the_summary_states_what_the_payload_carries() {
        let doc = MarkdownDocument {
            markdown: "# Title\n\nSome words here".to_string(),
            coverage: Coverage {
                browser_words: 10,
                matched_words: 9,
                missing: Vec::new(),
            },
            stats: ExtractionStats {
                blocks: 2,
                visible_text_chars: 20,
                hidden_text_nodes_skipped: 3,
                hidden_text_words_skipped: 7,
                collapsed_sections: 1,
                links: 1,
            },
        };
        let summary = doc.summary();
        assert!(summary.contains("9/10 words of the page text"), "{summary}");
        assert!(summary.contains("1 links"), "{summary}");
        assert!(summary.contains("7 hidden words skipped"), "{summary}");
        assert!(summary.contains("1 collapsed sections"), "{summary}");
        assert_eq!(doc.page_words_carried(), 9);
    }

    #[test]
    fn a_payload_without_a_reference_falls_back_to_its_own_words() {
        let doc = MarkdownDocument {
            markdown: "one two three".to_string(),
            ..Default::default()
        };
        assert_eq!(doc.page_words_carried(), 3);
        assert!(doc.summary().contains("3 words"), "{}", doc.summary());
    }

    #[test]
    fn coverage_is_complete_when_every_word_is_present() {
        let c = word_coverage("the quick brown fox", "the quick brown fox");
        assert_eq!(c.browser_words, 4);
        assert_eq!(c.matched_words, 4);
        assert_eq!(c.ratio(), 1.0);
        assert!(!c.should_warn());
    }

    #[test]
    fn coverage_drops_when_the_markdown_loses_text() {
        // A page long enough to judge: the extraction kept only the title,
        // so none of the words of the body survived.
        let body = "the quick brown fox jumps over the lazy dog again and again                     while the markdown extraction lost every single one of them                     because the layout collapsed the whole page into a table";
        let c = word_coverage("# Hacker News", body);
        assert!(c.browser_words >= COVERAGE_MIN_WORDS);
        assert_eq!(c.matched_words, 0);
        assert!(c.ratio() < COVERAGE_WARN_RATIO);
        assert!(c.should_warn());
    }

    #[test]
    fn a_lost_short_page_is_not_reported() {
        // A short page has too few words to judge the extraction, so the
        // loss is not reported even when the ratio is zero.
        let c = word_coverage("# Hacker News", "the quick brown fox jumps over");
        assert_eq!(c.browser_words, 6);
        assert_eq!(c.matched_words, 0);
        assert!(c.ratio() < COVERAGE_WARN_RATIO);
        assert!(!c.should_warn());
    }

    #[test]
    fn coverage_ignores_escapes_in_the_markdown() {
        let c = word_coverage("a \\[link\\] (https://x.test)", "a link");
        assert_eq!(c.matched_words, 2);
    }

    #[test]
    fn a_short_page_is_never_reported() {
        let c = word_coverage("Hello", "Hello");
        assert!(c.browser_words < COVERAGE_MIN_WORDS);
        assert!(!c.should_warn());
    }

    #[test]
    fn an_empty_page_is_never_reported() {
        let c = Coverage::default();
        assert_eq!(c.ratio(), 1.0);
        assert!(!c.should_warn());
    }

    #[test]
    fn summary_names_the_gap() {
        let c = word_coverage("one", "one two three");
        assert!(c.summary().contains("1/3"), "{}", c.summary());
    }

    #[test]
    fn a_word_the_markdown_carries_as_a_run_is_carried() {
        // The browser reads a ruby annotation as one word, and the
        // Markdown carries it as two neighbouring words. The word is
        // carried, so it is not reported as missing.
        let c = word_coverage("Ruby 漢字(kanji) here", "Ruby 漢字kanji here");
        assert_eq!(c.browser_words, 3);
        assert_eq!(c.matched_words, 3);
        assert!(c.missing.is_empty(), "{:?}", c.missing);
    }

    #[test]
    fn a_run_does_not_join_two_lines() {
        // The two words sit on different lines, so they are not a run
        // and the joined word of the page text is really missing.
        let c = word_coverage("foo\nbar", "foobar");
        assert_eq!(c.browser_words, 1);
        assert_eq!(c.matched_words, 0);
        assert_eq!(c.missing, vec!["foobar".to_string()]);
    }

    #[test]
    fn a_run_does_not_join_two_table_cells() {
        // The two words sit in two cells of one row. A row is one line,
        // but the cells are separate boxes, so the joined word of the
        // page text is really missing.
        let c = word_coverage("| a | b |", "ab");
        assert_eq!(c.browser_words, 1);
        assert_eq!(c.matched_words, 0);
        assert_eq!(c.missing, vec!["ab".to_string()]);
    }

    #[test]
    fn a_run_joins_two_words_of_one_cell() {
        // The two words sit in one cell, so the ruby annotation is
        // carried even in a table.
        let c = word_coverage("| 漢字(kanji) |", "漢字kanji");
        assert_eq!(c.browser_words, 1);
        assert_eq!(c.matched_words, 1);
        assert!(c.missing.is_empty(), "{:?}", c.missing);
    }

    #[test]
    fn two_runs_never_claim_the_same_words() {
        // Two ruby annotations make two runs of the same words. Each one
        // claims its own words, so both page words are carried.
        let c = word_coverage("漢字(kanji) 漢字(kanji)", "漢字kanji 漢字kanji");
        assert_eq!(c.browser_words, 2);
        assert_eq!(c.matched_words, 2);
        assert!(c.missing.is_empty(), "{:?}", c.missing);
    }

    #[test]
    fn a_run_does_not_claim_a_word_that_is_already_carried() {
        // The Markdown carries the word on its own, so the run that
        // would also spell it is not needed and the count stays right.
        let c = word_coverage("漢字kanji here", "漢字kanji here");
        assert_eq!(c.browser_words, 2);
        assert_eq!(c.matched_words, 2);
        assert!(c.missing.is_empty(), "{:?}", c.missing);
    }
}
