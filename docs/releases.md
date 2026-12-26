# Release history

This file indexes the releases. It does not repeat them: `CHANGELOG.md` is the
single home of release notes, and every headline below is the changelog's own
summary of that section. The column that matters here is the last one, because a
release's numbers are only worth anything with the binary that produced them.

Each entry below is a tag on `main`, annotated except for v1.8.1, which is a
lightweight tag. v1.0.0 predates the first tag (v1.0.1) and is listed because
the changelog records it. The current release is v1.15.0 (in progress on branch `v1.15.0`, not yet
published). The last published release is v1.14.1,
published 2026-12-24 with five platform archives, `SHA256SUMS` and
`release-manifest.json`:
<https://github.com/nhrbuilds/flashbrowse/releases/tag/v1.14.1>.
v1.13.0 was the first release whose six crates are published on crates.io.

| Tag | Date | Headline | Notes | Soak reports from that release's binary |
|---|---|---|---|---|
| v1.15.0 | (unreleased) | Chrome scroll reliability, Firefox intercept and settle parity, stale-tree scope | [changelog](../CHANGELOG.md#1150---2026-12-27) | [Chrome](../eval/results/soak-v1.15.0-chrome.json), [Firefox](../eval/results/soak-v1.15.0-firefox.json) |
| v1.14.1 | 2026-12-24 | Firefox on Windows gets a drained stdout pipe, and the test and CI harness around it | [changelog](../CHANGELOG.md#1141---2026-12-24) | none retained; see the note below |
| v1.14.0 | 2026-12-23 | The pager that cannot stall, the estimator that cannot under-count, and the closed metadata range | [changelog](../CHANGELOG.md#1140---2026-12-23) | none retained; see the note below |
| v1.13.0 | 2026-12-20 | A token budget that spends the ceiling instead of falling off a cliff | [changelog](../CHANGELOG.md#1130---2026-12-20) | none retained; see the note below |
| v1.12.2 | 2026-12-19 | The marked capture's omission count | [changelog](../CHANGELOG.md#1122---2026-12-19) | none retained; see the note below |
| v1.12.1 | 2026-12-18 | Firefox startup and navigation on a loaded host | [changelog](../CHANGELOG.md#1121---2026-12-18) | none retained; see the note below |
| v1.12.0 | 2026-12-16 | Correctness and performance, one session-file format, one opt-in structural reading mode | [changelog](../CHANGELOG.md#1120---2026-12-16) | [Chrome](../eval/results/soak-v1.12.0-chrome.json), [Firefox](../eval/results/soak-v1.12.0-firefox.json) |
| v1.11.0 | 2026-12-13 | Two fixes in the auth path, and the limits left open stated plainly | [changelog](../CHANGELOG.md#1110---2026-12-13) | [Chrome](../eval/results/soak-v1.11.0-chrome.json), [Firefox](../eval/results/soak-v1.11.0-firefox.json) |
| v1.10.0 | 2026-12-13 | A gate for the promise that a page's visible text is never lost | [changelog](../CHANGELOG.md#1100---2026-12-13) | [Chrome](../eval/results/soak-v1.10.0-chrome.json), [Firefox](../eval/results/soak-v1.10.0-firefox.json) |
| v1.9.1 | 2026-12-13 | One product fix, and a Firefox tab launch that retries once | [changelog](../CHANGELOG.md#191---2026-12-13) | [Chrome](../eval/results/soak-v1.9.1-chrome.json), [Firefox](../eval/results/soak-v1.9.1-firefox.json) |
| v1.9.0 | 2026-12-10 | A smaller tree for the same page | [changelog](../CHANGELOG.md#190---2026-12-10) | [Chrome](../eval/results/soak-v1.9.0-chrome.json), [Firefox](../eval/results/soak-v1.9.0-firefox.json) |
| v1.8.2 | 2026-12-09 | `tap` delivers a real touch on Firefox | [changelog](../CHANGELOG.md#182---2026-12-09) | none retained |
| v1.8.1 | 2026-12-09 | A frame inside another frame is read | [changelog](../CHANGELOG.md#181---2026-12-09) | none retained |
| v1.8.0 | 2026-12-07 | Cross-site iframes are addressable | [changelog](../CHANGELOG.md#180---2026-12-07) | [Chrome](../eval/results/soak-v1.8.0-chrome.json), [Firefox](../eval/results/soak-v1.8.0-firefox.json) |
| v1.7.2 | 2026-12-05 | The Markdown extractor reports what it carried | [changelog](../CHANGELOG.md#172---2026-12-05) | [Chrome](../eval/results/soak-v1.7.2-chrome.json), [Firefox](../eval/results/soak-v1.7.2-firefox.json) |
| v1.7.1 | 2026-12-05 | The Markdown extractor rewritten for layout-based pages | [changelog](../CHANGELOG.md#171---2026-12-05) | none retained |
| v1.7.0 | 2026-12-03 | A native Firefox WebDriver BiDi engine, without geckodriver | [changelog](../CHANGELOG.md#170---2026-12-03) | [Chrome](../eval/results/soak-v1.7.0-chrome.json), [Firefox](../eval/results/soak-v1.7.0-firefox.json) |
| v1.6.1 | 2026-11-30 | `browser_act` with `select` works | [changelog](../CHANGELOG.md#161---2026-11-30) | none retained |
| v1.6.0 | 2026-11-29 | `browser_pdf` paper size and margins | [changelog](../CHANGELOG.md#160---2026-11-29) | [30-minute run](../eval/results/soak-v1.6.0-corrected-30min.json), [60-minute run](../eval/results/soak-v1.6.0-final-60min.json) |
| v1.5.1 | 2026-11-28 | Network entries recorded in the browser's event order | [changelog](../CHANGELOG.md#151---2026-11-28) | none retained |
| v1.5.0 | 2026-11-27 | Navigation controls and explicit waits, and richer input primitives | [changelog](../CHANGELOG.md#150---2026-11-27) | [v15 suite run](../eval/results/soak-v1.5.0-v15.json) |
| v1.4.0 | 2026-11-25 | Multi-tab and popup support, and native dialogs | [changelog](../CHANGELOG.md#140---2026-11-25) | none retained |
| v1.3.0 | 2026-11-24 | `dump --format fidelity` and the settle bench harness | [changelog](../CHANGELOG.md#130---2026-11-24) | none retained |
| v1.2.1 | 2026-11-23 | `flashbrowse update` replaces the executable in place | [changelog](../CHANGELOG.md#121---2026-11-23) | none retained |
| v1.2.0 | 2026-11-23 | Iframe trees spliced in document order, and out-of-process frames | [changelog](../CHANGELOG.md#120---2026-11-23) | none retained |
| v1.1.0 | 2026-11-23 | `dump --format raw`, and slider and spin button values | [changelog](../CHANGELOG.md#110---2026-11-23) | none retained |
| v1.0.2 | 2026-11-22 | Scheme-less URL resolution | [changelog](../CHANGELOG.md#102---2026-11-22) | none retained |
| v1.0.1 | 2026-11-22 | `ResourcePolicy`, and a screenshot that loads what it captures | [changelog](../CHANGELOG.md#101---2026-11-22) | none retained |
| v1.0.0 | 2026-11-14 | First public release | [changelog](../CHANGELOG.md#100---2026-11-14) | none retained |

Two of these need saying plainly rather than as a blank cell:

- **v1.12.1, v1.12.2, v1.13.0, v1.14.0 and v1.14.1 have no retained soak
  pair.** v1.12.1 and v1.12.2 were covered by the five-minute soaks in their CI
  runs (13 of 13 jobs green on each release head) and by 30-minute runs on the
  same source line, but the 30-minute reports of those runs were not committed.
  v1.13.0 was cut from the same CI chain, and v1.14.0 and v1.14.1 from runs
  whose soak jobs passed on all three platforms (the v18 suites on Chrome and
  Firefox and the default Chrome suite); none of them has a committed 30-minute
  pair. `RELEASE.md` asks for the pair, and the next release should commit it.
- **The v1.6.0 and v1.5.0 reports predate the version field.** They are named for
  the release and were run against its binary, but the report files themselves
  record no binary version or digest, so they cannot be checked the way a later
  report can.

For every release from v1.7.0 onwards, the pair of reports says which build ran
it: the `binary_sha256` field in each file. A digest identifies that build and
not the source, because Rust embeds build paths.

The full tables, with per-engine latency, drift and memory for the releases that
have them, are in [`docs/benchmarks.md`](benchmarks.md#v180-release-evidence) and
[`docs/benchmarks.md`](benchmarks.md#v190-to-v1110-release-evidence). How a
release is cut is in [`RELEASE.md`](../RELEASE.md).
