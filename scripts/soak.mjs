#!/usr/bin/env node
/**
 * flashbrowse soak test.
 *
 * Drives a long-running MCP stdio session against a mix of local and real
 * pages, then reports:
 *   - throughput (tools/second) over time
 *   - latency drift (p50 of the first tenth vs the last tenth)
 *   - error rate per tool
 *   - process health: RSS growth of the browser and the flashbrowse process,
 *     plus a count of orphaned Chrome processes
 *
 * Usage:
 *   node scripts/soak.mjs --minutes 90 --url http://localhost:8099/ --url https://example.com
 *
 * Flags:
 *   --minutes <n>     how long to soak (default 60)
 *   --url <u>         a URL to include; repeatable
 *   --interval <ms>   pause between iterations (default 250)
 *   --screenshot      include a screenshot tool call every N iterations
 *   --suite <mode>    default | v15 | v18 (v15 and v18 spin up a local HTTP page;
 *                     v15 exercises the v1.5 tool set, v18 exercises the tools
 *                     added in v1.8.0: mouse, targeting, verification, cookies,
 *                     web storage, emulation, geometry and depth)
 *   --out <file>      write the JSON report here (default: soak-report.json)
 *   --bin <path>      flashbrowse binary (default: target/release/flashbrowse)
 *   --check-report <file>
 *                     re-run the exit gates on a saved report, no browser
 *   --drift-gate <on|off>
 *                     whether the per tool latency drift ratio is evaluated
 *                     (default on). With off the ratios, the excluded list and
 *                     the median are still recorded, but the gate does not
 *                     fail the run and the report names latency_drift as not
 *                     evaluated with the reason. For a suite whose rotation
 *                     mixes two populations in one tool's samples.
 *   --trend-gate <on|off>
 *                     whether the memory trend projection is evaluated
 *                     (default on). With off the slope, r2 and projection are
 *                     still recorded and `trend_would_fail` says what the gate
 *                     would have done, but it does not fail the run; the report
 *                     names the gate as not evaluated. For a window too short
 *                     to separate a start-up climb from a leak.
 *
 * The soak is intentionally SEQUENTIAL: one tool call at a time, one page at
 * a time. Running tools in parallel would measure the machine, not the tool.
 *
 * Exit codes:
 *   - non-zero if error rate > 5%
 *   - non-zero if the latency drift (the median of the per-tool drift
 *     ratios) > 1.2x, unless --drift-gate off. The global last-tenth p50 / first-tenth p50 ratio is
 *     still reported, but it measures the mix of tools rather than the
 *     health of the browser over a suite that mixes slow and fast calls.
 *   - non-zero if flashbrowse steady-state RSS grew > 50% AND > 8 MiB after
 *     the warm-up window (see memoryGate; a cold process is not a leak)
 *   - non-zero if the memory trend projection fires, unless --trend-gate off
 */

import { spawn } from "node:child_process";
import { execFileSync, spawnSync } from "node:child_process";
import { createHash } from "node:crypto";
import { existsSync, writeFileSync, readFileSync, mkdtempSync, rmSync } from "node:fs";
import { createServer } from "node:http";
import os, { tmpdir } from "node:os";
import path, { join, resolve } from "node:path";
import { execSync } from "node:child_process";

// ---------------------------------------------------------------- arguments

function parseArgs(argv) {
  const args = {
    minutes: 60,
    urls: [],
    interval: 250,
    screenshotEvery: 20,
    suite: "default",
    out: "soak-report.json",
    bin: "target/release/flashbrowse",
    checkReport: null,
    trendGate: "on",
    driftGate: "on",
  };
  for (let i = 2; i < argv.length; i++) {
    const a = argv[i];
    switch (a) {
      case "--minutes":
        args.minutes = Number(argv[++i]);
        break;
      case "--url":
        args.urls.push(argv[++i]);
        break;
      case "--interval":
        args.interval = Number(argv[++i]);
        break;
      case "--screenshot":
        args.screenshotEvery = Number(argv[++i]);
        break;
      case "--suite":
        args.suite = argv[++i];
        break;
      case "--out":
        args.out = argv[++i];
        break;
      case "--bin":
        args.bin = argv[++i];
        break;
      case "--check-report":
        args.checkReport = argv[++i];
        break;
      case "--trend-gate":
        args.trendGate = argv[++i];
        break;
      case "--drift-gate":
        args.driftGate = argv[++i];
        break;
      case "--help":
        console.log(readFileSync(new URL(import.meta.url)).toString().split("*/")[0]);
        process.exit(0);
        break;
      default:
        console.error(`unknown flag: ${a}`);
        process.exit(2);
    }
  }
  if (args.urls.length === 0) args.urls.push("https://example.com");
  return args;
}

const args = parseArgs(process.argv);

// See perToolDrift: tools under this baseline p50 are left out of the drift ratio.
const DRIFT_FLOOR_MS = 20;

if (args.trendGate !== "on" && args.trendGate !== "off") {
  console.error(`unsupported --trend-gate: ${args.trendGate} (expected on or off)`);
  process.exit(2);
}
if (args.driftGate !== "on" && args.driftGate !== "off") {
  console.error(`unsupported --drift-gate: ${args.driftGate} (expected on or off)`);
  process.exit(2);
}

// Why a run may turn the trend projection off, recorded in the report so the
// artifact says it in as many words rather than leaving a reader to infer it
// from a missing failure.
const DRIFT_OFF_REASON =
  "the default suite rotates its URL between a 511 ms and a 1386 ms page, so its " +
  "per-tool median measures the rotation, not the browser; the drift gate is " +
  "evaluated on the v18 suite. The per-tool ratios, the excluded list and the " +
  "median are still recorded here as data.";

const TREND_OFF_REASON =
  "not evaluated for this run: --trend-gate off was passed. The slope and r2 are " +
  "still recorded for a human, and the 1.5x ratio gate still applies. A short " +
  "window fits a start-up climb, so the projection's verdict would turn on the r2 " +
  "of that fit rather than on behaviour.";

