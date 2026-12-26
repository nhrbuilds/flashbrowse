# Benchmark results and methods

## Benchmarks

**Agent-loop comparison, measured on v1.8.2:** every tool was measured
**sequentially** - one tool at a time, one page open at a time - against the
same Chrome 147.0.7727.116 binary and the same local page (a 30-row table with
60 links). Nothing runs in parallel, so the numbers are not distorted by
machine load. 30 iterations per tool, 0 failures, 0 leaked browser processes.
Token estimate: 1 token = 4 characters, rounded. The script is
`eval/bench-arms.mjs` and its raw output is `eval/results/bench-arms.json`.

What each arm returns:

- **flashbrowse**: MCP `browser_open` on one session, the compressed action
  tree.
- **Puppeteer** (`puppeteer-core` 26.1.0):
  `page.accessibility.snapshot({ interestingOnly: false })` as JSON.
- **Playwright** (1.65.1): `locator('body').ariaSnapshot()`. Playwright has
  removed `page.accessibility`, so the full accessibility tree is no longer
  something that arm can return.

The Puppeteer and Playwright arms wait for `domcontentloaded` and then 500 ms,
which is why they can answer a page that is still rendering.

### Agent loop (the real workload: one browser, N pages)

| | min | median | p95 | max | agent payload |
|---|---|---|---|---|---|
| **flashbrowse** | 460 ms | 570 ms | 625 ms | 1135 ms | **649 tokens** |
| Puppeteer | 534 ms | 554 ms | 597 ms | 650 ms | 16697 tokens |
| Playwright | 562 ms | 574 ms | 613 ms | 647 ms | 1341 tokens |

**flashbrowse uses 25.7x fewer tokens than Puppeteer and 2.1x fewer than
Playwright, and its open takes about as long as theirs** (median 570 ms against
554 ms and 574 ms). The payload is the 30th open of one session: action ids keep
growing across documents, so the first open of a session is smaller, 617 tokens.

### Cold open (a fresh browser per page)

| | min | median | p95 | tokens |
|---|---|---|---|---|
| flashbrowse | 937 ms | 1001 ms | 1114 ms | 617 |
| Puppeteer | 538 ms | 550 ms | 692 ms | 16469 |
| Playwright | 563 ms | 584 ms | 631 ms | 1341 |

Cold open is a browser-startup benchmark more than a page benchmark: everyone
pays the Chrome spawn, and flashbrowse additionally waits for the page to be
*complete* (see below).

### Real sites (tokens, observed)

| URL | flashbrowse | Puppeteer | Playwright | raw HTML |
|---|---|---|---|---|
| example.com | **262 t** | 1358 t | 262 t | 144 t |
| news.ycombinator.com | **2070 t** | 43 163 t | 9068 t | 8105 t |
| github.com | **2202 t** | 42 602 t | 3543 t | 134 781 t |

> Every payload was measured three times in a fresh browser and came back
> byte-identical each time: flashbrowse 617 tokens, Puppeteer 16 469 and
> Playwright 1341 on the local page.

### Stress suite (`cargo test --workspace`)

| Test | Result |
|---|---|
| 50k-node synthetic AXTree | **98.8%** reduction (34.4 MB -> 408 KB) |
| 20x sequential `open` | avg **234 ms**, p95 283 ms |
| 100x action storm | avg **286 ms**, p95 347 ms, zero stale IDs |
| 5x parallel sessions | 1.94 s total |
| MCP x50 tool calls | 11.5 s (~4.3/s serial) |
| Truncation guard | 20 opens each of a hydration page and three fixtures, exact tree equality on every repeat |

### Soak / load test

`scripts/soak.mjs` drives a long-running MCP session the way an agent would
(open -> act -> scroll -> markdown -> screenshot) and watches for the failure
modes that only show up after hours: memory growth, latency drift, error
creep, and leaked browsers.

```sh
cargo build --release
node scripts/soak.mjs --minutes 30 \
  --url http://localhost:8099/ --url https://example.com \
  --interval 300 --out soak-report.json
```

The 30-minute run is the local release soak. Keep the machine idle for a
representative latency comparison. It is **strictly sequential** (one tool call
at a time) so it measures flashbrowse, not machine contention. The report
contains throughput, per-tool latency percentiles, first-tenth vs last-tenth
drift, RSS of the flashbrowse process and of the browser, the orphan-browser
count, and the error list.
CI runs a 5-minute version of the same harness on every push.

**Suites.** `--suite v15` serves a local fixture page and exercises the tool
set of v1.5.0. `--suite v18` serves a local fixture page and exercises the
tools v1.8.0 added: `browser_open` with geometry and with a depth limit,
`browser_find`, `browser_locator`, `browser_act` by role and name,
`browser_verify`, `browser_mouse` (move, click, wheel, drag, tap),
`browser_cookies`, `browser_web_storage` and `browser_emulate`. The v18 suite
also checks the answers, not only the calls: a verification that reports a
failed check, a locator that is not unique, a cookie that does not read back
and a depth-limited tree that does not say what it left out are all counted
as failures. Firefox carries the viewport override but no media, offline or
touch override, so those calls are Chrome-only in the suite; asking Firefox
for them would be an error, and a soak that counts errors as failures would
then report a healthy engine as broken. The suite keeps `tap` Chrome-only as
well, so the Firefox soak keeps the call mix it was measured with; the
Firefox touch path is covered by the workspace tests.

**The drift gate is measured per tool.** The report keeps the global
first-tenth versus last-tenth p50 ratio, but the gate uses the median of the
per-tool drift ratios. A suite that mixes a few slow tools with many fast
ones has a global p50 that measures the mix of tools rather than the health
of the browser, so a change of mix reads as latency drift. Per tool, each
tool is compared against itself, and the median of those ratios is the gate
metric; the worst tool is reported next to it.

Observed 90-minute mixed soak (`5,401 s`, 7 local + public URLs):
- **Throughput:** 3,366 iterations, 13,152 tool calls (`2.435/s`), **0 errors** (`0.00%`)
- **Latency & drift:** `p50 = 255 ms`, `p95 = 1,288 ms`, `drift_ratio = 0.985` (first-tenth `259 ms` -> last-tenth `255 ms`)
- **Memory & cleanup:** `leak_gate.ok = true` (post-warmup `119,804 kB` -> `116,340 kB`, ratio `0.971`), **0** leaked Chrome processes at exit

Observed v1.3.0 settle improvements (matched Chrome 147, sequential warm opens):
- **Complex & nested pages (p95):** `a11y.html` `1,370 ms -> 445 ms` (-67.5%), `forms.html` `1,365 ms -> 454 ms` (-66.7%), `nested-depth.html` `15,194 ms -> 1,364 ms` (-91.0%)
- **Simple pages (p50 / p95):** `table.html` `499 / 551 ms -> 502 / 526 ms` (p95 -25 ms), synthetic table `506 / 564 ms -> 507 / 522 ms` (p95 -42 ms)
- **v1.3.0 release-gate 5-minute soak:** 451 tool calls (`148` iterations), **0 errors** (`0.00%`), `p50 = 257 ms`, `drift_ratio = 1.004`, steady-state RSS `+242 kB`, **0** leaked Chrome processes at exit

