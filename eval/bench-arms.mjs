#!/usr/bin/env node
/**
 * Measure the three observation arms on the same pages, sequentially.
 *
 * One tool at a time, one page at a time, on an idle machine. Every arm reads
 * the same local page and the same Chrome binary. Token estimate:
 * 1 token = 4 characters, rounded.
 *
 * usage: node eval/bench-arms.mjs [--binary <path>] [--chrome <path>]
 *                                [--iterations <n>] [--out <file>]
 */

import { spawn } from "node:child_process";
import { createServer } from "node:http";
import { writeFile } from "node:fs/promises";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { chromium } from "playwright";
import puppeteer from "puppeteer-core";

const __dirname = path.dirname(fileURLToPath(import.meta.url));

function parseArgs(argv) {
  const opts = {
    binary: process.env.FLASHBROWSE_BINARY ?? path.join(__dirname, "..", "target", "release", "flashbrowse"),
    chrome: process.env.CHROME_PATH ?? "/usr/bin/google-chrome-stable",
    iterations: Number(process.env.ITERATIONS ?? 30),
    out: path.join(__dirname, "results", "bench-arms.json"),
  };
  for (let i = 0; i < argv.length; i += 1) {
    const flag = argv[i];
    const value = argv[i + 1];
    if (flag === "--binary") opts.binary = path.resolve(process.cwd(), value);
    else if (flag === "--chrome") opts.chrome = value;
    else if (flag === "--iterations") opts.iterations = Number(value);
    else if (flag === "--out") opts.out = path.resolve(process.cwd(), value);
    else {
      console.error(`unknown argument: ${flag}`);
      process.exit(2);
    }
    i += 1;
  }
  return opts;
}

const opts = parseArgs(process.argv.slice(2));

const tokens = (text) => Math.round(text.length / 4);

const stats = (values) => {
  const sorted = [...values].sort((a, b) => a - b);
  const at = (p) => sorted[Math.min(sorted.length - 1, Math.floor(p * sorted.length))];
  return {
    min: Math.round(sorted[0]),
    median: Math.round(at(0.5)),
    p95: Math.round(at(0.95)),
    max: Math.round(sorted[sorted.length - 1]),
  };
};

// The published warm-loop page: a 30-row table and 60 links.
const benchmarkHtml = `<!doctype html><html><head><title>Warm benchmark</title></head><body>
<h1>Warm benchmark</h1><table><thead><tr><th>ID</th><th>Name</th><th>Status</th></tr></thead><tbody>
${Array.from({ length: 30 }, (_, i) => `<tr><td>${i + 1}</td><td>Item ${i + 1}</td><td>Ready</td></tr>`).join("\n")}
</tbody></table><nav>${Array.from({ length: 60 }, (_, i) => `<a href="/item/${i + 1}">Link ${i + 1}</a>`).join(" ")}</nav>
</body></html>`;

function startServer() {
  return new Promise((resolve) => {
    const server = createServer((req, res) => {
      const body = Buffer.from(benchmarkHtml);
      res.writeHead(200, {
        "content-type": "text/html; charset=utf-8",
        "content-length": body.length,
        "cache-control": "no-store",
      });
      res.end(body);
    });
    server.listen(0, "127.0.0.1", () => resolve(server));
  });
}

/** A minimal MCP stdio client: one server process, many tool calls. */
class Mcp {
  constructor(binary) {
    this.proc = spawn(binary, ["mcp"], { stdio: ["pipe", "pipe", "inherit"] });
    this.nextId = 1;
    this.pending = new Map();
    this.buffer = "";
    this.proc.stdout.on("data", (chunk) => {
      this.buffer += chunk.toString();
      let index;
      while ((index = this.buffer.indexOf("\n")) >= 0) {
        const line = this.buffer.slice(0, index).trim();
        this.buffer = this.buffer.slice(index + 1);
        if (!line) continue;
        let message;
        try {
          message = JSON.parse(line);
        } catch {
          continue;
        }
        const waiter = this.pending.get(message.id);
        if (waiter) {
          this.pending.delete(message.id);
          waiter(message);
        }
      }
    });
  }