// Re-gate a saved report without spawning anything. Useful when the gate
// logic changes and old runs have to be re-judged from the same evidence.
if (args.checkReport) {
  const path = resolve(args.checkReport);
  const saved = JSON.parse(readFileSync(path, "utf8"));
  // A saved report carries whether its trend projection was evaluated, so a
  // re-check judges it by the same rules it was written under unless the
  // caller says otherwise.
  const savedTrend = saved.memory?.leak_gate?.trend_evaluated;
  const trendGate =
    args.trendGate !== "on" ? args.trendGate : savedTrend === false ? "off" : "on";
  const savedDrift = saved.drift?.drift_evaluated ?? saved.gates?.latency_drift_evaluated;
  const driftGate =
    args.driftGate !== "on" ? args.driftGate : savedDrift === false ? "off" : "on";
  // Judge the drift by the same rule the run was written under: from the saved
  // per tool detail when it is there, so the resolution floor applies, and
  // from the stored ratio only for reports old enough to lack the detail.
  const savedDetail = saved.drift?.per_tool;
  const drift =
    savedDetail && Object.keys(savedDetail).length > 0
      ? driftSummary(savedDetail)
      : { ratio: saved.drift?.per_tool_ratio ?? saved.drift?.drift_ratio, worst: saved.drift?.per_tool_worst ?? null, tools: {}, excluded: {}, floor_ms: DRIFT_FLOOR_MS, included_count: null, excluded_count: null };
  const gate = evaluateGates({
    timeline: saved.timeline,
    durationSec: saved.durationSec,
    errorCount: saved.errorCount,
    toolCalls: saved.toolCalls,
    driftRatio: drift.ratio,
    trendGate,
    driftGate,
  });
  const m = gate.memory;
  const signed = `${m.growth_kb >= 0 ? "+" : ""}${m.growth_kb}kB`;
  const slope = `${m.slope_kb_per_hour >= 0 ? "+" : ""}${m.slope_kb_per_hour}kB/h`;
  console.log(`re-checking ${path}`);
  console.log(
    `error rate    ${saved.errorCount ?? 0}/${saved.toolCalls ?? 0}${gate.errorFail ? " FAIL" : " ok"}`
  );
  console.log(
    driftGate === "off"
      ? `latency drift NOT EVALUATED: ${DRIFT_OFF_REASON} Recorded: ${drift.ratio ?? "n/a"}x over ` +
          `${drift.included_count ?? "?"} tool(s), ${drift.excluded_count ?? "?"} excluded (data, not a verdict)`
      : drift.ratio == null
        ? `latency drift NOT EVALUATED: no tool reached the ${drift.floor_ms}ms floor ` +
            `(${drift.excluded_count ?? "?"} excluded), so there was no median to take`
        : `latency drift ${drift.ratio}x (per tool median over ${drift.included_count ?? "?"} tool(s), ` +
            `${drift.excluded_count ?? "?"} excluded under ${drift.floor_ms}ms)` +
            (gate.driftFail ? " FAIL" : " ok")
  );
  for (const [tool, entry] of Object.entries(drift.excluded ?? {})) {
    console.log(
      `  excluded from drift: ${tool} ratio ${entry.ratio} (baseline p50 ${entry.baseline_p50_ms}ms, ${entry.samples} samples)`
    );
  }
  console.log(
    `memory steady ${m.baseline_kb}kB -> ${m.end_kb}kB (${m.ratio}x, ${signed}; trend ${slope} ` +
      `r2 ${m.trend_r2}, cold ${m.cold_start_kb}kB, ${m.warmup_sec}s warm-up)${gate.memoryFail ? " FAIL" : " ok"}`
  );
  if (!m.trend_evaluated) {
    console.log(`memory trend   ${m.trend_skipped_reason}`);
    console.log(
      `memory trend   would have failed: ${m.trend_would_fail} (recorded, not gated)`
    );
  }
  process.exit(gate.errorFail || gate.driftFail || gate.memoryFail ? 1 : 0);
}

const BIN = resolve(args.bin);
if (!existsSync(BIN)) {
  console.error(`flashbrowse binary not found: ${BIN}`);
  console.error("build it first: cargo build --release");
  process.exit(2);
}
const engine = process.env.FLASHBROWSE_ENGINE ?? "chrome";
if (engine !== "chrome" && engine !== "firefox") {
  console.error(`unsupported FLASHBROWSE_ENGINE: ${engine}`);
  process.exit(2);
}
const binarySha256 = createHash("sha256").update(readFileSync(BIN)).digest("hex");
let binaryVersion = "unknown";
try {
  binaryVersion = execFileSync(BIN, ["--version"], { encoding: "utf8" }).trim();
} catch {
  console.error(`failed to read version from ${BIN}`);
  process.exit(2);
}

// Browser version, so a report says which browser actually served the calls.
// `spawnSync` rather than `execFileSync`: `doctor` exits non-zero when any check
// fails, and that is exactly when the browser detail still matters, so the JSON
// on stdout has to be read even then.
let browserVersion = "unknown";
let browserDetail = null;
{
  const result = spawnSync(BIN, ["--engine", engine, "doctor", "--json"], {
    encoding: "utf8",
    maxBuffer: 16 * 1024 * 1024,
  });
  try {
    const doctor = JSON.parse(result.stdout ?? "");
    // `doctor` names the Chrome check "chromium".
    const checkName = engine === "chrome" ? "chromium" : engine;
    const check = (doctor?.checks ?? []).find((c) => c.check === checkName);
    if (check?.detail) {
      browserDetail = String(check.detail);
      // `detail` reads "<path> (<version>; session launch passed)".
      const match = browserDetail.match(/\(([^;)]+)/);
      browserVersion = match ? match[1].trim() : browserDetail;
    }
  } catch {
    // A report without a browser version is still usable; it just says less.
  }
}

// ---------------------------------------------------------------- MCP client

class McpClient {
  constructor(child) {
    this.child = child;
    this.nextId = 1;
    this.pending = new Map();
    this.buffer = "";
    child.stdout.setEncoding("utf8");
    child.stdout.on("data", (chunk) => this.#onData(chunk));
    child.stderr.on("data", (d) => {
      if (process.env.SOAK_VERBOSE) process.stderr.write(`[fb] ${d}`);
    });
  }

  #onData(chunk) {
    this.buffer += chunk;
    let idx;
    while ((idx = this.buffer.indexOf("\n")) >= 0) {
      const line = this.buffer.slice(0, idx).trim();
      this.buffer = this.buffer.slice(idx + 1);
      if (!line) continue;
      let msg;
      try {
        msg = JSON.parse(line);
      } catch {
        continue;
      }
      if (msg.id !== undefined && this.pending.has(msg.id)) {
        const { resolve: res, reject } = this.pending.get(msg.id);
        this.pending.delete(msg.id);
        if (msg.error) reject(new Error(msg.error.message || "mcp error"));
        else res(msg.result);
      }
    }
  }

  request(method, params) {
    const id = this.nextId++;
    const payload = { jsonrpc: "2.0", id, method, params };
    return new Promise((res, rej) => {
      const timer = setTimeout(() => {
        this.pending.delete(id);
        rej(new Error(`timeout after 180s: ${method}`));
      }, 180_000);
      this.pending.set(id, {
        resolve: (v) => {
          clearTimeout(timer);
          res(v);
        },
        reject: (e) => {
          clearTimeout(timer);
          rej(e);
        },
      });
      this.child.stdin.write(JSON.stringify(payload) + "\n");
    });
  }

  notify(method, params) {
    this.child.stdin.write(JSON.stringify({ jsonrpc: "2.0", method, params }) + "\n");
  }
}

function textOf(result) {
  if (!result || !Array.isArray(result.content)) return "";
  return result.content
    .filter((c) => c.type === "text")
    .map((c) => c.text)
    .join("\n");
}

// ---------------------------------------------------------------- monitoring

function rssKb(pid) {
  try {
    const status = readFileSync(`/proc/${pid}/status`, "utf8");
    const m = status.match(/VmRSS:\s+(\d+)\s+kB/);
    return m ? Number(m[1]) : 0;
  } catch {
    return 0;
  }
}

function isManagedBrowserLine(line) {
  return (
    (line.includes("chrome") && line.includes("flashbrowse-")) ||
    (line.includes("firefox") && line.includes("flashbrowse-ff-"))
  );
}

function chromeCount() {
  try {
    const out = execSync("ps -eo args 2>/dev/null || true", { encoding: "utf8" });
    return out.split("\n").filter((l) => isManagedBrowserLine(l)).length;
  } catch {
    return 0;
  }
}

function chromeRssKb() {
  try {
    const out = execSync(
      "ps -eo pid,rss,args 2>/dev/null || true",
      { encoding: "utf8" }
    );
    let total = 0;
    for (const line of out.split("\n")) {
      if (isManagedBrowserLine(line)) {
        const parts = line.trim().split(/\s+/);
        total += Number(parts[1]) || 0;
      }
    }
    return total;
  } catch {
    return 0;
  }
}

// ---------------------------------------------------------------- helpers

function percentile(sorted, p) {
  if (!sorted.length) return 0;
  const i = Math.min(sorted.length - 1, Math.floor(sorted.length * p));
  return sorted[i];
}

