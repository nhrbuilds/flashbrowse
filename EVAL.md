# flashbrowse evaluation results

Two kinds of statement live in this file and they have different dates.

| What | Status |
|---|---|
| The expected-tree corpus, and the commands that record and review it | Current for `main`: 59 pages, every page recorded per engine and per grammar |
| Every measured number in WP2 to WP6 | Historical evidence, not release-gate evidence. Each section names the date and the build its numbers came from: the build header below covers WP2, WP3 and WP5, and WP4 and WP6 name their own |

WP2, WP3 and WP5 were measured on 2026-11-30 and 2026-12-01 (UTC) on
`Intel(R) Core(TM) i7-7700K CPU @ 4.20GHz` (`linux/x64`, Node `v26.14.0`)
against `flashbrowse 1.6.1` (git `1e50ba1`,
`target/release/flashbrowse` `sha256: 112e5294b930710cb270cb73a6d5e003eed9541abd2b734b6e9068d75ff2a80d`,
Chrome `/usr/bin/google-chrome-stable` `147.0.7727.116`, Playwright Chromium
`159.0.8154.6`). WP4 was recorded on 2026-12-02 (UTC) against `flashbrowse
1.7.0` (`sha256: 40a81249523c98ab597b1bb1dfc7242296805064b7dec71b62844cafa415771e`),
and WP6 on 2026-12-04 (UTC) against `flashbrowse 1.7.0`
(`sha256: a924bd2bfbfd026679c02ba42281d5113eda9f9ed59b336ccb8d762e22968108`)
and its own runtime. No run on a later release has replaced these numbers, so
they are historical evidence for the current source, not release-gate evidence.
A number a release claims comes from that release's soak reports and from
[`docs/benchmarks.md`](docs/benchmarks.md).

## Release gates

| Gate | Result |
|------|--------|
| `cargo fmt --check` | pass |
| `cargo clippy --workspace --all-targets -- -D warnings` | pass |
| `cargo test --workspace` | pass (all browser tests; `fidelity_across_fixtures` included) |
| `flashbrowse doctor --json` | pass |
| `cargo test -p flashbrowse-core --test expected_trees` | pass (59 fixture pages, both grammars, Chrome and Firefox; see below) |
| `(cd eval && npm test)` | `38` tests. `35` of them need no browser; the other three drive a real session, so a full run needs a built `target/release/flashbrowse` and Playwright's Chromium, and this is not a CI job. Last full pass `38` of `38` on the v1.8.0 verification tree ([`docs/history/verification-v1.8.0.md`](docs/history/verification-v1.8.0.md)) |
| `node eval/with-fixtures.mjs -- npm run verify -- --base http://127.0.0.1:8099` | recorded pass (`22` fixture pages were checked; `10` external URL tasks were schema and expression checked offline, not opened) |
| `scripts/soak.mjs` 5 min (re-run post-loadshed) | pass (0% errors, drift 0.996x). See `eval/results/soak-smoke.json` |

## The expected tree corpus

`crates/flashbrowse-core/tests/expected_trees.rs` renders every fixture page in
both grammars and compares the result with a recorded tree. It covers 59 pages:
the 34 in `crates/flashbrowse-core/tests/fixtures/` and the 25 review pages in
`crates/flashbrowse-core/tests/fixtures/review/`, which reviewers wrote while
finding the 1.9.0 text-loss defects. Every page has one recorded tree per
engine and per grammar at
`crates/flashbrowse-core/tests/expected_trees/<engine>/<grammar>/<page>.txt`.

Expectations are per engine on purpose. Chrome and Firefox do not expose the
same accessibility wrappers for the same page, and an expectation loose enough
to serve both would hide a drop that only one engine makes.

### Recording an expectation

A page with no recorded tree is a failure, not an update, so a new fixture
cannot enter the corpus unrecorded. To record or re-record, run deliberately:

```sh
FLASHBROWSE_UPDATE_EXPECTED=1 cargo test -p flashbrowse-core \
    --test expected_trees -- --test-threads=1
git diff --stat crates/flashbrowse-core/tests/expected_trees
```

The variable must be exactly `1`; any other value is refused, so a typo cannot
quietly rewrite the corpus. The command rewrites the recorded files in place,
which is what makes the change reviewable.

### Reviewing a regeneration

A regeneration is a claim that the new trees are correct, so read the diff
before committing it:

- The diff names the page and the grammar, one file per page, so a change that
  was not intended stands out.
- A line that disappeared is either a node the page no longer has or text the
  tree lost. Open the page and check which.
- A changed action id on a line whose text is unchanged means the page's layout
  moved, or the compressor reorders nodes; either is worth knowing before it
  ships.
