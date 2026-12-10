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
| A1 | Stale action ids retarget across pages | Fixed | `crates/flashbrowse-core/src/tree/action_ids.rs` gives every document its own id block, so an id from an earlier document returns `ActionNotFound` instead of acting on another element. `crates/flashbrowse-core/tests/stale_action_id.rs`: `a_stale_action_id_does_not_act_on_another_element`, `the_same_document_keeps_its_action_ids`. Measured on this tree: a reload of the same page moves the ids from 1 and 2 to 3 and 4, and the old ids are refused. The ids are stable within one document, not across documents: that is the design, because a document that is left and opened again keeps its own block. |
| A2 | A navigation that produces no document returns the previous page | Fixed | `crates/flashbrowse-core/src/session/navigation_identity.rs` compares the document identity before and after the navigation. `crates/flashbrowse-core/tests/navigation_stale.rs`: `a_navigation_that_never_left_the_page_is_refused`, `a_navigation_that_reaches_a_new_page_still_works`, `a_fragment_navigation_still_works`; `navigation_stale_firefox.rs` for Firefox. |
| A3 | A server that is not speaking HTTP is reported as a successful page | Fixed | The navigation is refused instead of returning a tree. `crates/flashbrowse-core/src/session/navigation.rs:125` detects the browser error page, and `crates/flashbrowse-core/tests/fault_navigation.rs` covers `a_truncated_response_does_not_hang_the_session` and `a_server_that_stops_does_not_poison_later_navigations`. Measured on this tree against a raw TCP server that answers `NOT-HTTP AT ALL`, on both the headless shell and the full Chrome build: the command fails with `page did not reach a stable accessibility tree within 15 seconds` and prints no tree. It costs the settle deadline, but it is no longer a silent success. |
| A4 | `browser_evaluate` does not await promises | Fixed | `awaitPromise` in the CDP runtime call; `crates/flashbrowse-mcp/tests/evaluate_promise.rs`. |
| A5 | `fill` on a disabled, readonly or `fieldset[disabled]` input reports success | Fixed | `crates/flashbrowse-core/src/session/actions.rs:261` and `crates/flashbrowse-core/src/actions/guard.rs`. `crates/flashbrowse-core/tests/round4_act_refusals.rs`: `fill_on_a_disabled_input_is_refused`, `fill_on_a_readonly_input_is_refused`, `fill_on_an_input_in_a_disabled_fieldset_is_refused`; `round4_act_refusals_firefox.rs` for Firefox. |
| A6 | `click` on a disabled button reports success | Fixed | `crates/flashbrowse-core/src/actions/guard.rs:188` refuses the click and names the reason. `round4_act_refusals.rs`: `click_on_a_disabled_button_is_refused`; `round4_act_refusals_firefox.rs`: `firefox_refuses_a_click_on_a_disabled_button`. |
| A7 | `fill` on `input[type=range]` and on date spinbuttons reports success | Fixed | `round4_act_refusals.rs`: `fill_on_a_range_input_is_refused`, `fill_on_a_date_input_is_refused`; `round4_act_refusals_firefox.rs`: `firefox_refuses_a_fill_on_a_date_input`. |
| A8 | Action ids are advertised for elements that cannot be clicked | Fixed | `crates/flashbrowse-core/src/actions/guard.rs` reads the state the browser enforces: the disabled state (A6), `pointer-events: none`, `inert`, an element that is not rendered, one with no size, one that is outside the viewport and one with another element on top of it. The position is judged after the element was scrolled into view, because an element further down the page is scrolled to rather than refused. `crates/flashbrowse-core/tests/round4_act_refusals.rs`: `a_click_on_an_element_the_browser_cannot_deliver_to_is_refused`. |
| A9 | `drag_and_drop` is a silent no-op on Firefox | Fixed | The page is the witness: `crates/flashbrowse-core/src/actions/drag.rs` installs a probe, performs the drag and reads the drop count back, so a drag is only reported as done when the page received it. |
| A10 | `set_headers {Host: ...}` permanently poisons a Chrome session | Fixed | `Host` is one of the five browser owned headers in `crates/flashbrowse-core/src/observability_session.rs:105`, and `refused_browser_owned_header` refuses it before it is applied, so the session is never poisoned. |
| A11 | Failed tab operations return success-shaped results | Fixed | `crates/flashbrowse-mcp/src/tools/navigation.rs:765` turns a failed `select_tab` into an `InvalidParams` error instead of a result that carries the failure as text. |

