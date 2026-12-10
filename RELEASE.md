# Release checklist - flashbrowse

## The v1.8.1 release, in order

The fixes of the v1.8.0 audits are on the branch `v1.8.0`, which shares its
name with the tag `v1.8.0`. A command that says `v1.8.0` resolves to the
tag, so the merge below names the branch explicitly: `git merge v1.8.0` would
merge the released tag into `main`, report that `main` is already up to date,
and the fixes would never reach `main`.

1. Merge the branch into `main` and push `main`:
   `git checkout main && git merge --no-ff refs/heads/v1.8.0 && git push origin main`.
2. Wait for the Linux, Windows and macOS CI jobs and the release-build matrix
   to pass. The release workflow itself only runs after a tag is pushed, so
   nothing is published yet at this point.
3. Re-run the gates on the merged `main`: `cargo fmt --all --check`,
   `cargo clippy --workspace --all-targets -- -D warnings` and
   `cargo test --workspace`.
4. Tag the verified `main` commit: `git tag v1.8.1 <verified-sha>`, check
   that `git rev-parse 'v1.8.1^{commit}'` returns the same SHA, then
   `git push origin v1.8.1`. The five-target `release.yml` workflow builds
   the release assets and publishes the GitHub release from that tag.
5. The npm wrapper needs the published assets. In the `flashbrowse-js`
   repository, run `npm run pin:native -- v1.8.1` to pin the published archive
   sizes and digests, `npm run prepare:native` to fetch the verified binaries,
   then the wrapper version bump and `npm run publish:all`. The publish script
   refuses to publish a wrapper version against the native release of another
   one, so the pin and the wrapper version have to agree. The publish step
   needs the npm 2FA one-time password.
6. The site update (`nhrdev.com/portfolio`) follows the release.

The soak reports of this release are
`eval/results/soak-v1.8.1-chrome.json` and
`eval/results/soak-v1.8.1-firefox.json`, both run with the final binary whose
SHA-256 they record.

## The v1.8.0 release, in order
Every step below is the maintainer's. Nothing here pushes for you, and
nothing publishes for you.

1. Merge the release branch into `main` and push `main`:
   `git checkout main && git merge --no-ff v1.8.0 && git push origin main`.
   The merge conflicts in four files, and the conflict is real rather than
   cosmetic: `main` carries `4dfc14f`, a later re-run of the v1.7.2
   soaks, while the release branch carries `9b08101`, the earlier one.
   Resolve it by hand: take the v1.7.2 numbers and both
   `eval/results/soak-v1.7.2-*.json` files from `main`, and take the
   v1.8.0 rows of `README.md` and the v1.8.0 release-evidence section of
   `docs/benchmarks.md` from the release branch. Then check that every
   v1.7.2 number quoted in the merged README and benchmarks file matches the
   report files that ship beside them.
   The v1.8.0 fix commit (`24b8c04`) rewrites the v1.8.0 evidence section of
   `docs/benchmarks.md` and the v1.8.0 section of `CHANGELOG.md` with the
   numbers of the soaks that ran with the final binary, and it replaces both
   `eval/results/soak-v1.8.0-chrome.json` and
   `eval/results/soak-v1.8.0-firefox.json`. Take the release branch side of
   those files, and check that the binary SHA-256 quoted in the evidence
   section matches the SHA-256 recorded in both reports.
2. Wait for the Linux, Windows and macOS CI jobs and the release-build
   matrix to pass. The release workflow itself only runs after a tag is
   pushed, so nothing is published yet at this point.
3. Re-run the gates on the merged `main`: `cargo fmt --all --check`,
   `cargo clippy --workspace --all-targets -- -D warnings` and
   `cargo test --workspace`.
4. Tag the verified `main` commit: `git tag v1.8.0 <verified-sha>`, check
   that `git rev-parse 'v1.8.0^{commit}'` returns the same SHA, then
   `git push origin v1.8.0`. The five-target `release.yml` workflow builds
   the release assets and publishes the GitHub release from that tag.
