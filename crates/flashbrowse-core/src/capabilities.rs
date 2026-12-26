//! What each engine can carry.
//!
//! A feature an engine cannot carry fails with
//! [`CoreError::UnsupportedByEngine`], so a caller never sees a protocol
//! error, a hang or an empty answer where a feature is simply missing.

use crate::engine::BrowserEngine;
use crate::session::CoreError;

/// One feature that not every engine implements.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Feature {
    /// Reading, setting and deleting cookies.
    Cookies,
    /// Exporting and importing a storage state.
    StorageState,
    /// Creating and disposing an isolated browser context.
    IsolatedContexts,
    /// Overriding the timezone the page sees.
    EmulateTimezone,
    /// Overriding the locale the page sees.
    EmulateLocale,
    /// Overriding the geolocation the page sees.
    EmulateGeolocation,
    /// Overriding the user agent the page sees.
    EmulateUserAgent,
    /// Granting a permission to an origin.
    Permissions,
    /// Printing a page to PDF.
    Pdf,
    /// Attaching files to a file input.
    FileUpload,
    /// Reading the body of a network response.
    NetworkBodies,
    /// Reporting the downloads a page started.
    DownloadTracking,
}

impl Feature {
    /// The feature as a caller reads it in an error.
    pub fn label(self) -> &'static str {
        match self {
            Self::Cookies => "cookies",
            Self::StorageState => "storage state",
            Self::IsolatedContexts => "isolated browser contexts",
            Self::EmulateTimezone => "timezone emulation",
            Self::EmulateLocale => "locale emulation",
            Self::EmulateGeolocation => "geolocation emulation",
            Self::EmulateUserAgent => "user-agent emulation",
            Self::Permissions => "permissions",
            Self::Pdf => "PDF export",
            Self::FileUpload => "file upload",
            Self::NetworkBodies => "network response bodies",
            Self::DownloadTracking => "download tracking",
        }
    }

    /// Why the Ladybird engine cannot carry the feature.
    fn ladybird_reason(self) -> &'static str {
        match self {
            Self::Cookies | Self::StorageState => {
                "Ladybird does not implement the WebDriver BiDi storage module"
            }
            Self::IsolatedContexts => {
                "Ladybird does not implement the WebDriver BiDi browser module, so it has no user contexts"
            }
            Self::EmulateTimezone
            | Self::EmulateLocale
            | Self::EmulateGeolocation
            | Self::EmulateUserAgent => {
                "Ladybird does not implement the WebDriver BiDi emulation module"
            }
            Self::Permissions => {
                "Ladybird does not implement the WebDriver BiDi permissions module"
            }
            Self::Pdf => "Ladybird does not implement browsingContext.print",
            Self::FileUpload => "Ladybird does not implement input.setFiles",
            Self::NetworkBodies => {
                "Ladybird answers network.getData with no data, even with a data collector installed"
            }
            Self::DownloadTracking => {
                "Ladybird emits no browsingContext.downloadWillBegin or downloadEnd event and does not implement browser.setDownloadBehavior"
            }
        }
    }
}

/// How an engine answers a JavaScript dialog.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum DialogSupport {
    /// The engine reports the prompt and accepts a disposition.
    Native,
    /// The engine can neither report nor answer a prompt, so a preload script
    /// replaces `alert`, `confirm` and `prompt` and records the calls. An open
    /// prompt would otherwise block every command of the session.
    PreloadShim,
}

/// The capability matrix of one engine.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EngineCapabilities {
    engine: BrowserEngine,
    dialogs: DialogSupport,
}

impl EngineCapabilities {
    /// The matrix of an engine.
    pub fn for_engine(engine: BrowserEngine) -> Self {
        let dialogs = match engine {
            BrowserEngine::Chrome | BrowserEngine::Firefox => DialogSupport::Native,
            BrowserEngine::Ladybird => DialogSupport::PreloadShim,
        };
        Self { engine, dialogs }
    }

    /// The engine this matrix belongs to.
    pub fn engine(self) -> BrowserEngine {
        self.engine
    }

    /// How this engine answers a JavaScript dialog.
    pub fn dialogs(self) -> DialogSupport {
        self.dialogs
    }

    /// Whether this engine carries the feature.
    ///
    /// The match names every feature, so a feature added to [`Feature`] has
    /// to be placed here on purpose rather than inherited from a default.
    pub fn supports(self, feature: Feature) -> bool {
        match (self.engine, feature) {
            // Ladybird 2026.52.0 implements none of these; `docs/ladybird.md`
            // lists what it does implement.
            (BrowserEngine::Ladybird, _) => false,
            (
                BrowserEngine::Chrome | BrowserEngine::Firefox,
                Feature::Cookies
                | Feature::StorageState
                | Feature::IsolatedContexts
                | Feature::EmulateTimezone
                | Feature::EmulateLocale
                | Feature::EmulateGeolocation
                | Feature::EmulateUserAgent
                | Feature::Permissions
                | Feature::Pdf
                | Feature::FileUpload
                | Feature::NetworkBodies
                | Feature::DownloadTracking,
            ) => true,
        }
    }

    /// The typed refusal for a feature this engine cannot carry.
    pub fn refusal(self, feature: Feature) -> CoreError {
        self.refusal_because(feature, feature.ladybird_reason())
    }

    /// The typed refusal with a caller-supplied reason.
    pub fn refusal_because(self, feature: Feature, reason: &str) -> CoreError {
        CoreError::UnsupportedByEngine {
            engine: self.engine.as_str().to_string(),
            feature: feature.label().to_string(),
            reason: reason.to_string(),
        }
    }

    /// `Ok(())` when the engine carries the feature, the typed refusal
    /// otherwise.
    pub fn require(self, feature: Feature) -> Result<(), CoreError> {
        if self.supports(feature) {
            return Ok(());
        }
        Err(self.refusal(feature))
    }
}

#[cfg(test)]
mod tests {
    use super::{DialogSupport, EngineCapabilities, Feature};
    use crate::engine::BrowserEngine;

    #[test]
    fn chrome_and_firefox_carry_every_feature() {
        for engine in [BrowserEngine::Chrome, BrowserEngine::Firefox] {
            let capabilities = EngineCapabilities::for_engine(engine);
            for feature in [
                Feature::Cookies,
                Feature::StorageState,
                Feature::IsolatedContexts,
                Feature::EmulateTimezone,
                Feature::EmulateLocale,
                Feature::EmulateGeolocation,
                Feature::EmulateUserAgent,
                Feature::Permissions,
                Feature::Pdf,
                Feature::FileUpload,
                Feature::NetworkBodies,
                Feature::DownloadTracking,
            ] {
                assert!(capabilities.supports(feature), "{engine} {feature:?}");
            }
            assert_eq!(capabilities.dialogs(), DialogSupport::Native);
        }
    }

    #[test]
    fn ladybird_carries_none_of_them_and_shims_dialogs() {
        let capabilities = EngineCapabilities::for_engine(BrowserEngine::Ladybird);
        assert!(!capabilities.supports(Feature::Cookies));
        assert!(!capabilities.supports(Feature::Pdf));
        assert_eq!(capabilities.dialogs(), DialogSupport::PreloadShim);
        let error = capabilities
            .require(Feature::Cookies)
            .expect_err("cookies are gated");
        assert_eq!(error.kind(), "unsupported_by_engine");
        let message = error.to_string();
        assert!(message.contains("ladybird"), "{message}");
        assert!(message.contains("cookies"), "{message}");
    }
}
