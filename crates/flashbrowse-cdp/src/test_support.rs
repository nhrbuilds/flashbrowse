//! Test-only helpers, shared across the workspace.
//!
//! Enabled by the `test-support` feature, which only the workspace's test
//! targets turn on, so none of this reaches a released binary.
//!
//! The module exists for one reason: a test that cannot assert because a
//! precondition is missing must not be able to hide behind a green build.
//! Poppler-gated PDF assertions, for example, would print `SKIP` and pass on
//! any machine without poppler, which includes CI, so the green check would
//! imply coverage that did not exist. Strict mode makes that visible.
//!
//! [`skip`] separates the two cases that used to look identical:
//!
//! - **Lenient** (a developer machine without Chrome): print the reason and
//!   pass, so `cargo test` stays usable without a browser.
//! - **Strict** (`FLASHBROWSE_REQUIRE_TEST_DEPS` is set, which CI does): turn
//!   the same condition into a failure, so a missing dependency cannot pass.
//!
//! CI provisions Chrome on every OS and verifies it with `doctor`, so a
//! Chrome-absence skip in CI is always a broken environment or a broken test,
//! never a legitimate skip.

// The crate denies `print_stderr` and `panic` outside `cfg(test)`, and a
// dependent's test build compiles this crate as an ordinary dependency, so
// those denies are active here. Reporting a skip and failing a test are this
// module's entire purpose, so the denies are lifted locally rather than at the
// crate root, which keeps them in force everywhere else.
#![allow(clippy::print_stderr, clippy::panic)]

/// Whether a missing precondition must fail the test instead of skipping it.
///
/// `FLASHBROWSE_REQUIRE_TEST_DEPS` enables strictness; `0`, `false`, and the
/// empty string leave it off, so `=1` and `=true` both work.
pub(crate) fn require_test_deps() -> bool {
    match std::env::var("FLASHBROWSE_REQUIRE_TEST_DEPS") {
        Ok(value) => {
            let v = value.trim();
            !(v.is_empty() || v == "0" || v.eq_ignore_ascii_case("false"))
        }
        Err(_) => false,
    }
}

/// Skip `test` because of a missing precondition, `reason`.
///
/// Returns normally when lenient, panics when strict. Panicking is deliberate:
/// a test cannot be failed after the fact, and the message names the missing
/// dependency so the fix is obvious.
pub fn skip(reason: &str) {
    if require_test_deps() {
        panic!(
            "missing test dependency: {reason} \
             (FLASHBROWSE_REQUIRE_TEST_DEPS is set, so a skipped test is a failure)"
        );
    }
    eprintln!("SKIP: {reason}");
}

/// Skip this test because no Chromium binary was found.
///
/// Shorthand for the overwhelmingly common case. Returns `true` when the test
/// should return early (lenient), and panics in strict mode.
pub fn skip_no_chrome() -> bool {
    if super::find_chrome(None).is_ok() {
        return false;
    }
    skip("no Chromium binary found");
    true
}

/// Skip this test because of an environmental condition outside the project's
/// control (no network, a flaky local listener).
///
/// Deliberately **always lenient**: CI cannot guarantee these, so failing on
/// them would make the build intermittently red for reasons the repository
/// cannot fix. Kept as a distinct name and a distinct message prefix so a
/// dependency gap can never masquerade as an environmental one.
pub fn skip_environmental(reason: &str) {
    eprintln!("SKIP (environmental): {reason}");
}

/// Whether a test whose premise is the full Chrome (renderer process
/// separation) must fail instead of skipping.
///
/// `FLASHBROWSE_REQUIRE_FULL_CHROME` enables strictness; the same values as
/// [`require_test_deps`] leave it off. The managed `chrome-headless-shell` has
/// no renderer process separation, so the out-of-process premise cannot hold
/// there and the test would skip on the browser flashbrowse ships. CI sets this
/// in the runs that provision the full build, so the coverage those runs exist
/// for cannot silently disappear when the provisioning drifts.
pub(crate) fn require_full_chrome() -> bool {
    match std::env::var("FLASHBROWSE_REQUIRE_FULL_CHROME") {
        Ok(value) => {
            let v = value.trim();
            !(v.is_empty() || v == "0" || v.eq_ignore_ascii_case("false"))
        }
        Err(_) => false,
    }
}

/// Skip this test because the browser in use cannot isolate a cross-site
/// frame, `reason`.
///
/// Lenient on a developer machine and on the managed browser, where the
/// premise genuinely cannot hold, and a failure when
/// `FLASHBROWSE_REQUIRE_FULL_CHROME` is set, which is what the CI runs that
/// provision the full Chrome do. A capability skip that stays silent in the
/// run that exists to assert it is the same green-with-no-coverage problem
/// [`skip`] solves for a missing dependency.
pub fn skip_without_process_isolation(reason: &str) {
    if require_full_chrome() {
        panic!(
            "the browser in use cannot isolate a cross-site frame: {reason} \
             (FLASHBROWSE_REQUIRE_FULL_CHROME is set, so a skipped assertion is a failure)"
        );
    }
    eprintln!("SKIP (browser capability): {reason}");
}
