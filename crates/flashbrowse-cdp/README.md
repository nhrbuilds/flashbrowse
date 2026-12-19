# flashbrowse-cdp

A Chrome DevTools Protocol client: a WebSocket or pipe transport, the flattened
session multiplexer, typed protocol messages, and a browser launcher.

Part of [flashbrowse](https://github.com/nhrbuilds/flashbrowse). The crate is
the Chrome half of the browser layer; `flashbrowse-core` builds sessions,
navigation and the accessibility tree on top of it, and `flashbrowse` (the CLI
and MCP server) is what an end user runs.

```rust
use flashbrowse_cdp::CdpClient;
```

`protocol` mirrors the Chrome wire format and is hidden from the documentation
on purpose: it changes whenever Chrome does, and it is not a stable API. The
client, the event types and the launcher are.

For installation of the `flashbrowse` binary see the
[root README](https://github.com/nhrbuilds/flashbrowse#install).

Licensed under Apache-2.0.
