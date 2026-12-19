# flashbrowse-mcp

The Model Context Protocol server of [flashbrowse](https://github.com/nhrbuilds/flashbrowse):
the tool surface an LLM agent calls, over JSON-RPC on stdio or on any transport
the host supplies.

`serve` accepts arbitrary `AsyncRead`/`AsyncWrite` streams, so a host can embed
the server on its own channel; `call_tool` dispatches a single tool call without
a transport at all. `protocol` holds the wire types and the version negotiation
for MCP 2025-06-18 and its two predecessors.

The 25 tools cover navigation, accessibility tree dumps, clicking, typing,
screenshots, PDFs, cookies, storage, network logs, and verification checks. The
tool names and their argument schemas are part of the published behaviour.

For installation of the `flashbrowse` binary see the
[root README](https://github.com/nhrbuilds/flashbrowse#install).

Licensed under Apache-2.0.