function summarize(samples) {
  if (!samples.length) return { n: 0 };
  const ms = samples.map((s) => s.ms).sort((a, b) => a - b);
  const tokens = samples.map((s) => s.tokens).sort((a, b) => a - b);
  return {
    n: samples.length,
    errors: samples.filter((s) => !s.ok).length,
    p50_ms: percentile(ms, 0.5),
    p95_ms: percentile(ms, 0.95),
    max_ms: ms[ms.length - 1] ?? 0,
    p50_tokens: percentile(tokens, 0.5),
    total_tokens: tokens.reduce((a, b) => a + b, 0),
  };
}

// ---------------------------------------------------------------- leak gate

function median(values) {
  if (!values.length) return 0;
  const s = [...values].sort((a, b) => a - b);
  const mid = Math.floor(s.length / 2);
  return s.length % 2 === 1 ? s[mid] : Math.round((s[mid - 1] + s[mid]) / 2);
}

function linearFit(points) {
  const n = points.length;
  if (n < 3) return { slope_kb_per_sec: 0, r2: 0 };
  const meanT = points.reduce((a, p) => a + p.t, 0) / n;
  const meanRss = points.reduce((a, p) => a + p.rssFb, 0) / n;
  let sxy = 0;
  let sxx = 0;
  let syy = 0;
  for (const p of points) {
    const dt = p.t - meanT;
    const dr = p.rssFb - meanRss;
    sxy += dt * dr;
    sxx += dt * dt;
    syy += dr * dr;
  }
  if (sxx === 0 || syy === 0) return { slope_kb_per_sec: 0, r2: 0 };
  return {
    slope_kb_per_sec: sxy / sxx,
    r2: (sxy * sxy) / (sxx * syy),
  };
}

/**
 * Leak gate.
 *
 * RSS is not flat from iteration one. The first CDP frames, the action map and
 * the JSON buffers fault in heap pages, so a cold process climbs for the first
 * ~30 s and then plateaus. Comparing timeline[0] against the last sample
 * therefore measures that warm-up, and a short run looks like a leak while a
 * long run amortizes it away. That is exactly what happened to the 5 minute CI
 * soak: RSS went 11.3 MB -> 18.3 MB in the first 30 s, then held ~17.9 MB for
 * the remaining 4.5 minutes, and the gate failed on the warm-up.
 *
 * Everything below is measured after the warm-up window, so the baseline is a
 * steady-state process, not a cold one. Two independent signals fail the gate:
 *
 *   ratio:  end median > 1.5x baseline median AND growth > 8 MiB. Catches a
 *           process that doubles. The absolute floor keeps 1.5x of a ~11 MB
 *           baseline (which is allocator noise between windows) from tripping.
 *
 *   trend:  a least-squares line through the steady-state samples with R2 >=
 *           0.8 whose slope, projected one more hour, would push RSS past
 *           1.5x of the baseline. A 5 minute run cannot see a slow leak as a
 *           ratio: a leak adding 5.4 MB in 4 minutes is only 1.35x by the end,
 *           yet it is ~500 MB/h and must fail. R2 guards against a one-time
 *           step (a cache filling, then holding) being read as a leak, and
 *           0.8 is safe by construction: the R2 of a pure two-level step is
 *           3p(1-p), which peaks at 0.75 when the step sits at the midpoint.
 *           Do not lower it below 0.75.
 *
 * `cold_start_kb` is reported for context. It is not a gate.
 *
 * `trendGate` is "on" or "off". With "off" the trend projection is still
 * computed and recorded, and `trend_would_fail` says what it would have done,
 * but it does not fail the run: `trend_fail` stays false and `trend_evaluated`
 * says the gate was not applied. The ratio gate is unaffected. This exists for
 * a window too short to separate a start-up climb from a leak.
 */
function memoryGate(timeline, durationSec, trendGate = "on") {
  const points = (timeline ?? []).filter((p) => p && p.rssFb > 0);
  if (points.length === 0) {
    return {
      ok: true,
      evaluated: false,
      warmup_sec: 0,
      window_sec: 0,
      cold_start_kb: 0,
      baseline_kb: 0,
      end_kb: 0,
      growth_kb: 0,
      ratio: null,
      slope_kb_per_hour: 0,
      trend_r2: 0,
      projected_kb_1h: 0,
      ratio_fail: false,
      trend_fail: false,
      trend_evaluated: false,
      trend_would_fail: false,
      trend_skipped_reason: null,
    };
  }
  const warmupSec = Math.min(60, Math.max(5, Math.round(durationSec * 0.2)));
  const windowSec = Math.max(10, Math.round((durationSec - warmupSec) / 4));
  const steady = points.filter((p) => p.t >= warmupSec);
  const baselinePoints = steady.filter((p) => p.t < warmupSec + windowSec);
  const endPoints = points.filter((p) => p.t >= durationSec - windowSec);
  const baselineKb = median(
    (baselinePoints.length ? baselinePoints : steady.length ? steady : points).map(
      (p) => p.rssFb
    )
  );
  const endKb = median((endPoints.length ? endPoints : points).map((p) => p.rssFb));
  const growthKb = endKb - baselineKb;
  const ratio = baselineKb > 0 ? Number((endKb / baselineKb).toFixed(3)) : null;

  const fit = linearFit(steady.length ? steady : points);
  const slopePerHour = Math.round(fit.slope_kb_per_sec * 3600);
  const projectedKb = Math.round(endKb + fit.slope_kb_per_sec * 3600);

  const ratioFail = ratio != null && ratio > 1.5 && growthKb > 8192;
  const trendWouldFail =
    fit.r2 >= 0.8 &&
    fit.slope_kb_per_sec > 0 &&
    baselineKb > 0 &&
    projectedKb > baselineKb * 1.5;
  const trendEvaluated = trendGate !== "off";
  const trendFail = trendEvaluated && trendWouldFail;

  return {
    ok: !(ratioFail || trendFail),
    evaluated: true,
    warmup_sec: warmupSec,
    window_sec: windowSec,
    cold_start_kb: points[0].rssFb,
    baseline_kb: baselineKb,
    end_kb: endKb,
    growth_kb: growthKb,
    ratio,
    slope_kb_per_hour: slopePerHour,
    trend_r2: Number(fit.r2.toFixed(3)),
    projected_kb_1h: projectedKb,
    ratio_fail: ratioFail,
    trend_fail: trendFail,
    trend_evaluated: trendEvaluated,
    trend_would_fail: trendWouldFail,
    trend_skipped_reason: trendEvaluated ? null : TREND_OFF_REASON,
  };
}

// The gate.
//
// The drift metric is the median of the per tool drift ratios. The global
// p50 ratio is still reported, but it is not the gate: over a suite that
// mixes a few slow tools with many fast ones it measures the mix of tools
// rather than the health of the browser, and it fires on a change of mix.
function evaluateGates({
  timeline,
  durationSec,
  errorCount,
  toolCalls,
  driftRatio,
  trendGate = "on",
  driftGate = "on",
}) {
  const memory = memoryGate(timeline, durationSec, trendGate);
  return {
    errorFail: (errorCount ?? 0) > (toolCalls ?? 0) * 0.05,
    driftFail: driftGate !== "off" && driftRatio != null && driftRatio > 1.2,
    memoryFail: !memory.ok,
    memory,
  };
}

// ---------------------------------------------------------------- local v1.5 test fixture

