//! Cookie and web storage operations, on both engines.
//!
//! A cookie is addressed by its name, and the scope of an operation is the
//! browser context of the session. Web storage belongs to the origin of the
//! current document, and `sessionStorage` is per tab, because that is how
//! the browser defines it.

use serde_json::Value;

use super::{BidiSession, CdpSession, CoreError, EngineSession, SessionBackend};
use crate::capabilities::Feature;

/// What a cookie operation does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum CookieAction {
    /// List the cookies.
    List,
    /// Read one cookie by name.
    Get,
    /// Set one cookie.
    Set,
    /// Delete one cookie by name.
    Delete,
    /// Delete every cookie of the browser context.
    Clear,
}

/// The cookie a caller wants to set.
#[derive(Debug, Clone, Default)]
pub struct CookieSpec {
    /// The name of the cookie.
    pub name: String,
    /// The value of the cookie.
    pub value: String,
    /// The domain of the cookie.
    pub domain: Option<String>,
    /// The path of the cookie.
    pub path: Option<String>,
    /// Whether the cookie is restricted to a secure scheme.
    pub secure: Option<bool>,
    /// Whether the cookie is hidden from scripts.
    pub http_only: Option<bool>,
    /// The same-site policy: `strict`, `lax` or `none`.
    pub same_site: Option<String>,
    /// The expiry as a Unix timestamp in seconds.
    pub expires: Option<f64>,
    /// The URL the cookie belongs to.
    pub url: Option<String>,
}

/// One cookie as the browser holds it.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct CookieInfo {
    /// The name of the cookie.
    pub name: String,
    /// The value of the cookie.
    pub value: String,
    /// The domain of the cookie.
    pub domain: String,
    /// The path of the cookie.
    pub path: String,
    /// Whether the cookie is restricted to a secure scheme.
    pub secure: bool,
    /// Whether the cookie is hidden from scripts.
    pub http_only: bool,
    /// The same-site policy, when the browser reports one.
    pub same_site: Option<String>,
    /// The expiry as a Unix timestamp in seconds, when the cookie has one.
    pub expires: Option<f64>,
}

/// Which storage area a web storage operation acts on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum StorageArea {
    /// The `localStorage` of the current origin.
    Local,
    /// The `sessionStorage` of the current document, which is per tab.
    Session,
}

/// What a web storage operation does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum StorageAction {
    /// List the entries.
    List,
    /// Read one entry by key.
    Get,
    /// Write one entry.
    Set,
    /// Delete one entry by key.
    Delete,
    /// Delete every entry of the area.
    Clear,
}

/// The name of the storage area as the browser knows it.
fn area_name(area: StorageArea) -> &'static str {
    match area {
        StorageArea::Local => "localStorage",
        StorageArea::Session => "sessionStorage",
    }
}
impl CdpSession {
    /// The cookies of the browser context.
    async fn cookies_cdp(&self) -> Result<Vec<CookieInfo>, CoreError> {
        let cookies =
            flashbrowse_cdp::protocol::network::get_all_cookies(&self.client, &self.session_id)
                .await?;
        Ok(cookies
            .into_iter()
            .map(|cookie| CookieInfo {
                name: cookie.name,
                value: cookie.value,
                domain: cookie.domain,
                path: cookie.path,
                secure: cookie.secure,
                http_only: cookie.http_only,
                same_site: cookie.same_site,
                expires: if cookie.expires > 0.0 {
                    Some(cookie.expires)
                } else {
                    None
                },
            })
            .collect())
    }

    /// Set one cookie in Chrome.
    async fn set_cookie_cdp(&self, spec: &CookieSpec) -> Result<(), CoreError> {
        // The page decides which domain a cookie may belong to. A cookie for
        // a domain the page is not on is refused here, before the browser
        // sees it.
        if let Some(page_host) = host_of(&self.url) {
            if let Some(domain) = spec.domain.as_deref() {
                if !cookie_domain_allowed(&page_host, domain) {
                    return Err(CoreError::CookieRefused(format!(
                        "a cookie for '{domain}' was refused: the page is on '{page_host}', and a cookie may only be set for that host or one of its parent domains"
                    )));
                }
            }
            if let Some(url) = spec.url.as_deref() {
                if let Some(host) = host_of(url) {
                    if !cookie_domain_allowed(&page_host, &host) {
                        return Err(CoreError::CookieRefused(format!(
                            "a cookie for '{host}' was refused: the page is on '{page_host}', and a cookie may only be set for that host or one of its parent domains"
                        )));
                    }
                }
            }
        }
        // Chrome wants either a URL or a domain and a path, never both. A
        // caller that gave a URL gets the cookie for exactly that URL.
        let (url, domain, path) = match spec.url.as_ref() {
            Some(url) => (Some(url.clone()), None, None),
            None => (
                None,
                spec.domain.clone().or_else(|| host_of(&self.url)),
                Some(spec.path.clone().unwrap_or_else(|| "/".to_string())),
            ),
        };
        let params = flashbrowse_cdp::protocol::network::SetCookieParams {
            name: spec.name.clone(),
            value: spec.value.clone(),
            url,
            domain,
            path,
            secure: spec.secure,
            http_only: spec.http_only,
            same_site: spec
                .same_site
                .as_deref()
                .and_then(same_site_value)
                .map(str::to_string),
            expires: spec.expires,
        };
        let ok =
            flashbrowse_cdp::protocol::network::set_cookie(&self.client, &self.session_id, params)
                .await?;
        if !ok {
            return Err(CoreError::CookieRefused(format!(
                "the browser refused the cookie {}",
                spec.name
            )));
        }
        Ok(())
    }

