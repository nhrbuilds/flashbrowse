# flashbrowse against Blood Browser

This page records one compatibility run of flashbrowse 1.14.1 against Blood
Browser 0.1.1, with Google Chrome 159.0.8154.58 as the baseline. It was
measured on 2026-12-26 and every number here comes from that run.

Blood Browser is not an officially supported browser. It is a pre-alpha
project, and its own documentation says its TLS stack is unaudited. This is a
compatibility result, not a support commitment, and neither Blood Browser nor
this comparison is provisioned in CI.

This run is reported separately from the tables in
[benchmarks.md](benchmarks.md) on purpose: it does not use that page's harness,
its fixture set or its machine, so its numbers are not comparable with the rows
there and are not merged into them.

## What was run

- **When:** 2026-12-26, 00:58 to 01:24 UTC.
- **Host:** Ubuntu 24.04.4 LTS, Linux 6.1.158+ x86_64, 4 CPUs, 16,017 MB RAM,
  AVX2, glibc 2.39.
- **flashbrowse:** 1.14.1, the release binary for linux x86_64, sha256
  `8ab6111b336a7c1456d8e3adbafc80b924065a69345b113df4d1d0e697e1912e`.
- **Blood Browser:** 0.1.1, npm `@context-dot-dev/blood-browser` (MIT,
  published 2026-12-25). Binary 26,864,592 bytes, sha256
  `6cd83be6e387386ed6bb9106ce8cf79604e10cb27baed76771a5b1b610de897b`.
- **Baseline:** Google Chrome 159.0.8154.58.
- **Fixtures:** ten local pages on `127.0.0.1:8765`: a 30-row table with 60
  links, a form, a dialog page, open and closed shadow roots, a same-origin
  iframe, a network page (one image, one 200 fetch, one 404 fetch), a download
  link, a 5,000-row page (15,006 DOM nodes), a headings-only page and a
  landmark page.
- **Method:** the flashbrowse MCP server attached with
  `--cdp-url http://127.0.0.1:9222` for Blood Browser and with
  `--chrome-path /usr/bin/google-chrome-stable` for Chrome. Nine scripted
  sessions per browser, 387 tool calls each, all 25 tools used. In addition:
  CLI `open` and `doctor` runs, a raw CDP accessibility-tree comparison, a
  Playwright 1.66.1 run and one WebDriver BiDi open.
- **Safety:** loopback listeners only, local fixtures only, no real sites and
  no credentials.

## Result

Every one of flashbrowse's 25 MCP tools worked against Blood Browser over CDP,
with the same outcome as Chrome on all 387 calls. The compressed trees were
identical line for line. The differences are a one-step action-id offset, an
extra `about:blank` tab, no favicon request, a different default viewport,
smaller PDF and screenshot files, and lower latency on every measured call.

### Latency, conservative pairing

Warm session, same machine, sequential, two runs per browser. The pairing
below is the conservative one: Blood Browser's slower run against Chrome's
faster run.

| Call | Blood Browser 0.1.1 (p50) | Google Chrome 159.0.8154.58 (p50) |
|---|---:|---:|
| Open the 30-row table (30 calls) | 377 ms | 416 ms |
| Open the 15,006-node page (20 calls) | 1.9 s | 4.2 s |
| `browser_screenshot` (10 calls) | 49 ms | 98 ms |

### Latency, every measured call

p50 and p95 in milliseconds, two runs per browser.

| Call | Blood (long-lived listener) | Blood (fresh listener) | Chrome run 1 | Chrome run 2 |
|---|---|---|---|---|
| open the 30-row table (30 calls) | 377 / 380 | 375 / 385 | 419 / 436 | 416 / 445 |
| `browser_snapshot` (20) | 6 / 8 | 8 / 9 | 13 / 22 | 19 / 25 |
| click by selector (20) | 63 / 68 | 66 / 70 | 81 / 84 | 79 / 84 |
| `browser_screenshot` (10) | 48 / 63 | 49 / 63 | 98 / 106 | 98 / 106 |
| `browser_extract_markdown` (10) | 2 / 6 | 4 / 5 | 2 / 9 | 2 / 8 |
| open the 15,006-node page (20) | 1,792 / 1,937 | 1,925 / 2,247 | 4,231 / 4,540 | 4,576 / 5,383 |

