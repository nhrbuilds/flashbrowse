//! `Page` domain types (navigate, addScriptToEvaluateOnNewDocument, lifecycle).

use serde::{Deserialize, Serialize};

use crate::error::CdpError;
use crate::transport::{CdpClient, STARTUP_TIMEOUT};

/// Params for `Page.navigate`.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct NavigateParams {
    pub url: String,
}

/// Response of `Page.navigate`.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NavigateResponse {
    pub frame_id: String,
    #[serde(default)]
    pub loader_id: Option<String>,
    /// The network error of a failed navigation, for example
    /// `net::ERR_INTERNET_DISCONNECTED`. Absent when the navigation started.
    #[serde(default)]
    pub error_text: Option<String>,
}

/// Params for `Page.addScriptToEvaluateOnNewDocument`.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct AddScriptParams {
    pub source: String,
}

/// Response of `Page.addScriptToEvaluateOnNewDocument`.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AddScriptResponse {
    #[serde(default)]
    pub identifier: Option<String>,
}

/// Clip region for `Page.captureScreenshot`.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Viewport {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
    pub scale: f64,
}

/// Params for `Page.captureScreenshot`.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct CaptureScreenshotParams {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub format: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub capture_beyond_viewport: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub clip: Option<Viewport>,
}

/// Response of `Page.captureScreenshot` (base64-encoded PNG when format=png).
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CaptureScreenshotResponse {
    pub data: String,
}

/// `Page.navigate` within a flattened session.
pub async fn navigate(
    client: &CdpClient,
    session_id: &str,
    url: &str,
) -> Result<NavigateResponse, CdpError> {
    client
        .send_typed(
            Some(session_id),
            "Page.navigate",
            &NavigateParams {
                url: url.to_string(),
            },
        )
        .await
}

/// Entry from `Page.getNavigationHistory`.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NavigationEntry {
    pub id: i64,
    #[serde(default)]
    pub url: String,
    #[serde(default)]
    pub title: String,
}

/// Response of `Page.getNavigationHistory`.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GetNavigationHistoryResponse {
    pub current_index: usize,
    #[serde(default)]
    pub entries: Vec<NavigationEntry>,
}

/// `Page.getNavigationHistory` for back/forward navigation.
pub async fn get_navigation_history(
    client: &CdpClient,
    session_id: &str,
) -> Result<GetNavigationHistoryResponse, CdpError> {
    client
        .send_typed(
            Some(session_id),
            "Page.getNavigationHistory",
            &serde_json::json!({}),
        )
        .await
}

/// `Page.navigateToHistoryEntry`.
pub async fn navigate_to_history_entry(
    client: &CdpClient,
    session_id: &str,
    entry_id: i64,
) -> Result<(), CdpError> {
    let _: serde_json::Value = client
        .send(
            Some(session_id),
            "Page.navigateToHistoryEntry",
            serde_json::json!({ "entryId": entry_id }),
        )
        .await?;
    Ok(())
}

/// `Page.reload`.
pub async fn reload(
    client: &CdpClient,
    session_id: &str,
    ignore_cache: bool,
) -> Result<(), CdpError> {
    let _: serde_json::Value = client
        .send(
            Some(session_id),
            "Page.reload",
            serde_json::json!({ "ignoreCache": ignore_cache }),
        )
        .await?;
    Ok(())
}

/// `Page.addScriptToEvaluateOnNewDocument` (stealth injection before page scripts).
pub async fn add_script_on_new_document(
    client: &CdpClient,
    session_id: &str,
    source: &str,
) -> Result<AddScriptResponse, CdpError> {
    client
        .send_typed(
            Some(session_id),
            "Page.addScriptToEvaluateOnNewDocument",
            &AddScriptParams {
                source: source.to_string(),
            },
        )
        .await
}

/// `Page.enable`.
///
/// Both calls use [`STARTUP_TIMEOUT`]: this is the attach handshake, so it
/// carries the cold-start cost of the browser process rather than the cost of
/// one RPC, and on a loaded runner a healthy Chrome can take longer than the
/// per-call budget to answer it.
pub async fn enable(client: &CdpClient, session_id: &str) -> Result<(), CdpError> {
    let _: serde_json::Value = client
        .send_with_timeout(
            Some(session_id),
            "Page.enable",
            serde_json::json!({}),
            STARTUP_TIMEOUT,
        )
        .await?;
    // Lifecycle events are opt-in: without this, `Page.lifecycleEvent` never
    // fires and every navigation would wait for the full timeout.
    let _: serde_json::Value = client
        .send_with_timeout(
            Some(session_id),
            "Page.setLifecycleEventsEnabled",
            serde_json::json!({ "enabled": true }),
            STARTUP_TIMEOUT,
        )
        .await?;
    Ok(())
}

/// Set this page's download destination and enable progress notifications.
pub async fn set_download_behavior(
    client: &CdpClient,
    session_id: &str,
    download_path: &str,
) -> Result<(), CdpError> {
    let _: serde_json::Value = client
        .send(
            Some(session_id),
            "Page.setDownloadBehavior",
            serde_json::json!({
                "behavior": "allow",
                "downloadPath": download_path,
                "eventsEnabled": true,
            }),
        )
        .await?;
    Ok(())
}