async function startV15FixtureServer() {
  const pageHtml = `<!doctype html><html><head><meta name="viewport" content="width=device-width,initial-scale=1"><title>Soak15</title></head><body>
<h1>Soak V15</h1>
<input id="f1" aria-label="FullName" />
<input id="up" type="file" aria-label="UploadInput" />
<button id="dbl" ondblclick="this.textContent='DblDone'">DblBtn</button>
<button id="ctx" oncontextmenu="event.preventDefault();this.textContent='CtxDone'">CtxBtn</button>
<button id="drag">DragSrc</button>
<button id="drop" onmouseup="this.textContent='DropDone'">DropDst</button>
<div id="ael" style="cursor:pointer">AelItem</div>
<div id="scroller" tabindex="0" style="width:160px;height:50px;overflow:auto"><div style="height:300px">Inner</div></div>
<div id="shadow-host"></div>
<script>
console.log('soak-tick');
document.getElementById('ael').addEventListener('click', () => { document.title = 'AelClicked'; });
setTimeout(() => {
  const r = document.getElementById('shadow-host').attachShadow({mode: 'open'});
  r.innerHTML = '<p class="ready-shadow">ShadowUp</p>';
}, 50);
</script></body></html>`;
  const twoHtml = `<!doctype html><html><head><title>SoakTwo</title></head><body><h1>Page Two</h1></body></html>`;
  const server = createServer((req, res) => {
    if (req.url === "/two") {
      res.writeHead(200, { "Content-Type": "text/html; charset=utf-8" });
      res.end(twoHtml);
    } else if (req.url === "/api/echo") {
      res.writeHead(200, { "Content-Type": "application/json" });
      res.end(JSON.stringify({ live: true }));
    } else {
      res.writeHead(200, { "Content-Type": "text/html; charset=utf-8" });
      res.end(pageHtml);
    }
  });
  await new Promise((res) => server.listen(0, "127.0.0.1", res));
  const { port } = server.address();
  return { server, baseUrl: `http://127.0.0.1:${port}` };
}

// ---------------------------------------------------------------- local v1.8 test fixture

async function startV18FixtureServer() {
  const pageHtml = `<!doctype html><html><head><meta name="viewport" content="width=device-width,initial-scale=1"><title>Soak18</title></head><body style="margin:0">
<h1>Soak V18</h1>
<input id="f1" aria-label="FullName" />
<button id="btn">SaveBtn</button>
<a id="lnk" href="/two">Read more</a>
<button id="tgt" style="position:absolute;left:600px;top:400px;width:200px;height:100px">TapTarget</button>
<button id="mgt" style="position:absolute;left:600px;top:200px;width:200px;height:100px">MouseTarget</button>
<div id="btnclicks">btn: 0</div>
<div id="mouseclicks">mouse: 0</div>
<div id="touchclicks">touch: 0</div>
<script>
function bump(id) {
  const el = document.getElementById(id);
  const key = id === "btnclicks" ? "btn" : (id === "mouseclicks" ? "mouse" : "touch");
  const base = el.textContent.split(":")[1];
  el.textContent = key + ": " + (parseInt(base, 10) + 1);
}
document.getElementById("btn").addEventListener("click", function () { bump("btnclicks"); });
document.getElementById("mgt").addEventListener("click", function () { bump("mouseclicks"); });
document.getElementById("tgt").addEventListener("touchstart", function () { bump("touchclicks"); });
</script></body></html>`;
  const twoHtml = `<!doctype html><html><head><title>Soak18Two</title></head><body><h1>Page Two</h1></body></html>`;
  const server = createServer((req, res) => {
    if (req.url === "/two") {
      res.writeHead(200, { "Content-Type": "text/html; charset=utf-8" });
      res.end(twoHtml);
    } else {
      res.writeHead(200, { "Content-Type": "text/html; charset=utf-8" });
      res.end(pageHtml);
    }
  });
  await new Promise((res) => server.listen(0, "127.0.0.1", res));
  const { port } = server.address();
  return { server, baseUrl: `http://127.0.0.1:${port}` };
}


// ---------------------------------------------------------------- soak run

const fileRoot = args.suite === "v15" ? mkdtempSync(join(tmpdir(), "flashbrowse-soak-")) : null;
const storageRoot =
  args.suite === "v15" ? mkdtempSync(join(tmpdir(), "flashbrowse-soak-state-")) : null;
if (fileRoot) {
  writeFileSync(join(fileRoot, "upload.txt"), "soak-upload-payload\n");
}
const v15Server = args.suite === "v15" ? await startV15FixtureServer() : null;
const v18Server = args.suite === "v18" ? await startV18FixtureServer() : null;
const mcpArgs = ["mcp", "--log-format", "json"];
if (fileRoot) mcpArgs.push("--file-root", fileRoot);
if (storageRoot) mcpArgs.push("--storage-state-root", storageRoot);

const child = spawn(BIN, mcpArgs, {
  stdio: ["pipe", "pipe", "pipe"],
});
const client = new McpClient(child);

const samples = [];
const perTool = new Map();
const timeline = [];
const errors = [];

let iteration = 0;
const startedAt = Date.now();
// Load at run start: a soak on a busy machine is not a soak.
const loadAvgStart = os.loadavg().map((n) => Number(n.toFixed(2)));
const deadline = startedAt + args.minutes * 60_000;

// Progress printer (one line every 30 s).
let lastPrint = 0;
function progress() {
  const now = Date.now();
  if (now - lastPrint < 30_000) return;
  lastPrint = now;
  const elapsedMin = ((now - startedAt) / 60_000).toFixed(1);
  const s = summarize(samples);
  const chrome = chromeCount();
  console.log(
    `[soak ${elapsedMin}m] iters=${iteration} tools=${samples.length} ` +
      `err=${s.errors ?? 0} p50=${s.p50_ms ?? 0}ms p95=${s.p95_ms ?? 0}ms ` +
      `tokens=${s.total_tokens ?? 0} chrome_procs=${chrome} ` +
      `rss_fb=${rssKb(child.pid)}kB rss_chrome=${chromeRssKb()}kB`
  );
}
const progressTimer = setInterval(progress, 5_000);

// Wait for the server to be ready.
const init = await client.request("initialize", {
  protocolVersion: "2025-06-18",
  capabilities: {},
  clientInfo: { name: "soak", version: "1.0.0" },
});
client.notify("notifications/initialized", {});

console.log(
  `soak starting: ${args.minutes} min, ${args.urls.length} url(s), ` +
    `engine ${engine}, interval ${args.interval}ms, pid ${child.pid}`
);
console.log(`initialize -> ${JSON.stringify(init?.serverInfo ?? {})}`);

// Action inventory for the current tree.
function actionIds(tree) {
  const ids = [];
  for (const line of tree.split("\n")) {
    const m = line.match(/^\s*\[(\d+)\]/);
    if (m) ids.push(Number(m[1]));
  }
  return ids;
}

// The box of a node in a tree that carries geometry.
//
// The geometry suffix is ` @x=12,y=34,w=56,h=78`, in viewport CSS pixels.
function parseBox(tree, label) {
  for (const line of tree.split("\n")) {
    if (!line.includes(label)) continue;
    const m = line.match(/@x=(-?[0-9.]+),y=(-?[0-9.]+),w=(-?[0-9.]+),h=(-?[0-9.]+)/);
    if (m) {
      return {
        x: Number(m[1]),
        y: Number(m[2]),
        w: Number(m[3]),
        h: Number(m[4]),
      };
    }
  }
  return null;
}

// Parse a JSON tool result, or null when the result is not JSON.
function jsonOf(sample) {
  try {
    return JSON.parse((sample.text ?? "").trim());
  } catch {
    return null;
  }
}

// Record a failed expectation as a soak error.
//
// A tool call can succeed and still answer the wrong thing: a verification
// that reports a failed check, or a tree that does not carry the geometry
// that was asked for. Those are failures, so they count against the error
// rate like a failed call does.
function expect(sample, ok, what) {
  if (ok) return true;
  const err = `expectation failed: ${what}`;
  errors.push({ iteration, tool: sample.tool, err });
  console.error(`[soak] iteration ${iteration} ${sample.tool} FAILED: ${err}`);
  return false;
}

