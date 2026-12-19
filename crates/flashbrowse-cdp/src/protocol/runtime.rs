//! `Runtime` domain types (evaluate, callFunctionOn).

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::error::CdpError;
use crate::transport::CdpClient;

/// `Runtime.enable` - required for `Runtime.consoleAPICalled` and `Runtime.exceptionThrown`.
pub async fn enable(client: &CdpClient, session_id: &str) -> Result<(), CdpError> {
    let _: Value = client
        .send(Some(session_id), "Runtime.enable", serde_json::json!({}))
        .await?;
    Ok(())
}

/// Params for `Runtime.evaluate`.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct EvaluateParams {
    pub expression: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub await_promise: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub return_by_value: Option<bool>,
}

/// One argument for `Runtime.callFunctionOn`.
///
/// The wire type is a `CallArgument`: a JSON **object** carrying the value
/// under a `value` key, not the bare value. Sending `["France"]` instead of
/// `[{"value":"France"}]` is rejected by Chrome with
/// `-32602 Invalid parameters (CBOR: map start expected)`, because the CDP
/// deserializer expects a map per argument.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CallArgument {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub value: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unserializable_value: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub object_id: Option<String>,
}

impl CallArgument {
    /// A by-value argument, the common case (strings, numbers, booleans).
    ///
    /// Takes the value as-is: a `Value::String` is sent as a JSON string, so a
    /// caller must not pre-encode it with `serde_json::to_string`, which would
    /// deliver the surrounding quotes to the page.
    pub fn value(value: impl Into<Value>) -> Self {
        Self {
            value: Some(value.into()),
            unserializable_value: None,
            object_id: None,
        }
    }
}

/// Params for `Runtime.callFunctionOn`.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct CallFunctionOnParams {
    pub function_declaration: String,
    pub object_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub arguments: Option<Vec<CallArgument>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub return_by_value: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub await_promise: Option<bool>,
}

/// Runtime value wrapper.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RuntimeValue {
    #[serde(default)]
    pub r#type: Option<String>,
    #[serde(default)]
    pub value: Option<Value>,
    #[serde(default)]
    pub description: Option<String>,
}

/// Response of `Runtime.evaluate`.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EvaluateResponse {
    pub result: RuntimeValue,
    #[serde(default)]
    pub exception_details: Option<Value>,
}

/// Response of `Runtime.callFunctionOn`.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CallFunctionOnResponse {
    pub result: RuntimeValue,
    #[serde(default)]
    pub exception_details: Option<Value>,
}

/// `Runtime.evaluate` with `returnByValue: true` (markdown extraction, URL/title).
///
/// Does not await promises: a returned promise is reported as its `Promise`
/// object rather than its resolved value. Use [`evaluate_awaiting_promise`]
/// for an expression that must settle before the result is read.
pub async fn evaluate(
    client: &CdpClient,
    session_id: &str,
    expression: &str,
) -> Result<EvaluateResponse, CdpError> {
    evaluate_with_await(client, session_id, expression, false).await
}

/// `Runtime.evaluate` that resolves a returned promise before returning.
///
/// Chrome resolves the promise and reports its value (or the rejection) in
/// `result`/`exceptionDetails`. Bounded by the same 15 s `CALL_TIMEOUT` as any
/// other CDP call, so a promise that never settles fails with `CdpError::Timeout`
/// instead of hanging the caller.
pub async fn evaluate_awaiting_promise(
    client: &CdpClient,
    session_id: &str,
    expression: &str,
) -> Result<EvaluateResponse, CdpError> {
    evaluate_with_await(client, session_id, expression, true).await
}

async fn evaluate_with_await(
    client: &CdpClient,
    session_id: &str,
    expression: &str,
    await_promise: bool,
) -> Result<EvaluateResponse, CdpError> {
    client
        .send_typed(
            Some(session_id),
            "Runtime.evaluate",
            &EvaluateParams {
                expression: expression.to_string(),
                await_promise: Some(await_promise),
                return_by_value: Some(true),
            },
        )
        .await
}

/// `Runtime.callFunctionOn` - run a function against a resolved JS object.
///
/// `args` are the JavaScript values to pass, as-is: pass `json!("France")` for
/// the string `France`. Each is wrapped into a [`CallArgument`] internally, so
/// a caller never builds the `{"value": ...}` envelope and cannot send a bare
/// value that Chrome rejects. Do not pre-encode a string with
/// `serde_json::to_string`; that delivers the surrounding quotes to the page.
///
/// Does not await promises: a returned promise is reported as its `Promise`
/// object rather than its resolved value. Use
/// [`call_function_on_awaiting_promise`] when the function must settle first.
pub fn call_function_on<'a>(
    client: &'a CdpClient,
    session_id: &'a str,
    object_id: &'a str,
    function_declaration: &'a str,
    args: Vec<Value>,
) -> impl std::future::Future<Output = Result<CallFunctionOnResponse, CdpError>> + 'a {
    call_function_on_with_await(
        client,
        session_id,
        object_id,
        function_declaration,
        args,
        false,
    )
}

