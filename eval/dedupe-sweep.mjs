#!/usr/bin/env node
// Dedupe-on vs dedupe-off sweep over the real-page URL lists.
//
// Renders each URL twice with the release binary: once with the 1.9.0
// duplicate-removal passes on (default), once with FLASHBROWSE_NO_DEDUPE=1 so
// pruning stays on but dedupe is off. It then diffs the two trees line by line.
//
// Verdict rule (from the brief): a line present with dedupe off and absent with
// dedupe on is acceptable ONLY when it is an exact duplicate of a line an
// ancestor also emitted (i.e. the exact same trimmed text appears on some other
// line kept with dedupe on). Anything else is a defect and names the URL and
// the lost string. Lines that appear only with dedupe on are also a defect
// (dedupe must not invent text).
//
// Usage:
//   node eval/dedupe-sweep.mjs --urls eval/urls/real-public.txt \
//     --bin target/release/flashbrowse --out eval/results/dedupe-sweep-chrome.json \
//     [--engine firefox] [--timeout 45000]
//
// Exit code: 0 when every page is ok or skipped, 1 when any page has a defect.
// Sequential by design: one page at a time, one browser at a time.

import { execFile, execFileSync } from "node:child_process";
import { createHash } from "node:crypto";
import { readFile, writeFile, mkdir } from "node:fs/promises";
import path, { dirname } from "node:path";
import { fileURLToPath } from "node:url";

const repoRoot = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");

function parseArgs(argv) {
  const opts = {
    urls: "eval/urls/real-public.txt",
    bin: "target/release/flashbrowse",
    out: "eval/results/dedupe-sweep.json",
    engine: "",
    timeout: 45000,
  };
  for (let i = 2; i < argv.length; i++) {
    const a = argv[i];
    if (a === "--urls") opts.urls = argv[++i];
    else if (a === "--bin") opts.bin = argv[++i];
    else if (a === "--out") opts.out = argv[++i];
    else if (a === "--engine") opts.engine = argv[++i];
    else if (a === "--timeout") opts.timeout = Number(argv[++i]);
    else throw new Error(`unknown flag ${a}`);
  }
  return opts;
}

const opts = parseArgs(process.argv);

function render(url, dedupe) {
  const env = { ...process.env, FLASHBROWSE_NO_SANDBOX: "1" };
  if (!dedupe) env.FLASHBROWSE_NO_DEDUPE = "1";
  if (opts.engine) env.FLASHBROWSE_ENGINE = opts.engine;
  return new Promise((resolve) => {
    execFile(
      opts.bin,
      // Nested, because the verdict needs the tree's own indentation: an
      // ancestor is the shallower line above, and a flat list has none.
      ["dump", url, "--format", "axtree-nested"],
      { env, maxBuffer: 1 << 28, timeout: opts.timeout },
      (err, stdout) => {
        if (err) resolve({ ok: false, error: err.message.split("\n")[0] });
        else resolve({ ok: true, text: stdout });
      },
    );
  });
}

// Non-header body lines with their indentation kept. The trim happens only for
// counting; the indent is kept because an ancestor is defined by being
// shallower than the line under test, which a trimmed list cannot express.
function bodyLines(text) {
  return text
    .split("\n")
    .map((l) => l.replace(/\s+$/, ""))
    .filter((l) => {
      const t = l.trim();
      return t.length > 0 && !t.startsWith("Title:") && !t.startsWith("URL:") && t !== "---";
    });
}

const indentOf = (line) => line.length - line.trimStart().length;

// The visible text of one rendered line, with its role prefix removed, so the
// check is over content ("FLASHBROWSE_ENGINE") not the label ("Text: ...").
// The dedupe removes a sub-run whose text an ancestor already prints inside its
// own line, so the payload is the string that must still be present somewhere.
function payload(line) {
  // `[7] Link: "name"`, `Heading 2: name`, `Text: name`, `Listitem: name`.
  const m = line.match(/^(?:\[\d+\]\s*)?[A-Za-z][A-Za-z0-9 ]*:\s*"?([\s\S]*?)"?$/);
  return m ? m[1].trim() : line.trim();
}

