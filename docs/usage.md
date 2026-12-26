# Usage guide

This guide covers the `flashbrowse` command line interface and the browser tools
provided by its MCP server. For repository structure, see
[Architecture](architecture.md). For measurement methods and results, see
[Benchmarks](benchmarks.md).

## Commands

```text
flashbrowse setup                    # download managed Chrome-for-Testing headless shell (~100-126 MB)
flashbrowse setup --chrome full      # download the full Chrome for Testing build (~200 MB)
flashbrowse setup --browser firefox  # download a managed Firefox build
flashbrowse setup --browser blood    # download Blood Browser (compatibility, pre-alpha)
flashbrowse setup --browser ladybird # download the pinned Ladybird AppImage (Linux x86_64)
flashbrowse open <url>               # compressed action tree (ephemeral browser)
flashbrowse open <url> --session-id s1   # ...and keep the browser alive
flashbrowse open <url> --engine firefox  # use an installed Firefox via WebDriver BiDi
flashbrowse act <id> --session-id s1 --action click --value ...
flashbrowse dump <url> --format markdown|axtree|raw|fidelity
flashbrowse dump <url> --format markdown --strict   # fail when the extraction lost text
flashbrowse dump <url> --format markdown --min-words 200  # fail when the payload is thin
flashbrowse bench <url>              # latency + token self-measurement
flashbrowse mcp                      # MCP stdio server for Claude Code / Cursor / Codex
flashbrowse close --session-id s1    # stop a persistent browser

flashbrowse doctor                   # environment diagnostics (exit 1 on failure)
flashbrowse doctor --json            # same, machine readable
flashbrowse stats                    # latency / token / error stats from the metrics trail
flashbrowse stats --limit 500 --json
flashbrowse update                   # download and install the latest release
flashbrowse update --check           # check only, do not install
```

Global flags: `--engine chrome|firefox`, `--chrome-path <p>`,
`--firefox-path <p>`, `--chrome-variant shell|full`, `--text-only`,
`--full-render`, `--resource-policy agent-default|text-only|full-render`,
`--stealth-profile host-native|windows`, `--no-sandbox`, `--allow-file`,
`--allow-link-local`, `--verbose`, `--log-format text|json`.

`open` launches a fresh browser on every call, so `--session-id` only keeps that
browser alive for later `act` calls; it does not make a second `open` reuse it.
Calling `open --session-id s1` twice is refused while the first browser is
still running, because launching again would overwrite the session record and
orphan the first browser. Stop it with `flashbrowse close --session-id s1`, or
use a different id. `act` has no navigate action, so to visit several URLs
without paying browser startup each time, run one `flashbrowse mcp` server and
call `browser_open` repeatedly: the MCP server reuses a connected session.
`browser_navigate` only does `back`, `forward`, and `reload`; it does not go to
a new URL.

Set `FLASHBROWSE_ENGINE=firefox` to select Firefox for MCP or other CLI
commands. `flashbrowse setup` installs managed Chrome only; install Firefox
with `flashbrowse setup --browser firefox`, or set `--firefox-path`/
`FIREFOX_PATH` to an executable that is installed elsewhere. A remote
Firefox WebDriver BiDi endpoint can be selected with `--bidi-url` when using
`--engine firefox`. It takes a plain `ws://` endpoint or an encrypted
`wss://` endpoint. Chrome CDP remains
the default. CI pins Firefox 161.0 for integration coverage; this does not
represent a cross-engine performance comparison.

On Firefox, restricted-policy screenshot preparation cannot re-request media
blocked inside child frames. If a screenshot needs those resources, use
`--resource-policy full-render` for that session so the media is not blocked.

On Firefox, closed shadow roots are captured through a preload hook that wraps
`Element.prototype.attachShadow`, so a document that had already loaded before
the hook was installed keeps its closed roots invisible until its next
navigation. That affects attaching to an older persistent session and adopting
an already-open popup; `open` and every later navigation are unaffected.

Typing a binary path for the engine you did not select is rejected instead of
silently ignored: `--chrome-path` requires `--engine chrome` and
`--firefox-path` requires `--engine firefox`. `flashbrowse doctor` is exempt
because it probes both browsers, so it accepts a path for each one.

Chrome discovery checks an explicit `--chrome-path`, then `CHROME_PATH` and
`CHROME_BINARY`, followed by system and managed installations. Set either
environment variable to use a browser outside the usual locations. Set
`FLASHBROWSE_PREFER_MANAGED=1` to check the managed installation before Chrome
on `PATH`. Run `flashbrowse setup` only when no suitable Chrome installation
is available.

**Two Chrome builds.** The managed install comes in two sizes, in two
directories that never overwrite each other:

| build | directory | size | cross-site iframe |
| --- | --- | --- | --- |
| `chrome-headless-shell` | `~/.cache/flashbrowse/chrome/` | ~100-126 MB | stays in the parent process |
| full Chrome for Testing | `~/.cache/flashbrowse/chrome-full/` | ~200 MB | gets its own process |

`flashbrowse setup` downloads the headless shell and
`flashbrowse setup --chrome full` downloads the full build. The full build
is the one that can read a cross-site iframe, because only it separates the
frame into its own renderer process.

Pick the build at runtime with `--chrome-variant shell|full` or the
`FLASHBROWSE_CHROME_VARIANT` environment variable (the flag and the
variable accept the same names). With `full`, the managed full Chrome is
preferred and a system Chrome is used when it is not installed; the headless
shell is never used for it, because it cannot do what the full build does.
An explicit `--chrome-path` or `CHROME_PATH` always wins over the
preference. `flashbrowse doctor` reports which build is in use and measures
whether it separates a cross-site frame.

## Installing browsers with setup

`flashbrowse setup [--force] [--chrome shell|full] [--browser ...]` downloads
the browsers flashbrowse drives. `--browser` accepts `chrome`, `firefox`,
`blood` and `ladybird`; it may be repeated, it accepts a comma-separated
list, and a browser named twice is installed once. Every named browser is installed in the order it
was named, and the first failure stops the run. Without `--browser` the command
installs managed Chrome and nothing else, which is what it has always done.
`--chrome shell|full` still picks the Chrome build, and only applies when
Chrome is one of the installed browsers. `--force` re-downloads a browser that
is already installed.

| `--browser` | Source | Installed into | Checked against |
| --- | --- | --- | --- |
| `chrome` (default) | Chrome for Testing | `~/.cache/flashbrowse/chrome/` or `chrome-full/` | nothing: Chrome for Testing publishes no checksum file |
| `firefox` (Linux only) | Mozilla's release archive, current release or `FLASHBROWSE_FIREFOX_VERSION` | `~/.cache/flashbrowse/firefox/` | that release's `SHA256SUMS` |
| `blood` | Blood Browser's own release assets | `~/.cache/flashbrowse/blood/` | that release's `SHA256SUMS` |
| `ladybird` | Ladybird's release manifest, pinned release 2026.52.0 | `~/.cache/flashbrowse/ladybird/` | the `sha256` of that manifest entry |

A Firefox, Blood Browser or Ladybird asset whose SHA-256 is not the one the
release publishes is never unpacked, moved into place or run, and a release
whose `SHA256SUMS` (or manifest entry) does not cover the asset is refused the
same way. The digest is computed while the bytes stream in, so nothing is held
in memory and nothing touches the install directory before the check passes.

