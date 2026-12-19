# Contributing to flashbrowse

Base pull requests on the current `main` branch and update the branch before
requesting review. `docs/testing.md` catalogues every suite: what it covers, how
to run it, whether CI runs it, and the latest result recorded for it. Read it
before deciding which of the gates below a change needs.

For code or behavior changes, run these commands against the final proposed
commit:

```sh
cargo fmt --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo build --release --workspace
node scripts/soak.mjs --minutes 30 --url <representative-url> --out soak-report.json
```

### Accuracy gates

A green workspace suite does not say the tree still carries the page. These
four gates do, and a pull request that touches the compressor, the formatter,
the Markdown extraction or the settle loop must run them. They are sequential
by design: one page at a time, one browser at a time, on an otherwise idle
machine.

Serve the fixtures once for the first two:

```sh
python3 -m http.server 8099 --directory crates/flashbrowse-core/tests/fixtures &
```

```sh
node eval/token-gate.mjs --check eval/results/token-baseline.json
node eval/dedupe-sweep.mjs --urls eval/urls/fixtures-local.txt \
  --bin target/release/flashbrowse --engine chrome
node scripts/fidelity.mjs --url http://127.0.0.1:8099/index.html \
  --url http://127.0.0.1:8099/table.html
node scripts/settle_bench.mjs --iters 30
```

- `eval/token-gate.mjs --check` renders the fixture corpus and fails on a
  visible string that no rendered line carries whole, on a duplicate the
  baseline did not have, and on a token regression. `--record` rewrites the
  baseline, so its diff is what a reviewer reads, and `--drop <text>` mutation
  tests the gate itself: it must fail when a string is removed.
- `eval/dedupe-sweep.mjs` renders each page with duplicate removal on and off
  and fails any line that dedupe removed and no other line carries.
- `scripts/fidelity.mjs` reports the visible strings it could not find in the
  tree; the summary must read 0 missing on every page it opened.
- `scripts/settle_bench.mjs` measures the warm-open settle loop and the tree
  hash of each open; a change to the loop must not make a page unstable.

One gate needs no browser and no site, so it runs in CI and covers the pages
the other four cannot:

```sh
cargo test -p flashbrowse-core --test text_recall
```

`crates/flashbrowse-core/tests/text_recall.rs` compresses the accessibility
trees of recorded real pages (`crates/flashbrowse-core/tests/fixtures/ax/`)
and fails when a visible text is not in the compressed tree. A page joins the
corpus with the recorder, which needs a browser once:

```sh
node scripts/record-ax-fixtures.mjs --url <url> --name <name>
```

The rule the recorder and the gate share is in `scripts/text-recall.mjs`; the
`node --test scripts/gates.test.mjs` run asserts it.

Report the pass or fail of each gate you ran, and say which ones do not apply to
your change and why. Documentation-only changes may mark all four as `N/A`.

Run the soak and any before/after benchmarks sequentially on an otherwise idle
machine. Do not run benchmark jobs in parallel. Include the exact commands and
commit SHA, operating system and version, CPU model, physical and logical core
counts, installed RAM, Rust version, and Chrome version in the pull request
description. Include other machine details that could affect performance, such
as architecture or power mode. Report pass/fail and test counts, and attach the
soak JSON report or commit it under `eval/results/`. Summarize soak calls,
errors, p50, p95, max latency, drift, RSS growth, and remaining Chrome
processes.

Every pull request must compare its results with the current latest release
using the same machine, Chrome version, corpus, and settings. Report relevant
changes in latency, accuracy, memory, binary size, and behavior. Mark metrics
that do not apply as `N/A` and explain why. Documentation-only changes may mark
runtime tests and soak results as `N/A`.

Pull requests without the required test results, soak report, or release
comparison may be returned for updates or closed without merging. Maintainers
may request another review after the author updates the code or evidence.