Observed v1.4.0 transport and action improvements (sequential 15-iteration release benchmark):
- **Cold open (`p50 / p95`):** `1,183.7 / 1,285.7 ms -> 835.2 / 908.0 ms` (p95 -29.4%)
- **Warm open (`p50 / p95`):** `455.8 / 522.8 ms -> 427.2 / 435.2 ms` (p95 -16.8%)
- **Warm action (`p50 / p95`):** `414.0 / 445.2 ms -> 60.7 / 63.3 ms` (p95 -85.8%)
- **v1.4.0 release-gate 5-minute soak:** 512 tool calls (`168` iterations), **0 errors** (`0.00%`), `p50 = 33 ms`, `p95 = 1,395 ms`, `drift_ratio = 1.065`, steady-state RSS `+200 kB`, **0** leaked Chrome processes at exit
- **v1.5.0 development 5-minute mixed-page soak** ([report](../eval/results/soak-v1.5.0-panic-hardening-smoke.json)): 863 calls across a local fixture and `example.com`, **0 errors**, `p50 = 39 ms`, `p95 = 1,356 ms`, `max = 1,436 ms`, `drift_ratio = 0.975`, leak gate passed (ratio `1.009`), and **0** Chrome processes remained at exit.
- **v1.5.0 development 5-minute all-tool soak** (`--suite v15`, all 18 tools, [report](../eval/results/soak-v1.5.0-panic-hardening-v15.json)): 923 calls on a local fixture, **0 errors**, `p50 = 32 ms`, `p95 = 1,344 ms`, `max = 1,640 ms`, `drift_ratio = 0.939`, leak gate passed (ratio `1.005`), and **0** Chrome processes remained at exit.
- **v1.5.0 development 45-minute mixed-page soak** ([report](../eval/results/soak-v1.5.0-panic-hardening-heavy.json)): 7,522 calls across a local fixture and `example.com`, **0 errors**, `p50 = 40 ms`, `p95 = 1,358 ms`, `max = 2,267 ms`, `drift_ratio = 1.077`, leak gate passed (ratio `0.991`), and **0** Chrome processes remained at exit.
- **Initial v1.5.0 build, 5-minute all-tool smoke** ([report](../eval/results/soak-v1.5.0-final-smoke.json)): 923 calls, **0 errors**, `p50 = 32 ms`, `p95 = 1,345 ms`, `max = 1,715 ms`, `drift_ratio = 0.97`, flashbrowse RSS growth `+148 kB`, and **0** Chrome processes at exit.
- **Three earlier development smoke runs** ([v1.5.0 mixed](../eval/results/soak-v1.5.0-smoke.json), [v1.5.0 all-tool](../eval/results/soak-v1.5.0-v15.json), [2026-11-23 mixed](../eval/results/soak-smoke.json)): 460 calls (5 minutes, **0 errors**, `p50 = 47 ms`, `p95 = 1,506 ms`, `drift_ratio = 0.87`), 1,811 calls (10 minutes, **0 errors**, `p50 = 33 ms`, `p95 = 1,358 ms`, `max = 2,522 ms`, `drift_ratio = 0.971`) and 674 calls (5 minutes, **0 errors**, `p50 = 254 ms`, `p95 = 1,361 ms`, `drift_ratio = 0.996`). These three predate the binary-provenance fields, so they name no executable and no browser version; they are development observations, not release evidence.

Historical v1.6.0 render-fidelity measurements (run notes identify Chrome 147,
a local fixture and `example.com`). The reports named `final` are records
associated with the published v1.6.0 build that was later withdrawn;
`pre-fontfix` names earlier measurements from before font recovery. The soak
reports do not include a source revision, binary checksum, host identity, or
browser version, so those names cannot independently prove which exact
executable produced each result. These are historical observations, not release
evidence for the corrected source.

- **Withdrawn-build 60-minute soak** ([report](../eval/results/soak-v1.6.0-final-60min.json)): 10,131 calls (`2,854` iterations, `2.813 calls/s`), **0 errors** (`0.00%`), `p50 = 42 ms`, `p95 = 1,362 ms`, `max = 2,279 ms`, `drift_ratio = 1.049` (first-tenth `41 ms` -> last-tenth `43 ms`), leak gate passed (steady-state `15,096 kB` -> `15,164 kB`, ratio `1.005`, trend `+108 kB/h`, `r2 = 0.047` over an `885 s` window, projected `15,272 kB` against a `22,644 kB` limit), and **0** Chrome processes at exit. Post-warmup RSS stayed inside a `912 kB` band (`14,948` to `15,860 kB`); total growth (`+68 kB`) is an order of magnitude inside that jitter, so the fit is noise rather than accumulation.
- **Withdrawn-build 10-minute soak** ([report](../eval/results/soak-v1.6.0-final-10min.json)): 1,753 calls (`494` iterations, `2.914 calls/s`), **0 errors** (`0.00%`), `p50 = 39 ms`, `p95 = 1,351 ms`, `max = 1,418 ms`, `drift_ratio = 0.975`, leak gate passed (steady-state `15,400 kB` -> `15,508 kB`, ratio `1.007`, trend `+1,165 kB/h`). The trend estimate is unreliable at this duration: the fit window is only `135 s`, so it can capture run-to-run RSS noise. The ratio gate is the meaningful signal here.
- **Earlier build, 30-minute soak** ([report](../eval/results/soak-v1.6.0-pre-fontfix-30min.json)): 5,197 calls (`1,464` iterations, `2.885 calls/s`), **0 errors** (`0.00%`), `p50 = 39 ms`, `p95 = 1,352 ms`, `max = 1,450 ms`, `drift_ratio = 0.951` (first-tenth `41 ms` -> last-tenth `39 ms`), leak gate passed (steady-state `15,460 kB` -> `15,200 kB`, ratio `0.983`, trend `-455 kB/h`), and **0** Chrome processes at exit.
- **Earlier build, 5-minute smoke** ([report](../eval/results/soak-v1.6.0-pre-fontfix-smoke.json)): 866 calls (`244` iterations), **0 errors** (`0.00%`), `p50 = 39 ms`, `p95 = 1,351 ms`, `max = 1,430 ms`, `drift_ratio = 1.000`, leak gate passed, and **0** Chrome processes at exit.
- **Earlier build, 60-minute soak** ([report](../eval/results/soak-v1.6.0-pre-fontfix-60min.json)): 10,500 calls (`2,958` iterations, `2.916 calls/s`), **0 errors** (`0.00%`), `p50 = 39 ms`, `p95 = 1,351 ms`, `max = 1,438 ms`, `drift_ratio = 1.000`, leak gate passed (steady-state `15,384 kB` -> `15,428 kB`, ratio `1.003`, trend `+131 kB/h`, `r2 = 0.104`), and **0** Chrome processes at exit.

