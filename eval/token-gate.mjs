#!/usr/bin/env node
// Deterministic token gate over the fixture corpus.
//
// Renders every fixture through one `dump --format fidelity` call (raw AX tree
// and rendered tree from the same open), tokenizes the rendered tree with two
// real tokenizers, and checks the two accuracy rules that the compressor must
// never break: every visible StaticText string survives, and a fixture does not
// spend more tokens than the recorded baseline.
//
// Record the baseline before a compressor change, on the release binary of the
// previous version:
//
//   node eval/token-gate.mjs --record eval/results/token-baseline.json
//
// Then check a build against it:
//
//   node eval/token-gate.mjs --check eval/results/token-baseline.json
//
// Exits 1 on a missing string, on a duplicate string a baseline did not have,
// or on a token regression. Sequential by design: one fixture at a time.

import { execFile } from "node:child_process";
import { createServer } from "node:http";
import { readFile, readdir, writeFile } from "node:fs/promises";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { promisify } from "node:util";
import { encode as encodeCl100k } from "gpt-tokenizer/encoding/cl100k_base";
import { encode as encodeO200k } from "gpt-tokenizer/encoding/o200k_base";

const run = promisify(execFile);
const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const fixtures = path.join(root, "crates/flashbrowse-core/tests/fixtures");

// Mirrors `crates/flashbrowse-core/tests/fidelity.rs`: text is decorative when
// an ancestor within three levels renders its own name, when it is punctuation
// only, and when the node concatenates meaningful children. Keeping the two
// lists identical is the point: a gate that disagrees with the test proves
// nothing.
const NAME_BEARING = new Set([
  "statictext", "heading", "button", "link", "menuitem", "menuitemcheckbox",
  "menuitemradio", "tab", "checkbox", "radio", "switch", "cell", "gridcell",
  "columnheader", "rowheader", "listitem", "paragraph", "textbox", "searchbox",
  "combobox", "spinbutton", "slider", "option",
]);

const normalizeWs = (s) => s.split(/\s+/u).filter(Boolean).join(" ");