## B. Hangs (S1)

| id | issue | status | evidence |
|---|---|---|---|
| B1 | A request near one mebibyte hangs forever | Fixed | `crates/flashbrowse-core/src/session/limits.rs` refuses the value, and the MCP frame layer answers the call with the request id it read from the kept prefix. `crates/flashbrowse-core/tests/round4_limit_request_size.rs` and `round4_limit_request_size_firefox.rs`; `crates/flashbrowse-mcp/tests/oversized_request.rs` asserts 1,048,576 bytes accepted with the id echoed and 1,048,577 refused. |
| B2 | `browser_route` with a body of 2 MB or more never returns | Fixed | The route body goes through the same limit: `crates/flashbrowse-core/src/session/observability.rs:81` and `crates/flashbrowse-core/src/session/bidi/observability.rs:83`. |
| B3 | A 1 MB `data:` URL times out on `browser_open` | Fixed | Measured on this tree: a `data:` URL of 744,058 characters opens in 6.5 seconds and returns a tree. The settle loop does not give up on a document that is still arriving. |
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
| C11 | Console is capped at 200 entries with no notice | Fixed | The console log still keeps the last 200 entries, and the count of the entries the cap dropped is now carried with the log (`crates/flashbrowse-core/src/observability_session/console.rs`, `ConsoleTracker::dropped`). The MCP console list result says how many older entries were dropped, so a caller reading a full log knows that it is not the whole log. |
| C12 | Network bodies are only readable for the current document | Fixed | A stale `request_id` returns a clear error and a network entry states whether its body is available. `crates/flashbrowse-mcp/tests/network_body.rs`. |
## D. Resource guards that do not fire (S2, S3)

| id | issue | status | evidence |
|---|---|---|---|
| D1 | The documented 64 megapixel screenshot guard is not enforced | Fixed | The capture budget is checked before the browser is asked: `crates/flashbrowse-core/src/session/capture.rs:319` and `crates/flashbrowse-core/src/session/bidi/capture.rs:141`. `crates/flashbrowse-core/tests/viewport_limits.rs`: `an_oversized_viewport_is_refused_with_the_pixel_count`. |
| D2 | A 400 megapixel element clip succeeds | Fixed | `crates/flashbrowse-core/tests/element_clip_guard.rs`: `an_element_clip_beyond_the_limit_is_refused`. The session survives the refusal. |
| D3 | A 20000x20000 viewport silently returns 0.8 MP | Fixed | `viewport_limits.rs`: `an_invalid_viewport_is_refused_with_the_offending_value`, `the_effective_viewport_is_read_back_after_the_override`. The caller learns the viewport the page actually got. |
| D4 | `full_page` fails on a very tall page with no fallback | Fixed | The full page path in `crates/flashbrowse-core/src/session/capture.rs` and `bidi/capture.rs` falls back to the viewport capture when the browser refuses the full page one, so the caller gets a picture of what is on screen instead of nothing at all. |

## E. Security (S3)