Why the historical soak trend is quoted from the 60-minute runs: the 10-minute
report fits its slope over a `135 s` window, while the 60-minute report uses an
`885 s` window. The longer window is the more useful estimate; the two 60-minute
reports have different observed source snapshots by filename and agree within
`23 kB/h`, below the `1.5x` projection threshold. The report data do not prove
their executable identities.
- **Warm open, matched pages** ([report](../eval/results/settle-v1.6.0.json)): 15 fixtures x 30 opens (`450` opens, `379 s`), **0 errors**, overall `p50 = 487 ms`, **no unstable pages**, and `distinct_hashes = 1` on every page (byte-identical trees across all 30 opens). Its source-tree hash differs from the current checkout, so it is historical evidence only.
- **Fidelity, local fixture and `example.com`** ([report](../eval/results/fidelity-v1.6.0.json)): **0** missing visible text on both pages, tree reduction `93.2%` (75.3 KB -> 5.1 KB, 35 static-text nodes) and `90.4%` (11.5 KB -> 1.1 KB).

Run notes for the soaks, warm-open run, and fidelity check describe a desktop
session with background services active, unlike the earlier sequential
benchmark. They describe load as quiet at the start, but the machine was not
dedicated. The JSON reports do not preserve host or load metadata, so treat
their latency numbers as indicative rather than matched to the idle-machine
baseline.

### Corrected-source local verification

The strict workspace test run on 2026-11-29 passed with `256` tests, `0`
failures, and `1` intentionally ignored CDP documentation example. The v1.6.1
fixes add `18` tests, for `274` total: the `select` tests assert the option's
value instead of trusting a success code, the compressor tests lock that a
duplicate `nodeId` on layout noise no longer drops every action ID, and a CLI
test locks that `dump --format axtree` is flat and `axtree-nested` is indented.
The bug shipped because `select` had no test at all: its two defects made the
action fail with `-32602 Invalid parameters` on every page, which any test would
have caught. It used managed Chrome on Linux, with no environment skip lines.
Formatting and Clippy also passed on the corrected source. Native macOS and
Windows CI were not run; this local result does not establish those platform
results.

The corrected-source Linux reliability soak ([report](../eval/results/soak-v1.6.0-corrected-30min.json)) ran for `1,810 s` and completed `200` iterations with `5,249` calls, **0 errors**, `p50 = 35 ms`, `p95 = 1,387 ms`, `max = 5,337 ms`, and `drift_ratio = 0.971`. The flashbrowse steady-state RSS check passed at `9,952` to `9,944 kB`. The run took place on a loaded desktop, so its latency is not an idle-machine benchmark. Run notes identify Manjaro `7.3.4-3-MANJARO`, an i7-7700K with 8 CPUs and 31 GiB RAM, and Chrome for Testing `158.0.8127.36`; load varied and was often high. The executable SHA-256 was `fdef5c986c9ed4722eecd86b84b85d5cd2166f253dc4fb7f1a2222be711443f2`.

It used the `v15` suite, which serves an internal localhost fixture and ignores
the report's default URL list; the report `urls` field records those defaults,
not the pages used. The suite calls all 18 browser tools and requests a PDF
every 20 iterations, but does not validate the PDF bytes. The report's
`chrome_processes_end = 1` value matched launcher shell arguments; an
independent process scan and post-soak `flashbrowse doctor` both found zero
browser processes.

### What is blocked, and why

Measured byte shares of a real page load (Chrome `Network.loadingFinished`):

| resource | share | blocked? | why |
|---|---|---|---|
| JS | 9-55% | **no** | it hydrates the page we read - blocking it breaks everything |
| images | 17-42% | **yes** | useless to an LLM agent, and the AX tree keeps the `alt` text either way |
| fonts | 2-12% | **yes** | no rendering for us |
| trackers | ~5% | **yes** | noise + latency |
| CSS | **1-3%** (18% on HN) | **no** | see below |

**`full-render` policy:** tracker URLs stay blocked; images and fonts load
for faithful screenshots while the compressed AX tree stays the same size as
agent-default.

**Why CSS is not blocked:** `display:none` / `visibility:hidden` elements are
excluded from the accessibility tree *because of CSS*. Measured on a local page:
with CSS blocked, `SECRET HIDDEN CONTENT` (a `display:none` div) appears in the
tree - content the user cannot see would be exposed to the agent, and the agent
could click invisible elements. For 1-3% of bytes that is a bad trade.

**Why images are blocked:** a blocked image still exposes its `alt` text as the
accessible name (verified against Chromium 147), so the AX tree is unchanged -
the page is just 20-40% lighter. `browser_screenshot` lifts the block for the
capture so pixels are still real.

### Why flashbrowse waits (and stays complete)

The Puppeteer and Playwright arms above snapshot after `domcontentloaded` plus
500 ms, which can catch a half-rendered page - measured on Hacker News, a
`domcontentloaded` snapshot yields **65 tokens instead of 1770**.

flashbrowse waits for a stable accessibility tree before returning it:

1. cheap poll (one `Runtime.evaluate`) every 100 ms - `readyState`, DOM size,
   `innerText` length;
2. the DOM must be quiet (250 ms for a provably static page or a large tree,
   600 ms after observed changes, and 1200 ms for a small page that may still
   hydrate);
3. the browser must report `readyState == "complete"` or the network must be
   idle;
4. the AX tree must not be obviously empty while the DOM has content
   (Chromium fills the AX tree ~400 ms after the DOM is final);
5. the AX content fingerprint must match the previous sample.

The settle loop allows up to 15 seconds. If it cannot verify a stable,
non-empty tree by then, `browser_open` returns an error and invalidates stale
action IDs instead of returning its latest partial snapshot. The repeatability
test checks exact tree equality across 20 opens of a hydration page and three
fixtures. That result applies to those test pages, not to every dynamic site.

### What is measured vs not measured

Fidelity and pilot task checks live in [`EVAL.md`](../EVAL.md) (dev-only harness
under [`eval/`](../eval/)):
- **Fidelity oracle:** the current test corpus contains 14 local fixture pages.
  A 17-URL development sweep (14 fixtures and 3 public pages) reported 0 failed
  pages and 0 missing strings, with 90.1% to 98.5% byte reduction versus raw
  AXTree JSON ([report](../eval/results/fidelity-v1.5.0-panic-hardening.json)).
- **Pilot task eval:** the recorded `v1.6.1` Arm A and Arm E results are in
  [`EVAL.md`](../EVAL.md). Historical CLI dump-arm task scores have been
  withdrawn because their action IDs came from a separate browser session.

There is no WebArena, Mind2Web or WebVoyager run in this repo yet, so broad
external benchmark claims are not made.

### Firefox BiDi evidence