/// Frame metadata in `Page.getFrameTree`.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FrameInfo {
    pub id: String,
    #[serde(default)]
    pub parent_id: Option<String>,
    #[serde(default)]
    pub url: String,
}

/// Recursive frame tree node returned by `Page.getFrameTree`.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FrameTree {
    pub frame: FrameInfo,
    #[serde(default)]
    pub child_frames: Vec<FrameTree>,
}

/// Response of `Page.getFrameTree`.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GetFrameTreeResponse {
    pub frame_tree: FrameTree,
}

/// `Page.getFrameTree` - inspect main and child frames.
pub async fn get_frame_tree(
    client: &CdpClient,
    session_id: &str,
) -> Result<GetFrameTreeResponse, CdpError> {
    client
        .send_typed(
            Some(session_id),
            "Page.getFrameTree",
            &serde_json::json!({}),
        )
        .await
}

/// `Page.captureScreenshot`.
pub async fn capture_screenshot(
    client: &CdpClient,
    session_id: &str,
    full_page: bool,
) -> Result<CaptureScreenshotResponse, CdpError> {
    capture_screenshot_clipped(client, session_id, full_page, None).await
}
/// `Page.captureScreenshot` with an optional element clip viewport.
pub async fn capture_screenshot_clipped(
    client: &CdpClient,
    session_id: &str,
    full_page: bool,
    clip: Option<Viewport>,
) -> Result<CaptureScreenshotResponse, CdpError> {
    client
        .send_typed(
            Some(session_id),
            "Page.captureScreenshot",
            &CaptureScreenshotParams {
                format: Some("png".to_string()),
                capture_beyond_viewport: Some(full_page),
                clip,
            },
        )
        .await
}

/// A viewport rectangle in `Page.getLayoutMetrics`.
#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LayoutViewport {
    /// Horizontal offset of the viewport within the document, in CSS pixels.
    #[serde(default)]
    pub page_x: f64,
    /// Vertical offset of the viewport within the document, in CSS pixels.
    #[serde(default)]
    pub page_y: f64,
    #[serde(default)]
    pub client_width: f64,
    #[serde(default)]
    pub client_height: f64,
}

/// Response of `Page.getLayoutMetrics`.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GetLayoutMetricsResponse {
    #[serde(default)]
    pub layout_viewport: Option<LayoutViewport>,
    #[serde(default)]
    pub visual_viewport: Option<LayoutViewport>,
}

/// `Page.getLayoutMetrics` - the offset of the visual viewport inside the
/// document.
///
/// `Page.captureScreenshot` clips are **document** relative while
/// `DOM.getBoxModel` quads are **viewport** relative, so a capture needs this
/// offset to convert one into the other. `visualViewport` is preferred because
/// it also accounts for pinch zoom; `layoutViewport` is the fallback.
pub async fn get_layout_metrics(
    client: &CdpClient,
    session_id: &str,
) -> Result<GetLayoutMetricsResponse, CdpError> {
    client
        .send_typed(
            Some(session_id),
            "Page.getLayoutMetrics",
            &serde_json::json!({}),
        )
        .await
}

/// Params for `Page.printToPDF`.
///
/// Paper dimensions and margins are in inches. When `prefer_css_page_size` is
/// set, Chromium takes the sheet size from the page's `@page` rule and ignores
/// `paper_width`/`paper_height`.
///
/// This is the stable parameter struct from earlier flashbrowse releases.
/// Extended paper layout options live in [`PrintToPdfParamsWithLayout`] so
/// adding them does not break callers that construct this public struct.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PrintToPdfParams {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub landscape: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub print_background: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scale: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub paper_width: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub paper_height: Option<f64>,
}

/// Extended `Page.printToPDF` parameters with margins and CSS page-size choice.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PrintToPdfParamsWithLayout {
    #[serde(flatten)]
    pub params: PrintToPdfParams,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub margin_top: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub margin_right: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub margin_bottom: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub margin_left: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[serde(rename = "preferCSSPageSize")]
    pub prefer_css_page_size: Option<bool>,
}

/// Response of `Page.printToPDF` (base64-encoded PDF bytes).
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PrintToPdfResponse {
    pub data: String,
}

/// `Page.printToPDF`.
pub async fn print_to_pdf(
    client: &CdpClient,
    session_id: &str,
    params: &PrintToPdfParams,
) -> Result<PrintToPdfResponse, CdpError> {
    client
        .send_typed(Some(session_id), "Page.printToPDF", params)
        .await
}

/// `Page.printToPDF` with extended paper layout options.
pub async fn print_to_pdf_with_layout(
    client: &CdpClient,
    session_id: &str,
    params: &PrintToPdfParamsWithLayout,
) -> Result<PrintToPdfResponse, CdpError> {
    client
        .send_typed(Some(session_id), "Page.printToPDF", params)
        .await
}