/// `Runtime.callFunctionOn` that resolves a returned promise before returning.
///
/// Arguments behave exactly as in [`call_function_on`].
///
/// Bounded by the same 15 s `CALL_TIMEOUT` as any other CDP call, so a promise
/// that never settles fails with `CdpError::Timeout` instead of hanging.
pub(crate) fn call_function_on_awaiting_promise<'a>(
    client: &'a CdpClient,
    session_id: &'a str,
    object_id: &'a str,
    function_declaration: &'a str,
    args: Vec<Value>,
) -> impl std::future::Future<Output = Result<CallFunctionOnResponse, CdpError>> + 'a {
    call_function_on_with_await(
        client,
        session_id,
        object_id,
        function_declaration,
        args,
        true,
    )
}

fn call_function_on_with_await<'a>(
    client: &'a CdpClient,
    session_id: &'a str,
    object_id: &'a str,
    function_declaration: &'a str,
    args: Vec<Value>,
    await_promise: bool,
) -> impl std::future::Future<Output = Result<CallFunctionOnResponse, CdpError>> + 'a {
    let args = if let Some(error) = args
        .iter()
        .find_map(|value| crate::transport::validate_json_depth(value).err())
    {
        for value in args {
            crate::transport::drop_json_iteratively(value);
        }
        Err(error)
    } else {
        Ok(args)
    };
    async move {
        client
            .send_typed(
                Some(session_id),
                "Runtime.callFunctionOn",
                &CallFunctionOnParams {
                    function_declaration: function_declaration.to_string(),
                    object_id: object_id.to_string(),
                    arguments: Some(args?.into_iter().map(CallArgument::value).collect()),
                    return_by_value: Some(true),
                    await_promise: Some(await_promise),
                },
            )
            .await
    }
}

#[cfg(all(test, unix))]
mod tests {
    #[tokio::test]
    async fn deeply_nested_function_arguments_are_rejected_and_dropped_safely() {
        let (writer, _peer_reader) = tokio::io::duplex(128);
        let (_peer_writer, reader) = tokio::io::duplex(128);
        let client = crate::CdpClient::connect_pipe(reader, writer)
            .await
            .unwrap();
        let value = (0..10_000).fold(serde_json::Value::Null, |value, _| {
            serde_json::Value::Array(vec![value])
        });
        let result =
            super::call_function_on(&client, "session", "object", "() => null", vec![value]).await;
        assert!(result.is_err());
        let value = (0..10_000).fold(serde_json::Value::Null, |value, _| {
            serde_json::Value::Array(vec![value])
        });
        drop(super::call_function_on(
            &client,
            "session",
            "object",
            "() => null",
            vec![value],
        ));
    }

    /// A `CallArgument` must serialize as an object with a `value` key.
    ///
    /// This is the wire shape Chrome enforces. Sending a bare value makes it
    /// reject the call with `-32602 Invalid parameters (CBOR: map start
    /// expected)`, which silently broke `browser_act {action: "select"}`: the
    /// only action that passes an argument.
    #[test]
    fn call_argument_serializes_as_an_object_not_a_bare_value() {
        let json = serde_json::to_value(super::CallArgument::value("France")).unwrap();
        assert_eq!(json, serde_json::json!({ "value": "France" }));
        assert!(
            json.is_object(),
            "an argument must be a map, not a bare value"
        );
        // The optional branches must not appear when unset.
        let obj = json.as_object().unwrap();
        assert!(!obj.contains_key("unserializableValue"));
        assert!(!obj.contains_key("objectId"));
    }

    /// A string argument arrives at the page unquoted.
    ///
    /// Locks this helper's contract: it takes the value as-is, so a caller must
    /// not pre-encode it. The second half of the `select` bug (a caller that
    /// did pre-encode with `serde_json::to_string`, delivering the quotes to
    /// the page) is guarded by `flashbrowse-core`'s `select_action.rs`, which
    /// reads the option's value back from the page; this test cannot see that
    /// caller and would pass even if the encoding returned.
    #[test]
    fn string_argument_is_not_pre_encoded() {
        let json = serde_json::to_value(super::CallArgument::value("France")).unwrap();
        assert_eq!(
            json["value"], "France",
            "the value must be the string France, not its JSON encoding"
        );
        assert_ne!(json["value"], "\"France\"");
    }

    /// The params struct sends `arguments` as a list of maps.
    #[test]
    fn params_send_arguments_as_call_argument_objects() {
        let params = super::CallFunctionOnParams {
            function_declaration: "function(a, b) {}".to_string(),
            object_id: "obj".to_string(),
            arguments: Some(vec![
                super::CallArgument::value("France"),
                super::CallArgument::value(7),
            ]),
            return_by_value: Some(true),
            await_promise: Some(false),
        };
        let json = serde_json::to_value(&params).unwrap();
        assert_eq!(
            json["arguments"],
            serde_json::json!([{ "value": "France" }, { "value": 7 }])
        );
    }

    /// With no arguments the key is omitted entirely, not sent as `[]`.
    #[test]
    fn params_omit_arguments_when_empty() {
        let params = super::CallFunctionOnParams {
            function_declaration: "function() {}".to_string(),
            object_id: "obj".to_string(),
            arguments: None,
            return_by_value: Some(true),
            await_promise: Some(false),
        };
        let json = serde_json::to_value(&params).unwrap();
        assert!(json.get("arguments").is_none());
    }
}