    /// Delete one cookie in Chrome.
    async fn delete_cookie_cdp(&self, name: &str) -> Result<(), CoreError> {
        let domain = host_of(&self.url);
        let params = flashbrowse_cdp::protocol::network::DeleteCookiesParams {
            name: name.to_string(),
            url: None,
            domain,
            path: Some("/".to_string()),
        };
        flashbrowse_cdp::protocol::network::delete_cookies(&self.client, &self.session_id, params)
            .await?;
        Ok(())
    }

    /// Remove every cookie of the browser context in Chrome.
    async fn clear_cookies_cdp(&self) -> Result<(), CoreError> {
        flashbrowse_cdp::protocol::network::clear_browser_cookies(&self.client, &self.session_id)
            .await?;
        Ok(())
    }
}

impl BidiSession {
    /// The cookies of the browser context.
    async fn cookies_bidi(&self) -> Result<Vec<CookieInfo>, CoreError> {
        self.capabilities.require(Feature::Cookies)?;
        let cookies = flashbrowse_bidi::protocol::storage::get_cookies(
            &self.client,
            self.target_user_context.as_deref(),
        )
        .await?;
        Ok(cookies
            .into_iter()
            .map(|cookie| CookieInfo {
                name: cookie.name,
                value: cookie.value.value,
                domain: cookie.domain,
                path: cookie.path,
                secure: cookie.secure,
                http_only: cookie.http_only,
                same_site: cookie.same_site,
                expires: cookie.expiry,
            })
            .collect())
    }

    /// Set one cookie in Firefox.
    async fn set_cookie_bidi(&self, spec: &CookieSpec) -> Result<(), CoreError> {
        self.capabilities.require(Feature::Cookies)?;
        // The same rule the Chrome path applies: a cookie belongs to the host
        // the page is on or to one of its parent domains.
        if let Some(page_host) = host_of(&self.url) {
            if let Some(domain) = spec.domain.as_deref() {
                if !cookie_domain_allowed(&page_host, domain) {
                    return Err(CoreError::CookieRefused(format!(
                        "a cookie for '{domain}' was refused: the page is on '{page_host}', and a cookie may only be set for that host or one of its parent domains"
                    )));
                }
            }
            if let Some(url) = spec.url.as_deref() {
                if let Some(host) = host_of(url) {
                    if !cookie_domain_allowed(&page_host, &host) {
                        return Err(CoreError::CookieRefused(format!(
                            "a cookie for '{host}' was refused: the page is on '{page_host}', and a cookie may only be set for that host or one of its parent domains"
                        )));
                    }
                }
            }
        }
        let domain = spec.domain.clone().or_else(|| host_of(&self.url));
        let mut cookie = serde_json::Map::from_iter([
            ("name".into(), Value::String(spec.name.clone())),
            (
                "value".into(),
                serde_json::json!({ "type": "string", "value": spec.value }),
            ),
        ]);
        if let Some(domain) = domain {
            cookie.insert("domain".into(), Value::String(domain));
        }
        if let Some(url) = spec.url.as_ref() {
            cookie.insert("url".into(), Value::String(url.clone()));
        }
        cookie.insert(
            "path".into(),
            Value::String(spec.path.clone().unwrap_or_else(|| "/".to_string())),
        );
        if let Some(secure) = spec.secure {
            cookie.insert("secure".into(), Value::Bool(secure));
        }
        if let Some(http_only) = spec.http_only {
            cookie.insert("httpOnly".into(), Value::Bool(http_only));
        }
        if let Some(same_site) = spec.same_site.as_deref().and_then(same_site_value) {
            cookie.insert(
                "sameSite".into(),
                Value::String(same_site.to_ascii_lowercase()),
            );
        }
        if let Some(expires) = spec.expires {
            cookie.insert("expiry".into(), serde_json::json!(expires.round() as i64));
        }
        flashbrowse_bidi::protocol::storage::set_cookie(
            &self.client,
            Value::Object(cookie),
            self.target_user_context.as_deref(),
        )
        .await?;
        Ok(())
    }