Firefox is selected with `--engine firefox` or `FLASHBROWSE_ENGINE=firefox`.
CI provisions Firefox 161.0 for integration tests, which checks compatibility
for the tested flows. It is not a performance or live-site accuracy benchmark.
Earlier numeric Chrome versus Firefox comparisons were withdrawn because their
per-engine reports and exact binary provenance were not retained. The paired
v1.7.0 runs below do retain both, so their per-tool latency is reported here.
It is still not a matched performance comparison: the two runs completed
different iteration counts against the same `v15` fixture suite.

#### v1.7.0 release reliability soaks

These two reports were produced on 2026-12-04 (`startedAt`
2026-12-04T09:05:28Z for Chrome and 2026-12-04T09:35:37Z for Firefox): the
30-minute `v15` fixture soak ran sequentially for each engine against the
published `flashbrowse 1.7.0` release binary
(`0572ffc45e099242adb8707e5cfb76de55c89251cd3adf39552d049a78711685`). The two
runs did not overlap (Firefox started after the Chrome run ended), and nothing
else was started while either was running. These are reliability checks, not a
matched performance benchmark. The `v15` suite hosted its own local fixture
server and exercised the tool surface; the JSON `urls` field retains an unused
default `https://example.com` value and does not mean that page was visited.

What the retained reports prove: binary path, version and SHA-256, suite name,
browser version, host, load averages at start and end, start time, duration,
call and error counts, latency percentiles and drift, RSS, and the
managed-process count at exit. Every value in the table below comes from the
JSON, including the browser and host columns. The recorded SHA-256 is the
published release asset, and the reports are committed in `83c44ca`, so they
are reproducible from a commit.

What they do not prove: they are reliability evidence from a working desktop,
not an idle-machine benchmark. The recorded load averages were 2.73 / 9.93 /
11.63 at Chrome start, falling to 2.16 / 2.16 / 3.76 at its end, and 2.23 / 2.17
/ 3.75 at Firefox start, rising to 2.63 / 2.72 / 2.51 at its end. The Chrome run
therefore started on a loaded machine, with a 15-minute average of 11.63, and
quieted down; the Firefox run stayed between 2.2 and 2.7 throughout. Both runs
finished on an 8-CPU host and recorded 0 errors. They also do not establish
live-site accuracy, cross-platform behavior, or a matched performance comparison
between the two engines.

Both reports record `managed_browser_processes_end: 0`, and an independent
process scan after each run found no remaining flashbrowse-managed browser.

| Engine | Browser | Duration | Calls | Errors | Latency drift gate | flashbrowse memory gate | Managed processes at exit | Report |
|---|---|---:|---:|---:|---:|---:|---:|---|
| Chrome | Google Chrome 147.0.7727.116 | 1,806 s | 5,469 | 0 | 1.063x | 1.013x, pass (+138 kB) | 0 | [`soak-v1.7.0-chrome.json`](../eval/results/soak-v1.7.0-chrome.json) |
| Firefox | Mozilla Firefox 161.0 | 1,806 s | 8,049 | 0 | 1.061x | 1.028x, pass (+306 kB) | 0 | [`soak-v1.7.0-firefox.json`](../eval/results/soak-v1.7.0-firefox.json) |

Overall latency across every tool: Chrome p50 33 ms, p95 1,367 ms, max 1,782 ms;
Firefox p50 48 ms, p95 1,386 ms, max 3,113 ms. flashbrowse's own RSS moved from
10,164 kB to 10,732 kB on Chrome and from 10,692 kB to 11,372 kB on Firefox.

Memory observations: both runs passed the flashbrowse leak gate. Chrome ended at
1.013x of its steady-state baseline (+138 kB) with a +415 kB/h slope
(`trend_r2` 0.662), projecting 11,129 kB after one hour against a 10,576 kB
baseline. Firefox ended at 1.028x (+306 kB) with a +900 kB/h slope
(`trend_r2` 0.845), projecting 12,272 kB against an 11,066 kB baseline. Neither
run failed the trend gate: Chrome's `r2` of 0.662 is below the 0.8 the gate
needs before a slope counts as a trend, and Firefox's `r2` of 0.845 is above it,
so its +900 kB/h slope does count, but its projection of 12,272 kB is far under
the 1.5x threshold of 16,599 kB. The Firefox slope is the one to watch on a
longer run even though the gate passes. The gate evaluates a 437 second window,
so a slope on its own is not a leak verdict. Separately, the managed Firefox
process grew from 497,916 kB to 738,324 kB across the run, while the managed
Chrome process fell from 1,309,460 kB to 1,260,732 kB. Browser RSS is recorded
but does not gate the soak.

The report process counts use argv matches for managed profile names. See the
JSON reports for the full timelines, RSS, and error details.

The current `scripts/soak.mjs` records managed browser RSS and process counts by
matching process arguments for flashbrowse-managed profile names. The JSON
fields retain `chrome` in their names, but the match also includes Firefox.
The orphan-process count is informational and does not fail the soak, so check
process cleanup separately before using it as a release gate. An earlier session
did leave one behind: a flashbrowse-managed headless Firefox
(`--profile /tmp/flashbrowse-ff-413774-efc880dacd1b0f62`) was found alive for
2.84 hours, reparented to `systemd --user` with no owning flashbrowse process.
Neither run recorded above produced it, but it is a real process-cleanup
observation worth tracking.

#### Marks and `select` feature soak

The release soaks above drive the `v15` suite, which never asks for a marked
screenshot or a combobox selection, so they prove the engine survives and say
nothing about those two paths. A separate sustained test covers them: every round
opens the marks fixture, takes a marked capture, opens the combobox fixture and
selects an option, then asserts the mark count did not drift, the selection
landed, the last tenth of the rounds is not three times slower than the first
tenth, and no browser context leaked.

Measured on 2026-12-03 at 200 rounds per engine, run one after the other, on an
earlier build that is not the published 1.7.0 release binary, so this table is
not release evidence for the published binary:

| Engine | Rounds | Wall clock | Marks per capture | Contexts leaked |
|---|---:|---:|---:|---:|
| Chrome | 200 | 494 s | 1, stable | 0 |
| Firefox | 200 | 500 s | 1, stable | 0 |

The round count comes from `FLASHBROWSE_FEATURE_SOAK_ITERATIONS`; the default of
25 keeps the normal suite quick. This is a correctness and degradation check, not
a benchmark, and it is not part of the release soak gate.

#### Per-engine `browser_open` latency

Both soak reports record per-tool latency. For `browser_open`, the tool the two
engines share most directly:

| Engine | Calls | p50 | p95 | max |
|---|---:|---:|---:|---:|
| Chrome | 449 | 1,355 ms | 1,446 ms | 1,782 ms |
| Firefox | 661 | 1,396 ms | 1,506 ms | 3,113 ms |

The two p50 values are 41 ms apart. The soak drives one long-lived MCP session
and `browser_open` reuses a connected session rather than launching a browser,
so this measures navigation and settle, not startup. Firefox's higher `max` is
consistent with a session relaunch during that run.