- New files with no corresponding page, or a page with no new file, mean the
  fixture set and the corpus have drifted apart.

Chrome and Firefox expectations move independently; a change that touches only
one engine is an engine-specific behaviour change, not a common one.

## WP2: Fidelity oracle (zero LLM)

`scripts/fidelity.mjs` on all fixture pages (`http://127.0.0.1:8099/`). **100%
text recall** (0 missing strings). Raw vs compressed, measured 2026-11-30 against
the v1.6.1 binary:

| Page | Static texts checked | Raw | Tree | Reduction |
|------|---------------------|-----|------|-----------|
| index.html | 35 | 75.3 KB | 5.1 KB | 93.2% |
| forms.html | 7 | 18.1 KB | 0.8 KB | 95.4% |
| table.html | 1 | 121.1 KB | 2.1 KB | 98.3% |
| a11y.html | 0 | 13.5 KB | 0.5 KB | 96.0% |
| unicode.html | 3 | 6.3 KB | 0.6 KB | 90.1% |
| shadow.html | 3 | 5.0 KB | 0.3 KB | 93.7% |
| frames.html | 3 | 5.7 KB | 0.3 KB | 94.3% |
| spatial.html | 6 | 6.7 KB | 0.4 KB | 94.5% |

Full JSON: [`eval/results/fidelity-report.json`](eval/results/fidelity-report.json).

Rust integration test `fidelity_across_fixtures` in CI encodes the same rules.

## WP3: Observation arm sizes (chars, fixture subset)

`eval/arm-sizes.mjs` measures CLI `dump` observations (`flat` compressed flat,
`b` compressed nested, `c` full nested, `d` full flat) and Playwright
`ariaSnapshot()` (`e`) across all **20 HTML fixtures** (re-measured 2026-12-01,
including the 6 capability fixtures). `eval/run.mjs` scores only live Arm `a`
(MCP `render_nested`) and Arm `e` (Playwright); dump observations do not carry
action handles for the live MCP session.

| Fixture | CLI flat (`a`) | Nested (`b`) | Full nested (`c`) | Full flat (`d`) | Playwright (`e`) |
|---------|----------------|--------------|-------------------|-----------------|------------------|
| table.html | 1573 | 2135 | 15640 | 8448 | 4983 |
| index.html | 4709 | 5269 | 18392 | 15266 | 5850 |
| forms.html | 661 | 859 | 1855 | 1335 | 554 |
| console-network.html | 544 | 630 | 1631 | 1309 | 452 |
| multi-form.html | 362 | 466 | 1029 | 723 | 243 |
| delayed.html | 297 | 333 | 851 | 689 | 103 |

Nested formatting adds ~15 to 40% on small pages; full tree (`c`/`d`) is
3 to 10x larger on dense pages. Full 20-fixture table:
[`eval/results/arm-sizes.json`](eval/results/arm-sizes.json).

## WP4: Initial-state criterion checks (zero LLM)

Recorded on 2026-12-02 (UTC) against `flashbrowse 1.7.0`; each MCP-arm
artifact below names the binary and its SHA-256.

`eval/run.mjs --dry-run` opens each task and runs its success criteria on the
live browser with no LLM actions taken. These counts describe initial page
state, not interactive agent solvability, so the column is `criteria_met` and
not a pass rate: `report.mjs` refuses to summarize a dry run unless
`--initial-state` is passed.

| Suite | Arm | Criteria met | Needs actions | Artifact |
|-------|-----|--------------|---------------|----------|
| `tasks/pilot` | `a` (MCP) | **8/10** | `forms-select-france`, `shadow-button` | [`eval/results/mcp-pilot-dry-run.json`](eval/results/mcp-pilot-dry-run.json) |
| `tasks/pilot` | `e` (Playwright) | **8/10** | `forms-select-france`, `shadow-button` | [`eval/results/pw-pilot-dry-run.json`](eval/results/pw-pilot-dry-run.json) |
| `tasks/stress-local` | `a` (MCP) | **1/5** | `contenteditable-type`, `lazy-tab-two`, `many-buttons-37`, `modal-fill` | [`eval/results/mcp-stress-dry-run.json`](eval/results/mcp-stress-dry-run.json) |
| `tasks/capabilities` | `a` (MCP) | **0/7** | all 7 require interactive tool calls; 7/7 verified solvable in `eval/tests/capabilities.test.mjs` | [`eval/results/mcp-capabilities-dry-run.json`](eval/results/mcp-capabilities-dry-run.json) |

Reproduce any row with
`node eval/report.mjs --in <artifact> --out <file> --initial-state`.

