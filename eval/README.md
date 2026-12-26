# flashbrowse task eval (dev-only)

Sequential harness for task solvability with a live flashbrowse MCP session or
a live Playwright baseline. CLI dump formats are measured as observations only.
The harness is not part of shipped release binaries.

## Quick start

```sh
# Install Node deps once (writes package-lock.json; commit it with eval changes)
cd eval && npm ci && npx playwright install chromium
```

Playwright is only for Arm E baselines in this harness. flashbrowse MCP arms need a built
`target/release/flashbrowse` binary and a browser (Chrome by default, or Firefox with
`FLASHBROWSE_ENGINE=firefox`). Neither arm needs Playwright unless you run Arm E.

Real-world URL sweeps use `eval/urls/real-public.txt`. Named exclusions (hosts that
no longer answer, for example) live in `eval/urls/real-public-exclusions.json`;
see `eval/urls/REAL-PUBLIC-POLICY.md` for how `ok`, `excluded`, and `unstable`
counts are reported.

From the repository root, `with-fixtures.mjs` serves `crates/flashbrowse-core/tests/fixtures`
and defaults the child working directory to `eval/` (override with `--cwd`):

```sh
# Validate task definitions, fixture reachability, selector availability, and
# initial criterion state. External URLs are checked offline unless opted in.
node eval/with-fixtures.mjs -- npm run verify -- --base http://127.0.0.1:8099

# Run offline unit tests, fake-LLM multi-tool E2E, and 7-task capability solvability tests
(cd eval && npm test)

# Dry-run pilot oracle (Arm A via MCP, Arm E via Playwright)
# A dry run executes no tools, so its rows are never scored as passes and
# `report.mjs` refuses to summarize one without `--initial-state`. Use it to
# check setup, not results. Note that these two commands overwrite the dry-run
# artifacts `EVAL.md` cites for its WP4 initial-state table.
node eval/with-fixtures.mjs -- npm run run -- --dry-run --arm a \
  --binary ../target/release/flashbrowse --tasks tasks/pilot \
  --out results/mcp-pilot-dry-run.json

node eval/with-fixtures.mjs -- npm run run -- --dry-run --arm e \
  --tasks tasks/pilot --out results/pw-pilot-dry-run.json
```

Live LLM agent runs require `OPENROUTER_API_KEY` or `OPENAI_API_KEY`:

```sh
export OPENROUTER_API_KEY=...   # never commit keys
node eval/with-fixtures.mjs -- npm run run -- \
  --arm a \
  --tool-set full \
  --model 'nvidia/nemotron-3.5-super-vl:free' \
  --tasks tasks/pilot \
  --binary ../target/release/flashbrowse \
  --repeats 3 \
  --out results/pilot-arm-a.json

# Markdown summary (pass rate, turns, tokens, p50/p95 latency, failure taxonomy)
(cd eval && npm run report -- --in results/pilot-arm-a.json --out EVAL-pilot.md)
```

## Arms

| Arm | Observation source | Action execution | Mode |
|-----|--------------------|------------------|------|
| `a` | Live MCP session tree (compressed, nested) | Tools discovered from MCP `tools/list` | Stateful multi-turn |
| `e` | Playwright live `locator("body").ariaSnapshot()` YAML | Live Playwright tools | Stateful multi-turn |

Dump observations (`flat`, `b`, `c`, `d`) are available through
`eval/arm-sizes.mjs` only. They come from a separate CLI process, so their
action IDs are not grounded in the live MCP session's action map. `run.mjs`
rejects dump arms for task scoring. The historical dump-arm task score artifacts
are marked withdrawn and must not be used for comparisons.

## Tool sets and flags

- `--tool-set <full|minimal>`: `full` (default) loads all tools dynamically from
  MCP `tools/list` (or Playwright equivalents for `e`); `minimal` exposes only
  open and act (`browser_open`/`browser_act` or `playwright_open`/`playwright_act`).
- `--exclude-tools <csv>`: comma-separated tool names to omit (default
  `browser_evaluate`, so UI tasks cannot bypass the interface via arbitrary JS;
  pass `""` to expose every MCP tool).
- `--max-turns <n>`: overrides task-level `max_turns` when specified explicitly.
- `--exclude-tools <csv>`: explicit names must exist in the selected backend's
  tool list; unknown names fail before the episode starts. Each model tool call
  is checked against that run's exposed tool definitions before dispatch.
- `--playwright-action-timeout-ms <n>`: Arm E's per-action budget for locator
  actions (default `10000`). Recorded in every artifact as
  `playwright_action_timeout_ms`. `playwright_open` and `playwright_wait_for`
  clamp their own timeouts to 30s, so this is not the only budget Arm E runs
  under. An invalid value is rejected rather than silently ignored, and
  `run-batch.mjs` passes `playwright_action_timeout_ms` from the manifest through.
- `--check-live-urls` (on `verify-tasks.mjs`): also opens external `tasks/real-web/`
  URLs in Playwright instead of checking their schema and JS expressions offline.

Each task result records the task definition file, exact JSON SHA-256, and
resolved target URL. The verifier reports page reachability and how many success
criteria hold on initial page load; criteria that need actions are reported as
initial-state misses and do not fail verification by themselves.

## Task suites (`eval/tasks/`)

- `pilot/` (10 tasks): core fixture tasks covering forms, shadow DOM, frames, tables, unicode, spatial, and a11y.
- `stress-local/` (5 tasks): contenteditable, 150-row table, lazy tabs, 60+ buttons, modal dialog.
- `real-web/` (10 tasks): live public web smoke and interaction tasks.
- `capabilities/` (7 tasks): `browser_fill_form` batching, delayed light/shadow `wait_for`, prompt dialog handling, multi-tab `browser_tabs` roundtrip, and `browser_console` / `browser_network` grounding.

## Outputs

`run.mjs` records environment, binary `sha256`, Chrome/Playwright version, exposed
tool schemas, per-run observation size, tokens, wall latency, and classified
failure categories (`grounding`, `tool_error`, `max_turns`, `model_error`, `timeout`,
`harness_error`, `no_tool_calls`, `dry_run`). It also records `harness_sha256` (a
fingerprint of the scoring sources), the LLM provenance (`llm_provider`,
`llm_base_url`, `llm_live`, all null for a dry run), both arm budgets
(`mcp_call_timeout_ms`, `playwright_action_timeout_ms`), and per row `criteria_met`
alongside `success`. `report.mjs` and `summarize-runs.mjs` aggregate those files for `EVAL.md`.

`report.mjs` refuses to summarize a dry run, because a dry run executes no tools
and its pass rate would read like a live result. Pass `--initial-state` to report
its `criteria_met` counts instead, which is what the WP4 table in `EVAL.md` needs.
`summarize-runs.mjs` publishes a dry run's initial-state counts under
`initial_state_met`, never as `pass`.