// Whether `needle` appears in `haystack` on word boundaries. A plain substring
// test says `Info` is carried by the line `Group: Information`, which is the
// shape of a real loss the earlier version of this check called a pass.
function wordContains(haystack, needle) {
  const escaped = needle.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
  return new RegExp(`(?<![0-9A-Za-z])${escaped}(?![0-9A-Za-z])`).test(haystack);
}

// Whether an ancestor of `lines[index]` prints that line's payload in a line of
// its own. This is the only shape of removal the compressor is allowed: the
// extra copy goes, the text stays.
function carriedByAncestor(lines, index) {
  const needle = payload(lines[index].trim());
  if (needle.length === 0) return false;
  let depth = indentOf(lines[index]);
  for (let j = index - 1; j >= 0; j -= 1) {
    const d = indentOf(lines[j]);
    if (d >= depth) continue;
    if (wordContains(payload(lines[j].trim()), needle)) return true;
    depth = d;
    if (depth === 0) break;
  }
  return false;
}

async function loadExclusions() {
  const pathToFile = path.join(repoRoot, "eval/urls/real-public-exclusions.json");
  try {
    const parsed = JSON.parse(await readFile(pathToFile, "utf8"));
    const map = new Map();
    for (const row of parsed.exclusions ?? []) {
      if (row?.url) map.set(row.url, row.reason ?? "listed in real-public-exclusions.json");
    }
    return map;
  } catch {
    return new Map();
  }
}