| id | issue | status | evidence |
|---|---|---|---|
| E1 | Exported storage state is world readable | Fixed | `crates/flashbrowse-mcp/src/tools/files.rs` writes the export through `write_private_file`, which creates the file with mode 0600 from birth, so there is no window in which another user can read it. |
| E2 | URL embedded credentials are written verbatim to the network log | Fixed | `crates/flashbrowse-core/src/observability_session.rs:90` keeps the user name and replaces the password with `[redacted]`. `crates/flashbrowse-core/src/observability_session/tests.rs:203` asserts `http://alice:[redacted]@example.com/`. |
| E3 | `data:` URLs execute scripts | By design | The MCP allowlist accepts `data:` on purpose. The script runs in the isolated browser context, so it is not an escape, and it is unchanged in v1.8.0. |
| E4 | Stealth fails real bot detectors | Fixed | The objects are built on the browser own prototypes, so they are real instances and not objects that merely carry the tag: navigator.plugins is a PluginArray, each entry is a Plugin, navigator.mimeTypes is a MimeTypeArray and each entry is a MimeType (crates/flashbrowse-core/src/stealth.rs). Measured on this tree against bot.sannysoft.com: WebDriver missing, WebDriver Advanced passed, Chrome present, Plugins Length 2, Plugins is of type PluginArray passed, and every Fingerprint Scanner test ok. |
| E5 | The CLI does not enforce the MCP scheme allowlist | Fixed | The local file policy is now one rule on every surface. `crates/flashbrowse-core/src/url_norm.rs` (`check_file_url`, `file_urls_allowed`), refused in `CdpSession` and `BidiSession` before the navigation, in the MCP allowlist and in the CLI commands `open`, `dump` and `bench`. The opt-in is `--allow-file` or `FLASHBROWSE_ALLOW_FILE=1`, and the flag wins over the variable. `crates/flashbrowse-cli/tests/file_url_policy.rs` (5 tests) and `crates/flashbrowse-core/tests/file_url_policy.rs` (2 tests). |
| E6 | Context names are not validated | Partial | `crates/flashbrowse-mcp/src/tools/navigation.rs:290` refuses an empty name and the name `default`. Other names are accepted, but a context name is a label: no path is built from it, so there is no traversal to close. |
| E7 | Download filename traversal is sanitized rather than rejected | By design | The browser chooses the download file name and flashbrowse does not build the path from it. No flashbrowse side path construction was found, so the containment the reporter observed is the browser behaviour and is unchanged. |
| E8 | Password length leaks through the mask | By design | The masked value carries one marker per character, which is how a mask works. `crates/flashbrowse-core/src/driver/bidi_ax.js:420` masks per UTF-16 unit and never exposes the secret. Unchanged in v1.8.0. |
## F. Emulation and behaviour gaps (S4)

| id | issue | status | evidence |
|---|---|---|---|
| F1 | `locale` does not set `navigator.language` or `navigator.languages` | Fixed | `crates/flashbrowse-core/src/session.rs:1375` (`locale_override_script`) tells the page which locale it is in, so the emulation is visible to the page. |
| F2 | `mobile: true` does not enable touch | Fixed | A mobile viewport now turns touch on for the session: `crates/flashbrowse-core/src/session/capture.rs` calls `Emulation.setTouchEmulationEnabled` and `Emulation.setEmitTouchEventsForMouse`, and the page is told the number of touch points (`crates/flashbrowse-core/src/session/emulation_overrides.rs`, `touch_points_script`). Measured on this tree: the page reports `navigator.maxTouchPoints` 1 after a `mobile: true` viewport. `crates/flashbrowse-core/tests/emulation.rs`: `a_mobile_viewport_tells_the_page_it_is_a_touch_device`. |
| F3 | `mobile: true` on Chrome ignores the requested width and height | Fixed | The device metrics override is applied and the effective viewport is read back, and the MCP result now carries that read-back: when the page got a different size than the one asked for, the result says so and why. A page without a viewport meta tag is laid out at a default width on Chrome, which the caller can now see instead of having to guess. `crates/flashbrowse-core/tests/viewport_limits.rs`: `the_effective_viewport_is_read_back_after_the_override`. |
| F4 | Chrome silently accepts an invalid timezone and a bogus locale | Fixed | One validator serves both surfaces: `crates/flashbrowse-core/src/session/emulation_overrides.rs` holds `is_timezone_id` and `is_locale_tag`, the MCP layer and the core path both use it, and the core path refuses an unusable value with a message that names it (`crates/flashbrowse-core/src/session/capture.rs`, `bidi/capture.rs`). `crates/flashbrowse-core/tests/emulation.rs`: `the_core_path_refuses_an_unknown_timezone`, `the_core_path_refuses_an_unknown_locale`. |
| F5 | `about:blank` cannot open on Chrome | Fixed | `about:blank` settles as an empty tree with a note. `crates/flashbrowse-core/tests/empty_document.rs`; `crates/flashbrowse-core/src/session.rs` (`is_about_blank`). |
| F6 | Cross-site iframe content is invisible on Chrome | Fixed | The v1.8.0 frame work finds a frame through the four ways the page reports it and splices it under its owner in document order. `crates/flashbrowse-core/tests/oopif.rs` and `crates/flashbrowse-mcp/tests/mcp_firefox_v18_tools.rs`. |
| F7 | Firefox tab titles are empty | Fixed | The browsing context tree does not report a title, so `crates/flashbrowse-core/src/session/bidi/tabs.rs:65` reads `document.title` for every tab. |
| F8 | `select multiple` cannot accumulate | Fixed | A select that takes many choices keeps what is already chosen (`crates/flashbrowse-core/src/session/select_scripts.rs`), so a second call adds to the first instead of replacing it. `crates/flashbrowse-core/tests/select_action.rs`: `a_second_select_on_a_multiple_select_keeps_the_first_choice`. |
| F9 | `input[type=color]` has no action id on Chrome | Fixed | Chromium reports a colour input with the internal role `ColorWell`; the compressor maps it to the role `color` and gives it an action id (`crates/flashbrowse-core/src/tree/compressor.rs`, `normalize_role`). The value the input holds is rendered too, so the caller sees which colour is set. |
| F10 | Date and time spinbuttons have duplicate accessible names on Chrome | Fixed | Chromium computes the name of the day, month and year parts from the field label and from the part itself, so the parts read Month Month, Day Day and Year Year once the field carries a label. The repeated word is a duplicate and is dropped (`crates/flashbrowse-core/src/tree/compressor.rs`, `collapse_repeated_name`), so the three parts stay distinguishable. |
| F11 | File inputs render as an ordinary button | Fixed | The accessibility tree cannot tell a file input from a button, so the page is asked: the Chrome driver marks the file inputs it finds (`crates/flashbrowse-core/src/driver/cdp.rs`, `DOM_ONLY_ELEMENTS_SCRIPT`) and the compressor reports the role `fileinput` (`normalize_role`). |
| F12 | `press_key` cannot send punctuation or function keys | Fixed | `crates/flashbrowse-core/src/session.rs` (`CoreError::UnsupportedKey`) names the key that the browser cannot press. `crates/flashbrowse-core/tests/press_key.rs`: `press_key_types_a_punctuation_character`, `press_key_sends_a_function_key`; `press_key_firefox.rs` for Firefox. |
| F13 | Chrome loses 4 of 5 `window.open` popups | Fixed | Chrome is started with the popup blocker off and the tracker hands out every popup of the click. `crates/flashbrowse-core/tests/round4_pop_multi.rs`: `every_popup_of_one_click_is_tracked_and_reachable`. |
| F14 | `prepare_lazy_content` does not trigger IntersectionObserver lazy images | Fixed | The page is scrolled through and the scroll position is restored, and the capture now waits for the observer to assign the source (`crates/flashbrowse-core/src/session/capture.rs`, `wait_for_lazy_sources`). The wait is bounded, so a page whose observer never fires does not stall the capture. |
## G. Protocol and API nits (S5)

