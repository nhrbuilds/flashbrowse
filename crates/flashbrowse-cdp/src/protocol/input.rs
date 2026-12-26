//! `Input` domain types (dispatchMouseEvent, dispatchKeyEvent, insertText).

use serde::Serialize;

use crate::error::CdpError;
use crate::transport::CdpClient;

/// Params for `Input.dispatchMouseEvent`.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DispatchMouseEventParams {
    #[serde(rename = "type")]
    pub type_: String,
    pub x: f64,
    pub y: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub button: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub buttons: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub click_count: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub delta_x: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub delta_y: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub modifiers: Option<i64>,
}

/// Params for `Input.insertText`.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct InsertTextParams {
    pub text: String,
}

/// Params for `Input.dispatchKeyEvent`.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DispatchKeyEventParams {
    #[serde(rename = "type")]
    pub type_: String,
    pub key: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub modifiers: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub windows_virtual_key_code: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub native_virtual_key_code: Option<i64>,
    /// Text the key produces (`Input.dispatchKeyEvent` inserts it on keyDown).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
}

/// Params for `Input.synthesizeScrollGesture`.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SynthesizeScrollGestureParams {
    pub x: f64,
    pub y: f64,
    pub x_distance: f64,
    pub y_distance: f64,
}

/// `Input.synthesizeScrollGesture` - scroll the page when `mouseWheel` is unreliable.
pub async fn synthesize_scroll_gesture(
    client: &CdpClient,
    session_id: &str,
    params: &SynthesizeScrollGestureParams,
) -> Result<(), CdpError> {
    let _: serde_json::Value = client
        .send_typed(Some(session_id), "Input.synthesizeScrollGesture", params)
        .await?;
    Ok(())
}

/// Dispatch a mouse event (`mouseMoved` | `mousePressed` | `mouseReleased` | `mouseWheel`).
pub async fn dispatch_mouse_event(
    client: &CdpClient,
    session_id: &str,
    params: &DispatchMouseEventParams,
) -> Result<(), CdpError> {
    let _: serde_json::Value = client
        .send_typed(Some(session_id), "Input.dispatchMouseEvent", params)
        .await?;
    Ok(())
}

/// One touch point of a touch event.
#[derive(Debug, Clone, Serialize)]
pub struct TouchPoint {
    pub x: f64,
    pub y: f64,
}

/// Params for `Input.dispatchTouchEvent`.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DispatchTouchEventParams {
    #[serde(rename = "type")]
    pub type_: String,
    pub touch_points: Vec<TouchPoint>,
}

/// `Input.dispatchTouchEvent` - a touch start, move, end or cancel.
pub async fn dispatch_touch_event(
    client: &CdpClient,
    session_id: &str,
    params: &DispatchTouchEventParams,
) -> Result<(), CdpError> {
    let _: serde_json::Value = client
        .send_typed(Some(session_id), "Input.dispatchTouchEvent", params)
        .await?;
    Ok(())
}
/// `Input.insertText` - synthetic text entry (fill).
pub async fn insert_text(client: &CdpClient, session_id: &str, text: &str) -> Result<(), CdpError> {
    let _: serde_json::Value = client
        .send_typed(
            Some(session_id),
            "Input.insertText",
            &InsertTextParams {
                text: text.to_string(),
            },
        )
        .await?;
    Ok(())
}

/// `Input.dispatchKeyEvent` (press_key, Ctrl+A clear, etc).
pub async fn dispatch_key_event(
    client: &CdpClient,
    session_id: &str,
    params: &DispatchKeyEventParams,
) -> Result<(), CdpError> {
    let _: serde_json::Value = client
        .send_typed(Some(session_id), "Input.dispatchKeyEvent", params)
        .await?;
    Ok(())
}