This does not mean the two engines cost the same to start. A CLI
`flashbrowse open` launches a fresh browser on every call, and Firefox startup
is slower there. Measured ad hoc on 2026-12-03 against `https://example.com`, a
cold CLI open took about 1.84 s on Chrome and about 3.22 s on Firefox, while
attaching to an already-running Firefox took about 1.83 s. Those ad hoc figures
are not retained as repo artifacts and are not release evidence; they are here
only to show where the difference lives. Re-measure for your own host before
quoting them.

Known limits of the text tree:

- **Nesting is approximate.** Output is indented by semantic depth up to 128
  levels. This suggests containment, but does not provide exact DOM ancestry
  or geometry.
- **No geometry in the text tree.** The tree itself carries no bounding boxes
  or coordinates. `browser_screenshot` returns pixels on the same session, and
  `browser_screenshot {marks: true}` returns those pixels with a numbered tag
  drawn on every action ID that intersects the capture plus a text list of the
  marks, so a vision model can look and act by number. The tags are composited
  after capture and the tree is unchanged. The text tree still has no
  coordinates.
- **Spatial and visual tasks are out of scope** for the text tree: canvas,
  charts, color, drag distance, map clicks.
- **Truncation.** Names longer than 120 characters and extras longer than 80
  are elided with an ellipsis.
- **Repeated identical text may appear once** because layout containers are
  folded. The text survives; the count of duplicates does not.
- **Images without alt text contribute nothing**, because they have no
  accessible name.

Task-level numbers (when they exist) live in [`EVAL.md`](../EVAL.md). The
dev-only harness is under [`eval/`](../eval/).

`dump --format raw` prints the uncompressed CDP AX tree, which is the ground
truth the compressor is measured against.

`dump --format fidelity` prints the raw AX nodes and rendered tree from the
same accepted open. It supports fidelity diagnostics on pages whose text can
change between navigations.

### Where the rivals still win

- Cross-browser performance comparisons (Firefox/WebKit), trace viewer, visual regression tooling.
- Pixel-perfect rendering, WebGL, extensions - flashbrowse is an agent layer
  on top of Chrome, not a replacement for it.
- A one-off snapshot where a partially rendered page is acceptable.

## v1.7.2 release evidence

**Matched comparison against v1.5.0 on Chrome.** Two 5-minute soaks, one
after the other, on an idle host, same suite and same pages (a local fixture
page and `example.com`, 200 ms interval, default mode). Both binaries are
identified by their SHA-256:

| binary | sha256 |
|---|---|
| flashbrowse 1.7.2 (release build of the tagged source) | `72db2f1b3251572b26b721c2c6eeb6cd6b555b9967e815348c969be1fbc0d325` |
| flashbrowse 1.5.0 (published release asset) | `5a17a7f91a20644529707e8e1997a2f53c916fdb72b072efd588f6be66c101a3` |

| measure | 1.7.2 | 1.5.0 |
|---|---|---|
| `browser_open` p50 | 769 ms | 1351 ms |
| `browser_act` p50 | 52 ms | 47 ms |
| `browser_extract_markdown` p50 | 10 ms | 2 ms |
| markdown tokens per call | 1102 | 231 |
| `browser_screenshot` p50 | 241 ms | 212 ms |
| overall p50 / p95 | 53 ms / 1392 ms | 47 ms / 1382 ms |
| tool calls | 792 | 816 |
| errors | 0 | 0 |
| drift ratio | 0.922x | 0.865x |
| steady flashbrowse RSS | 16,800 kB | 15,380 kB |
| RSS growth over the run | +128 kB | +88 kB |

The markdown numbers are the accuracy fix, not a regression. On the soak
fixture page v1.5.0 carried 110 words of the page and v1.7.2 carries 685,
reporting `645/645` words of the page text at 100 percent coverage: the old
extractor dropped most of the visible text, and the current one pays 8 ms
and some tokens for carrying it.

Caveat: one 5-minute run per configuration, so the few-millisecond
differences (`browser_act`, `browser_screenshot`) sit inside run-to-run
noise, while the open latency and the markdown token difference are far
outside it. These two runs are not retained as repo artifacts.

**Release-gate soaks (30 minutes each, `--suite v15`, sequential, one engine
at a time).** Chrome: 5,429 tool calls (207 iterations, 3.011 calls/s), **0
errors**, `p50 = 33 ms`, `p95 = 1,350 ms`, `max = 1,660 ms`, `drift_ratio =
1.000` (first-tenth `p50 33 ms` -> last-tenth `p50 33 ms`), leak gate passed
(steady-state `10,180 kB` -> `10,036 kB`, ratio `0.986`, trend `-379 kB/h`,
the process ended smaller than its steady state), Google Chrome 147.0.7727.116
serving the calls ([report](../eval/results/soak-v1.7.2-chrome.json)).
Firefox: 8,259 tool calls (315 iterations, 4.580 calls/s), **0 errors**,
`p50 = 45 ms`, `p95 = 1,379 ms`, `max = 3,395 ms`, `drift_ratio = 0.894`
(first-tenth `p50 47 ms` -> last-tenth `p50 42 ms`, so the run got faster),
leak gate passed (steady-state `11,256 kB` -> `11,444 kB`, ratio `1.017`,
growth `+188 kB`, trend `+595 kB/h` with `r2 = 0.785` and a one-hour
projection of `12,039 kB`, well under the `1.5x` gate), Mozilla Firefox
161.0 serving the calls ([report](../eval/results/soak-v1.7.2-firefox.json)).
The Firefox managed-browser RSS grew from `3,506,000 kB` to `4,267,580 kB`
over the run; that is the browser process tree, not flashbrowse, and the soak
report records it as informational.

**Firefox.** v1.5.0 has no Firefox engine at all: its CLI has no `--engine`
flag and its source has no `FLASHBROWSE_ENGINE`, so there is no older build
to compare a Firefox run against. Firefox arrived in v1.7.0.

## v1.8.0 release evidence

**Release-gate soaks (30 minutes each, `--suite v18`, sequential, one engine
at a time).** The v18 suite drives the tools v1.8.0 added and checks their
answers, not only their exit codes: a verification that
reports a failed check, a locator that is not unique, a cookie that does not
read back, and a depth-limited tree that does not say what it left out are
counted as failures.

Chrome: 16,544 tool calls (517 iterations, 9.184 calls/s), **0 errors**,
`p50 = 2 ms`, `p95 = 1,347 ms`, `max = 1,762 ms`, per-tool drift median `1.000x` (worst tool
`browser_act`, the gate metric), leak gate passed (steady-state `11,996 kB` ->
`11,896 kB`, ratio `0.992`, growth `-100 kB`, trend `-207 kB/h` with `r2 =
0.318` after a 60 s warm-up), Google Chrome 147.0.7727.116 serving the calls
([report](../eval/results/soak-v1.8.0-chrome.json)). The load average went
from 2.67 / 3.70 / 5.89 to 5.77 / 4.98 / 4.44 over the run.

Per-tool latency in that run (Chrome 147, `v18` suite, sequential):