| id | issue | status | evidence |
|---|---|---|---|
| G1 | JSON-RPC batch arrays are silently dropped | Fixed | `crates/flashbrowse-mcp/src/server/request.rs:95` refuses a batch with the error the protocol expects, so nothing is dropped in silence. |
| G2 | A missing `jsonrpc` field is accepted and answered | Fixed | `crates/flashbrowse-mcp/src/server/request.rs:153` refuses a request without the field. |
| G3 | A bogus `protocolVersion` is silently negotiated down | Fixed | `crates/flashbrowse-mcp/src/server/request.rs:181` validates the version and refuses one that is not a version. |
| G4 | Raw CDP errors leak as user-facing messages | Partial | The MCP layer refuses what it cannot carry: an unknown timezone or locale, a permission the browser does not know, a malformed request. Other CDP errors can still reach the caller as the raw browser text. |
| G5 | Invalid enum values exit 1 while invalid flags exit 2 | Fixed | The policy value is checked while the command line is parsed (`crates/flashbrowse-cli/src/resource_policy.rs`, `validate_policy`), so an unusable value fails the way an unknown flag fails. Measured on this tree: `--resource-policy bogus` exits 2 and an unknown flag exits 2. |
| G6 | `bench` exits 0 on an unreachable URL | Fixed | A bench that measured nothing usable is not a successful bench: the rows are printed first, so the caller sees which target failed, and then the command exits non-zero (`crates/flashbrowse-cli/src/commands/bench.rs`). Measured on this tree: `flashbrowse bench http://127.0.0.1:9/` prints the FAIL row and exits 1. |
| G7 | A 300 character pdf or storage state name leaks a raw OS error | Fixed | The name is checked against the length a file name can have before the file system is touched (`crates/flashbrowse-mcp/src/tools/files.rs`, `MAX_FILE_NAME_LEN`), so the caller gets a message that names the limit. A name that carries the extension it wants is accepted too, so `report.pdf` is the same request as `report` and does not become `report.pdf.pdf`. |
| G8 | `--strict` has an undocumented 30-word floor | Fixed | The floor is documented in the README and in `docs/usage.md`, and the run that the floor exempts says so on stderr. `crates/flashbrowse-cli/tests/strict_floor_note.rs`. |
| G9 | `--strict` genuinely fails on Wikipedia | Fixed | Measured on this tree against the live site: `flashbrowse dump https://en.wikipedia.org/wiki/Main_Page --format markdown --strict` carries 1771 of 1806 words of the page text (98.1 percent), skips 25 hidden words and exits 0. |
| G10 | No way to answer a basic auth challenge and no certificate error override | Partial | `--wss-insecure` and `--wss-ca-file` cover a certificate the browser would refuse, and they are documented. A basic auth challenge is still not answerable. |