    /// Delete one cookie in Firefox.
    async fn delete_cookie_bidi(&self, name: &str) -> Result<(), CoreError> {
        self.capabilities.require(Feature::Cookies)?;
        let filter = flashbrowse_bidi::protocol::storage::CookieFilter {
            name: Some(name.to_string()),
            domain: None,
            path: None,
            url: None,
        };
        flashbrowse_bidi::protocol::storage::delete_cookies_filtered(
            &self.client,
            &filter,
            self.target_user_context.as_deref(),
        )
        .await?;
        Ok(())
    }

    /// Remove every cookie of the browser context in Firefox.
    async fn clear_cookies_bidi(&self) -> Result<(), CoreError> {
        self.capabilities.require(Feature::Cookies)?;
        let filter = flashbrowse_bidi::protocol::storage::CookieFilter::default();
        flashbrowse_bidi::protocol::storage::delete_cookies_filtered(
            &self.client,
            &filter,
            self.target_user_context.as_deref(),
        )
        .await?;
        Ok(())
    }
}

/// The same-site policy, in the spelling the browser expects.
fn same_site_value(same_site: &str) -> Option<&'static str> {
    match same_site.to_ascii_lowercase().as_str() {
        "strict" => Some("Strict"),
        "lax" => Some("Lax"),
        "none" => Some("None"),
        _ => None,
    }
}

/// The host of a URL, for the default cookie domain.
/// The host of a URL, for the cookie rule.
pub(crate) fn host_of_url(url: &str) -> Option<String> {
    host_of(url)
}

/// Whether a cookie may be planted for a domain.
///
/// The page is the authority: a cookie belongs to the host the page is on or
/// to one of its parent domains, exactly as a browser would accept from that
/// page. A domain the page is not on is refused, so an agent cannot plant a
/// cookie for a site it never opened.
///
/// A leading dot is the cookie syntax for "this domain and its subdomains"
/// and does not change which host the cookie belongs to.
pub(crate) fn cookie_domain_allowed(page_host: &str, cookie_domain: &str) -> bool {
    let page = page_host
        .trim()
        .trim_start_matches('.')
        .to_ascii_lowercase();
    let wanted = cookie_domain
        .trim()
        .trim_start_matches('.')
        .to_ascii_lowercase();
    if page.is_empty() || wanted.is_empty() {
        return false;
    }
    if page == wanted {
        return true;
    }
    // A parent domain of the page: the page is on `wanted` or below it.
    page.ends_with(&format!(".{wanted}"))
}

fn host_of(url: &str) -> Option<String> {
    let rest = url.split_once("://").map(|(_, rest)| rest)?;
    let host = rest.split(['/', '?', '#']).next()?;
    let host = host.rsplit_once(':').map(|(host, _)| host).unwrap_or(host);
    if host.is_empty() {
        None
    } else {
        Some(host.to_string())
    }
}

impl EngineSession {
    /// The cookies of the browser context.
    pub async fn cookies(&self) -> Result<Vec<CookieInfo>, CoreError> {
        match &self.backend {
            SessionBackend::Cdp(session) => session.cookies_cdp().await,
            SessionBackend::Bidi(session) => session.cookies_bidi().await,
        }
    }

    /// One cookie by name.
    pub async fn cookie(&self, name: &str) -> Result<Option<CookieInfo>, CoreError> {
        Ok(self
            .cookies()
            .await?
            .into_iter()
            .find(|cookie| cookie.name == name))
    }

    /// Set one cookie.
    ///
    /// The name and the expiry are judged before the browser sees the cookie.
    /// A cookie with no name cannot be read back, and an expiry that is not a
    /// timestamp used to produce a live cookie that was stored and sent to
    /// the server.
    pub async fn set_cookie(&self, spec: &CookieSpec) -> Result<(), CoreError> {
        if spec.name.is_empty() {
            return Err(CoreError::CookieRefused(
                "a cookie needs a name that is not empty".to_string(),
            ));
        }
        if let Some(expires) = spec.expires {
            if !expires.is_finite() || expires < 0.0 {
                return Err(CoreError::CookieRefused(format!(
                    "the expiry {expires} is not a Unix timestamp in seconds: pass a time in the future, 0 to drop the cookie, or leave the expiry out for a cookie that lasts until the browser closes"
                )));
            }
        }
        match &self.backend {
            SessionBackend::Cdp(session) => session.set_cookie_cdp(spec).await,
            SessionBackend::Bidi(session) => session.set_cookie_bidi(spec).await,
        }
    }

