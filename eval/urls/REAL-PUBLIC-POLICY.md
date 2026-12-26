# real-public URL policy

`eval/urls/real-public.txt` is the sequential real-world list for dedupe sweeps,
fidelity batches, and marathon runs. Public pages change; the harness treats
some outcomes as data rather than product defects.

## Skipped as excluded (named, not counted as defects)

These URLs are listed in `real-public-exclusions.json`. The dedupe sweep marks
them `excluded` with the recorded reason instead of running the unstable-page
double-render check.

| URL | Reason |
|-----|--------|
| `https://httpstat.us/200` | The host no longer answers reliably for automation |
| `https://httpstat.us/500` | Same host; kept for symmetry with the 200 probe |

## Skipped as unstable (content rotates between two renders)

When a page's body changes between back-to-back opens, `eval/dedupe-sweep.mjs`
marks it `unstable` and skips the dedupe comparison. That is expected for live
feeds and infinite-scroll demos. The sweep JSON names each URL and the reason
`page content changed between two renders`.

Common examples from the list:

- `https://news.ycombinator.com` (vote counts and story order)
- `https://the-internet.herokuapp.com/infinite_scroll` (below-fold content)
- `https://github.com/torvalds/linux` (README rendering can shift slightly)

These are not exclusions: the harness still opens them when asked, but it does
not treat rotation as a dedupe defect.

## Coverage claim

A maintainer release note should cite:

1. How many URLs ran to `ok`
2. How many were `excluded` (named in the exclusions file)
3. How many were `unstable` (rotating content)

The JSON report's `totals` block carries all three counts.