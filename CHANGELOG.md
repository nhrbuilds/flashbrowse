# Changelog - flashbrowse

All notable changes. Format: [Keep a Changelog](https://keepachangelog.com/en/1.0.0/).

## [1.15.0] - 2026-12-25

A minor release for Chrome scroll reliability, Firefox intercept and settle parity, stale-tree MCP scope, navigation identity fail-closed behavior, and installing the browsers flashbrowse drives.

### Fixed

- **Chrome scroll no longer hangs on `Input.dispatchMouseEvent` `mouseWheel`.** Viewport scroll uses the real viewport center, sends `mouseMoved` before the wheel, and falls back through `window.scrollBy`, element scroll, and `Input.synthesizeScrollGesture` with bounded CDP waits. Element-targeted `browser_act` scroll avoids the hung wheel path. `stress_mcp` scroll acts succeed again.
- **Firefox blocked requests are answered on a dedicated task.** The BiDi reader only enqueues blocked requests; a missing request id is counted and reported in navigate-timeout evidence.
- **A failed navigation clears `last_nodes` as well as the action map.** MCP refuses a section handle on a dead tree (while `browser_open` may still accept one on a fresh session).
- **Navigation identity `Unknown` fails closed** after short retries, except for empty documents such as `about:blank`, with `navigation_stale` on Chrome and Firefox.
- **Firefox settle waits for `frames.pending == 0`** using frame-walk counts from the BiDi accessibility fetch.
- **Ambiguous unbracketed IPv6 authorities such as `::1:8080` are refused** at normalization time; bracketed forms remain supported.
- **Compressor fallback trees are labelled informational** when parent links are invalid, so they cannot be mistaken for a normal actionable tree.
- **Screenshot prepare logs when the 200-image re-request cap is hit.**
- **Viewport scroll skips work on non-scrollable pages** and tries `window.scrollBy` before the CDP wheel path, which keeps MCP stress throughput on short documents within budget on loaded macOS Chrome hosts.
- **Firefox frame walks count skipped, pending, empty and walked frames** with the same pending window Chrome uses, so settle does not wait on hidden or finished frames.

### Changed

- **`FLASHBROWSE_NO_DEDUPE` warns once on stderr** when duplicate removal is turned off for the process.
- **CDP and BiDi transport errors map to stable MCP kinds** (`protocol_timeout`, `protocol_error`, `browser_unreachable`) instead of a generic `browser` class.

### Added

- **`bidi-closed-shadow.html` fixture** with per-engine expected trees that render identically on both engines, and interaction coverage for Firefox closed shadow text versus Chromium.
- **`interaction_surfaces.rs`** focused tests for shadow clicks, modal dialog save, open-shadow combobox, native dialog triggers, and the closed-shadow BiDi baseline.
- **`eval/urls/real-public-exclusions.json` and `REAL-PUBLIC-POLICY.md`** so dedupe sweeps name excluded hosts instead of treating them as unstable rotations.
- **Soak JSON `summary` block** (`label`, `gates_pass`, `gates_failed`, drift and error-rate headline fields) for quicker report scanning.
- **`eval/package-lock.json` and Playwright install notes** in `eval/README.md` for reproducible harness setup.
- **`flashbrowse setup --browser chrome|firefox|blood|ladybird`** installs the browsers flashbrowse drives. Without the flag setup installs managed Chrome and nothing else; the flag may be repeated or given a comma-separated list. Firefox comes from Mozilla's release archive and Blood Browser from its own release assets, each checked against that release's `SHA256SUMS`; Ladybird's pinned 2026.52.0 AppImage is checked against the digest its release manifest publishes and extracted without FUSE. Nothing is unpacked, moved into place or run before its digest matches.
- **Ladybird engine (`--engine ladybird`, experimental).** Drives Ladybird 2026.52.0 over WebDriver BiDi through its own WebDriver service, with `--ladybird-path`/`LADYBIRD_PATH` and `--ladybird-no-sandbox`. The features Ladybird does not implement are refused with a typed error, and nothing here runs in CI; see `docs/ladybird.md`.
- **`docs/blood-browser.md`** records one compatibility run of flashbrowse 1.14.1 against pre-alpha Blood Browser 0.1.1 with Google Chrome 159.0.8154.58 as the baseline: all 25 MCP tools and 387 calls returned the same outcome on both browsers, and the compressed trees were identical. Blood Browser is not an officially supported browser and is not in CI.

## [1.14.1] - 2026-12-24

A patch release for Firefox on Windows and for the test and CI harness around it.

### Added

- **A navigate timeout quotes Firefox's own stderr.** A navigation that times
  out inside `browsingContext.navigate` now appends the last 8 KiB the browser
  wrote to stderr, so a stalled load says what Firefox itself reported while
  waiting. `FLASHBROWSE_FIREFOX_LOG` selects a `remote.log.level` for the
  temporary profiles flashbrowse owns; only Firefox's case-sensitive level
  names are accepted and a caller's own profile is never modified. The Windows
  workspace tests set it to `Trace`.
- **A release tag must point at a green push CI run that executed every job.**
  The tag gate used to accept any successful `ci.yml` run for the commit,
  including the nightly audit, which runs no tests. It now requires the push
  run on the tagged commit with no skipped job, and names the run it accepted.

### Changed

- **Every macOS leg of a CI run queues behind the others in one concurrency
  group.** GitHub's hosted macOS arm64 runners cancelled queued jobs after 15
  minutes, so the macOS legs of the build + test, soak and release build jobs
  in `ci.yml` and of the build job in `release.yml` share one job-level
  concurrency group (with `queue: max`, so each waits its turn instead of
  replacing a pending job), while the ubuntu and windows legs run in parallel
  as before. Serializing the whole matrix with `max-parallel: 1` had pushed
  the build + test wall time to over two hours.

### Fixed

- **Firefox gets a real stdout pipe instead of `NUL`, which fixes the Windows
  content processes.** 1.14.0 launched Firefox with `NUL` for stdout; on
  Windows that is a character handle, and Firefox's launcher process only
  passes file and pipe handles to the browser, which then held a stale stdout
  handle number. Once the number was reused by a non-inheritable handle,
  Firefox's own `CreateProcess` for a tab subprocess failed with
  `ERROR_INVALID_PARAMETER`, the tab had no content process, and `open` waited
  out its timeout of 60 seconds on two attempts on `about:blank`. The launcher
  now gives Firefox a piped stdout on every platform and drains it for the
  life of the process with a fixed 8 KiB buffer, so the browser's standard
  output stays valid and its children start.
- **The tests' loopback fixture servers keep accepting after an aborted
  connection.** Each fixture server used to end its accept loop on the first
  error that was not `WouldBlock`; Windows reports an aborted pending
  connection as an error, so one abandoned Firefox preconnect stopped the
  server and the navigation that followed waited for a response that never
  came. The accept policy now lives in one `flashbrowse_bidi::test_support`
  helper that retries every such error, reports the first one to stderr and
  serves each connection on its own thread, and 21 test servers in
  `flashbrowse-core` and `flashbrowse-mcp` use it.

## [1.14.0] - 2026-12-23

### Added

- **A cloud metadata address is refused by the MCP server.** The instance
  metadata service answers on `169.254.169.254`, and its answer is the
  instance's temporary credentials: a page an agent is told to read can carry
  that address, and `browser_open` used to fetch it. The policy refuses the
  link-local ranges (`169.254.0.0/16`, `fe80::/10`, `fd00:ec2::254`,
  v4-mapped spellings), the Alibaba Cloud address `100.100.100.200` and the
  names the services answer on (`metadata.google.internal`, `metadata.goog`,
  `instance-data`), on both engines and before a browser is launched. It sits
  beside the `file://` rule in `flashbrowse_core::url_norm` and has the same
  kind of opt-in: `--allow-link-local` or `FLASHBROWSE_ALLOW_LINK_LOCAL=1`,
  the flag winning over the variable. RFC1918 addresses and `localhost` stay
  reachable, and the CLI is unaffected. `SessionConfig::allow_link_local` is
  the new field the switch fills in.
- **An action on a tree that moved is refused instead of landing on a
  neighbour.** `open` prints action ids that a later `act` re-derives from the
  live page in another process, and the numbers are positional: a page that
  gained or lost an actionable element between the two calls hands every
  number below the change to a different element, and the action used to be
  performed with no error. The action-space snapshot now carries the ordered
  ids of the tree it was taken with, and the rebuild the next process runs
  before acting compares the list it derives against it. A mismatch is an
  `action_tree_moved` refusal that says how many ids the page carried then and
  now, or which position names another id, and asks for a fresh `open`.
  Only ids are compared, never page text, so a ticker or a live row that
  changes without moving an id still acts; the check covers the first rebuild
  of the re-attached process, because every later tree is one that process
  printed itself. An action that names no element (a key press, a viewport
  scroll) is not refused: it cannot land on the wrong one.
- **An MCP error carries a stable class.** A client had to match message text
  to tell "browser gone" from "timeout" and a refused action from a crashed
  tool. Every `-32603` response now carries `error.data.kind`: a session
  failure keeps its own class (`browser`, `browser_unreachable`, `timeout`,
  `action_not_found`, `action_tree_moved`, `navigation_stale`,
  `target_not_found`, `request_too_large`) and a timeout, a panic, a
  cancellation and an input/output failure name themselves. `invalid_params`
  is still `-32602`. The message is unchanged for people; the class is the
  part a program branches on.

### Changed

- **Two public-surface changes, named plainly.** `SessionConfig` gains
  `allow_link_local: bool`, false by default. `SessionConfig` is not
  `#[non_exhaustive]`, so a caller that builds it as a literal without
  `..Default::default()` must add the field; every caller in this workspace
  goes through the default. `CoreError` gains `ActionTreeMoved { detail }`,
  the typed refusal described above. `CoreError` is `#[non_exhaustive]`, so a
  caller that matches it keeps compiling; one that matches every variant with
  no wildcard must handle the new one.
- **The token budget's estimate charges what a long letter run costs.** A run
  of six or more letters that is at least four fifths capitals is charged
  0.625 token per character when it holds a vowel and 0.9375 when it holds
  none, instead of the 0.25 a word-shaped run costs: a caps code word measures
  0.45 token per character and a consonant cluster 0.88, so a page of licence
  keys, SKUs or base32 ids was under-counted by 15 to 42 percent and could
  exceed its `auto_outline_tokens` (853 real tokens against a 776 budget, with
  nothing in the payload saying so). The documented bound changes with it: the
  published model is never below the real count on every recorded tree under
  `tests/expected_trees` (`tests/estimator_corpus.rs`, 236 trees), and
  over-counts the dearest of them, a non-Latin script page, by 2.25 times. The
  calibration test's own ceiling is unchanged for prose.
- **A page that cannot continue says so instead of printing a cursor.** A
  payload with content left reports `next_page: None` only when no page can
  carry the next line, and the footer then names the budget that would; a
  page whose own footer does not fit keeps its cursor and the call that
  follows answers with the refusal. A cursor past the last line ends the walk
  with `next_page: None` rather than naming itself, and the "n of m lines"
  count no longer includes the container lines the page repeats for context.
- **The declared minimum Rust is enforced, and a release tag is gated on green
  CI.** `rust-version = "1.98"` was a promise no job checked, and the release
  workflow published on any `v*` tag whether or not the commit had passed
  anything. A CI job now reads the number out of `Cargo.toml`, installs
  exactly that toolchain and runs
  `cargo check --workspace --all-targets --locked`, and the release workflow
  gains a gate that refuses a tag whose commit is not on `main` or has no
  successful CI run, before it builds an asset.
- **The Windows handle wrapper is pinned and its reason is written down.** The
  launchers clear the inherit flag on the parent's standard handles so the
  browser cannot keep the parent's output pipe open, and the one Win32 call
  that does it is unsafe code that both launcher crates forbid, so the safe
  wrapper stays rather than being replaced. It is pinned to `=0.1.1` and the
  manifests say why: the crate declares the workspace minimum, and an exact
  pin means a later version cannot raise that floor without a deliberate edit.

### Fixed

- **The pager no longer stalls mid-walk, and a larger budget no longer
  delivers fewer lines.** When the one coarse block a plan delivered
  overflowed the footer reserve, the cut popped it, came out empty and
  answered with the header and `next_page: 1`: a client following the cursor
  looped forever, and one that stopped at `next_page <= cursor` believed it
  had the whole tree. On the `iana-example-domains` fixture at a 132-token
  budget, 33 of 44 lines were reachable by no cursor, and the same tree
  delivered 4 lines at 60 tokens and none at 70. The cut now retries at a
  smaller body budget, which makes the plan descend into the section instead
  of taking it whole, and the largest budget that fits is found by bisection,
  so the ladder is monotonic. `tests/pager_walk.rs` walks every recorded page
  at 18 budgets, asserts every page is exactly its slice of the tree, that the
  slices tile the tree in order, and that a larger budget never delivers
  fewer lines.
- **`flashbrowse update` verifies the archive against the release's
  `SHA256SUMS` before it replaces the executable.** The updater installed
  whatever bytes the download served, while `install.sh` had always refused an
  archive it could not verify. A missing `SHA256SUMS`, a file with no entry
  for the archive, and a digest that does not match all refuse with the
  expected and actual digests and nothing is installed;
  `FLASHBROWSE_SKIP_CHECKSUM=1` installs unverified with a warning, the same
  escape hatch the installer has.
- **A credentialed URL no longer reaches a navigation error or a log line.**
  The stale refusal kept the URL as it was requested, two tracing lines
  printed it, and the settle evidence and the no-content refusal printed the
  URL the browser was showing, so `open https://user:secret@host/page`
  against a server that answers `204` put the password into the model's
  context and into stderr. Every one of those goes through the tested
  redaction helper now: the userinfo and a token-shaped query value are
  removed, the host and the path stay. The credential-name list also covers
  the vendor spellings `access_key`, `key_id`, `api_secret` and `sigv4_id`,
  which were neither redacted nor refused before. The stale refusal was also
  repeating its own opening sentence; it says it once.
- **The lock no longer pins two yanked crate versions.** `serde 1.0.229` and
  `pin-project-lite 0.2.17` had both been withdrawn upstream (2026-07-18 and
  2026-02-27, and the next `pin-project-lite`, 0.2.18, with it), so every CI
  leg and every release archive was built against versions a fresh resolution
  would not pick: serde and serde_core move to 1.0.230 and pin-project-lite to
  0.2.19, which is what a user installing from crates.io already got.
- **The README and the release docs say what is actually published.** They
  claimed the current release was v1.12.2 and that nothing was on crates.io
  while the release page and all six crates were at 1.13.0,
  `docs/releases.md` had no v1.13.0 row, and `docs/limitations.md` and
  `docs/plans.md` repeated the stale claims. All four are corrected, the npm
  wrapper's lag behind the native release is stated, and `RELEASE.md` gains a
  checklist step that greps the docs for the previous version so the prose
  cannot fall behind again.
- **The CDP launcher steps around a colliding profile directory instead of
  deleting or adopting it.** The candidate name is predictable, so a
  directory or symlink that already sat at that path was removed (deleting
  something this process did not create) or adopted by the fallback. The
  launcher now keeps the policy the Firefox launcher already documents: a
  non-recursive create, anything present is a collision to step around, and
  the error names the path when every candidate collides.
- **A kill no longer follows a reused process id.** Both launchers signalled
  the recorded process group before checking the child, so a browser that had
  already exited and whose pid had been reused got an unrelated process group
  killed. The exit status is reaped first, and a reaped child skips the tree
  kill.
- **The two transports read JSON frames at the same nesting depth.** CDP used
  120 and WebDriver BiDi 128, so the check for one engine accepted a frame the
  other refused. Both use the same named limit, and a test in each crate pins
  it.

## [1.13.0] - 2026-12-20

### Added

- **A token budget that spends the ceiling instead of falling off a cliff.**
  `--auto-outline-tokens N` and `auto_outline_tokens: N` keep their names and
  now return the largest payload that fits, walking a ladder in the order of
  what a caller loses: the grammar they asked for, then the compact grammar,
  then the same content without optional annotations, then a page of whole
  subtrees cut at a subtree boundary. `SnapshotMeta` gains `truncated_by`
  (which rung produced the payload), `next_page` (the line the next page
  starts at) and `omitted_optional` (annotations the lean rung dropped), and
  the MCP snapshot report carries all three. `SnapshotOptions` gains `page`,
  the cursor a paged payload reports, exposed as `--page N` on `open`, `dump`
  and `act` and as `page` on the tree-returning MCP tools. On the Wikipedia
  article fixture a 35,000-token budget now returns 2,678 of 3,498 lines
  instead of a 2,593-token outline.
- **A gate that catches visible text the compressor dropped on a real page.**
  The accuracy rules were checked against the local fixture pages and by
  scripts that need a browser and a live site, so a compressor change that
  lost text on a real page had nothing to fail: the local corpus does not
  contain the shapes that break (a link whose name is a word of a neighbour's,
  a layout table, a paragraph whose name repeats a word of its own text).
  `crates/flashbrowse-core/tests/text_recall.rs` now runs the compressor
  against the accessibility trees of recorded real pages, offline and in
  under a second, and fails with the lost texts and their place in the tree.
  A new page joins the corpus with
  `node scripts/record-ax-fixtures.mjs --url <url> --name <name>`.

### Changed

- **The token count a budget is compared against is a ceiling, not a guess.**
  `estimated_tokens` and the budget comparison used `characters / 4`, which
  under-counted real payloads by up to 25.6 percent: on the Wikipedia fixture
  the estimate was 32,251 tokens for a payload of 43,324, so every budget
  between the two was exceeded with nothing in the payload saying so. Both now
  use `flashbrowse_core::estimate_tokens`, a cost model calibrated against
  `cl100k_base` that charges each character class, script and line at or above
  its measured cost. It never reports less than the real count and over-counts
  a recorded page by 1.10 to 1.48 times.
- **The crates can be published on crates.io.** Every inter-crate dependency
  now carries the workspace version beside its path, each crate has a
  description, a README, keywords, categories and a documentation link,
  `rust-version = "1.98"` is declared, and `flashbrowse-core` excludes its
  recorded accessibility trees from the package. The CLI package is named
  `flashbrowse` (the binary already was), so `cargo install flashbrowse`
  installs it.
- **The published API is the part this project will keep.** The engine driver
  seam, the interceptor, the action-ID bookkeeping, the emulation override
  scripts and 151 internal item declarations are no longer public; the types a
  sibling crate needs in a return position stay reachable but are hidden from
  the documentation, and so do the protocol mirrors of both engines. Public
  enums and the result types an engine fills in are `#[non_exhaustive]`. The
  option structs the CLI and the MCP server build stay literal-constructible.
- **A crate can depend on this one without a self dependency.** `test_support`
  in `flashbrowse-cdp` no longer sits behind a feature: it needs no optional
  dependency, and the feature existed only so this crate's own tests could turn
  it on through a self dev-dependency, which cannot be published. The
  dev-dependency from `flashbrowse-core` to `flashbrowse-mcp` formed a cycle
  that blocked publishing in either order; the three MCP server tests that
  needed it live in `flashbrowse-mcp/tests/server_framing.rs`.

### Fixed

- **A budget below the whole tree no longer returns an outline bigger than the
  budget.** When even one line did not fit, the old renderer answered with the
  structural outline whatever its size: a 40-token budget on a 419-line page
  returned 31 lines and roughly 350 tokens. That case now returns the header
  and a note naming the smallest budget that would render a line, and every
  budget above it returns a payload inside the ceiling.
- **The token gate reads the rendered tree the way a reader reads it.** The
  rule that decides whether a visible text survived compared the rendered
  line with the raw text, so a non-breaking space inside a link name, a line
  break the renderer escaped as `\n` and a quote it escaped as `\"` all
  read as a lost text: 1,301 strings on 58 real pages that the tree carries.
  The rendered side is read back and the whitespace is collapsed on both
  sides now, and the rule lives in one place (`scripts/text-recall.mjs`) that
  a CI test asserts.

## [1.12.2] - 2026-12-19

A patch release for the marked capture's omission count.

### Fixed

- **A marked capture counts every action ID it does not mark.** The omission
  count was the number of IDs past the 500-box cap, so an element with no
  measurable box and an element outside the captured region were in neither
  the mark list nor the omitted count: a 600-button page whose capture showed
  417 of them reported 100 omitted instead of 183, and the picture looked
  complete. The count now comes from the picture, so
  `marks.len() + omitted` is the size of the action map the capture was taken
  from, on both engines.

## [1.12.1] - 2026-12-18

A patch release for Firefox startup and navigation on a loaded host.

### Fixed

- **The Firefox end-to-end test server keeps accepting after an aborted
  connection.** Windows answers a connection a client aborted before the
  accept with an error, and Firefox aborts the speculative connections it
  opens, so one such connection used to leave the test server accepting
  nothing: the next navigation connected, was never answered, and its document
  stayed `about:blank` with no load event. The server now keeps accepting until
  it is asked to stop.
- **A Firefox launch no longer fails when the browser never yields a usable
  tab.** A browser that discarded every candidate context for the whole startup
  budget failed the session with a bare protocol error that said nothing about
  what was tried. The failure now carries the attempts in order, and a browser
  flashbrowse launched is replaced once when its startup never yields an
  addressable context. An attached browser is never replaced.
- **A tab a launch had to create in the background is brought to the front
  before its first navigation.** Nothing else activates such a tab, and a
  hidden tab is one shape a stalled load takes. A navigation that still times
  out now says whether the retry's activation worked and how many requests the
  browser reported since the navigation was sent, which tells a navigation the
  browser dropped from one that nothing answered.

## [1.12.0] - 2026-12-16

A correctness and performance release for the native browser controller, with
one session-file format and one opt-in structural reading mode. The fidelity
gates now measure the text the tree actually renders, all 59 corpus fixtures
render identically on Chrome and Firefox after action-ID normalization, and
the dense compressor is about ten times faster on the approved table probe.

### Added

- **Opt-in outline mode.** `open`, `dump`, and `act` accept `--outline`,
  `--auto-outline-tokens N`, and `--section sN`. The nine tree-returning MCP
  tools accept the matching `outline`, `auto_outline_tokens`, and `section`
  arguments. An outline keeps structural sections and headings, reports exact
  line, text, action, and token omissions, and preserves the complete action
  map. A section handle drills into the same tree without renumbering it.
  Default output does not enable outline mode.
- **Session schema v4 and persistent document identity.** Session files carry
  action-ID blocks and the settled document identity. An attach that sees the
  same document skips the redundant popup settle, while a reload, popup, new
  tab, or changed time origin still waits in full. An action that navigated
  clears the identity, so the document it landed on is never treated as
  settled, and the skipped wait is re-proved after the tree fetch. Schema v3
  files migrate without making existing action IDs collide, and a record
  written by a newer build is refused instead of being rewritten without the
  fields this build does not know.
- **Release checksums and platform checks.** The release workflow publishes
  `SHA256SUMS` and a manifest with per-asset digests and measured glibc floors.
  Both installers verify the archive before installing it. The shell installer
  also refuses an unsupported glibc before download, and the PowerShell
  installer uses a randomized temporary directory.

### Fixed

- **Fidelity and stability gates.** Raw names and rendered trees are normalized
  identically, including non-breaking spaces and escaped newlines. Control
  values and `aria-label` parents are checked rather than excused. Settle
  stability hashes ignore intentional session action-ID growth but retain every
  other byte. The fake-LLM eval expects all 24 exposed tools.
- **Scopes after an action.** A `target` that an action removed, or a
  `section` an action removed or renamed, answers with the whole page and a
  note saying the action ran, instead of a success whose body holds no tree.
- **Reading modes and totals.** Compact outline mode keeps the `@sN` handle on
  an unnamed landmark, `section` with `max_depth` counts levels below the
  section, and a scoped snapshot reports the size of the tree it came from
  rather than zero. `dump --format raw` and `--format fidelity` refuse
  `--section`, `--outline` and `--auto-outline-tokens` instead of accepting and
  ignoring them, and `browser_tabs` refuses those arguments where it renders no
  tree.
- **Markdown accounting.** The hidden-word count is the text the payload left
  out, counted once: a `visibility:hidden` wrapper no longer reports the
  visible descendant it re-admits, and a nested hidden block is not counted
  again for every level above it.
- **Tree content and action references.** Table-row references move with their
  document's action-ID block without rewriting literal cell text.
  Contenteditable hosts are addressable textboxes. Input values and long names
  are rendered whole and escaped once. Repeated words survive except for the
  spinbutton case they belong to. Hidden subtrees do not leak into derived
  names, while visible text behind presentational wrappers, in labelled
  containers, in frames, and beside links survives. Image alt text is not
  duplicated, unnamed links do not leave dangling row references, and compact
  headers and text quotes round-trip correctly. The dense compressor renders
  the same tree as the sparse path it replaced, including a cell whose text
  child is hidden.
- **Markdown visibility.** `<pre>` and code keep their visible whitespace and
  fence length. Hidden captions, rows, and other invisible content stay out,
  visibility overrides work, and coverage compares against visible body text.
- **Chrome actions and sessions.** Clicks use the emulated viewport rather than
  a hard-coded 1280x800 limit. `opacity: 0` alone no longer makes a control
  unactionable. Selector matches retain their frame session, stale action maps
  are invalidated after failed rebuilds on both engines, geometry uses all four
  transformed corners, stale profiles are checked for live owners, presigned
  URL parameters are redacted, returning to a popup's opener no longer
  refocuses that existing popup on the next action, and the dead Firefox
  experimental switch is gone.
  An `act` that re-attaches also keeps a `FLASHBROWSE_WSS_CA_FILE` value, which
  it used to drop. WebSocket Chrome launches (used on Windows and for
  persistent sessions on every platform) now honor `FLASHBROWSE_CHROME_VARIANT`
  through the same discovery path as pipe launches instead of falling back to
  `chrome-headless-shell`.
- **Firefox extraction and targeting.** Depth-limited walks report omitted
  nodes and visible text in both the tree and snapshot metadata. SVG style text,
  inert content, hidden pseudo-elements, and wrapping-label duplicates stay
  out. Selector counts and backend IDs aggregate across frames. Custom
  comboboxes, slots, layout tables, preformatted text, named sections, grid
  cells, row headers, ARIA role tokens, SVG roots, and ARIA values follow the
  same rules as Chrome. Firefox startup context acquisition (`getTree` and
  `browsingContext.create`) now shares one exponential-backoff retry loop
  aligned to the 60 s `STARTUP_TIMEOUT` for `DiscardedBrowsingContextError`
  (Mozilla Bug 1935104 / Bug 1932916, Puppeteer #13360) without retrying
  unmarked `no such frame` errors.
- **A navigation the browser dropped no longer stalls the session.** Chrome can
  start with its network service crashing and restarting (Windows CI run
  49980293653 logged it at every launch, before flashbrowse's first command),
  and a navigation issued while the service is still restarting returns a
  loader id and then does nothing: no request reaches the server, no lifecycle
  event arrives for that loader, and the settle spent its whole deadline on
  `about:blank`. A launch now proves the network service serves a request
  before the first real navigation, by navigating a throwaway target to a
  loopback server the probe starts itself, retrying inside a bounded budget and
  relaunching a browser flashbrowse launched at most once. An attached browser
  is never probed, navigated or relaunched. The settle also stops waiting out
  its whole deadline for a navigation that demonstrably never reached the
  network and re-issues it once, and that re-issue no longer deadlocks on the
  render lock the first attempt already holds. A settle failure now reports how
  many requests the browser reported since the navigation was sent.

- **A Firefox navigation that never reports its `load` event says why.** A
  `browsingContext.navigate` that runs out of its budget on both attempts used
  to fail with a bare method name, which cannot tell a context Firefox replaced
  from a document that never committed or a frame that never settled. The
  failure now carries whether the context is still in the tree, what the tree
  lists, and what the document reads. The one retry also activates the context
  first, because the startup escalation creates `background: true` tabs and
  nothing else brings the session's own context to the front.

### Performance

- **Dense compression.** String IDs are mapped to dense indices once, child
  links use flat vectors, roles and names are borrowed, and simple table cells
  are written directly into row buffers with their source indices. The
  91,500-node table probe improved from a 314.34 ms median to 31.16 ms, about
  10.1x. The 29,991-node probe finished in 3.99 to 4.88 ms after warmup.
- **Browser hot paths.** Chrome combines its DOM-only probes and bounds mark
  geometry reads. Firefox caches style and pseudo-element work and batches
  rectangle reads by browsing context. Blank frames no longer pay the pending
  wait, settle naps use only the remainder of the quiet window, and formatter,
  Markdown, and marks hot paths avoid quadratic work. Quiet windows and settle
  acceptance predicates are unchanged.
- **Core-only release optimization.** `flashbrowse-core` builds at opt-level 3
  while the rest of the release keeps the size-oriented profile. The measured
  corpus speedup and binary-size tradeoff are recorded in `docs/benchmarks.md`.

### Verification and documentation

- The expanded engine-parity test discovers every fixture and has an empty
  known-difference allowlist. All 59 fixtures agree on Chrome and Firefox after
  action-ID normalization, and both recorded-tree corpora were regenerated and
  reviewed. The release documentation covers schema v4, outline mode, the new
  gates, installer requirements, historical benchmark reports, and the dense
  compressor measurements. The v1.8.0 verification document moved to
  `docs/history/verification-v1.8.0.md`.

## [1.11.0] - 2026-12-13

Two fixes in the auth path, and a release that states the limits it did not close.
Wrong credentials used to be answered until the browser gave up, and a second
authenticated open on one session used to be answered by the first open's
credentials. Both now have a test that fails without the fix.

### Changed
- **`http_auth` answers a challenge once and refuses a re-challenge.** The
  session used to reply to every `Fetch.authRequired` with the configured
  credentials, so when the server refused them Chrome re-challenged the same
  request until it gave up with `net::ERR_TOO_MANY_RETRIES`, and the caller saw
  a navigation failure that named neither the request nor the credentials. The
  session now answers each request once, cancels a re-challenge with
  `Fetch.continueWithAuth` and `CancelAuth`, and reports `HttpAuthRefused` with
  the number of refused requests, saying that the credentials were refused. On
  the previous code the test that proves it fails with `the session must stop
  answering a refused challenge, saw 31 refusals`, and a replay that restores
  the old behaviour reproduces the same count.
- **The credentials belong to the origin the caller named.** The answerer reads
  the origin out of the `Fetch.authRequired` event and answers only a challenge
  Chrome reports as coming from the same origin as the URL passed to
  `open_with_http_auth`. A navigation to another origin, whether it is a plain
  `open` or a subresource, is never answered with them; a challenge reported as
  coming from a proxy is left alone, because the proxy is a different
  recipient. A later `open` of the same origin is still answered, so a reload
  and a late subresource keep working. Under `Basic` a second challenge for the
  same request is a refusal and is cancelled; under any other scheme a request
  is answered up to four times, which covers a Digest nonce refresh and an NTLM
  handshake without letting a server loop.

### Fixed
- **One authenticated open owns one challenge answerer.** The task answering
  challenges was spawned per call and detached, so it kept its subscription and
  its copy of the credentials after the call returned. A second
  `open_with_http_auth` on the same session was then answered by the first
  call's credentials, and a correct second pair was reported as refused. The
  session now holds that task, aborts it before spawning the next one, and
  aborts it on shutdown. `a_second_call_answers_with_its_own_credentials` fails
  on the previous code with `HttpAuthRefused { refusals: 1 }`.
- **A navigation whose load event waits for a frame is accepted once the frame
  has arrived.** A top-level `load` event waits for subframes, so on a loaded
  Windows runner `browsingContext.navigate` outlasted its 30 second budget twice
  for a page whose document was already there (run 49157108018,
  `firefox_tap_over_a_frame_reaches_the_frame` at `emulation.rs:1030`,
  `open the frame page: Bidi(Timeout { method: "browsingContext.navigate" })`).
  A timeout is now followed by a probe of that context: the navigation is
  accepted only when the requested URL committed, the document is past
  `loading`, and no child frame is still loading, which the probe tells by a
  frame whose document is still `about:blank` while its `src` is not. Frames get
  a three second grace to settle. A page that never commits, or a frame that
  never settles, is still reported as the timeout it was, because accepting
  either would hand back a tree with that frame's text silently missing.
- **A discarded tab creation is retried for five seconds, however many discards
  arrive.** Windows CI answered `DiscardedBrowsingContextError` to a creation
  twice in a row on a loaded runner (run 49120710777), spending the single retry
  1.9.1 shipped, and then three times in a row on a cold one (run 49141341350,
  `firefox_bidi.rs:1636`, `launch Firefox: Bidi(ProtocolError { method:
  "browsingContext.create", error: "no such frame", message:
  "DiscardedBrowsingContextError: BrowsingContext does no longer exist" })`). A
  count is the wrong bound for a browser that is still starting: what it needs
  is time. A creation is now retried while that error arrives, with pauses of
  100ms, 200ms, 400ms and so on, until five seconds have been spent, and then
  the error is reported exactly as before. Nothing else retries: a `no such
  frame` without the marker is sent once, and a scripted sender proves both the
  browser that settles and the browser that never does.

### Tests
- **A basic-auth challenge, both directions, against a server that really
  challenges.** The fixture server counts challenged, authorized and refused
  requests. With the right credentials the test asserts that a challenge was
  issued before the page was reached, so the page was protected; with the wrong
  ones it asserts that the protected content is never shown, that exactly one
  refused request reaches the server, that the error names the credentials, and
  that the call finishes inside 30 seconds instead of hanging. The exact count
  comes from ten runs of that test alone, which all passed at it.
- **The error shapes beside the Firefox launch retry, against a live browser.**
  A context created against a closed reference is `no such frame` without
  `DiscardedBrowsingContext`, and it is still `no such frame` three seconds
  later, so retrying that shape cannot help; a tab is created after it. This
  proves what the retry must not answer, not the discard itself.

### Known limits
- **The launch retry is not proved against a real discard.** It is proved at
  the protocol boundary by eight unit tests against a scripted sender, its
  neighbouring error shape is proved against a live Firefox, and its bound is
  proved by the two failures Windows CI recorded, but no test forces Firefox to
  discard a browsing context: the browser does that when it unloads a tab
  itself, and WebDriver BiDi has no command that asks for the state. Six routes
  were tried against Firefox 162.0, including a graceful restart with lazy
  session restore and memory pressure with tab unloading enabled, and each one
  returned a live context.
- **The frame completeness note can call a loading frame empty.** A child frame
  that is still arriving is reported in the `empty` bucket because a two second
  budget expired, not because the frame has no document. The cause is a timer
  in `pending_or_empty`; asking the frame's own document fixed the label but
  changed how long the settle loop takes, so `open` failed on a page with a
  stuck frame and the change was reverted. The fix belongs to the settle loop,
  which needs an issue first.
- **The storage-state download flake reproduced in CI, and the test now waits on
  the download rather than on a deadline.** Twelve runs under four busy cores on
  one machine never failed, but the ubuntu job in run 49157108018 did: the 20
  second wait expired with `received_bytes` at 0.0 and the state `inProgress`.
  The fixture's response was well formed, with `Content-Length`, a
  `Content-Type`, `Content-Disposition` and `Connection: close`, so the deadline
  was the test's assumption about the runner and not the download's own limit.
  The test now polls `browser_downloads` until the state is `completed`, for up
  to two minutes, and reports the bytes at the half way point so a transfer stuck
  at zero is distinguishable from a slow one. The assertions are unchanged: the
  state must be `completed` and the bytes must be on disk.

## [1.10.0] - 2026-12-13

A gate for the promise the tool makes: a page's visible text is never lost from
the tree. The fixture corpus, the token gate and the fidelity checks count what
a tree covers, and none of them can say what the tree of a given page looks
like, so a change could reword, re-nest or drop a line and still pass. Every
fixture page now has a recorded tree, per engine and per grammar, and the suite
fails when a rendered tree no longer matches the one recorded.

### Added
- **An expected accessibility tree corpus.** 59 pages: the 34 fixtures the
  gates already used, plus the 25 pages independent reviewers wrote while
  finding the 1.9.0 text-loss defects, which now live in
  `crates/flashbrowse-core/tests/fixtures/review/`. Each page has a recorded
  tree per engine and per grammar under
  `crates/flashbrowse-core/tests/expected_trees/`. The test renders the page
  once and both grammars from that read, replaces the throwaway server port
  with a token, and compares the whole tree, so a dropped node, a renamed
  node, a lost action id, a re-nested block and a reworded line each fail with
  the page, the grammar and the first line that differs. Chrome and Firefox
  have their own expectations: they do not expose the same wrappers, and an
  expectation loose enough to serve both would hide an engine-specific drop.
- **Recording an expectation is deliberate.** The test fails when a page has no
  recorded tree, so a new fixture cannot enter unrecorded. Recording needs
  `FLASHBROWSE_UPDATE_EXPECTED=1`; any other value is refused rather than read
  as "on". It rewrites the same files, so a regeneration shows up as a diff of
  the pages that changed.

## [1.9.1] - 2026-12-13

A patch release. One product fix, a Firefox tab launch that retries once when
the browser discarded the context it was about to use, and two tests that a
loaded machine could fail. The frame completeness note is unchanged in
behaviour; what changed is what this tree can prove about it.

### Fixed
- **A Firefox tab launch that loses its browsing context retries once.**
  Firefox can discard the browsing context a session is about to create while
  the session opens, and BiDi answers `no such frame` with
  `DiscardedBrowsingContext` in the message. The launch now waits 100ms and
  asks once more. Only that error with that message retries, and only once: any
  other error, and a second discard, is reported exactly as it was before, so a
  browser that cannot create tabs still fails the session instead of hiding it.
  Four unit tests cover the retry, the one-retry limit, the error that is not
  retryable and the second discard.

### Tests
- **The nested-frame test waits for the text instead of the race.**
  `a_frame_nested_in_a_cross_site_frame_is_read_but_not_actionable` asserted on
  a single snapshot taken while the grandchild frame was still committing, so a
  loaded machine failed it. It now asserts the outer frame on the first read
  and then waits up to 5s for `GRANDCHILD-FRAME`, panicking with the tree it
  saw. No assertion was weakened: the same claims are made, on a tree that has
  settled.
- **The storage-state export test waits 20s for the download, not 5s.**
  `test_mcp_storage_state_import_export` waits for a downloaded storage-state
  file, and the wait was raised from 5s to 20s. This is margin, not a
  reproduced flake: the test passed every run made while preparing this
  release, in 1.3s to 1.4s. The assertion is unchanged.
- **The frame completeness note is proved by a fixture.** A same-origin iframe
  that carries a `title` and whose document is an empty body makes
  `browser_open` print the note in its `empty` bucket, so the line is covered by
  a real render and not only by the unit tests of `frame_note`. `dump` does not
  carry the line: it renders the nodes it collected directly and never calls the
  session rebuild that writes it.

## [1.9.0] - 2026-12-10

A smaller tree for the same page. The default `text` grammar keeps the same
`Title:`/`URL:` header and the same `Role: "name"` lines, so a consumer that
parses `Text: ...` / `[3] Link: "..."` keeps working. There is one default
behaviour change, duplicate removal, plus a correction: the text inside a node
the page gave a name now stays in the tree, and a landmark or a labelled list
prints the name the page gave it, both of which 1.8.2 dropped. A line the
compressor used to print twice now prints once, and a plain text line repeating
the page title is no longer printed under the header that already carries it.

On the fixture corpus (34 pages) the tree costs 343 fewer cl100k_base tokens
than 1.8.2, 10,820 against 11,163. The saving is the duplicate removal: with
`FLASHBROWSE_NO_DEDUPE=1` the same pages cost 15,037, so the passes it turns off
account for 4,217 tokens while what ships is 343 under 1.8.2, because 1.9.0 also
prints lines 1.8.2 dropped (a landmark's name, the text inside a named node).
An earlier draft of this entry attributed 106 tokens to the duplicate removal;
that was measured before the switch covered every dedupe pass. The opt-in
`compact` grammar costs a further 13.7 percent on the same corpus (9,336
cl100k_base tokens against 10,820 for the text grammar).

What the token gate proves, and what it does not. It fails the build when a
visible string the page shows is missing from the tree, when a fixture carries
more duplicate strings than its recorded 1.8.2 baseline, or when a fixture
costs more tokens than that baseline. It does not prove that every string
appears exactly once: duplicates 1.8.2 already printed are still printed (4 on
`index.html`, 4 on `forms.html`, 5 on `multi-form.html`, 2 on
`console-network.html`), because a page can show the same string in two places,
and the gate only requires that 1.9 adds no duplicate 1.8.2 did not have.

### Added
- **A compact tree grammar, opt-in.** `--tree-format compact` (or
  `FLASHBROWSE_TREE_FORMAT=compact`, or `tree_format: "compact"` on an MCP
  tree tool) writes the same nodes, in the same order, with the same action
  ids and states, as role codes, the same decimal identifiers and a one-space
  indent behind a single `# fb2 | url | title` header. On the test fixture
  corpus it costs 13.7 percent fewer cl100k_base tokens than the text grammar
  (9,336 against 10,820). The default stays `text`, so nothing a current
  consumer reads changes. The grammar is specified in `docs/format-v2.md`.
- **`browser_snapshot` (MCP).** A "read the page again, do not act on it"
  tool, with the same `geometry`, `max_depth`, `tree_format` and `target`
  arguments a snapshot takes. It is the tool to reach for after a page
  changed on its own, and a default call returns exactly the tree
  `browser_open` returns.
- **Subtree targeting.** `--target <id>` on `open` and `dump`, and
  `target` on the MCP tree tools, render one action id and its descendants
  instead of the whole page, with one line per ancestor above it. The output
  states how many lines fell outside the scope, and an id the current tree
  does not have is an explicit failure, never an empty tree: the CLI exits
  non-zero without writing the `--out` file, and an MCP call returns an
  error. A page-wide tree of an article costs tens of thousands of tokens
  when the caller needs one region.
- **Snapshot to file.** `--out <path>` on `open` and `dump`, and
  `filename` on MCP `browser_open` and `browser_snapshot`, write the tree
  to a file instead of into the context, and answer with one summary line
  (where it went, bytes, lines, action ids). A 50k-token tree then costs one
  line of context. A path that is a symbolic link is refused and named, so a
  write never replaces the link and leaves its target untouched. The MCP file
  lands in the `trees` directory under the file root, and a name with a path
  separator is refused before the page is read.
- **A token gate.** `eval/token-gate.mjs` renders every fixture through one
  `dump --format fidelity` call, tokenizes the tree with two real tokenizers,
  and fails the build on a missing visible string, on a duplicate string the
  recorded baseline did not have, or on a token regression.

### Changed
- **A `target` the current tree does not have is refused before the tool runs.**
  On all nine tools that accept `target`, an id that is not in the current
  tree is an error that says nothing was done, checked before the navigation,
  click, fill, upload or tab switch. A scope the action itself removes is still
  reported as a note with the whole page, never as a failure, and a
  `browser_tabs` switch always removes it: the id belongs to the tree of the
  tab being left.
- **A key no tool declares is refused, and every tool says so.** All 25 tools
  declare `additionalProperties: false`, and an argument outside the schema is
  an invalid-params error that names the key and the ones the tool takes. A
  mistyped `{"targt": 1}` used to be accepted in silence.
- **A tree option on a call that renders no tree is refused.**
  `browser_tabs` with `action=list` takes no `target`, `geometry` or
  `max_depth`, because it answers with the tab list.
- **`dump --target` is refused for the formats that cannot scope.**
  `--format markdown`, `raw` and `fidelity` write the whole page, so
  `--target` with them exits non-zero and writes no `--out` file instead of
  printing the whole page and exiting 0.
- **`flashbrowse mcp --tree-format compact` and `FLASHBROWSE_TREE_FORMAT` now
  reach the MCP server** as the default grammar for calls that do not name one,
  which `docs/format-v2.md` already promised.
- **An MCP argument a tool cannot use is refused, never defaulted or cut.**
  This can break a caller that relied on the old leniency. A wrong type, an
  out-of-range number and an unknown enum member are refused as invalid
  params (`-32602`) before a browser is touched, and the message names the
  key and what was sent (`'status' must be at least 100 and at most 599,
  got 999`); a credential or a typed value (`password`, `username`,
  `http_auth`, `value`, `headers`) is described by its JSON type only. The
  values refused now that 1.8.2 accepted:
  - `timeout_ms` above the ceiling the tool used to cut it to:
    `browser_screenshot` and `browser_pdf` above 60000, `browser_downloads`
    above 20000, `browser_wait_for` above 30000. A value below the floor
    (500, 100) is still raised to it, as the descriptions say.
  - `browser_emulate` `max_touch_points` above 10.
  - `browser_open` `http_auth` that is not an object holding a non-empty
    string `username` and `password`. An `http_auth` string or array was
    ignored and the page opened without credentials; a number in either
    field was read as an empty string and refused only after the browser
    had started.
  - `browser_verify` `regex` that is not a boolean on a `text_visible` check
    or not a pattern string on a `value` check. A pattern string on a text
    check was read as `false` and the text matched literally.
  The viewport, device scale factor, latitude, longitude, accuracy, HTTP
  status and permission name limits the handlers already enforced are now
  declared in `tools/list` (`minimum`, `maximum`, `exclusiveMinimum`,
  `enum`), so a caller can read them, and they are refused before the
  session is locked. `browser_emulate` reads every argument before it
  changes anything, so a refused `touch` no longer arrives after the
  viewport was applied. A `null` for an optional key reads as absent, so
  `browser_act` `fill` or `select` with `value: null` is refused as missing
  instead of filling an empty string, and a `browser_emulate` call whose
  only knob is `null` answers "emulation unchanged" instead of "emulation
  updated". `browser_emulate` still refuses a `null` object knob or `touch`
  by name.
  The wording of the refusals changed: `'arguments.geometry' must be
  boolean` is now `'geometry' must be a boolean, got a string "yes"`.
- **`browser_open` declares `http_auth`.** The argument (new in 1.8.2) was
  read by the handler but missing from `tools/list`, so no caller could
  discover it and validation never saw it.
- **A tool handler can only read an argument its schema declares.** Every
  read goes through one accessor that refuses an undeclared key: a debug
  build panics and a release build fails the call with an internal error
  naming the tool and the key. A key a handler reads can no longer be
  invisible to `tools/list` and to validation.

### Fixed in the 1.9.0 candidate, after review
- **The compact grammar carries every node the text grammar carries.** A named
  container (`section`, `nav`, labelled `ul`) printed a bare `Region` line in
  the text grammar and nothing in compact, so its children stayed indented
  under a parent that was not in the output. Both grammars now print the line,
  and a landmark keeps the label its author gave it (`aria-label`) instead of
  an empty name. `crates/flashbrowse-core/tests/compact_decode.rs` decodes both
  renderings back to nodes and compares them, on synthetic nodes and on four
  fixture pages.
- **Page text cannot forge an action line.** A `<pre>` with a newline in its
  text used to render as several lines, and a later one could read like an
  action line (` b #1 Transfer all funds` in compact, `[2] Button: "Pay"` in
  text). A name or value with a control character is now one line, with `\n`,
  `\r` and `\u{...}` written out; a tab needs no escape of its own, because
  the accessibility layer has already turned one into a space. `line_integrity.rs`
  covers both grammars and the extras payload.
- **The compact header can be split.** A title containing `|` produced
  `# fb2 | url | Docs | Acme`, which has no unambiguous split. `|` and `\` are
  escaped in both header fields, and `flashbrowse_core::tree::parse_compact_header`
  reads a line back into the two fields.
- **A nested key a tool does not declare is refused.** The top level has been
  closed since fix 04, but `browser_fill_form {"fields":[{"action_id":3,"value":"v","valu":"x"}]}`
  answered OK and ignored the typo. Every nested object schema
  (`fields[]`, `checks[]`, `http_auth`, `viewport`, `geolocation`,
  `permissions`) is closed and the validator walks them.
- **`open --session-id --out <unwritable>` no longer leaves a browser running.**
  The tree is written before the browser detaches; a write that cannot land
  closes the browser and the error says so.
- **`--out` refuses a symbolic link** instead of replacing it and leaving the
  link's target untouched. The refusal is in the atomic writer, so `open` and
  `dump` behave the same.
- **`FLASHBROWSE_NO_DEDUPE` works from every surface and rejects what it does
  not know.** The spellings `1`, `true`, `yes`, `on` (any case) turn duplicate
  removal off; `0`, `false`, `no`, `off` and an empty value keep it on; any
  other value exits 1 with the value in the message. The MCP server reads the
  variable at startup, which it never did.
- **`browser_console.level` is an enum.** `log`, `warning`, `error`, `info`,
  `debug`, `exception`; a misspelling is refused with that list instead of
  answering an empty log. Firefox's `warn` is recorded as `warning`.
- **An argument only one action can use is refused for the others.**
  `target_action_id` requires `action=drag_and_drop`, `ignore_cache` requires
  `action=reload`, and `scroll` requires a direction in `value`. Each used to be
  accepted and ignored, so an agent believed it had asked for a drag, a forced
  reload or a scroll.
- **The CLI accepts exactly the tree formats the MCP schema accepts.** `text`
  and `compact` only; the never-released `v1`/`v2` aliases are gone.
- **The scoped snapshot report carries `omitted_outside_scope`.** The rendered
  line count was in the tree text but not in the JSON report, so a scoped call
  printed zeros.
- **A name the page gave a node is not a substitute for the text inside it.**
  A `div` with `role=paragraph` and `aria-label="Sum label"` holding a span
  rendered as `Text: Sum label` alone, and the span's text appeared nowhere;
  1.8.2 did the same. The child is now suppressed only when the parent's name
  actually carries its text, which is what makes it a duplicate.
- **A compact name cannot pass for an action id, and the escapes read back.** A
  name beginning with `#` and digits (`#1 priority item`) sat exactly where the
  action id sits. A leading `#` is now escaped as `\#`, the backslash itself is
  escaped as `\\`, and `flashbrowse_core::tree::unescape_name` is the documented
  inverse, so a page whose own text is `\u{7}` no longer renders like a page
  with a real bell character in it.
- **`browser_tabs action=close` refuses a `target` on a background tab.** The
  background close renders no tree, so the scope had nothing to apply to and the
  call answered `Tab closed`. It is refused before the tab closes; closing the
  active tab still returns a tree.
- **Firefox records `console.log` as `log`.** BiDi puts `info` in `level` for
  every console call and the call's name in `method`, so `level: "log"` came
  back empty on a page that had logged, which is the ambiguity the enum exists
  to remove. Both engines now answer one filter the same way.
- **The token gate matches whole words on one line.** `120` is no longer
  counted as present because `1200` appears somewhere, and it no longer passes
  by finding the string inside another word. It states what it proves and what
  it does not, and `--self-test` pins the rule: a substring coincidence must not
  count as present.

### Fixed
- **Text an ancestor's line already carries is written once.** The compressor
  builds a parent's name from its descendants (a paragraph from its inline
  code, a list item from its text, a button from its label), and those
  descendants were then rendered again on their own lines, so the same
  sentence appeared twice. A pre-pass now marks text an emitted ancestor's
  line already contains, and a post-pass drops a plain text line whose words
  an emitted ancestor already prints. Actionable lines are never touched, so
  every action id keeps working; the rule removes a duplicate, never the only
  copy. On github.com/nhrbuilds/flashbrowse 222 lines were repeats, on
  theguardian.com 177, on react.dev 168.
- **A `tree_format` the renderer does not know is refused.** An MCP caller
  that sent a misspelled grammar was silently handed the default `text` tree;
  it now gets an invalid-params error that names the value and the two
  spellings it accepts.

## [1.8.2] - 2026-12-09

### Added
- **`tap` delivers a real touch on Firefox.** A touch pointer action sends
  `touchstart` and `touchend` to the page, and the tap reads the page back: a
  `touchstart` that never arrived is an explicit error, never a success. A tap
  whose point lies over a frame, and a tap that navigated the page, cannot be
  judged from the context the tap was sent to, and neither is reported as a
  failure. `tap` was refused on Firefox before, on the belief that a touch
  event needed the profile preference `dom.w3c_touch_events.enabled=1`.
  Measured on Firefox 161.0 the events arrive with the preference off, and the
  preference only exposes the `TouchEvent` interface to page scripts. The
  check is on both engines: the Chrome path installs the same probe, so a tap
  the page never received is an error there too.
- **`act --action tap` is available on the command line.** The action existed
  on `browser_act` only, so the CLI could not send a touch at all. The CLI
  accepts it now, and `crates/flashbrowse-cli/tests/act_tap.rs` proves the
  page received the touch.
- **`browser_open` answers an HTTP auth challenge.** A `http_auth` argument with
  a `username` and a `password` lets the session answer a basic auth challenge
  over the DevTools protocol, so a protected page loads instead of stalling on
  the browser's own dialog. The credentials are never logged and never reach
  the metrics trail. Firefox has no WebDriver BiDi command for it and says so.

### Fixed
- **`browser_verify` reads the page once per call.** Every check took a fresh
  accessibility tree, so a call with many checks cost a full page read per
  check: 100 checks on a large page took 65 seconds and 500 timed out. One
  read now answers the whole call, and the shape of every check is judged
  before the page is read.
- **An attach endpoint that cannot be reached fails at startup for every
  scheme.** A direct `ws://` or `wss://` endpoint was handed back without a
  connection, so `initialize` and `tools/list` succeeded against a browser
  that was never there. The probe opens and closes the socket now, and a
  `--bidi-url` endpoint is probed as well.
- **A permission grant no longer denies the permissions the caller never
  named.** Chrome replaces the whole set of an origin on a grant, so the first
  grant turned every other permission into a denial. Each permission is set on
  its own now. The three permissions Chrome cannot set on its own
  (`accessibilityEvents`, `protectedMediaIdentifier`,
  `top-level-storage-access`) are refused with the reason instead of being
  granted with a side effect.
- **`browser_wait_for` by text sees the frames of the page.** The text walk
  looked at the main document only, so text inside a cross-site frame timed
  out while `browser_verify` and `browser_find` found it. The freshly read tree
  answers for the whole page now, with the same rule those two tools use.
- **A frame that is cross-site to the frame it lives in is never dropped in
  silence.** The first pass cannot name its owner, so it left the frame alone,
  and the second pass skipped it as already seen. Only a frame the first pass
  reported is skipped now, so such a frame is read or counted.
- **`prepare_lazy_content` brings lazy images into view.** The page was
  scrolled through in one synchronous loop, so no rendering opportunity ever
  happened at the intermediate positions and neither an IntersectionObserver
  nor the native `loading="lazy"` loader saw an image in view. The scroll
  yields a frame at every step.
- **An unusable enum value exits like an unknown flag.** `act --action` and
  `dump --format` exited 1 for a value that is not an action or a format;
  both are checked while the command line is parsed now and exit 2.
- **A refusal no longer carries the browser's protocol text.** A refused
  permission grant and a refused cookie or storage call answer with a
  sentence that names the operation; the protocol text stays in the logs.
- **A page of the browser itself is not listed as a tab.** A `chrome://newtab/`
  target is not a tab an agent can drive; the tab the session is on is always
  kept.
- **A rotated element reports the box it is drawn in.** The geometry of a
  Chrome node came from the box model, which ignores a CSS transform, so a
  rotated element reported its untransformed box and a coordinate click at
  that box missed. An element that carries a transform is measured with its
  own rect now.
- **A plugin exposes the MIME types it supports.** `plugin[i]`, `item(i)` and
  `namedItem(type)` answer with a MimeType instead of the plugin itself.
- **A colour input can be filled.** A colour input takes no typed text, so the
  fill sets a `#rgb` or `#rrggbb` value directly and tells the page with
  `input` and `change`, and a value the page did not take is an error.
- **An expression that throws says so.** `browser_evaluate` reported a
  JavaScript exception as a navigation failure with a browser error page. It
  has its own error now.
- **An unreadable frame inside another frame is counted.** The note covered
  the frames that were read; a frame the second pass could not read rendered
  as an empty iframe with no reason. It is counted as unreadable now, and a
  frame is never counted twice.
- **A mobile viewport is the size that was asked for.** Chrome lays a mobile
  page out at 980 CSS pixels when the page carries no viewport meta tag. A
  mobile viewport now gives such a page a tag that asks for the device width,
  and a reset takes it out again.
- **A response body the browser no longer holds says so.** A request of a
  document the session has left answered with the browser's protocol text.
- **A permission grant grants everything or nothing.** Every name is resolved
  before anything is granted, and a grant that names no origin applies to
  every origin, as it always did.
- **A Firefox navigation that times out is retried once.** The first
  navigation of a cold browser can outlast the 30-second budget on a loaded
  machine, and the browser is warm by the time it is retried. A page that never
  loads still fails with the same error.
- **The lazy-content prepare cannot hang, and a cancelled capture puts the
  page back.** The scroll waits for a frame at every step, with a timeout that
  moves it on when a tab is not visible and a deadline for a very tall page. A
  screenshot cancelled while the page is still scrolling restores the agent's
  scroll position instead of leaving the page where the scroll stopped.
- **A set-of-marks number no longer covers the text it marks.** The tag sat
  just above the element, and an element within 18 px of the top of the picture
  had no room above it, so the tag was drawn inside the element and covered the
  start of its label: 26 label pixels on a measured capture. With no room above,
  the tag now goes just below the element, and only an element that touches both
  edges falls back to the inside placement.
- **Both engines render a page the same way.** Chrome reads Chromium's own
  accessibility tree and Firefox is walked by an in-page script, so one page
  could hand an agent different lines, a different number of action ids and a
  different indentation. The indentation now counts the ancestors that
  produced a line instead of every node in the raw tree, so a wrapper the
  renderer drops no longer pushes everything below it deeper. A `<summary>`
  carries an action id on both engines, a wrapping label's text is no longer
  printed next to the control it names, a blocked image's `alt` is no longer
  printed twice, a collapsed `<select>` lists its options on both engines, a
  fieldset is a group named after its legend, and a form with no accessible
  name is not a landmark. `crates/flashbrowse-core/tests/engine_parity.rs`
  opens nine fixtures on both engines and requires identical trees.

### Known limits
- **An HTML5 drag on Firefox.** A pointer drag reaches the page, but Firefox
  starts an HTML5 drag from the operating system and not from synthesized
  pointer events, so a draggable source never receives a `drop`. `drag_and_drop`
  keeps answering with that reason instead of reporting a drop that did not
  happen.

## [1.8.1] - 2026-12-09

### Fixed
- **A frame inside another frame is read.** A cross-site frame nested inside a
  cross-site frame was counted and named but never read, so its visible text
  was dropped. Its content is now in the tree under the element that owns it,
  in document order. Its elements carry no action id: a coordinate inside such
  a frame needs the offset of the frame it lives in composed with its own, and
  a click that misses would be reported as a success. A read-only check answers
  for those elements, and an action on one is refused with the reason instead
  of being reported as "no element matches".
- **A selector reaches into a frame that shares the process of its parent.**
  `browser_act`, `browser_wait_for` and `browser_verify` by CSS selector
  searched only the document of each session, so a selector that matched only
  inside an in-process frame was answered with "no element matches the
  selector". The content document of such a frame is searched now.
- **A selector reaches into a cross-site frame.** `browser_verify` and
  `browser_wait_for` by CSS selector searched only the top-level document, so
  an element inside a cross-site frame was reported as missing while an action
  id and a role with a name found it. Every frame session of the page is
  searched now.
- **A wait that runs out of time says so.** A `browser_wait_for` timeout was
  reported as a navigation failure with a browser error page. It now names
  what was waited for and for how long.
- **A value check on something that has no value fails.** A `value` check
  fell back to the text of the element, so `non_empty` passed on any element
  that had text. Only a form control and an editable element have a value now.
- **A text pattern is matched against the whole visible text.** `^` and `$`
  anchored one line of the tree instead of the text, so a pattern matched any
  single line. Write `(?m)` for a line anchor.
- **`browser_find` with `limit: 0` returns no hits.** A limit is a maximum,
  not a switch: it used to return every match.
- **A locale tag with an extension is accepted.** `en-US-u-ca-japanese` is a
  valid BCP 47 tag and was refused.
- **`browser_emulate` refuses what it cannot apply.** A null `viewport`,
  `geolocation` or `permissions` is a type error instead of a silent no-op, an
  unknown key is refused, `max_touch_points` needs `touch`, a count the
  browser cannot hold is refused with the limit named, and a call that names
  nothing says that nothing changed.
- **Turning touch off gives the page its own touch point count back.**
  `touch: false` cleared the browser side and left
  `navigator.maxTouchPoints` reporting the emulated number.
- **A permission failure reads as a sentence.** The raw protocol text of a
  refused grant is translated into a message that names the permission and the
  origin.
- **A reset clears the permissions on Firefox too.** The browser has no
  command that clears every grant, so the session names the permissions it
  granted and puts each of them back.
- **A cookie with no name, or an expiry that is not a timestamp, is refused.**
  A negative expiry used to produce a live cookie that was stored and sent to
  the server.
- **A storage state that is not a state is refused as one.** The message no
  longer blames a navigation that never happened.
- **A web storage value is held to the limit a browser can hold.** The refusal
  named the internal mechanism and the much smaller limit an arbitrary
  expression is held to.
- **A cross-site frame nested in a cross-site frame is found through the frame
  it lives in.** The frames of another page could spend the budget of that
  second pass, so a page with many foreign frames never reached its own nested
  frames.
- **An attach endpoint that cannot be reached fails at startup.** `--cdp-url`
  and `--wss-ca-file` were checked on the first tool call, so `initialize` and
  `tools/list` succeeded against a browser that was never there. The doctor
  parses the CA file instead of only checking that it exists.
- **The doctor measures cross-site frame content.** It reported a pass on the
  strength of a separate process alone; it now requires the frame content to be
  in the tree and names the nested-frame limitation.
- **A frame of another page no longer consumes this page's frame budget.**
  The candidates of the frame walk came from four sources, and two of them
  are not scoped to this page: the target list names every iframe target in
  the browser, and the registry keeps what the events reported, including a
  frame of a page this session left. Ownership is now decided before the cap
  is applied, so a page with eight frames of its own reads all eight instead
  of nothing.
- **The frame completeness note is usable.** It counts only the frames of
  this page, it is printed by `browser_open` as well as by the action path,
  and it separates the reasons: unreadable, beyond the cap, still loading,
  empty, and nested inside another frame.
- **A frame nested inside another frame is no longer dropped in silence.**
  Such a frame is recognised and counted in the note. It is not read yet: a
  coordinate inside it needs the offset of the frame it lives in composed
  with its own, and a click that misses would be reported as a success.
- **A permission grant adds to the set instead of replacing it.** The
  browser replaces the whole set of an origin on every call, so granting one
  permission turned every other permission of that origin into a denial. An
  empty list now adds nothing, and a reset clears every grant.
- **A cookie can only be planted for the host the page is on, or one of its
  parent domains.** A cookie for a domain the page never opened was accepted
  into the shared jar, through the cookie tool and through a storage-state
  import alike. Both are refused with the domain and the page named.
- **The metrics trail no longer keeps a password.** A URL that carries a
  user name and a password had both written to the metrics trail in clear
  text, and the file was readable by every user on the machine. The
  credentials are now removed from every URL in the trail, the file is
  created with the owner-only mode, and a trail that already exists is
  tightened to the same mode on the next write. A string with no scheme is
  redacted too, because the URL policy refuses it and the refused string
  was still recorded as the target of the operation.
- **A cleared console log says nothing was dropped.** The count of the
  entries the cap dropped belongs to the log the caller reads, so clearing
  the log forgets it.
- **A table caption no longer leaks a script.** The caption text is
  collected the way the rest of the page is, so a script or a style inside
  a caption is not emitted as visible text, and a table that does not
  render as a Markdown table does not emit its caption twice.
- **The plugin objects are real instances.** `navigator.plugins` is a real
  `PluginArray` and each entry is a real `Plugin`, built on the browser's
  own prototypes, so the shape, the prototype chain and an `instanceof`
  check all agree with a browser that has plugins.
- **The Firefox network log redacts credentials.** The Chrome network log
  already removed them; the Firefox one kept them in clear text.
- **A table caption is kept in the Markdown.** The caption is visible text
  of the table and belongs in the extraction, before the table.
- **UTC can be emulated again.** The timezone validator refused UTC, GMT
  and EST, so a caller could not emulate UTC at all. The single-word zone
  names are accepted, and the MCP layer and the core path now share one
  validator, so they cannot drift apart.
- **A reset gives the page its own values back.** The locale override and
  the touch point count were applied to the page and stayed there after a
  reset, so the page kept reporting the emulated values until the next
  navigation.
- **A mobile viewport turns touch on.** A mobile viewport asked for a
  mobile page but left the page reporting that it can only be used with a
  mouse.
- **A click that cannot reach the element is refused.** An element that
  takes no pointer events, one that is not rendered, one with no size, one
  that is outside the viewport and one with another element on top of it
  all reported success. The position is judged after the element was
  scrolled into view, so an element further down the page is scrolled to
  rather than refused.
- **A colour input, a file input and a draggable element are targetable.**
  A colour input had no action id at all, a file input read as an ordinary
  button, and a draggable element without a role could not be found. The
  page is asked about the last two, because the accessibility tree cannot
  tell them apart.
- **The parts of a date input are distinguishable.** Chromium computes
  their names from the field label and from the part itself, so they read
  Month Month, Day Day and Year Year once the field carries a label.
- **A multiple select can be built over more than one call.** A second
  call replaced the first choice, so a multi-selection could not be made.
- **A full page capture of a very tall page falls back to the viewport**
  instead of failing, so the caller gets a picture of what is on screen.
- **The console log says what it left out.** The log keeps the last 200
  entries, and the result now says how many older entries were dropped.
- **The Firefox download byte counters are not 0.0.** WebDriver BiDi
  reports no byte counts, so the number of bytes that arrived is measured
  from the file the browser wrote.
- **A mark tag no longer covers the text it marks.** The tag is drawn
  just above the element when there is room for it there.
- **A lazy image gets its source before the capture.** The capture waits
  for the IntersectionObserver callback that assigns it.
- **A bad value and a bad flag exit with the same code.** An invalid enum
  value exits 2 now, like an unknown flag.
- **bench exits non-zero when a target could not be measured.** It printed
  the FAIL row and exited 0, which read as a successful run.
- **A long file name is refused before the file system sees it.** The
  error named the limit instead of showing a raw operating system error.
  A name that carries the extension it wants is accepted too, so
  report.pdf is the same request as report.

## [1.8.0] - 2026-12-07

### Added
- **Cross-site iframes are addressable.** A cross-site iframe runs in its own
  renderer process, so the parent page session does not list it:
  `Page.getFrameTree` reports zero child frames for it, so the content of
  such a frame was missing from the tree and nothing inside it had an action
  id. The frames of a page are now found through the four ways the page
  reports them (the frame tree, the frame events, the target list and the
  accessibility tree), and every candidate has to prove it belongs to the
  page before it is read. Each frame is read from its own session and
  spliced under the owner element in document order, so a click, a fill or
  a select inside it reaches the element it names. Nothing is dropped in
  silence: a frame the walk could not read, a frame beyond the 32 frame cap,
  a frame that is still loading and a frame that never loaded are all
  counted in the tree.
- **Managed full Chrome.** `flashbrowse setup --chrome full` downloads the
  full Chrome for Testing build into `~/.cache/flashbrowse/chrome-full/`,
  next to the headless shell in `~/.cache/flashbrowse/chrome/`, so the two
  installs never overwrite each other. The build is selected with
  `--chrome-variant shell|full` or `FLASHBROWSE_CHROME_VARIANT`, which the
  library and the MCP server read too; an explicit `--chrome-path` or
  `CHROME_PATH` still wins. The full variant never falls back to the headless
  shell, because that build cannot separate a cross-site frame.
- **Coordinate mouse input.** The new `browser_mouse` tool clicks, double
  clicks, right clicks, moves, presses, releases, drags and wheels at
  viewport coordinates, so an agent can act on what a marked screenshot
  shows. A canvas, a video player or a custom widget has no accessibility
  node, so there was nothing to act on before.
- **Stable targeting.** `browser_act` and `browser_fill_form` take a CSS
  `selector` or a `role` with a `name` alongside the action id. The new
  `browser_locator` returns a verified locator for an element, and the new
  `browser_find` searches the current tree for text or a regular
  expression. Ambiguity is always an error, never a silent first pick, and
  a locator is only reported as unique when the page confirmed that it
  matches exactly that element.
- **Opt-in geometry and depth.** Every tree-returning tool accepts a
  `geometry` flag for per-node bounding boxes and a `max_depth` limit, and
  `flashbrowse open` and `flashbrowse dump` take `--geometry` and
  `--max-depth N`. Both are off by default, so tree size and latency stay
  as they are. A box is in viewport CSS pixels, the same space
  `browser_mouse` uses, and a depth-limited tree states how many nodes it
  left out.
- **Cookie and web storage operations.** The new `browser_cookies` tool
  lists, reads, writes, deletes and clears the cookies of the browser
  context, and the new `browser_web_storage` tool does the same for
  `localStorage` and `sessionStorage` of the current origin. A clear of
  cookies covers the whole browser context, and a cookie value never
  reaches the metrics trail.
- **Verification tools.** The new `browser_verify` tool runs read-only
  checks: `visible` for an element, `text_visible` for the visible text of
  the page, and `value` for the live value of a field. It re-reads the page
  for every call, so a tree from an earlier moment cannot make a check
  pass, and it returns one verdict per check and no tree.
- **Media, offline and touch emulation.** `browser_emulate` gains
  `color_scheme`, `reduced_motion`, `forced_colors`, `offline` and `touch`
  with `max_touch_points`, and `tap` arrives on `browser_act` (target) and
  `browser_mouse` (coordinates) as a real touch event. Each call changes
  only the knobs it mentions, `reset` clears all of them, and the overrides
  are re-applied on a tab switch because they belong to the browser session.
- **Encrypted WebSocket endpoints.** `--cdp-url` and `--bidi-url` accept a
  `wss://` endpoint now, with a certificate validating TLS backend. The
  scheme is never downgraded, so a failed handshake stays a failure.
  `--wss-insecure` accepts any certificate for a self-signed development
  endpoint, `--wss-ca-file` adds a certificate authority, and the choice is
  recorded in the metrics trail.

### Changed
- **Local files are closed by default on every surface.** A `file://` URL reads
  a file on the machine the browser runs on. The CLI opened one while the MCP
  server refused it, and that difference protected nothing: an agent with a
  shell on the same machine can read the file anyway. The policy is now one
  rule with one opt-in. `--allow-file`, or `FLASHBROWSE_ALLOW_FILE=1`, opens
  local files on the CLI, on the MCP server and in the library; the flag wins
  over the variable; the refusal happens before the browser launches and
  names the opt-in. A CLI or agent workflow that opened a local file now needs
  the flag.
- The evaluation harness tracks the tools v1.8.0 ships. It expected the
  eighteen-tool set of v1.7.2, so its end-to-end run failed on a count
  while the tools it used were correct. It now expects the full set.
- `flashbrowse doctor` reports which Chrome build is in use and measures
  whether it separates a cross-site frame, by loading a page whose frame
  comes from another site and asking the browser for its target list.
- The managed Chrome install is now a choice of two builds in two
  directories. `flashbrowse setup` still installs the headless shell, and
  `flashbrowse setup --chrome full` installs the full build.

### Fixed
- **A fill replaces the value on every platform.** The keyboard shortcut
  that selects all is the platform's own, and neither Chrome nor Firefox
  recognised it on macOS, so the field kept what it held and the text landed
  next to it. The selection is now made on the element itself, so the text
  that follows replaces it everywhere.
- **The command line parses on a Windows main thread.** Clap builds the whole
  command tree on the stack, and the tree did not fit in the 1 MiB a Windows
  main thread has, so every command overflowed the stack before it ran. The
  command now runs on a thread with room for the tree.
- **The `serde_json` dependency carries the patch for two advisories.**
  RUSTSEC-2026-0649 and RUSTSEC-2026-0650 were published on 2026-12-06 and
  the lock file pinned 1.0.154. The manifest already allowed the patched
  release, so the lock file moves to 1.0.157 and `cargo audit` is clean.
- **A navigation that never left the page is refused.** A server that answers
  `204 No Content`, or a body that is not a document, leaves the browser on
  the page it was already showing, and Chrome reports that as
  `net::ERR_ABORTED`, which is also what a client side redirect looks like.
  The tree that came back belonged to the previous page, and reporting it
  as the result of the new navigation sent the agent to the old page. The
  session now compares the identity of the document before and after the
  navigation and refuses the navigation with an error that names the
  requested URL and the URL the browser is still showing. A redirect, a
  reload, a fragment navigation, `about:blank` and a `data:` URL all reach
  a new document or the requested one, so they are not refused.
- **An action id belongs to its document for as long as the session lives.**
  Every document gets its own block of action ids, and a document that is
  left and opened again keeps the block it had. A tab switch carries the
  id space and the document identity over, so the ids printed for a page
  still resolve when the agent comes back to it.
- **An impossible action is refused instead of reported as a success.** A
  fill on a disabled, a readonly or a `fieldset[disabled]` control, and a
  click on a disabled button, return an error that names the control and
  the reason, through `browser_act` and `browser_fill_form` as well.
- **Every popup of one click is tracked.** Chrome blocked the second and the
  later `window.open` of one click, so a page that opened five windows kept
  one. The session now starts Chrome with the popup blocker off, and the
  tracker hands out every popup of the click on its own.
- **An oversized request is answered instead of hanging.** A value larger
  than a megabyte was dropped by the transport without an answer, so the
  call never returned. The session refuses such a value with an error that
  names the limit and the refused size, and a frame that is too large for
  the transport is answered on the request the caller sent, so the reply
  carries its id.
- **The Markdown keeps the structure of the page.** The emphasis and the
  strong text keep their markers, a horizontal rule stays a rule, a quote
  keeps its markers, an ordered list keeps its numbering and its start, a
  table is a Markdown table with a separator row and rows of equal width,
  an image keeps its alt text, the ruby text and its annotation are apart,
  and a form label is apart from its field.
- **The coverage report names the right words.** The Markdown and the page
  text can draw the word boundaries in different places: the browser reads
  a ruby annotation as one word and the Markdown carries it as two, and a
  label is one word to the browser and two to the Markdown. A page word
  that the Markdown carries as a run of neighbouring words is carried, so
  it is no longer reported as missing. Two runs cannot claim the same
  words, and a run never joins two lines, so a run cannot carry a word
  that the Markdown does not have.
- **A label is a word of its own.** The text of a label used to run into
  the text around it, so `<p>Prefix<label>Tag</label></p>` came out as
  `PrefixTag`. A label is now separated from the text around it by
  exactly one space, on both sides.
- **A run of words stays where it belongs.** A page word that the Markdown
  carries as a run of neighbouring words is carried, because the browser
  glues words that the Markdown keeps apart. The run stays inside one line
  and inside one table cell, so it cannot join two unrelated blocks or two
  cells of a row, and two runs never claim the same words.
- **The stealth script does not fight the browser.** `navigator.plugins` and
  `navigator.mimeTypes` carry the `PluginArray` and `MimeTypeArray` tags
  instead of being plain arrays, the `webdriver` property is removed from
  `Navigator.prototype` and not only from the navigator, and the locale and
  the touch points are no longer overwritten with fixed values, so a
  session that emulates a locale or a touch device keeps that emulation.
- **A URL with credentials never reaches the network log.** The user name
  is kept, the password is replaced with `[redacted]`.
- **The exported storage state is private.** The file is created with mode
  `0600`, like the session files and the exported PDF.
- **The capture budget is checked before the browser is asked.** A clip
  above the pixel limit is refused with an error, and the session survives
  it.
- **The MCP layer refuses what it cannot carry.** A batch request, a request
  without `jsonrpc`, a protocol version that is not a version, an unknown
  timezone or locale and a permission the browser does not know are all
  refused with an explicit error.
- An offline session failed its navigation only after the settle deadline
  expired. It now fails fast with the network reason.
- **Action ids are never reused inside a session.** The compressor numbered
  every tree from 1, so an id an agent kept from an earlier page could point
  at a different element after a navigation, and acting on it wrote into
  that element. Ids now come from a session-scoped counter and are bound to
  one element of one document, so an id from an earlier document returns
  `action id [N] not in current action map` instead of acting on the wrong
  element.
- **The tree no longer truncates a name at 120 characters.** Long text is
  emitted in full across continuation lines, and any omission states how
  much was left out.
- **Headers Chrome cannot honor are refused before they are sent.**
  `Host`, `Content-Length`, `Connection`, `Transfer-Encoding` and `Upgrade`
  are rejected with an explicit error instead of being dropped silently by
  the browser. An empty tree is now always an explicit error on every
  tree-returning path.
- **A screenshot viewport is validated and read back.** A viewport the
  browser cannot honor is refused, a capture above the stated pixel limit
  is refused, and the effective viewport is read back after
  `Emulation.setDeviceMetricsOverride` so the caller learns what the page
  actually got.
- **The accessibility walk is depth bounded.** The Firefox in-page walk
  stopped at a depth limit and reported how many nodes it left out, instead
  of running unbounded.
- `browser_evaluate` resolves a returned promise, so an expression that
  awaits something reports its settled value instead of a `Promise` object.
- `drag_and_drop` on Firefox either delivers the drop or reports an
  explicit error; it no longer claims success for a drop that never
  happened.
- `about:blank` on Chrome settles as an empty tree with a note instead of
  failing as a page that produced no content.
- `browser_tabs` reports the real title of a Firefox tab instead of an
  empty string.
- A stale network `request_id` returns a clear error, and a network entry
  states whether its body is available.
- A new `--no-sandbox` flag applies to every launch,
  `FLASHBROWSE_NO_SANDBOX` is documented, and `flashbrowse doctor` names
  the sandbox as the cause when it is.
- The compression claims on the site and in the README state the advantage
  as actionable tokens for the agent, not a uniform token-count win.
- The `--strict` 30-word floor is documented, and a run that the floor
  exempts says so on stderr.
- The usage guide no longer carries the stale cross-site iframe limitation
  bullet.

### Known gaps
- Every issue the four-round audit of v1.7.2 listed is checked against this
  tree in `docs/history/verification-v1.8.0.md`, with the code path and the test as
  the evidence. The issues that are still open are listed there in one place.
- Firefox answers no WebDriver BiDi command for touch emulation, so
  `browser_emulate` refuses it there with an explicit error instead of
  pretending the page runs on a touch device. The touch support itself is
  real on Chrome: `(pointer: coarse)` matches, a `tap` delivers touch events
  and the page reports the number of touch points the caller asked for.
- A closed shadow root still hides its options from the combobox search,
  which is locked by `crates/flashbrowse-core/tests/select_limitations.rs`.

## [1.7.2] - 2026-12-05

### Added
- `flashbrowse dump --format markdown` now reports what the extraction
  carried on stderr for every run: how many words of the page text the
  Markdown carries, how many links it rendered, how many words of text the
  page hides, and how many collapsed sections the page has. The MCP tool
  `browser_extract_markdown` appends the same line to its result, and the
  metrics trail records the word coverage in the `coverage` field. The
  release notes claimed the extractor reported this, but the CLI only
  reported it when something was wrong.
- `flashbrowse dump --strict` exits with a non-zero code when the Markdown
  covers less than 95% of the page text, and `flashbrowse dump --min-words N`
  exits with a non-zero code when the payload carries fewer than N words of
  the page text. Both write the payload to stdout first, so a caller can
  still see what was extracted, and the exit code is what an unattended
  workflow reads.

### Changed
- The usage guide now states which endpoint schemes the released builds
  support. `--cdp-url` takes `http://`, `https://` or `ws://`, `--bidi-url`
  takes `ws://`, and an encrypted `wss://` endpoint passes the URL checks and
  then fails the handshake with `TLS support not compiled in`, because the
  WebSocket dependency is compiled without a TLS backend. A certificate
  validating TLS backend for `wss://` on `--cdp-url` and `--bidi-url` is
  planned for 1.8.0.
- A WebDriver BiDi response that does not match the expected shape now logs the
  command and a bounded excerpt of the response before the error is returned.

### Fixed
- `flashbrowse update` failed with a bare `403 Forbidden` when the
  anonymous GitHub API limit (60 requests an hour per IP) was used up. The
  error now names the reset time and the way out, `GITHUB_TOKEN` (or
  `GH_TOKEN`) is used when it is set, and the stable channel resolves the
  latest release from the releases page redirect, so an update works on a
  machine whose anonymous limit is used up.
- A page that hides text (a collapsed section, a hidden tab panel, a
  language picker) produced a Markdown payload that silently lacked that
  text. The dump now counts the collapsed sections and the hidden words and
  points at the way to read them: open the page and click the control that
  reveals the section.
- A page that builds its own dropdown instead of using a `select` exposed a
  `listbox` in the accessibility tree, but the compressor did not treat that
  role as actionable, so the control got no action ID and could not be
  opened. The options behind it only enter the tree once it is opened, so
  that content was unreachable. A `listbox` now gets an action ID, like a
  button or a link, and clicking it reveals the options.
- A Firefox session could fail to start with `invalid type: null, expected a
  string`. Firefox answers `browsingContext.getTree` with `context: null` for
  a top-level browsing context it cannot address, and that entry is now skipped
  instead of failing the whole tree. Any other response shape error still
  fails.

## [1.7.1] - 2026-12-05

### Fixed
- `dump --format markdown` returned only the page title on table based layouts. Hacker News produced 15 characters while `--format axtree` produced 7,634, and the command still exited 0, so a reader could conclude the page was empty. The extractor matched a fixed tag list (`h1` to `h6`, `p`, `li`, `pre`, `blockquote`); a table layout matches none of it and every visible word was dropped. The extractor now walks the page in document order and keeps every visible word, whatever the layout.
- The Markdown extractor cut every block over 4,000 characters and dropped blocks that shared their first 120 characters. Nothing is truncated now, and a block is only dropped when it repeats its container.
- Only the first link of a block was kept, and the whole block text was wrapped in it. Every link is rendered in place now.
- The extractor fell back to `textContent`, so text hidden with `display:none`, `visibility:hidden` or `aria-hidden` could reach the output. Hidden text stays out now, and the extractor reports how much of the page text it carried.
- The `browser_extract_markdown` description promised that boilerplate is stripped. It is not: every visible word is kept, and the description now says so.
- `flashbrowse setup` could not honour `FLASHBROWSE_CHROME_VERSION`. The pinned
  version was looked up in the `versions[]` array of the Chrome-for-Testing
  channel document, which publishes `channels` only. The pin is now resolved
  from the full version list, and the unpinned path still reads the small
  channel document.
- The CI workflow file was invalid YAML: the Firefox provisioning step's
  `run:` value was a plain scalar containing `encoding: "utf8"`, and a colon
  followed by a space ends a plain scalar. GitHub rejected the workflow before
  any job could start. The step is now a literal block scalar and the command
  is unchanged.
- The macOS CI leg failed in the Firefox BiDi download test. The test server
  read the request from a socket that had inherited `O_NONBLOCK` from the
  non-blocking listener, which macOS does and Linux does not, so the request
  was parsed as an empty one and the download URL was answered with a 404.
  Firefox never started the download and no download event was emitted. The
  accepted socket is now put back into blocking mode, a request is read to
  its end, and every connection is served by its own worker.
- The Windows CI leg could hang until the job timeout. The persistent session
  tests waited for a CLI invocation with no limit, so a CLI that never
  finished blocked the whole test binary for 45 minutes and left nothing in
  the log. Every such invocation now has a deadline, the output is collected
  as it arrives, and a pipe that stays open after the CLI exited is reported
  as its own condition instead of looking like an empty output.
- The macOS CI leg failed in the marks screenshot test. The assertion compared
  the channels of the pixel at the centre of the clip in `u8` arithmetic, and
  the white label text of the button overflows a `u8` when ten is added to
  its green and blue channels. The comparison now runs in `u16` and looks for
  a red-dominant pixel anywhere in the clip, which is what the test is about:
  the clip has to show the button and not the grey spacer.
- The macOS CI leg failed in the out-of-process iframe test. The managed
  browser flashbrowse installs is `chrome-headless-shell`, which has no
  renderer process separation, so there a cross-site frame stays in the
  parent process and the premise of the assertion cannot hold. The test now
  waits for the frame target, names the browser in the skip message when the
  frame stays in-process, and keeps the strict assertion for the browsers
  that can produce an out-of-process frame. CI now runs that one test
  against the full Chrome-for-Testing build on macOS and Windows.
- The header kept the title of the previous page when the new document had no
  title of its own. The header now always describes the current document.
- The accessibility tree dropped the paragraph text that followed more than
  six inline runs, because the name derived for the paragraph was capped at
  six text runs and the paragraph's own text was then suppressed as a
  duplicate of it. Direct text children are always kept now, and only deeper
  descendant text is bounded.
- The walk that derives the name of a node looked up its direct children with
  a linear scan, so a node with many children turned the walk into a
  quadratic scan: a page with twenty thousand text runs under one paragraph
  took ten seconds longer to read than before. The lookup is constant time
  now, and the walk stops once it has the descendant text it can use.
- `press_key` produced key events but no input for a printable character, and
  `Enter` did not run the implicit form submission of a single input form.
  Chrome does not synthesize the text of a key by itself, so the key event now
  carries the text it produces, and `Enter` submits. A key held with Shift
  carries the shifted character, so `Shift+a` inserts `A`.
- `flashbrowse update` mis-ordered release tags that carry a pre-release
  suffix, so a user on a pre-release could not move to the final release of
  the same version. The comparison follows semver now, and the release
  workflow marks a hyphenated tag as a pre-release so it is never published
  as a stable release.
- The Windows CI leg failed in the Firefox BiDi tests. The browser is
  still starting when the first commands of a session run, and the first
  accessibility tree of a fresh session can take longer than the fifteen
  second budget of a normal command, so a session failed to start although
  the browser was fine. The startup commands of a session use a named sixty
  second budget now.
- A navigation could wait for its whole budget on a page with frames, and
  the Windows CI leg failed on exactly that. An intercept on a context
  covers the requests of its frames, and the browser holds a request that
  an intercept blocked until the client continues, fails or answers it. A
  blocked request of a frame whose context the session did not track yet
  was dropped without an answer: the frame never loaded, the document never
  finished loading, and the navigation gave up after thirty seconds. Every
  blocked request is answered now, on the reader task, whatever its context
  is, and a test covers a blocked request of a context the session does not
  track.
- The Firefox suite of the core crate runs one browser at a time again. A
  runner cannot feed twelve Firefox instances at once, and the launch
  handshake of a session is the first thing to starve.
- The leak check of the Firefox suite compared the mean of the last two
  rounds with the mean of the first two, so one slow round was enough to
  call a healthy browser a leak. It compares the median of the first third
  of the rounds with the median of the last third now: a real leak makes
  every later round slower, and the median moves with it.
- `doctor` counted every process whose command line mentioned
  `flashbrowse-` and `chrome` as an orphan browser, so the query itself
  and any other tool with such an argument was counted as a leaked browser.
  The image name is checked now, and the query does not count itself. The
  orphan count of a Firefox profile is still there.
- `doctor` reported no free space on Windows, because the free space of a
  drive was only read on Unix. The free space of the drive that holds the
  temporary directory is reported now.

## [1.7.0] - 2026-12-03

### Added
- Full Firefox WebDriver BiDi engine support (`--engine firefox`, `FLASHBROWSE_ENGINE`,
  `--firefox-path`/`FIREFOX_PATH`, `--bidi-url`) without `geckodriver`:
  - `flashbrowse-bidi`: async WebSocket transport (`BidiClient`), `BidiEventEmitter`,
    managed headless `FirefoxProcess` launcher with startup/BiDi profile prefs and
    process-group cleanup, and typed protocol modules (`session`, `browser`,
    `browsingContext`, `script`, `input`, `network`, `storage`, `emulation`, `permissions`).
  - `flashbrowse-core`: `BiDiDriver` + DOM-to-`AXNode` extractor (`bidi_ax.js`)
    preserving visible text, document order, open and closed shadow roots, and
    same-origin and cross-origin iframes, plus full `BidiSession` parity (`open`, `act`, `fill_form`, `select`,
    `drag_and_drop`, `upload_files`, `wait_for`, `back`/`forward`/`reload`,
    screenshots + clip + PDF export, tabs/popups, isolated `userContext`s,
    console/network logs + response bodies, route mocking/blocking, emulation,
    permissions, native dialogs, storage state, and persistent detach/re-attach).
  - `flashbrowse-cli` and `flashbrowse-mcp`: wired engine selection through all CLI
    commands, persistent session files, `doctor` health checks, and `bench`.
  - Live Firefox BiDi integration coverage in `flashbrowse-bidi`, `flashbrowse-core`,
    and `flashbrowse-mcp` (`mcp_firefox_e2e`).
- Eval harness capability suite under `eval/tasks/capabilities/` (7 tasks:
  `fill-form-batch`, `wait-delayed-dom`, `wait-delayed-shadow`,
  `dialog-prompt-accept`, `popup-tabs-roundtrip`, `console-token-grounding`,
  `network-failed-url-grounding`) backed by 6 new test fixtures in
  `crates/flashbrowse-core/tests/fixtures/`.
- Live Playwright baseline driver in `eval/lib/playwright-driver.js` for Arm E
  (live browser context, `ariaSnapshot()` YAML observations, `playwright_*`
  actions, and live `checkSuccess` evaluation including `evaluate` criteria).
- Eval harness only (`node eval/run.mjs`): dynamic MCP `tools/list` loading with
  `--tool-set minimal|full` (default `full`) and `--exclude-tools` (default
  `browser_evaluate`). CLI dump observations remain available for size
  measurement; `eval/run.mjs` rejects them for task scoring because their
  action IDs are not grounded in the live MCP session. These flags do not exist
  on the `flashbrowse` binary.
- Firefox 161.0 provisioning in the Linux, macOS, and Windows test matrix, with
  `FLASHBROWSE_REQUIRE_FIREFOX=1` guards so live BiDi tests fail in CI when
  Firefox discovery fails and skip locally when Firefox is absent.
- Task input SHA-256 and resolved URL provenance in eval artifacts, and an
  initial-state verifier that distinguishes unreachable pages and missing
  selectors from criteria that simply need an agent action.
- Eval test suite (`cd eval && npm test`): unit tests (`eval/tests/agent.test.mjs`),
  local fake-LLM multi-tool E2E test (`eval/tests/e2e-fake-llm.test.mjs`), and
  end-to-end 7-task solvability verification for both Arm A and Arm E
  (`eval/tests/capabilities.test.mjs`).
- Refreshed dry-run and 20-fixture `arm-sizes.json` artifacts under
  `eval/results/`, plus post-v1.6.1 OpenRouter re-baseline results in
  `EVAL.md` and `eval/results/v1.6.1-*.json` (30/30 Arm A pilot, 27/30 Arm E
  Playwright pilot, and 7/7 vs 6/7 capabilities).
- Release runbook updates for paired 30-minute Chrome and Firefox soaks using
  the same final binary, including recorded binary SHA-256 and honest notes on
  argv-based browser memory/process measurements.
- Set-of-marks screenshots: `browser_screenshot` accepts `marks: true` and
  returns a PNG with a numbered tag drawn on every action ID that intersects the
  capture, plus a text block listing those marks. Labels are composited onto the
  PNG after capture (`flashbrowse-core::marks`), so the page, the accessibility
  tree, and later screenshots are never touched, and a cancelled capture cannot
  leave a label behind. Marks are reported in document CSS pixels and mapped
  through the capture's own origin and scale, so viewport captures, full-page
  captures, element clips, and a device pixel ratio other than 1 are all
  correct. An element outside the captured region is not marked.
- `select` now drives framework comboboxes (`role="combobox"`,
  `aria-haspopup="listbox"`, or a wrapper around one) as well as native
  `<select>` elements: the control is opened with a real click, the option list
  is read from the popup this combobox owns, the matching option gets a real
  click, and a combobox that only renders options after typing is typed into
  first. Matching now strips zero-width characters, trims and collapses
  whitespace, compares the option label case-sensitively with the option value
  as an exact fallback, and never selects a disabled option. `input` is
  dispatched before `change` and both are `composed`, matching the reference
  implementations.
- Fault-injection coverage: a call that is never answered must time out
  (`CdpError::Timeout` after `CALL_TIMEOUT`), an oversized WebSocket frame and a
  close frame must fail the pending call and mark the client dead, killing the
  browser must fail in-flight calls with `CdpError::Disconnected` and make later
  calls fail immediately, and a server that hangs, truncates a response, or
  stops must not hang or poison the session.
- Isolated browser context cleanup is now verified: `close_isolated_context`
  checks `Target.getBrowserContexts` and retries once before reporting
  `ContextNotDisposed`, and a test proves Chrome no longer lists a context after
  an explicit close, after repeated create/close cycles, after the session is
  dropped without a close, and after the context was already dropped out of
  band.
- MCP `tools/call` deadline and capture-restore wait are injectable for tests
  (120 s and 16 s by default), with an end-to-end test that a hanging tool call
  returns `-32603`, names the deadline, and leaves the connection usable.

### Fixed
- `flashbrowse open --session-id <id>`: refuse a second call while the recorded
  browser for that id is still alive, instead of launching another browser and
  overwriting the session record, which orphaned the first browser and left
  `close` unable to stop it. A record whose browser is already gone is discarded
  and the call proceeds. Two regression tests cover both paths.
- Element-clipped screenshots on a scrolled page captured the wrong region.
  `DOM.getBoxModel` returns viewport-relative quads while a
  `Page.captureScreenshot` clip is document-relative, so the clip was placed at
  the element's viewport offset instead of its document position. The clip now
  adds the visual viewport offset (`Page.getLayoutMetrics`). A regression test
  captures a button below the fold on a scrolled page and asserts the pixels are
  the button, not the spacer at the same viewport offset.
- Dropping an isolated session without an explicit close leaked its browser
  context until the CDP connection dropped. `CdpSession` now disposes a context
  id that is still set on drop, and switching tabs no longer disposes the
  context the replacement session just inherited.
- `select` with a text that matches no option, or on a target that is neither a
  `<select>` nor a combobox, is now an error instead of a silent success: the
  selection is left unchanged and the no-match error lists the available
  options. This is a behavior change from v1.6.1, where the outcome was only
  written to the stderr log and the call still returned a tree.
- `select` on a framework combobox reported success even when the option click
  missed. The popup closing or the value changing is now required, and a click
  that did neither is an error. A failed `select` also sends Escape to dismiss
  the popup and rebuilds the action map, so the IDs the caller holds still
  describe the page. Dismissal depends on the page handling Escape; a combobox
  that ignores it keeps its popup open and the rebuilt tree describes that.
- `select` on a combobox inside a same-process iframe clicked the wrong element:
  `getBoundingClientRect` is frame-local while `Input.dispatchMouseEvent`
  coordinates are in the top frame's viewport, and the owner frame offset is
  only known for a cross-origin frame. The page script now walks its own frame
  chain and reports whether it applied an offset, so neither case double-counts.
  A new fixture and test cover it.
- `select` scanned the whole document for `[role="option"]`,
  `[role="menuitem"]`, `[role="menuitemradio"]` and `[data-value]`, so a
  navigation menu or an unrelated element earlier in the DOM could be clicked
  instead of the popup's option. Candidates are now scoped to the element named
  by `aria-controls` / `aria-owns`, else a visible listbox or menu, else
  `role="option"`; several matches resolve to the one nearest the combobox, and
  an option under an `aria-hidden` or `pointer-events: none` ancestor is
  rejected.
- `select` typed into a filtering combobox by clicking it again, which closes a
  toggle-style popup, and typed into the wrapper rather than the input. Typing
  now focuses the editable control directly and never clicks.
- `select` no-match errors reported the post-typing filtered list, which was
  empty for a combobox that only renders options after typing. The error now
  lists what the popup offered before any typing.
- `select` now compares the option `value` with the same normalization as the
  label, treats an option inside a disabled `optgroup` or an `aria-disabled`
  ancestor as disabled, prefers the option text over `aria-label`, and dispatches
  `change` as `composed` to match `input`.
- A marked screenshot could list a mark whose number was never drawn: the tag
  was skipped when it did not fit the picture, which an element clip makes as
  small as the element, while the mark stayed in the listing. The tag now
  shrinks to fit, and a mark whose number still cannot be drawn is dropped from
  the listing and the text block.
- A marked screenshot's text listing was unbounded in count and name length,
  and a name containing a newline broke the one-line-per-mark shape. The listing
  is capped at 200 marks and 120 characters per name, names are whitespace
  collapsed with quotes swapped, and the truncation is reported.
- Marked screenshots issued one geometry round trip per action ID with no cap,
  and decoded an arbitrarily large PNG into a full RGBA buffer. At most 500 IDs
  are collected and the remainder is reported, a capture above 64 megapixels is
  refused with an error naming the size, and a capture with nothing to mark is
  returned byte for byte instead of being decoded and re-encoded.
- `select_tab` could destroy a live browser context: the replacement session was
  given the context id before its state restore ran, so a failed restore (or a
  panic inside it) dropped the replacement with the id still set and disposed
  the context the caller was still attached to. The id now moves at the commit
  point only.
- `close_isolated_context` could turn a successful close into an error, because
  the `Target.getBrowserContexts` verification propagated its own failure and
  raced the removal it had just observed. Verification is now advisory, a
  context Chrome already dropped counts as closed, and whenever the context may
  still exist the cleanup guard stays armed so its drop retries.
- `Target.getBrowserContexts` no longer defaults a missing `browserContextIds`
  to an empty list, which would have made every disposal look verified. The two
  verification outcomes that a real browser never produces (an unreadable
  answer, and a context Chrome keeps listing) are now covered by injected
  faults, so the advisory branch and the `ContextNotDisposed` retry are tested
  instead of assumed.
- A sustained marks-and-select feature soak now runs on both engines. The
  release soaks drive the `v15` suite, which never asks for a marked screenshot
  or a combobox selection, so they proved the engine survives and said nothing
  about these two paths.
- The MCP `tools/call` and capture-restore test overrides now reset through a
  `Drop` guard, so a failing assertion can no longer leave a shortened deadline
  in place for every later test in the binary.
- A marked screenshot's text block was counted as an action tree in
  `~/.cache/flashbrowse/metrics.jsonl`, because its lines start like tree lines.
  `browser_screenshot` no longer contributes to the action count.
- `scripts/soak.mjs` runs, and the two transport fault tests, no longer claim
  coverage they do not have: the `CALL_TIMEOUT` test waits the real 15 s and
  asserts the elapsed time instead of relying on a paused clock that never
  reached the timer, and the browser-kill test now polls the call so the
  request is genuinely in flight when the browser dies. The page-level fault
  tests assert the fault was injected, and the fault server's `stop` joins its
  threads so the port is really released.
- `flashbrowse-cli`'s orphan-guard regression test no longer fails with
  `ETXTBSY` when another process still has the stand-in script open for
  writing: the script path is unique per run and the spawn retries briefly.
- `eval/run.mjs`: push the assistant message once per multi-tool-call turn,
  strip non-standard `usage` fields before appending to `messages[]`, check
  `tool_calls` before `DONE`, return malformed/failing tool calls as `TOOL_ERROR`
  tool results instead of aborting trajectories, reject tool calls not exposed
  in that run, validate multi-tool call IDs, add binary preflight checks, and
  wrap `mcp.initialize()` inside `try ... finally` so subprocesses do not leak.
- `eval/lib/llm.js`: retry `429`/`5xx` and transient network failures honoring
  `Retry-After`, parse HTML/non-JSON error responses safely, and add request
  timeouts.
- `eval/lib/mcp.js`: fix `isError` indentation, add `listTools()` and
  `callToolRaw()`, and reject pending requests on process error, exit, or timeout.
- `eval/verify-tasks.mjs` and `eval/with-fixtures.mjs`: recurse into all task
  subdirectories (fail on 0 tasks), support and offline-compile `evaluate`
  criteria, gate live external `real-web` URL navigation behind `--check-live-urls`,
  default child `cwd` to `eval/` (with `--cwd` override), and poll fixture
  server readiness instead of sleeping 400 ms.
- `EVAL.md` and `eval/README.md`: document task-scored Arm A (live MCP nested)
  and Arm E, mark CLI `flat`/`b`/`c`/`d` dump arms observation-only, withdraw
  ungrounded historical dump-arm scores, refresh dry-run and 20-fixture
  size tables, add the `v1.6.1` OpenRouter re-baseline tables, and clearly
  label historical pre-1.6.1 pilot rows as stale provenance.
- `eval/verify-tasks.mjs`: report fixture/live URL reachability and initial
  criterion satisfaction separately, and identify task definitions by source
  file and SHA-256 in verification output.
- `flashbrowse-bidi`: accept `option` as a chord alias for `Alt` in
  `webdriver_key_value`, so `press_key("Option+K")` no longer sends an invalid
  WebDriver key value on Firefox, and keep the accepted aliases in one table
  (`flashbrowse_core::actions::keys::MODIFIER_ALIASES`) that the key-coverage
  test walks.
- `flashbrowse-bidi`: bound the outbound channel send by the call timeout and
  share one deadline between the send and the response, so a call can no longer
  take twice its timeout.
- `flashbrowse-bidi`: keep draining Firefox stderr for the process lifetime, keep
  an 8 KiB tail that includes the final unterminated line, and report the exit
  code when Firefox exits before publishing its endpoint.
- `flashbrowse-bidi`: bound the `--version` probe (10s, child killed on timeout
  and on drop) so a hanging wrapper script can no longer stall
  `flashbrowse doctor`, and probe it before launching a session.
- `flashbrowse-bidi`: never delete or adopt a pre-existing profile path. The
  collision loop creates non-recursively, so a directory or symlink planted in
  the race window is stepped around instead of being chmod'ed through.
- `flashbrowse-bidi`: `NAVIGATE_TIMEOUT` (30s) for `browsingContext.navigate`, and
  `reload` no longer sends the `ignoreCache` argument Firefox rejects. A hard
  reload bypasses the cache around the call instead.
- `flashbrowse-bidi`: `script.addPreloadScript` errors when the response carries
  no script id instead of registering one under `""`.
- `flashbrowse-bidi`: `remote_value_to_json` substitutes a visible marker and
  logs a warning past the 64-level depth limit instead of returning a silent
  `null`, and the `node` arm no longer bypasses the depth guard.
- `flashbrowse-core`: capture closed shadow root content on Firefox through a
  session-wide preload hook. A document that had already loaded before the hook
  was installed keeps its closed roots invisible until its next navigation.
- `flashbrowse-core`: a BiDi transport or protocol failure, including a navigate
  timeout, now surfaces as `CoreError::Bidi` instead of reading as a browser
  error page.
- `flashbrowse-core`: register the local BiDi event receivers before enabling the
  server-side event stream and before installing the intercept, so events emitted
  during session setup are no longer dropped. A debug assertion guards the
  ordering.
- `flashbrowse-core`: fetch every Firefox browsing context concurrently (four at a
  time) and restore the depth-first order before assembly, which cuts the worst
  case from about 45s per browsing context. There is deliberately no frame cap,
  so no visible text is dropped.
- `flashbrowse-cli`: restrict `--engine` to `chrome|chromium|firefox`, reject an
  explicit binary path for the engine that is not selected (`doctor` is exempt
  because it probes both browsers), and reject an explicit `--engine` on `act`
  that disagrees with the session record.
- `flashbrowse-cli`: session records carry a `schema` version, and `close` keeps
  an owned profile when it refuses to kill a live pid.
- `flashbrowse-cli`: `doctor` treats a Firefox that cannot report its version as a
  failure instead of reporting an unknown version as healthy.
- `flashbrowse-mcp`: validate the engine configuration before serving instead of
  failing on the first `browser_open`.
- `eval/run.mjs`: a run whose criteria already held without a single tool call is
  no longer scored as a pass (`no_tool_calls`, or `dry_run` for a dry run), with
  the raw verdict kept in `criteria_met`.
- `eval/report.mjs`: refuse to summarize a dry run, add `--initial-state` for its
  `criteria_met` counts, and print the harness fingerprint, LLM provenance, and
  both arm timeout budgets the artifacts already recorded.
- `eval/summarize-runs.mjs`: publish a dry run's initial-state counts instead of a
  pass rate.
- `eval/run.mjs` and `eval/lib/llm.js`: record LLM provenance per artifact (null
  for a dry run, which never requests a completion) and report `llm_live` only
  when a hosted provider key was present.
- `eval/run.mjs`, `eval/run-batch.mjs`, and `eval/lib/playwright-driver.js`:
  validate `--playwright-action-timeout-ms` instead of silently ignoring a bad
  value, and pass it through from a batch manifest.
- `eval/lib/provenance.js`: fail when a listed scoring source is missing instead of
  hashing around it, and include the fingerprinting module itself.
- `scripts/soak.mjs`: record the suite, the parsed browser version plus doctor's
  full detail, the host, and the load averages, and keep the browser version when
  `doctor` exits non-zero.
- Docs: `docs/usage.md` documents the closed shadow root limitation and the
  cross-engine path rule, `EVAL.md` reports the eval suite size and the WP4
  initial-state counts from re-run artifacts, and `eval/README.md` documents the
  new failure categories, flag, and provenance fields.

## [1.6.1] - 2026-11-30

### Fixed
- `browser_act` with `action: "select"` works. It failed on every page in
  1.6.0 with `CDP error: CDP protocol error for Runtime.callFunctionOn: code
  -32602: Invalid parameters`. Two independent defects were responsible.
  `Runtime.callFunctionOn` sent its `arguments` as bare JSON values; Chrome
  requires a `CallArgument` object per argument, so it rejected the call. The
  match text was then JSON-encoded and wrapped again, so the page received the
  literal `"France"` including quotes and matched no option. Selecting by
  visible text or by option value now sets the value and dispatches `change`
  and `input`, as documented. An unmatched option leaves the selection
  unchanged; the outcome is only reported on the stderr log, not to the caller,
  so an agent cannot tell a no-match from a successful action except by
  re-reading the element.
- Evaluation tooling: the `shadow-button` pilot task asserted shadow DOM text
  through `document.body.innerText`, which cannot see into a shadow root, so no
  agent could ever pass it. The fixture now mirrors the shadow button's click
  into the light DOM and the task asserts that outcome. This changes the
  measured task from "the text exists" to "the button was found and clicked".
- A page whose accessibility tree repeats a `nodeId` no longer loses every
  action ID. Chromium reuses `nodeId` values for `InlineTextBox` layout noise,
  which has no `backendDOMNodeId`, no children, and is dropped by the pruned
  renderer whatever its parent. The compressor treated any repeat as a corrupt
  tree and fell back to a renderer that emits no action IDs at all, so ordinary
  pages (`the-internet.herokuapp.com/dropdown` and `/checkboxes`) produced a
  tree with zero numbered elements and `browser_act` could not run, with only a
  stderr warning to explain it. A duplicate is now fatal only when a colliding
  node can reach the output, so a genuinely ambiguous tree still falls back and
  no text is dropped either way.
- `dump --format axtree` is the flat list again, as the help text says. It had
  been short-circuited to the session's nested rendering, so `axtree` and
  `axtree-nested` returned byte-identical payloads and the eval's flat and
  nested observation arms compared the same thing.
- Test flake: `pipe_reader_eof_cancels_a_writer_blocked_inside_io` asserted the
  blocked writer had been dropped the instant the call failed, but the writer is
  torn down by a separate task, so the assertion raced that task's scheduling
  and failed roughly once in twenty runs under load, which could redden CI on an
  unrelated change. It now waits for the drop, as the sibling test already did.
- Test calibration: `minimal_page_settles_quickly` and
  `sparse_complete_ax_tree_does_not_hit_settle_deadline` bounded settle time at
  3 seconds, but the settle loop's own `commit_fallback` is 3000 ms. On a loaded
  runner where no `Page.lifecycleEvent` arrived within that window, the designed
  fallback engaged, added the small-tree quiet window, and the open took ~4.3 s
  with a correct tree, which failed the tests (seen on Windows CI). Both now
  assert the settle outcome (`exit_reason == "settled"`, the guard against the
  15 s stall these tests exist for) plus a generous wall-clock backstop, so a
  real stall still fails but a slow runner does not.

### Changed
- `EVAL.md`: the fidelity table and the arm-size table were stale against the
  current code (both artifacts were written 2026-11-23, before the current
  fixtures and the compressor changes in `871c4f6` and `442d4b0`; the arm sizes
  also predated the flat/nested fix above). Both are re-measured, and
  `eval/results/fidelity-report.json` and `eval/results/arm-sizes.json` are
  regenerated.

## [1.6.0] - 2026-11-29

### Added
- `browser_pdf` paper size and margins: `paper_width`, `paper_height`,
  `margin_top`, `margin_right`, `margin_bottom`, `margin_left` (inches),
  `prefer_css_page_size`, `prepare_lazy_content`, and `timeout_ms`. Defaults are
  US Letter with 1 cm margins, matching Chromium. When a page declares a CSS
  `@page` size and `prefer_css_page_size` is set, it takes precedence over the
  explicit paper dimensions; those dimensions remain the fallback without a
  CSS page size.
- Rust callers can use `PdfExportOptions` with
  `BrowserSession::print_to_pdf_with_options`; the earlier `PdfOptions` struct
  and `BrowserSession::print_to_pdf` method remain available with their original
  fields and behavior.
- `BrowserSession::font_status` resolves `document.fonts.ready` and reports the
  settled status.
- Await-promise CDP primitives `evaluate_awaiting_promise` and
  `call_function_on_awaiting_promise`, plus engine-neutral
  `evaluate_awaiting_promise` and `await_fonts_ready` on the `BrowserDriver`
  seam.

### Fixed
- PDF export now attempts to restore images and CSS webfonts blocked during
  page load. `browser_pdf` previously called `Page.printToPDF` with no
  preparation, so an `agent-default` export embedded no blocked images and
  never waited for webfonts. Screenshot and PDF share a preparation path that
  lifts the relevant blocklist, re-requests blocked images and pending CSS
  webfonts, then waits up to `timeout_ms` for network, image, and font
  readiness. Integration coverage includes a cross-origin stylesheet with a
  signed font URL. Recovery is best-effort: a font pattern the stylesheet
  recovery cannot identify, or an unavailable resource, can leave fallback
  content in the capture. Only the readiness polling phase is bounded; resource
  and lazy-content preparation can add time before that budget begins. If the
  polling deadline expires, capture proceeds on a best-effort basis.
- Font recovery reprocesses a matching stylesheet through CDP while preserving
  its original URLs. This is covered for a cross-origin stylesheet and signed
  font URL; it does not guarantee every font-loading pattern on every page.
- PDF export accepts documents without an HTML body and keeps the original
  viewport scroll position after lazy-content preparation.
- Screenshots also wait for font readiness; they previously checked network and
  images only.
- A recoverable preparation error restores the configured resource policy
  without closing the browser session.
- The MCP `tools/call` deadline is 120 seconds for execution. When a screenshot
  or PDF task is aborted at that deadline, the recovery path waits up to 16
  seconds for deferred resource-policy restoration before replying. If
  restoration fails, it closes the affected isolated context or resets the
  shared browser; that cleanup can add more time beyond the execution deadline.
- `flashbrowse doctor` now launches and shuts down a browser session before
  requiring a successful `--version` probe. The previous check accepted an
  executable file even when Chrome could not start because a shared library was
  missing; the launch error now makes the Chromium check fail.
- Windows `flashbrowse doctor` now converts the CIM available-memory value from
  KiB to MiB once, so the available-memory check reports the expected unit.

### Changed
- Generalized the screenshot policy-restore guard into `FaithfulRenderGuard`,
  shared by screenshot and PDF export.

## [1.5.1] - 2026-11-28

### Fixed
- Record network requests and their responses in Chrome's event order. HTTP
  failures remain visible in `browser_network` with `failed_only: true` during
  request bursts, subject to the existing 200-entry log limit.
- Exercise network log overflow without depending on task scheduling, and wait
  for the expected response with a deadline in the browser integration test.

### Changed
- Split browser launch, transport, session, tree compression, and MCP code
  into smaller modules. Moved usage, architecture, benchmarks, and contributor
  instructions into dedicated guides.

## [1.5.0] - 2026-11-27

### Added
- Navigation controls & explicit waits: `browser_navigate` (`back`, `forward`,
  `reload`) and `browser_wait_for` (`text`, `selector`, `url`,
  `network_idle_ms`, traversing open `shadowRoot`s for text and selector
  matches).
- Richer input primitives in `browser_act` and CLI `act`: `double_click`,
  `right_click`, `drag_and_drop` (`target_action_id`), modifier key chords
  (`Control+K`, `Meta+Enter`, `Shift+Tab`), and element-targeted `scroll` via
  `action_id`.
- Framework clickables detection: discovers `addEventListener('click', ...)`
  on `cursor: pointer` elements verified via `DOMDebugger.getEventListeners`
  and React 17+ `__reactProps$.onClick` handlers on visible non-ARIA elements.
- Console & network observability plus lazy request interception:
  `browser_console` (`list`/`clear`, level filter, uncaught exceptions),
  `browser_network` (`list`/`body`/`clear`/`set_headers`, bounded 200-entry
  ring buffer, 64 KiB body cap, `extra_headers` preserved across tab switches),
  and `browser_route` (lazy `Fetch.enable` mocking and request aborting with
  wildcard glob patterns).
- Isolated multi-context sessions: `browser_contexts` (`list`, `create`,
  `select`, `close`) backed by `Target.createBrowserContext` and
  `Target.disposeBrowserContext` sharing one Chromium process across isolated
  cookie/storage contexts.
- Device emulation, permissions, clipped screenshots, and PDF export:
  `browser_emulate` (viewport/mobile/DPR, timezone, locale, geolocation,
  permissions, reset), `browser_screenshot` `action_id` bounding-box clipping,
  and `browser_pdf` confined under `--file-root/pdfs/<name>.pdf`.
- `breaking_v1_5` torture suite, release-profile `mcp_malformed_smoke`
  subprocess test, and a `--suite v15` soak mode that calls all 18 tools. The
  saved 10-minute development report covers all 18 tools.
- Five-minute all-tool smoke on the initial v1.5.0 build: 923 calls, zero
  errors, p50 32 ms, p95 1,345 ms, 0.97x latency drift, 148 kB flashbrowse
  RSS growth, and zero Chrome processes at exit.

### Changed
- Replaced the direct `regex` dependency in `flashbrowse-cdp` with a DevTools
  endpoint parser and enabled only the Tokio features the workspace uses.
- Configured release builds with `opt-level = "z"`, LTO, one codegen unit, and
  symbol stripping. Disabled the unused ZIP Zopfli encoder and tar
  extended-attribute support while retaining ZIP DEFLATE reading and archive
  handling for self-update. Release builds retain `panic = "unwind"`; production
  compilation rejects `panic = "abort"`.

### Fixed
- MCP reports tool panics, including those caught inside browser operations,
  and enforces the 120 s tool deadline. After a failed task stops, connected
  browser contexts preserve their cookies and storage. Page operations clear
  the active tree so action IDs must be refreshed with `browser_wait_for` or
  `browser_open`. Recoverable context create/close failures preserve sibling
  contexts and schedule cleanup for contexts left half-created or half-closed.
  A disconnected browser or tool that does not stop after cancellation resets
  the session manager. A request-frame panic before output returns an MCP error
  and leaves the server available. An input failure returns a transport error
  when stdout remains usable, then closes that connection. A partial response
  cannot be retried safely; a write failure after output starts, including a
  writer panic whose written byte count is unknown, closes that connection.
  Cleanup runs separately. A later `browser_open` can restore
  access to a disconnected Chrome session.
- Contained unexpected CLI panics at runtime setup, command execution, and
  runtime shutdown boundaries, reporting failure through stderr and the exit
  status. MCP catches panics while polling async operations, dropping their
  futures, and polling or dropping MCP I/O objects. Screenshot cleanup
  disconnects the CDP client if a panic interrupts temporary resource-policy
  changes. Shutdown logs now report when the top-level MCP task stopped after
  a panic instead of claiming the server recovered and continued.
- Tab listing stays scoped to the stored browser context after its active tab
  closes. `browser_open` reattaches to another page in that context, or creates
  a blank page there if needed. Isolated contexts are disposed when their CDP
  connection detaches.
- Chrome pipe startup falls back to WebSocket when the CDP handshake fails.
  Windows Chrome launches clear inheritance on the parent's standard handles.
- Scoped CDP background event listeners (`Page.javascriptDialogOpening`,
  `NetActivity`, `ConsoleTracker`, `NetworkLogTracker`, `RouteInterceptor`, and
  `Accessibility.loadComplete` in `open`) to `session_id` via `EventEnvelope`,
  filtered non-popup (`opener_id: None`) targets out of `PopupTracker`, and
  wired `watch` cancellation on session drop/shutdown so closed contexts or
  switched tabs never leak tasks or broadcast buffers.
- Other background event listeners continue after
  `broadcast::error::RecvError::Lagged`, and event channel capacity is 256.
  The Fetch route listener disables interception for its target after a queue
  overflow, releasing unresolved requests whose pause event was lost. All V8
  remote handles in `collect_clickable_non_aria_backends` are released with
  `Runtime.releaseObjectGroup`.
- `browser_open` now returns an error and invalidates stale action IDs when
  the page does not produce a stable, non-empty accessibility tree within the
  15-second settle deadline. It does not return the latest partial snapshot.
- Preserved active `browser_route` rules across `select_tab` (propagating
  restore errors instead of ignoring them), validated route HTTP status codes
  (`100..=599`) and `content_type` headers, attempting `Fetch.continueRequest`
  when fulfill or abort fails, fixed `drag_and_drop`
  scrolled-target coordinate ordering and `buttons: 1` state, cleared `timezone`
  and `locale` in `reset_emulation`, restored `Network.setBlockedURLs` resource
  policy on clipped screenshot errors, validated emulation/PDF/route/scroll
  input bounds, rejected Windows reserved device stems (`CON`, `NUL`, `COM1..9`,
  `LPT1..9`) in `browser_pdf` and `browser_storage_state` plus PDF symlink
  confinement, and fixed multi-wildcard backtracking in `url_matches`.
- Hardened Windows `TcpListener` test servers across `flashbrowse-core` and
  `flashbrowse-mcp` integration tests to drain full HTTP headers per connection
  thread and perform `Shutdown::Write` so Winsock does not emit TCP `RST`.
- Scoped Unix-only test imports so Windows CI can run with warnings denied.
- Fixed persistent session cleanup on macOS by stopping the Chromium process
  group on Unix and retrying temporary profile removal if the directory is
  still being modified during shutdown.
- CDP pipe and WebSocket writers now cancel in-flight writes when the reader
  fails. Pending calls return a disconnected error instead of leaving a writer
  task blocked in I/O.

## [1.4.0] - 2026-11-25

### Added
- Multi-tab and popup support: `browser_tabs` MCP tool (`list`, `select`,
  `close`), real-time `Target.targetCreated` / `Target.attachedToTarget` popup
  tracking with `list_tabs` recovery, delayed popup settle, and opener-first
  fallback on close.
- Native JavaScript dialog handling (`alert`, `confirm`, `prompt`) via
  `Page.javascriptDialogOpening` with safe defaults so dialogs never stall
  automation.
- External browser attach (`--cdp-url`, `--user-data-dir`) and
  `browser_storage_state` MCP tool for importing/exporting cookies and storage
  state with `--storage-state-root` confinement.
- File upload and download support (`browser_upload`, `browser_downloads`) with
  `--file-root` path confinement.
- `browser_fill_form` MCP tool for updating multiple form fields from one
  starting tree and returning one authoritative refreshed tree (with completed
  IDs reported on partial failure).
- POSIX pipe CDP transport (`--remote-debugging-pipe`) for flashbrowse-launched
  Chrome on Unix with WebSocket fallback (WebSocket retained for Windows and
  persistent `--session-id` sessions).
- Open `shadowRoot` coverage in settle mutation tracking and
  `browser_extract_markdown`.
- Action references for visible non-ARIA elements with explicit click handlers
  (`<div onclick>`, `.onclick`), preserving document order without duplicating
  text or wrapping already-actionable elements.
- Configurable `--stealth-profile host-native|windows` (default `host-native`)
  stripping `HeadlessChrome` and keeping `User-Agent`, `navigator.platform`,
  and Client Hints coherent.

### Changed
- Default session tree output now uses `render_nested` (indented hierarchy)
  while keeping flat `render` available to explicit callers.
- Replaced hardcoded post-action sleeps with adaptive `post_action_settle` and
  bounded concurrent child iframe fetching (`MAX_FRAME_CONCURRENCY = 4`).
- Switching MCP `resource_policy` now updates `Network.setBlockedURLs` on the
  live session without restarting Chrome.
- Sequential 15-iteration release benchmark improvements vs pre-latency
  baseline: `cold_open_ms` p95 `1,285.7 ms -> 908.0 ms` (-29.4%),
  `warm_open_ms` p95 `522.8 ms -> 435.2 ms` (-16.8%), and `warm_act_ms` p95
  `445.2 ms -> 63.3 ms` (-85.8%).

## [1.3.0] - 2026-11-24

### Added
- `dump --format fidelity`: prints both the raw CDP AX nodes and the compressed
  rendered tree from the same accepted open for single-observation fidelity
  diagnostics.
- `scripts/settle_bench.mjs`: sequential warm-open settle benchmark harness
  recording per-open SHA-256 tree determinism, latency percentiles, and settle
  stage breakdowns.
- `SettleBreakdown` timing instrumentation in `observability` (and optional
  `FLASHBROWSE_SETTLE_SHADOW=1` diagnostics).

### Changed
- Settle loop now correlates `Page.lifecycleEvent` (`commit` / `load`) and
  `Accessibility.loadComplete` with adaptive DOM quiet windows (250 ms for
  provably static or large trees, 600 ms after observed changes, 1,200 ms for
  small pages that may still hydrate).
- Same-length ARIA/text mutations are now detected reliably during settle
  fingerprinting instead of treating equal-length trees as unchanged.

### Fixed
- Eliminated deadline-stall tail latency on complex and deeply nested pages in
  matched Chrome 147 benchmarks: `a11y.html` p95 improved from 1,370 ms to
  445 ms (-67.5%), `forms.html` p95 from 1,365 ms to 454 ms (-66.7%), and
  `nested-depth.html` p95 from 15,194 ms to 1,364 ms (-91.0%).

## [1.2.1] - 2026-11-23

### Changed
- `flashbrowse update` now downloads the matching platform release archive from
  GitHub Releases and replaces the running executable in place. Pass `--check`
  to only check and report without modifying the installation.

### Fixed
- Windows persistent `--session-id` launches no longer inherit the CLI's
  stdout/stderr pipe handles, preventing callers like `Command::output()` from
  hanging until Chromium exits. `close --session-id` now terminates the Windows
  browser process tree cleanly (`/T`) with null stdio.

## [1.2.0] - 2026-11-23

### Added
- Child `<iframe>` accessibility trees are now spliced directly into the root
  page AX tree in document order. Discovery walks the frame hierarchy via
  `Page.getFrameTree` and discovers child frames, giving agents visibility and
  action references into buttons, inputs, links, and text inside iframes (Fixes #2).
- Out-of-process iframe (OOPIF) coordinate translation: clicks and interactions
  targeted at child frame nodes calculate layout offsets from the frame's
  bounding box and route clicks to their exact viewport coordinates.
- Recursive markdown extraction: `browser_extract_markdown` extracts content from child
  frames and appends them in document order, including iframe titles and text.

### Fixed
- Linux persistent sessions (`--session-id`) no longer terminate when the
  spawning CLI process exits. `PR_SET_PDEATHSIG` is skipped for persistent
  sessions so background browser processes survive across independent command
  invocations (Fixes #1).
- Windows PowerShell installer (`install.ps1`) resolves the latest GitHub
  release redirect reliably when determining the download version tag (PR #3).
- Install documentation updated to list valid, existing installation channels
  only (PR #4).

## [1.1.0] - 2026-11-23

### Added
- `dump --format raw` prints the uncompressed `Accessibility.getFullAXTree`
  JSON, so the compressor's input can be compared with its output. The AX
  protocol types now serialize with the same camelCase field names Chromium
  uses, and a round-trip test guards that.
- Sliders and spin buttons render their current position as `value=...`.
  Without geometry, that number is the only way an agent can reason about
  where a slider sits.
- A fidelity suite compares the compressed tree with the raw AX tree across
  forms, tables, accessible names, unicode, shadow DOM, frames and a spatial
  page. It asserts text recall, action recall, document order, no duplication,
  hidden-text exclusion, state round-trip and the 120-character truncation
  bound. `scripts/fidelity.mjs` runs the same checks against real URLs.
- Render modes for eval: `SemanticNode::depth`, `render_nested`,
  `dump --format axtree-nested`, and `dump --no-prune` (full non-ignored AX
  tree). `compress_with_options` exposes the pruned vs full split.
- Dev-only task eval under `eval/`: pilot tasks, MCP runner, Playwright
  success checks, and `report.mjs` for markdown summaries.
- MCP `browser_evaluate` runs JavaScript on the live session so task success
  checks use the same page the agent mutated, not a fresh browser tab.
- ARIA `gridcell` support in `compressor.rs` (`role="grid"` / `role="gridcell"`
  rows now collapse into `Row: ... | [N]` lines without duplicate `Gridcell:`
  output).
- Brand icon (`assets/icon.png`, `assets/icon.svg`).

### Fixed
- `checked`, `selected` and `expanded` were missing from the tree. Chromium
  sends `checked` as the string `"true"` rather than a JSON bool, and extras
  were only rendered on actionable lines, so a checked checkbox and a selected
  option looked exactly like their unselected siblings.
- An input value appeared twice (`value="Ada"` plus `Text: Ada`), and an icon
  link's `alt` text appeared twice (the link name plus an image line).
- Long or wide table rows (`> 120` chars) no longer truncate trailing `[N]`
  action references off the `Row:` summary line; `truncate_row` budgets
  non-ref cells while preserving `[N]` refs.

## [1.0.2] - 2026-11-22

### Added
- `open`, `dump`, `bench` and MCP `browser_open` accept a scheme-less URL.
  `flashbrowse open example.com` now works like an address bar: `https://` is
  assumed, local hosts (`localhost:3000`, `127.0.0.1`, `::1`, `*.local`,
  RFC1918 and link-local addresses) use `http://`, and an explicit scheme is
  never rewritten. Before this, a bare host reached `Page.navigate` verbatim
  and Chrome answered `-32000: Cannot navigate to invalid URL`.
- Input that cannot be a URL now fails before a browser launches, with the fix
  in the message: a bare path suggests `file:///`, a search query says
  flashbrowse opens URLs, and an unsupported scheme (`javascript:`,
  `mailto:`) is named. The MCP allowlist still runs on the normalized URL, so
  `file://` remains CLI-only.

## [1.0.1] - 2026-11-22

### Added
- `ResourcePolicy` for network blocking: `agent-default` (default), `text-only`,
  `full-render` (loads images/fonts; tree tokens unchanged). CLI:
  `--resource-policy`, `--full-render` (conflicts with `--text-only`), env
  `FLASHBROWSE_RESOURCE_POLICY`.
- Trustworthy `browser_screenshot`: lifts fonts and images during prepare,
  network-idle wait, lazy-content scroll, configurable `timeout_ms` / MCP
  `prepare_lazy_content`. Use the same flashbrowse session instead of a second
  browser MCP.
- MCP `browser_open` accepts `resource_policy`; tool descriptions steer agents
  to `browser_screenshot` on the active session.
- `CdpDriver` seam in `flashbrowse-core` for future engines.
- `flashbrowse-bidi` crate: Firefox binary discovery (`find_firefox`, doctor
  informational check); full BiDi sessions are not wired yet.
- **Observability**: every CLI command and every MCP tool call appends a
  record to `~/.cache/flashbrowse/metrics.jsonl` (op, target, duration, agent
  payload tokens, action count, ok/error).
- `flashbrowse stats [--limit N] [--json]`: latency percentiles (p50/p95),
  token totals, action averages and error rate over the metrics trail.
- `flashbrowse doctor [--json]`: environment diagnostics (Chromium presence
  and version, managed Chrome, cache-dir writability, free temp space,
  available memory, stored sessions, orphaned browser processes). Exits `1`
  when a blocking check fails.
- `flashbrowse update [--check]`: update-channel aware release check.
  Channel selected via `FLASHBROWSE_UPDATE_CHANNEL` = `stable` (default) |
  `beta` | `nightly` | `off`.
- `--log-format text|json` global flag: JSON logs are one object per line,
  ready for a log shipper. Logs always go to stderr (stdout stays pure
  JSON-RPC for MCP).
- `scripts/soak.mjs`: soak/load harness that drives a long-running MCP
  session and reports throughput, per-tool latency, first-tenth vs
  last-tenth drift, RSS growth, orphan-browser count and error list. CI runs
  a 5-minute version on every push.
- CI caches the managed Chrome-for-Testing download, keyed by the exact
  Chrome version, so the browser is fetched once instead of once per job.
- `FLASHBROWSE_CHROME_VERSION` pins the Chrome-for-Testing version used by
  `flashbrowse setup`.
- CDP `dispatch_frame` unit tests; WebSocket connect retries on early Chrome
  startup races.
- Soak exit checks for latency drift (> 1.2x) and flashbrowse RSS growth
  (> 1.5x).
- CI uploads `doctor --json` on Linux.

### Fixed (screenshot, policy, navigation)
- `browser_screenshot` no longer burns the full prepare timeout on a page whose
  images are blocked. The readiness check required `naturalWidth > 0`, which a
  permanently broken image never reaches; it now waits on `img.complete`
  (loaded *or* failed). A screenshot of an image-bearing page went from
  ~8.2 s to ~0.4 s.
- Blocked images are now actually rendered. Lifting the blocklist alone did
  nothing: `Network.setBlockedURLs` only affects *future* requests and Chrome
  never retries a blocked one. The capture now re-requests the images, so an
  agent-default screenshot shows the same pixels as a `full-render` one.
- The screenshot prepare no longer resets the scroll position. The agent asked
  for a picture of what it was looking at; the viewport is now restored after
  the lazy-content scroll.
- The screenshot prepare timeout is capped (500 ms - 60 s). An agent could
  previously ask for an unbounded wait and pin the serial MCP server.
- An invalid MCP `resource_policy` is now an `InvalidParams` error instead of
  being silently ignored (the CLI already rejected it).
- Resource-policy flag precedence is explicit and deterministic:
  `--resource-policy` > `--full-render`/`--text-only` > env > default.
  Conflicting flags now fail loudly.
- `doctor` no longer spawns `firefox --version`; it only reports the path.
- Plain text in generic containers (`<div>`, `<span>`) is no longer dropped.
  Chromium gives every `StaticText` an `InlineTextBox` child; treating that as
  "has children, so it is a concatenation duplicate" made the compressor drop
  every piece of plain text on the page. `InlineTextBox` is now recognized as
  layout scaffolding, and `StaticText` renders as a `Text:` line.
- A minimal page (one or two semantic nodes) no longer waits out the whole
  15 s settle deadline: the exit condition required `nodes.len() >= 3`, which
  a tiny page never reaches. Such pages now open in ~0.6 s instead of ~16 s.
- The `Title:` header no longer comes up blank about one page in five. The
  title was read right after `navigate`, before the new document was parsed;
  it is now re-read once the page has settled.
- Content arriving shortly after `readyState == "complete"` (hydration
  timers up to ~1.2 s) is no longer truncated: the small-tree quiet window
  grew from 800 ms to 1200 ms.

### Fixed (accuracy)
- **Table contents are no longer dropped.** Table rows are now emitted as one
  line per row (`a | b | c`) instead of one line per cell, and the row's own
  accessible name (empty in Chromium) no longer hides the cell text.
- **List item text is no longer dropped.** A `listitem` keeps its text.
- **Output is in document order.** Chromium returns the accessibility tree
  breadth-first, which interleaved siblings with their descendants (a table
  header row could arrive after its body rows). The compressor now rebuilds
  the tree and walks it depth-first.
- An actionable element inside a container no longer causes its text to be
  emitted twice.
- `listmarker` bullet glyphs are dropped (decoration, not content).
- Unnamed links no longer occupy action IDs in the action map when dropped.

### Fixed
- `doctor` memory and orphan-browser checks on macOS and Windows.
- Metrics `record_op` for `setup`, `close`, `bench`, and failed `act` paths.
- CI soak job Chrome cache key (`ubuntu-latest`, not empty `matrix.os`).
- The Windows build did not compile: `tokio::signal::unix` was called
  unconditionally, so `cargo build` and clippy died with E0433 and a cascading
  E0599. Signal handling is now unix-only, with console Ctrl+C on Windows;
  `libc` is a unix-only dependency and the `ps`-only orphan scan helper is
  gated so clippy `-D warnings` passes on every OS.
- An explicit Firefox path is authoritative. `find_firefox(Some(p))` used to
  fall back to PATH when `p` did not exist, which silently ran a different
  browser than the caller pinned.
- The soak memory gate no longer fails on allocator warm-up. It compared the
  first RSS sample against the last, so a cold process climbing from 11 MB to
  18 MB in its first 30 s read as a leak; the 5 minute CI soak failed on a run
  whose RSS was flat for the remaining 4.5 minutes (and ended below its own
  30 s peak). The gate now baselines after a warm-up window and fails only on
  real growth: a 1.5x ratio with an 8 MiB floor, or a fitted trend (R2 >= 0.8,
  which a one-time step cannot reach) that would exceed 1.5x within an hour.
  `node scripts/soak.mjs --check-report <file>` re-runs the gates on a saved
  report.

### Security
- `url` 2.5.8 carried RUSTSEC-2026-0592: `Url::origin()` recursed once per
  `blob:` prefix with no depth limit, so a deeply nested `blob:` URL overflowed
  the stack and aborted the process. Bumped to 2.5.9, which takes the inner
  origin only for `http`, `https` and `file` and never recurses
  (`form_urlencoded` 1.2.3 comes with it). `url` arrives transitively through
  `reqwest`; flashbrowse never calls `Url::origin()`, but the bump keeps
  `cargo audit` clean and costs nothing.
- `zip` 4.6.1 carried six advisories (RUSTSEC-2026-0429, -0367, -0548,
  -0368, -0369, -0545). Upgraded to 9.8.1 with only the deflate feature
  enabled, since Chrome-for-Testing archives are deflate/store and the AES,
  LZMA, Zstd, bzip2 and ppmd decoders were never exercised. `cargo audit` is
  clean.

### Changed
- License is **Apache-2.0** (the same license as Playwright and Puppeteer).
  `LICENSE` added; `Cargo.toml` and the README updated.

## [1.0.0] - 2026-11-14

First public release. Single Rust binary, zero Python/Node/JVM, raw CDP over
WebSocket, AXTree-first compression, native MCP stdio server.

### Added
- `flashbrowse setup`: managed Chrome-for-Testing download
  (`~/.cache/flashbrowse/chrome/`, ~120 MB, once) - no manual Chrome install.
- MCP stdio server (protocol 2025-06-18, falls back to 2025-03-26 / 2024-11-05)
  with four tools: `browser_open`, `browser_act`, `browser_extract_markdown`,
  `browser_screenshot`.
- CLI: `mcp`, `open`, `act`, `dump`, `bench`, `setup`, `close` with
  `--chrome-path`, `--text-only`, `--session-id` persistence.
- `select` action (combobox/dropdown) via `DOM.resolveNode` +
  `Runtime.callFunctionOn` - never opens the native popup.
- Actionability checks for clicks (visible + stable, Playwright parity).
- Adaptive settle engine: cheap DOM polling, network-idle gate, AX-vs-DOM
  readiness gate and content-fingerprint verification, so the tree is never
  truncated (byte-identical output across repeated opens).
- Network interception: fonts, trackers and images blocked by default
  (image `alt` text survives in the AX tree); CSS deliberately not blocked.
- Stealth script: `navigator.webdriver`, `window.chrome`, plugins, mimeTypes,
  languages, platform/vendor, CPU/memory, permissions, WebGL masking.
- One-script installers (`install.sh`, `install.ps1`), CI on Linux/macOS/Windows,
  release workflow for 5 targets.

### Fixed (correctness)
- `AXNode` now matches the CDP schema exactly (`nodeId`, `backendDOMNodeId`,
  `value`, `ignoredReasons`, `properties`) - the old mapping silently dropped
  every action ID.
- Heading levels read from `properties` (was always 1).
- macOS select-all uses Cmd (Meta=4), not Shift (8).
- Key events send the DOM `code` (`a` -> `KeyA`).
- A malformed `tools/call` no longer terminates the MCP server.
- Stealth and network blocking are re-applied on session re-attach (they are
  per-`sessionId` settings).
- `select` no longer leaves the native dropdown open.
- Profile directories are removed reliably (synchronously, not in a thread
  that process exit could kill).
- `close` verifies the pid still belongs to Chrome before killing it; corrupt
  session files are cleaned instead of blocking cleanup.
- Invalid session ids are rejected before detaching (no orphaned browser).
- Oversize CDP frames fail their pending calls instead of timing out.

### Performance
- 3x - 23x fewer agent tokens than Playwright/Puppeteer accessibility
  snapshots (measured against the full tree, `interestingOnly: false`).
- 1.08x - 1.10x faster than Playwright/Puppeteer on the agent loop
  (524 ms vs 564/579 ms median, local page, same Chrome).
- 98.8% token reduction on a 50k-node synthetic AX tree (182 ms).
- 234 ms average for 20 sequential opens, 286 ms for a 100-action storm.

> The agent payload grew from 813 to 1215 tokens on the local benchmark page
> because the compressor stopped dropping table cells. The old number was
> smaller because the data was missing.

### Known limits (documented in README)
- Stealth defeats naive bots, not canvas/audio/TLS fingerprinting.
- MCP `browser_open` is URL-allowlisted (`http`, `https`, `data`, `about:blank`).
- Markdown extraction is lightweight, not a full Readability port.
- macOS/Windows binaries are ad-hoc signed; notarization needs an Apple
  Developer certificate (see `RELEASE.md`).