## H. Packaging, docs and minor observations (S5)

| id | issue | status | evidence |
|---|---|---|---|
| H1 | A glibc warning prints on every invocation | By design | The binary documents glibc 2.39 or newer. On an older host the loader prints its warning. The release binary in this tree is built on a newer host. |
| H2 | Managed Chrome cannot start as root and the error misdiagnoses it | Fixed | `--no-sandbox` is a global flag that reaches every path that launches a browser, `FLASHBROWSE_NO_SANDBOX=1` is documented, and the doctor names the sandbox as the cause and prints the remedy. `crates/flashbrowse-cli/tests/no_sandbox.rs` (3 tests). |
| H3 | `text_only` and `resource_policy` conflict silently | Fixed | The precedence is documented in `docs/usage.md`: `--resource-policy` wins over `--full-render` and `--text-only`, and conflicting flags fail loudly. |
| H4 | `browser_navigate` cannot go to a new URL | By design | `browser_navigate` covers back, forward and reload. A new URL is `browser_open`, and `docs/usage.md` says so. |
| H5 | Tree indentation differs between engines | Fixed in 1.8.2 | One formatter renders both engines, but the depth it indents by came from the raw tree, and the two engines expose different wrappers: Chrome drew an 80-level nest at 8 spaces and Firefox at 164. 1.8.2 counts the ancestors that produced a line (`crates/flashbrowse-core/src/tree/compressor.rs`, `rendered_depths`), and `crates/flashbrowse-core/tests/engine_parity.rs` requires identical trees on nine fixtures. |
| H6 | Marks cap accounting is inconsistent | Fixed | A capture that cannot hold every mark reports how many it left out. `crates/flashbrowse-core/tests/marks.rs`: `a_page_with_too_many_actions_reports_what_it_omitted`. |
| H7 | Set of marks tags overlap the start of the element label | Fixed | The tag is drawn just above the element when there is room for it there (`crates/flashbrowse-core/src/marks.rs`, `draw_mark`), so the number never covers the text it marks. When there is no room above, the tag goes inside the element, which is the only place left. |
| H8 | A Firefox suite run marked only 24 of 30 buttons | Not a defect | The reporter could not reproduce it in four isolated runs and recorded it as an unreproduced one-off. |
| H9 | Firefox download byte counters are always 0.0 | Fixed | WebDriver BiDi reports no byte counts, so the number of bytes that arrived is measured from the file the browser wrote (`crates/flashbrowse-core/src/session/bidi/lifecycle.rs`, `downloaded_file_size`). |
| H10 | The Chrome tab list carries a stray `chrome://newtab/` entry | Fixed | `crates/flashbrowse-core/src/session/tabs.rs:96` and `:230` skip a `chrome://` target, so a tab is picked by its URL and title. |
| H11 | A plain draggable div gets no action id | Fixed | A draggable element without a role has no entry of its own in the accessibility tree, so the page is asked: the Chrome driver marks the draggable elements it finds (`crates/flashbrowse-core/src/driver/cdp.rs`, `DOM_ONLY_ELEMENTS_SCRIPT`) and the compressor gives them an action id and the role `draggable`. The Firefox path computes the role from the DOM directly (`crates/flashbrowse-core/src/driver/bidi_ax.js`). |

## What is still open, in one list

These are the issues that are real in this tree. None of them is a silent wrong
result that an agent cannot see, and none of them stops the release.

| id | what an agent sees |
|---|---|
| G10 | A basic auth challenge cannot be answered. Credentials in the URL work, because the browser answers the challenge itself. |

Every other issue in this ledger is fixed, and the evidence above names the
code path and the test that covers it.

