//! `Network` domain types (enable, setBlockedURLs, setExtraHTTPHeaders).

use std::collections::HashMap;

use serde::{Deserialize, Serialize};

use crate::error::CdpError;
use crate::transport::CdpClient;

/// Params for `Network.setBlockedURLs`.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SetBlockedURLsParams {
    pub urls: Vec<String>,
}

/// `Network.enable`.
pub async fn enable(client: &CdpClient, session_id: &str) -> Result<(), CdpError> {
    let _: serde_json::Value = client
        .send(Some(session_id), "Network.enable", serde_json::json!({}))
        .await?;
    Ok(())
}

/// `Network.domain` enable without `sessionId` (browser-level)? Not used -
/// session enable is sufficient for flattened tabs.
pub async fn set_blocked_urls(
    client: &CdpClient,
    session_id: &str,
    urls: Vec<String>,
) -> Result<(), CdpError> {
    let _: serde_json::Value = client
        .send_typed(
            Some(session_id),
            "Network.setBlockedURLs",
            &SetBlockedURLsParams { urls },
        )
        .await?;
    Ok(())
}

/// `Network.setExtraHTTPHeaders` - send additional HTTP headers on every request in this session.
pub async fn set_extra_http_headers(
    client: &CdpClient,
    session_id: &str,
    headers: &HashMap<String, String>,
) -> Result<(), CdpError> {
    let _: serde_json::Value = client
        .send(
            Some(session_id),
            "Network.setExtraHTTPHeaders",
            serde_json::json!({ "headers": headers }),
        )
        .await?;
    Ok(())
}

/// One cookie as the browser reports it.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CdpCookie {
    pub name: String,
    pub value: String,
    #[serde(default)]
    pub domain: String,
    #[serde(default)]
    pub path: String,
    #[serde(default)]
    pub secure: bool,
    #[serde(default)]
    pub http_only: bool,
    #[serde(default)]
    pub same_site: Option<String>,
    #[serde(default)]
    pub expires: f64,
}

/// Response of the cookie listing commands.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct CookiesResponse {
    #[serde(default)]
    pub cookies: Vec<CdpCookie>,
}

/// Params for the cookie setting command.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SetCookieParams {
    pub name: String,
    pub value: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub domain: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub secure: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub http_only: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub same_site: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expires: Option<f64>,
}

/// Params for the cookie deletion command.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DeleteCookiesParams {
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub domain: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
}

/// Every cookie of the browser context.
pub async fn get_all_cookies(
    client: &CdpClient,
    session_id: &str,
) -> Result<Vec<CdpCookie>, CdpError> {
    let response: CookiesResponse = client
        .send_typed(
            Some(session_id),
            "Network.getAllCookies",
            &serde_json::json!({}),
        )
        .await?;
    Ok(response.cookies)
}

/// The cookies that apply to the given URLs.
pub async fn get_cookies(
    client: &CdpClient,
    session_id: &str,
    urls: &[String],
) -> Result<Vec<CdpCookie>, CdpError> {
    let response: CookiesResponse = client
        .send_typed(
            Some(session_id),
            "Network.getCookies",
            &serde_json::json!({ "urls": urls }),
        )
        .await?;
    Ok(response.cookies)
}

/// Set one cookie. Returns false when the browser refused it, for example
/// because the domain does not match the URL.
pub async fn set_cookie(
    client: &CdpClient,
    session_id: &str,
    params: SetCookieParams,
) -> Result<bool, CdpError> {
    let response: serde_json::Value = client
        .send_typed(Some(session_id), "Network.setCookie", &params)
        .await?;
    Ok(response
        .get("success")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false))
}

/// Delete the cookies that match the filter.
pub async fn delete_cookies(
    client: &CdpClient,
    session_id: &str,
    params: DeleteCookiesParams,
) -> Result<(), CdpError> {
    let _: serde_json::Value = client
        .send_typed(Some(session_id), "Network.deleteCookies", &params)
        .await?;
    Ok(())
}

/// Remove every cookie of the browser context, including the ones of other
/// origins.
pub async fn clear_browser_cookies(client: &CdpClient, session_id: &str) -> Result<(), CdpError> {
    let _: serde_json::Value = client
        .send_typed(
            Some(session_id),
            "Network.clearBrowserCookies",
            &serde_json::json!({}),
        )
        .await?;
    Ok(())
}

/// Params for `Network.emulateNetworkConditions`.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NetworkConditionsParams {
    pub offline: bool,
    pub latency: f64,
    pub download_throughput: f64,
    pub upload_throughput: f64,
}

/// `Network.emulateNetworkConditions` - change the network conditions of
/// the session. An offline session fails every request.
pub async fn emulate_network_conditions(
    client: &CdpClient,
    session_id: &str,
    params: &NetworkConditionsParams,
) -> Result<(), CdpError> {
    let _: serde_json::Value = client
        .send_typed(Some(session_id), "Network.emulateNetworkConditions", params)
        .await?;
    Ok(())
}
// Response of `Network.getResponseBody`.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GetResponseBodyResponse {
    pub body: String,
    #[serde(default)]
    pub base64_encoded: bool,
}

/// `Network.getResponseBody` - retrieve the captured body for a `requestId`.
pub async fn get_response_body(
    client: &CdpClient,
    session_id: &str,
    request_id: &str,
) -> Result<GetResponseBodyResponse, CdpError> {
    client
        .send_typed(
            Some(session_id),
            "Network.getResponseBody",
            &serde_json::json!({ "requestId": request_id }),
        )
        .await
}
