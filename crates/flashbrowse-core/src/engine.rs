//! Browser engine selection (Chrome CDP, Firefox WebDriver BiDi and Ladybird
//! WebDriver BiDi).

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

/// Which browser binary/protocol stack backs a session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
#[non_exhaustive]
pub enum BrowserEngine {
    #[default]
    Chrome,
    /// Native WebDriver BiDi via `flashbrowse-bidi`.
    Firefox,
    /// Ladybird over its WebDriver BiDi endpoint.
    ///
    /// A gated engine: the features Ladybird does not implement answer with
    /// [`crate::CoreError::UnsupportedByEngine`] instead of a protocol error,
    /// a hang or an empty answer. `docs/ladybird.md` lists them.
    Ladybird,
}

impl BrowserEngine {
    pub fn as_str(self) -> &'static str {
        match self {
            BrowserEngine::Chrome => "chrome",
            BrowserEngine::Firefox => "firefox",
            BrowserEngine::Ladybird => "ladybird",
        }
    }
}

impl fmt::Display for BrowserEngine {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for BrowserEngine {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "chrome" | "chromium" => Ok(Self::Chrome),
            "firefox" => Ok(Self::Firefox),
            "ladybird" => Ok(Self::Ladybird),
            other => Err(format!(
                "invalid browser engine '{other}' (expected 'chrome', 'firefox' or 'ladybird')"
            )),
        }
    }
}
