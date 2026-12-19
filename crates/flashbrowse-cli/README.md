# flashbrowse

A single-binary browser controller and accessibility-tree compressor for LLM
agents, over Chrome DevTools Protocol or Firefox WebDriver BiDi. This package
is the command line interface and the MCP stdio server; the library crates are
[`flashbrowse-core`](https://crates.io/crates/flashbrowse-core),
[`flashbrowse-mcp`](https://crates.io/crates/flashbrowse-mcp),
[`flashbrowse-cdp`](https://crates.io/crates/flashbrowse-cdp),
[`flashbrowse-bidi`](https://crates.io/crates/flashbrowse-bidi) and
[`flashbrowse-tls`](https://crates.io/crates/flashbrowse-tls).

```sh
cargo install flashbrowse
flashbrowse setup
flashbrowse open https://example.com
flashbrowse mcp
```

`flashbrowse setup` downloads a managed Chrome for Testing build; an installed
Chrome or Firefox can be pointed at instead. The binary needs no Python, Node,
or JVM.

Documentation, the full CLI reference and the MCP setup for Claude Code, Cursor
and Codex are in the [root README](https://github.com/nhrbuilds/flashbrowse#readme)
and at [nhrdev.com/flashbrowse/docs](https://nhrdev.com/flashbrowse/docs).

Licensed under Apache-2.0.
