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

## Clients

Drive flashbrowse from your language, or install the CLI from crates.io:

| Language | Install | Repository |
| --- | --- | --- |
| JavaScript and TypeScript | `npm install @nhrbuilds/flashbrowse` | [nhrbuilds/flashbrowse-js](https://github.com/nhrbuilds/flashbrowse-js) |
| Go | `go get github.com/nhrbuilds/flashbrowse-go` | [nhrbuilds/flashbrowse-go](https://github.com/nhrbuilds/flashbrowse-go) |
| Python | `pip install flashbrowse` | [nhrbuilds/flashbrowse-clients](https://github.com/nhrbuilds/flashbrowse-clients) |
| .NET | `dotnet add package Flashbrowse` | [nhrbuilds/flashbrowse-clients](https://github.com/nhrbuilds/flashbrowse-clients) |
| PHP | `composer require nhrbuilds/flashbrowse` | [nhrbuilds/flashbrowse-php](https://github.com/nhrbuilds/flashbrowse-php) |

Rust: `cargo install flashbrowse` installs the CLI, and the six crates are
`flashbrowse`, `flashbrowse-core`, `flashbrowse-cdp`, `flashbrowse-bidi`,
`flashbrowse-mcp` and `flashbrowse-tls`. Every client pins a native release,
verifies its archive before it runs anything, and implements the same contract.

## Current release and evidence

flashbrowse is a single Rust binary that drives Chrome over the Chrome DevTools
Protocol or Firefox over WebDriver BiDi and turns the page's accessibility tree
into a compressed text view an agent can act on. The current release is v1.13.0,
published 2026-12-20: five platform archives plus `SHA256SUMS` and
`release-manifest.json` on the
[release page](https://github.com/nhrbuilds/flashbrowse/releases/tag/v1.13.0).

The CLI and all six crates are published on crates.io at 1.13.0, so
`cargo install flashbrowse` installs the current release. The npm wrapper
`@nhrbuilds/flashbrowse` is at 1.6.0 on npm and pins native v1.12.2 until the
next wrapper publish. There is no Homebrew formula or tap, so on a machine
without Rust the installer or a release archive is how you get it.

Every claim the project makes has a file behind it, and each of those files
names the date and the build its numbers came from:

| Where to look | What is there |
|---|---|
| [docs/testing.md](docs/testing.md) | Every test suite: what it covers, how to run it, whether CI runs it, and its latest recorded result |
| [docs/benchmarks.md](docs/benchmarks.md) | Every benchmark and soak run, with the host, browser and conditions of each |
| [EVAL.md](EVAL.md) | Task-level evaluation against a Playwright baseline, with the dated evidence |
| [docs/limitations.md](docs/limitations.md) | What does not hold today, with the source of each limit |
| [docs/plans.md](docs/plans.md) | The distribution and launch plans, marked as plans rather than commitments |
| [docs/releases.md](docs/releases.md) | Release history, indexed against the changelog and the soak reports of each binary |
| [CONTRIBUTING.md](CONTRIBUTING.md) | The gates a pull request runs, and how to run them |

Each file says what it found; this list only says where to look.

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

`flashbrowse setup` installs managed Chrome. `--browser` selects which browsers
are installed; it accepts `chrome`, `firefox`, `blood` and `ladybird`, it may be
repeated or given a comma-separated list, and without it the command installs
Chrome and nothing else:

```sh
flashbrowse setup --browser firefox
flashbrowse setup --browser chrome,firefox,blood
```

Both installers and `flashbrowse update` check the archive they downloaded
against the release's `SHA256SUMS` and refuse a mismatch before anything is
installed on disk, and `curl |
sh` on Linux also refuses a host older than the glibc the binary needs (see
below) instead of installing an executable that cannot load.

A cross-site iframe only gets its own renderer process in the full Chrome
build, not in the small headless shell. Install that build as well when a
page has a cross-site frame, and select it with `--chrome-variant full` or
`FLASHBROWSE_CHROME_VARIANT=full`:

```sh
flashbrowse setup --chrome full
FLASHBROWSE_CHROME_VARIANT=full flashbrowse open https://example.com
```

Firefox is not installed by `flashbrowse setup` on its own: ask for it with
`flashbrowse setup --browser firefox`, which on Linux downloads a Firefox
build from Mozilla's release archive, checks it against that release's
`SHA256SUMS`, and installs it where Firefox discovery finds it. On macOS and
Windows it refuses and names Mozilla's own installer. Select Firefox for a command
with `--engine firefox` or set `FLASHBROWSE_ENGINE=firefox` for an MCP server.
Pass `--firefox-path` or `FIREFOX_PATH` to use a Firefox that is installed
elsewhere.

`flashbrowse setup --browser blood` installs Blood Browser the same way, from
its own release assets. Blood Browser is pre-alpha and is not an officially
supported browser; it speaks CDP, so flashbrowse attaches to it with
`--cdp-url` rather than launching it. The measured compatibility result is in
[docs/blood-browser.md](docs/blood-browser.md).

`flashbrowse setup --browser ladybird` installs the pinned Ladybird AppImage
named by Ladybird's own release manifest, checks it against the digest that
manifest publishes, and extracts it under the managed cache.

On Linux, `flashbrowse setup` downloads a browser binary but installs no system
packages. Chrome needs its own shared libraries, and the section below lists
them. macOS and Windows need nothing extra for the browser.

Or install from this repository with Cargo:

```sh
cargo install --locked --git https://github.com/nhrbuilds/flashbrowse flashbrowse
```

An encrypted endpoint is supported on both `--cdp-url` and `--bidi-url`. Its
certificate is validated against the system roots, the bundled web roots and an
optional certificate authority file (`--wss-ca-file <path>`, or
`FLASHBROWSE_WSS_CA_FILE`). `--wss-insecure` accepts any certificate and any
host name; it switches the authentication of the server off, it is named in a
warning on stderr, and the metrics trail records `tls_insecure: true`.

The supported install paths are the crate, the npm wrapper and the release
archives. flashbrowse has no Homebrew formula or tap.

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
  `flashbrowse setup`), or Firefox with `--engine firefox` (WebDriver BiDi);
  `flashbrowse setup --browser firefox` installs a managed Firefox build on
  Linux.
  CI provisions Firefox 161.0 for integration coverage and Chrome from the
  runner image. The benchmarks and soaks recorded here span Chrome 147.0.7727.116
  to 159.0.8154.58 and Firefox 161.0 to 162.0; each report and each row in
  [docs/benchmarks.md](docs/benchmarks.md) names the browser version it used.
- **Blood Browser (compatibility only):** Blood Browser 0.1.1 was measured
  against flashbrowse 1.14.1 with Google Chrome 159.0.8154.58 as the baseline;
  the result is in [docs/blood-browser.md](docs/blood-browser.md). It is a
  pre-alpha browser, it is not an officially supported browser, and neither it
  nor that comparison is provisioned in CI.
- **Ladybird (experimental):** `--engine ladybird` drives Ladybird 2026.52.0 over
  WebDriver BiDi through its own WebDriver service. `flashbrowse setup --browser ladybird`
  installs the managed build; `--ladybird-path` / `LADYBIRD_PATH` overrides it with a
  `ladybird-driver` of your own. It is not covered by CI, and the features Ladybird does
  not implement are refused with a typed error; see [docs/ladybird.md](docs/ladybird.md).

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

## Cloud metadata addresses

A link-local address is what a cloud instance answers its own metadata on:
`169.254.169.254` returns its temporary credentials to anything that asks, and
`metadata.google.internal`, `[fe80::1]` and `100.100.100.200` are the same
service elsewhere. A page an agent is told to read can carry the address, so
the MCP server refuses it by default and the refusal names the opt-in:

```
link-local and cloud metadata addresses are closed by default: 'http://169.254.169.254/latest/meta-data/' is one; open it with --allow-link-local or FLASHBROWSE_ALLOW_LINK_LOCAL=1
```

- `--allow-link-local`, a global flag, and `FLASHBROWSE_ALLOW_LINK_LOCAL=1`,
  for a private network test that needs the address.
- The policy is about the ranges that are never a page. RFC1918 addresses and
  `localhost` stay open: a service on your own network is a real use, and the
  CLI is not affected, because a person who types the address means it.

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
one codegen unit, and symbol stripping, with one exception: `flashbrowse-core`,
which holds the tree compressor, builds at `opt-level = 3`. That reversal of the
size-first setting is worth 1.61x on `compress` plus `render` for 7.8 percent of
binary size, with byte-identical output; the measurement and the alternatives
are in [docs/benchmarks.md](docs/benchmarks.md#release-profile-one-crate-at-opt-level-3).
The ZIP Zopfli encoder and tar
extended-attribute support are disabled. ZIP DEFLATE reading and update archive
handling remain available. Panic unwinding is retained for recovery paths. The
repository does not contain a matched v1.4.0 and v1.5.0 executable-size
measurement, so it does not claim a measured release-to-release size reduction.
See [release notes](https://github.com/nhrbuilds/flashbrowse/blob/main/CHANGELOG.md)
and [release checks](https://github.com/nhrbuilds/flashbrowse/blob/main/RELEASE.md).

## Project structure

The workspace uses Rust modules organized around responsibilities rather than a
single large session or tool file:

| Crate | Responsibility |
|---|---|
| `flashbrowse-cdp` | Chrome launch, CDP protocol calls, event handling, and transport |
| `flashbrowse-bidi` | Firefox launch, WebDriver BiDi protocol calls, event handling, and WebSocket transport |
| `flashbrowse-core` | Browser session, actions, tree compression, policies, and observability |
| `flashbrowse-mcp` | MCP framing, request recovery, and tool handlers |
| `flashbrowse` | CLI commands and persistent session files |
| `flashbrowse-tls` | TLS trust configuration for encrypted `wss://` endpoints, shared by both engines |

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
- **Reading modes:** `open`, `dump` and `act` take `--outline`,
  `--auto-outline-tokens N`, `--section sN` and `--page N`, and every
  tree-returning MCP tool takes the matching `outline`, `auto_outline_tokens`,
  `section` and `page` arguments. An outline renders a structural skeleton of a
  huge page and keeps the complete action map, so a section handle drills into
  the same tree without renumbering it. A token budget is a ceiling: the
  renderer steps down a ladder (compact grammar, dropped optional annotations,
  a page of whole subtrees with a cursor) until the payload fits, never returns
  a payload over the budget, and names the step in `truncated_by`. Default
  output is unchanged: nothing is truncated unless the caller asks for it.
- **Release evidence:** the paired per-engine reliability soak reports from
  v1.7.0 onwards are retained in [docs/benchmarks.md](docs/benchmarks.md), next
  to the earlier ones. They are not a matched performance or live-site accuracy
  benchmark.

## Roadmap

Working plan for the tool itself, not a release promise. Only the next minor
release is listed here; documentation is not on this list, it ships with the
release that carries the change.

### Maintainer roadmap

**Next minor release (coverage and clarity)**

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

Three numbers, each with one owner: every run in full is in
[docs/benchmarks.md](docs/benchmarks.md), which separates the historical
measurements, the release soaks and the development runs, and states the
conditions of each.

| Measurement | Recorded result |
|---|---:|
| Agent loop, one browser and N pages, 30th open (measured on v1.8.2, sequential) | flashbrowse median 570 ms and 649 tokens, against Puppeteer 554 ms and 16,697 tokens and Playwright 574 ms and 1,341 tokens |
| v1.12.0 release reliability soaks, 30 minutes per engine, `v18` suite | Chrome 16,832 calls and Firefox 12,375 calls, 0 errors on both, per-tool drift 1.000x and 1.002x |
| v1.8.0 release reliability soaks, 30 minutes per engine, `v18` suite | Chrome 16,544 calls and Firefox 12,425 calls, 0 errors on both, per-tool drift 1.000x and 0.993x |

These are reliability and compression observations under the conditions each
section of [docs/benchmarks.md](docs/benchmarks.md) states. They are not a
matched comparison between every pair of releases, and none of them is a
live-site accuracy benchmark.

**Blood Browser compatibility, measured 2026-12-26.** A separate comparison,
not part of the table above and not merged into it, because it does not use
that harness, those fixtures or that machine: flashbrowse 1.14.1 against
pre-alpha Blood Browser 0.1.1 over CDP, with Google Chrome 159.0.8154.58 as the
baseline, on one Ubuntu 24.04.4 x86_64 host. All 25 MCP tools and 387 calls
returned the same outcome on both browsers, and the compressed trees were
identical. Conservative pairing (Blood Browser's slower run against Chrome's
faster run), p50: opening the 30-row table 377 ms against 416 ms, opening the
15,006-node page 1.9 s against 4.2 s, and `browser_screenshot` 49 ms against
98 ms. Blood Browser is not an officially supported browser and is not in CI.
The full run, its conditions, its differences and what was not tested are in
[docs/blood-browser.md](docs/blood-browser.md).

## Contributing

Pull requests must include the requested test results, a 30-minute sequential
soak for code changes, machine details, and a comparison with the latest
release. Read [CONTRIBUTING.md](https://github.com/nhrbuilds/flashbrowse/blob/main/CONTRIBUTING.md)
before opening a pull request.

## License

Apache-2.0. See [LICENSE](https://github.com/nhrbuilds/flashbrowse/blob/main/LICENSE).
