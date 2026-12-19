//! `CSS` domain helpers used by faithful-render font recovery.

use serde::Deserialize;

use crate::error::CdpError;
use crate::transport::CdpClient;

/// Metadata for an active stylesheet reported by `CSS.styleSheetAdded`.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct StyleSheetHeader {
    pub style_sheet_id: String,
}

/// Text returned by `CSS.getStyleSheetText`.
#[derive(Debug, Deserialize)]
pub struct StyleSheetText {
    pub text: String,
}

/// Enable CSS inspection and stylesheet events for a target session.
pub async fn enable(client: &CdpClient, session_id: &str) -> Result<(), CdpError> {
    let _: serde_json::Value = client
        .send(Some(session_id), "CSS.enable", serde_json::json!({}))
        .await?;
    Ok(())
}

/// Disable CSS inspection for a target session.
pub async fn disable(client: &CdpClient, session_id: &str) -> Result<(), CdpError> {
    let _: serde_json::Value = client
        .send(Some(session_id), "CSS.disable", serde_json::json!({}))
        .await?;
    Ok(())
}

/// Read stylesheet text, including cross-origin stylesheets.
pub async fn get_style_sheet_text(
    client: &CdpClient,
    session_id: &str,
    style_sheet_id: &str,
) -> Result<StyleSheetText, CdpError> {
    client
        .send_typed(
            Some(session_id),
            "CSS.getStyleSheetText",
            &serde_json::json!({ "styleSheetId": style_sheet_id }),
        )
        .await
}

/// Replace stylesheet text while preserving every resource URL.
pub async fn set_style_sheet_text(
    client: &CdpClient,
    session_id: &str,
    style_sheet_id: &str,
    text: &str,
) -> Result<(), CdpError> {
    let _: serde_json::Value = client
        .send(
            Some(session_id),
            "CSS.setStyleSheetText",
            serde_json::json!({ "styleSheetId": style_sheet_id, "text": text }),
        )
        .await?;
    Ok(())
}
