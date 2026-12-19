# Known limitations

This file lists what is not true of flashbrowse at the commit it was written
against, so that a reader can weigh a claim in the README or in the benchmarks
against the places where it stops holding. Each item names its source in the
tree; an item that stops being true is deleted from this file rather than
softened, and the changelog records that it was fixed.

The list is not a roadmap. What is planned is in [`docs/plans.md`](plans.md).

## Firefox carries the viewport override but not media, offline or touch

**What it is.** `browser_emulate` with `--engine firefox` applies a viewport (width,
height, device scale factor), a timezone, a locale and a geolocation, and none
of the media, offline or touch overrides: color scheme, reduced motion, forced
colors, offline network and touch all fail with an explicit
`UnsupportedOnEngine` error rather than being ignored. Firefox 161 answers no
WebDriver BiDi command for them.

**Source.** `crates/flashbrowse-core/src/session/media_emulation.rs` states the
rule in its module documentation and enforces it in
`BidiSession::apply_media_emulation`; the BiDi viewport path is
`crates/flashbrowse-core/src/session/bidi/capture.rs`. The release soak keeps
those calls Chrome-only for the same reason, as `RELEASE.md` says.

**Who it affects.** An agent that renders dark mode, tests an offline state or
fakes a touch device has to use Chrome. It is also the reason a Firefox soak is
not evidence for those paths.

**Workaround.** Run those cases on Chrome. The error names the knob, so a caller
learns which override did not apply instead of getting a silent no-op.

## `tap` is Chrome-only in the soak suite

**What it is.** `tap` works on both engines: the BiDi path sends a real touch and
reads the page back, and a `touchstart` the page never received is an error, not
a success (`crates/flashbrowse-core/src/session/bidi/actions.rs`,
`tap` and `touch_tap_at`). The soak suite nonetheless keeps the touch
emulation and the tap call on Chrome (`scripts/soak.mjs`), so the Firefox touch
path is covered by the workspace tests and not by the release soaks.

**Who it affects.** A reader who takes a pair of release soak reports as feature
parity. It is not: the Firefox report exercises a smaller call mix than the
Chrome one, and says so.

**Workaround.** None needed for use; for evidence, the Firefox touch path is
asserted in the workspace suite, which CI runs with `FLASHBROWSE_REQUIRE_FIREFOX=1`.

## The p95 of an open is the settle wait, not the tree

**What it is.** In a 30-minute soak the overall p95 is the `browser_open` call:
1,330 ms overall, `browser_open` p50 1,334 ms and p95 1,341 ms, while
`browser_find` is 0 ms, `browser_act` 67 ms and `browser_emulate` 3 ms. That time
is the settle loop waiting for a stable accessibility tree, which is the point of
the tool. Tree work is a different order of magnitude: the worst measured
compression, a synthetic 91,500-node table, takes 31.16 ms.

**Source.** `eval/results/soak-v1.12.0-chrome.json` (`perTool` and `overall`),
`docs/benchmarks.md` for the dense compressor measurement and the settle loop's
own description.

**Who it affects.** Anyone who reads a compression speedup as an open speedup, or
expects a faster tree to make a hydrating page open sooner. It does not.

**Workaround.** None for a page that hydrates: the wait is what makes the tree
final. `--outline` and `--auto-outline-tokens` reduce the tokens a caller pays
for, not the wait.

## The evaluation harness's `npm ci` does not work

**What it is.** `eval/` ships no `package-lock.json`, so `npm ci` inside it fails
and a clean install of the harness is not reproducible from the repository.
`npm install` works.

**Source.** The `eval/` directory in this tree, and its `package.json`.

**Who it affects.** Anyone reproducing an evaluation run, including a future
maintainer checking a number in `EVAL.md`.

**Workaround.** `npm install` once in `eval/`, and expect resolved versions rather
than the versions a lockfile would pin.

## The crates are not on crates.io, and the npm wrapper lags the native release

**What it is.** `cargo install` from crates.io is not available for any of the six
crates; `cargo install --git` and the release archives are the ways in. On npm,
`@nhrbuilds/flashbrowse` serves version 1.6.0, while the wrapper that pins native
v1.12.2 is 1.6.2. Until 1.6.2 is published, `npm i` installs a wrapper pinned to
an earlier native release.

**Source.** `README.md` states that the project is not published on crates.io or
npm; the npm registry served 1.6.0 when checked on 2026-12-19, and the wrapper
repository's
[`scripts/native-release.json`](https://github.com/nhrbuilds/flashbrowse-js/blob/main/scripts/native-release.json)
names v1.12.2 for wrapper 1.6.2.

**Who it affects.** Node users who expect `npm i` to bring the current native
binary, and Rust users who expect crates.io, `docs.rs` and `cargo add`.

**Workaround.** Use `install.sh`, `install.ps1` or the release archives for the
native binary, and `cargo install --locked --git
https://github.com/nhrbuilds/flashbrowse flashbrowse-cli` to build from source.
[`docs/plans.md`](plans.md) describes the crates.io work and the first publish
version.

## A combobox option inside a closed shadow root cannot be selected

**What it is.** `select` drives a native `<select>` without opening its popup and
a framework combobox with real clicks, including options in open shadow roots. An
option inside a closed shadow root cannot be found, because the search cannot see
it.

**Source.** `README.md` names the limit and
`crates/flashbrowse-core/tests/select_limitations.rs`
(`a_closed_shadow_root_combobox_reports_no_options`) locks it, so it cannot be
mistaken for a regression.

**Who it affects.** Pages built on closed shadow roots, which are rare in the
public web because the pattern also defeats most automation.

**Workaround.** Drive the widget with `press_key` and `type` in the same
session, or use a page that exposes the option in the light DOM.

## Stealth covers naive bot checks only

**What it is.** The stealth profile defeats simple bot checks. It does not hide
canvas, audio or TLS fingerprints, so a site that fingerprints the browser at
that level can still identify an automated session.

**Source.** `README.md`, which states this above the feature list.

**Who it affects.** Anyone treating stealth as an anti-detection guarantee. It is
a compatibility measure for pages that refuse obviously automated browsers.

**Workaround.** Use the tool where automation is permitted; there is no supported
way to make it indistinguishable from a person.

## Markdown extraction is lightweight

**What it is.** `dump --format markdown` and `browser_extract_markdown` walk the
page in document order and keep every visible word. They are not an article
parser: there is no readability scoring, no boilerplate classification and no
summary of what was dropped beyond the coverage line the extractor reports.

**Source.** `README.md` states that the extractor does not replace a full article
parser, and `CHANGELOG.md` 1.7.1 records what the extractor now keeps.

**Who it affects.** A caller that wants the article body from a page with heavy
navigation, and expects the extractor to find it.

**Workaround.** Use the accessibility tree, or `--target` and `--section` handles
from the tree, to address the content directly.