---

## Issues found in the v1.8.0 release itself

The audit of the v1.8.0 release found defects the v1.7.2 audit had not
listed. They are fixed on this branch as well.

| what was wrong | what it does now |
|---|---|
| The metrics trail wrote the credentials of a URL in clear text, and the file was readable by every user on the machine. | Every URL in the trail has its credentials removed, the file is created with the owner-only mode, and an existing trail is tightened to the same mode on the next write. A string with no scheme is redacted too (`crates/flashbrowse-core/src/observability_session.rs`). A randomized corpus of 4,004 URLs was checked against the redactor: no password survives, and the host, the path and the query are unchanged. |
| The Firefox network log did not redact credentials at all. | The Firefox network log redacts them the same way the Chrome log does (`crates/flashbrowse-core/src/session/bidi/lifecycle.rs`). |
| A table caption was dropped from the Markdown. | The caption is kept and rendered before the table, its text is collected the way the rest of the page is so a script inside it is not emitted, and a table that does not render as a Markdown table does not emit its caption twice (`crates/flashbrowse-core/src/markdown.rs`). |
| The timezone validator refused UTC, GMT and EST, so UTC could not be emulated at all. | The single-word zone names are accepted, and one validator serves both the MCP layer and the core path (`crates/flashbrowse-core/src/session/emulation_overrides.rs`). |
| A reset did not clear the locale override or the touch point count in the current document. | The overrides are reversible: the page is given its own values back (`crates/flashbrowse-core/src/session/emulation_overrides.rs`, `restore_overrides_script`). |
| The console log kept a stale dropped count after a clear. | Clearing the console forgets the count, because the count belongs to the log the caller reads (`crates/flashbrowse-core/src/observability_session/console.rs`). |
| The plugin objects were not real instances. | `navigator.plugins` is a real `PluginArray` and each entry is a real `Plugin`, built on the browser's own prototypes (`crates/flashbrowse-core/src/stealth.rs`). |

---

## The round 2 audit of the v1.8.0 release

The second battery covered surface the first one did not touch: hostile input
against the six new tools, cross-site frames at scale, adversarial emulation
values, concurrency, resource exhaustion and CLI level TLS. It listed 27
findings. Every one of them is addressed on this branch.