| tool | calls | p50 | p95 |
|---|---|---|---|
| `browser_emulate` | 3,619 | 2 ms | 7 ms |
| `browser_web_storage` | 3,102 | 1 ms | 2 ms |
| `browser_verify` | 2,068 | 5 ms | 15 ms |
| `browser_mouse` | 2,068 | 43 ms | 170 ms |
| `browser_cookies` | 2,068 | 1 ms | 2 ms |
| `browser_open` | 1,034 | 1,354 ms | 1,387 ms |
| `browser_find` | 1,034 | 0 ms | 1 ms |
| `browser_act` | 1,034 | 63 ms | 81 ms |
| `browser_locator` | 517 | 1 ms | 4 ms |

The open dominates the wall clock because the suite opens the fixture page
once per iteration and every tool after it works on the page that is already
open. The new tools are cheap: a tree search, a locator, a verification, a
cookie read and a storage read are all single-digit milliseconds.

Firefox: 12,425 tool calls (497 iterations, 6.898 calls/s), **0 errors**,
`p50 = 3 ms`, `p95 = 1,382 ms`, `max = 3,332 ms`, per-tool drift median
`0.993x` (worst tool `browser_locator`, the gate metric), leak gate passed
(steady-state `11,294 kB` -> `9,620 kB`, ratio `0.852`, growth `-1,674 kB`,
trend `-2,622 kB/h` with `r2 = 0.188` after a 60 s warm-up), Mozilla Firefox
161.0 serving the calls ([report](../eval/results/soak-v1.8.0-firefox.json)).
The Firefox managed-browser RSS fell from `695,300 kB` to `510,420 kB` over
the run; that is the browser process tree, not flashbrowse, and the soak
report records it as informational.

Per-tool latency in the Firefox run (`v18` suite, sequential):

| tool | calls | p50 | p95 |
|---|---|---|---|
| `browser_open` | 994 | 1,389 ms | 1,452 ms |
| `browser_act` | 497 | 81 ms | 116 ms |
| `browser_mouse` | 1,988 | 43 ms | 229 ms |
| `browser_verify` | 1,491 | 10 ms | 27 ms |
| `browser_emulate` | 994 | 19 ms | 24 ms |
| `browser_locator` | 497 | 2 ms | 5 ms |
| `browser_cookies` | 1,988 | 1 ms | 2 ms |
| `browser_web_storage` | 2,982 | 1 ms | 3 ms |
| `browser_find` | 994 | 0 ms | 1 ms |

Neither 30-minute run was on an idle machine. The Chrome run started at a
load average of 2.67 / 3.70 / 5.89 and ended at 5.77 / 4.98 / 4.44. The
Firefox run started at 2.29 / 14.27 / 24.04 and ended at 2.49 / 2.84 / 5.77,
so its load was flat over the run itself. The error count, the drift gate and
the leak gate do not depend on the load, but the latencies above are
indicative rather than idle-machine measurements.

Firefox calls fewer tools per iteration (the media, offline and touch calls
are Chrome-only), which is why its call count is lower at the same duration.
The `browser_verify` numbers are the honest cost of a check that re-reads the
page: it is the one tool whose work grows with the page rather than with the
tree it was given.

**CI-style 5-minute soak** (the default suite, `example.com`, 200 ms
interval): 527 tool calls (173 iterations, 1.752 calls/s), **0 errors**, `p50 =
46 ms`, `p95 = 1,373 ms`, `max = 1,779 ms`, per-tool drift median `1.00x` (worst
tool `browser_act`), leak gate passed (steady-state
`12,082 kB` -> `12,204 kB`, ratio `1.01`), and **0** managed browser process
lines still present at exit (informational, as the report states)
([report](../eval/results/soak-v1.8.0-smoke.json)).

**What this evidence does not say.** A soak measures repeated tool behavior
on a local fixture. It does not establish live-site accuracy, feature parity
between the two engines, or that every page renders the same way in a real
browser. The Firefox run carries the viewport override but no media, offline
or touch override, and it cannot deliver a touch event, so the suite keeps
those calls Chrome-only.

## v1.9.0 to v1.11.0 release evidence

Eight 30-minute release soaks ran between 2026-12-12 and 2026-12-13 against
the `--suite v18` fixture, one browser at a time and one soak after another.
Both reports of a release come from the same binary, which is named by the
SHA-256 each report records and which the run prints before and after itself.
Every leg recorded `0` errors. All eight ran on the same host (`linux`
`6.1.158+`, x64, AMD EPYC, 4 CPUs, 15.6 GiB) and each report records its start
and end load averages; the four Chrome legs started at a one-minute load
average between `2.7` and `3.5`, the four Firefox legs below `1`. These are
reliability runs from a working host, not idle-machine benchmarks. The `v18`
suite serves its own local fixture, so the `urls` field's default
`https://example.com` is not a page any of these runs visited.

The gate metric is the median of the per-tool drift ratios. The report also
keeps the global first-tenth to last-tenth p50 ratio, which moves by a
millisecond or two on a 2 to 3 ms p50 and is data rather than a verdict.

### v1.9.0

| Engine | Browser | Duration | Iterations | Calls | Errors | Per-tool drift gate | flashbrowse memory gate | Processes at exit | Report |
|---|---|---:|---:|---:|---:|---:|---|---:|---|
| Chrome | Google Chrome 159.0.8154.58 | 1,801 s | 511 | 16,352 (9.078/s) | 0 | 1.000x (worst `browser_act` 1.015x) | 1.031x, pass (+264 kB) | 0 | [`soak-v1.9.0-chrome.json`](../eval/results/soak-v1.9.0-chrome.json) |
| Firefox | Mozilla Firefox 162.0 | 1,803 s | 488 | 12,200 (6.765/s) | 0 | 1.000x (worst `browser_locator` 1.000x) | 1.003x, pass (+30 kB) | 0 | [`soak-v1.9.0-firefox.json`](../eval/results/soak-v1.9.0-firefox.json) |

Overall latency: Chrome `p50 = 2 ms`, `p95 = 1,357 ms`, `max = 1,738 ms`;
Firefox `p50 = 3 ms`, `p95 = 1,404 ms`, `max = 2,995 ms`. flashbrowse RSS moved
from `8,640` to `8,904 kB` on Chrome and from `8,596` to `9,192 kB` on Firefox.
The managed browser process fell from `1,507,000` to `1,312,528 kB` on Chrome and
from `536,996` to `457,724 kB` on Firefox; browser RSS is recorded and does not
gate the soak. Both binaries were
`cb5ef38d0e8e23b565d16f232511c9c902aa9291ba5ab3c391b23eefe46e7ab9`.

### v1.9.1

