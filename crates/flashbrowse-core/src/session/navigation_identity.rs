//! Did the navigation actually reach the document that was asked for?
//!
//! A navigation can fail without the browser reporting a failure. The
//! server answers `204 No Content`, or answers with a body that is not a
//! document, and the browser stays on the page it was already showing.
//! Chrome reports that as `net::ERR_ABORTED`, which is also what a
//! client-side redirect looks like, so the error text alone cannot tell the
//! two apart.
//!
//! The tree that comes back in that case belongs to the PREVIOUS page.
//! Reporting it as the result of the new navigation is a lie: an agent
//! reads the old page's buttons and clicks them on the old page.
//!
//! The check compares the identity of the document before and after the
//! navigation. `performance.timeOrigin` is the time the document was
//! created, so it changes on every document load and stays the same for
//! the life of one document.
//!
//! The check is deliberately narrow so it cannot fire on a navigation that
//! legitimately stays on the same document:
//!
//! - a fragment navigation (`#section`) keeps the document and changes
//!   only the URL;
//! - a redirect reaches a new document, so the identity changes;
//! - a reload of the same URL creates a new document, so the identity
//!   changes.
//!
//! When the browser cannot be asked for its identity, the check cannot
//! confirm anything. It says so instead of reporting a pass.

use url::Url;

/// The JS that reads the identity of the current document.
///
/// Both values come back in one string, so a single evaluation cannot read
/// a URL from one document and a time origin from another.
const DOCUMENT_IDENTITY_JS: &str = concat!(
    "(() => { const t = performance.timeOrigin; const u = location.href;",
    " return (t === undefined ? '' : String(t)) + '\\u0000' + u; })()",
);

/// The identity of the document a page is showing.
///
/// The identity is the pair of `performance.timeOrigin` and the current
/// URL. Both are needed: a fragment navigation keeps the time origin but
/// changes the URL, and a document at the same URL can be replaced by a
/// new one.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) struct DocumentIdentity {
    /// `performance.timeOrigin` of the current document.
    pub time_origin: Option<String>,
    /// The URL of the current document.
    pub url: Option<String>,
}

impl DocumentIdentity {
    /// The identity of the document the page is showing, read from the page.
    ///
    /// The expression returns both values in one string, so a single
    /// evaluation cannot read a URL from one document and a time origin
    /// from another.
    const READ_RETRY_ATTEMPTS: usize = 4;

    pub(crate) async fn read(driver: &dyn crate::driver::BrowserDriver) -> Self {
        let raw = driver
            .evaluate(DOCUMENT_IDENTITY_JS)
            .await
            .ok()
            .and_then(|value| value.as_str().map(str::to_string));
        let Some(raw) = raw else {
            return Self::default();
        };
        let Some((time_origin, url)) = raw.split_once('\u{0}') else {
            return Self::default();
        };
        Self {
            time_origin: if time_origin.is_empty() {
                None
            } else {
                Some(time_origin.to_string())
            },
            url: if url.is_empty() {
                None
            } else {
                Some(url.to_string())
            },
        }
    }

    /// Read the document identity with short backoff when the first read is empty.
    pub(crate) async fn read_with_retry(
        driver: &dyn crate::driver::BrowserDriver,
        attempts: usize,
    ) -> Self {
        let mut delay = std::time::Duration::from_millis(50);
        let tries = attempts.max(1);
        for attempt in 0..tries {
            let identity = Self::read(driver).await;
            if identity.time_origin.is_some() || identity.url.is_some() {
                return identity;
            }
            let next = attempt.saturating_add(1);
            if next < tries {
                tokio::time::sleep(delay).await;
                delay = delay.saturating_mul(2);
            }
        }
        Self::default()
    }

