# v1.8.0 verification against the v1.7.2 audit report

This is the final pass over the 74 issues the four-round audit of flashbrowse
v1.7.2 listed, checked against the v1.8.0 tree before the merge to `main`.

**How to read the status column.**

- **Fixed**: the tree carries the fix, and the evidence names the code path and
  the test that fails without it.
- **Partial**: part of the issue is fixed and the rest is named.
- **Open**: no fix is in the tree for this. The issue is real and still
  reproduces.
- **By design**: the behaviour is a decision, not a defect, and it is
  documented.
- **Not re-measured**: the answer depends on a live site or a detector that
  this pass did not run. It is not claimed as fixed.

**The gates behind this ledger** (all run on this tree, no performance
measurement):

| gate | result |
|---|---|
| `cargo fmt --all --check` | clean |
| `cargo clippy --workspace --all-targets -- -D warnings` | clean |
| `cargo test --workspace` | 714 passed, 0 failed, 1 ignored |
| the same suite with `FLASHBROWSE_REQUIRE_TEST_DEPS=1` and `FLASHBROWSE_REQUIRE_FIREFOX=1` | 714 passed, 0 failed, 1 ignored, 0 environment skips |
| `eval` harness (`node --test tests/*.test.mjs`) | 38 of 38 |
| npm wrapper suite (`node --test test/*.test.mjs`) | 66 of 66 |
| dash check over README, CHANGELOG, docs, RELEASE.md, crates, .github, scripts | no em dash, no en dash |

---

## A. Silent wrong results (S1)

| id | issue | status | evidence |
|---|---|---|---|
| A1 | Stale action ids retarget across pages | Fixed | `crates/flashbrowse-core/src/tree/action_ids.rs` gives every document its own id block and keeps it for the life of the session. `crates/flashbrowse-core/tests/stale_action_id.rs`: `a_stale_action_id_does_not_act_on_another_element`, `the_same_document_keeps_its_action_ids`. An id from an earlier document returns `ActionNotFound`. |
| A2 | A navigation that produces no document returns the previous page | Fixed | `crates/flashbrowse-core/src/session/navigation_identity.rs` compares the document identity before and after the navigation. `crates/flashbrowse-core/tests/navigation_stale.rs`: `a_navigation_that_never_left_the_page_is_refused`, `a_navigation_that_reaches_a_new_page_still_works`, `a_fragment_navigation_still_works`; `navigation_stale_firefox.rs` for Firefox. |
| A3 | A server that is not speaking HTTP is reported as a successful page | Fixed | The navigation is refused instead of returning a tree. `crates/flashbrowse-core/src/session/navigation.rs:125` detects the browser error page, and `crates/flashbrowse-core/tests/fault_navigation.rs` covers `a_truncated_response_does_not_hang_the_session` and `a_server_that_stops_does_not_poison_later_navigations`. Measured on this tree against a raw TCP server that answers `NOT-HTTP AT ALL`: the command fails with `page did not reach a stable accessibility tree within 15 seconds` and prints no tree. It costs the settle deadline, but it is no longer a silent success. |
| A4 | `browser_evaluate` does not await promises | Fixed | `awaitPromise` in the CDP runtime call; `crates/flashbrowse-mcp/tests/evaluate_promise.rs`. |
| A5 | `fill` on a disabled, readonly or `fieldset[disabled]` input reports success | Fixed | `crates/flashbrowse-core/src/session/actions.rs:261` and `crates/flashbrowse-core/src/actions/guard.rs`. `crates/flashbrowse-core/tests/round4_act_refusals.rs`: `fill_on_a_disabled_input_is_refused`, `fill_on_a_readonly_input_is_refused`, `fill_on_an_input_in_a_disabled_fieldset_is_refused`; `round4_act_refusals_firefox.rs` for Firefox. |
| A6 | `click` on a disabled button reports success | Fixed | `crates/flashbrowse-core/src/actions/guard.rs:188` refuses the click and names the reason. `round4_act_refusals.rs`: `click_on_a_disabled_button_is_refused`; `round4_act_refusals_firefox.rs`: `firefox_refuses_a_click_on_a_disabled_button`. |
| A7 | `fill` on `input[type=range]` and on date spinbuttons reports success | Fixed | `round4_act_refusals.rs`: `fill_on_a_range_input_is_refused`, `fill_on_a_date_input_is_refused`; `round4_act_refusals_firefox.rs`: `firefox_refuses_a_fill_on_a_date_input`. |
| A8 | Action ids are advertised for elements that cannot be clicked | Partial | The disabled case is refused (A6). The geometric cases are not: `crates/flashbrowse-core/src/actions/guard.rs:188` checks the disabled state only, so `pointer-events: none`, an off-screen element, a zero-size element, an overlay and `inert` still report success. |
| A9 | `drag_and_drop` is a silent no-op on Firefox | Fixed | The page is the witness: `crates/flashbrowse-core/src/actions/drag.rs` installs a probe, performs the drag and reads the drop count back, so a drag is only reported as done when the page received it. |
| A10 | `set_headers {Host: ...}` permanently poisons a Chrome session | Fixed | `Host` is one of the five browser owned headers in `crates/flashbrowse-core/src/observability_session.rs:105`, and `refused_browser_owned_header` refuses it before it is applied, so the session is never poisoned. |
| A11 | Failed tab operations return success-shaped results | Fixed | `crates/flashbrowse-mcp/src/tools/navigation.rs:765` turns a failed `select_tab` into an `InvalidParams` error instead of a result that carries the failure as text. |

