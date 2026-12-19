# flashbrowse-tls

TLS trust configuration shared by the [flashbrowse](https://github.com/nhrbuilds/flashbrowse)
crates that speak to a browser over an encrypted WebSocket (`wss://`).

The crate builds a `rustls` client configuration from the system roots, the
bundled web roots and an optional certificate authority file, and it classifies
and redacts endpoint URLs so a credential never reaches a log line.

It is the bottom of the flashbrowse dependency graph: `flashbrowse-cdp` and
`flashbrowse-bidi` use it for their `wss://` transports.

For installation of the `flashbrowse` binary see the
[root README](https://github.com/nhrbuilds/flashbrowse#install).

Licensed under Apache-2.0.