async function timed(tool, argsObj) {
  const t0 = Date.now();
  let ok = true;
  let tokens = 0;
  let err = null;
  let text = "";
  try {
    const res = await client.request("tools/call", { name: tool, arguments: argsObj });
    text = textOf(res);
    tokens = Math.ceil(text.length / 4);
    if (res && res.isError) {
      ok = false;
      err = text.slice(0, 200);
    }
  } catch (e) {
    ok = false;
    err = String(e).slice(0, 200);
  }
  const sample = {
    tool,
    ms: Date.now() - t0,
    tokens,
    ok,
    err,
    at: Date.now(),
  };
  samples.push(sample);
  const bucket = perTool.get(tool) ?? [];
  bucket.push(sample);
  perTool.set(tool, bucket);
  if (!ok) {
    errors.push({ iteration, tool, err });
    console.error(`[soak] iteration ${iteration} ${tool} FAILED: ${err}`);
  }
  // The payload text is returned but NOT kept in the sample: the report
  // stays small and the timeline stays readable.
  return { ...sample, text };
}

// ---------------------------------------------------------------- v1.8 suite

// One iteration of the v1.8 suite.
//
// The suite exercises the tools that v1.8.0 added, in sequence:
//
//   - browser_open with geometry, and with a depth limit
//   - browser_find, browser_locator, browser_act by role and name
//   - browser_verify (visible, text_visible)
//   - browser_mouse (move, click, wheel, drag, tap)
//   - browser_cookies (set, get, list, delete)
//   - browser_web_storage (local and session)
//   - browser_emulate (media, offline, touch)
//
// The engine decides what is possible. Firefox answers no WebDriver BiDi
// command for the media, offline and touch overrides, so those calls are
// Chrome-only here: asking Firefox for them would be an error, and a soak
// that counts errors as failures would then report a healthy engine as
// broken. The touch tap stays Chrome-only too, so the Firefox soak keeps the
// call mix it was measured with; the workspace tests cover the Firefox touch
// path.
async function runV18Iteration(base, isChrome) {
  const open = await timed("browser_open", { url: `${base}/`, geometry: true });
  progress();
  const tree = open.text ?? "";
  expect(open, tree.includes("@x="), "the tree carries no geometry box");

  // The tree search and the locator for the element it found.
  const found = await timed("browser_find", { query: "SaveBtn" });
  const hits = jsonOf(found)?.hits ?? [];
  expect(found, hits.length > 0, "browser_find found no SaveBtn");
  const saveId = hits.find((hit) => hit.action_id != null)?.action_id ?? null;
  expect(found, saveId != null, "the SaveBtn hit carries no action id");
  if (saveId != null) {
    const located = await timed("browser_locator", {
      action_id: saveId,
      require_unique: true,
    });
    const info = jsonOf(located);
    expect(located, info?.unique === true, "the locator is not unique");
  }

  // The verification tool reads the page again, so a check cannot pass on
  // the strength of an earlier tree.
  const before = await timed("browser_verify", {
    checks: [
      { kind: "visible", role: "button", name: "SaveBtn" },
      { kind: "text_visible", text: "Soak V18", regex: false },
    ],
  });
  expect(before, jsonOf(before)?.all_ok === true, "a check did not pass");

  // The click by role and name, then the page state it produced.
  const clicked = await timed("browser_act", {
    action: "click",
    role: "button",
    name: "SaveBtn",
  });
  expect(clicked, clicked.ok, "the click by role and name failed");
  const afterClick = await timed("browser_verify", {
    checks: [{ kind: "text_visible", text: "btn: [1-9]", regex: true }],
  });
  expect(afterClick, jsonOf(afterClick)?.all_ok === true, "the click did not show");

  // The touch tap. The suite keeps it on Chrome; the workspace tests cover
  // the Firefox touch path.
  const tapTarget = await timed("browser_find", { query: "TapTarget" });
  const tapId = (jsonOf(tapTarget)?.hits ?? []).find((hit) => hit.action_id != null)?.action_id ?? null;
  if (isChrome) expect(tapTarget, tapId != null, "the TapTarget hit carries no action id");
  if (isChrome && tapId != null) {
    const touch = await timed("browser_emulate", { touch: true, max_touch_points: 1 });
    expect(touch, touch.ok, "the touch emulation failed");
    const tapped = await timed("browser_act", { action: "tap", action_id: tapId });
    expect(tapped, tapped.ok, "the tap failed");
    const touchCheck = await timed("browser_verify", {
      checks: [{ kind: "text_visible", text: "touch: [1-9]", regex: true }],
    });
    expect(touchCheck, jsonOf(touchCheck)?.all_ok === true, "the tap did not show");
  }

  // The coordinate mouse, driven by the box the geometry reported.
  const box = parseBox(tree, "MouseTarget");
  expect(open, box != null, "the tree carries no box for MouseTarget");
  if (box) {
    const x = Math.round(box.x + box.w / 2);
    const y = Math.round(box.y + box.h / 2);
    await timed("browser_mouse", { action: "move", x, y });
    const press = await timed("browser_mouse", { action: "click", x, y });
    expect(press, press.ok, "the coordinate click failed");
    const mouseCheck = await timed("browser_verify", {
      checks: [{ kind: "text_visible", text: "mouse: [1-9]", regex: true }],
    });
    expect(mouseCheck, jsonOf(mouseCheck)?.all_ok === true, "the click did not show");
    await timed("browser_mouse", { action: "wheel", x, y, delta_y: 120 });
    await timed("browser_mouse", { action: "drag", x, y, to_x: 40, to_y: 40 });
  }

  // The cookies of the browser context.
  await timed("browser_cookies", { action: "set", name: "fb_soak", value: "v18" });
  const cookie = await timed("browser_cookies", { action: "get", name: "fb_soak" });
  expect(cookie, jsonOf(cookie)?.cookie?.value === "v18", "the cookie did not read back");
  await timed("browser_cookies", { action: "list" });
  await timed("browser_cookies", { action: "delete", name: "fb_soak" });

  // The web storage of the origin of the current document.
  await timed("browser_web_storage", {
    area: "local",
    action: "set",
    key: "fb_soak",
    value: "local",
  });
  const local = await timed("browser_web_storage", {
    area: "local",
    action: "get",
    key: "fb_soak",
  });
  expect(local, jsonOf(local)?.value === "local", "the local storage did not read back");
  await timed("browser_web_storage", { area: "local", action: "list" });
  await timed("browser_web_storage", {
    area: "session",
    action: "set",
    key: "fb_soak",
    value: "session",
  });
  const session = await timed("browser_web_storage", {
    area: "session",
    action: "get",
    key: "fb_soak",
  });
  expect(session, jsonOf(session)?.value === "session", "the session storage did not read back");
  await timed("browser_web_storage", { area: "local", action: "delete", key: "fb_soak" });

  // The emulation knobs the engine can carry.
  if (isChrome) {
    await timed("browser_emulate", { color_scheme: "dark" });
    await timed("browser_emulate", { reduced_motion: "reduce" });
    await timed("browser_emulate", { forced_colors: "active" });
    const offline = await timed("browser_emulate", { offline: true });
    expect(offline, offline.ok, "the offline emulation failed");
    const back = await timed("browser_emulate", { offline: false });
    expect(back, back.ok, "the offline emulation did not clear");
  } else {
    // Firefox carries the viewport, so the suite still exercises the tool.
    await timed("browser_emulate", {
      viewport: { width: 390, height: 844, device_scale_factor: 2, mobile: true },
    });
  }
  await timed("browser_emulate", { reset: true });

  // The depth limit. A depth that is too small drops the actionable nodes,
  // and the tree then has to say so instead of pretending it is complete.
  const shallow = await timed("browser_open", { url: `${base}/`, max_depth: 1 });
  const fullIds = actionIds(tree).length;
  const shallowIds = actionIds(shallow.text ?? "").length;
  expect(shallow, shallow.ok, "the depth limited open failed");
  expect(shallow, shallowIds <= fullIds, "the depth limit grew the tree");
  if (shallowIds < fullIds) {
    expect(
      shallow,
      (shallow.text ?? "").includes("nodes below depth"),
      "the depth limit dropped nodes without saying how many",
    );
  }
}