5. The npm wrapper needs the published assets. In the `flashbrowse-js`
   repository, first commit the prepared wrapper changes (the update guard
   that knows `--chrome-variant` and `--wss-ca-file`, the new global
   options, the release-pin script and its test), because
   `scripts/bump-version.mjs` refuses to run with unrelated changes in the
   working tree. Then run `npm run pin:native -- v1.8.0` to pin the
   published archive sizes and digests, `npm run prepare:native` to fetch
   the verified binaries, `npm run version:bump --minor` to take the wrapper
   to 1.4.0, and `npm run publish:all` to publish. The pin step takes the
   wrapper version it belongs to: `npm run pin:native -- v1.8.0 --wrapper-version
   1.4.0`. The publish script refuses to publish a wrapper version against the
   native release of another one, so the pin and the wrapper version have to
   agree. The publish step needs the npm 2FA one-time password.
6. The site update (`nhrdev.com/portfolio`) is prepared for 1.8.0 and can
   go out once the release is published.

## Pre-flight
- [ ] `git status` clean, `cargo fmt --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace` (incl. stress)
- [ ] `cargo build --release --workspace` to verify the optimized release
      profile and panic-unwind requirement.
- [ ] Compute and record the final binary's SHA-256. Use that same binary for
      both engine soaks and keep the reports with the release evidence.
- [ ] Run a 30-minute sequential Chrome soak on an idle machine:
      `FLASHBROWSE_ENGINE=chrome node scripts/soak.mjs --minutes 30 --suite v18 --screenshot 5 --interval 250 --bin target/release/flashbrowse --out eval/results/soak-vX.Y.Z-chrome.json`.
      The `v18` suite covers the tools of v1.8.0 (mouse, targeting,
      verification, cookies, web storage, emulation, geometry and depth) and
      checks their answers, not only their exit codes. The older `v15` suite
      still exists and still runs.
- [ ] Run a separate 30-minute sequential Firefox soak with Firefox 161.0 (or
      record the exact compatible version used):
      `FLASHBROWSE_ENGINE=firefox FIREFOX_PATH=/path/to/firefox node scripts/soak.mjs --minutes 30 --suite v18 --screenshot 5 --interval 250 --bin target/release/flashbrowse --out eval/results/soak-vX.Y.Z-firefox.json`.
      Firefox carries the viewport override but no media, offline or touch
      override, so the suite keeps those calls Chrome-only and says so in the
      report. The suite also keeps `tap` Chrome-only, so the Firefox soak
      keeps the call mix it was measured with; the Firefox touch path is
      covered by the workspace tests.
- [ ] Check each report's recorded engine, suite, browser version, binary
      SHA-256, host and load averages, error rate, drift, and memory gate. The
      browser process count is report-only and does not fail the soak;
      separately inspect for orphaned managed browser processes.
- [ ] Run the 5-minute CI soak smoke. CI does not set `FLASHBROWSE_ENGINE`, so
      that smoke is Chrome-only; the Firefox soak has to be run by hand from
      the step above. A soak measures repeated tool behavior on the fixture
      suite; it does not establish live-site accuracy or full feature parity.
- [ ] Update README benchmark claims only when the supporting per-engine
      reports and host/browser details are retained.
- [ ] Bump `workspace.package.version` in `Cargo.toml` and `CHANGELOG.md` with date + highlights
- [ ] Confirm the `## [X.Y.Z]` section of `CHANGELOG.md` is not empty:
      `release.yml` extracts that section as the release body and fails the
      publish job when the body is empty (`test -s RELEASE_BODY.md`).
- [ ] One clean-VM smoke: `curl -fsSL .../install.sh | sh` → `flashbrowse setup` → `flashbrowse open https://example.com` → `flashbrowse mcp` ping
- [ ] `flashbrowse doctor` passes on the clean VM