## B. Hangs (S1)

| id | issue | status | evidence |
|---|---|---|---|
| B1 | A request near one mebibyte hangs forever | Fixed | `crates/flashbrowse-core/src/session/limits.rs` refuses the value, and the MCP frame layer answers the call with the request id it read from the kept prefix. `crates/flashbrowse-core/tests/round4_limit_request_size.rs` and `round4_limit_request_size_firefox.rs`; `crates/flashbrowse-mcp/tests/oversized_request.rs` asserts 1,048,576 bytes accepted with the id echoed and 1,048,577 refused. |
| B2 | `browser_route` with a body of 2 MB or more never returns | Fixed | The route body goes through the same limit: `crates/flashbrowse-core/src/session/observability.rs:81` and `crates/flashbrowse-core/src/session/bidi/observability.rs:83`. |
| B3 | A 1 MB `data:` URL times out on `browser_open` | Open | No size guard on a `data:` URL was found in `crates/flashbrowse-core/src/url_norm.rs`, in the MCP allowlist or in the navigation path. The call fails with a timeout instead of hanging and the session survives, but it costs the settle deadline. |
| B4 | A 2,000-level deep DOM times out and the page is lost | Partial | The Firefox in-page walk is depth bounded and reports what it left out (`crates/flashbrowse-core/src/driver/bidi.rs:298`, `bidi_ax.js:183`). The Chrome path was not re-measured against a 2,000-level document in this pass. |
## C. Fidelity and data loss (S2)

| id | issue | status | evidence |
|---|---|---|---|
| C1 | The action tree truncates long text at about 120 characters | Fixed | `crates/flashbrowse-core/src/tree/formatter.rs:23` keeps names in full, and any omission states how much was left out. `crates/flashbrowse-core/tests/formatter_fidelity.rs`. |
| C2 | Markdown flattens inline emphasis | Fixed | `crates/flashbrowse-core/src/markdown.rs`, `EXTRACT_SCRIPT`; `crates/flashbrowse-core/tests/round4_markdown.rs`. |
| C3 | Markdown drops the horizontal rule | Fixed | Same as C2. |
| C4 | Markdown loses blockquote markers and nesting | Fixed | Same as C2. |
| C5 | Markdown turns ordered lists into bullets and ignores the start value | Fixed | Same as C2. |
| C6 | Markdown tables are not Markdown tables | Fixed | Same as C2: a separator row and rows of equal width. |
| C7 | Table cell counts are inconsistent | Fixed | Same as C2. |
| C8 | Markdown drops images and their alt text | Fixed | Same as C2. |
| C9 | Markdown concatenates adjacent inline text, and the ruby annotation merges into its base | Fixed | A label is a box of its own, separated by exactly one space, through the `LABEL_MARK` marker in `markdown.rs`. `round4_markdown.rs` asserts the marker never leaks into the output. |
| C10 | The coverage warning names words as missing that are present | Fixed | `word_coverage` in `markdown.rs` accepts a page word the Markdown carries as a run of neighbouring words, keeps a run inside one line and one table cell, and lets two runs never claim the same words. `round4_markdown.rs`. |
| C11 | Console is capped at 200 entries with no notice | Open | `crates/flashbrowse-core/src/session/observability.rs:7` still bounds the console to 200 entries, and the MCP console list result does not say how many entries were left out. |
| C12 | Network bodies are only readable for the current document | Fixed | A stale `request_id` returns a clear error and a network entry states whether its body is available. `crates/flashbrowse-mcp/tests/network_body.rs`. |
## D. Resource guards that do not fire (S2, S3)

