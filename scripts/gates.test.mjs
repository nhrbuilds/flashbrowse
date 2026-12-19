import assert from "node:assert/strict";
import test from "node:test";
import { analyze, normalizeRendered } from "./fidelity.mjs";
import {
  dropWholeWords,
  expectedTexts,
  presentInLines,
} from "./text-recall.mjs";
import { stabilitySha } from "./stability.mjs";

function node(id, role, name, childIds = [], extra = {}) {
  return {
    nodeId: id,
    role: { value: role },
    name: { value: name },
    childIds,
    ignored: false,
    ...extra,
  };
}

test("fidelity normalizes rendered escapes and non-breaking spaces", () => {
  const text = "Coded and maintained with ❤️\u00a0by flashbrowse\nnext line";
  const raw = [node("1", "StaticText", text)];
  const tree = "Coded and maintained with ❤️ by flashbrowse\\nnext line";
  assert.equal(analyze(raw, tree).missing.length, 0);
  assert.equal(normalizeRendered('Say \\"hello\\"'), 'Say "hello"');
});

test("fidelity checks complete control values instead of excusing their text", () => {
  const text = `Line 1\nLine 2 with "quotes" and ${"x".repeat(100)} TAIL_MARKER`;
  const raw = [
    node("1", "textbox", "Notes", ["2"], { value: { value: text } }),
    node("2", "StaticText", text),
  ];
  const escaped = text.replaceAll("\\", "\\\\").replaceAll('"', '\\"').replaceAll("\n", "\\n");
  assert.equal(analyze(raw, `[1] Textbox: "Notes" (value="${escaped}")`).missing.length, 0);
  assert.equal(analyze(raw, '[1] Textbox: "Notes" (value="truncated")').missing.length, 1);
});

test("fidelity does not treat an ignored named ancestor as rendered", () => {
  const raw = [
    node("1", "paragraph", "Important note", ["2"], { ignored: true }),
    node("2", "StaticText", "Important note"),
  ];
  assert.equal(analyze(raw, "Important note").missing.length, 0);
  assert.equal(analyze(raw, "empty").missing.length, 1);
});

test("stability hashes ignore session action ids but preserve all other text", () => {
  const first = '  [12] Link: "Next"\n  Row: [12] Next\n b #12 Next\n';
  const second = '  [90] Link: "Next"\n  Row: [90] Next\n b #90 Next\n';
  assert.equal(stabilitySha(first), stabilitySha(second));
  assert.notEqual(stabilitySha(first), stabilitySha(second.replace("Next", "Previous")));
});

// The text-recall rule of the token gate: it decides whether a visible text
// survived the compression, so it has to read the rendered tree the way a
// reader reads it. The renderer escapes what a line may not contain, and the
// browser writes a non-breaking space inside a name; a rule that compares
// the raw strings reports texts the tree carries as lost.
test("the text-recall rule reads the rendered tree back", () => {
  const lines = [
    '  [1] Link: "Number\u00a0Resources"',
    '  Text: first line\\nsecond line',
    '  Text: say \\"hello\\"',
  ];
  // The non-breaking space in the tree is the space of the text.
  assert.equal(presentInLines(lines, "Number Resources"), true);
  assert.equal(presentInLines(lines, "Number\u00a0Resources"), true);
  // The line break the renderer escaped is the space of the text.
  assert.equal(presentInLines(lines, "first line second line"), true);
  // The quote the renderer escaped is the quote of the text.
  assert.equal(presentInLines(lines, 'say "hello"'), true);
  // A text the tree does not carry is still not carried.
  assert.equal(presentInLines(lines, "Number Resources Now"), false);
});

test("the text-recall rule keeps the texts a tree has to carry", () => {
  const raw = [
    { nodeId: "1", role: { value: "StaticText" }, name: { value: "Number\u00a0Resources" }, childIds: [] },
    { nodeId: "2", role: { value: "StaticText" }, name: { value: "plain text" }, childIds: [] },
  ];
  assert.deepEqual(expectedTexts(raw), ["Number Resources", "plain text"]);
});

test("the drop mutation removes a string the rule would otherwise find", () => {
  const rendered = '  Text: first line\\nsecond line';
  const dropped = dropWholeWords(rendered, "first line second line");
  assert.equal(presentInLines([dropped], "first line second line"), false);
});