let currentUrlIndex = 0;

while (Date.now() < deadline) {
  iteration++;
  if (args.suite === "v18" && v18Server) {
    await runV18Iteration(v18Server.baseUrl, engine === "chrome");
  } else if (args.suite === "v15" && v15Server) {
    const base = v15Server.baseUrl;
    const open = await timed("browser_open", { url: `${base}/` });
    progress();

    let currentTree = open.text ?? "";
    const idFor = (label, fallback) => {
      const line = currentTree.split("\n").find((l) => l.includes(label));
      const m = line?.match(/^\s*\[(\d+)\]/);
      return m ? Number(m[1]) : fallback;
    };

    await timed("browser_wait_for", { selector: ".ready-shadow", timeout_ms: 3000 });
    const filled = await timed("browser_fill_form", {
      fields: [{ action_id: idFor("FullName", 1), value: "Ada" }],
    });
    if (filled.ok && filled.text) currentTree = filled.text;
    const uploaded = await timed("browser_upload", {
      action_id: idFor("UploadInput", 2),
      files: ["upload.txt"],
    });
    if (uploaded.ok && uploaded.text) currentTree = uploaded.text;
    const dbl = await timed("browser_act", {
      action_id: idFor("DblBtn", 3),
      action: "double_click",
    });
    if (dbl.ok && dbl.text) currentTree = dbl.text;
    const ctxClick = await timed("browser_act", {
      action_id: idFor("CtxBtn", 4),
      action: "right_click",
    });
    if (ctxClick.ok && ctxClick.text) currentTree = ctxClick.text;
    const drag = await timed("browser_act", {
      action_id: idFor("DragSrc", 5),
      target_action_id: idFor("DropDst", 6),
      action: "drag_and_drop",
    });
    if (drag.ok && drag.text) currentTree = drag.text;
    const ael = await timed("browser_act", {
      action_id: idFor("AelItem", 7),
      action: "click",
    });
    if (ael.ok && ael.text) currentTree = ael.text;
    const keyAct = await timed("browser_act", { action: "press_key", value: "Control+k" });
    if (keyAct.ok && keyAct.text) currentTree = keyAct.text;
    const ids = actionIds(currentTree);
    const scrl = await timed("browser_act", {
      action_id: ids[0] ?? 1,
      action: "scroll",
      value: "down",
      amount: 120,
    });
    if (scrl.ok && scrl.text) currentTree = scrl.text;

    await timed("browser_tabs", { action: "list" });
    await timed("browser_downloads", { action: "list" });

    await timed("browser_open", { url: `${base}/two` });
    await timed("browser_navigate", { action: "back" });
    await timed("browser_navigate", { action: "forward" });
    await timed("browser_navigate", { action: "back" });
    const reloaded = await timed("browser_navigate", {
      action: "reload",
      ignore_cache: false,
    });
    if (reloaded.ok && reloaded.text) currentTree = reloaded.text;

    await timed("browser_route", {
      action: "add",
      url_pattern: "*/api/echo",
      body: '{"mocked":true}',
    });
    await timed("browser_evaluate", {
      expression: "(() => { const x = new XMLHttpRequest(); x.open('GET', '/api/echo', false); x.send(); return x.responseText; })()",
    });
    await timed("browser_route", { action: "clear" });
    await timed("browser_console", { action: "list" });
    await timed("browser_console", { action: "clear" });
    await timed("browser_network", { action: "list" });
    await timed("browser_network", { action: "clear" });

    if (iteration === 1 || iteration % 5 === 0) {
      await timed("browser_storage_state", { action: "export", name: "soak-state" });
      const imp = await timed("browser_storage_state", { action: "import", name: "soak-state" });
      if (imp.ok && imp.text) currentTree = imp.text;
      const ctx = `soak-ctx-${iteration}`;
      await timed("browser_contexts", { action: "create", name: ctx });
      await timed("browser_open", { url: `${base}/` });
      await timed("browser_contexts", { action: "close", name: ctx });
    }
    if (iteration === 1 || iteration % args.screenshotEvery === 0) {
      await timed("browser_emulate", {
        viewport: { width: 390, height: 844, device_scale_factor: 2, mobile: true },
        timezone: "UTC",
      });
      await timed("browser_screenshot", { action_id: idFor("DblBtn", 3) });
      await timed("browser_pdf", { name: "soak-sample" });
      await timed("browser_emulate", { reset: true });
    }
    await timed("browser_extract_markdown", {});
  } else {
    const url = args.urls[currentUrlIndex % args.urls.length];
    currentUrlIndex++;

    const open = await timed("browser_open", { url });
    progress();

    const tree = open.text ?? "";
    const ids = actionIds(tree);

    // Exercise a rotating subset of tools against whatever the page offers.
    await timed("browser_act", {
      action_id: ids.length ? ids[0] : 1,
      action: "scroll",
      value: "down",
    });

    if (ids.length > 1) {
      await timed("browser_act", {
        action_id: ids[1],
        action: "hover",
      });
    }

    await timed("browser_extract_markdown", {});

    if (iteration % args.screenshotEvery === 0) {
      await timed("browser_screenshot", { full_page: false });
    }
  }

  progress();

  if (args.interval > 0) {
    await new Promise((r) => setTimeout(r, args.interval));
  }

  const now = Date.now();
  timeline.push({
    t: Math.round((now - startedAt) / 1000),
    iteration,
    samples: samples.length,
    chrome: chromeCount(),
    rssFb: rssKb(child.pid),
    rssChrome: chromeRssKb(),
  });
}

clearInterval(progressTimer);
console.log("soak window elapsed; shutting the MCP server down...");
child.stdin.end();
await new Promise((r) => {
  child.on("exit", r);
  setTimeout(() => {
    child.kill("SIGTERM");
    r();
  }, 5000);
});
if (v15Server) v15Server.server.close();
if (v18Server) v18Server.server.close();
if (fileRoot) {
  try {
    rmSync(fileRoot, { recursive: true, force: true });
  } catch {}
}
if (storageRoot) {
  try {
    rmSync(storageRoot, { recursive: true, force: true });
  } catch {}
}

// ---------------------------------------------------------------- drift

// The latency drift of a soak.
//
// A single p50 over every call measures the mix of tools, not the health of
// the browser: the v18 suite calls a few slow tools (open, emulate) and many
// fast ones (verify, cookies), so the global p50 is whichever tool happens
// to dominate the sample count. A change in that mix is a change of the
// median, not of the latency, and the gate would fire on it.
//
// The drift is therefore measured per tool: for every tool with enough
// samples, its own first half and its own last half are compared. The gate
// uses the median of those ratios, so one unlucky tool cannot carry the
// verdict and one healthy tool cannot hide a regression. The worst tool is
// reported next to it.
//
// A tool whose baseline p50 is under `floorMs` is left out of that median and
// named in `excluded`, with its ratio. The floor is about resolution, not
// importance: p50s are whole milliseconds, so a tool sitting at 8 ms turns a
// single millisecond of quantisation into a 25 percent ratio, and on the
// four-tool default suite such a tool could carry the median of three. An
// excluded tool is still counted in the error rate and in the call count.
// When nothing reaches the floor the drift gate is not evaluated, and the
// report says so instead of reading as a pass.
function perToolDrift(perTool, minimumSamples = 20, floorMs = DRIFT_FLOOR_MS) {
  const detail = {};
  for (const [tool, list] of perTool.entries()) {
    if (list.length < minimumSamples) continue;
    const half = Math.floor(list.length / 2);
    if (half < 1) continue;
    const first = summarize(list.slice(0, half));
    const last = summarize(list.slice(-half));
    if (!(first.p50_ms > 0)) continue;
    const ratio = Number((last.p50_ms / first.p50_ms).toFixed(3));
    detail[tool] = {
      first_p50_ms: first.p50_ms,
      last_p50_ms: last.p50_ms,
      ratio,
      samples: list.length,
    };
  }
  return driftSummary(detail, floorMs);
}

