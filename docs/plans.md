# Plans

> **Historical plan.** This page records the plans as they were written, so the
> body below is not a statement of the current state. Verified 2026-12-29: the
> current release is v1.14.1 (crates.io and the GitHub release page). The client
> layout is five flashbrowse repositories under the `nhrbuilds` organisation,
> not one: `flashbrowse` holds the Rust core, CLI and MCP server,
> `flashbrowse-js` the JavaScript and TypeScript client, `flashbrowse-go` the Go
> client, `flashbrowse-php` the PHP client, and `flashbrowse-clients` the Python
> and .NET clients. The single `clients/{python,go,dotnet,php}` repository with
> one `pins/native.json` described below was not built.

Two plans exist for where flashbrowse goes next: adaptability and distribution,
and the launch of v1.12. Both are plans and not commitments; what has shipped
since is marked in place. v1.13.0 is the current release, no date is attached to
either plan, and the order below is the order the work is expected in rather
than a schedule.

The near-term maintenance list for the tool itself is the Roadmap section of the
[README](../README.md#roadmap), and it stays there.

## Adaptability and distribution

The goal is that a user of Python, Go, .NET or PHP can install a package and
drive flashbrowse without writing any integration of their own, and that a Rust
user can `cargo add` the parts worth reusing.

What exists today: one Rust core with three surfaces (the CLI, the library and
`flashbrowse mcp` over stdio), one wrapper that already proves the cheap pattern
(`@nhrbuilds/flashbrowse` ships the per-platform binary as a dependency and
speaks MCP over stdio, so it needed no ABI work), and six crates that have been
published on crates.io since v1.13.0. The MCP server tops out at revision
`2025-06-18` (`crates/flashbrowse-mcp/src/protocol.rs`).

### Wave 1: protocol currency and an HTTP transport

Bring `flashbrowse-mcp` up to the current MCP revision, keeping the older
revisions negotiable so existing clients do not break, and add a local HTTP
transport (`flashbrowse serve --http`) on the protocol's Streamable HTTP
transport, bound to loopback by default with a required token for anything that
leaves the machine.

This wave unblocks the rest. A request-scoped language such as PHP does not want
a stdio subprocess per request, and a warm session behind an HTTP endpoint is
also the answer for containers and for several agents sharing one browser. It is
gated by a conformance test per supported revision and by a test that a client on
an older revision still negotiates.

### Wave 2: one thin client per language

One package per language, each shaped like the npm wrapper rather than like a
bare MCP client: a client class with the same method names, an MCP client with
request, initialize and shutdown timeouts and line-size limits, a binary resolver
that finds or downloads the pinned native binary and verifies its size and
SHA-256, typed options for every CLI flag, a typed error carrying the code and
the method, and a CLI passthrough.

Order: Python, Go, .NET, then PHP. Python and Go have the largest backend and
agent audiences and first-class MCP SDKs; .NET is enterprise with a first-class
SDK; PHP's SDK is officially a lower support tier and it wants the Wave 1 HTTP
transport before it is pleasant, so it goes last and is built HTTP-first.

The four clients belong in one repository, with `clients/{python,go,dotnet,php}`,
a `spec/` holding the tool surface and a conformance suite every client passes,
and a single `pins/native.json`. One pin file means all four always ship the same
native release, and one CI gate can check it, which closes by construction the
handshake gap that a daily drift check closes for JavaScript.

### Wave 3: crates on crates.io, after a public-surface pass (shipped in v1.13.0)

Publish all six crates, the compressor included. The reason is distribution
rather than exposure: `cargo install flashbrowse` becomes an install path beside
the archives, `cargo add flashbrowse-core` lets another agent framework reuse the
accessibility-tree compressor, and `docs.rs` gives the API a versioned home.

The cost is semver. A published version cannot be deleted, only yanked, and every
public item becomes a compatibility promise, so the public surface has to be
decided before the first publish rather than after it: the tree and compressor
types, the grammar and snapshot options, the marks types, the engine and resource
policy enums, and the session entry points stay public, and the internal
machinery behind them stops being public. Items another crate needs but no caller
should depend on become `#[doc(hidden)] pub`, and the structs that will gain
fields become `#[non_exhaustive]` before anyone can depend on their shape.

The plan proposes 1.13.0 as the first published version, from a tagged release so
that the crate source and the git tag agree, and publishes in dependency order:
`flashbrowse-tls`, then the two drivers, then `flashbrowse-core`, then
`flashbrowse-mcp`, then the CLI package published as `flashbrowse` so that
`cargo install flashbrowse` is the discoverable command. That release is v1.13.0
and all six crates are live at it. Two gaps remain: no CI job enforces the
declared `rust-version = "1.98"`, and the option structs stay literal
constructible, so adding a field to one is a breaking change.

## Launch work

The v1.12 launch is an article and a video, and both are backed by measurements
rather than by claims.

What exists: a per-page token and latency comparison
([`eval/results/bench-arms.json`](../eval/results/bench-arms.json), 2026-12-09, 30
iterations, Chromium only), the task-level comparison in `EVAL.md`, and the
release soaks behind them. The gap is in the comparison arms, not in the tool.

To run before publishing:

1. **Refresh the per-page comparison on both engines.** The recorded one is
   Chromium only, dated before v1.12, and covers three sites. The refresh should
   cover the same pages plus a wider mix, on both engines, against the shipping
   binary.
2. **Add a Puppeteer arm to the task harness.** Today the only live baseline arm
   is Playwright (`eval/lib/playwright-driver.js`); without a second arm, any
   Puppeteer claim in the article is unsupported.
3. **Re-run the task comparison with repeats** on the shipping binary, same task
   set, reporting a median and a spread rather than a single run. This needs an
   LLM endpoint for the harness.
4. **Keep the 30-minute soak reports as the stress section's evidence**, each
   cited with the binary digest, the browser versions and the host load it
   recorded.

The article is aimed at agent builders and Rust and automation engineers, early
and explicit about methodology, and it reports the pages where the win is small
or absent as well as the ones where it is large. The video is two to three
minutes, plus a short cut, built from the same numbers and the same binary.

Whether the launch work happens before, alongside or instead of the distribution
waves is undecided. Both plans are written down so that the decision can be made
against a concrete list rather than from memory.