## Push, verify, then tag
- [ ] Push the release commit to `main` and wait for Linux, Windows, and macOS
      CI test jobs and the release-build matrix to pass. There is no separate
      Firefox BiDi job: `ci.yml` sets `FLASHBROWSE_REQUIRE_FIREFOX=1` on every
      `build-test` matrix leg and provisions Firefox 161.0 there, so review the
      Firefox results inside the `build + test (<os>)` jobs on Windows and macOS
      before tagging. The
      five-target `release.yml` workflow runs only after a version tag is pushed.
- [ ] Confirm `vX.Y.Z` matches `workspace.package.version` and the `CHANGELOG.md` heading.
- [ ] Record the verified `main` commit SHA. Create the tag at that SHA (`git tag vX.Y.Z <verified-sha>`) and check that `git rev-parse 'vX.Y.Z^{commit}'` returns the same SHA.
- [ ] Maintainer reviews the platform results and confirms the release tag.
- [ ] `git push origin vX.Y.Z` starts `release.yml`; confirm all five artifact builds pass and the release is published.

## CI browser provisioning
`ci.yml` selects Chrome differently on Ubuntu and the other hosted platforms:

- On Ubuntu, resolve `google-chrome-stable` or `google-chrome` with
  `command -v`, fail if neither is installed, and set `CHROME_PATH` for the
  build and soak jobs. GitHub's Ubuntu image lists Google Chrome as installed
  software. The workflow uses its packaged browser rather than downloading
  CFT for Linux.
- On macOS and Windows, resolve the exact Chrome-for-Testing stable version
  from Google's `last-known-good-versions-with-downloads.json` metadata, which
  also carries the full Chrome download URL for the platform, restore the
  platform's managed browser directory from `actions/cache` keyed by
  `chrome-<os>-<version>` (`~/.cache/flashbrowse/chrome` on macOS and
  `~/AppData/Local/flashbrowse/chrome` on Windows), run `flashbrowse setup`,
  and save the cache on a miss. `FLASHBROWSE_PREFER_MANAGED` is enabled only
  on these platforms.
- After the workspace suite, those two platforms also run one test against the
  full Chrome-for-Testing build of the same pinned version: the workflow
  downloads and unpacks it (`Provision full Chrome (out-of-process iframe
  test)`), runs `cargo test -p flashbrowse-core --test select_limitations`
  with `CHROME_PATH` set to that binary (`Out-of-process iframe test (full
  Chrome)`), and removes the copy afterwards (`Remove the full Chrome copy`).
  The reason is that the managed `chrome-headless-shell` has no renderer
  process separation, so there a cross-site frame stays in the parent process and
  the out-of-process premise of that assertion cannot hold. The Ubuntu leg
  already runs the full system Chrome and asserts it there.

The Ubuntu build job runs one blocking `flashbrowse doctor --json` launch and
uploads its JSON report even when doctor fails. The Ubuntu soak job runs the
same blocking preflight before starting its fixture server, then uploads its
doctor report on success or failure. A failed preflight prevents the soak from
starting.

The CFT cache has no prefix fallback: an older cached browser would change
what the tests exercise. A new stable release invalidates the key.