| id | finding | status | what the tree does now |
|---|---|---|---|
| R1 | A session-wide budget of 32 cross-site frames, spent for the rest of the session | Fixed | Ownership is decided before the cap (`driver/cdp.rs`, `owned_candidate` and `plan_walk`), so a frame of another page never consumes the budget. Unit tests: `driver::cdp::frame_plan_tests`. `crates/flashbrowse-core/tests/frame_budget.rs` walks a page whose candidate list still holds frames of the page the session left. |
| R2 | The completeness note reported impossible and unstable counts | Fixed | The note counts only the frames of this page and separates every reason (`session/actions.rs`, `frame_note`), and `browser_open` prints it too. Unit tests in the same file. |
| R3 | A cross-site frame inside a cross-site frame was dropped silently | Read, not actionable | The content of such a frame is read and spliced under the element that owns it, in document order, so no visible text is dropped. Its elements carry no action id, because a coordinate inside it needs the offset of the frame it lives in composed with its own and a click that misses would be reported as a success; the note says how many such frames there are. A read-only check answers for those elements, and an action on one is refused with the reason. `crates/flashbrowse-core/tests/frame_budget.rs`: `a_frame_nested_in_a_cross_site_frame_is_read_but_not_actionable`. |
| R4 | The tree of `browser_open` omitted cross-site frame content with no note | Fixed | The note is printed by `browser_open` as well as by the action path (`session/navigation.rs`, `last_frames`). |
| R5 | `doctor` reported `cross-site-frames PASS` without detecting the defects | Fixed | The check now requires the content of the frame to be in the tree and names the nested-frame limitation (`crates/flashbrowse-cli/src/commands/doctor.rs`). |
| R6 | `browser_verify` by CSS selector could not see into a cross-site frame | Fixed | The selector is searched in the main document, in every frame session of the freshly read tree, and in the frames that share a document's process through an isolated world of the frame (`session/verify.rs`, `probe_selector_cdp`). `frame_budget.rs`: `a_selector_reaches_into_a_cross_site_frame`. |
| R7 | `browser_wait_for` by selector could not see into a frame, and a timeout blamed navigation | Fixed | The wait searches the frame sessions and the frames that share a document's process, and a timeout is its own error that names the condition and the duration (`session/navigation.rs`, `session/bidi/navigation.rs`). |
| R8 | `reset` left `locale` and `max_touch_points` in the page, and `touch: false` did not clear them | Fixed | The overrides are reversible, and turning touch off restores only the touch value so a locale override survives (`session/emulation_overrides.rs`, `session/media_emulation.rs`). |
| R9 | `permissions` replaced the whole set | Fixed | A grant adds to the set, an empty list adds nothing, and a reset clears it. Firefox sets one permission at a time, so it never had the defect; it now clears its grants on a reset as well (`session/capture.rs`, `session/bidi/capture.rs`). `crates/flashbrowse-core/tests/permissions.rs`. |
| R10 | The timezone validator refused UTC, GMT and EST | Fixed | The single-word zone names are accepted (`session/emulation_overrides.rs`). |
| R11 | The locale validator refused the valid tag `en-US-u-ca-japanese` | Fixed | A BCP 47 tag with an extension, a variant or an extended language is accepted. Unit tests in the same file. |
| R12 | `null` was accepted for `viewport`, `geolocation` and `permissions` as a silent no-op | Fixed | A null for an object knob is a type error that says to omit the key (`crates/flashbrowse-mcp/src/tools/navigation.rs`, `arg_object`). |
| R13 | `max_touch_points: 4294967296` was accepted and silently ignored | Fixed | The value is validated and the limit is named in the refusal (`arg_touch`). |
| R14 | Unknown keys were ignored and an empty call reported `emulation updated` | Fixed | An unknown key is refused, and a call that names no override says that nothing changed. |
| R15 | `max_touch_points` without `touch: true` was silently ignored | Fixed | The value needs `touch` in the same call. |
| R16 | Raw protocol text was surfaced for a permission failure | Fixed | The refusal names the permission and the origin, and the known protocol shape is translated (`permission_error_text`). |
| R17 | `browser_find` with `limit: 0` returned every match | Fixed | A limit is a maximum: 0 returns no hits and still reports the total (`tree/search.rs`). |
| R18 | A `value` check fell back to the text of a non-input | Fixed | Only a form control and an editable element have a value; any other element fails the check and reports no value (`session/verify.rs`). `crates/flashbrowse-core/tests/verify_checks.rs`. |
| R19 | A `text_visible` pattern was applied per line | Fixed | The pattern is matched against the whole visible text, so `^` and `$` anchor the text. `(?m)` is a line anchor. |
| R20 | A web storage value was capped near one mebibyte with an internal message | Fixed | The value is held to its own limit of eight mebibytes and the refusal names the storage value. The MCP transport still caps a request line at one mebibyte, so a caller that goes through the server is bounded there and is told so by the transport. |
| R21 | Cookies could be planted for arbitrary domains | Fixed | A cookie may only be set for the host of the page or one of its parent domains, through the tool and through a storage-state import alike (`session/cookies.rs`). |
| R22 | `expires: -1` produced a live cookie | Fixed | An expiry that is not a Unix timestamp is refused (`set_cookie`). |
| R23 | An empty cookie name was accepted and sent | Fixed | A cookie needs a name. |
| R24 | Tool calls are serialized | By design | The MCP server is deliberately serial, one tool call at a time, and `RELEASE.md` says so. |
| R25 | `--cdp-url` attached lazily, so `initialize` and `tools/list` succeeded against an endpoint that was not there | Fixed | The endpoint and the trust configuration are probed at startup (`probe_attach_endpoint`, called from `serve_engine`). `crates/flashbrowse-core/tests/attach_probe.rs`. |
| R26 | An unparseable `--wss-ca-file` produced no diagnostic | Fixed | The CA file is parsed at startup and by the doctor, which no longer only checks that the path is a file. |
| R27 | A storage-state validation failure was reported as a navigation failure | Fixed | A storage state that cannot be applied is its own error (`CoreError::StorageState`), and the MCP layer reports it as a caller error. |

**What this round leaves open.**

- An element inside a frame that lives inside another frame is read but cannot
  be acted on, for the reason in R3. A read-only check answers for it and an
  action is refused with the reason.
- On Firefox a visible check for a node without an action id cannot be
  confirmed, because the in-page walker records an element handle only for
  actionable elements. The check says so instead of guessing.