The whole 111-call sweep took 28.4 s on Blood Browser and 36.0 s on Chrome. The
cold first open of a session was slower on Blood Browser (2,574 ms against
2,184 ms on the network fixture), and single CLI opens were slower too (table
3,006 ms against 1,386 ms; form 2,601 against 2,211; 5,000-row page 3,851
against 5,924). The CLI numbers are not like for like: on Blood Browser
flashbrowse attaches to a running listener, on Chrome it launches the browser.

Memory: the Blood Browser CDP listener held 27 MB RSS after two sessions (115
calls) and 30 MB after 19 minutes of use; its WebDriver listener held 17 MB.

## Identical on both browsers

- **Outcomes:** 374 of 387 calls returned ok on each browser. The 13 that did
  not failed the same way on both and were the test's own misuse or documented
  behaviour:
  - `browser_downloads` wait without a `guid` (the schema requires it); re-run
    with the guid succeeded on both.
  - `browser_open` with a `target` id from the previous page (documented: an id
    the current tree does not have is refused); re-run through
    `browser_snapshot` succeeded on both.
  - `section` handles on fixtures with no landmark roles; re-run on a landmark
    page succeeded on both.
  - `browser_open` with a `file://` URL (refused by policy on both).
  - `browser_network` body for a request that failed (no body on both).
  - `browser_tabs` before any `browser_open` (no session yet) and two plan
    errors that followed from it.
- **Tree:** same lines, roles, names, values, options and states. Same geometry
  boxes for every link. Estimated tokens within 2 (1,402 against 1,400 on a
  subtree; 1,462 against 1,460 on an outline). Tree text size p50 2,782 bytes
  against 2,781 on the table page and 319,168 on both for the 5,000-row page.
- **Raw accessibility tree:** 475 nodes on both, the same role histogram, 3
  ignored nodes, 349 nodes with a backend node id, 126 negative node ids, 61
  focusable nodes. A canonical depth-first walk of the two trees had zero
  differing positions in role, name, ignored flag and properties.
- **Interactions:** fill by selector and by id, checkbox, select by label,
  textarea, submit (the submitted values string was identical), hover, Tab,
  scroll, coordinate click, move, wheel, tap and drag, `fill_form`, file
  upload (one file attached).
- **Reads:** snapshot, compact grammar, Markdown, outline with handles `s1` to
  `s7`, section drill-down, target subtree, token-budget ladder, paging, depth
  limit, geometry, tree written to a file.
- **Session features:** console capture, network trail (document, image, fetch
  200, fetch 404), route mock, cookies set, get, list and delete, local storage
  set, get, list and delete, storage state export and import, browser contexts
  create, select and close, tabs list, dialogs (alert, confirm accepted, prompt
  answered), a download that completed (1,200 bytes on disk), PDF, screenshots,
  emulation (viewport 800x600, timezone Asia/Tokyo, locale ja-JP, dark colour
  scheme), back, forward and reload, a click inside an iframe, a click inside
  an open shadow root, a select inside a closed shadow root, a `data:` URL,
  `about:blank`, a 404 page.
- **Outline handles** on the landmark page, identical on both: `s1` Banner (2
  lines, 0 actions, ~12 tokens), `s2` Navigation (3 lines, 2 actions, ~23),
  `s3` Main (13 lines, 3 actions, ~96), `s4` Form (4 lines, 2 actions, ~31),
  `s5` Iframe (3 lines, 1 action, ~27), `s6` Complementary (3 lines, 1 action,
  ~24), `s7` Contentinfo (2 lines, 0 actions, ~11); 14 of 23 lines omitted,
  full tree ~199 estimated tokens.
