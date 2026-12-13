<p align="center">
  <img src="https://raw.githubusercontent.com/nhrbuilds/flashbrowse/main/assets/icon.png" alt="flashbrowse icon" width="128" height="128">
</p>

# flashbrowse

A single-binary browser controller and token-compression engine for LLM agents,
written in Rust. Official documentation is at [nhrdev.com/flashbrowse/docs](https://nhrdev.com/flashbrowse/docs).

- Uses Chrome through the Chrome DevTools Protocol (default, with POSIX pipe
  transport where supported and WebSocket transport for attachment and
  persistent sessions) or Firefox natively through WebDriver BiDi (`--engine firefox`).
- Compresses the accessibility tree into an action-oriented text view while
  preserving visible content and document order.
- Provides a native MCP stdio server for Claude Code, Cursor, Codex, and other
  MCP clients.
- Runs without Python, Node, or JVM dependencies. Chrome or Firefox is a
  separate system dependency: `flashbrowse setup` downloads a managed Chrome
  for Testing build, or point flashbrowse at an installed Chrome or Firefox.

Stealth helps with basic bot checks, but does not hide canvas, audio, or TLS
fingerprints. `select` matches an option's text or value. Markdown extraction
is lightweight and does not replace a full article parser.

Firefox WebDriver BiDi sessions are available via `--engine firefox` (or
`FLASHBROWSE_ENGINE=firefox`), `--firefox-path`/`FIREFOX_PATH`, and `--bidi-url`,
launching headless Firefox directly without `geckodriver`. See the
[usage guide](https://github.com/nhrbuilds/flashbrowse/blob/main/docs/usage.md)
and [architecture guide](https://github.com/nhrbuilds/flashbrowse/blob/main/docs/architecture.md).

## Install

macOS and Linux:

```sh
curl -fsSL https://raw.githubusercontent.com/nhrbuilds/flashbrowse/main/install.sh | sh
```

Windows PowerShell:

```powershell
irm https://raw.githubusercontent.com/nhrbuilds/flashbrowse/main/install.ps1 | iex
```

If Chrome is already installed, `flashbrowse setup` is optional. Otherwise,
download managed Chrome once, then open a page or start the MCP server:

```sh
flashbrowse setup
flashbrowse open https://example.com
flashbrowse mcp
```

A cross-site iframe only gets its own renderer process in the full Chrome
build, not in the small headless shell. Install that build as well when a
page has a cross-site frame, and select it with `--chrome-variant full` or
`FLASHBROWSE_CHROME_VARIANT=full`:

```sh
flashbrowse setup --chrome full
FLASHBROWSE_CHROME_VARIANT=full flashbrowse open https://example.com
```

Firefox is not installed by `flashbrowse setup`. Install Firefox separately,
then select it for a command with `--engine firefox` or set
`FLASHBROWSE_ENGINE=firefox` for an MCP server. Pass `--firefox-path` or
`FIREFOX_PATH` when it is not discoverable on `PATH`.

On Linux, `flashbrowse setup` downloads a browser binary but installs no system
packages. Chrome needs its own shared libraries, and the section below lists
them. macOS and Windows need nothing extra for the browser.

Or install from this repository with Cargo:

```sh
cargo install --locked --git https://github.com/nhrbuilds/flashbrowse flashbrowse-cli
```

An encrypted endpoint is supported on both `--cdp-url` and `--bidi-url`. Its
certificate is validated against the system roots, the bundled web roots and an
optional certificate authority file (`--wss-ca-file <path>`, or
`FLASHBROWSE_WSS_CA_FILE`). `--wss-insecure` accepts any certificate and any
host name; it switches the authentication of the server off, it is named in a
warning on stderr, and the metrics trail records `tls_insecure: true`.

flashbrowse is not published on crates.io, npm, or Homebrew.

See the [official documentation](https://nhrdev.com/flashbrowse/docs) or the repository
[usage guide](https://github.com/nhrbuilds/flashbrowse/blob/main/docs/usage.md)
for CLI commands, browser profiles, contexts, files, dialogs, and MCP setup.

## Requirements and platform support

These are runtime requirements for the prebuilt `flashbrowse` binaries, not the
development setup for this repository.

- **Native release targets:** Linux x86_64 and aarch64 with glibc 2.39 or newer,
  macOS x86_64 and arm64, and Windows x86_64. The glibc requirement applies only
  to Linux.
- **Browser:** Chrome or Chromium (default, or managed Chrome for Testing from
  `flashbrowse setup`), or Firefox with `--engine firefox` (WebDriver BiDi).
  CI provisions Firefox 161.0 for integration coverage. Chrome benchmarks and
  soaks recorded here used Chrome 147.

The Linux binaries are dynamically linked to glibc. They are not fully static
binaries.

## Native runtime packages

Two separate things need system libraries, and neither installs the other.

`flashbrowse` itself is small: it links glibc, `libgcc_s`, and `libm`. Chrome is a
much larger dependency that links its own set. `flashbrowse setup` downloads a
browser binary and unpacks it; it does not install packages, and installing
Chrome does not install `flashbrowse`'s libraries. On a minimal Linux image you
need both lists.

`flashbrowse doctor` honors `--chrome-path`/`CHROME_PATH`, launches a browser
session, and checks its version. This catches binaries that print a version but
cannot start a session. If `flashbrowse open` still fails with
`Chromium exited before publishing DevTools WebSocket URL`, check the libraries
directly:

```sh
ldd ~/.cache/flashbrowse/chrome/chrome-headless-shell | grep 'not found'
```

**Arch Linux, x64 or arm64:**

```sh
sudo pacman -Syu --needed --noconfirm glibc libgcc alsa-lib at-spi2-core dbus glib2 libdrm \
  expat libffi mesa nspr nss pcre2 systemd-libs util-linux-libs libx11 libxau \
  libxcb libxcomposite libxdamage libxdmcp libxext libxfixes libxi libxkbcommon \
  libxrandr libxrender zlib fontconfig ttf-liberation
```

For text layout in screenshots and PDFs, install `fontconfig` and at least one
general-purpose font package. In a local 300x60 heading fixture, the PNG was
1424 bytes without a system font and 1623 bytes with one; other pages and fonts
will differ. For example, Arch users can install `noto-fonts`.

**Ubuntu or Debian, x64 or arm64:**

```sh
sudo apt-get update
sudo apt-get install -y libglib2.0-0t64 libnss3 libnspr4 libatk1.0-0t64 \
  libatk-bridge2.0-0t64 libatspi2.0-0t64 libdbus-1-3 libexpat1 libgbm1 libx11-6 \
  libxcb1 libxcomposite1 libxdamage1 libxext6 libxfixes3 libxkbcommon0 \
  libxrandr2 libasound2t64 libudev1 libdrm2 libxrender1 libxau6 libxdmcp6 libxi6 \
  libpcre2-8-0 libffi8 libgcc-s1 zlib1g libmount1 libsystemd0 libblkid1 \
  fontconfig fonts-liberation
getconf GNU_LIBC_VERSION
```

The reported glibc version must be 2.39 or newer. The install command does not
make an older distribution meet that minimum; install glibc 2.39 or newer and the
package providing `libgcc_s.so.1`. Linux musl is not supported by the prebuilt
GNU executables.

The `*t64` names are the 64-bit `time_t` transition on Ubuntu 24.04 and Debian 13.
On Ubuntu 22.04 and Debian 12, drop the `t64` suffix: `libglib2.0-0`,
`libatk1.0-0`, `libatk-bridge2.0-0`, `libatspi2.0-0`, `libasound2`.

The Debian package names above are not valid input for Fedora or openSUSE.
Use the package names and commands for the RPM distribution (`dnf` or
`zypper`), then run `flashbrowse doctor` to verify Chrome can start.
`flashbrowse setup` does not install system packages or manage a distro
dependency manifest.

**macOS:** The executable and the browser use only macOS system libraries
(`/usr/lib`, `/System/Library/Frameworks`, and the browser's own bundled
`libvk_swiftshader`/`libvulkan`/`libEGL`/`libGLESv2`). No extra system package is
required, with no Homebrew or MacPorts dependency.

**Windows x64:** `flashbrowse.exe` uses the Microsoft Visual C++ runtime, so the
x64 redistributable is required. Install it if it is missing:

```powershell
winget install --id Microsoft.VCRedist.2015+.x64 --exact
```

See Microsoft's [latest supported Visual C++ Redistributable](https://learn.microsoft.com/en-us/cpp/windows/latest-supported-vc-redist) for the official download and details.

On Linux musl, Windows arm64, or another unsupported target, install a compatible
`flashbrowse` executable separately, or build from source ([below](#build-from-source)).

## The browser sandbox

Chrome runs every page in an OS level sandbox, so renderer code that a page
manages to run cannot reach the rest of the machine. flashbrowse keeps that
sandbox on. When the sandbox cannot start, Chrome refuses to launch and says
so:

```
No usable sandbox!
```

Two ways to turn it off, for containers and CI:

- `--no-sandbox`, a global flag that every subcommand accepts. It reaches every
  path that launches a browser: `open`, `dump`, `bench`, `mcp` and `doctor`.
- `FLASHBROWSE_NO_SANDBOX=1`, the environment variable, for a shell that
  cannot pass flags.

The flag wins over the variable. `--no-sandbox=false` keeps the sandbox on
even when `FLASHBROWSE_NO_SANDBOX=1` is set, and the variable is read only when
the flag is absent.

`act` attaches to a browser that is already running and launches nothing, so
the flag changes nothing there. `setup`, `close` and `stats` launch no browser
either.

`flashbrowse doctor` reads the browser's own error text, so a session that
failed because of the sandbox is reported as a sandbox failure with the
remedy, not as a missing shared library.

Ubuntu 24.04 ships glibc 2.39 and restricts unprivileged user namespaces with
AppArmor. That restriction, not the glibc version, is what stops the Chrome
sandbox from starting there: Chrome prints `No usable sandbox!`, and
`--no-sandbox` is the workaround.

## Local files

A `file://` URL reads a file on the machine the browser runs on, so flashbrowse
refuses it on every surface: the CLI, the MCP server and the library all
refuse a local file unless the caller asks for it explicitly.

- `--allow-file`, a global flag that every subcommand accepts.
- `FLASHBROWSE_ALLOW_FILE=1`, the environment variable, for a shell that
  cannot pass flags.

The flag wins over the variable: `--allow-file=false` keeps local files closed
even when `FLASHBROWSE_ALLOW_FILE=1` is set, and the variable is read only when
the flag is absent. The refusal names the opt-in, so nothing fails silently:

```
flashbrowse: local files are closed by default: 'file:///tmp/page.html' is a file:// URL; open it with --allow-file or FLASHBROWSE_ALLOW_FILE=1
```

The MCP server takes the same flag, so a server that must open a local file is
started with `flashbrowse --allow-file mcp`. There is no separate MCP-only
switch: the policy is one rule everywhere, because an agent that can run a
shell on the same machine can read the file anyway, and a rule that only
applies to one surface stops nothing.

## Verification against the v1.7.2 audit

The four-round audit of v1.7.2 listed 74 issues. Every one of them is
checked against this tree in
[docs/verification-v1.8.0.md](docs/verification-v1.8.0.md), with the code path
and the test as the evidence, and the ones that are still open are listed in
one place at the end of that document.

## Build from source

```sh
git clone https://github.com/nhrbuilds/flashbrowse
cd flashbrowse
cargo build --release
./target/release/flashbrowse setup
./target/release/flashbrowse open https://example.com
```

Chrome discovery checks `--chrome-path`, `CHROME_PATH`, and `CHROME_BINARY`
before system and managed installations. Set `CHROME_PATH=/path/to/chrome`
when Chrome is installed outside the usual locations.

The release configuration prioritizes binary size with `opt-level = "z"`, LTO,
one codegen unit, and symbol stripping. The ZIP Zopfli encoder and tar
extended-attribute support are disabled. ZIP DEFLATE reading and update archive
handling remain available. Panic unwinding is retained for recovery paths. The
repository does not contain a matched v1.4.0 and v1.5.0 executable-size
measurement, so it does not claim a measured release-to-release size reduction.
See [release notes](https://github.com/nhrbuilds/flashbrowse/blob/main/CHANGELOG.md)
and [release checks](https://github.com/nhrbuilds/flashbrowse/blob/main/RELEASE.md).

## What changed in v1.11.0

- **`http_auth` answers a challenge once.** Wrong credentials used to be
  answered to every re-challenge until Chrome gave up with
  `net::ERR_TOO_MANY_RETRIES`, so the caller saw a navigation failure that
  named neither the request nor the credentials. The session now answers each
  request once, cancels a re-challenge, and reports `HttpAuthRefused` with the
  number of refused requests. The credentials are scoped to the origin the
  caller named, so a navigation to another origin is never answered with them,
  and a later open of the same origin still is.
- **One authenticated open owns one challenge answerer.** The task answering
  challenges outlived its call, so a second authenticated open on the same
  session was answered with the first call's credentials. The session now holds
  that task, aborts it before starting the next, and aborts it on shutdown.
- **A launch that is discarded keeps retrying for five seconds.** Windows CI
  answered the discard to the retry itself, and then three times in a row, so
  the bound is a budget rather than a number of attempts, and pauses double
  between them. Only that error retries, and a browser that never settles still
  ends the session with the same error.
- **A navigation whose load event waits for a frame is no longer reported as a
  failure.** The document is probed on a timeout and accepted only once its
  child frames have arrived, so a slow frame never turns into silently missing
  text, and a page that never commits still times out.
- **The storage-state download test waits on the download itself.** CI showed
  the old 20 second deadline was the test's assumption about the runner, not the
  transfer's limit, so the test now polls until the download completes.
- **Two limits stated rather than closed.** The Firefox launch retry is proved at
  the protocol boundary and against the neighbouring error shape, not against a
  real discard, and the frame completeness note can call a loading frame empty
  because a two second budget expired.

## What changed in v1.10.0

- **Every fixture page has a recorded accessibility tree, per engine and per
  grammar.** The corpus is 59 pages: the 34 the gates already served, plus the
  25 pages independent reviewers wrote while finding the 1.9.0 text-loss
  defects. A rendered tree that no longer matches fails with the page, the
  grammar and the first line that differs, which is the first gate that can
  catch a reworded line rather than only a counting change.
- **Recording one is deliberate.** A page with no recorded tree fails, so a
  fixture cannot enter unrecorded, and rewriting the records needs
  `FLASHBROWSE_UPDATE_EXPECTED=1`. See [EVAL.md](EVAL.md) for the command and
  for what a reviewer looks at in the regeneration diff.

## What changed in v1.9.1

- **A Firefox tab launch that loses its browsing context retries once.** The
  browser can discard the context a session is about to create while the
  session opens; the launch now waits 100ms and asks once more, and a second
  discard is reported exactly as before. Only that one error retries, so a
  browser that cannot create tabs still fails instead of hiding it.
- **Two load-sensitive tests were settled, not skipped.** The nested-frame test
  now waits for the grandchild frame's text instead of asserting on a single
  snapshot, and the storage-state export test waits 20s for its download
  instead of 5s. No assertion was weakened.
- **The frame completeness note is proved by a fixture.** A same-origin iframe
  with a `title` over an empty body makes `open` print the note in its `empty`
  bucket. `dump` does not carry the note: it renders the nodes it collected
  directly and never calls the session rebuild that writes it.

## What changed in v1.9.0

- **The tree is smaller.** The compressor used to render a parent's name and
  its children's text twice: a paragraph printed its inline code, then the code
  printed again on its own line, and a list item did the same with its text.
  The same sentence now appears once. On the fixture corpus that leaves the
  tree 343 cl100k_base tokens under 1.8.2, and a plain text line that repeats
  the page title is no
  longer printed under the header that already carries it. There is one default
  behaviour change, duplicate removal, plus a correction: the text inside a node
  the page gave a name now stays in the tree, and a landmark or a labelled list
  prints the name the page gave it, both of which 1.8.2 dropped. Every visible
  string the page shows is still in the tree; the `eval/token-gate.mjs` gate
  checks that, and that no fixture carries more duplicates than its 1.8.2
  baseline. The header and the `Role: "name"` line shape are unchanged, so a
  parser that reads the tree keeps working; what the correction adds is the
  page's name on lines 1.8.2 printed bare, a line for a labelled list, and the
  text inside a named node.
- **A compact grammar, opt-in.** `--tree-format compact` (or
  `FLASHBROWSE_TREE_FORMAT=compact`, or `tree_format: "compact"` on an MCP
  tree tool) writes role codes, the same decimal action ids the text grammar
  prints, and a one-space indent
  behind one `# fb2 | url | title` header: the same nodes, 13.7 percent fewer
  cl100k_base tokens on the fixture corpus. The default stays `text`; the
  grammar is specified in [`docs/format-v2.md`](docs/format-v2.md).
- **Read one subtree.** `--target <id>` on `open` and `dump`, and `target` on
  the MCP tree tools, render one action id and its descendants, with one line
  per ancestor and a count of what fell outside the scope. A page-wide article
  tree is thousands of tokens when the caller needs one container.
- **Write the tree to a file.** `--out <path>` writes the tree whole and prints
  one summary line, so a 50k-token tree costs one line of context.
- **`browser_snapshot`.** A "read the page again, do not act on it" MCP tool
  that takes the same `geometry`, `max_depth`, `tree_format` and `target`
  arguments as a snapshot.

## What changed in v1.8.0

- **Cross-site iframes are addressable.** A cross-site iframe runs in its own
  renderer process, so the parent page session does not list it and its
  content was missing from the tree. Each frame is now read from its own
  session and spliced under the owner element in document order, so it has
  action IDs like any other element and a click, a fill or a select inside
  it reaches the element it names. A frame that could not be read, one
  beyond the cap, one still loading and one that never loaded are all
  counted in the tree, so nothing is dropped in silence.
- **The full Chrome is a managed build now.** `flashbrowse setup --chrome
  full` installs the full Chrome for Testing build next to the headless
  shell, and `--chrome-variant full` (or `FLASHBROWSE_CHROME_VARIANT=full`)
  selects it. That build is the one that separates a cross-site frame, so
  the feature is reachable outside CI. `flashbrowse doctor` reports which
  build is in use and measures whether it separates a cross-site frame.
- **Coordinate mouse input.** The new `browser_mouse` tool clicks, double
  clicks, right clicks, moves, presses, releases, drags and wheels at
  viewport coordinates, so an agent can act on what a marked screenshot
  shows. A canvas or a custom widget has no accessibility node, so there
  was nothing to act on before.
- **Stable targeting.** `browser_act` and `browser_fill_form` take a CSS
  `selector` or a `role` with a `name` next to the action id, the new
  `browser_locator` returns a verified locator, and the new `browser_find`
  searches the tree for text or a regular expression. Ambiguity is always
  an error, never a silent first pick.
- **Opt-in geometry and depth.** A `geometry` flag adds per-node bounding
  boxes and a `max_depth` limit drops nodes deeper than a level, both off
  by default. A box is in viewport CSS pixels, the same space
  `browser_mouse` uses, and a depth-limited tree states what it left out.
- **Cookie and web storage operations.** The new `browser_cookies` and
  `browser_web_storage` tools list, read, write, delete and clear the
  cookies of the browser context and the `localStorage` and
  `sessionStorage` of the current origin. A cookie value never reaches the
  metrics trail.
- **Verification tools.** The new `browser_verify` tool runs read-only
  checks (`visible`, `text_visible`, `value`) and re-reads the page for
  every call, so a tree from an earlier moment cannot make a check pass.
- **Media, offline and touch emulation.** `browser_emulate` gains
  `color_scheme`, `reduced_motion`, `forced_colors`, `offline` and `touch`,
  and `tap` arrives on `browser_act` and `browser_mouse` as a real touch
  event. Chrome carries every knob; Firefox has no WebDriver BiDi command
  for them, so each one returns an explicit "not supported on this engine"
  error there.
- **Encrypted WebSocket endpoints.** `--cdp-url` and `--bidi-url` accept a
  `wss://` endpoint with a certificate validating TLS backend. The scheme
  is never downgraded, `--wss-insecure` accepts any certificate for a
  self-signed development endpoint, and `--wss-ca-file` adds a certificate
  authority.
- **The touch point count is what the page sees.** Chrome does not report
  the number of touch points in every build, so the session tells the page
  which number was asked for, and `browser_emulate` reports the count the
  page actually sees instead of claiming the requested one.
- **A global `--no-sandbox` flag.** Every subcommand accepts it, and every
  path that launches a browser gets it: `open`, `dump`, `bench`, `mcp` and
  `doctor`. `FLASHBROWSE_NO_SANDBOX=1` does the same, and the flag wins over
  the variable. `flashbrowse doctor` now names the sandbox as the cause when
  Chrome says the sandbox could not start, and prints the remedy.
- **The strict coverage floor is stated.** The coverage check needs 30 words
  of page text to judge a ratio on. A page with fewer words is exempt from
  `--strict`, and `dump` now says so on stderr, with the word count it found
  and the floor it compared against. `--min-words N` sets a floor of its own
  and applies to a page the coverage floor exempts.

## What changed in v1.7.2

- **The extraction reports itself.** `dump --format markdown` prints what the
  payload carried on stderr for every run, and `browser_extract_markdown`
  appends the same line to its result:
  `markdown carries 661/662 words of the page text (99.8%), 336 links, 0 hidden words skipped, 0 collapsed sections`.
  The word coverage also goes into the metrics trail, so a short extraction
  can be told apart from a complete one later, without the page.
- **Two checks for unattended reads.** `--strict` exits non-zero when the
  Markdown covers less than 95% of the page text, and `--min-words N` exits
  non-zero when the payload carries fewer than N words of the page text.
  Both write the payload to stdout first, so the exit code is what an
  unattended workflow reads.
- **Collapsed content is disclosed.** Text a page hides is not rendered, so
  the accessibility tree never carried it and neither does the Markdown. The
  dump now counts the collapsed sections and the hidden words and says so,
  and a `listbox` is actionable, so a custom dropdown can be opened and the
  options behind it read.
- **The update check survives the GitHub rate limit.** The stable channel
  resolves the latest release from the releases page redirect, which needs
  no API, so `flashbrowse update` works when the anonymous limit is used
  up. When the API refuses, the error names the reset time instead of a bare
  `403`.

## What changed in v1.7.0

- **Firefox became a first-class engine.** `--engine firefox` (or
  `FLASHBROWSE_ENGINE=firefox`) drives a managed headless Firefox over
  native WebDriver BiDi, with no geckodriver and no second browser binary to
  install by hand. The whole action set is wired: open, act, fill_form,
  select, drag_and_drop, upload_files, wait_for, navigation, screenshots and
  PDF export, tabs and popups, isolated browser contexts, console and network
  logs, route mocking, emulation, permissions, native dialogs, storage state,
  and persistent detach and re-attach. Chrome over CDP stays the default.
- **Set-of-marks screenshots.** `browser_screenshot` accepts `marks: true` and
  returns a PNG with a numbered tag drawn on every action id that intersects
  the capture, plus the list of those marks. The numbers are the `action_id`
  values `browser_act` accepts, so a vision model can act on what it sees.
  Labels are composited after the capture, so the page, the accessibility
  tree, and later screenshots are untouched.
- **Framework comboboxes.** `select` now drives `role="combobox"` controls
  and wrappers around them, including options inside open shadow roots and
  comboboxes that only render options after typing. A text that matches no
  option is an error, not a silent no-op.
- **Evidence.** Paired 30-minute Chrome and Firefox soaks ran against the
  published binary with 0 errors on both engines and the leak gate passed.
  Those are reliability runs. They are not a matched accuracy or performance
  benchmark, and the README says so wherever it reports them.

The [usage guide](https://github.com/nhrbuilds/flashbrowse/blob/main/docs/usage.md)
describes the supported browser and MCP features. The [benchmark report](https://github.com/nhrbuilds/flashbrowse/blob/main/docs/benchmarks.md) separates historical
measurements, release results, and development soaks.

## Project structure

The workspace uses Rust modules organized around responsibilities rather than a
single large session or tool file:

| Crate | Responsibility |
|---|---|
| `flashbrowse-cdp` | Chrome launch, CDP protocol calls, event handling, and transport |
| `flashbrowse-bidi` | Firefox launch, WebDriver BiDi protocol calls, event handling, and WebSocket transport |
| `flashbrowse-core` | Browser session, actions, tree compression, policies, and observability |
| `flashbrowse-mcp` | MCP framing, request recovery, and tool handlers |
| `flashbrowse-cli` | CLI commands and persistent session files |

See the [architecture guide](https://github.com/nhrbuilds/flashbrowse/blob/main/docs/architecture.md)
for module responsibilities and change entry points.

## Current feature scope

- **Firefox through BiDi:** selectable with `--engine firefox` or
  `FLASHBROWSE_ENGINE=firefox`; Chrome CDP remains the default. Firefox 161.0
  is provisioned in CI for integration coverage. This is compatibility
  coverage, including live same-origin and cross-origin in-process iframe
  tree/action regressions, not a matched performance or live-site accuracy
  benchmark. An out-of-process (cross-site) iframe is covered on the full
  Chrome: its content is read from the frame's own session and spliced under
  the owner element, so it has action IDs.
- **Set-of-marks screenshots:** `browser_screenshot` accepts `marks: true` and
  returns a PNG with a numbered tag drawn on every action ID that intersects
  the capture, plus a text list of those marks. The numbers are the same
  `action_id` values `browser_act` accepts. Labels are composited after
  capture, so the page, the accessibility tree, and later screenshots are
  untouched.
- **Combobox selection:** `select` drives a native `<select>` without opening
  its popup, and a framework combobox (`role="combobox"`,
  `aria-haspopup="listbox"`, or a wrapper around one) with real clicks,
  including options inside open shadow roots and comboboxes that only render
  options after typing. A text that matches no option is now an error instead
  of a silent no-op.
- **Known gaps:** a framework combobox cannot select an option inside a closed
  shadow root, because the option search cannot see it. That limit is locked by
  `crates/flashbrowse-core/tests/select_limitations.rs`.
- **Cross-site iframes:** an out-of-process frame is not in the frame tree of
  the page session, so the walk reads it from the frame's own session and
  splices it under the owner element. Its content has action IDs, in document
  order, on a browser with renderer process separation (the full Chrome, not
  the managed `chrome-headless-shell`). A frame that has not loaded yet is
  reported in the tree instead of being left out in silence, and a frame the
  walk could not read is reported too.
- **Managed full Chrome:** `flashbrowse setup --chrome full` installs the
  full Chrome for Testing build into `~/.cache/flashbrowse/chrome-full/`,
  next to the headless shell in `~/.cache/flashbrowse/chrome/`, so the two
  installs never overwrite each other. `--chrome-variant full` (or
  `FLASHBROWSE_CHROME_VARIANT=full`) selects it; an explicit
  `--chrome-path` or `CHROME_PATH` still wins. `flashbrowse doctor`
  reports which build is in use and measures whether it separates a
  cross-site frame.
- **Release evidence:** the v1.8.0 paired per-engine reliability soak reports are
  retained in [docs/benchmarks.md](docs/benchmarks.md), next to the earlier
  ones. They are not a matched performance or live-site accuracy benchmark.

## Roadmap

Working plan for the tool itself, not a release promise. Only the next minor
release is listed here; documentation is not on this list, it ships with the
release that carries the change.

### Maintainer roadmap

**1.12.0 (minor release, coverage and clarity)**

- **Firefox fixtures for the quirks Chrome hides.** Shadow root visibility and
  native dialogs behave differently over BiDi, and the corpus has no page that
  pins either. Add fixtures that record what Firefox actually produces, so an
  engine difference is a reviewed diff rather than a surprise.
- **Focused regression coverage for the interaction surfaces.** Dialogs,
  popups, file transfer, storage isolation, shadow roots and form interactions
  each get small fixtures and a focused test, so a regression in one of them
  fails a named test instead of a broad suite.
- **Cross-platform CI reliability and test-server portability.** The Windows
  margin and the fixture server's behaviour on macOS and Windows are the two
  places this release's platform work will expose; make both boring.
- **Documentation, runnable examples and MCP setup recipes.** Check every
  command and schema against the current CLI and MCP tool definitions, so an
  example that has drifted fails review.
- **Readable benchmark and soak reports.** Same settle conditions, same
  tree-compression behaviour, clearer reports: a reader should be able to tell
  which build, which engine and which platform a number came from without
  opening the JSON.
- **The real-public sweep's skipped pages.** Four or five pages are skipped on
  every run because their content changes between renders. Either gate them
  another way or record them as a named exclusion with the reason, so the
  sweep's coverage is stated rather than implied.
- **Frames and waits that say what they mean.** A child frame still arriving is
  labelled `empty` because a two second budget expired, not because the frame
  has no document, and the storage-state wait is headroom rather than a fix.
  Both need a cause and a test that fails without it, in a way that does not
  disturb the settle loop.

Not planned: video recording, tracing and action recording, arbitrary
server-side code execution, and a device descriptor registry.

### Contributor roadmap

- Add small HTML fixtures and focused regression coverage for dialogs, popups,
  file transfer, storage isolation, shadow roots, and form interactions.
- Extend fault injection beyond the Ubuntu select tab to macOS and Windows,
  and to the transport itself: a read that never answers, a browser that dies
  mid-session, a server that truncates a response.
- Add Firefox-specific fixtures for the BiDi quirks that Chrome hides, such as
  shadow root visibility and native dialogs.
- Improve user documentation, runnable examples, and MCP setup recipes. Check
  commands and schemas against the current CLI and MCP tool definitions.
- Improve cross-platform CI reliability and test-server portability.
- Improve benchmark and soak report readability without changing settle
  conditions or tree-compression behavior.

Shared browser recovery, the settle loop, compressor semantics, the CDP
transport, and the release performance gates are architecture-sensitive.
Please open an issue before making broad changes in those areas. See
[contribution requirements](https://github.com/nhrbuilds/flashbrowse/blob/main/CONTRIBUTING.md)
for test and report expectations.

## Benchmark summary

The repository records historical sequential comparisons, earlier development
soaks, and corrected-source reliability evidence. The runs use different
conditions and are not a matched comparison between every pair of releases. Do
not interpret them as proof that every workload improved.

| Measurement | Recorded result |
|---|---:|
| Earlier warm agent loop, flashbrowse p50 | 524 ms |
| v1.4.0 cold open p95 change | 1,285.7 ms to 908.0 ms, -29.4% |
| v1.4.0 warm open p95 change | 522.8 ms to 435.2 ms, -16.8% |
| v1.4.0 warm action p95 change | 445.2 ms to 63.3 ms, -85.8% |
| v1.5.0 development 45-minute soak | 7,522 calls, 0 errors, leak gate passed |
| Withdrawn v1.6.0 build, 60-minute soak | 10,131 calls, 0 errors, drift 1.049x, leak gate passed |
| Withdrawn v1.6.0 build, 10-minute soak | 1,753 calls, 0 errors, drift 0.975x, leak gate passed |
| v1.6.0 earlier build, 5-minute smoke | 866 calls, 0 errors, drift 1.000x, leak gate passed |
| v1.6.0 earlier build, 30-minute soak | 5,197 calls, 0 errors, drift 0.951x, leak gate passed |
| Corrected v1.6.0 local 30-minute soak on Linux ([report](https://github.com/nhrbuilds/flashbrowse/blob/main/eval/results/soak-v1.6.0-corrected-30min.json)) | 5,249 calls, 0 errors, drift 0.971x, flashbrowse RSS 9,952 to 9,944 kB |
| v1.6.0 warm open, 15 pages x 30 opens | p50 487 ms, 0 errors, no unstable pages |
| v1.6.0 fidelity, fixture and `example.com` | 0 missing text, 93.2% / 90.4% tree reduction |
| v1.7.0 Chrome 30-minute `v15` soak ([report](https://github.com/nhrbuilds/flashbrowse/blob/main/eval/results/soak-v1.7.0-chrome.json)) | 5,469 calls, 0 errors, drift 1.063x, leak gate passed |
| v1.7.0 Firefox 30-minute `v15` soak ([report](https://github.com/nhrbuilds/flashbrowse/blob/main/eval/results/soak-v1.7.0-firefox.json)) | 8,049 calls, 0 errors, drift 1.061x, leak gate passed |
| v1.7.2 Chrome 30-minute `v15` soak ([report](https://github.com/nhrbuilds/flashbrowse/blob/main/eval/results/soak-v1.7.2-chrome.json)) | 5,429 calls, 0 errors, drift 1.000x, leak gate passed, RSS 10,316 to 10,036 kB |
| v1.7.2 Firefox 30-minute `v15` soak ([report](https://github.com/nhrbuilds/flashbrowse/blob/main/eval/results/soak-v1.7.2-firefox.json)) | 8,259 calls, 0 errors, drift 0.894x, leak gate passed, RSS 10,764 to 11,452 kB |

Except for the v1.7.0 and v1.7.2 rows above and the corrected-source run
described below, these are historical observations associated with v1.6.0 builds. The
soak reports named `final` are
associated with the published build that was later withdrawn; the `pre-fontfix`
reports describe earlier measurements. The soak JSON does not record source
revisions or binary checksums, so filenames cannot prove the exact executable
behind each result. None of those historical runs measures the corrected
source. The run notes identify sequential soaks against a local fixture and
`example.com` on Chrome 147, with `0` browser processes left at exit. The JSON
reports do not include host or browser-version metadata. The 60-minute run did
`10,131` calls at `2.813 calls/s`; first-tenth `p50` was `41 ms` and last-tenth
`p50` was `43 ms`. It held steady-state flashbrowse RSS at `1.005x` of baseline
(`+68 kB`) with a trend of `+108 kB/h` at `r2 0.047` over an `885 s` window,
well inside the `22,644 kB` failure threshold. Reports:
[withdrawn-build 60-minute soak](https://github.com/nhrbuilds/flashbrowse/blob/main/eval/results/soak-v1.6.0-final-60min.json),
[withdrawn-build 10-minute soak](https://github.com/nhrbuilds/flashbrowse/blob/main/eval/results/soak-v1.6.0-final-10min.json),
[earlier build 30-minute soak](https://github.com/nhrbuilds/flashbrowse/blob/main/eval/results/soak-v1.6.0-pre-fontfix-30min.json),
[earlier build 5-minute smoke](https://github.com/nhrbuilds/flashbrowse/blob/main/eval/results/soak-v1.6.0-pre-fontfix-smoke.json),
[warm open](https://github.com/nhrbuilds/flashbrowse/blob/main/eval/results/settle-v1.6.0.json),
and
[fidelity](https://github.com/nhrbuilds/flashbrowse/blob/main/eval/results/fidelity-v1.6.0.json).
The warm-open run did 450 sequential opens over the 15 fixtures with 0 errors and
a byte-identical tree hash on every page.

The corrected-source local 30-minute soak ([report](https://github.com/nhrbuilds/flashbrowse/blob/main/eval/results/soak-v1.6.0-corrected-30min.json))
ran for 1,810 seconds and completed 200 iterations with 5,249 calls, 0 errors,
p50 35 ms, p95 1,387 ms, max 5,337 ms, and drift 0.971x. The flashbrowse
steady-state RSS check passed at 9,952 to 9,944 kB. This is Linux reliability
evidence from a loaded desktop, not an idle-machine benchmark. The `v15` suite
uses its internally hosted fixture and does not exercise the report's default
URL list; the report `urls` field records those defaults, not the pages used.
The report's `chrome_processes_end=1` value matched launcher shell arguments;
an independent process scan and post-soak `flashbrowse doctor` both found zero
browser processes. See the benchmark report for suite coverage and environment
details.

Corrected-source local verification on 2026-11-29 passed 256 workspace tests,
with 0 failures and 1 intentionally ignored CDP documentation example. The
strict run used managed Chrome on Linux and had no environment skip lines.
Formatting and Clippy also passed. This local test result does not establish
native macOS and Windows CI results; the corrected-source soak is recorded
separately above.

The v1.6.1 fixes add 18 tests. For `select`: 5 core, 2 MCP end-to-end, 1 CLI
end-to-end, 4 CDP argument-shape tests in
`flashbrowse-cdp/src/protocol/runtime.rs`, and 1 wire-name spec lock in
`flashbrowse-cdp/src/protocol/wire_names.rs` that asserts the
`Runtime.callFunctionOn` `arguments` list holds `CallArgument` objects. For the
duplicate-`nodeId` fix: 4 compressor tests, one of which is the guard that a
duplicate between nodes that can render still falls back. For the flat/nested
`dump` fix: 1 CLI test. The workspace suite stood at 274 tests at that point,
with 0 failures and 0 dependency skips under `FLASHBROWSE_REQUIRE_TEST_DEPS=1`. The
`select` tests assert the value the action reports, or read the option's value
back from the page, because a successful exit code is not proof the option
changed; every new test fails against the code it fixes.

The workspace suite stands at 714 passing tests, with 0 failures and 1
intentionally ignored CDP documentation example, under
`FLASHBROWSE_REQUIRE_TEST_DEPS=1` and `FLASHBROWSE_REQUIRE_FIREFOX=1` so no
browser suite can silently skip. That total was re-measured on 2026-12-07
against Chrome 147.0.7727.116 and Firefox 161.0, with no environment skip lines. The
v1.8.0 work contributes the rest: the navigation staleness checks on both engines,
the session-scoped action id spaces, the stealth shape, the request size limits,
the Markdown structure, the actionability guards, the popup tracking and the
oversized MCP frame, plus the Firefox and MCP suites that cover them.
The v1.7.0 work contributes: set-of-marks geometry and compositing (12 unit, 8
Chrome integration, 1 Firefox, 1 MCP end-to-end), framework combobox `select`
(12 Chrome integration, 2 Firefox), transport fault injection (4), page-level fault
injection (3), isolated context cleanup and its verification branches (6), 5 MCP
deadline and override tests, 1 `select_tab` context-ownership regression test, 1
key-event test, and a sustained marks-and-select feature soak (1 Chrome, 1
Firefox). Six further tests cover a browser-level contenteditable guard (1), a
`bench` smoke test (1), cross-origin in-process iframe `select` and `click` (2),
and the two locked limitations, closed shadow root and out-of-process frame
(2). The remainder over the 274-test v1.6.0 baseline is the Firefox BiDi engine
suites. Formatting and Clippy pass, and `cd eval && npm test` passes 38 of 38.

### Firefox BiDi measurements

The earlier numeric Chrome versus Firefox comparison has been withdrawn
because its per-engine result artifacts and exact binary provenance were not
retained. The paired v1.7.0 runs described in
[docs/benchmarks.md](docs/benchmarks.md) do retain per-engine reports and
binary provenance, but they are reliability evidence from a loaded desktop, so
no performance, memory, or live-site accuracy comparison is claimed from them.
The soak report's browser RSS and process count are argv-based, informational
measurements; the orphan-process count does not fail the run.

## Contributing

Pull requests must include the requested test results, a 30-minute sequential
soak for code changes, machine details, and a comparison with the latest
release. Read [CONTRIBUTING.md](https://github.com/nhrbuilds/flashbrowse/blob/main/CONTRIBUTING.md)
before opening a pull request.

## License

Apache-2.0. See [LICENSE](https://github.com/nhrbuilds/flashbrowse/blob/main/LICENSE).
