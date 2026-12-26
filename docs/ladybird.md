# Ladybird engine (experimental)

`--engine ladybird` drives [Ladybird](https://ladybird.org) over WebDriver BiDi.
It is a third engine next to Chrome (CDP, the default) and Firefox (WebDriver
BiDi). It is experimental: several features are refused with a typed error
instead of being emulated, and nothing here runs in CI.

Verified against Ladybird 2026.52.0 on Linux x86_64.

## Running it

```sh
flashbrowse --engine ladybird --ladybird-path /path/to/ladybird-driver open https://example.com
```

The engine is selected with `--engine ladybird` or `FLASHBROWSE_ENGINE=ladybird`.
`flashbrowse setup --browser ladybird` installs the managed build under the cache
directory, which is the easy path. The WebDriver service is found in this order:

1. `--ladybird-path`
2. `LADYBIRD_PATH`
3. the managed install, `$XDG_CACHE_HOME/flashbrowse/ladybird/squashfs-root/usr/bin/ladybird-driver`
   (`~/.cache/...` when `XDG_CACHE_HOME` is unset)
4. `ladybird-driver` on `PATH`

`--ladybird-path` and `LADYBIRD_PATH` are the override for a `ladybird-driver` of
your own, for example one unpacked from an official Linux AppImage.

The browser sandbox stays on. `--ladybird-no-sandbox` passes `--disable-sandbox`
to the service for containers that cannot run it.

## How a session is created

Ladybird has no BiDi-only session. Its WebDriver service creates a classic
WebDriver session, and a session that asks for the `webSocketUrl` capability is
given a per-session BiDi endpoint on the loopback address. `session.new` is
refused on that endpoint, so flashbrowse creates the session over classic HTTP
and opens the BiDi socket against the URL the service returned.

The service is started with `XDG_RUNTIME_DIR` set to a private directory of its
own (it creates the session socket there and does not start without one) and
with `XDG_DOWNLOAD_DIR` set to the session's download directory.

The socket path has to fit in a `sockaddr_un`, which is 107 bytes. flashbrowse
uses a short directory name under the temporary directory and fails with a clear
error when `TMPDIR` is too long for the socket to fit, instead of waiting for a
browser that can never reach the service.

A session flashbrowse launched deletes its classic session when it shuts down.
A session flashbrowse attached to is never ended by flashbrowse: it closes its
own socket and leaves the session for whoever created it.

## Attaching

`--bidi-url ws://127.0.0.1:<port>/session/<id>` with `--engine ladybird` adopts
an existing session. A session that detaches keeps the service and its session
alive for a later attach, which is how a persistent session survives the process
that started it.

## What works

Verified on this machine against local fixtures:

- reading: the compressed accessibility tree, page title and URL, `evaluate`,
  markdown extraction
- acting: `click`, `fill`, `select`, `hover`, `press_key`, `scroll`, and clicks
  inside a frame
- viewport screenshots and viewport emulation (`emulate` with a viewport,
  `reset_emulation`)
- console entries and the network request log (`console_entries`,
  `network_entries`)
- listing tabs, reloading, and the download directory the browser writes into

## What is refused

These features return an error of kind `unsupported_by_engine` that names the
engine, the feature and the reason. Nothing hangs and nothing returns an empty
answer.

| Feature | Why |
| --- | --- |
| cookies (read, set, delete, clear) | no WebDriver BiDi storage module |
| storage state (export, import) | no WebDriver BiDi storage module |
| isolated browser contexts | no WebDriver BiDi browser module, so no user contexts |
| timezone, locale, geolocation and user-agent emulation | no WebDriver BiDi emulation module |
| permissions | no WebDriver BiDi permissions module |
| PDF export | no `browsingContext.print` |
| file upload | no `input.setFiles` |
| network response bodies | `network.getData` answers with no data |
| download tracking (MCP `browser_downloads`) | no download events and no `browser.setDownloadBehavior` |

A refused feature is a property of the engine, not of the page: the same call on
Chrome or Firefox is unchanged.

## Dialogs

Ladybird opens a JavaScript prompt and then answers no command about it: it emits
no `browsingContext.userPromptOpened` event and does not implement
`browsingContext.handleUserPrompt`, so an open alert blocks the navigation, the
input dispatch and every later command of the session.

flashbrowse therefore installs a preload script that replaces `alert`, `confirm`
and `prompt` in every document of the session. The shim answers each call from
the session policy (or from the decision a caller armed with
`set_dialog_override`), records it, and returns, so nothing ever opens and
nothing can wedge the session. The last dialog is reported through
`take_dialog_info` like a native one.

This is a deviation from a real prompt and is worth knowing about:

- the page's own dialog functions are replaced, so a page that inspects
  `window.confirm` sees a function of flashbrowse's making;
- a dialog raised inside a frame is answered in that frame but is not reported
  through `take_dialog_info`, because the record is read from the top-level
  document;
- a document that was already loaded when the session attached keeps its own
  functions until its next navigation.

## Downloads

Download tracking is refused, so `browser_downloads` and
`require_download_tracking` answer with `unsupported_by_engine` and name the
directory the browser writes into (`<file root>/downloads`). A page can still
start a download; flashbrowse cannot report it.

## Tests

The suite is not part of CI. It starts one browser service per test and skips
when no driver is present:

```sh
LADYBIRD_PATH=/path/to/ladybird-driver \
FLASHBROWSE_REQUIRE_LADYBIRD=1 \
cargo test -p flashbrowse-core --test ladybird_bidi
```

`FLASHBROWSE_REQUIRE_LADYBIRD=1` turns a skip into a failure.
`FLASHBROWSE_LADYBIRD_NO_SANDBOX=1` starts the service with `--disable-sandbox`
for containers that need it.

Unit tests for the launcher, the capability matrix and the dialog shim run with
the crate suites (`cargo test -p flashbrowse-bidi`, `cargo test -p flashbrowse-core --lib`).
