# flashbrowse-bidi

A WebDriver BiDi client for Firefox: it launches headless Firefox directly (no
`geckodriver`), opens a native WebDriver BiDi session, and exposes typed
protocol messages and events.

Part of [flashbrowse](https://github.com/nhrbuilds/flashbrowse). The crate is
the Firefox half of the browser layer; `flashbrowse-core` builds sessions,
navigation and the accessibility tree on top of it, and `flashbrowse` (the CLI
and MCP server) is what an end user runs with `--engine firefox`.

`protocol` mirrors the WebDriver BiDi wire format and is hidden from the
documentation on purpose: it changes whenever Firefox does, and it is not a
stable API. The client, the event types and the launcher are.

For installation of the `flashbrowse` binary see the
[root README](https://github.com/nhrbuilds/flashbrowse#install).

Licensed under Apache-2.0.
