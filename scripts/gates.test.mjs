import assert from "node:assert/strict";
import test from "node:test";
import { analyze, normalizeRendered } from "./fidelity.mjs";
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
