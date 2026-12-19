# flashbrowse-core

Browser sessions, accessibility tree compression, and the automation primitives
of [flashbrowse](https://github.com/nhrbuilds/flashbrowse).

The two pieces most callers want are the compressor and the formatter:

- `tree::compress` turns a Chromium accessibility tree into an ordered
  `Vec<SemanticNode>` with an action map, dropping layout noise and duplicates
  without ever dropping the only copy of visible text.
- `tree::render` turns those nodes into the compact text view that an LLM reads,
  with an action id for everything it can act on.

`BrowserSession` / `EngineSession` drive a real browser over
`flashbrowse-cdp` (Chrome) or `flashbrowse-bidi` (Firefox) and expose
navigation, clicking, typing, screenshots, set-of-marks, downloads, cookies and
verification checks.

The crate is engine-agnostic: `ResourcePolicy` decides what a page may load,
`StealthProfile` what the browser reports about itself, and the driver layer
behind them is internal so it can change between minor versions.

For installation of the `flashbrowse` binary see the
[root README](https://github.com/nhrbuilds/flashbrowse#install).

Licensed under Apache-2.0.