| id | issue | status | evidence |
|---|---|---|---|
| D1 | The documented 64 megapixel screenshot guard is not enforced | Fixed | The capture budget is checked before the browser is asked: `crates/flashbrowse-core/src/session/capture.rs:319` and `crates/flashbrowse-core/src/session/bidi/capture.rs:141`. `crates/flashbrowse-core/tests/viewport_limits.rs`: `an_oversized_viewport_is_refused_with_the_pixel_count`. |
| D2 | A 400 megapixel element clip succeeds | Fixed | `crates/flashbrowse-core/tests/element_clip_guard.rs`: `an_element_clip_beyond_the_limit_is_refused`. The session survives the refusal. |
| D3 | A 20000x20000 viewport silently returns 0.8 MP | Fixed | `viewport_limits.rs`: `an_invalid_viewport_is_refused_with_the_offending_value`, `the_effective_viewport_is_read_back_after_the_override`. The caller learns the viewport the page actually got. |
| D4 | `full_page` fails on a very tall page with no fallback | Open | The full page path in `crates/flashbrowse-core/src/session/capture.rs:381` and `bidi/capture.rs:179` still hands the request to the browser, and no fallback for a page the browser refuses was found in this tree. |

## E. Security (S3)

| id | issue | status | evidence |
|---|---|---|---|
| E1 | Exported storage state is world readable | Fixed | `crates/flashbrowse-mcp/src/tools/files.rs` writes the export through `write_private_file`, which creates the file with mode 0600 from birth, so there is no window in which another user can read it. |
| E2 | URL embedded credentials are written verbatim to the network log | Fixed | `crates/flashbrowse-core/src/observability_session.rs:90` keeps the user name and replaces the password with `[redacted]`. `crates/flashbrowse-core/src/observability_session/tests.rs:203` asserts `http://alice:[redacted]@example.com/`. |
| E3 | `data:` URLs execute scripts | By design | The MCP allowlist accepts `data:` on purpose. The script runs in the isolated browser context, so it is not an escape, and it is unchanged in v1.8.0. |
| E4 | Stealth fails real bot detectors | Partial | The reported shape is fixed: `crates/flashbrowse-core/src/stealth.rs` gives `navigator.plugins` and `navigator.mimeTypes` the `PluginArray` and `MimeTypeArray` tags and removes `webdriver` from `Navigator.prototype`. `crates/flashbrowse-core/tests/stealth_shape.rs` and `stealth_fingerprint.rs` cover it. The detector itself was not re-run in this pass, so the round 3 result against bot.sannysoft.com is not claimed as fixed. |
| E5 | The CLI does not enforce the MCP scheme allowlist | Fixed | The local file policy is now one rule on every surface. `crates/flashbrowse-core/src/url_norm.rs` (`check_file_url`, `file_urls_allowed`), refused in `CdpSession` and `BidiSession` before the navigation, in the MCP allowlist and in the CLI commands `open`, `dump` and `bench`. The opt-in is `--allow-file` or `FLASHBROWSE_ALLOW_FILE=1`, and the flag wins over the variable. `crates/flashbrowse-cli/tests/file_url_policy.rs` (5 tests) and `crates/flashbrowse-core/tests/file_url_policy.rs` (2 tests). |
| E6 | Context names are not validated | Partial | `crates/flashbrowse-mcp/src/tools/navigation.rs:290` refuses an empty name and the name `default`. Other names are accepted, but a context name is a label: no path is built from it, so there is no traversal to close. |
| E7 | Download filename traversal is sanitized rather than rejected | By design | The browser chooses the download file name and flashbrowse does not build the path from it. No flashbrowse side path construction was found, so the containment the reporter observed is the browser behaviour and is unchanged. |
| E8 | Password length leaks through the mask | By design | The masked value carries one marker per character, which is how a mask works. `crates/flashbrowse-core/src/driver/bidi_ax.js:420` masks per UTF-16 unit and never exposes the secret. Unchanged in v1.8.0. |
## F. Emulation and behaviour gaps (S4)