const isPunctuationOnly = (s) =>
  [...s].every((c) => /[!-/:-@[-`{-~\s]/u.test(c)) && [...s].some((c) => /[!-/:-@[-`{-~]/u.test(c));

function expectedTexts(raw) {
  const byId = new Map(raw.map((n) => [n.nodeId, n]));
  const parentOf = new Map();
  for (const node of raw) for (const child of node.childIds ?? []) parentOf.set(child, node.nodeId);
  const roleOf = (id) => String(byId.get(id)?.role?.value ?? "").toLowerCase();
  const nameOf = (id) => String(byId.get(id)?.name?.value ?? "").trim();
  const hasMeaningfulChild = (id) =>
    (byId.get(id)?.childIds ?? []).some((child) => !["inlinetextbox", "none"].includes(roleOf(child)));
  const hasNamedAncestor = (id, depth) => {
    let current = id;
    for (let i = 0; i < depth; i += 1) {
      const parent = parentOf.get(current);
      if (!parent) return false;
      if (NAME_BEARING.has(roleOf(parent)) && nameOf(parent)) return true;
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
    if (hasNamedAncestor(node.nodeId, 3)) continue;
    out.push(name);
  }
  return out;
}

function usage() {
  console.error(
    "usage: node eval/token-gate.mjs --record <out.json> [--check <baseline.json>] " +
      "[--binary ./target/release/flashbrowse] [--filter <substring>]",
  );
}

function parseArgs(argv) {
  const opts = { record: null, check: null, binary: "./target/release/flashbrowse", filter: "" };
  for (let i = 0; i < argv.length; i += 1) {
    const arg = argv[i];
    const next = () => {
      const value = argv[++i];
      if (value === undefined) {
        usage();
        process.exit(2);
      }
      return value;
    };
    if (arg === "--record") opts.record = next();
    else if (arg === "--check") opts.check = next();
    else if (arg === "--binary") opts.binary = path.resolve(process.cwd(), next());
    else if (arg === "--filter") opts.filter = next();
    else if (arg === "--help" || arg === "-h") {
      usage();
      process.exit(0);
    } else {
      usage();
      process.exit(2);
    }
  }
  if (!opts.record && !opts.check) {
    usage();
    process.exit(2);
  }
  return opts;
}

function serve(directory) {
  const server = createServer(async (req, res) => {
    const name = decodeURIComponent((req.url ?? "/").split("?")[0]).replace(/^\/+/, "");
    if (name.includes("..")) {
      res.writeHead(403).end("no");
      return;
    }
    try {
      const body = await readFile(path.join(directory, name));
      const type = name.endsWith(".html") ? "text/html; charset=utf-8" : "application/octet-stream";
      res.writeHead(200, { "content-type": type, "cache-control": "no-store" }).end(body);
    } catch {
      res.writeHead(404).end("not found");
    }
  });
  return new Promise((resolve) => {
    server.listen(0, "127.0.0.1", () => resolve({ server, port: server.address().port }));
  });
}

function duplicatesIn(text, names) {
  const counts = new Map();
  for (const name of names) {
    if (name.length < 4) continue;
    const first = text.indexOf(name);
    if (first === -1) continue;
    counts.set(name, text.split(name).length - 1);
  }
  return [...counts].filter(([, n]) => n > 1);
}

async function render(binary, port, name) {
  const { stdout } = await run(
    binary,
    ["dump", `http://127.0.0.1:${port}/${name}`, "--format", "fidelity"],
    { maxBuffer: 128 * 1024 * 1024, env: { ...process.env, FLASHBROWSE_NO_SANDBOX: "1" } },
  );
  return JSON.parse(stdout);
}

async function main() {
  const opts = parseArgs(process.argv.slice(2));
  const baseline = opts.check ? JSON.parse(await readFile(path.resolve(opts.check), "utf8")) : null;

  const names = (await readdir(fixtures))
    .filter((f) => f.endsWith(".html"))
    .filter((f) => f.includes(opts.filter))
    .sort();

  const { server, port } = await serve(fixtures);
  const report = { binary: opts.binary, fixtures: {}, totals: { cl100k: 0, o200k: 0, lines: 0 } };
  const failures = [];

  try {
    for (const name of names) {
      let payload;
      try {
        payload = await render(opts.binary, port, name);
      } catch (error) {
        failures.push(`${name}: render failed (${String(error).slice(0, 200)})`);
        continue;
      }
      const text = String(payload.tree ?? "");
      const texts = expectedTexts(payload.raw_nodes ?? []);
      const missing = [...new Set(texts)].filter((t) => !text.includes(t));
      const duplicates = duplicatesIn(text, [...new Set(texts)]);
      const entry = {
        lines: text.split("\n").filter(Boolean).length,
        chars: text.length,
        cl100k: encodeCl100k(text).length,
        o200k: encodeO200k(text).length,
        missing: missing.slice(0, 20),
        duplicateStrings: duplicates.length,
        duplicateSamples: duplicates.slice(0, 5).map(([s, n]) => `${n}x ${s.slice(0, 60)}`),
      };
      report.fixtures[name] = entry;
      report.totals.cl100k += entry.cl100k;
      report.totals.o200k += entry.o200k;
      report.totals.lines += entry.lines;

      if (missing.length) failures.push(`${name}: ${missing.length} visible string(s) missing, first: ${JSON.stringify(missing[0].slice(0, 80))}`);
      if (baseline) {
        const before = baseline.fixtures?.[name];
        if (!before) failures.push(`${name}: no baseline entry`);
        else {
          if (entry.cl100k > before.cl100k) failures.push(`${name}: cl100k ${entry.cl100k} > baseline ${before.cl100k}`);
          if (entry.o200k > before.o200k) failures.push(`${name}: o200k ${entry.o200k} > baseline ${before.o200k}`);
          if (entry.duplicateStrings > before.duplicateStrings) {
            failures.push(`${name}: duplicate strings ${entry.duplicateStrings} > baseline ${before.duplicateStrings}`);
          }
        }
      }
      console.log(
        `${name.padEnd(30)} ${String(entry.cl100k).padStart(6)} cl100k ${String(entry.o200k).padStart(6)} o200k ` +
          `${String(entry.duplicateStrings).padStart(3)} dup ${missing.length ? "MISSING" : "ok"}`,
      );
    }
  } finally {
    server.close();
  }

  if (baseline) {
    const delta = report.totals.cl100k - baseline.totals.cl100k;
    console.log(
      `\ntotal ${report.totals.cl100k} cl100k (${delta >= 0 ? "+" : ""}${delta} vs baseline ${baseline.totals.cl100k}), ` +
        `${report.totals.o200k} o200k (${report.totals.o200k - baseline.totals.o200k >= 0 ? "+" : ""}${report.totals.o200k - baseline.totals.o200k}), ` +
        `${report.totals.lines} lines`,
    );
  } else {
    console.log(`\ntotal ${report.totals.cl100k} cl100k, ${report.totals.o200k} o200k, ${report.totals.lines} lines`);
  }

  if (opts.record) {
    await writeFile(path.resolve(opts.record), `${JSON.stringify(report, null, 2)}\n`);
    console.log(`baseline written to ${opts.record}`);
  }

  if (failures.length) {
    console.error(`\n${failures.length} failure(s):`);
    for (const failure of failures) console.error(`  ${failure}`);
    process.exit(1);
  }
  console.log("token gate: pass");
}

await main();