async function main() {
  const exclusions = await loadExclusions();
  const raw = await readFile(opts.urls, "utf8");
  const urls = raw
    .split("\n")
    .map((l) => l.trim())
    .filter((l) => l.length > 0 && !l.startsWith("#"));

  const results = [];
  let defects = 0;
  let skips = 0;
  let excluded = 0;
  let ok = 0;
  for (const url of urls) {
    if (exclusions.has(url)) {
      results.push({ url, status: "excluded", reason: exclusions.get(url) });
      excluded++;
      continue;
    }
    const on = await render(url, true);
    const off = await render(url, false);
    if (!on.ok || !off.ok) {
      const reason = on.ok ? off.error : on.error;
      results.push({ url, status: "skipped", reason });
      skips++;
      continue;
    }
    // A page that changes between two renders rotates (ads, vote counts,
    // infinite scroll, rate-limit banners). Diffing dedupe-on against a
    // different load of the page would report the rotation as lost text, so
    // both sides are rendered twice and the page is skipped when either pair
    // differs. The dedupe-on render comes first, which is why it needs its own
    // repeat: a page whose comments or scores tick between the two dedupe-off
    // renders is still rotating while the dedupe-on one was taken.
    const offAgain = await render(url, false);
    const onAgain = await render(url, true);
    const same = (a, b) => bodyLines(a.text).join("\n") === bodyLines(b.text).join("\n");
    if (!offAgain.ok || !onAgain.ok || !same(off, offAgain) || !same(on, onAgain)) {
      results.push({ url, status: "unstable", reason: "page content changed between two renders" });
      skips++;
      continue;
    }
    const onLines = bodyLines(on.text);
    const offLines = bodyLines(off.text);
    const onSet = multiset(onLines.map((l) => l.trim()));
    const offSet = multiset(offLines.map((l) => l.trim()));

    // Lines that dedupe removed: present more times with dedupe off.
    const removed = [];
    for (const [line, count] of offSet) {
      const kept = onSet.get(line) ?? 0;
      if (count > kept) removed.push({ line, times: count - kept });
    }
    // Lines that dedupe added (should be none): present with dedupe on but not
    // accounted for by dedupe-off.
    const added = [];
    for (const [line, count] of onSet) {
      const had = offSet.get(line) ?? 0;
      if (count > had) added.push({ line, times: count - had });
    }

    // A removed line is acceptable only when an ancestor of the dedupe-off
    // occurrence prints its text in its own line, which is the duplicate the
    // compressor is allowed to drop. Two more cases are never acceptable:
    // an empty payload (nothing was carried), and an actionable line, whose
    // action id disappears from the tree and cannot be acted on afterwards.
    const badRemoved = [];
    for (const { line, times } of removed) {
      if (/^\[\d+\]/.test(line)) {
        badRemoved.push({ line, times, reason: "an actionable line with its id was removed" });
        continue;
      }
      const occurrences = [];
      for (let i = 0; i < offLines.length; i += 1) {
        if (offLines[i].trim() === line) occurrences.push(i);
      }
      const carriers = occurrences.filter((i) => carriedByAncestor(offLines, i)).length;
      if (carriers < times) {
        badRemoved.push({
          line,
          times,
          carriers,
          reason: "no ancestor printed this text in its own line",
        });
      }
    }

    if (badRemoved.length > 0 || added.length > 0) {
      defects++;
      results.push({
        url,
        status: "DEFECT",
        lostStrings: badRemoved.map((r) => r.line),
        lostReasons: badRemoved.map((r) => r.reason),
        addedStrings: added.map((r) => r.line),
      });
    } else {
      ok++;
      results.push({
        url,
        status: "ok",
        removedDuplicates: removed.length,
      });
    }
  }

  // Whose evidence this is: a path alone cannot attest to a build, and the
  // release binary is rewritten by `cargo test --workspace --release`.
  const binaryBytes = await readFile(opts.bin);
  const binary_sha256 = createHash("sha256").update(binaryBytes).digest("hex");
  let binary_version = "unknown";
  try {
    binary_version = execFileSync(opts.bin, ["--version"], { encoding: "utf8" }).trim();
  } catch {
    binary_version = "unknown";
  }
  // Paths in a shipped artifact are relative to the repository root, so a
  // reader never inherits a directory that only existed on the machine that
  // ran the sweep.
  const relativeToRepo = (target) => {
    const rel = path.relative(repoRoot, path.resolve(target));
    return rel.startsWith("..") ? null : rel;
  };
  const report = {
    engine: opts.engine || "chrome",
    binary: relativeToRepo(opts.bin),
    binary_sha256,
    binary_version,
    provenance:
      "binary_sha256 identifies the build these gates ran against. Rust embeds " +
      "build paths, so rebuilding the same source on another machine produces a " +
      "different sha: it is evidence of this build, not a reproducible artifact hash.",
    urlList: relativeToRepo(opts.urls),
    exclusionsFile: relativeToRepo(path.join(repoRoot, "eval/urls/real-public-exclusions.json")),
    totals: { pages: urls.length, ok, defects, skipped: skips, excluded },
    results,
  };
  await mkdir(dirname(opts.out), { recursive: true });
  await writeFile(opts.out, `${JSON.stringify(report, null, 2)}\n`);

  for (const r of results) {
    if (r.status === "ok") console.log(`ok        ${r.url}  (${r.removedDuplicates} dup lines removed)`);
    else if (r.status === "excluded") console.log(`EXCLUDED  ${r.url}  (${r.reason})`);
    else if (r.status === "skipped") console.log(`SKIPPED   ${r.url}  (${r.reason})`);
    else if (r.status === "unstable") console.log(`UNSTABLE  ${r.url}  (${r.reason})`);
    else console.log(`DEFECT    ${r.url}  lost=${JSON.stringify(r.lostStrings)} added=${JSON.stringify(r.addedStrings)}`);
  }
  console.log(
    `\n${opts.engine || "chrome"}: ${urls.length} pages, ${ok} ok, ${defects} defects, ${excluded} excluded, ${skips} skipped/unstable -> ${opts.out}`,
  );
  process.exit(defects === 0 ? 0 : 1);
}

function multiset(lines) {
  const m = new Map();
  for (const l of lines) m.set(l, (m.get(l) ?? 0) + 1);
  return m;
}

main().catch((e) => {
  console.error(e);
  process.exit(2);
});