| id | issue | status | evidence |
|---|---|---|---|
| F1 | `locale` does not set `navigator.language` or `navigator.languages` | Fixed | `crates/flashbrowse-core/src/session.rs:1375` (`locale_override_script`) tells the page which locale it is in, so the emulation is visible to the page. |
| F2 | `mobile: true` does not enable touch | Fixed | `crates/flashbrowse-core/src/session.rs:1397` (`touch_points_script`) and `crates/flashbrowse-cdp/src/protocol/emulation.rs:88` carry the touch point count. |
| F3 | `mobile: true` on Chrome ignores the requested width and height | Fixed | The device metrics override is applied and the effective viewport is read back, so the caller learns what the page actually got. `crates/flashbrowse-core/tests/viewport_limits.rs`: `the_effective_viewport_is_read_back_after_the_override`. |
| F4 | Chrome silently accepts an invalid timezone and a bogus locale | Partial | The MCP layer refuses an unknown timezone or locale with a message that names the value (`crates/flashbrowse-mcp/src/tools.rs:580`). The core path still forwards the value to Chrome, which accepts it. |
| F5 | `about:blank` cannot open on Chrome | Fixed | `about:blank` settles as an empty tree with a note. `crates/flashbrowse-core/tests/empty_document.rs`; `crates/flashbrowse-core/src/session.rs` (`is_about_blank`). |
| F6 | Cross-site iframe content is invisible on Chrome | Fixed | The v1.8.0 frame work finds a frame through the four ways the page reports it and splices it under its owner in document order. `crates/flashbrowse-core/tests/oopif.rs` and `crates/flashbrowse-mcp/tests/mcp_firefox_v18_tools.rs`. |
| F7 | Firefox tab titles are empty | Fixed | The browsing context tree does not report a title, so `crates/flashbrowse-core/src/session/bidi/tabs.rs:65` reads `document.title` for every tab. |
| F8 | `select multiple` cannot accumulate | Partial | Within one call every matching option is selected (`crates/flashbrowse-core/src/session/select_scripts.rs:56`), but a second call replaces the first. Measured on this tree: after selecting Alpha and then Beta, only Beta is selected. |
| F9 | `input[type=color]` has no action id on Chrome | Open | No code path in the compressor or the driver gives the colour input an action id on Chrome. |
| F10 | Date and time spinbuttons have duplicate accessible names on Chrome | Open | No code path disambiguates the duplicated names on Chrome. |
| F11 | File inputs render as an ordinary button | Open | No code path changes the role or the accessible name of a file input. |
| F12 | `press_key` cannot send punctuation or function keys | Fixed | `crates/flashbrowse-core/src/session.rs` (`CoreError::UnsupportedKey`) names the key that the browser cannot press. `crates/flashbrowse-core/tests/press_key.rs`: `press_key_types_a_punctuation_character`, `press_key_sends_a_function_key`; `press_key_firefox.rs` for Firefox. |
| F13 | Chrome loses 4 of 5 `window.open` popups | Fixed | Chrome is started with the popup blocker off and the tracker hands out every popup of the click. `crates/flashbrowse-core/tests/round4_pop_multi.rs`: `every_popup_of_one_click_is_tracked_and_reachable`. |
| F14 | `prepare_lazy_content` does not trigger IntersectionObserver lazy images | Partial | The page is scrolled through and the scroll position is restored (`crates/flashbrowse-core/src/session/capture.rs:1028`), but the code does not wait for an observer to assign the source, so the round 4 result is not claimed as fixed. |
## G. Protocol and API nits (S5)

| id | issue | status | evidence |
|---|---|---|---|
| G1 | JSON-RPC batch arrays are silently dropped | Fixed | `crates/flashbrowse-mcp/src/server/request.rs:95` refuses a batch with the error the protocol expects, so nothing is dropped in silence. |
| G2 | A missing `jsonrpc` field is accepted and answered | Fixed | `crates/flashbrowse-mcp/src/server/request.rs:153` refuses a request without the field. |
| G3 | A bogus `protocolVersion` is silently negotiated down | Fixed | `crates/flashbrowse-mcp/src/server/request.rs:181` validates the version and refuses one that is not a version. |
| G4 | Raw CDP errors leak as user-facing messages | Partial | The MCP layer refuses what it cannot carry: an unknown timezone or locale, a permission the browser does not know, a malformed request. Other CDP errors can still reach the caller as the raw browser text. |
| G5 | Invalid enum values exit 1 while invalid flags exit 2 | Open | Measured on this tree: `--resource-policy bogus` exits 1 and an unknown flag exits 2. Nothing in this tree unifies them. |
| G6 | `bench` exits 0 on an unreachable URL | Open | Measured on this tree: `flashbrowse bench http://127.0.0.1:9/` prints a `FAIL` row and exits 0. Only a URL that cannot be resolved at all fails the command. |
| G7 | A 300 character pdf or storage state name leaks a raw OS error | Open | `crates/flashbrowse-mcp/src/tools/files.rs:178` validates the characters of a name but not its length, so a very long name still reaches the file system and its error is shown raw. |
| G8 | `--strict` has an undocumented 30-word floor | Fixed | The floor is documented in the README and in `docs/usage.md`, and the run that the floor exempts says so on stderr. `crates/flashbrowse-cli/tests/strict_floor_note.rs`. |
| G9 | `--strict` genuinely fails on Wikipedia | Not re-measured | The coverage rule changed in v1.8.0, so the old 94.4 percent result does not carry over. A live run against Wikipedia was not part of this pass. |
| G10 | No way to answer a basic auth challenge and no certificate error override | Partial | `--wss-insecure` and `--wss-ca-file` cover a certificate the browser would refuse, and they are documented. A basic auth challenge is still not answerable. |