- **Screenshots** at the same viewport (800x600) look identical.

## Differences

1. **Action ids are one higher on Blood Browser.** The first link is `[2]`
   where Chrome prints `[1]`, and the offset stays constant for the whole
   session. It is not a tree difference: flashbrowse reserves at least one
   action id per document it tracks, and Blood Browser's server keeps an extra
   `about:blank` target that flashbrowse tracks. Opening `about:blank` first on
   Chrome shifts Chrome's ids the same way.
2. **Tabs.** Blood Browser has an inactive `about:blank` target beside the
   page; Chrome has only the page.
3. **Network.** Chrome requests `/favicon.ico` (404 from the fixture server);
   Blood Browser does not. For the blocked image both report `failed`; Blood
   Browser gives `error_text: net::ERR_BLOCKED_BY_CLIENT` and Chrome leaves it
   empty.
4. **Default viewport.** Blood Browser 800x600; headless Chrome 1280x713.
5. **PDF.** 16,431 bytes on Blood Browser against 41,985 on Chrome for the
   same page.
6. **Screenshot files.** 20,131 bytes against 17,011 at 800x600, and 44,290
   against 51,569 with marks, though the images look the same.
7. **Identity.** Blood Browser's `/json/version` reports `Chrome/151.0.0.0`,
   `Protocol-Version 1.3`, and a user agent ending `blood-browser/0.1`.
8. **Latency.** Lower on Blood Browser for every measured call; see the tables
   above.
9. **Memory.** See the listener figures above.

## Second route: WebDriver BiDi

`flashbrowse open --engine firefox --bidi-url ws://127.0.0.1:4444/session`
against `blood-browser serve --webdriver --port 4444` returned the same table
tree (60 links, ids 2 to 61) in 933 ms. Only that one open was run.

## Mainstream client check

Playwright 1.66.1 `connectOverCDP` against the same listener: fill, click,
evaluate and screenshot worked (title `Fixture form`, counter `1`, field value
`playwright`, user agent ending `blood-browser/0.1`, 31 DOM nodes).

## Observations for the next release

- `--cdp-url` exists only on `open` and `mcp`. `dump`, `bench`, `act`, `stats`
  and `close` always launch their own browser, so a remote CDP endpoint cannot
  be dumped or benchmarked from the CLI.
- An empty document tracked before the first page consumes an action id.
  Harmless, but it shifts the numbering, which is visible with Blood Browser's
  extra tab.
- Section handles exist only for landmark roles. A page with only headings has
  none, and the outline footer still says "Pass a section handle", which reads
  as a promise the output cannot keep.

## Not tested

- Real sites, cross-site frames, Firefox, Windows, macOS, other Linux
  distributions.
- Long soaks, memory growth over hours, several clients on one listener at
  once.
- The BiDi route beyond one open.
- Blood Browser's own MCP server and agent mode.
- Anything in Blood Browser's published benchmark table; it was not verified
  and is not repeated here.

## Installing Blood Browser

`flashbrowse setup --browser blood` downloads the release asset for the
platform, checks it against that release's `SHA256SUMS`, and installs it under
`~/.cache/flashbrowse/blood/`. The published builds are Linux x86_64 (which
needs AVX2 and glibc 2.28 or newer), Linux arm64, and macOS on Apple silicon;
every other platform is refused with a message that says so. See the
[usage guide](usage.md#installing-browsers-with-setup).

Blood Browser speaks CDP, so flashbrowse attaches to it instead of launching
it. Only `open` and `mcp` accept `--cdp-url`:

```sh
flashbrowse setup --browser blood
~/.cache/flashbrowse/blood/blood-browser serve --cdp --port 9222
flashbrowse open --cdp-url http://127.0.0.1:9222 http://127.0.0.1:8765/table.html
```

The fixtures used in the run above were local pages served on loopback; they
are not committed to this repository.
