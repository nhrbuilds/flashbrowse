# flashbrowse - agent conventions

- **Commits:** Ask the maintainer which branch to commit on and wait for their answer before every commit, including documentation changes and amendments.
- **Project name:** Always write `flashbrowse` in lowercase, including at the start of a sentence and in commit messages, tag annotations, and release notes. Preserve the exact spelling of existing identifiers such as `FLASHBROWSE_*` environment variables.
- **Decision lock:** session-file hybrid, `--chrome-path`/`CHROME_PATH` support, `ResourcePolicy` (`agent-default` | `text-only` | `full-render`, legacy `--text-only`), scheme-less URL resolution (`url_norm`, https assumed, local hosts get http), MCP latest (2025-06-18).
- **Screenshots:** same MCP session (`browser_screenshot`); blocking lift must not change AX tree output. Screenshot prepare uses network idle + image readiness (timeout capped), not a fixed 400 ms sleep. Lifting the blocklist is not enough on its own: Chrome never retries a blocked request, so blocked images must be re-requested for the capture.
- **Firefox:** `flashbrowse-bidi` implements native WebDriver BiDi sessions (headless Firefox launched directly on `about:blank`, `unhandledPromptBehavior.default="ignore"`, and `session.end` on detach/attach cleanup) and `BiDiDriver` in `flashbrowse-core`; selectable via `--engine firefox`, `FLASHBROWSE_ENGINE=firefox`, `--firefox-path`/`FIREFOX_PATH`, and `--bidi-url`. Chrome CDP remains the default.
- **Phase gates:** `cargo clippy --workspace --all-targets -- -D warnings` must be clean before advancing phases.
- **Tracer test:** `cargo test --workspace`. Needs system Chrome for `cdp_connection` and Firefox for the BiDi suites (`flashbrowse-bidi/tests/bidi_connection.rs`, `flashbrowse-core/tests/firefox_bidi.rs`, `flashbrowse-mcp/tests/breaking_firefox_bidi.rs`, `flashbrowse-mcp/tests/mcp_firefox_e2e.rs`, `crates/flashbrowse-cli/tests/persistent_session.rs`). Each skips gracefully when its browser is absent; `FLASHBROWSE_REQUIRE_TEST_DEPS=1` and `FLASHBROWSE_REQUIRE_FIREFOX=1` turn those skips into failures, which is what CI sets. `FLASHBROWSE_REQUIRE_FULL_CHROME=1` does the same for the tests whose premise is renderer process separation (`oopif.rs`, and the cross-site cases of `select_limitations.rs` and `frame_budget.rs`), which the managed `chrome-headless-shell` cannot provide; CI sets it on the Ubuntu leg and on the dedicated full-Chrome step.
- **Firefox suite serialization:** `flashbrowse-core/tests/firefox_bidi.rs` runs one Firefox at a time (the `FIREFOX_SESSION_LOCK` guard is held for the whole body of a test, not only for the launch). A loaded runner cannot feed twelve browsers at once, and the launch handshake of a session is the first thing to starve.
- **Answer every blocked BiDi request:** the browser holds a request that an intercept blocked until the client calls `network.continueRequest`, `network.failRequest` or `network.provideResponse`. An unanswered request never proceeds, so the document that needs it never finishes loading and `browsingContext.navigate` waits until its budget runs out. `install_bidi_observers` answers every blocked request on the reader task, whatever its context is: an intercept on a context covers the requests of its frames, and a frame context can exist before the tracker has seen it. Never gate the answer on a context filter or on a lossy channel.
- **A browsing context without an id:** Firefox answers `browsingContext.getTree` with `context: null` for a top-level content browsing context it cannot address: `NavigableManager.getIdForBrowsingContext` returns `null` when the context has no `<browser>` with a `permanentKey` and no navigable id. `parse_context_tree` skips such an entry and logs it, because it cannot be navigated, selected or read; every other shape error stays an error. Do not restore a strict typed parse of the whole tree: a session then fails to start with `invalid type: null, expected a string`.
- **Non-goal (MVP):** no daemon socket - `close` + session files only.

## Accuracy rules (do not break these)

1. **Never drop visible text.** Every pruning rule in the compressor must
   remove a *duplicate*, never the only copy of the content. A table cell, a
   list item and a paragraph must all survive compression. Text the page
   hides (a collapsed section, a hidden tab panel) is not visible text and
   stays out, but the extraction must say how much of it was left out.
2. **Document order.** Chromium returns the AX tree breadth-first; the
   compressor rebuilds it and walks depth-first (`document_order`). Do not
   replace that with the raw array order.
3. **Never trade accuracy for speed.** No truncating waits, no early
   snapshots, no "probably good enough" tree. If the tree is not final,
   wait for it.
4. **No em dashes or en dashes** anywhere in the repo (source, docs, commits).
5. **Benchmarks are sequential.** One tool at a time, one page at a time, and
   the machine must be idle. A parallel or loaded benchmark is a lie.
6. **Settle exit conditions.** The open/settle loop must accept a tree of ANY
   size (`!nodes.is_empty()`), never `nodes.len() >= 3`; a minimal page would
   otherwise wait out the whole deadline. `InlineTextBox` is layout noise,
   never content: it exists on every `StaticText` and must not count as a
   meaningful child.

