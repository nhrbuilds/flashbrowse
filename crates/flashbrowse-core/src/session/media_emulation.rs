//! Media, offline and touch emulation.
//!
//! The media features, the offline network state and the touch support are
//! per-session state of the browser, exactly like the blocked URL list and
//! the stealth script: they belong to the CDP session, so a tab switch or a
//! fresh attach has to apply them again.
//!
//! Chrome carries all of them. Firefox 161 has no WebDriver BiDi command for
//! them, so they fail there with an explicit error instead of doing nothing
//! quietly.

use flashbrowse_cdp::protocol::{emulation, network, runtime};
use serde::{Deserialize, Serialize};

use super::{BidiSession, CdpSession, CoreError, EngineSession, SessionBackend};

/// The color scheme the page sees.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
#[non_exhaustive]
pub enum ColorScheme {
    /// The light color scheme.
    Light,
    /// The dark color scheme.
    Dark,
    /// No preference: the override is removed.
    NoPreference,
}

/// The reduced motion preference the page sees.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
#[non_exhaustive]
pub enum ReducedMotion {
    /// The page is told that the user wants less motion.
    Reduce,
    /// No preference: the override is removed.
    NoPreference,
}

/// The forced colors preference the page sees.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
#[non_exhaustive]
pub enum ForcedColors {
    /// The page is told that the system forces a color palette.
    Active,
    /// No forced colors: the override is removed.
    None,
}

/// The touch support the page sees.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct TouchEmulation {
    /// Whether the page is told that it runs on a touch device.
    pub enabled: bool,
    /// The number of touch points the page reports.
    pub max_touch_points: u32,
}

impl Default for TouchEmulation {
    fn default() -> Self {
        Self {
            enabled: false,
            max_touch_points: 1,
        }
    }
}

/// The media, offline and touch overrides a session carries.
///
/// Every field is the state the page should see, so the struct can be
/// applied again after a tab switch without guessing what was set before.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MediaEmulation {
    /// The color scheme override.
    pub color_scheme: Option<ColorScheme>,
    /// The reduced motion override.
    pub reduced_motion: Option<ReducedMotion>,
    /// The forced colors override.
    pub forced_colors: Option<ForcedColors>,
    /// Whether the session is offline.
    pub offline: bool,
    /// The touch support override.
    pub touch: Option<TouchEmulation>,
}

impl MediaEmulation {
    /// True when nothing is overridden.
    pub fn is_default(&self) -> bool {
        self.color_scheme.is_none()
            && self.reduced_motion.is_none()
            && self.forced_colors.is_none()
            && !self.offline
            && self.touch.is_none()
    }

    /// The CSS media features the page should see.
    ///
    /// A feature that is switched off is left out of the list, because
    /// Chrome replaces the whole list on every call.
    fn features(&self) -> Vec<emulation::MediaFeature> {
        let mut features = Vec::new();
        let color = match self.color_scheme {
            Some(ColorScheme::Light) => Some("light"),
            Some(ColorScheme::Dark) => Some("dark"),
            Some(ColorScheme::NoPreference) | None => None,
        };
        if let Some(value) = color {
            features.push(emulation::MediaFeature {
                name: "prefers-color-scheme".to_string(),
                value: value.to_string(),
            });
        }
        if let Some(ReducedMotion::Reduce) = self.reduced_motion {
            features.push(emulation::MediaFeature {
                name: "prefers-reduced-motion".to_string(),
                value: "reduce".to_string(),
            });
        }
        if let Some(ForcedColors::Active) = self.forced_colors {
            features.push(emulation::MediaFeature {
                name: "forced-colors".to_string(),
                value: "active".to_string(),
            });
        }
        features
    }
}

/// The error for a knob that the engine cannot carry.
fn unsupported(feature: &str) -> CoreError {
    CoreError::UnsupportedOnEngine {
        feature: format!("{feature} emulation"),
    }
}

impl CdpSession {
    /// Apply the media, offline and touch overrides in Chrome.
    ///
    /// The state is remembered, so a tab switch can apply it again on the
    /// new session.
    pub(super) async fn apply_media_emulation(
        &mut self,
        state: &MediaEmulation,
    ) -> Result<(), CoreError> {
        emulation::set_emulated_media(&self.client, &self.session_id, &state.features()).await?;

        network::emulate_network_conditions(
            &self.client,
            &self.session_id,
            &network::NetworkConditionsParams {
                offline: state.offline,
                latency: 0.0,
                download_throughput: -1.0,
                upload_throughput: -1.0,
            },
        )
        .await?;

        let touch = state.touch.unwrap_or_default();
        emulation::set_touch_emulation_enabled(
            &self.client,
            &self.session_id,
            touch.enabled,
            touch.max_touch_points,
        )
        .await?;
        if touch.enabled {
            // Chrome does not report the number of touch points in every
            // build, so the page is told which number the caller asked for.
            let script =
                crate::session::emulation_overrides::touch_points_script(touch.max_touch_points);
            if let Err(error) = runtime::evaluate(&self.client, &self.session_id, &script).await {
                tracing::warn!(target: "flashbrowse_core::session", %error, "could not tell the page how many touch points it has");
            }
        } else {
            // Turning touch off has to give the page its own number back, or
            // the page keeps reporting the emulated count until the next
            // navigation. Only the touch value is restored: a caller that
            // switches touch off may still want the locale override.
            let script = crate::session::emulation_overrides::restore_touch_points_script();
            if let Err(error) = runtime::evaluate(&self.client, &self.session_id, &script).await {
                tracing::warn!(target: "flashbrowse_core::session", %error, "could not give the page its own touch point count back");
            }
        }
        self.media_emulation = state.clone();
        Ok(())
    }
}

impl BidiSession {
    /// Apply the media, offline and touch overrides in Firefox.
    ///
    /// Firefox 161 answers no WebDriver BiDi command for any of them, so
    /// each one fails with an explicit error.
    pub(super) async fn apply_media_emulation(
        &mut self,
        state: &MediaEmulation,
    ) -> Result<(), CoreError> {
        if state.color_scheme.is_some() {
            return Err(unsupported("color scheme"));
        }
        if state.reduced_motion.is_some() {
            return Err(unsupported("reduced motion"));
        }
        if state.forced_colors.is_some() {
            return Err(unsupported("forced colors"));
        }
        if state.offline {
            return Err(unsupported("offline network"));
        }
        if state.touch.is_some() {
            return Err(unsupported("touch"));
        }
        self.media_emulation = state.clone();
        Ok(())
    }
}

impl EngineSession {
    /// Apply the media, offline and touch overrides and remember them.
    ///
    /// The remembered state is applied again after a tab switch and after a
    /// fresh attach, because these overrides belong to the browser session
    /// and not to the page.
    pub async fn set_media_emulation(&mut self, state: MediaEmulation) -> Result<(), CoreError> {
        match &mut self.backend {
            SessionBackend::Cdp(session) => session.apply_media_emulation(&state).await?,
            SessionBackend::Bidi(session) => session.apply_media_emulation(&state).await?,
        }
        Ok(())
    }

    /// The media, offline and touch overrides the session carries.
    pub fn media_emulation(&self) -> &MediaEmulation {
        match &self.backend {
            SessionBackend::Cdp(session) => &session.media_emulation,
            SessionBackend::Bidi(session) => &session.media_emulation,
        }
    }

    /// Remove every media, offline and touch override.
    pub async fn reset_media_emulation(&mut self) -> Result<(), CoreError> {
        self.set_media_emulation(MediaEmulation::default()).await
    }
}