| Engine | Browser | Duration | Iterations | Calls | Errors | Per-tool drift gate | flashbrowse memory gate | Processes at exit | Report |
|---|---|---:|---:|---:|---:|---:|---|---:|---|
| Chrome | Google Chrome 159.0.8154.58 | 1,803 s | 515 | 16,480 (9.141/s) | 0 | 1.000x (worst `browser_emulate` 1.500x) | 1.000x, pass (0 kB) | 0 | [`soak-v1.9.1-chrome.json`](../eval/results/soak-v1.9.1-chrome.json) |
| Firefox | Mozilla Firefox 162.0 | 1,802 s | 491 | 12,275 (6.811/s) | 0 | 1.000x (worst `browser_open` 1.000x) | 1.011x, pass (+104 kB) | 0 | [`soak-v1.9.1-firefox.json`](../eval/results/soak-v1.9.1-firefox.json) |

Overall latency: Chrome `p50 = 2 ms`, `p95 = 1,359 ms`, `max = 1,764 ms`;
Firefox `p50 = 2 ms`, `p95 = 1,406 ms`, `max = 3,263 ms`. flashbrowse RSS moved
from `7,888` to `8,656 kB` on Chrome and from `8,380` to `9,412 kB` on Firefox.
The managed browser process fell from `1,500,808` to `1,299,720 kB` on Chrome and
from `534,140` to `451,804 kB` on Firefox. Both binaries were
`786f10eec7d84500d8f3bf365e381b1c7f28cfd3e1c9c19683acca331c8cffca`.

The `browser_emulate` ratio of `1.500x` is a move from 2 ms to 3 ms in one
tool; the gate metric over all eight tools is `1.000x`.

### v1.10.0

| Engine | Browser | Duration | Iterations | Calls | Errors | Per-tool drift gate | flashbrowse memory gate | Processes at exit | Report |
|---|---|---:|---:|---:|---:|---:|---|---:|---|
| Chrome | Google Chrome 159.0.8154.58 | 1,801 s | 515 | 16,480 (9.148/s) | 0 | 0.998x (worst `browser_locator` 1.000x) | 1.000x, pass (0 kB) | 0 | [`soak-v1.10.0-chrome.json`](../eval/results/soak-v1.10.0-chrome.json) |
| Firefox | Mozilla Firefox 162.0 | 1,802 s | 491 | 12,275 (6.814/s) | 0 | 1.000x (worst `browser_locator` 1.000x) | 1.005x, pass (+48 kB) | 0 | [`soak-v1.10.0-firefox.json`](../eval/results/soak-v1.10.0-firefox.json) |

Overall latency: Chrome `p50 = 2 ms`, `p95 = 1,357 ms`, `max = 1,711 ms`;
Firefox `p50 = 2 ms`, `p95 = 1,406 ms`, `max = 3,346 ms`. flashbrowse RSS moved
from `8,076` to `8,684 kB` on Chrome and from `8,776` to `9,524 kB` on Firefox.
The managed browser process fell from `1,505,960` to `1,305,260 kB` on Chrome and
from `537,484` to `458,264 kB` on Firefox. Both binaries were
`7aeca0eecf33899f6a3e95e7d9dfe1f02b6ef9ec013aa1cf67acb3fabb6aa26b`.

### v1.11.0

| Engine | Browser | Duration | Iterations | Calls | Errors | Per-tool drift gate | flashbrowse memory gate | Processes at exit | Report |
|---|---|---:|---:|---:|---:|---:|---|---:|---|
| Chrome | Google Chrome 159.0.8154.58 | 1,802 s | 518 | 16,576 (9.199/s) | 0 | 0.992x (worst `browser_locator` 1.000x) | 1.027x, pass (+236 kB) | 1 | [`soak-v1.11.0-chrome.json`](../eval/results/soak-v1.11.0-chrome.json) |
| Firefox | Mozilla Firefox 162.0 | 1,802 s | 493 | 12,325 (6.840/s) | 0 | 1.000x (worst `browser_locator` 1.000x) | 1.020x, pass (+196 kB) | 1 | [`soak-v1.11.0-firefox.json`](../eval/results/soak-v1.11.0-firefox.json) |

Overall latency: Chrome `p50 = 2 ms`, `p95 = 1,356 ms`, `max = 1,741 ms`;
Firefox `p50 = 3 ms`, `p95 = 1,405 ms`, `max = 3,029 ms`. flashbrowse RSS moved
from `8,272` to `9,072 kB` on Chrome and from `8,736` to `9,940 kB` on Firefox.
The managed browser process fell from `1,877,072` to `1,683,512 kB` on Chrome and
from `910,084` to `832,308 kB` on Firefox. Both binaries were
`aa712c0d3e3f3af428ca99bed9cd4d8045e24fb61cfdd2258199dd85c4effe40`.

Both v1.11.0 reports record `managed_browser_processes_end: 1`. That count
matches process arguments for managed profile names and the soak reports it as
informational; it does not fail the run, and the six earlier reports in this
section record `0`. Neither v1.11.0 leg failed the trend gate: Chrome ended at
`+689 kB/h` with `trend_r2 0.707`, below the `0.8` a slope needs before it counts
as a trend, and Firefox at `+549 kB/h` with `trend_r2 0.452`.

### v1.12.0

| Engine | Browser | Duration | Iterations | Calls | Errors | Per-tool drift gate | flashbrowse memory gate | Managed processes at exit | Report |
|---|---|---:|---:|---:|---:|---:|---|---:|---|
| Chrome | Google Chrome 159.0.8154.58 | 1,802 s | 526 | 16,832 (9.341/s) | 0 | 1.000x (worst `browser_open` 1.000x) | 1.000x, pass (+0 kB steady) | 2, see note | [`soak-v1.12.0-chrome.json`](../eval/results/soak-v1.12.0-chrome.json) |
| Firefox | Mozilla Firefox 161.0 | 1,801 s | 495 | 12,375 (6.873/s) | 0 | 1.002x (worst `browser_act` 1.011x) | 1.012x, pass (+120 kB steady) | 0 | [`soak-v1.12.0-firefox.json`](../eval/results/soak-v1.12.0-firefox.json) |

Overall latency: Chrome `p50 = 2 ms`, `p95 = 1,330 ms`, `max = 1,597 ms`;
Firefox `p50 = 2 ms`, `p95 = 1,400 ms`, `max = 3,180 ms`. flashbrowse RSS moved
from `8,716` to `9,784 kB` on Chrome and from `9,596` to `10,328 kB` on Firefox.
The managed browser RSS moved from `2,237,044` to `2,051,188 kB` on Chrome and
from `429,460` to `454,800 kB` on Firefox. Both reports name binary SHA-256
`bfab361a6f0ae6316532696391148beec74d5a13a86df1dca9a6828c8d660aba`, the
build that ran before the review round; the shipped binary is the one named
below.

The Chrome report's two processes at exit were the two older Firefox test
browsers already present before that soak, not a Chrome process left by the
run. They were removed before the Firefox leg, which started clean and ended
with zero. Chrome's steady-state memory trend was `+19 kB/h` with `r2 0.018`;
Firefox's was `+353 kB/h` with `r2 0.332`, both below the trend gate's `0.8`
threshold. A separate 302 s Chrome smoke made 2,816 calls over 88 iterations
with zero errors, per-tool drift `0.999x`, a passing memory gate and zero
managed processes at exit ([`soak-v1.12.0-chrome-smoke.json`](../eval/results/soak-v1.12.0-chrome-smoke.json)).

