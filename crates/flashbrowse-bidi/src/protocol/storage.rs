//! WebDriver BiDi `storage` domain (`getCookies`, `setCookie`, `deleteCookies`).

use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

use crate::error::BidiError;
use crate::transport::BidiClient;

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CookieValue {
    #[serde(rename = "type")]
    pub kind: String,
    pub value: String,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BidiCookie {
    pub name: String,
    pub value: CookieValue,
    pub domain: String,
    pub path: String,
    #[serde(default)]
    pub size: Option<u64>,
    #[serde(default)]
    pub http_only: bool,
    #[serde(default)]
    pub secure: bool,
    #[serde(default)]
    pub same_site: Option<String>,
    #[serde(default)]
    pub expiry: Option<f64>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct GetCookiesResponse {
    cookies: Vec<BidiCookie>,
}

/// The filter that narrows a cookie listing or a cookie deletion.
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CookieFilter {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub domain: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
}

/// The cookies that match the filter.
pub(crate) async fn get_cookies_filtered(
    client: &BidiClient,
    filter: &CookieFilter,
    user_context: Option<&str>,
) -> Result<Vec<BidiCookie>, BidiError> {
    let mut filter_params = Map::new();
    if let Some(name) = filter.name.as_ref() {
        filter_params.insert("name".into(), json!(name));
    }
    if let Some(domain) = filter.domain.as_ref() {
        filter_params.insert("domain".into(), json!(domain));
    }
    if let Some(path) = filter.path.as_ref() {
        filter_params.insert("path".into(), json!(path));
    }
    let mut params = Map::new();
    if !filter_params.is_empty() {
        params.insert("filter".into(), Value::Object(filter_params));
    }
    if let Some(uc) = user_context {
        params.insert(
            "partition".into(),
            json!({ "type": "storageKey", "userContext": uc }),
        );
    }
    let res: GetCookiesResponse = client
        .send_typed("storage.getCookies", &Value::Object(params))
        .await?;
    Ok(res.cookies)
}

/// Delete the cookies that match the filter. An empty filter deletes every
/// cookie of the partition.
pub async fn delete_cookies_filtered(
    client: &BidiClient,
    filter: &CookieFilter,
    user_context: Option<&str>,
) -> Result<(), BidiError> {
    let mut params = Map::new();
    let mut filter_params = Map::new();
    if let Some(name) = filter.name.as_ref() {
        filter_params.insert("name".into(), json!(name));
    }
    if let Some(domain) = filter.domain.as_ref() {
        filter_params.insert("domain".into(), json!(domain));
    }
    if let Some(path) = filter.path.as_ref() {
        filter_params.insert("path".into(), json!(path));
    }
    if let Some(url) = filter.url.as_ref() {
        filter_params.insert("url".into(), json!(url));
    }
    if !filter_params.is_empty() {
        params.insert("filter".into(), Value::Object(filter_params));
    }
    if let Some(uc) = user_context {
        params.insert(
            "partition".into(),
            json!({ "type": "storageKey", "userContext": uc }),
        );
    }
    let _: Value = client
        .send("storage.deleteCookies", Value::Object(params))
        .await?;
    Ok(())
}
pub async fn get_cookies(
    client: &BidiClient,
    user_context: Option<&str>,
) -> Result<Vec<BidiCookie>, BidiError> {
    let mut params = Map::new();
    if let Some(uc) = user_context {
        params.insert(
            "partition".into(),
            json!({ "type": "storageKey", "userContext": uc }),
        );
    }
    let res: GetCookiesResponse = client
        .send_typed("storage.getCookies", &Value::Object(params))
        .await?;
    Ok(res.cookies)
}

pub async fn set_cookie(
    client: &BidiClient,
    cookie: Value,
    user_context: Option<&str>,
) -> Result<(), BidiError> {
    let mut params = Map::from_iter([("cookie".into(), cookie)]);
    if let Some(uc) = user_context {
        params.insert(
            "partition".into(),
            json!({ "type": "storageKey", "userContext": uc }),
        );
    }
    let _: Value = client
        .send("storage.setCookie", Value::Object(params))
        .await?;
    Ok(())
}

pub async fn delete_cookies(
    client: &BidiClient,
    user_context: Option<&str>,
) -> Result<(), BidiError> {
    let mut params = Map::new();
    if let Some(uc) = user_context {
        params.insert(
            "partition".into(),
            json!({ "type": "storageKey", "userContext": uc }),
        );
    }
    let _: Value = client
        .send("storage.deleteCookies", Value::Object(params))
        .await?;
    Ok(())
}