// The gate metric, given a per tool detail object. Shared by a live run and by
// --check-report, so a saved report is judged by the rule it was written under.
function driftSummary(detail, floorMs = DRIFT_FLOOR_MS) {
  const ratios = [];
  const excluded = {};
  for (const [tool, entry] of Object.entries(detail)) {
    if (entry.first_p50_ms < floorMs) {
      excluded[tool] = {
        baseline_p50_ms: entry.first_p50_ms,
        last_p50_ms: entry.last_p50_ms,
        ratio: entry.ratio,
        samples: entry.samples,
        why: `baseline p50 ${entry.first_p50_ms}ms is under the ${floorMs}ms resolution floor`,
      };
      continue;
    }
    ratios.push(entry.ratio);
  }
  const base = {
    floor_ms: floorMs,
    tools: detail,
    excluded,
    included_count: ratios.length,
    excluded_count: Object.keys(excluded).length,
  };
  if (ratios.length === 0) {
    return { ...base, ratio: null, worst: null };
  }
  const sorted = [...ratios].sort((a, b) => a - b);
  const mid = Math.floor(sorted.length / 2);
  const median =
    sorted.length % 2 === 1 ? sorted[mid] : (sorted[mid - 1] + sorted[mid]) / 2;
  let worst = null;
  for (const [tool, entry] of Object.entries(detail)) {
    if (excluded[tool]) continue;
    if (!worst || entry.ratio > detail[worst].ratio) worst = tool;
  }
  return {
    ...base,
    ratio: Number(median.toFixed(3)),
    worst,
  };
}
// ---------------------------------------------------------------- report

const firstTenth = summarize(samples.slice(0, Math.max(1, Math.floor(samples.length / 10))));
const lastTenth = summarize(samples.slice(-Math.max(1, Math.floor(samples.length / 10))));
const durationSec = (Date.now() - startedAt) / 1000;
const toolDrift = perToolDrift(perTool);

// A shipped report names the build, not the machine: the binary path is
// repository-relative, and the sha's meaning is stated so nobody reads it as a
// reproducible artifact hash. Rust embeds build paths, so a rebuild of the same
// source elsewhere produces a different sha.
const binaryPathRelative = (() => {
  const rel = path.relative(process.cwd(), BIN);
  return rel.startsWith("..") ? null : rel;
})();

const report = {
  engine,
  suite: args.suite,
  binary_path: binaryPathRelative,
  binary_version: binaryVersion,
  binary_sha256: binarySha256,
  provenance:
    "binary_sha256 identifies the build these soaks ran against, and the same " +
    "sha is printed before and after the run. Rust embeds build paths, so " +
    "rebuilding the same source on another machine produces a different sha: " +
    "it is evidence of this build, not a reproducible artifact hash. " +
    "binary_path is relative to the directory the soak was started from, or " +
    "null when the binary lived outside it.",
  browser_version: browserVersion,
  browser_detail: browserDetail,
  startedAt: new Date(startedAt).toISOString(),
  host: {
    platform: process.platform,
    release: os.release(),
    arch: process.arch,
    cpu_model: os.cpus()?.[0]?.model ?? "unknown",
    cpus: os.cpus()?.length ?? null,
    total_mem_gib: Number((os.totalmem() / 1024 ** 3).toFixed(1)),
  },
  load_avg_start: loadAvgStart,
  load_avg_end: os.loadavg().map((n) => Number(n.toFixed(2))),
  durationSec: Math.round(durationSec),
  minutes: Number(args.minutes),
  urls: args.urls,
  iterations: iteration,
  toolCalls: samples.length,
  throughput_per_sec: Number((samples.length / durationSec).toFixed(3)),
  overall: summarize(samples),
  drift: {
    first_tenth_p50_ms: firstTenth.p50_ms,
    last_tenth_p50_ms: lastTenth.p50_ms,
    drift_ratio:
      firstTenth.p50_ms > 0
        ? Number((lastTenth.p50_ms / firstTenth.p50_ms).toFixed(3))
        : null,
    first_tenth_p95_ms: firstTenth.p95_ms,
    last_tenth_p95_ms: lastTenth.p95_ms,
    // The gate metric: the median of the per tool drift ratios.
    per_tool_ratio: toolDrift.ratio,
    per_tool_worst: toolDrift.worst,
    per_tool: toolDrift.tools,
    // Tools whose baseline p50 is under the resolution floor are named here
    // with their ratio. Their calls stay in the error rate and the call count.
    floor_ms: toolDrift.floor_ms,
    floor_note:
      `a tool whose baseline median latency is under ${toolDrift.floor_ms}ms is left out of the ` +
      "drift ratio and named in per_tool_excluded with its ratio: p50s are whole milliseconds, so " +
      "at that size one millisecond of quantisation is a large ratio. Its calls are still counted " +
      "in errorCount and toolCalls.",
    tools_in_ratio: toolDrift.included_count,
    tools_excluded: toolDrift.excluded_count,
    per_tool_excluded: toolDrift.excluded,
    // Whether the drift ratio was evaluated, and the reason when it was not.
    drift_evaluated: args.driftGate !== "off",
    drift_skipped_reason: args.driftGate === "off" ? DRIFT_OFF_REASON : null,
  },
  perTool: Object.fromEntries(
    [...perTool.entries()].map(([k, v]) => [k, summarize(v)])
  ),
  memory: {
    rss_flashbrowse_start_kb: timeline[0]?.rssFb ?? 0,
    rss_flashbrowse_end_kb: timeline.at(-1)?.rssFb ?? 0,
    rss_managed_browser_start_kb: timeline[0]?.rssChrome ?? 0,
    rss_managed_browser_end_kb: timeline.at(-1)?.rssChrome ?? 0,
    rss_chrome_start_kb: timeline[0]?.rssChrome ?? 0,
    rss_chrome_end_kb: timeline.at(-1)?.rssChrome ?? 0,
    managed_browser_processes_end: chromeCount(),
    chrome_processes_end: chromeCount(),
    leak_gate: null,
  },
  errors: errors.slice(0, 100),
  errorCount: errors.length,
  timeline,
};

const gate = evaluateGates({
  timeline,
  durationSec,
  errorCount: errors.length,
  toolCalls: samples.length,
  driftRatio: report.drift.per_tool_ratio ?? report.drift.drift_ratio,
  trendGate: args.trendGate,
  driftGate: args.driftGate,
});
report.memory.leak_gate = gate.memory;

// Which gates this run actually applied, and which it did not, with the reason.
// A report that quietly omits a gate reads like a pass; this says it out loud.
const gatesFailed = [
  gate.errorFail ? "error_rate" : null,
  gate.driftFail ? "latency_drift" : null,
  gate.memoryFail ? "memory" : null,
].filter(Boolean);

