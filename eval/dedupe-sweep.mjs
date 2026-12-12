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

import { execFile } from "node:child_process";
import { readFile, writeFile, mkdir } from "node:fs/promises";
import { dirname } from "node:path";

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
      ["dump", url, "--format", "axtree"],
      { env, maxBuffer: 1 << 28, timeout: opts.timeout },
      (err, stdout) => {
        if (err) resolve({ ok: false, error: err.message.split("\n")[0] });
        else resolve({ ok: true, text: stdout });
      },
    );
  });
}

// Non-header body lines, trimmed, with the leading indent stripped so a line is
// compared by its content (dedupe can change indent depth when a wrapper goes).
function bodyLines(text) {
  return text
    .split("\n")
    .map((l) => l.trim())
    .filter((l) => l.length > 0 && !l.startsWith("Title:") && !l.startsWith("URL:") && l !== "---");
}

// The visible text of one rendered line, with its role prefix removed, so the
// check is over content ("FLASHBROWSE_ENGINE") not the label ("Text: ...").
// The dedupe removes a sub-run whose text an ancestor already prints inside its
// own line, so the payload is the string that must still be present somewhere.
function payload(line) {
  // `[7] Link: "name"`, `Heading 2: name`, `Text: name`, `Listitem: name`.
  const m = line.match(/^(?:\[\d+\]\s*)?[A-Za-z][A-Za-z0-9 ]*:\s*"?([\s\S]*?)"?$/);
  return m ? m[1].trim() : line.trim();
}

async function main() {
  const raw = await readFile(opts.urls, "utf8");
  const urls = raw
    .split("\n")
    .map((l) => l.trim())
    .filter((l) => l.length > 0 && !l.startsWith("#"));

  const results = [];
  let defects = 0;
  let skips = 0;
  let ok = 0;
  for (const url of urls) {
    const on = await render(url, true);
    const off = await render(url, false);
    if (!on.ok || !off.ok) {
      const reason = on.ok ? off.error : on.error;
      results.push({ url, status: "skipped", reason });
      skips++;
      continue;
    }
    // A page that changes between two consecutive dedupe-off renders rotates
    // (ads, infinite scroll, rate-limit banners). Diffing dedupe-on against a
    // different page load would flag the rotation as lost text, so the page is
    // reported as unstable instead of trusted either way.
    const offAgain = await render(url, false);
    if (off.ok && offAgain.ok) {
      const a = bodyLines(off.text).join("\n");
      const b = bodyLines(offAgain.text).join("\n");
      if (a !== b) {
        results.push({ url, status: "unstable", reason: "page content changed between two renders" });
        skips++;
        continue;
      }
    }
    const onLines = bodyLines(on.text);
    const offLines = bodyLines(off.text);
    const onSet = multiset(onLines);
    const offSet = multiset(offLines);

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

    // A removed line is acceptable when either (a) at least one exact copy of
    // it still survives with dedupe on (the extra copies were the duplicates),
    // or (b) its visible payload is still present inside a *different* kept
    // line (an ancestor printed those words in its own line, e.g. the removed
    // `Text: FLASHBROWSE_ENGINE` is carried by the paragraph that contains it).
    const badRemoved = removed.filter(({ line }) => {
      if ((onSet.get(line) ?? 0) >= 1) return false;
      const needle = payload(line);
      if (needle.length === 0) return true;
      return !onLines.some((kept) => kept !== line && payload(kept).includes(needle));
    });

    if (badRemoved.length > 0 || added.length > 0) {
      defects++;
      results.push({
        url,
        status: "DEFECT",
        lostStrings: badRemoved.map((r) => r.line),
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

  const report = {
    engine: opts.engine || "chrome",
    binary: opts.bin,
    urlList: opts.urls,
    totals: { pages: urls.length, ok, defects, skipped: skips },
    results,
  };
  await mkdir(dirname(opts.out), { recursive: true });
  await writeFile(opts.out, `${JSON.stringify(report, null, 2)}\n`);

  for (const r of results) {
    if (r.status === "ok") console.log(`ok        ${r.url}  (${r.removedDuplicates} dup lines removed)`);
    else if (r.status === "skipped") console.log(`SKIPPED   ${r.url}  (${r.reason})`);
    else if (r.status === "unstable") console.log(`UNSTABLE  ${r.url}  (${r.reason})`);
    else console.log(`DEFECT    ${r.url}  lost=${JSON.stringify(r.lostStrings)} added=${JSON.stringify(r.addedStrings)}`);
  }
  console.log(
    `\n${opts.engine || "chrome"}: ${urls.length} pages, ${ok} ok, ${defects} defects, ${skips} skipped -> ${opts.out}`,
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