Chromium documents that Ubuntu AppArmor user namespace restrictions can affect
downloaded developer builds, while the packaged Chrome stable path is
allowlisted. The prior CI logs did not retain enough browser stderr to establish
that as the exact cause of the failed CFT launches. See the [Chromium AppArmor
notes](https://chromium.googlesource.com/chromium/src/+/main/docs/security/apparmor-userns-restrictions.md),
the [GitHub Ubuntu image manifest](https://github.com/actions/runner-images/blob/main/images/ubuntu/Ubuntu2404-Readme.md),
and the [runner's Chrome installation script](https://raw.githubusercontent.com/actions/runner-images/main/images/ubuntu/scripts/build/install-google-chrome.sh).

The managed archive is a ~100-126 MB download on supported platforms and
expands to ~205-284 MB on disk. GitHub's cache quota is 10 GB per repository,
so the browser is downloaded roughly once per Chrome release, not once per CI
run.

The `build-test` matrix also provisions Firefox 161.0 with the cross-platform
[setup-firefox action](https://github.com/browser-actions/setup-firefox) for
the BiDi integration tests. It passes the
action's executable path through `FIREFOX_PATH` and sets
`FLASHBROWSE_REQUIRE_FIREFOX=1`; live Firefox tests skip locally when that
variable is unset and fail in CI if Firefox discovery fails.

## Observability at release time
- [ ] `flashbrowse stats --json` shows a healthy error rate (< 1%)
- [ ] The soak report shows no latency drift (the median of the per-tool
      drift ratios within ~1.2x; the report also keeps the global last-tenth
      p50 ratio) and no orphan browsers at exit

## About signing (why it is optional, not required)

**OS-specific binaries are unavoidable** - a Rust binary is compiled per target
triple, exactly like `ripgrep`, `fd` or `bat`. We ship 5: linux x86_64/aarch64,
macOS arm64/x64, Windows x86_64. There is no universal binary for Linux or
Windows.

**Notarization is NOT required for our install path.** macOS Gatekeeper only
blocks files that carry the `com.apple.quarantine` attribute, and that
attribute is set by *browsers* (and some GUI downloaders) - not by `curl`, not
by `npm`, not by `cargo install`. So:

| how the user gets it | quarantine? | result |
|---|---|---|
| `curl ... \| sh` (our `install.sh`) | no | runs, no signing needed |
| `cargo install --git ... flashbrowse-cli` | no | compiles locally, no signing needed |
| `npm i -g flashbrowse` (not published yet) | no | would run, no signing needed |
| `brew install flashbrowse` (not published yet) | removed by Homebrew | would run |
| downloaded the `.tar.gz` in a browser and extracted it | **yes** | Gatekeeper blocks it → see below |

For the last case the installer already removes the attribute from the binary
it just installed (`xattr -dr com.apple.quarantine`), so even a
browser-downloaded tarball works after running `install.sh`. The manual
equivalent for users who copy the binary by hand:

```sh
xattr -dr com.apple.quarantine /usr/local/bin/flashbrowse
```

**Windows:** SmartScreen shows a warning for unsigned `.exe` files but
does not block them ("More info → Run anyway"). `install.ps1` calls
`Unblock-File`, which clears the "downloaded from the internet" flag, so the
warning does not appear for installer users. Code signing with an EV
certificate is optional polish (and costs ~$200/yr).

**Optional polish (when there is budget):**
- [ ] Apple Developer cert as a `MACOS_CERT_P12` secret → `codesign --sign
      "Developer ID Application"` → `xcrun notarytool submit --wait` →
      `xcrun stapler staple` in `release.yml` before packaging. Only needed
      if you want a signed, notarized macOS binary (e.g. for a `.pkg`/`.dmg`).
- [ ] Windows code signing (`signtool`) with an EV cert.
- [ ] Publish to npm (`npm i -g flashbrowse`) and Homebrew for the smoothest
      upgrade path - neither needs notarization.

## Limitations (ship honest)
- Stealth: defeats naive bot checks only. Not undetectable against Canvas/Audio/fingerprinting.
- MCP `browser_open` is URL-allowlisted (`http/https/data/about`) by design.
- `select` matches visible text or value; virtualized/complex widgets may need `press_key` fallback.
- Markdown extraction is lightweight (not full Readability). It keeps the
  emphasis, the rules, the quotes, the ordered list numbering, the tables, the
  images with their alt text, the ruby and the form labels, but it is not a
  readability score and it does not reorder the page for a reader.
- The MCP server is deliberately **serial** (one tool call at a time). It is
  not built for concurrent agents sharing one server; give each agent its
  own `flashbrowse mcp` process.
- Real-network navigation can fail (proxy, captive portal, bot wall). These
  surface as explicit errors, never as a silently truncated tree.
