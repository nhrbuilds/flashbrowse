#!/usr/bin/env node
// Record the accessibility tree of a page as a gate fixture.
//
// The gate (`crates/flashbrowse-core/tests/text_recall.rs`) must be able to
// run a compressor change against the tree of a real page without a browser
// and without the page still being online. This script records that tree.
//
// It stores the tree the way the compressor sees it: every field the
// compressor reads, verbatim, and nothing else. `ignoredReasons` and the
// `type` tag of an `AXValue` are dropped because no rule reads them; every
// other field, including the properties the rules ask for, is kept as the
// browser sent it.
//
//   node scripts/record-ax-fixtures.mjs --url https://example.com --name example
//   node scripts/record-ax-fixtures.mjs --url https://a.example --name a \
//        --url https://b.example --name b
//
// The recorded file lands in
// `crates/flashbrowse-core/tests/fixtures/ax/<name>.json`.

import { execFile } from "node:child_process";
import { writeFile, mkdir } from "node:fs/promises";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { promisify } from "node:util";

const run = promisify(execFile);
const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const outDir = path.join(root, "crates/flashbrowse-core/tests/fixtures/ax");
const binary = process.env.FB_BIN || path.join(root, "target/release/flashbrowse");

function usage() {
  console.error(
    "usage: node scripts/record-ax-fixtures.mjs --url <url> --name <name> " +
      "[--url <url> --name <name>] [--out <dir>] [--binary <path>] " +
      "[--engine chrome|firefox]",
  );
}

function parseArgs(argv) {
  const opts = { pages: [], out: outDir, binary, engine: "chrome" };
  for (let i = 0; i < argv.length; i += 1) {
    const arg = argv[i];
    if (arg === "--url") {
      const url = argv[++i];
      if (!url || url.startsWith("--")) {
        usage();
        process.exit(2);
      }
      let name = null;
      if (argv[i + 1] === "--name") {
        name = argv[i + 2];
        i += 2;
      }
      if (!name) {
        usage();
        process.exit(2);
      }
      opts.pages.push({ url, name });
    } else if (arg === "--out") {
      opts.out = path.resolve(argv[++i]);
    } else if (arg === "--binary") {
      opts.binary = path.resolve(argv[++i]);
    } else if (arg === "--engine") {
      opts.engine = argv[++i];
    } else {
      usage();
      process.exit(2);
    }
  }
  if (opts.pages.length === 0) {
    usage();
    process.exit(2);
  }
  return opts;
}

/// The tree as the compressor sees it: the fields the rules read, unchanged.
function project(nodes) {
  return nodes.map((node) => {
    const out = { nodeId: node.nodeId };
    if (node.ignored) out.ignored = true;
    if (node.role && node.role.value != null) out.role = { value: node.role.value };
    if (node.name && node.name.value != null) out.name = { value: node.name.value };
    if (node.value && node.value.value != null) out.value = { value: node.value.value };
    if (node.backendDOMNodeId != null) out.backendDOMNodeId = node.backendDOMNodeId;
    if (node.childIds && node.childIds.length) out.childIds = node.childIds;
    const properties = (node.properties ?? []).filter(
      (property) => property.value && property.value.value != null,
    );
    if (properties.length) out.properties = properties;
    return out;
  });
}

async function main() {
  const opts = parseArgs(process.argv.slice(2));
  await mkdir(opts.out, { recursive: true });
  for (const page of opts.pages) {
    const { stdout } = await run(
      opts.binary,
      ["dump", page.url, "--format", "fidelity", "--engine", opts.engine],
      {
        timeout: 120_000,
        maxBuffer: 256 * 1024 * 1024,
        env: { ...process.env, FLASHBROWSE_NO_SANDBOX: "1" },
      },
    );
    const payload = JSON.parse(stdout);
    const nodes = payload.raw_nodes ?? [];
    if (nodes.length === 0) {
      throw new Error(`${page.url}: the page produced no accessibility tree`);
    }
    const file = path.join(opts.out, `${page.name}.json`);
    const record = {
      source: page.url,
      engine: opts.engine,
      captured: new Date().toISOString().slice(0, 10),
      raw_nodes: project(nodes),
    };
    await writeFile(file, JSON.stringify(record) + "\n");
    const bytes = (await import("node:fs")).statSync(file).size;
    console.log(
      `${page.name}\t${nodes.length} nodes\t${Math.round(bytes / 1024)} KB\t${file}`,
    );
  }
}

main().catch((error) => {
  console.error(error.message ?? error);
  process.exit(1);
});
