# Architecture

flashbrowse is a Rust workspace split by responsibility. Each crate owns a
clear boundary, and larger components use submodules for related operations.
The layout follows Rust module conventions rather than forcing a web framework
pattern such as MVC onto a command-line and protocol client.

## Workspace crates

| Crate | Owns |
|---|---|
| `flashbrowse-cdp` | Chrome discovery and launch, CDP protocol wrappers, event delivery, and WebSocket or pipe transport |
| `flashbrowse-bidi` | Firefox discovery and launch, WebDriver BiDi protocol wrappers, event delivery, and WebSocket transport |
| `flashbrowse-core` | Browser session lifecycle, navigation, user actions, tree conversion, resource policy, stealth, and operation metrics |
| `flashbrowse-mcp` | MCP JSON-RPC framing, request handling, recovery boundaries, tool schemas, and tool handlers |
| `flashbrowse-cli` | Command-line parsing, command entry points, session-file persistence, and user-facing output |
| `flashbrowse-tls` | TLS trust configuration for encrypted `wss://` endpoints: the system roots, the bundled web roots, an optional CA file, and the explicit insecure mode |

Dependencies flow from the CLI and MCP crates into core, and from core into
the selected CDP or BiDi protocol crate. The CDP and BiDi transports both take
their TLS trust configuration from `flashbrowse-tls`, so one place decides how
an encrypted endpoint is authenticated and the two engines cannot drift apart.
Neither protocol crate depends on core or MCP. This keeps protocol mechanics
independent of browser-agent policy.

`EngineSession` owns an engine-neutral session and dispatches to Chrome CDP or
Firefox WebDriver BiDi. Chrome is the default; `--engine firefox` or
`FLASHBROWSE_ENGINE=firefox` selects Firefox. `EngineSessionConfig` wraps the
legacy `SessionConfig` and adds `firefox_path` and `bidi_url`. The public
`BrowserSession` name remains an alias for the concrete Chrome session for
source compatibility. CLI and engine-aware MCP entry points use
`EngineSessionConfig`; legacy MCP entry points that accept `SessionConfig`
continue to select Chrome. `--firefox-path`/`FIREFOX_PATH` selects a local
binary, while `--bidi-url` connects to a remote BiDi endpoint. Local Firefox
launches headless on `about:blank` with a managed profile; caller profiles are
not edited. The launcher does not set Firefox's removed
`remote.active-protocols` preference. CI uses Firefox 161.0 for integration
coverage; live regression coverage includes same-origin and cross-origin
iframes. There is no published matched performance or live-site accuracy report
for the two engines.

## Main module boundaries

### CDP client and browser launch

- `flashbrowse-cdp/src/transport.rs` owns request IDs, frame limits, connection
  setup, send operations, and the transport task. Its tests live in
  `transport/tests.rs`.
- `flashbrowse-cdp/src/launcher.rs` keeps launch options and exports the
  existing launch functions. `launcher/discovery.rs` locates Chrome,
  `launcher/profile.rs` handles profile setup and cleanup, `launcher/process.rs`
  owns the child-process guard, and `launcher/startup.rs` starts the browser and
  waits for its debugging endpoint.
- `flashbrowse-cdp/src/protocol/` groups typed CDP calls by protocol domain,
  including page, target, network, input, and accessibility operations.

### Browser behavior

`flashbrowse-core/src/session.rs` owns `EngineSession`,
`EngineSessionConfig`, shared configuration types, errors, and engine-neutral
state. `BrowserSession` is a compatibility alias for the concrete Chrome
session. The inherent methods are grouped by purpose:

| Module | Responsibility |
|---|---|
| `session/dispatch.rs` | Public `EngineSession` dispatch between Chrome CDP and Firefox WebDriver BiDi backends |
| `session/bidi.rs` | Firefox WebDriver BiDi session implementation (`session/bidi/*`) |
| `session/lifecycle.rs` | Launch, attach, detach, shutdown, and session recovery |
| `session/navigation.rs` | Open, history navigation, waiting, and settle decisions |
| `session/actions.rs` | Accessibility tree refresh and click, fill, select, key, and scroll actions |
| `session/tabs.rs` | Tabs, popups, isolated contexts, and live resource policy changes |
| `session/storage.rs` | Whole-state cookie and local storage export and import, uploads, and download state |
| `session/select.rs` | Native and framework combobox `select`, with its page scripts in `session/select_scripts.rs` |
| `session/tests.rs` | Session-level unit tests |
| `session/capture.rs` | Markdown, screenshots, emulation, permissions, and PDF output |
| `session/observability.rs` | Console, network, headers, and route operations |
| `session/settling.rs` | Shared network activity tracking and settle helpers |

The public session and configuration types remain exported from
`flashbrowse_core::session` and the crate root. The module split is intended to
keep that API stable while making implementation changes easier to locate.