## WP5: Post-v1.6.1 LLM benchmark (OpenRouter)

Provider: OpenRouter (`eval/lib/llm.js`), model `nvidia/nemotron-3.5-super-vl:free`,
temperature `0`, `--tool-set full` excluding `browser_evaluate` (`17` MCP tools,
schema `12,118` chars; `8` Playwright tools for Arm `e`, schema `4,618` chars).
Sequential runs (`repeats=1` and `repeats=3`), zero `harness_error` or rate-limit
failures.

### Pilot: live flashbrowse MCP (Arm A) vs live Playwright (Arm E)

10 fixture tasks (`eval/tasks/pilot/`):

| Arm | Repeats | Pass | Rate | Avg Turns | In Tokens | Out Tokens | p50 ms | p95 ms | Avg Obs Chars | Taxonomy | Artifact |
|-----|---------|------|------|-----------|-----------|------------|--------|--------|---------------|----------|----------|
| `a` (live MCP nested) | 3 | **30/30** | **100.0%** | 2.47 | 362,199 | 14,646 | 6,195 | 18,695 | 1,518 | `pass=30` | [`v1.6.1-pilot-nemotron-arm-a-r3.json`](eval/results/v1.6.1-pilot-nemotron-arm-a-r3.json) |
| `e` (live Playwright) | 3 | **27/30** | **90.0%** | 2.53 | 199,375 | 14,938 | 8,188 | 38,614 | 2,082 | `pass=27`, `grounding=2`, `tool_error=1` | [`v1.6.1-pilot-nemotron-arm-e-r3.json`](eval/results/v1.6.1-pilot-nemotron-arm-e-r3.json) |
| `a` (live MCP nested) | 1 | **9/10** | **90.0%** | 2.10 | 105,077 | 4,592 | 4,513 | 35,925 | 1,421 | `pass=9`, `max_turns=1` (`forms-select-france`) | [`v1.6.1-pilot-nemotron-arm-a.json`](eval/results/v1.6.1-pilot-nemotron-arm-a.json) |
| `e` (live Playwright) | 1 | **9/10** | **90.0%** | 2.00 | 53,435 | 5,501 | 8,343 | 28,232 | 2,219 | `pass=9`, `grounding=1` (`a11y-read-more-count`) | [`v1.6.1-pilot-nemotron-arm-e.json`](eval/results/v1.6.1-pilot-nemotron-arm-e.json) |

In the 3-repeat sweep, Arm `a` achieved **30/30** with **27%** fewer observation
characters per run than Playwright (`1,518` vs `2,082`, `27.1%` reduction) and
**24%** lower median wall latency (`6,195` ms vs `8,188` ms; p95 `18,695` ms vs
`38,614` ms). Arm `e` failed all 3 repeats of `a11y-read-more-count` by clicking
a `Read more` link (`/a` -> 404). Input tokens are higher on Arm `a` primarily
because the 17-tool MCP schema (`12,118` chars) is larger than the 8-tool
Playwright subset (`4,618` chars); `--tool-set minimal` isolates observation
token costs from schema size. Note also that 8/10 `pilot` tasks pass initial-state
checks at turn 0 (`tasks/capabilities/` tests interactive tool workflows). The
runner no longer scores such a run as a pass: a run whose criteria already held
without a single tool call is recorded as `no_tool_calls` (a dry run as
`dry_run`), with the raw verdict kept in `criteria_met`. A zero-tool-call run
whose criteria failed is still a real failure and keeps its own category. The
historical numbers in this table predate that rule and would be lower under it.
The
live runs in this section cover one free tool-calling model
(`nvidia/nemotron-3.5-super-vl:free`) through the harness loop. A frontier model
measured as a real agent on a separate runner, and therefore not comparable, is
recorded in WP6.

### Withdrawn dump-arm task scores

The earlier dump-arm trajectories used action IDs from a separate CLI
`flashbrowse dump` process, then executed those IDs against the live MCP
session. Those IDs were not grounded in the live session's `ActionMap`; their
success rates and failure details are withdrawn. The artifacts retain run
records for provenance and carry a machine-readable `validity.status` of
`withdrawn`; the report generator rejects them and the summary excludes them.
Dump output sizes remain measurable in WP3 because that measurement does not
execute actions. Withdrawn files:
[`flat`](eval/results/v1.6.1-pilot-nemotron-arm-flat-t0.json),
[`b`](eval/results/v1.6.1-pilot-nemotron-arm-b-t0.json),
[`c`](eval/results/v1.6.1-pilot-nemotron-arm-c-t0.json),
[`d`](eval/results/v1.6.1-pilot-nemotron-arm-d-t0.json), and the pre-v1.6.1
[`b`](eval/results/pilot-nemotron-arm-b.json) and
[`c`](eval/results/pilot-nemotron-arm-c.json) runs.