    /// Delete one cookie by name.
    pub async fn delete_cookie(&self, name: &str) -> Result<(), CoreError> {
        match &self.backend {
            SessionBackend::Cdp(session) => session.delete_cookie_cdp(name).await,
            SessionBackend::Bidi(session) => session.delete_cookie_bidi(name).await,
        }
    }

    /// Remove every cookie of the browser context.
    pub async fn clear_cookies(&self) -> Result<(), CoreError> {
        match &self.backend {
            SessionBackend::Cdp(session) => session.clear_cookies_cdp().await,
            SessionBackend::Bidi(session) => session.clear_cookies_bidi().await,
        }
    }

    /// The entries of a web storage area of the current origin.
    pub async fn web_storage(&self, area: StorageArea) -> Result<Vec<(String, String)>, CoreError> {
        let script = format!("JSON.stringify(Object.entries({}))", area_name(area));
        let value = self.evaluate(&script).await?;
        let Some(text) = value.as_str() else {
            return Err(CoreError::NavigationFailed(
                "the page did not return the storage area".to_string(),
            ));
        };
        let entries = serde_json::from_str::<Vec<(String, String)>>(text)
            .map_err(|error| CoreError::NavigationFailed(error.to_string()))?;
        Ok(entries)
    }

    /// One entry of a web storage area.
    pub async fn web_storage_get(
        &self,
        area: StorageArea,
        key: &str,
    ) -> Result<Option<String>, CoreError> {
        let Some((_, value)) = self
            .web_storage(area)
            .await?
            .into_iter()
            .find(|(entry_key, _)| entry_key == key)
        else {
            return Ok(None);
        };
        Ok(Some(value))
    }

    /// Write one entry of a web storage area.
    ///
    /// The value travels inside the expression, so the size that matters is
    /// the size of the expression. The refusal names the storage value rather
    /// than the mechanism it happens to use, and the limit is what a browser
    /// can hold rather than the smaller one an arbitrary expression is held
    /// to.
    pub async fn web_storage_set(
        &self,
        area: StorageArea,
        key: &str,
        value: &str,
    ) -> Result<(), CoreError> {
        let script = format!(
            "(() => {{ const store = {area}; store.setItem({key}, {value}); return true; }})()",
            area = area_name(area),
            key = serde_json::to_string(key)?,
            value = serde_json::to_string(value)?,
        );
        crate::session::limits::check_storage_value_size(script.len())?;
        match &self.backend {
            SessionBackend::Cdp(session) => session.evaluate(&script).await?,
            SessionBackend::Bidi(session) => session.evaluate(&script).await?,
        };
        Ok(())
    }

    /// Delete one entry of a web storage area.
    pub async fn web_storage_delete(&self, area: StorageArea, key: &str) -> Result<(), CoreError> {
        let script = format!(
            "(() => {{ const store = {area}; store.removeItem({key}); return true; }})()",
            area = area_name(area),
            key = serde_json::to_string(key)?,
        );
        self.evaluate(&script).await?;
        Ok(())
    }

    /// Delete every entry of a web storage area.
    pub async fn web_storage_clear(&self, area: StorageArea) -> Result<(), CoreError> {
        let script = format!(
            "(() => {{ const store = {area}; store.clear(); return true; }})()",
            area = area_name(area)
        );
        self.evaluate(&script).await?;
        Ok(())
    }
}

#[cfg(test)]
mod domain_tests {
    use super::cookie_domain_allowed;

    #[test]
    fn the_page_host_and_its_parents_are_allowed() {
        assert!(cookie_domain_allowed("www.example.com", "www.example.com"));
        assert!(cookie_domain_allowed("www.example.com", "example.com"));
        assert!(cookie_domain_allowed("www.example.com", "com"));
        // The leading dot is the cookie syntax for a domain and its
        // subdomains, and does not change which host it is.
        assert!(cookie_domain_allowed("www.example.com", ".example.com"));
        assert!(cookie_domain_allowed("www.example.com", "EXAMPLE.COM"));
        assert!(cookie_domain_allowed("127.0.0.1", "127.0.0.1"));
    }

    #[test]
    fn a_domain_the_page_is_not_on_is_refused() {
        assert!(!cookie_domain_allowed("www.example.com", "evil.example"));
        assert!(!cookie_domain_allowed("www.example.com", "another.example"));
        // A suffix that only looks like a parent domain.
        assert!(!cookie_domain_allowed("127.0.0.1", "127.0.0.1.evil.com"));
        assert!(!cookie_domain_allowed("example.com", "www.example.com"));
        assert!(!cookie_domain_allowed("example.com", "notexample.com"));
        assert!(!cookie_domain_allowed("example.com", ""));
        assert!(!cookie_domain_allowed("", "example.com"));
    }
}