## Release profile: one crate at opt-level 3

The release profile builds for size (`opt-level = "z"`, LTO, one codegen unit,
stripped), which is also the setting that slows the tree compressor most: `"z"`
turns off most inlining and loop unrolling, and the compressor is
iterator-heavy and string-heavy code that runs on every `open`, `act` and
snapshot. Lifting only `flashbrowse-core`, the crate that holds it, recovers
almost all of the workspace-wide gain at a fraction of the size cost.

Measured on a 4 vCPU machine over all 59 fixture pages captured as real
`raw_nodes` (4,830 AX nodes, 1.19 MB of raw input), `compress` plus `render`
run 310 times per round, five alternating rounds per configuration, minimum
reported:

| Configuration | Corpus min | versus `"z"` | Rendered output | Binary |
|---|---:|---:|---:|---:|
| `opt-level = "z"` (previous) | 9.374 ms | 1.00x | 31,042 B | 8,809,656 B |
| `[profile.release.package.flashbrowse-core] opt-level = 3`, rest `"z"` (current) | 5.810 ms | 1.61x | 31,042 B | 9,492,736 B (+7.8%) |
| `opt-level = 3` (workspace) | 5.779 ms | 1.62x | 31,042 B | 11,721,656 B (+33.0%) |

The shipped v1.12.0 binary is 9,722,416 B with SHA-256
`635d86727b20144a5bea4b46da46bb376435efd77ad95720f1faef6509379c42`.
Its 229,680 B increase over the core-only row covers the dense compressor and
final session fixes below, not another release-profile change.

The rendered byte count is identical in every arm, which is the per-run evidence
that this is a codegen change and not a behavioural one; the recorded-tree
corpus, `eval/token-gate.mjs` and `eval/dedupe-sweep.mjs` are the gates that
would catch a difference anyway. On the heaviest single fixture (`heavy-table`,
2,022 AX nodes) the same ratio holds at 3.79 ms against 2.28 ms.

The honest shape of the win: against a roughly 500 ms warm `open` this is 0.3
percent for a heavy fixture and close to nothing for a median 36-node page, so
it is a compressor improvement first and an `open` latency improvement second.
It pays without that caveat anywhere that renders the corpus directly, which is
what every accuracy gate above and the eval harness do.

## Dense compressor hot path

The pruned compressor maps string node IDs to a dense index once, stores child
links in flat vectors, and borrows role and name text from the raw AX nodes.
Invalid or ambiguous links still use the sparse fallback. Row rendering writes
simple cells directly into the row buffer and carries the source indices with
it, so duplicate suppression does not walk the same table again.

Seven sequential release-mode samples on an idle machine, with the same
91,500-node table (4,357 rows and ten cells per row), gave a median of 314.34 ms
before this work and 31.16 ms after it, a 10.1x improvement. The warm after
samples were 30.11 to 32.21 ms. A separate 29,991-node table finished in 3.99 to
4.88 ms after warmup. A 401-node, 200-level nested tree finished in 3.52 ms on
its final two samples. These are synthetic hot-path measurements, not claims
about whole-page open latency; the 59-fixture recorded corpus and the live
Chrome/Firefox parity gate check the output.

The same release-mode run measured 15,000 rendered text nodes at 3.97 to 4.13 ms
after warmup, 15,000 words of Markdown coverage at 15.97 to 18.14 ms, and 200
marks composited onto a 1000x1000 PNG at 8.87 to 13.45 ms. These module shapes
are not the older evidence's shapes, so they are reported as absolute times
rather than assigned a speedup ratio.

## v1.12.0 targeted release checks

These end-to-end checks used the final binary above on the same idle machine,
one browser and one tool call at a time. Each row is the median of seven
measured calls after one warmup, except marked screenshots and the emulated
click, which have five measured calls. The browser was Google Chrome
159.0.8154.58 or Mozilla Firefox 161.0.

| Scenario | Chrome | Firefox |
|---|---:|---:|
| Static `forms.html` open | 390.48 ms | 486.02 ms |
| Dynamic `delayed.html` open | 2,489.38 ms | 2,542.82 ms |
| Static blank-iframe open | 1,341.40 ms | 1,406.39 ms |
| `many-buttons.html` open with geometry | 408.48 ms | 527.92 ms |
| Marked viewport screenshot | 179.63 ms | 147.32 ms |
| Markdown extraction after open | 2.88 ms | 3.96 ms |
| CLI process start, reattach, hover, tree and session write | 96.05 ms | 201.27 ms |
| Click at (1700, 920) in an 1800x1000 viewport | 65.78 ms | not run |

The dynamic fixture includes its real hydration delay. The blank-iframe row is
a full open with the unchanged settle quiet window, not an isolated frame
timer. Geometry includes the full open and AX extraction, and marked
screenshots include capture readiness, compositing and transport. The CLI row
uses the persisted document identity and action-id blocks from its earlier
`open`. These are final absolute measurements, not before-and-after ratios for
the Firefox DOM walk or batched geometry projections.

## Blood Browser compatibility run

This is a compatibility result, not a benchmark entry, and it is kept out of
every table above on purpose. It does not use this page's harness
(`eval/bench-arms.mjs`), its fixture set or its machine, so its numbers are not
comparable with the rows above and are not merged into them.

What it is: flashbrowse 1.14.1 (release binary for linux x86_64, sha256
`8ab6111b336a7c1456d8e3adbafc80b924065a69345b113df4d1d0e697e1912e`) against
pre-alpha Blood Browser 0.1.1 over CDP, with Google Chrome 159.0.8154.58 as the
baseline, measured 2026-12-26 from 00:58 to 01:24 UTC on Ubuntu 24.04.4 LTS,
Linux 6.1.158+ x86_64, 4 CPUs, 16,017 MB RAM, AVX2, glibc 2.39. Nine scripted
sessions per browser, 387 tool calls each, all 25 MCP tools, against ten local
fixture pages on `127.0.0.1:8765`. Warm session, same machine, sequential, two
runs per browser.

| Call | Blood Browser 0.1.1 (p50) | Google Chrome 159.0.8154.58 (p50) |
|---|---:|---:|
| Open the 30-row table (30 calls) | 377 ms | 416 ms |
| Open the 15,006-node page (20 calls) | 1.9 s | 4.2 s |
| `browser_screenshot` (10 calls) | 49 ms | 98 ms |

The pairing is the conservative one: Blood Browser's slower run against
Chrome's faster run. All 387 calls returned the same outcome on both browsers
and the compressed trees were identical line for line.

Blood Browser is not an officially supported browser. Neither it nor this
comparison is provisioned in CI, and the run was made outside CI on one
machine. The full result, including every measured call, the differences
between the two browsers and what was not tested, is in
[`docs/blood-browser.md`](blood-browser.md).
