// The text-recall rule of the token gate.
//
// One implementation, used by `eval/token-gate.mjs` and asserted by
// `scripts/gates.test.mjs`, so the rule that decides whether a visible text
// survived is the rule the CI test checks.
//
// The rule has to read the rendered tree the way a reader reads it:
//
//   - the renderer escapes what a line may not contain (`\"`, `\n`, `\r`,
//     `\t`), so the rendered side is read back before a text is looked for
//     in it;
//   - the whitespace is collapsed on both sides, and a non-breaking space
//     counts as a space: the browser writes `Number Resources` inside a
//     link name and the text run next to it carries a plain space.
//
// Without the second step the rule reported 1,194 missing strings on 50
// real pages that the tree carries.

/// Collapse every run of whitespace into one space.
export const normalizeWs = (s) => String(s).split(/\s+/u).filter(Boolean).join(" ");

/// Read a rendered line back: the escapes the renderer wrote are the text it
/// stands for.
export const readBack = (line) =>
  String(line).replace(/\\(["\\nrt])/g, (_, escaped) =>
    escaped === "n" || escaped === "r" || escaped === "t" ? " " : escaped,
  );

/// A rendered line, read back and with its whitespace collapsed.
export const normalizeRendered = (text) => normalizeWs(readBack(text));

/// Roles whose accessible name is a name the page gave them.
const NAME_BEARING = new Set([
  "statictext", "heading", "button", "link", "menuitem", "menuitemcheckbox",
  "menuitemradio", "tab", "checkbox", "radio", "switch", "cell", "gridcell",
  "columnheader", "rowheader", "listitem", "paragraph", "textbox", "searchbox",
  "combobox", "spinbutton", "slider", "option",
]);

export const isPunctuationOnly = (s) =>
  [...s].every((c) => /[!-/:-@[-`{-~\s]/u.test(c)) && [...s].some((c) => /[!-/:-@[-`{-~]/u.test(c));

/// Whether a name carries a text as a whole word.
///
/// A name the page gave an ancestor (an `aria-label` on a paragraph) does
/// not carry the text inside it, so that text is still the only copy and has
/// to be in the render. Only a name assembled from the children excuses them.
const nameCarries = (haystack, needle) => {
  haystack = normalizeWs(haystack);
  needle = normalizeWs(needle);
  if (!needle || needle.length > haystack.length) return false;
  for (let from = 0; ; ) {
    const at = haystack.indexOf(needle, from);
    if (at < 0) return false;
    const before = at === 0 ? "" : haystack[at - 1];
    const after = haystack[at + needle.length] ?? "";
    if (!/[\p{L}\p{N}]/u.test(before) && !/[\p{L}\p{N}]/u.test(after)) return true;
    from = at + needle.length;
  }
};

/// The visible texts of a raw accessibility tree that the render has to
/// carry.
///
/// The rules mirror `crates/flashbrowse-core/tests/fidelity.rs`: text is
/// decorative when an ancestor within three levels renders its own name,
/// when it is punctuation only, and when the node concatenates meaningful
/// children. Keeping the two lists identical is the point: a gate that
/// disagrees with the test proves nothing.
export function expectedTexts(raw) {
  const byId = new Map(raw.map((n) => [n.nodeId, n]));
  const parentOf = new Map();
  for (const node of raw) for (const child of node.childIds ?? []) parentOf.set(child, node.nodeId);
  const roleOf = (id) => String(byId.get(id)?.role?.value ?? "").toLowerCase();
  const nameOf = (id) => String(byId.get(id)?.name?.value ?? "").trim();
  const hasMeaningfulChild = (id) =>
    (byId.get(id)?.childIds ?? []).some((child) => !["inlinetextbox", "none"].includes(roleOf(child)));
  const hasNamedAncestor = (id, depth, text) => {
    let current = id;
    for (let i = 0; i < depth; i += 1) {
      const parent = parentOf.get(current);
      if (!parent) return false;
      if (NAME_BEARING.has(roleOf(parent)) && nameCarries(nameOf(parent), text)) return true;
      current = parent;
    }
    return false;
  };
  const out = [];
  for (const node of raw) {
    if (node.ignored) continue;
    if (roleOf(node.nodeId) !== "statictext") continue;
    const name = normalizeWs(String(node.name?.value ?? ""));
    if (!name || isPunctuationOnly(name)) continue;
    if (hasMeaningfulChild(node.nodeId)) continue;
    if (hasNamedAncestor(node.nodeId, 3, name)) continue;
    out.push(name);
  }
  return out;
}

const escapeRe = (s) => s.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");

/// A pattern that matches `needle` only as a whole word.
///
/// Letters, digits and underscore bound a word. Everything else, including
/// the `[` of an action id and the space before a name, does not.
export const wordPattern = (needle) =>
  new RegExp(`(?<![\\p{L}\\p{N}_])${escapeRe(normalizeWs(needle))}(?![\\p{L}\\p{N}_])`, "u");

/// Whether one rendered line carries `needle` as a whole word.
export function presentInLines(lines, needle) {
  const pattern = wordPattern(needle);
  return lines.some((line) => pattern.test(normalizeRendered(line)));
}

/// Replace every whole-word occurrence of `needle` with a marker.
///
/// Used only by `--drop`, which simulates a lost string so the gate can be
/// mutation tested. The escaped form of the needle is dropped as well: the
/// renderer prints a line break inside a name as `\n`, and the string the
/// gate looks for is the name with a space.
export function dropWholeWords(text, needle) {
  const parts = normalizeWs(needle).split(" ").filter(Boolean).map(escapeRe);
  if (parts.length === 0) return text;
  // A space in the needle is a space in the tree, unless the renderer
  // printed the line break inside the name as `\n`: the two characters of
  // the escape stand where the needle has a space.
  const inner = parts.join("(?: |\\\\n|\\\\r|\\\\t)");
  const pattern = new RegExp(`(?<![\\p{L}\\p{N}_])${inner}(?![\\p{L}\\p{N}_])`, "gu");
  return text.replace(pattern, "«dropped»");
}

/// The strings that appear more than once in a rendered tree.
export function duplicatesIn(text, names) {
  const counts = new Map();
  const rendered = normalizeRendered(text);
  for (const name of names) {
    if (name.length < 4) continue;
    const matches = rendered.match(new RegExp(wordPattern(name).source, "gu"));
    if (matches && matches.length > 1) counts.set(name, matches.length);
  }
  return [...counts];
}