  send(method, params) {
    const id = this.nextId++;
    const payload = { jsonrpc: "2.0", id, method, params };
    return new Promise((resolve, reject) => {
      this.pending.set(id, (message) => {
        if (message.error) reject(new Error(JSON.stringify(message.error)));
        else resolve(message.result);
      });
      this.proc.stdin.write(`${JSON.stringify(payload)}\n`);
    });
  }

  notify(method, params) {
    this.proc.stdin.write(`${JSON.stringify({ jsonrpc: "2.0", method, params })}\n`);
  }

  async open(url) {
    const result = await this.send("tools/call", { name: "browser_open", arguments: { url } });
    const text = (result.content ?? []).map((part) => part.text ?? "").join("");
    if (result.isError) throw new Error(`browser_open failed: ${text}`);
    return text;
  }

  async close() {
    this.proc.stdin.end();
    await new Promise((resolve) => this.proc.once("exit", resolve));
  }
}

async function handshake(mcp) {
  await mcp.send("initialize", {
    protocolVersion: "2025-06-18",
    capabilities: {},
    clientInfo: { name: "bench-arms", version: "1" },
  });
  mcp.notify("notifications/initialized", {});
}

/** flashbrowse: one MCP session, repeated browser_open. */
async function flashbrowseWarm(url, iterations) {
  const mcp = new Mcp(opts.binary);
  await handshake(mcp);
  const times = [];
  let payload = "";
  for (let i = 0; i < iterations; i += 1) {
    const started = performance.now();
    payload = await mcp.open(url);
    times.push(performance.now() - started);
  }
  await mcp.close();
  return { times, payload };
}

async function flashbrowseCold(url, iterations) {
  const times = [];
  let payload = "";
  for (let i = 0; i < iterations; i += 1) {
    const mcp = new Mcp(opts.binary);
    const started = performance.now();
    await handshake(mcp);
    payload = await mcp.open(url);
    times.push(performance.now() - started);
    await mcp.close();
  }
  return { times, payload };
}

/** Puppeteer: one browser, snapshot after domcontentloaded + 500 ms. */
async function puppeteerWarm(url, iterations) {
  const browser = await puppeteer.launch({
    executablePath: opts.chrome,
    headless: true,
    args: ["--no-sandbox"],
  });
  const page = await browser.newPage();
  const times = [];
  let payload = "";
  for (let i = 0; i < iterations; i += 1) {
    const started = performance.now();
    await page.goto(url, { waitUntil: "domcontentloaded" });
    await new Promise((resolve) => setTimeout(resolve, 500));
    payload = JSON.stringify(await page.accessibility.snapshot({ interestingOnly: false }));
    times.push(performance.now() - started);
  }
  await browser.close();
  return { times, payload };
}

async function puppeteerCold(url, iterations) {
  const times = [];
  let payload = "";
  for (let i = 0; i < iterations; i += 1) {
    const browser = await puppeteer.launch({
      executablePath: opts.chrome,
      headless: true,
      args: ["--no-sandbox"],
    });
    const page = await browser.newPage();
    const started = performance.now();
    await page.goto(url, { waitUntil: "domcontentloaded" });
    await new Promise((resolve) => setTimeout(resolve, 500));
    payload = JSON.stringify(await page.accessibility.snapshot({ interestingOnly: false }));
    times.push(performance.now() - started);
    await browser.close();
  }
  return { times, payload };
}

/**
 * Playwright removed `page.accessibility`; the ARIA snapshot is what it
 * exposes now. Older versions still answer the old call, so both are tried
 * and the method that answered is recorded.
 */
let playwrightMethod = "unknown";
async function playwrightSnapshot(page) {
  if (page.accessibility && typeof page.accessibility.snapshot === "function") {
    playwrightMethod = "page.accessibility.snapshot({interestingOnly:false})";
    return JSON.stringify(await page.accessibility.snapshot({ interestingOnly: false }));
  }
  playwrightMethod = "locator('body').ariaSnapshot()";
  return page.locator("body").ariaSnapshot();
}

