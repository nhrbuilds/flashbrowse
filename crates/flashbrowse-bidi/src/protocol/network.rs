//! WebDriver BiDi `network` domain.

use std::collections::HashMap;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::error::BidiError;
use crate::transport::BidiClient;

#[derive(Debug, Clone, Deserialize)]
struct AddInterceptResult {
    intercept: String,
}

#[derive(Debug, Clone, Deserialize)]
struct AddDataCollectorResult {
    collector: String,
}

#[derive(Debug, Clone, Deserialize)]
struct GetDataResult {
    bytes: BytesValue,
}

#[derive(Debug, Clone, Deserialize)]
struct BytesValue {
    #[serde(rename = "type")]
    pub kind: String,
    pub value: String,
}

#[derive(Debug, Clone, Serialize)]
pub(crate) struct NetworkHeader {
    pub name: String,
    pub value: HeaderBytesValue,
}

#[derive(Debug, Clone, Serialize)]
pub(crate) struct HeaderBytesValue {
    #[serde(rename = "type")]
    pub kind: String,
    pub value: String,
}

pub async fn add_intercept(
    client: &BidiClient,
    phases: &[&str],
    contexts: Option<&[&str]>,
) -> Result<String, BidiError> {
    let mut params = serde_json::Map::from_iter([("phases".into(), json!(phases))]);
    if let Some(contexts) = contexts {
        params.insert("contexts".into(), json!(contexts));
    }
    let res: AddInterceptResult = client
        .send_typed("network.addIntercept", &Value::Object(params))
        .await?;
    Ok(res.intercept)
}

pub async fn remove_intercept(client: &BidiClient, intercept: &str) -> Result<(), BidiError> {
    let _: Value = client
        .send("network.removeIntercept", json!({ "intercept": intercept }))
        .await?;
    Ok(())
}

pub async fn continue_request(client: &BidiClient, request: &str) -> Result<(), BidiError> {
    let _: Value = client
        .send("network.continueRequest", json!({ "request": request }))
        .await?;
    Ok(())
}

pub async fn fail_request(client: &BidiClient, request: &str) -> Result<(), BidiError> {
    let _: Value = client
        .send("network.failRequest", json!({ "request": request }))
        .await?;
    Ok(())
}

pub async fn provide_response(
    client: &BidiClient,
    request: &str,
    status_code: u16,
    reason_phrase: &str,
    content_type: &str,
    body: &str,
) -> Result<(), BidiError> {
    let headers = vec![json!({
        "name": "Content-Type",
        "value": { "type": "string", "value": content_type },
    })];
    let _: Value = client
        .send(
            "network.provideResponse",
            json!({
                "request": request,
                "statusCode": status_code,
                "reasonPhrase": reason_phrase,
                "headers": headers,
                "body": { "type": "string", "value": body },
            }),
        )
        .await?;
    Ok(())
}

pub async fn set_extra_headers(
    client: &BidiClient,
    contexts: Option<&[&str]>,
    headers: &HashMap<String, String>,
) -> Result<(), BidiError> {
    let encoded: Vec<Value> = headers
        .iter()
        .map(|(name, value)| {
            json!({
                "name": name,
                "value": { "type": "string", "value": value },
            })
        })
        .collect();
    let mut params = serde_json::Map::from_iter([("headers".into(), Value::Array(encoded))]);
    if let Some(contexts) = contexts {
        params.insert("contexts".into(), json!(contexts));
    }
    let _: Value = client
        .send("network.setExtraHeaders", Value::Object(params))
        .await?;
    Ok(())
}

pub async fn set_cache_behavior(
    client: &BidiClient,
    behavior: &str,
    contexts: Option<&[&str]>,
) -> Result<(), BidiError> {
    let mut params = serde_json::Map::from_iter([("cacheBehavior".into(), json!(behavior))]);
    if let Some(contexts) = contexts {
        params.insert("contexts".into(), json!(contexts));
    }
    let _: Value = client
        .send("network.setCacheBehavior", Value::Object(params))
        .await?;
    Ok(())
}

pub async fn add_data_collector(
    client: &BidiClient,
    max_encoded_data_size: u64,
    user_contexts: Option<&[&str]>,
) -> Result<String, BidiError> {
    let mut params = serde_json::Map::from_iter([
        ("dataTypes".into(), json!(["response"])),
        ("maxEncodedDataSize".into(), json!(max_encoded_data_size)),
    ]);
    if let Some(ucs) = user_contexts {
        params.insert("userContexts".into(), json!(ucs));
    }
    let res: AddDataCollectorResult = client
        .send_typed("network.addDataCollector", &Value::Object(params))
        .await?;
    Ok(res.collector)
}

pub async fn get_data(
    client: &BidiClient,
    request: &str,
    data_type: &str,
) -> Result<(String, bool), BidiError> {
    let res: GetDataResult = client
        .send_typed(
            "network.getData",
            &json!({
                "request": request,
                "dataType": data_type,
            }),
        )
        .await?;
    Ok((res.bytes.value, res.bytes.kind == "base64"))
}