**Firefox.** Linux x86_64 and aarch64 take the `.tar.xz` build. On macOS and
Windows the command refuses and names Mozilla's own installer and
`--firefox-path`, because the installer is the supported way to install
Firefox there. The managed install is the last candidate in Firefox discovery:
an explicit `--firefox-path`, then `FIREFOX_PATH`, then Firefox on `PATH`,
then the macOS application bundle, then `~/.cache/flashbrowse/firefox/`. A
system Firefox therefore still wins over the managed one.

**Blood Browser.** The published builds are Linux x86_64 (which needs AVX2 and
glibc 2.28 or newer, both checked before anything is downloaded), Linux arm64,
and macOS on Apple silicon. Every other platform, including macOS on Intel and
Windows, is refused with a message that says so. Blood Browser is pre-alpha
and is not an officially supported browser; the measured compatibility result
is in [Blood Browser](blood-browser.md). It speaks CDP, so flashbrowse
attaches to it instead of launching it, and only `open` and `mcp` accept
`--cdp-url`:

```text
flashbrowse setup --browser blood
~/.cache/flashbrowse/blood/blood-browser serve --cdp --port 9222
flashbrowse open --cdp-url http://127.0.0.1:9222 http://127.0.0.1:8765/table.html
```

**Ladybird.** The pinned release 2026.52.0 is installed from Ladybird's own
manifest (https://download.ladybird.org/releases.json): the Linux x86_64
AppImage entry of that release, checked against the `sha256` the manifest
publishes for it. Every other platform is refused with a message that says so,
because this build installs that one AppImage. The AppImage is extracted with
`--appimage-extract`, so no FUSE is needed, and the extracted tree lands at
`~/.cache/flashbrowse/ladybird/squashfs-root/`, with the driver at
`~/.cache/flashbrowse/ladybird/squashfs-root/usr/bin/ladybird-driver`. The
AppImage does not bundle `libOpenGL.so.0` or `libEGL.so.1`: setup checks for
them with `ldconfig -p` and names the packages that provide them (`libopengl0`
and `libegl1` on Debian and Ubuntu) instead of installing them. After a
successful install it prints how to use the browser:

```text
flashbrowse open <url> --engine ladybird
```

## Existing browser profiles and file transfer

`flashbrowse open <url> --user-data-dir <directory>` launches Chrome with the
selected profile. Use `--cdp-url <http://host:port>` or a browser `ws://`
endpoint to attach to an existing Chrome process. Attached browsers remain
running when flashbrowse disconnects. The two options cannot be combined.
Both flags speak plain and encrypted WebSockets. `--cdp-url` takes an
`http://`, `https://`, `ws://` or `wss://` endpoint and `--bidi-url` takes a
`ws://` or `wss://` endpoint. An encrypted endpoint keeps its scheme: it is
never downgraded to a plain connection, so a failed handshake stays a failure.

The certificate of an encrypted endpoint is validated against the system
certificate roots, the bundled web roots and an optional certificate authority
file. A private certificate is trusted with `--wss-ca-file <path>` (PEM bundle)
or with the environment variable `FLASHBROWSE_WSS_CA_FILE`.

`--wss-insecure` (or `FLASHBROWSE_WSS_INSECURE=1`) accepts any certificate
and any host name. It switches the authentication of the server off, so it
belongs to a self-signed development endpoint and nowhere else. The endpoint
that is not authenticated is named in a warning on stderr, and the metrics
trail records `tls_insecure: true` for the session. A `wss://` endpoint whose
credentials appear in the URL is refused in a session file, because that file
is plain text; pass the endpoint again instead of keeping the session.

`flashbrowse doctor` reports the TLS backend and whether the certificate
validation is disabled.

A `--bidi-url` endpoint keeps its own path. The `/session` segment is added
only to an endpoint that carries no path of its own, so a hosted endpoint
whose path is already part of the address is not changed.
The MCP server accepts the same flags:

```text
flashbrowse mcp --cdp-url http://127.0.0.1:9222 --file-root ./browser-files
flashbrowse mcp --storage-state-root ./states
flashbrowse act 4 --session-id s1 --action upload --value ./report.pdf
```

MCP `browser_storage_state` imports or exports cookies and per-origin
localStorage using named JSON files under `--storage-state-root` (default
`~/.cache/flashbrowse/storage-state`). MCP `browser_upload` accepts paths only
within `--file-root` (default `~/.cache/flashbrowse/files`). Downloads are
saved under that root's `downloads` directory. `browser_downloads` reports
download progress and can wait for completion or cancellation. With
`--engine firefox` the byte counters are always `0`: WebDriver BiDi exposes
`browsingContext.downloadWillBegin` and `downloadEnd` but no progress events,
so only the state and filename are reported. Native
JavaScript alerts are accepted by default; confirms and prompts are dismissed.
Pass `dialog_action` to `browser_act` to override the next dialog, and include
`prompt_text` only when accepting a prompt.

## MCP tool groups

- **Re-read without navigation:** `browser_snapshot` rebuilds the action tree
  for the current page. Use it when the DOM changed on its own; a default call
  matches what `browser_open` would return for the same URL.
- **History & explicit waits:** `browser_navigate` (`back`, `forward`,
  `reload`) and `browser_wait_for` (`text`, `selector`, `url`,
  `network_idle_ms` with open `shadowRoot` traversal).
- **Richer inputs & framework clickables:** `browser_act` supports
  `double_click`, `right_click`, `drag_and_drop` (`target_action_id`), modifier
  key chords (`Control+K`, `Meta+Enter`, `Shift+Tab`), and element-targeted
  `scroll`. Non-ARIA clickable detection covers React `__reactProps$.onClick`
  and `cursor: pointer` elements (`cap = 48`) verified via
  `DOMDebugger.getEventListeners` (with `Runtime.releaseObjectGroup` cleanup).
- **Coordinate mouse input:** `browser_mouse` drives the
  pointer at viewport CSS pixels (`click`, `double_click`, `right_click`,
  `move`, `down`, `up`, `drag`, `wheel`), for canvas, maps and custom
  drag handles that carry no action id.
- **Stable targeting:** `browser_act` and `browser_fill_form` accept a
  `selector` or a `role` with `name` instead of `action_id`.
  `browser_locator` returns a locator that was verified against the page,
  and `browser_find` searches the tree for text or a pattern. An ambiguous
  target is an error, never a silent first pick.
- **Cookies and web storage:** `browser_cookies` (list, get, set, delete,
  clear) and `browser_web_storage` (local and session, with the same five
  operations) read and write the state a page keeps between visits.
- **Verification:** `browser_verify` runs read-only checks (`visible`,
  `text_visible`, `value`) and returns one verdict per check and no tree.
- **Opt-in geometry, depth and outlines:** every tree-returning tool takes
  `geometry` (a bounding box per actionable node, in viewport CSS pixels),
  `max_depth` (stop the tree at a depth and report what was left out), and
  the structural `outline`, `auto_outline_tokens` and `section` controls.
  All are off by default.
- **Console, network, headers & route mocking:** `browser_console`,
  `browser_network` (request/response logs, failed-only filter, response body
  inspection up to 64 KiB, persistent `set_headers`), and lazy `browser_route`
  (`Fetch.enable` wildcard fulfill/abort rules preserved across tab switches).
  `browser_console` takes `level` from the closed set `log`, `warning`,
  `error`, `info`, `debug`, `exception`; a misspelling is refused with that
  list instead of answering an empty log. Firefox reports a warning as
  `warn`, which is recorded as `warning` so both engines answer alike.
- **Isolated browser contexts:** `browser_contexts` (`list`, `create`,
  `select`, `close`) runs isolated incognito-like `BrowserContext` sessions in
  one Chrome process without leaking cookies, `localStorage`, or background
  tasks.
- **Emulation, permissions, element capture & PDF:** `browser_emulate`
  (viewport/mobile/DPR, timezone, locale, geolocation, permissions, color
  scheme, reduced motion, forced colors, offline, touch, full `reset`),
  `browser_screenshot` with `action_id` bounding-box clipping, and
  `browser_pdf` confined under `--file-root/pdfs/`. The color scheme, motion,
  forced colors, offline and touch knobs are Chrome-only, and Firefox reports
  an explicit error for them. `tap` works on both engines.

## Coordinate mouse input

`browser_mouse` drives the pointer at viewport coordinates, for the things
an action id cannot reach: a canvas, a map, a custom drag handle, or anything
a screenshot shows but the accessibility tree does not expose.

| Action | What it does |
|---|---|
| `click` | Presses and releases at `(x, y)`. |
| `double_click` | Does it twice, so the page sees a double click. |
| `right_click` | Uses the secondary button. |
| `move` | Moves the pointer without pressing. |
| `down` | Presses a button and keeps it held. |
| `up` | Releases a held button. |
| `drag` | Presses at `(x, y)`, moves to `(to_x, to_y)`, releases there. |
| `wheel` | Turns the wheel at `(x, y)` by `delta_x`/`delta_y`. |
| `tap` | Sends a touch start and a touch end at `(x, y)`. |

The `button` argument (`left`, `middle`, `right`) chooses the button for
`click`, `down` and `up`; it defaults to `left`. A `down` in one call
stays held for the next call, so `down`, `move` and `up` in three calls is
a drag.

**Coordinates are viewport CSS pixels.** The origin `(0, 0)` is the top left
of the visible viewport, and one unit is one CSS pixel, the same space
`getBoundingClientRect` reports. This holds on Chrome and Firefox alike, and
a device pixel ratio never changes it.

A screenshot PNG is a different space: it is rendered at the device pixel
ratio, so a coordinate read off an image has to be divided by that ratio
first. The set-of-marks capture avoids the conversion entirely, because it
returns action ids instead of pixels.

Both engines are covered by a live test that clicks a known button, checks
that the coordinates follow a scrolled viewport, and checks that a pressed
button is still held in the next call.

## Opt-in geometry and depth

The snapshot can carry a bounding box for every actionable node, and it can
stop at a depth. Both are off by default: a call that asks for neither gets
the tree exactly as it was, byte for byte, and pays nothing for the
measurement.

**Geometry.** Ask for it per call with `geometry: true` on any
tree-returning MCP tool (`browser_open`, `browser_act`, `browser_snapshot`,
`browser_mouse`, `browser_fill_form`, `browser_navigate`, `browser_wait_for`,
`browser_tabs`, `browser_upload`), or with `--geometry` on `flashbrowse open` and
`flashbrowse dump --format axtree`. Every actionable line then carries its
box:

```text
[3] Button: "Sign in" @x=40,y=60,w=200,h=60
```

The numbers are rounded integers in viewport CSS pixels: the same space
`browser_mouse` takes its coordinates in, and the same space
`getBoundingClientRect` reports. A screenshot PNG is a different space,
because it is rendered at the device pixel ratio.

Geometry costs one `DOM.getBoxModel` round trip per actionable node on
Chrome, issued eight at a time, and one in-page measurement per node on
Firefox. The measurement never scrolls the page. A tree is capped at 512
boxes; a node past the cap, a hidden node and a zero-size node are counted
as missing and reported, never guessed.

Measured with `flashbrowse bench <url> --geometry`, five sequential rebuilds
of the same page: 2 ms to 3 ms on a page with no actionable node, 67 ms to
79 ms on a page with about 30 links, and 9 ms to 14 ms on a page with 60
buttons.

**Depth.** Ask for it with `max_depth`, or with `--max-depth N` on the CLI.
Nodes below the limit are left out, and because a depth limit removes visible
text, the result says so:

```text
... 12 nodes below depth 2 omitted (9 with visible text)
```

The MCP result carries the same numbers as a JSON object on its last line:
`truncated`, `omitted_nodes`, `omitted_text_nodes`, `geometry_nodes`,
`geometry_missing`, `omitted_actionable_nodes`, `target_missing`, and the
outline accounting fields described below.

`flashbrowse dump --strict` treats a depth-limited or outline extraction as
incomplete and exits non-zero, so an unattended run cannot mistake a
truncated tree for a complete one.

## A smaller tree: the compact grammar, targeting and file output

Three opt-in levers shrink what a tree costs in context. None of them changes
the default grammar: a call that names none of them gets the same `Title:`/
`URL:` header and the same `Role: "name"` line shape 1.8.2 wrote. The one
default behavior change in 1.9.0 is duplicate removal: a line the compressor
used to print twice now prints once. With it come corrections, and these do
change a default render: a named landmark prints the name the page gave it
where 1.8.2 printed a bare role, a labelled list gains a line 1.8.2 never
printed, and the text inside a node the page gave a name stays in the tree
(see the changelog).

### Turning duplicate removal off

`FLASHBROWSE_NO_DEDUPE` renders the same page with the duplicate-removal passes
off, so the two trees can be compared. It is read once at startup and applies
to every surface, `open`, `act`, `dump` and the MCP server alike.

| value | effect |
|---|---|
| unset, or empty | duplicate removal on |
| `1`, `true`, `yes`, `on` | duplicate removal off |
| `0`, `false`, `no`, `off` | duplicate removal on |
| anything else | refused, with the value and the accepted spellings in the message |

The spellings are case insensitive (`TRUE`, `On` and ` yes ` all work). A value
this build does not know is an error that exits 1 rather than a quiet
"leave it on", because the caller asked for the opposite and would otherwise
compare two identical renders.

### The compact grammar

`--tree-format compact` on `open` or `dump`, `FLASHBROWSE_TREE_FORMAT=compact`
in the environment, or `tree_format: "compact"` on any tree-returning MCP tool.
The accepted values are exactly `text` and `compact`, on the CLI and in the
MCP schema alike. (1.9.0 development builds briefly accepted `v1` and `v2` as
aliases; no released version did, and they are gone.)
The renderer writes the same nodes, in the same order, with the same action
ids and states, but as role codes, decimal identifiers and a one-space indent
behind one header line, instead of a `Title:`/`URL:` header and one
`Role: "name"` line per node:

```text
# fb2 | http://127.0.0.1:8098/forms.html | flashbrowse fidelity - forms
 h1 Form fixture
 t Name
 tx #1 Name (value="Ada")
 ck #3 Subscribe (checked)
 g Plan
  ?legend Plan
  rd #4 Free
 b #7 Save
```

The default grammar stays `text`. The two grammars carry the same content;
the compact one costs 13.7 percent fewer cl100k_base tokens on the fixture
corpus. The action id after `#` is the same number `--target` and the MCP
`action_id` take. `docs/format-v2.md` is the full specification, including the
role-code table. A `tree_format` the
renderer does not know is an error, never a silent fall back to `text`.

### Targeting one subtree

`--target <id>` on `open` or `dump`, and `target` on the MCP tree tools,
renders one action id and its descendants, with one line per ancestor above
it. The output states exactly how many lines fell outside the scope:

```text
... 412 line(s) outside action id 7 omitted (scope: one subtree)
```

The id is read from the tree being acted on, so targeting is a second step
after the page has been seen once. An id the current tree does not have is an
explicit failure (`ActionNotFound`), never an empty tree: the CLI exits
non-zero and writes no payload file, and an MCP call returns an error. A
stale id from an earlier page is the common case, and it must cost a
re-read, not a silently empty region.

On a tool that changes the page, the scope is checked before the tool runs, so
an id the current tree does not have refuses the call and the page stays where
it was. A scope the tool itself removes, which a `browser_tabs` switch always
does, is reported as a note with the whole page instead: the action did happen,
and an error would tell an agent it did not.

### Outlines and structural sections

`--outline` on `open`, `dump` or `act`, and `outline: true` on a
tree-returning MCP tool, renders landmarks, dialogs, forms, tables, iframes
and headings instead of the full tree. Each structural entry gets an `s1`,
`s2`, ... handle, numbered in compressed document order, plus its exact line
and action counts and estimated subtree tokens. The handle is positional: it
names the same region for as long as the tree keeps its shape, and a page that
gains or loses a structural entry renames it, so read the handle from the
outline you are drilling into. The footer counts every omitted line,
visible-text line and actionable line. Nothing is silently truncated.

`--auto-outline-tokens N` and `auto_outline_tokens: N` return the full
lossless tree when its estimated size is within the budget, and otherwise the
largest payload that does fit. The budget is spent in value order, and the
report names the step it stopped on in `truncated_by`:

1. `null`: the full tree in the grammar you asked for.
2. `compact`: the same nodes in the compact grammar, which is the same content
   in a cheaper spelling.
3. `lean`: compact, with the optional annotations (state such as `checked` or
   `expanded`, and the geometry suffix) dropped. A control's own value is
   visible text and is never dropped.
4. `paged`: whole subtrees from the start of the tree, cut at a subtree
   boundary, with the rest left for the next call. The payload ends with the
   cursor to continue from: `--page N` on the CLI, `page: N` on an MCP tool.
   The cursor is a line number rather than an `sN` handle because a page ends
   where the budget runs out, and that is almost never a section start: on the
   Wikipedia fixture the `main` section is 96 percent of the page, so no
   section handle can name the middle of it. A page is always written in the
   compact grammar and counts its lines there, so the cursor names the same
   line whichever grammar the earlier call used.
5. There is no fifth step. A budget below one line of the tree returns the
   header and a note that names the smallest budget that would render a line,
   because returning an outline bigger than the ceiling would break the one
   promise the flag makes.

The number the budget is compared against is `estimate_tokens`: a cost model,
not a tokenizer, calibrated against `cl100k_base` so that it never reports less
than the real count of the text it measured. It charges a quarter of a token
per ASCII letter, a full token per digit, three quarters per punctuation
character, a token per line, and a per-script rate for anything outside ASCII,
with a surcharge on hash-shaped runs. On the recorded page corpus it
over-counts by 1.10 to 1.48 times and never under-counts, so a budget of
35,000 tokens holds at or below 35,000 real tokens and returns about three
quarters of a 3,500-line page rather than an outline of it. The estimate is
what `estimated_tokens` reports, and `tests/token_budget.rs` in
`flashbrowse-core` proves both halves with a real tokenizer.

Pass `--section s2` or `section: "s2"` to drill into one handle. The full
subtree and its ancestor lines are returned, with the number of lines outside
the scope stated. An unknown handle is an explicit error on `open`, `dump` and
every read-only MCP tool. `act` runs its action before it renders, so there an
unknown handle, or one the action renamed, answers with the whole page and a
note saying the action ran and nothing is scoped; losing the action's effect
to a scope that no longer exists would be worse. `target` and `section` are
mutually exclusive. The full `ActionMap` and compressed nodes
stay in the session during an outline, so an action id from the full tree,
`browser_find`, or a later section snapshot works without re-navigation.

A page cursor counts lines in the plan of the call that printed it, so a
cursor from a `--section` call names a different line on a later call that
drops the section. Page through one scope, or start the whole tree again from
line 1.

The MCP snapshot report includes `total_nodes`, `total_chars`,
`estimated_tokens`, `omitted_actionable_nodes`, `outline`, `truncated_by`,
`next_page`, `omitted_optional` and `target_missing` alongside the existing
omission counts. Default calls do not request an outline or a budget and
remain byte-identical.

### Writing the tree to a file

`--out <path>` on `open` or `dump` writes the tree to a file instead of into
the context, and prints one summary line instead:

```text
tree written to page.txt (48213 bytes, 1893 lines, 465 action ids)
```

A 50k-token tree then costs one line of context, and the caller reads the
region it needs. The file is written unwrapped and unmodified.

`--out` writes a regular file. If the path is a symbolic link it is refused
and the link is named, rather than the link being replaced by a regular file
while its target stays untouched. With `open --session-id`, a write that
cannot land closes the browser it launched and the error says so, so a failed
write never leaves a live browser behind.

Over MCP the same choice is `filename` on `browser_open` and
`browser_snapshot`. The name is a plain file name (letters, digits, `-` and
`_`, with an optional `.txt` or `.md`), the tree lands in the `trees`
directory under the configured file root, and a name with a path separator
is refused before the page is opened or read.

## Action ids belong to a document

The numbers in the tree are the action ids. They belong to the document
the tree was taken from: every document of a session gets its own block of
ids, so an id printed for one page never points at an element of another
page. Acting on an id of an earlier document fails with
`action id [N] not in current action map` instead of writing into whatever
element holds that number now.

The ids of a page are stable for as long as that page is the one on
screen. A tab switch back to a page keeps the ids the agent already has.
A navigation to another page gives the new page its own block, so the ids
of the old page are not valid there any more. Read the ids of the tree you
act on.

Inside one session an id is never reused and never points at two elements,
and that is what makes a stale id detectable instead of silent. The price is
that an id is not a position: the first element of a render is not
necessarily `#1`. Three pages opened one after another in one session print
`#1`/`#2`, then `#3`/`#4`, then `#5`/`#6`, and every one of those numbers is
what `act` takes. Do not cache "the first id" across calls; read the tree.

## The limits a request runs into

- **A value of one megabyte is refused.** A fill text, an evaluate
  expression and a route body larger than 1 MiB are refused before they
  reach the browser, with an error that names the limit and the size that
  was refused. The transport cannot carry such a value, so it would drop
  the request without answering it and the call would never return.
- **A frame of the MCP transport carries 1 MiB and 64 KiB.** A frame
  larger than that is answered with a parse error that carries the id of
  the request, so the caller is never left waiting for a reply that names
  nothing.
- **A capture above the pixel limit is refused.** An element clip that
  covers more pixels than the budget allows fails with an error that names
  the limit, and the session stays alive.
- **A depth limit states what it left out.** The tree says how many nodes
  it did not carry, so a limited tree is never read as a complete one.
- **An argument a tool cannot use is refused, never defaulted.** Every MCP
  argument is declared in `tools/list` with its type, and with its range or
  its closed set of values where it has one. A value of the wrong type, a
  value outside the range, a member the set does not hold and a `null` for a
  required key are refused with invalid params (`-32602`) before a browser
  is touched, and the message names the key and what was sent:
  `'status' must be at least 100 and at most 599, got 999`. A credential or
  a typed value (`password`, `username`, `http_auth`, `value`, `headers`) is
  described by its JSON type only, never echoed. A `null` for an optional
  key reads as absent, except that `browser_emulate` refuses a `null`
  `viewport`, `geolocation`, `permissions` or `touch` by name. A handler can
  only read a key its schema declares.
## Stable targeting

An element can be addressed in three ways: by the numbered action id of the
current tree, by a CSS selector, or by a role and an accessible name. The
last two are resolved against a fresh tree, so a target can never be
answered from a page the browser has already moved on from.

```json
{"action": "click", "selector": "#sign-in"}
{"action": "click", "role": "button", "name": "Sign in"}
{"action": "fill", "role": "textbox", "name": "Email", "value": "a@b.c"}
```

`browser_act` and `browser_fill_form` take `selector`, or `role` together
with `name`, instead of `action_id`. The three are mutually exclusive, and
an action that needs an element fails when none of them is given. With
`"exact": false` the name is matched as a case-insensitive substring
instead of exactly.

**Ambiguity is always an error.** A selector that matches two elements
fails, even when only one of them carries an action id, and the error
lists what matched. A role and a name that two elements share fails the
same way. There is no silent first pick.

**A locator is verified, not guessed.** `browser_locator` returns a locator
for an element of the current tree: an id, a test attribute, an aria label,
a name, a role and name pair, or a structural path. Every candidate is
checked against the page, and only one that matches exactly that element
is reported with `"unique": true`. When none of them does, the result says
`"unique": false` and reports how many elements the best candidate matches.
Pass `"require_unique": true` to fail instead of returning such a locator.

**The tree can be searched.** `browser_find` looks for text or a regular
expression in the current tree, optionally filtered by role, and returns
the matching lines with their action ids, the total number of matches and
whether the result was cut short:

```json
{"query": "Sign in", "role": "button", "limit": 20}
```

Selector matching reaches the main document and the frames the session
knows about on Chrome. On Firefox it reaches the top-level document and
its open shadow roots. A role and a name reaches the whole tree on both
engines, so it is the way to address an element inside a frame.

## Verification

`browser_verify` answers questions about the page without changing it: no
focus, no typing, no scrolling. Every call reads the page again, so a tree
the caller holds from an earlier moment cannot make a check pass. The answer
holds one verdict per check and no tree.

```json
{"checks": [
  {"kind": "visible", "selector": "#status"},
  {"kind": "text_visible", "text": "Saved"},
  {"kind": "value", "role": "textbox", "name": "Email", "contains": "@"}
]}
```

Each check reports `kind`, `ok` and `detail`. A `visible` check also
reports `in_viewport`, a `text_visible` check reports `match_count`, and a
`value` check reports the `value` that was read. The call reports
`all_ok` for the set.

**What "visible" means.** An element is visible when the page renders it:
it is connected, it is not hidden by `display: none`, `visibility: hidden`,
the `hidden` attribute or `aria-hidden="true"`, and it has a non-zero
layout box. `in_viewport` is reported separately, because an element below
the fold is visible but off screen. The tool never scrolls, so scrolling to
an element is the caller's choice.

**Hidden text never counts.** A `text_visible` check searches the visible
text of a freshly read tree. Text inside a collapsed section or a hidden
element is not in that tree, so it does not match.

**A wrong target is an error.** A selector that matches more than one
element fails, and so does a role and a name that two elements share. A
selector that matches nothing is a failed check, not an error, because the
page may simply not have that element yet.

**A value check reads the live value.** For an input, a textarea and a
select it reads the field value, and for a select it also reports the
selected option text. The comparison is `equals`, `contains`,
`non_empty` or `regex`.

## Cookies and web storage

`browser_cookies` and `browser_web_storage` read and write the state a page
keeps between visits. The answers hold the storage as data and no tree.

```json
{"action": "set", "name": "session", "value": "abc", "same_site": "lax"}
{"action": "list"}
{"action": "delete", "name": "session"}
{"action": "clear"}
```

Every cookie operation needs an `action`: `list`, `get`, `set`, `delete` or
`clear`. A `set` takes a `name` and a `value`, and optionally `domain`,
`path`, `secure`, `http_only`, `same_site` (`strict`, `lax` or `none`),
`expires` and `url`. The domain defaults to the host of the current page and
the path to `/`.

**The scope of a clear is the browser context.** `clear` removes every
cookie of the browser context of the session, not only the cookies of the
current page. A `delete` removes one cookie by name.

**The scope of web storage is the current origin.** `browser_web_storage`
takes an `area` (`local` or `session`) and an `action` (`list`, `get`,
`set`, `delete`, `clear`), plus a `key` and a `value` where they are
needed. `localStorage` belongs to the origin of the current document, and
`sessionStorage` belongs to the document itself, so it is per tab.

Cookie values are never written to the metrics trail: the record of a call
carries the action, not the value.

**The whole state keeps its own tool.** `browser_storage_state` still
imports and exports the entire cookie and `localStorage` state of a
session, and it is unchanged.
## Media, offline and touch emulation

`browser_emulate` configures what the page believes about the device it runs
on, next to the viewport, timezone, locale, geolocation and permission
arguments it already took.

| Argument | Values | What the page sees |
|---|---|---|
| `color_scheme` | `light`, `dark`, `no-preference` | `(prefers-color-scheme: dark)` or `(prefers-color-scheme: light)`. |
| `reduced_motion` | `reduce`, `no-preference` | `(prefers-reduced-motion: reduce)`. |
| `forced_colors` | `active`, `none` | `(forced-colors: active)`. |
| `offline` | boolean | `navigator.onLine` is `false` and every request fails. |
| `touch` | boolean | The page runs on a touch device: `(pointer: coarse)` matches and touch events are delivered. |
| `max_touch_points` | integer, 1 to 10 | The number of touch points the page reports. |

**Each call changes the knobs it mentions.** A knob the call does not mention
keeps the value it had, so setting the color scheme and then the touch
support does not undo the first call. `no-preference` and `none` clear that
one override, and `reset: true` clears all of them, the media, offline and
touch overrides included, alongside the device metrics, geolocation and
permission overrides.

**`tap`** sends a real touch: a `touchstart` at the point and the matching
`touchend`. Use it for a page that listens for touch instead of click.
`browser_act` takes `tap` with a target (`action_id`, `selector`, or `role`
with `name`) and taps the center of that element; `browser_mouse` takes
`tap` with `x` and `y` and taps that point of the viewport.

**An offline session fails fast.** `navigator.onLine` reads `false`, a
`fetch` rejects, and a navigation returns the network reason straight away
instead of waiting for the settle deadline. An offline session and the
resource policy or a route mock still compose: a blocked URL and a mocked
route are answered by flashbrowse, everything else fails at the network
layer.

**The overrides belong to the browser session, not to the page.** They are
re-applied when the session switches tabs or opens an isolated context,
exactly like the stealth script and the blocked URL list. A session that is
attached to a running browser starts from its configuration.

**Engine support.** Chrome carries every knob and `tap`. Firefox 161 answers
no WebDriver BiDi command for the knobs: `emulation.setEmulatedMedia`,
`emulation.setReducedMotion`, `emulation.setOffline`,
`emulation.setTouchEmulation` and `network.setCacheDisabled` are all
`unknown command`, so on Firefox each knob returns an explicit "not supported
on this engine" error instead of doing nothing.

`tap` works on Firefox. A BiDi touch pointer action sends `touchstart` and
`touchend` to the page, and the tap reads the page back: a `touchstart` that
never arrived is an error, never a success. Two cases cannot be judged from
the context the tap was sent to, and neither is reported as a failure: a tap
whose point lies over a frame delivers its event inside that frame, and a tap
that navigated the page took the probe with it.

The profile preference `dom.w3c_touch_events.enabled` is not needed for that.
Measured on Firefox 161.0 a tap delivers its touch events with the preference
off; the preference only exposes the `TouchEvent` interface to page scripts,
and flashbrowse never writes a profile it does not own.

**The touch point count is the one knob Chrome does not always answer.** The
managed headless Chrome reports `navigator.maxTouchPoints` as 0 with touch
emulation on, with mobile device metrics and with the `--touch-events`
launch flag. The session therefore tells the page which count was asked
for, and `browser_emulate` reads the page back and says what it reports, so
a caller is never told a count the page does not see. The touch support
itself is real: `(pointer: coarse)` matches and a `tap` delivers touch
events.

## Cross-site iframes

A cross-site iframe runs in its own renderer process. The frame tree of the
page session does not list it, so a walk that starts from that tree can never
see it. flashbrowse reads such a frame from its own session and splices its
content under the `<iframe>` element, so the content of a cross-site frame
has action IDs like any other element, in document order.

The frames of a page are found four ways, and every candidate has to prove it
belongs to the page:

- the frame tree of the page session, for the frames that share its process,
- the frame events the page emits (`Page.frameAttached` and its siblings),
- the target list, where an out-of-process frame is a target of type `iframe`
  whose id is the frame id,
- the accessibility tree of the page, where an `<iframe>` element names the
  frame it owns.

A frame of another page that reaches the walk is dropped without being
counted: the page session has no owner element for it.

**What the tree says about frames.** When the frame walk reports at least one
frame of this page in any of these states, `browser_open` and the action tools
add one line to the tree and give the count of each state:

```
[flashbrowse: 2 of this page's child frame(s) are not in this tree: 1 could not be read, 0 beyond the 32 frame cap, 1 still loading, 0 empty]
```

The line is printed by `open` and by the tools that return a tree after an
action. `dump` does not carry it: `dump` renders the nodes it collected
directly and never calls the session rebuild that writes the line. A frame
whose document the browser reports as an error page (for example a refused
connection) is read as that page, so it does not count as a frame that could
not be read.

The line is covered two ways. Its counts are unit-tested in `frame_note`
(`crates/flashbrowse-core/src/session/actions.rs`), and
`a_frame_with_no_content_is_counted_in_the_coverage_note`
(`crates/flashbrowse-core/tests/frame_budget.rs`) makes it print through
`open`: a same-origin iframe that carries a `title` and whose document is an
empty body is discovered by the walk and judged empty, so the tree ends with

```
[flashbrowse: 1 of this page's child frame(s) are not in this tree: 0 could not be read, 0 beyond the 32 frame cap, 0 still loading, 1 empty]
```

The `title` is what makes the case deterministic: without an accessible name
the `<iframe>` element is ignored in the accessibility tree, the walk never
discovers the frame, and no line is printed.

The note counts only the frames of this page. A frame of another page is not
content of this tree, so it is never blamed here, and it never consumes the
budget of the frames that are.

**A frame inside another frame is read, and cannot be acted on.** Its content
is in the tree under the element that owns it, in document order, and the note
says how many such frames there are:

```
[flashbrowse: 1 frame(s) of this page are read but cannot be acted on: they live inside another frame]
```

An element inside such a frame carries no action id, because a coordinate
inside it needs the offset of the frame it lives in composed with its own, and
a click that lands somewhere else would be reported as a success. A read-only
check (`browser_verify`) answers for those elements, and an action on one is
refused with the reason instead of being reported as "no element matches".

A frame that has not loaded yet keeps the page from settling, so `browser_open`
waits for it; the wait is bounded, and a frame that never loads is reported
instead of being left out in silence.

**Engine support.** A frame only leaves the parent process in a browser with
renderer process separation: the full Chrome, not the managed
`chrome-headless-shell`. On a browser without it the frame stays in-process
and the existing path reads it. `crates/flashbrowse-core/tests/oopif.rs`
covers the tree, a click, a fill and a select inside a cross-site frame, and
skips with the name of the browser when the build cannot isolate the frame.

**Getting a build that can isolate a frame.** The managed browser flashbrowse
installs is `chrome-headless-shell`, which has no renderer process
separation. Install the full Chrome for Testing build and select it:

```text
flashbrowse setup --chrome full
FLASHBROWSE_CHROME_VARIANT=full flashbrowse open https://example.com
```

`flashbrowse doctor` says which build is in use and measures the separation
directly: it loads a page whose frame comes from another site and asks the
browser for its target list. A frame that got its own target was separated.
When the browser in use cannot separate the frame, the check says so and
names the build.

## Tabs, forms, and accessibility trees

- **Multi-tab & popup lifecycle:** `browser_tabs` lists, selects, and closes
  pages (rejecting closing the last tab). Popups opened by `browser_open` or
  `browser_act` are tracked via `Target.targetCreated` / `attachedToTarget`,
  settled automatically, and fall back to their opener when closed.
- **Batched form filling (`browser_fill_form`):** update multiple
  `{action_id, value}` fields from one starting tree in a single call and get
  back one authoritative refreshed tree (or completed IDs plus the refreshed
  tree if a field becomes unavailable mid-batch).
- **Nested trees, open shadow roots, and clickable non-ARIA elements:**
  sessions default to indented `render_nested` output (flat `render` remains
  available), settle tracking and `browser_extract_markdown` traverse open
  `shadowRoot`s, and visible non-ARIA elements with explicit click handlers
  (`<div onclick>`, `.onclick`) receive action IDs in document order without
  duplicating text or wrapping already-actionable buttons/links.
- **Live policy switching & coherent stealth profiles:** changing
  `resource_policy` in MCP updates `Network.setBlockedURLs` on the live session
  without restarting Chrome. `--stealth-profile host-native|windows` (default
  `host-native`) strips `HeadlessChrome` and keeps `User-Agent`,
  `navigator.platform`, and Client Hints coherent.
- **Transport & latency gains:** POSIX pipe transport on Unix, adaptive
  post-action settle, and bounded concurrent child iframe fetching reduced
  `cold_open` p95 by 29.4%, `warm_open` p95 by 16.8%, and `warm_act` p95 by
  85.8% (`445.2 ms -> 63.3 ms`).

## Markdown extraction

`flashbrowse dump <url> --format markdown` and the MCP tool
`browser_extract_markdown` run the same in-page extractor, in Chrome and in
Firefox alike. It walks the page in document order and keeps **every visible
word**, so a table or `div` layout reads the same as a page built from
paragraphs. Headings, lists, code blocks, table rows and links come out as
Markdown, hidden text (`display:none`, `visibility:hidden`, `aria-hidden`,
the `hidden` attribute) stays out, and no block is truncated.

The extractor also measures itself: it compares the Markdown against the text
the browser itself renders for the page and reports the coverage. `dump`
prints that report on stderr for **every** Markdown extraction, and the MCP
tool appends it to its result, so a reader can judge a short payload without
guessing:

```
flashbrowse: markdown carries 661/662 words of the page text (99.8%), 336 links, 0 hidden words skipped, 0 collapsed sections
```

When the Markdown carries less than 95% of that text, `dump` prints a warning
as well and the MCP tool appends a warning line to its result. The command
still succeeds, because a short page is allowed to be short: the warning
reports a gap in the extraction, not a page that simply has little on it.

The report also counts the text the page hides and the collapsed sections on the
page. A collapsed section, a hidden tab panel or a language picker is not
rendered, so the accessibility tree never carried it and neither does the
Markdown. When the page has collapsed sections, `dump` says how many and
points at the way to read that text: open the page and click the control that
reveals it.

The same numbers go into `~/.cache/flashbrowse/metrics.jsonl` as the
`coverage` field of the record, so a short extraction can be told apart from
a complete one later, without the page.

Two flags turn the report into a check, for a workflow that reads pages
unattended:

| flag | effect |
|---|---|
| `--strict` | exit non-zero when the Markdown covers less than 95% of the page text |
| `--min-words N` | exit non-zero when the payload carries fewer than N words of the page text |

Both write the payload to stdout first, so the caller can see what was
extracted; the exit code is what an unattended workflow reads.

**The coverage floor.** A coverage ratio needs enough text to mean something,
so the check only applies to a page with at least **30 words** of page text.
Under that floor `--strict` does not fail on coverage: a page with 12 words is
exempt, because a ratio over 12 words says nothing about the extraction.
When `--strict` exempts a page, `dump` says so on stderr, and never on stdout,
so the payload stays clean for the caller that reads it:

```
flashbrowse: note: the strict coverage check was skipped: the page has 12 words, fewer than the 30-word floor, so the coverage ratio is not judged. --min-words N sets a floor of its own and applies to this page too.
```

`--min-words N` is a floor of its own, on the words the payload carries, and
it applies to a page the coverage floor exempts. A workflow that wants a
check on a short page asks for `--min-words N` instead of relying on
`--strict`.

## URL handling and resource policy

The scheme is optional, like an address bar: `flashbrowse open example.com`
uses `https://`, while local hosts (`localhost:3000`, `127.0.0.1`, `::1`,
`*.local`, RFC1918 addresses) use `http://` because a dev server is plain HTTP
in practice. An explicit scheme is never rewritten. Anything that cannot be a
URL (a search query, a bare path) fails with the fix in the message instead of
a CDP error. `dump` and `bench` resolve the same way. MCP `browser_open`
resolves the same way too, then still applies its allowlist (`http`, `https`,
`data`, `about:blank`).

A `file://` URL is refused on every surface, the CLI and the MCP server alike,
unless the caller asks for it explicitly with `--allow-file` or
`FLASHBROWSE_ALLOW_FILE=1`. A local file is a way to read the machine the
browser runs on, and an agent that can run a shell there can read the file
anyway, so the rule is one switch everywhere instead of one switch per
surface. The refusal happens before the browser starts and names the opt-in.

Precedence: `--resource-policy` > `--full-render` / `--text-only` >
`FLASHBROWSE_RESOURCE_POLICY` > `agent-default`. Conflicting flags fail
loudly rather than silently picking one.

## Screenshots and PDF export

**One MCP for hands and eyes:** after `browser_open` / `browser_act`, call
`browser_screenshot` on the same session (do not start Playwright or a second
browser MCP). In `agent-default` and `text-only` modes, screenshots and PDF
exports temporarily allow blocked images and fonts, then attempt to re-request
blocked page images and pending CSS webfonts. Chrome does not retry a request
that the network layer already blocked. Recovery is best-effort and can miss
unavailable images, pages with more than 200 blocked images, or fonts that
cannot be identified in a stylesheet. Coverage includes a cross-origin
stylesheet with a signed font URL; that case does not imply every page or font
format will recover. The capture waits up to `timeout_ms` for network, image,
and font readiness, then proceeds best-effort if the deadline expires. Under
`full-render`, tracker URLs remain blocked and font/image blocks are not
lifted; lazy-content preparation can still run before the readiness wait.

**Set-of-marks (`marks: true`):** the capture comes back with a numbered tag
drawn on every action ID that intersects it, plus a text block listing those
marks as `[id] role: "name"`. The numbers are the `action_id` values
`browser_act` accepts, so a vision model can look at the picture and act by
number. Labels are composited onto the PNG **after** capture: nothing is
injected into the page, so the accessibility tree, the layout, and any later
screenshot are unaffected, and a cancelled capture cannot leave a label behind.
Marks are reported in document CSS pixels and mapped through the capture's own
origin and scale, so they are correct for a viewport capture, a full-page
capture, an element clip, and a device pixel ratio other than 1. An element
outside the captured region is not marked at all. Combining `marks` with
`action_id` clips first and then marks only what the clip contains.

A mark is listed only when its number was actually drawn. The tag shrinks to
fit a small element clip rather than being dropped, and a picture too small for
even the smallest tag is left unmarked instead of being listed as marked. The
listing is bounded at 200 marks and 120 characters per name. Every action ID
of the page is either listed or counted: the count of IDs that were not marked
covers all three reasons a tag can be missing, which are the IDs past the
500-box cap, an element with no measurable box, and an element outside the
captured region. A
capture larger than 64 megapixels is refused with an error naming the size,
because decoding it would allocate hundreds of megabytes; capture a viewport or
an element clip instead.

## Comboboxes and `select`

`browser_act {action: "select", action_id, value}` handles both kinds of
control:

- **Native `<select>`:** the option is matched and the value set in JavaScript,
  so the native dropdown popup never opens. `input` is dispatched before
  `change`, and both are `composed`, so a listener outside a shadow root
  still sees them.
- **Framework combobox** (`role="combobox"`, `aria-haspopup="listbox"`, or a
  wrapper around one): the control is opened with a real click, the option list
  is read from the popup this combobox owns, and the matching option gets a
  real click. A combobox that only renders options after typing (React Select,
  MUI Autocomplete) is typed into first, without clicking again, because a
  second click on a toggle-style combobox closes the popup.

The option list is scoped to the element named by `aria-controls` / `aria-owns`,
else to a visible listbox or menu, else to `role="option"` anywhere. A
navigation menu or an unrelated `data-value` element elsewhere on the page is
therefore never mistaken for the popup. When several options match, the one
nearest the combobox wins. A combobox inside a same-process iframe works: the
option rectangle is converted to the top frame's viewport before the click.

Matching follows the reference implementations: zero-width characters are
stripped, whitespace is trimmed and collapsed, the option label is compared
case-sensitively, and the option `value` is an exact fallback. Disabled options
are never selected, including an option inside a disabled `optgroup` or an
`aria-disabled` ancestor.

A text that matches no option, or a target that is neither a `<select>` nor a
combobox, is an **error** and the selection is left unchanged. The no-match
error lists the options that were available before any typing narrowed the
list. A click that did not take effect is an error too: the popup closing or
the value changing is what counts as success, so a missed click can no longer
be reported as a successful selection. Every failure sends Escape to dismiss
the popup and rebuilds the action map, so the IDs the caller holds still
describe the page. Dismissal depends on the page handling Escape, which every
real framework combobox does; a hand-rolled one that ignores Escape keeps its
popup open, and the rebuilt tree then describes the page with the popup open.
This is a behavior change from v1.6.1, where a miss was only written to the
stderr log and the call still returned a tree.

One case does not work, and it is locked by
`crates/flashbrowse-core/tests/select_limitations.rs` so the behaviour cannot
change silently:

- Options inside a **closed** shadow root: the option search cannot see them,
  so `select` fails with `no option matching ...`. Options inside an **open**
  shadow root do work.

An **out-of-process (cross-site)** iframe is not a limitation any more. On the
managed full Chrome build the frame is read from its own session and spliced
under the owner element, so its content has action IDs and `select` reaches
the option it names. See [Cross-site iframes](#cross-site-iframes) for what
that costs: the walk reads at most 32 child frames, and a frame that could not
be read, one still loading, one that never loaded and one beyond the cap are
counted and stated in the tree rather than dropped in silence.

A same-host cross-origin iframe is in-process and does work, for `select` and
for a plain click; `crates/flashbrowse-core/tests/select_cross_origin.rs`
covers both. The offset rule behind it is measured, not assumed:
`DOM.getBoxModel` on the main session reports main-frame relative quads for an
in-process frame, while an in-page `getBoundingClientRect` is always
frame-local, so only the latter takes the owner frame offset.

`browser_pdf` prints with **print media**, so `@media print` rules apply. Its
output is confined under `--file-root/pdfs/<name>.pdf`. Paper size and margins
are in inches and default to US Letter (8.5 x 11) with 1 cm margins:
```jsonc
{
  "name": "receipt",
  "paper_width": 4.0,      // fallback unless a CSS @page size is preferred
  "paper_height": 6.0,
  "margin_top": 0.1, "margin_right": 0.1, "margin_bottom": 0.1, "margin_left": 0.1,
  "prefer_css_page_size": false,
  "prepare_lazy_content": true,
  "timeout_ms": 8000        // readiness poll budget, at most 60000 ms; below 500 is raised to 500
}
```

Set `prefer_css_page_size: true` to prefer a size declared by the page's `@page`
rule. If no CSS page size is declared, the explicit paper dimensions remain the
fallback. The readiness polling phase is bounded by `timeout_ms` after resource
and lazy-content preparation; those preparation steps can add time before the
polling budget begins. If the deadline expires while a font, image, or network
request is still pending, capture continues with the page's current rendering.

For MCP calls, the 120-second `tools/call` deadline covers tool execution. If a
screenshot or PDF task is aborted at that deadline, the recovery path waits up
to 16 seconds for the temporarily changed resource policy to be restored. If
restoration fails, flashbrowse closes the affected isolated context or resets
the shared browser, and that cleanup can add more time before the error reply.
A tool error can therefore arrive after 120 seconds. The `timeout_ms` option
does not bound this overall MCP response time.

## Observability

Every operation (CLI **and** MCP tool calls) appends a record to
`~/.cache/flashbrowse/metrics.jsonl`:

```json
{"ts":1794660615,"op":"mcp:browser_open","target":"https://example.com","ms":512,"tokens":1215,"actions":24,"ok":true}
```

`flashbrowse stats` aggregates that trail:

```text
flashbrowse stats  (last 200 operations)
  latency   p50 282 ms   p95 1453 ms   max 1962 ms   avg 351 ms
  payload   p50 1215 tokens   total 1834631 tokens   avg 12.4 actions
  errors    15 (0.60%)
```

Logs go to **stderr only** (stdout stays pure JSON-RPC, which MCP requires).
`--log-format json` makes every log line a single JSON object, ready for a log
shipper:

```sh
flashbrowse open https://example.com --log-format json
```

## Update channel

`flashbrowse update` checks GitHub Releases for a newer tag. The channel is
selected with `FLASHBROWSE_UPDATE_CHANNEL`:

| value | picks |
|---|---|
| `stable` (default) | the latest `vX.Y.Z` release |
| `beta` | the latest `vX.Y.Z-beta*` / `-rc*` |
| `nightly` | the latest `vX.Y.Z-nightly*` |
| `off` | never check |

Without `--check`, `flashbrowse update` downloads the matching platform
archive from GitHub Releases and replaces the running executable in place. Pass
`--check` to only report whether a newer release is available.

The GitHub API allows 60 requests an hour per IP without a token, which a
shared or CI network can use up. Set `GITHUB_TOKEN` (or `GH_TOKEN`) to a
GitHub token and the update check authenticates with it. The stable channel
does not need the API at all: the releases page redirects to the tag it
shows, so `flashbrowse update` still works on a machine whose anonymous
limit is used up. When neither path works, the error names the reset time and
the way out, instead of a bare `403`.

## The browser sandbox

Chrome runs every page in an OS level sandbox, so renderer code that a page
manages to run cannot reach the rest of the machine. flashbrowse keeps that
sandbox on. When the sandbox cannot start, Chrome refuses to launch and says
so:

```
No usable sandbox!
```

`--no-sandbox` is a global flag, so every subcommand accepts it, and it
reaches every path that launches a browser: `open`, `dump`, `bench`, `mcp` and
`doctor`.

```text
flashbrowse --no-sandbox open https://example.com
flashbrowse dump https://example.com --no-sandbox --format markdown
flashbrowse doctor --no-sandbox
```

`FLASHBROWSE_NO_SANDBOX=1` does the same for a shell that cannot pass flags.
The flag wins over the variable: `--no-sandbox=false` keeps the sandbox on
even when `FLASHBROWSE_NO_SANDBOX=1` is set, and the variable is read only when
the flag is absent.

`act` attaches to a browser that is already running and launches nothing, so
the flag changes nothing there. `setup`, `close` and `stats` launch no browser
either.

`flashbrowse doctor` reads the browser's own error text. A session that failed
because the sandbox could not start is reported as a sandbox failure, with the
remedy in the message, instead of the shared library advice that never helps.

Ubuntu 24.04 ships glibc 2.39 and restricts unprivileged user namespaces with
AppArmor. That restriction, not the glibc version, is what stops the Chrome
sandbox from starting there: Chrome prints `No usable sandbox!`, and
`--no-sandbox` is the workaround.

## Local files

A `file://` URL reads a file on the machine the browser runs on. flashbrowse
refuses it everywhere by default: `open`, `dump`, `bench`, MCP `browser_open`
and the library all refuse a local file unless the caller opted in.

```text
flashbrowse --allow-file open file:///tmp/page.html
flashbrowse --allow-file mcp
```

`FLASHBROWSE_ALLOW_FILE=1` does the same for a shell that cannot pass flags.
The flag wins over the variable, so `--allow-file=false` keeps local files
closed even when the variable is set. The refusal names the opt-in:

```text
flashbrowse: local files are closed by default: 'file:///tmp/page.html' is a file:// URL; open it with --allow-file or FLASHBROWSE_ALLOW_FILE=1
```

The opt-in is per invocation. A session file does not carry it, so a stored
session that is reopened without `--allow-file` refuses a local file again.

## Link-local and cloud metadata addresses

The instance metadata service of a cloud host answers on a link-local address:
`169.254.169.254` returns the instance's temporary credentials, and
`metadata.google.internal`, `[fe80::1]`, `[fd00:ec2::254]` and
`100.100.100.200` are the same service on other providers. A page can carry
one of those addresses, so MCP `browser_open` refuses them by default, before a
browser is launched, on both engines. The policy lives in
`flashbrowse_core::url_norm::check_link_local_url`, beside the `file://` rule,
so it is one rule with one switch.

```text
flashbrowse --allow-link-local mcp
```

`FLASHBROWSE_ALLOW_LINK_LOCAL=1` does the same for a shell that cannot pass
flags, and the flag wins over the variable. RFC1918 addresses (`10.0.0.0/8`,
`172.16.0.0/12`, `192.168.0.0/16`) and `localhost` stay reachable, and the CLI
is not affected: a person who types a metadata address means it, while an
agent reading a hostile page does not.

## `flashbrowse doctor`

Pre-flight diagnostics for agents and CI: Chromium presence and version,
Firefox presence and version, managed-Chrome install, cache-dir writability,
free temp space, available memory, stored sessions, and orphaned browser
processes. Exits `1` if a blocking check fails.

The Chromium check launches and shuts down a real browser session, then runs the
browser's `--version` probe and requires both steps to succeed. This catches a
browser binary that prints a version but cannot start because a shared library
is missing. The Firefox check does the same with a real WebDriver BiDi session:
a Firefox that cannot report its version is a failure, and a Firefox that is not
found is reported as optional unless `--engine firefox` is selected.

```text
flashbrowse doctor
flashbrowse doctor --json
```

