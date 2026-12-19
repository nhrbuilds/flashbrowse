//! WebDriver BiDi `browser` domain (`userContext`, downloads, `close`).

use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::error::BidiError;
use crate::transport::BidiClient;

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct UserContextInfo {
    pub user_context: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct GetUserContextsResponse {
    user_contexts: Vec<UserContextInfo>,
}

pub async fn create_user_context(client: &BidiClient) -> Result<String, BidiError> {
    let info: UserContextInfo = client
        .send_typed("browser.createUserContext", &json!({}))
        .await?;
    Ok(info.user_context)
}

pub(crate) async fn get_user_contexts(
    client: &BidiClient,
) -> Result<Vec<UserContextInfo>, BidiError> {
    let resp: GetUserContextsResponse = client
        .send_typed("browser.getUserContexts", &json!({}))
        .await?;
    Ok(resp.user_contexts)
}

pub async fn remove_user_context(client: &BidiClient, user_context: &str) -> Result<(), BidiError> {
    let _: serde_json::Value = client
        .send(
            "browser.removeUserContext",
            json!({ "userContext": user_context }),
        )
        .await?;
    Ok(())
}

pub async fn set_download_behavior(
    client: &BidiClient,
    destination_folder: &str,
    user_contexts: Option<&[&str]>,
) -> Result<(), BidiError> {
    let mut params = serde_json::Map::from_iter([(
        "downloadBehavior".into(),
        json!({
            "type": "allowed",
            "destinationFolder": destination_folder,
        }),
    )]);
    if let Some(ctxs) = user_contexts {
        params.insert("userContexts".into(), json!(ctxs));
    }
    let _: serde_json::Value = client
        .send(
            "browser.setDownloadBehavior",
            serde_json::Value::Object(params),
        )
        .await?;
    Ok(())
}

pub async fn close(client: &BidiClient) -> Result<(), BidiError> {
    let _: serde_json::Value = client.send("browser.close", json!({})).await?;
    Ok(())
}