### Capabilities suite (`eval/tasks/capabilities/`, 7 tasks, `repeats=1`)

Exercises `browser_fill_form`, `browser_wait_for` (light DOM and open shadow DOM),
native `window.prompt` dialogs, multi-tab popup switching (`browser_tabs`), and
hidden `browser_console` / `browser_network` grounding:

| Arm | Pass | Rate | Avg Turns | In Tokens | Out Tokens | p50 ms | p95 ms | Avg Obs Chars | Taxonomy | Artifact |
|-----|------|------|-----------|-----------|------------|--------|--------|---------------|----------|----------|
| `a` (live MCP) | **7/7** | **100.0%** | 4.00 | 136,188 | 2,821 | 8,545 | 23,629 | 1,805 | `pass=7` | [`v1.6.1-capabilities-nemotron-arm-a.json`](eval/results/v1.6.1-capabilities-nemotron-arm-a.json) |
| `e` (live Playwright) | **6/7** | **85.7%** | 4.29 | 70,857 | 2,982 | 8,137 | 75,762 | 1,585 | `pass=6`, `max_turns=1` (`network-failed-url-grounding`) | [`v1.6.1-capabilities-nemotron-arm-e.json`](eval/results/v1.6.1-capabilities-nemotron-arm-e.json) |

Batch form-fill ablation on `fill-form-batch` (5-field form + submit, Arm `a`):
- `--tool-set full` (`browser_fill_form` enabled, schema `12,118` chars): pass in **3 turns**, **2 tool calls**, `317` output tokens, **`7,465` ms**.
- `--tool-set minimal` (`browser_open` + `browser_act` only, schema `2,133` chars): pass in **6 turns**, **9 tool calls**, `1,681` output tokens (**5.3x** more), **`54,651` ms** (**7.3x** slower). Artifact: [`v1.6.1-fill-form-minimal-nemotron-arm-a.json`](eval/results/v1.6.1-fill-form-minimal-nemotron-arm-a.json).

### Historical pre-v1.6.1 OpenRouter pilot (stale, kept for provenance)

Recorded before the `v1.6.1` fixes and harness changes. It used a hard-coded
tool set, separate CLI dump observations for some arms, and an asymmetric
Playwright action surface. Its task scores are omitted because they are not
comparable and some action IDs were not grounded in the live session.

## WP6: Frontier agent route (MiniMax Code driving flashbrowse as a real agent)

Measured 2026-12-04 (UTC) on the same machine against `flashbrowse 1.7.0`
(git `88d41bc`, `target/release/flashbrowse`
`sha256: a924bd2bfbfd026679c02ba42281d5113eda9f9ed59b336ccb8d762e22968108`,
Chrome `/usr/bin/google-chrome-stable` `147.0.7727.116`).

The model is a frontier tool-calling model (`gpt-6-luna`, reasoning effort `xhigh`)
run as a real agent by MiniMax Code (`mcode exec`), not through the
`eval/lib/llm.js` chat-completions loop. `eval/run-mcode.mjs` owns the flashbrowse
MCP process, exposes it to the agent through `eval/lib/mcode-mcp-bridge.mjs` over a
UNIX socket, and scores the same live session afterwards with
`eval/lib/success-mcp.js`. No API key is used or stored: the model is reached
through the operator's existing MiniMax Code OAuth provider.

These numbers are **not comparable** to the WP5 arms: different model, different
runtime, and a different prompt (the agent opens the page itself and answers with a
JSON verdict). The artifacts carry `runner: "mcode-exec"` and
`comparable_to_harness_arms: false`.

| Suite | Tasks | Pass | Criteria met | Tool calls | Tool errors | Violations | In tokens | Out tokens | p50 ms | p95 ms | Artifact |
|-------|-------|------|--------------|------------|-------------|------------|-----------|------------|--------|--------|----------|
| `tasks/pilot` | 10 | **10/10** | 10/10 | 13 | 0 | 0 | 183,408 | 1,292 | 15,634 | 18,673 | [`pilot-mcode-agent.json`](eval/results/pilot-mcode-agent.json) |
| `tasks/capabilities` | 7 | **7/7** | 7/7 | 27 | 0 | 0 | 190,890 | 1,707 | 20,584 | 41,489 | [`capabilities-mcode-agent.json`](eval/results/capabilities-mcode-agent.json) |