    /// After settle, decide whether the navigation reached the requested document.
    ///
    /// When identity cannot be read and the navigation is not to an empty
    /// document such as `about:blank`, the navigation fails closed.
    pub(crate) async fn outcome_after_navigation(
        driver: &dyn crate::driver::BrowserDriver,
        before: &Self,
        requested: &str,
        shown: &str,
    ) -> Result<NavigationOutcome, crate::session::CoreError> {
        let after = Self::read_with_retry(driver, Self::READ_RETRY_ATTEMPTS).await;
        let outcome = check_navigation_reached_new_document(before, &after, requested, shown);
        if outcome == NavigationOutcome::Unknown
            && !crate::session::is_about_blank(requested)
            && !crate::session::is_about_blank(shown)
        {
            return Err(crate::session::CoreError::NavigationStale {
                requested: flashbrowse_tls::redact_url(requested),
                shown: flashbrowse_tls::redact_url(shown),
                reason: "the browser did not report which document it is showing after the navigation settled".to_string(),
            });
        }
        Ok(outcome)
    }

    /// True when this identity and `other` describe the same document.
    ///
    /// A URL that differs only in its fragment is the same document: the
    /// page moved to an anchor and did not load anything new.
    fn is_same_document(&self, other: &Self) -> bool {
        match (&self.time_origin, &other.time_origin) {
            (Some(a), Some(b)) if a == b => match (&self.url, &other.url) {
                (Some(a), Some(b)) => same_document_url(a, b),
                _ => true,
            },
            _ => false,
        }
    }

    /// True when this identity is the one a persisted hint describes.
    ///
    /// A hint without a time origin proves nothing (a record that could not
    /// read the document), so it never matches and the caller waits in full.
    pub(crate) fn is_same_as_hint(&self, hint: &super::DocumentIdentityHint) -> bool {
        if hint.time_origin.is_none() {
            return false;
        }
        self.is_same_document(&Self {
            time_origin: hint.time_origin.clone(),
            url: hint.url.clone(),
        })
    }
}

/// Whether attaching again lands on the document a persisted identity describes.
///
/// The identity of the attached document is read from the page, one
/// evaluation. A read that fails cannot prove anything, so the caller waits
/// in full; a mismatch (a popup, a new tab, a reload) waits in full too.
pub(crate) async fn attach_lands_on_settled_document(
    driver: &dyn crate::driver::BrowserDriver,
    hint: Option<&super::DocumentIdentityHint>,
) -> bool {
    let Some(hint) = hint else {
        return false;
    };
    DocumentIdentity::read(driver).await.is_same_as_hint(hint)
}

/// True when two URLs address the same document.
///
/// The fragment is not part of the document identity: `#a` and `#b` are
/// two views of one page.
fn same_document_url(a: &str, b: &str) -> bool {
    strip_fragment(a) == strip_fragment(b)
}

/// The URL without its fragment.
fn strip_fragment(url: &str) -> &str {
    url.split('#').next().unwrap_or(url)
}

/// What the identity check found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum NavigationOutcome {
    /// The page is showing the document that was asked for.
    Reached,
    /// The page is still showing the document it was showing before the
    /// navigation, and it is not the one that was asked for.
    Stale {
        /// The URL the page is still showing.
        url: String,
    },
    /// The browser could not be asked which document it is showing.
    Unknown,
}

impl NavigationOutcome {
    /// True when the check proved the navigation reached no new document.
    pub(crate) fn is_stale(&self) -> bool {
        matches!(self, Self::Stale { .. })
    }

    /// The sentence that completes the refusal: what the browser is showing.
    ///
    /// The URL is redacted here because the sentence reaches the model, the
    /// log and the metrics trail. The host stays, because it is what makes
    /// the refusal useful.
    fn stale_detail(&self) -> String {
        match self {
            Self::Reached => "the navigation reached the requested document".to_string(),
            Self::Stale { url } => format!(
                "the browser is still showing {}",
                flashbrowse_tls::redact_url(url)
            ),
            Self::Unknown => "the browser did not report which document it is showing".to_string(),
        }
    }