Tree types and rendering are in `tree/node.rs` and `tree/formatter.rs`.
`tree/compressor.rs` coordinates AX tree conversion. The full-tree and pruned
algorithms live in `tree/compressor/full.rs` and
`tree/compressor/pruned.rs`. The renderer writes one of two grammars
(`tree::TreeFormat`): `text` (the default; 1.9.0 removed duplicates from it
and corrected the name it prints for a landmark, a labelled list and a named
node) and `compact`
(role codes, decimal ids, one-space indent). Both grammars are produced from the
same emitted `SemanticNode` list, so a change to compression reaches both, and
the compact path is covered by a test that decodes its lines back to the same
nodes the text path renders.

Compression has two important correctness constraints: retain every visible
text value at least once (a page that shows a string twice may render it twice;
no rule may remove the only copy), and assign output in document order rather than
Chromium's breadth-first AX array order. Do not trade either guarantee for
smaller output or faster settling. The duplicate-removal passes in
`compressor/pruned.rs` only ever skip a plain text line whose words an emitted
ancestor's line already prints; they never touch a line that carries an action
id, so every action keeps working.

### Other core modules

| Module | Responsibility |
|---|---|
| `driver/` | The engine seam: `BrowserDriver` with `CdpDriver` and `BiDiDriver`, per-frame sessions for out-of-process iframes, and the Firefox tree extractors `bidi_ax.js` and `bidi_closed_shadow.js` |
| `actions/` | Shared action helpers: `click.rs`, `fill.rs`, `keys.rs`, `scroll.rs` |
| `engine.rs` | Engine selection and engine-neutral types |
| `marks.rs` | Set-of-marks geometry and PNG label compositing |
| `markdown.rs` | Markdown extraction for `browser_extract_markdown`: a document-order walk that keeps every visible word, plus the page-text coverage it reports |
| `interceptor.rs` | Resource blocking: trackers, fonts, and images, plus audio and video in `text-only` |
| `resource_policy.rs` | `ResourcePolicy` parsing and precedence |
| `url_norm.rs` | Scheme-less URL resolution for `open`, `dump`, `bench`, and MCP `browser_open` |
| `paths.rs` | Cache, session, and file-root paths |
| `observability.rs`, `observability_session/` | Operation metrics and per-session console, network, and route state |

Unit tests live beside their component or in a sibling `tests.rs` module, for
example `session/tests.rs` and `tree/compressor/tests.rs`.

### MCP server and tools

- `flashbrowse-mcp/src/server.rs` exposes the server entry points.
  `server/framing.rs` reads bounded JSON-RPC lines and writes responses.
  `server/request.rs` handles protocol dispatch, while `server/recovery.rs`
  contains panic, timeout, cancellation, and session-recovery boundaries.
  `server/stdio.rs` owns process stdin and stdout integration.
- `flashbrowse-mcp/src/tools.rs` declares tool schemas, validates arguments,
  selects a browser session, and routes tool calls.
  `tools/session.rs` owns session selection and cleanup.
  `tools/actions.rs`, `tools/navigation.rs`, and `tools/files.rs` hold related
  tool handlers. `tools/args.rs` is the only way a handler reads its
  arguments: `Args` exposes typed reads by key and refuses a key the tool's
  `inputSchema` does not declare (a panic in a debug build, an internal error
  in a release build), so every key a handler reads is visible in
  `tools/list` and checked by validation.

Tool output and errors are returned through the MCP response. Logs go to
stderr. Keep stdout reserved for JSON-RPC frames.

### CLI

`flashbrowse-cli/src/main.rs` defines the CLI entry point and shared parsing.
Command implementations live in `flashbrowse-cli/src/commands/`, with one
module per command or closely related command support. Keep command-specific
behavior there rather than adding a large branch to `main.rs`.

## Change entry points

- **Add or change a CLI command:** update the argument definition in
  `flashbrowse-cli/src/main.rs`, implement it in `src/commands/`, and update
  `docs/usage.md`.
- **Add or change an MCP tool:** update the schema and dispatch in
  `flashbrowse-mcp/src/tools.rs`, place the handler in the matching `tools/`
  module, and add protocol or end-to-end coverage under
  `flashbrowse-mcp/tests/`. Declare every argument the handler reads, with
  its type and its range or closed set; the sweeps in
  `tools/argument_tests.rs` then cover it without a new test.
- **Add a CDP method:** place it in the protocol-domain file under
  `flashbrowse-cdp/src/protocol/`. Keep connection and framing details in the
  transport module.
- **Change browser behavior:** locate the relevant `session/` module and keep
  `BrowserSession` public behavior routed through the existing methods.
- **Change compression or rendering:** work under `flashbrowse-core/src/tree/`
  and preserve visible text, document order, action ID behavior, and settle
  requirements.

Tests follow the same boundaries. Unit tests are kept beside the component or
in a sibling `tests.rs` module. Larger MCP scenarios are grouped by behavior in
`flashbrowse-mcp/tests/mcp_stdio_e2e/`. Shared harness helpers remain in
`mcp_stdio_e2e.rs`.

## Review and verification

Run formatting, Clippy, and the workspace suite after code changes:

```sh
cargo fmt --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

Browser integration tests use Chromium when it is available. Contribution and
release checks, including the sequential soak and machine details to report,
are listed in [Contributing](../CONTRIBUTING.md).