All 17 runs connected to the relay (`mcp_clients=1`), exited `mcode` with code `0`,
left no managed browser processes, and reported token usage
(`usage_includes_cache_read: true`, so input totals include cache reads). Across the
two suites the agent used 8 distinct flashbrowse tools: `browser_open`,
`browser_act`, `browser_fill_form`, `browser_tabs`, `browser_wait_for`,
`browser_console`, `browser_network` and `browser_screenshot`.

Scoring rules for this route:

- a run passes only when the success criteria hold, at least one flashbrowse tool
  call was made, no violation was recorded, the runner deadline was not hit, and
  `mcode exec` exited `0`;
- `browser_evaluate` is forbidden to the agent, mirroring the harness's
  `DEFAULT_EXCLUDED_TOOLS`;
- any tool call outside the exposed flashbrowse set is a violation. The MiniMax Code
  runtime also exposes its own `mcode-browser` MCP tools to the agent, and every such
  call is recorded in `non_flashbrowse_tools` and fails the run. None occurred in
  these 17 runs.

Reproduce, one suite at a time (runs are sequential by design):

```sh
cd eval
node with-fixtures.mjs -- node run-mcode.mjs --tasks tasks/pilot --out results/pilot-mcode-agent.json
node with-fixtures.mjs -- node run-mcode.mjs --tasks tasks/capabilities --out results/capabilities-mcode-agent.json
```

The agent needs the bridge registered once as a MiniMax Code MCP server named
`flashbrowse-eval` (stdio, `node eval/lib/mcode-mcp-bridge.mjs`, env
`FLASHBROWSE_MCP_RELAY_SOCKET`); the runner fails with a clear message when the
agent never connects. Two provider constraints are baked into the runner: the model
id must be fully qualified (`custom_provider:openai-codex/gpt-6-luna`), and
`--output-schema` is rejected by the Codex responses API, so the verdict is
requested in the prompt and parsed from the final message (`--output-schema` stays
available as an opt-in flag for providers that support it).

Unit tests for the relay, the bridge, and the stream and verdict parsers:
`(cd eval && node --test tests/*.test.mjs)` (`38` pass).

## Artifacts

- [`eval/results/fidelity-report.json`](eval/results/fidelity-report.json)
- [`eval/results/arm-sizes.json`](eval/results/arm-sizes.json)
- [`eval/results/agent-summary.json`](eval/results/agent-summary.json)
- [`eval/results/mcp-pilot-dry-run.json`](eval/results/mcp-pilot-dry-run.json)
- [`eval/results/pw-pilot-dry-run.json`](eval/results/pw-pilot-dry-run.json)
- [`eval/results/mcp-stress-dry-run.json`](eval/results/mcp-stress-dry-run.json)
- [`eval/results/mcp-capabilities-dry-run.json`](eval/results/mcp-capabilities-dry-run.json)
- [`eval/results/v1.6.1-pilot-nemotron-arm-a-r3.json`](eval/results/v1.6.1-pilot-nemotron-arm-a-r3.json)
- [`eval/results/v1.6.1-pilot-nemotron-arm-e-r3.json`](eval/results/v1.6.1-pilot-nemotron-arm-e-r3.json)
- [`eval/results/v1.6.1-pilot-nemotron-arm-a.json`](eval/results/v1.6.1-pilot-nemotron-arm-a.json)
- [`eval/results/v1.6.1-pilot-nemotron-arm-e.json`](eval/results/v1.6.1-pilot-nemotron-arm-e.json)
- [`eval/results/v1.6.1-capabilities-nemotron-arm-a.json`](eval/results/v1.6.1-capabilities-nemotron-arm-a.json)
- [`eval/results/v1.6.1-capabilities-nemotron-arm-e.json`](eval/results/v1.6.1-capabilities-nemotron-arm-e.json)
- [`eval/results/v1.6.1-fill-form-minimal-nemotron-arm-a.json`](eval/results/v1.6.1-fill-form-minimal-nemotron-arm-a.json)
- [`eval/results/pilot-mcode-agent.json`](eval/results/pilot-mcode-agent.json)
- [`eval/results/capabilities-mcode-agent.json`](eval/results/capabilities-mcode-agent.json)
- [`eval/results/soak-smoke.json`](eval/results/soak-smoke.json)
- [`eval/results/pilot-nemotron-arm-a.json`](eval/results/pilot-nemotron-arm-a.json)
- [`eval/results/pilot-nemotron-arm-e.json`](eval/results/pilot-nemotron-arm-e.json)
- [`eval/results/pilot-ling-arm-a.json`](eval/results/pilot-ling-arm-a.json)