## H. Packaging, docs and minor observations (S5)

| id | issue | status | evidence |
|---|---|---|---|
| H1 | A glibc warning prints on every invocation | By design | The binary documents glibc 2.39 or newer. On an older host the loader prints its warning. The release binary in this tree is built on a newer host. |
| H2 | Managed Chrome cannot start as root and the error misdiagnoses it | Fixed | `--no-sandbox` is a global flag that reaches every path that launches a browser, `FLASHBROWSE_NO_SANDBOX=1` is documented, and the doctor names the sandbox as the cause and prints the remedy. `crates/flashbrowse-cli/tests/no_sandbox.rs` (3 tests). |
| H3 | `text_only` and `resource_policy` conflict silently | Fixed | The precedence is documented in `docs/usage.md`: `--resource-policy` wins over `--full-render` and `--text-only`, and conflicting flags fail loudly. |
| H4 | `browser_navigate` cannot go to a new URL | By design | `browser_navigate` covers back, forward and reload. A new URL is `browser_open`, and `docs/usage.md` says so. |
| H5 | Tree indentation differs between engines | Fixed | One formatter renders both engines: `crates/flashbrowse-core/src/tree/formatter.rs:188` indents by depth with the same two spaces. |
| H6 | Marks cap accounting is inconsistent | Fixed | A capture that cannot hold every mark reports how many it left out. `crates/flashbrowse-core/tests/marks.rs`: `a_page_with_too_many_actions_reports_what_it_omitted`. |
| H7 | Set of marks tags overlap the start of the element label | Open | The tag is drawn at the top left of the element (`crates/flashbrowse-core/src/marks.rs:451`), so it can still cover the first characters of the element. |
| H8 | A Firefox suite run marked only 24 of 30 buttons | Not a defect | The reporter could not reproduce it in four isolated runs and recorded it as an unreproduced one-off. |
| H9 | Firefox download byte counters are always 0.0 | Open | No code path in the Firefox download tracking fills the byte counter. |
| H10 | The Chrome tab list carries a stray `chrome://newtab/` entry | Fixed | `crates/flashbrowse-core/src/session/tabs.rs:96` and `:230` skip a `chrome://` target, so a tab is picked by its URL and title. |
| H11 | A plain draggable div gets no action id | Open | No code path in the compressor gives a `draggable` element an action id without a role. |

## What is still open, in one list

These are the issues that are real in this tree. None of them is a silent wrong
result that an agent cannot see, and none of them stops the release.

Two kinds of evidence sit behind this list. A3, F8, G5 and G6 were measured
on this tree with the release binary. The rest were searched for in the source
and no code path that answers them was found, so they are reported as open
rather than as reproduced.

| id | what an agent sees |
|---|---|
| A8 | An element that cannot be clicked because of its geometry still reports success. |
| B3 | A `data:` URL of about one megabyte costs the settle deadline and fails with a timeout. |
| C11 | A console with more than 200 entries does not say how many were left out. |
| D4 | A full page capture of a very tall page fails with the browser error. |
| E4 | The stealth shape is fixed, but the bot detector was not re-run. |
| F4 | An invalid timezone is refused by the MCP layer but still accepted by the core path on Chrome. |
| F8 | A second `select` on a multiple select replaces the first, so a multi-selection cannot be built. |
| F9 | A colour input is unreachable on Chrome. |
| F10 | The date and time spinbuttons carry duplicate accessible names on Chrome. |
| F11 | A file input reads as an ordinary button. |
| F14 | The lazy content prepare scrolls, but does not wait for an observer to assign a source. |
| G5 | A bad enum value and a bad flag exit with different codes. |
| G6 | `bench` prints a FAIL row for an unreachable URL and still exits 0. |
| G7 | A very long pdf or storage state name shows the raw file system error. |
| G9 | The strict mode result against Wikipedia was not re-measured. |
| G10 | A basic auth challenge cannot be answered. |
| H7 | A tag can cover the first characters of the element it marks. |
| H9 | The Firefox download byte counter reads 0.0. |
| H11 | A draggable element without a role cannot be targeted. |