    /// The typed refusal for a navigation that reached no new document.
    ///
    /// Every URL in the refusal is redacted in one place rather than at each
    /// call site, so a variant cannot be built with a credential in it by
    /// accident. `reason` is the tail only: the variant's own message already
    /// names the requested URL and says the navigation reached no new
    /// document, so repeating that sentence here doubled it.
    pub(crate) fn stale_refusal(&self, requested: &str, shown: &str) -> crate::session::CoreError {
        crate::session::CoreError::NavigationStale {
            requested: flashbrowse_tls::redact_url(requested),
            shown: flashbrowse_tls::redact_url(shown),
            reason: self.stale_detail(),
        }
    }
}

/// Check that a navigation reached the document that was asked for.
///
/// `before` is the identity of the document the page was showing before the
/// navigation and `after` the identity it is showing afterwards.
/// `requested` is the URL that was asked for, and `shown` the URL the page
/// ended up showing.
///
/// The navigation reached the requested document when the document itself
/// changed, or when the page is showing the requested URL already. The
/// second case covers a navigation that legitimately stays on one document:
/// a fragment navigation, and a navigation to the URL the page is already
/// showing.
pub(crate) fn check_navigation_reached_new_document(
    before: &DocumentIdentity,
    after: &DocumentIdentity,
    requested: &str,
    shown: &str,
) -> NavigationOutcome {
    if after.time_origin.is_none() && after.url.is_none() {
        // The browser could not be asked. A check that cannot confirm
        // anything must not report a pass, and it must not report a
        // failure it cannot prove either.
        return NavigationOutcome::Unknown;
    }
    if !before.is_same_document(after) {
        // The document changed, so a new document was loaded.
        return NavigationOutcome::Reached;
    }
    if same_target(requested, shown) {
        // The page is already showing what was asked for. Nothing was
        // loaded, but nothing was asked for that was not there.
        return NavigationOutcome::Reached;
    }
    NavigationOutcome::Stale {
        url: shown.to_string(),
    }
}

/// True when the requested URL and the shown URL address the same page.
///
/// The comparison is done on parsed URLs so that the forms a browser and
/// a caller write for the same page match: `example.com` and
/// `https://example.com/` are one page, and a fragment is not part of the
/// page.
fn same_target(requested: &str, shown: &str) -> bool {
    match (canonical_url(requested), canonical_url(shown)) {
        (Some(a), Some(b)) => a == b,
        _ => requested.trim() == shown.trim(),
    }
}

/// A URL in the form a browser and a caller both use for the same page.
///
/// The fragment is dropped: it selects a view inside a document, not
/// another document.
fn canonical_url(input: &str) -> Option<Url> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return None;
    }
    let candidate = if trimmed.contains("://") {
        trimmed.to_string()
    } else {
        crate::url_norm::normalize_url(trimmed).ok()?
    };
    let mut parsed = Url::parse(&candidate).ok()?;
    parsed.set_fragment(None);
    Some(parsed)
}

#[cfg(test)]
mod tests {
    use super::{check_navigation_reached_new_document, DocumentIdentity, NavigationOutcome};

    fn identity(time_origin: &str, url: &str) -> DocumentIdentity {
        DocumentIdentity {
            time_origin: Some(time_origin.to_string()),
            url: Some(url.to_string()),
        }
    }

    #[test]
    fn a_new_document_reaches_the_target() {
        let before = identity("1.0", "https://a.test/");
        let after = identity("2.0", "https://b.test/");
        assert_eq!(
            check_navigation_reached_new_document(
                &before,
                &after,
                "https://b.test/",
                "https://b.test/"
            ),
            NavigationOutcome::Reached
        );
    }

    #[test]
    fn a_navigation_that_stays_on_the_old_page_is_stale() {
        let before = identity("1.0", "https://a.test/");
        let after = identity("1.0", "https://a.test/");
        assert_eq!(
            check_navigation_reached_new_document(
                &before,
                &after,
                "https://b.test/",
                "https://a.test/"
            ),
            NavigationOutcome::Stale {
                url: "https://a.test/".to_string()
            }
        );
    }

