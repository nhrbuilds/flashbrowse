# Testing and evidence

This file is the catalogue of flashbrowse's suites: what each one covers, how to
run it, whether CI runs it or a person does, and the latest result recorded for
it. Every number here names its date, its build and the file or run it came
from. A result whose provenance is unknown is not in this file, and neither is a
number carried over from an older document without the build it belongs to.

The build is named three ways where the evidence allows it: the version, the
commit, and the SHA-256 of the binary that ran. The digest identifies that build
and not the source, because Rust embeds build paths, so rebuilding the same
source elsewhere produces a different digest.

Results live in three places, and each row says which one it used:

- a report committed under [`eval/results/`](../eval/results/), which is the
  durable form;
- a CI run, named by its run id, whose reports are uploaded as job artifacts;
- a run with no retained report, which is labelled as such and is never quoted
  as though it were committed.

## The workspace suite

The suite is the whole Rust test workspace, and it is the gate a change has to
pass before anything else:

```sh
cargo test --workspace
```

It covers the CDP and BiDi transports, the compressor and the formatter, the
session and action layer, the MCP framing and every tool handler, the CLI, and
the integration tests that drive a real browser. Several of those tests need a
browser and skip themselves when one is not found, which is the single most
important thing to know about running it locally.

### A green run without the requirement variables is worthless

A browser test that cannot find Chrome or Firefox prints `skipping ...` and
reports `ok`. A run in which every browser test skipped is green and proves
nothing, and it looks identical to a run in which they all passed unless the log
is read. Three variables turn those skips into failures:

| Variable | Turns into a failure |
|---|---|
| `FLASHBROWSE_REQUIRE_TEST_DEPS=1` | a test whose browser or system dependency is missing |
| `FLASHBROWSE_REQUIRE_FIREFOX=1` | a Firefox test that cannot find Firefox |
| `FLASHBROWSE_REQUIRE_FULL_CHROME=1` | a test whose premise is renderer process separation, which the managed `chrome-headless-shell` cannot provide |

CI sets all three (`FLASHBROWSE_REQUIRE_TEST_DEPS` for the whole workflow,
`FLASHBROWSE_REQUIRE_FIREFOX` on every matrix leg, and
`FLASHBROWSE_REQUIRE_FULL_CHROME` on the Ubuntu leg and the dedicated full-Chrome
step), so a provisioning problem fails the job there instead of leaving it
green with every assertion skipped. To reproduce that locally, run:

```sh
FLASHBROWSE_REQUIRE_TEST_DEPS=1 FLASHBROWSE_REQUIRE_FIREFOX=1 cargo test --workspace
```

and check the log for `skipping` lines. Zero of them is the bar.

### Latest recorded result