/** Playwright: one browser, the same snapshot. */
async function playwrightWarm(url, iterations) {
  const browser = await chromium.launch({ executablePath: opts.chrome, args: ["--no-sandbox"] });
  const page = await browser.newPage();
  const times = [];
  let payload = "";
  for (let i = 0; i < iterations; i += 1) {
    const started = performance.now();
    await page.goto(url, { waitUntil: "domcontentloaded" });
    await new Promise((resolve) => setTimeout(resolve, 500));
    payload = await playwrightSnapshot(page);
    times.push(performance.now() - started);
  }
  await browser.close();
  return { times, payload };
}

async function playwrightCold(url, iterations) {
  const times = [];
  let payload = "";
  for (let i = 0; i < iterations; i += 1) {
    const browser = await chromium.launch({ executablePath: opts.chrome, args: ["--no-sandbox"] });
    const page = await browser.newPage();
    const started = performance.now();
    await page.goto(url, { waitUntil: "domcontentloaded" });
    await new Promise((resolve) => setTimeout(resolve, 500));
    payload = await playwrightSnapshot(page);
    times.push(performance.now() - started);
    await browser.close();
  }
  return { times, payload };
}

const report = {
  generated: new Date().toISOString(),
  binary: opts.binary,
  chrome: opts.chrome,
  iterations: opts.iterations,
  tokenEstimate: "1 token = 4 characters, rounded",
  methods: {
    flashbrowse: "MCP browser_open, one session",
    puppeteer: "page.accessibility.snapshot({interestingOnly:false}), JSON",
    playwright: "see playwrightMethod",
  },
  local: {},
  sites: [],
};

const server = await startServer();
const base = `http://127.0.0.1:${server.address().port}`;
const url = `${base}/benchmark-30x60.html`;

console.log("agent loop (one browser, repeated opens)");
for (const [name, run] of [
  ["flashbrowse", flashbrowseWarm],
  ["puppeteer", puppeteerWarm],
  ["playwright", playwrightWarm],
]) {
  const { times, payload } = await run(url, opts.iterations);
  report.local[name] = { warm: { ...stats(times), tokens: tokens(payload), chars: payload.length } };
  console.log(`  ${name}: ${JSON.stringify(report.local[name].warm)}`);
}

console.log("cold open (a fresh browser per page)");
for (const [name, run] of [
  ["flashbrowse", flashbrowseCold],
  ["puppeteer", puppeteerCold],
  ["playwright", playwrightCold],
]) {
  const { times, payload } = await run(url, opts.iterations);
  report.local[name].cold = { ...stats(times), tokens: tokens(payload), chars: payload.length };
  console.log(`  ${name}: ${JSON.stringify(report.local[name].cold)}`);
}

console.log("determinism (three fresh measurements of the payload)");
for (const [name, run] of [
  ["flashbrowse", flashbrowseWarm],
  ["puppeteer", puppeteerWarm],
  ["playwright", playwrightWarm],
]) {
  const seen = [];
  for (let i = 0; i < 3; i += 1) {
    const { payload } = await run(url, 1);
    seen.push(tokens(payload));
  }
  report.local[name].repeatTokens = seen;
  report.local[name].stable = new Set(seen).size === 1;
  console.log(`  ${name}: ${seen.join(", ")} stable=${report.local[name].stable}`);
}

server.close();

console.log("real sites (tokens)");
for (const site of ["https://example.com", "https://news.ycombinator.com", "https://github.com"]) {
  const row = { url: site };
  try {
    const html = await (await fetch(site)).text();
    row.rawHtml = tokens(html);
  } catch (err) {
    row.rawHtml = null;
    row.rawHtmlError = String(err);
  }
  for (const [name, run] of [
    ["flashbrowse", flashbrowseWarm],
    ["puppeteer", puppeteerWarm],
    ["playwright", playwrightWarm],
  ]) {
    try {
      const { payload } = await run(site, 1);
      row[name] = tokens(payload);
    } catch (err) {
      row[name] = null;
      row[`${name}Error`] = String(err);
    }
  }
  report.sites.push(row);
  console.log(`  ${site}: ${JSON.stringify(row)}`);
}

report.methods.playwright = playwrightMethod;
await writeFile(opts.out, `${JSON.stringify(report, null, 2)}\n`);
console.log(`wrote ${opts.out}`);