    #[test]
    fn a_fragment_navigation_reaches_the_target() {
        let before = identity("1.0", "https://a.test/page");
        let after = identity("1.0", "https://a.test/page#section");
        assert_eq!(
            check_navigation_reached_new_document(
                &before,
                &after,
                "https://a.test/page#section",
                "https://a.test/page#section"
            ),
            NavigationOutcome::Reached,
            "a fragment navigation does not load a new document"
        );
    }

    #[test]
    fn a_reload_of_the_same_url_reaches_the_target() {
        let before = identity("1.0", "https://a.test/");
        let after = identity("2.0", "https://a.test/");
        assert_eq!(
            check_navigation_reached_new_document(
                &before,
                &after,
                "https://a.test/",
                "https://a.test/"
            ),
            NavigationOutcome::Reached
        );
    }

    #[test]
    fn an_unreadable_identity_is_not_a_verdict() {
        let before = identity("1.0", "https://a.test/");
        let after = DocumentIdentity::default();
        assert_eq!(
            check_navigation_reached_new_document(
                &before,
                &after,
                "https://b.test/",
                "https://b.test/"
            ),
            NavigationOutcome::Unknown
        );
    }

    #[test]
    fn the_stale_refusal_carries_no_credential() {
        // FLAS-34 finding 5: the requested URL, the URL the browser shows and
        // the reason sentence all reach the model and the metrics trail, so
        // none of them may keep a password or a signed query value.
        let shown = "https://bob:hunter2@a.test/page?token=abc123";
        let outcome = NavigationOutcome::Stale {
            url: shown.to_string(),
        };
        let error = outcome.stale_refusal(
            "https://alice:s3cr3t@b.test/private?X-Amz-Signature=deadbeef",
            shown,
        );
        let message = error.to_string();
        for secret in ["s3cr3t", "hunter2", "abc123", "deadbeef"] {
            assert!(
                !message.contains(secret),
                "the refusal kept {secret}: {message}"
            );
        }
        assert!(
            message.contains("b.test") && message.contains("a.test"),
            "the hosts must stay so the refusal is useful: {message}"
        );
        assert!(
            message.contains("token=***") && message.contains("X-Amz-Signature=***"),
            "a token-shaped query value must be redacted: {message}"
        );
        assert_eq!(
            message.matches("did not reach a new document").count(),
            1,
            "the refusal must say it once: {message}"
        );
        match error {
            crate::session::CoreError::NavigationStale {
                requested,
                shown,
                reason,
            } => {
                for field in [&requested, &shown, &reason] {
                    for secret in ["s3cr3t", "hunter2", "abc123", "deadbeef"] {
                        assert!(
                            !field.contains(secret),
                            "a typed field kept {secret}: {field}"
                        );
                    }
                }
            }
            other => panic!("expected a NavigationStale refusal, got {other:?}"),
        }
    }

    #[test]
    fn a_stale_refusal_without_credentials_reads_as_one_sentence() {
        let outcome = NavigationOutcome::Stale {
            url: "https://a.test/".to_string(),
        };
        assert_eq!(
            outcome.stale_refusal("https://b.test/", "https://a.test/").to_string(),
            "navigation to https://b.test/ did not reach a new document: the browser is still showing https://a.test/"
        );
    }

    #[test]
    fn a_scheme_less_request_matches_the_page_the_browser_shows() {
        let before = identity("1.0", "https://a.test/");
        let after = identity("1.0", "https://a.test/");
        assert_eq!(
            check_navigation_reached_new_document(
                &before,
                &after,
                "example.test",
                "https://example.test/"
            ),
            NavigationOutcome::Reached,
            "a scheme-less request and the URL the browser shows are one page"
        );
    }
}
