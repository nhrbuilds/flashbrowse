//! WebDriver BiDi `session` domain (`status`, `new`, `end`, `subscribe`).

use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::error::BidiError;
use crate::transport::BidiClient;

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct SessionStatus {
    pub ready: bool,
    pub message: String,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NewSessionResult {
    pub session_id: String,
    #[serde(default)]
    pub capabilities: serde_json::Value,
}

pub async fn status(client: &BidiClient) -> Result<SessionStatus, BidiError> {
    client.send_typed("session.status", &json!({})).await
}

/// Start a WebDriver BiDi session configured for programmatic prompt handling
/// (`unhandledPromptBehavior: { default: "ignore" }`) so prompt/alert/confirm
/// stays open for `browsingContext.handleUserPrompt`.
pub async fn new(client: &BidiClient) -> Result<NewSessionResult, BidiError> {
    new_with_timeout(client, crate::transport::CALL_TIMEOUT).await
}

/// Start a session with a custom timeout.
///
/// The browser is still starting when this runs, so the startup budget is
/// larger than the budget of a normal command.
pub async fn new_with_timeout(
    client: &BidiClient,
    timeout: std::time::Duration,
) -> Result<NewSessionResult, BidiError> {
    client
        .send_typed_with_timeout(
            "session.new",
            &json!({
                "capabilities": {
                    "alwaysMatch": {
                        "unhandledPromptBehavior": {
                            "default": "ignore"
                        }
                    }
                }
            }),
            timeout,
        )
        .await
}

pub async fn end(client: &BidiClient) -> Result<(), BidiError> {
    let _: serde_json::Value = client.send("session.end", json!({})).await?;
    Ok(())
}

pub async fn subscribe(
    client: &BidiClient,
    events: &[&str],
    contexts: Option<&[&str]>,
) -> Result<(), BidiError> {
    subscribe_with_timeout(client, events, contexts, crate::transport::CALL_TIMEOUT).await
}

/// Subscribe with a custom timeout.
pub async fn subscribe_with_timeout(
    client: &BidiClient,
    events: &[&str],
    contexts: Option<&[&str]>,
    timeout: std::time::Duration,
) -> Result<(), BidiError> {
    let mut params = serde_json::Map::from_iter([("events".into(), json!(events))]);
    if let Some(contexts) = contexts {
        params.insert("contexts".into(), json!(contexts));
    }
    let _: serde_json::Value = client
        .send_with_timeout(
            "session.subscribe",
            serde_json::Value::Object(params),
            timeout,
        )
        .await?;
    Ok(())
}

pub(crate) async fn unsubscribe(
    client: &BidiClient,
    events: &[&str],
    contexts: Option<&[&str]>,
) -> Result<(), BidiError> {
    let mut params = serde_json::Map::from_iter([("events".into(), json!(events))]);
    if let Some(contexts) = contexts {
        params.insert("contexts".into(), json!(contexts));
    }
    let _: serde_json::Value = client
        .send("session.unsubscribe", serde_json::Value::Object(params))
        .await?;
    Ok(())
}