report.summary = {
  label: `${engine} ${args.suite ?? "default"} soak ${args.minutes}m`,
  engine,
  suite: args.suite ?? "default",
  minutes: Number(args.minutes),
  platform: `${process.platform} ${process.arch}`,
  browser: browserVersion,
  tool_calls: samples.length,
  error_rate_percent: Number(
    ((errors.length / Math.max(1, samples.length)) * 100).toFixed(2)
  ),
  overall_p50_ms: report.overall.p50_ms,
  drift_per_tool_median: report.drift.per_tool_ratio ?? null,
  gates_pass: gatesFailed.length === 0,
  gates_failed: gatesFailed,
};

report.gates = {
  latency_drift_evaluated: report.drift.drift_evaluated,
  evaluated: [
    "error_rate (error rate above 5% fails)",
    ...(report.drift.per_tool_ratio != null && report.drift.drift_evaluated
      ? [
          `latency_drift (per tool median above 1.2x fails, over the ${report.drift.tools_in_ratio} tool(s) whose baseline p50 is at or above the ${report.drift.floor_ms}ms floor)`,
        ]
      : []),
    ...(gate.memory.evaluated
      ? ["memory_ratio (end median above 1.5x baseline and growth above 8 MiB fails)"]
      : []),
    ...(gate.memory.evaluated && gate.memory.trend_evaluated
      ? ["memory_trend (r2 at least 0.8 and one hour of slope past 1.5x baseline fails)"]
      : []),
  ],
  not_evaluated: [
    ...(!report.drift.drift_evaluated
      ? [{ gate: "latency_drift", reason: `not evaluated: ${report.drift.drift_skipped_reason}` }]
      : report.drift.per_tool_ratio == null
        ? [
            {
              gate: "latency_drift",
              reason:
                report.drift.tools_excluded > 0
                  ? `not evaluated: every tool with enough samples had a baseline p50 under the ${report.drift.floor_ms}ms resolution floor (${report.drift.tools_excluded} excluded), so no ratio was left to take a median of`
                  : "not evaluated: too few samples per tool to compute a per tool drift",
            },
          ]
        : []),
    ...(!gate.memory.evaluated
      ? [
          {
            gate: "memory_ratio",
            reason:
              "not evaluated: no RSS samples were collected. scripts/soak.mjs samples RSS from /proc, which does not exist on this platform.",
          },
        ]
      : []),
    ...(gate.memory.evaluated && !gate.memory.trend_evaluated
      ? [{ gate: "memory_trend", reason: gate.memory.trend_skipped_reason }]
      : []),
  ],
};

writeFileSync(resolve(args.out), JSON.stringify(report, null, 2));

console.log("\n===== SOAK REPORT =====");
console.log(`engine            ${report.engine}`);
console.log(`binary            ${report.binary_version} sha256=${report.binary_sha256}`);
console.log(`duration          ${report.durationSec}s (${report.iterations} iterations)`);
console.log(`tool calls        ${report.toolCalls} (${report.throughput_per_sec}/s)`);
console.log(`error rate        ${report.errorCount} (${((report.errorCount / Math.max(1, report.toolCalls)) * 100).toFixed(2)}%)`);
console.log(`latency p50/p95   ${report.overall.p50_ms}ms / ${report.overall.p95_ms}ms  max ${report.overall.max_ms}ms`);
console.log(
  `latency drift     first-tenth p50 ${report.drift.first_tenth_p50_ms}ms -> last-tenth p50 ${report.drift.last_tenth_p50_ms}ms (${report.drift.drift_ratio}x, global)`
);
console.log(
  !report.drift.drift_evaluated
    ? `latency drift     NOT EVALUATED: ${report.drift.drift_skipped_reason} ` +
        `Recorded here: median ${report.drift.per_tool_ratio ?? "n/a"}x over ${report.drift.tools_in_ratio} tool(s), ` +
        `${report.drift.tools_excluded} excluded, worst ${report.drift.per_tool_worst ?? "n/a"} (data, not a verdict)`
    : report.drift.per_tool_ratio == null
      ? `latency drift     NOT EVALUATED: no tool reached the ${report.drift.floor_ms}ms floor ` +
          `(${report.drift.tools_excluded} excluded), so there was no median to take`
      : `latency drift     per tool median ${report.drift.per_tool_ratio}x over ${report.drift.tools_in_ratio} tool(s), ` +
          `${report.drift.tools_excluded} excluded under ${report.drift.floor_ms}ms, ` +
          `worst ${report.drift.per_tool_worst ?? "n/a"} (gate metric)`
);
for (const [tool, entry] of Object.entries(report.drift.per_tool_excluded ?? {})) {
  console.log(
    `  excluded from drift: ${tool} ratio ${entry.ratio} (baseline p50 ${entry.baseline_p50_ms}ms, ${entry.samples} samples)`
  );
}
console.log(`tokens total      ${report.overall.total_tokens}`);
const mem = gate.memory;
const memGrowth = `${mem.growth_kb >= 0 ? "+" : ""}${mem.growth_kb}kB`;
const memSlope = `${mem.slope_kb_per_hour >= 0 ? "+" : ""}${mem.slope_kb_per_hour}kB/h`;
console.log(
  `memory fb         cold ${mem.cold_start_kb}kB | steady ${mem.baseline_kb}kB -> ${mem.end_kb}kB ` +
    `(${mem.ratio}x, ${memGrowth}; trend ${memSlope} r2 ${mem.trend_r2} after ${mem.warmup_sec}s warm-up)`
);
console.log(
  `memory chrome     ${report.memory.rss_chrome_start_kb}kB -> ${report.memory.rss_chrome_end_kb}kB`
);
if (mem.evaluated && !mem.trend_evaluated) {
  console.log(`memory trend     ${mem.trend_skipped_reason}`);
  console.log(
    `memory trend     would have failed: ${mem.trend_would_fail} (recorded, not gated)`
  );
}
console.log(`gates evaluated   ${report.gates.evaluated.join("; ")}`);
if (report.gates.not_evaluated.length > 0) {
  for (const entry of report.gates.not_evaluated) {
    console.log(`gate NOT evaluated ${entry.gate}: ${entry.reason}`);
  }
} else {
  console.log("gates NOT evaluated none");
}
console.log(`managed browsers  ${report.memory.managed_browser_processes_end} process(es) at exit (informational only)`);
console.log(`suite / browser   ${report.suite} / ${report.browser_version}`);
console.log(
  `host              ${report.host.platform} ${report.host.release} ${report.host.arch}, ${report.host.cpu_model}, ${report.host.cpus} cpus, ${report.host.total_mem_gib} GiB`
);
console.log(
  `load average      start ${report.load_avg_start.join(" ")} -> end ${report.load_avg_end.join(" ")}`
);
console.log(`report written    ${resolve(args.out)}`);
console.log(
  `summary           ${report.summary.label} gates_pass=${report.summary.gates_pass}` +
    (report.summary.gates_failed.length
      ? ` failed=${report.summary.gates_failed.join(",")}`
      : "")
);

if (gate.errorFail) console.error("soak FAILED: error rate above 5%");
if (gate.driftFail) {
  console.error(
    `soak FAILED: latency drift ${report.drift.per_tool_ratio ?? report.drift.drift_ratio}x exceeds 1.2x`
  );
}
if (gate.memoryFail) {
  const why = mem.ratio_fail
    ? `${mem.ratio}x baseline`
    : `trend ${memSlope} (r2 ${mem.trend_r2}), projected ${mem.projected_kb_1h}kB after one hour`;
  console.error(
    `soak FAILED: flashbrowse RSS grew from ${mem.baseline_kb}kB to ${mem.end_kb}kB ` +
      `after the ${mem.warmup_sec}s warm-up: ${why}`
  );
}
process.exit(gate.errorFail || gate.driftFail || gate.memoryFail ? 1 : 0);