## Architecture & invariants

- **Workspace crates** (members of the root `Cargo.toml`): `flashbrowse-bidi` (Firefox launcher + WebDriver BiDi client/protocol, 15s `CALL_TIMEOUT`, 32 MiB `MAX_FRAME_BYTES`; the documented exceptions are `browsingContext.navigate`, which waits for the `load` event and uses the named 30s `NAVIGATE_TIMEOUT`, and the startup sequence of a session, which uses the named 60s `STARTUP_TIMEOUT` because the browser is still starting then), `flashbrowse-cdp` (raw WS CDP, flatten-mode mux, 15s `CALL_TIMEOUT`, 32 MiB `MAX_FRAME_BYTES`), `flashbrowse-core` (`EngineSession`/`EngineSessionConfig`, Chrome `BrowserSession` compatibility alias, `BrowserDriver`/`CdpDriver`/`BiDiDriver` seam, `tree::{compress, render}`, `interceptor`, `stealth`, `observability`, `paths`, `url_norm`), `flashbrowse-mcp` (serial `SessionHandle`, 1 MiB + 64 KiB line cap, 120s outer `tools/call` timeout), `flashbrowse` (in `crates/flashbrowse-cli`, CLI + `~/.cache/flashbrowse/sessions/<id>.json`), `flashbrowse-tls` (shared rustls trust configuration for `wss://` endpoints, `crates/flashbrowse-tls/src/lib.rs`).
- **TLS crate:** `flashbrowse-tls` is the one place that decides how an encrypted endpoint is authenticated, so the CDP and BiDi transports cannot drift apart (`crates/flashbrowse-tls/src/lib.rs`).
- **Ladybird engine:** `--engine ladybird` drives Ladybird over WebDriver BiDi through its own WebDriver service; the engine variant is in `crates/flashbrowse-core/src/engine.rs` and the launcher in `crates/flashbrowse-bidi/src/ladybird.rs` (`docs/ladybird.md`).
- **Blood Browser:** compatibility only, attached over `--cdp-url` or BiDi and never launched by an engine flag; the recorded run is in `docs/blood-browser.md`.
- **`setup --browser`:** `flashbrowse setup --browser chrome|firefox|blood|ladybird` installs the browsers flashbrowse drives, may be repeated or comma-separated, and installs managed Chrome alone without it (`crates/flashbrowse-cli/src/commands/setup.rs`).
- **Never block CSS:** `interceptor.rs` blocks trackers, fonts, and images (and AV in `text-only`), never JS or CSS. Blocking CSS leaks `display:none` / `visibility:hidden` elements into the AX tree.
- **Re-apply per-session CDP state on attach:** `Page.addScriptToEvaluateOnNewDocument` (`STEALTH_SCRIPT`) and `Network.setBlockedURLs` are scoped to CDP `sessionId`; `BrowserSession::attach` must re-apply both on every attach.
- **Ephemeral `ActionMap`:** Every `open` and `act` rebuilds `action_map`. Failed navigations (`chrome-error://` or empty semantic output) must call `invalidate_tree()` so stale IDs fail immediately with `ActionNotFound`.
- **Non-popup `<select>`:** `BrowserSession::select` uses `DOM.resolveNode` + `Runtime.callFunctionOn` so native dropdown popups never open and swallow input.
- **Screenshot readiness:** `images_ready` checks `img.complete` (not `naturalWidth > 0`) so broken images do not burn the timeout; `prepare_lazy_content_for_screenshot` must restore `window.scrollY`.
- **Resource policy precedence:** `--resource-policy` > `--full-render` / `--text-only` > `FLASHBROWSE_RESOURCE_POLICY` > `agent-default`; conflicting flags must fail loudly.
- **MCP URL allowlist:** `validate_mcp_url` permits only `http://`, `https://`, `data:`, and `about:blank` (`file://` stays CLI-only). MCP normalizes first (`resolve_mcp_url`) and applies the allowlist to the normalized value, so a bare host is judged as the `https://` host it becomes. Normalization never invents a scheme for input that already has one, so `file://` and `javascript:` are still rejected.
- **URL normalization boundary:** `normalize_url` (`url_norm`) is a boundary concern for `open`, `dump`, `bench` and MCP `browser_open` only. `BrowserSession::open` stays exact and never rewrites input. An unbracketed IPv6 literal is bracketed so it is a valid authority (`::1` becomes `http://[::1]`); a bracketed address is left as typed.

## Observability

- Every operation records a `MetricRecord` in
  `~/.cache/flashbrowse/metrics.jsonl` via
  `flashbrowse_core::observability::record_op`.
- Logs go to **stderr only** (stdout must stay pure JSON-RPC for MCP).
- `--log-format json` emits one JSON object per line.

## Release gates

- `cargo fmt --check`
- `cargo clippy --workspace --all-targets -- -D warnings`
- `cargo test --workspace`
- `node scripts/soak.mjs --minutes 5 --url <url>` (CI smoke); before a release,
  run a 30-minute sequential soak for Chrome and Firefox with the final binary
  and retain separate reports.