CI run [50472960557](https://github.com/nhrbuilds/flashbrowse/actions/runs/50472960557),
on `7770bf8` (v1.12.2 plus the text-recall gate), 2026-12-19, 13 jobs all
successful. Each row is the `build + test` job for that platform:

| Platform | Test binaries | Passed | Failed | Ignored | `skipping` lines |
|---|---:|---:|---:|---:|---:|
| ubuntu-latest | 120 | 1,097 | 0 | 1 | 0 |
| macos-15 | 122 | 1,100 | 0 | 1 | 0 |
| windows-latest | 122 | 1,063 | 0 | 1 | 0 |

The one ignored test on every platform is the documentation test at
`crates/flashbrowse-cdp/src/lib.rs` line 20. The binary count differs by platform
because platform-gated test targets are compiled only where they apply.

## The browser-free text-recall gate

The gates that check text recall against the page's own content all needed a
browser and a live site, so a compressor change that dropped text on a page
outside the fixture corpus had nothing in CI to catch it. The recorded trees in
the corpus below catch a change on those 59 pages; this gate adds real pages and
needs no browser at all:

```sh
cargo test -p flashbrowse-core --test text_recall
```

`crates/flashbrowse-core/tests/text_recall.rs` compresses the recorded
accessibility trees in `crates/flashbrowse-core/tests/fixtures/ax/` (15 pages)
and fails when a visible text is not carried by the compressed tree. It needs no
browser and no network, so `cargo test --workspace` runs it on every CI run.

**Latest recorded result:** 15 recorded pages, 1,716 visible texts, none lost,
on all three CI platforms in run 50472960557 (2026-12-19, `7770bf8`).

The rule the gate applies lives in one place, `scripts/text-recall.mjs`, which
`node --test scripts/gates.test.mjs` asserts (7 tests, run in the CI `fmt` job).
A page joins the corpus with the recorder, which needs a browser once:

```sh
node scripts/record-ax-fixtures.mjs --url <url> --name <name>
```

## The expected-tree and parity corpora

Two suites compare the compressor's output against recorded trees and across
engines rather than against a rule:

- `cargo test -p flashbrowse-core --test expected_trees` renders every fixture
  page (top-level HTML under `crates/flashbrowse-core/tests/fixtures/` plus the
  `fixtures/review/` set) in both grammars and compares each result with a
  recorded tree under
  `crates/flashbrowse-core/tests/expected_trees/<engine>/<grammar>/<page>.txt`.
  Expectations are per engine, because Chrome and Firefox do not expose the same
  accessibility wrappers for the same page.
- `cargo test -p flashbrowse-core --test engine_parity` compares what the two
  engines produce for every fixture of that same corpus. Fixtures that are
  intentionally different are named in `KNOWN_ENGINE_DIFFERENCES`; the test
  fails when a listed difference disappears, so the list cannot rot.
- `cargo test -p flashbrowse-core --test interaction_surfaces` runs focused
  interaction regressions (shadow click, modal dialog save, combobox trigger,
  native dialog trigger, closed-shadow BiDi baseline) on each engine that is
  installed. Tree shape stays in `expected_trees`; these tests assert that the
  page still accepts the act.

Recording an expectation is a deliberate act, not an automatic update: a page
with no recorded tree fails instead of being recorded. Both suites skip when the
browsers they need are missing, which is why the requirement variables above
matter: CI runs them, and a local run without them does not.

```sh
FLASHBROWSE_UPDATE_EXPECTED=1 cargo test -p flashbrowse-core \
    --test expected_trees -- --test-threads=1
git diff --stat crates/flashbrowse-core/tests/expected_trees
```

`EVAL.md` holds the review procedure for a regeneration, and it is worth reading
before committing one.

## The feature soak

`crates/flashbrowse-core/tests/feature_soak.rs` (Chrome) and the feature soak in
`crates/flashbrowse-core/tests/firefox_bidi.rs` (Firefox) exercise the two paths
the JSON-RPC soaks do not: a marked screenshot and a combobox selection. Each
round opens the marks fixture, takes a marked capture, opens the combobox
fixture and selects an option, then asserts that the mark count did not drift,
that the selection landed, that the last tenth of the rounds is not three times
slower than the first tenth, and that no browser context leaked.

The round count comes from `FLASHBROWSE_FEATURE_SOAK_ITERATIONS` and defaults to
25, which keeps the normal suite quick. A sustained run at 200 rounds per engine
on 2026-12-03 recorded a stable mark count and zero leaked contexts on both
engines, but it ran on an earlier build than the published 1.7.0 binary, so it is
not release evidence; the table is in
[`docs/benchmarks.md`](benchmarks.md#marks-and-select-feature-soak).

## The JSON-RPC soaks

`scripts/soak.mjs` drives one long-lived `flashbrowse mcp` session through a
repeating mix of tool calls and records every call, its latency, its token size,
the error rate, the per-tool latency drift between the first and last tenth of
the run, and flashbrowse's own memory. It is the reliability gate: a leak, a
drift or a rising error rate fails it.

Two things it does not measure, and no row below claims: live-site accuracy, and
full feature parity between the engines. It runs against a fixture suite, one
call at a time.

### The 5-minute CI soaks

Every CI run soaks each platform for five minutes, three times: the `v18` suite
on Chrome (which carries the latency drift gate), the Chrome default suite (whose
drift gate is off by design, because it rotates between two pages of different
weight), and the `v18` suite on Firefox. A leg therefore runs 15 minutes of soak
plus provisioning.

Latest recorded result, CI run
[50472960557](https://github.com/nhrbuilds/flashbrowse/actions/runs/50472960557)
on `7770bf8`, 2026-12-19, binary `flashbrowse 1.12.2` SHA-256
`1ccb8a32...` (reports uploaded as the `soak-report-*` job artifacts):

| Platform | Suite, engine | Browser | Calls | Errors | p50 / p95 | Drift gate |
|---|---|---|---:|---:|---|---|
| linux | v18, Chrome | Google Chrome 159.0.8154.58 | 2,912 | 0 | 1 ms / 1,322 ms | 1.000x |
| linux | default, Chrome | Google Chrome 159.0.8154.58 | 912 | 0 | 41 ms / 1,335 ms | not evaluated, by design |
| linux | v18, Firefox | Mozilla Firefox 161.0 | 2,175 | 0 | 1 ms / 1,367 ms | 0.987x |
| macos-15 | v18, Chrome | Chrome for Testing 159.0.8154.112 | 2,496 | 0 | 3 ms / 1,332 ms | 1.02x |
| macos-15 | v18, Firefox | Mozilla Firefox 161.0 | 1,925 | 0 | 4 ms / 1,454 ms | 0.939x |
| windows-latest | v18, Chrome | Chrome for Testing 159.0.8154.112 | 2,816 | 0 | 2 ms / 1,322 ms | 1.001x |
| windows-latest | v18, Firefox | Mozilla Firefox 161.0 | 2,050 | 0 | 2 ms / 1,420 ms | 1.004x |

The Linux legs also recorded their memory gate: Chrome `1.016x` (+212 kB over
the window, trend `r2 0.942`), Firefox `1.016x` (+216 kB, trend `r2 0.592`). The
memory gate samples `/proc`, so it is not evaluated on macOS or Windows. Zero
managed browser processes were left at exit on every leg.

### The 30-minute release soaks

A release is evidenced by a pair of 30-minute soaks, one per engine, run
sequentially on an idle machine with that release's final binary and retained as
`eval/results/soak-vX.Y.Z-chrome.json` and `soak-vX.Y.Z-firefox.json`. That pair
exists for v1.7.0 through v1.12.0; the releases without one are named in
[`docs/releases.md`](releases.md). The full tables for every release are in
[`docs/benchmarks.md`](benchmarks.md#v180-release-evidence) and
[`docs/benchmarks.md`](benchmarks.md#v190-to-v1110-release-evidence).

Latest committed pair, v1.12.0, 30 minutes per engine, `v18` suite, browser
versions as recorded in each report:

| Engine | Browser | Calls | Errors | Per-tool drift | Memory gate | Report |
|---|---|---:|---:|---|---|---|
| Chrome | Google Chrome 159.0.8154.58 | 16,832 | 0 | 1.000x | 1.000x, pass (+0 kB steady) | [`soak-v1.12.0-chrome.json`](../eval/results/soak-v1.12.0-chrome.json) |
| Firefox | Mozilla Firefox 161.0 | 12,375 | 0 | 1.002x | 1.012x, pass (+120 kB steady) | [`soak-v1.12.0-firefox.json`](../eval/results/soak-v1.12.0-firefox.json) |

Both v1.12.0 reports name binary SHA-256
`bfab361a6f0ae6316532696391148beec74d5a13a86df1dca9a6828c8d660aba`.

The newest 30-minute runs were made on 2026-12-19 against a release build of
`main` at `5c6add0`, before the v1.12.2 version bump, on a 4 vCPU host with
Chrome 159.0.8154.112 and Firefox 161.0. The reports were not committed to this
repository, so these rows are given without a report link:

| Engine | Iterations | Calls | Errors | Drift | Memory |
|---|---:|---:|---:|---|---|
| Chrome | 535 | 17,120 | 0 | 1.00x per tool | 12,496 to 13,000 kB, leak gate passed |
| Firefox | 511 | 12,775 | 0 | 1.00x | 13,100 to 13,860 kB, leak gate passed |

## The breaking-point suite

`eval/break-suite.mjs` runs a long sequential sweep of the parts that a
one-minute test cannot: real-site fidelity, open probes on heavy pages, dry runs
of the task suites, LLM task runs, the Rust stress tests, and a mixed-site soak.
Each phase writes its own report under `eval/results/`.

```sh
node eval/break-suite.mjs --phase all
node eval/break-suite.mjs --phase fidelity-real
```

| Phase | What it covers |
|---|---|
| `fidelity-local` | visible-text recall on the local fixture pages |
| `fidelity-real` | visible-text recall on the public URL list in `eval/urls/real-public.txt` |
| `probe-local` | open latency and action count on the fixture pages |
| `probe-real` | open latency and action count on the public URL list |
| `dry-stress`, `dry-real` | the task suites' success criteria against the initial page state, with no actions |
| `llm-stress`, `llm-real` | the same task suites driven by the evaluation model loop; skipped without a key |
| `stress-rust` | `cargo test -p flashbrowse-core --test stress` |
| `soak-90`, `soak-15` | mixed-site soaks of 90 and 15 minutes |

The last full sweep was on 2026-12-19 against the same `5c6add0` build as the
30-minute soaks above, and its reports are not committed to this repository. The
final `soak-15` phase made 2,778 calls over 731 iterations with zero errors,
per-tool drift 1.02x and a passing memory gate; every phase before it passed
except an external site that answered HTTP 500, which is not a flashbrowse
defect. The dated findings from earlier sweeps, including the ones a later run
explained rather than fixed, are in
[`eval/EVAL-BREAKING.md`](../eval/EVAL-BREAKING.md).

## The evaluation harness and its gates

The harness under [`eval/`](../eval/) scores the tool against a Playwright
baseline on a task set. Its results are historical evidence with dates and
builds attached, and `EVAL.md` is where the sections, the numbers and the
withdrawn rows live. `(cd eval && npm test)` runs 38 harness tests, 35 of which
need no browser; the last recorded full pass was 38 of 38 on the v1.8.0
verification tree ([`docs/history/verification-v1.8.0.md`](history/verification-v1.8.0.md)).

Four gates are what actually protect the tree's accuracy. They are sequential by
design: one page at a time, one browser at a time, on an otherwise idle machine.

| Gate | Command | Latest recorded result |
|---|---|---|
| Token gate | `node eval/token-gate.mjs --check eval/results/token-baseline.json` | baseline records 34 fixtures, 703 lines, 11,163 `cl100k` and 11,157 `o200k` tokens in [`token-baseline.json`](../eval/results/token-baseline.json) |
| Dedupe sweep | `node eval/dedupe-sweep.mjs --urls <list> --bin target/release/flashbrowse --engine chrome` | v1.11.0 binary `aa712c0d...`: 14 fixture pages, 0 defects; 19 real pages, 14 opened and 0 defects; 5 torture pages, 3 opened and 0 defects ([`dedupe-sweep-real-chrome.json`](../eval/results/dedupe-sweep-real-chrome.json)) |
| Fidelity oracle | `node scripts/fidelity.mjs --url <url>` | 2026-11-30, 8 fixture pages, 0 missing strings, 90.1% to 98.3% byte reduction ([`fidelity-report.json`](../eval/results/fidelity-report.json)); measured against the v1.6.1 binary per `EVAL.md` WP2 |
| Settle bench | `node scripts/settle_bench.mjs --iters 30` | 2026-11-28, 450 opens, 0 errors, p50 487 ms, 0 unstable pages, at source revision `8d8ff8d` ([`settle-v1.6.0.json`](../eval/results/settle-v1.6.0.json)) |

The token gate's baseline is a size snapshot, not a claim about the current
build: the file records the binary path it was recorded with (`/tmp/fb182`) and
no version, so a reader should treat it as the shape of the fixture corpus
rather than as a per-release measurement. Re-recording it with `--record` is
what makes the diff reviewable, and `--drop <text>` is the mutation test that
proves the gate can fail.

Real-site fidelity on 2026-12-19, against the same `5c6add0` build, recorded 0
missing strings on `doc.rust-lang.org/std` (455 static texts, 780.2 KB to
34.8 KB) and 0 on `github.com/torvalds/linux` (67 static texts, 521.6 KB to
17.8 KB); those reports were not committed to this repository.

## Reading a row

A row is evidence for the build and date it names and for nothing else. The
suites that measure behaviour on a live site change with the site, the soaks
measure one long session rather than many short ones, and the evaluation harness
measures one task set. Where a later run replaces an earlier one, the later run's
date is the one to quote.
