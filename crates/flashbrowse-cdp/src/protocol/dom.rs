//! `DOM` domain types (getBoxModel, scrollIntoViewIfNeeded, resolveNode).

use serde::{Deserialize, Serialize};

use crate::error::CdpError;
use crate::transport::CdpClient;

/// `DOM.enable`.
pub async fn enable(client: &CdpClient, session_id: &str) -> Result<(), CdpError> {
    let _: serde_json::Value = client
        .send(Some(session_id), "DOM.enable", serde_json::json!({}))
        .await?;
    Ok(())
}

/// Params for `DOM.getBoxModel`.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct GetBoxModelParams {
    pub backend_node_id: i64,
}

/// Box geometry returned by `DOM.getBoxModel`.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BoxModel {
    pub content: Vec<f64>,
    pub border: Vec<f64>,
    pub margin: Vec<f64>,
    pub padding: Vec<f64>,
    pub width: f64,
    pub height: f64,
}

/// Response of `DOM.getBoxModel`.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GetBoxModelResponse {
    pub model: BoxModel,
}

/// Params for `DOM.scrollIntoViewIfNeeded`.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ScrollIntoViewParams {
    pub backend_node_id: i64,
}

/// Params for `DOM.resolveNode` (backend node id -> JS remote object id).
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ResolveNodeParams {
    pub backend_node_id: i64,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SetFileInputFilesParams {
    pub files: Vec<String>,
    pub backend_node_id: i64,
}

/// Response of `DOM.resolveNode`.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResolveNodeResponse {
    pub object: RemoteObject,
}

/// Remote object handle.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RemoteObject {
    #[serde(default)]
    pub object_id: Option<String>,
    #[serde(default)]
    pub r#type: Option<String>,
}

/// `DOM.getBoxModel` - bounding-box coordinates for synthetic input.
pub async fn get_box_model(
    client: &CdpClient,
    session_id: &str,
    backend_node_id: i64,
) -> Result<GetBoxModelResponse, CdpError> {
    client
        .send_typed(
            Some(session_id),
            "DOM.getBoxModel",
            &GetBoxModelParams { backend_node_id },
        )
        .await
}

/// `DOM.scrollIntoViewIfNeeded`.
///
/// Propagates CDP errors to the caller. Callers that treat scroll as
/// best-effort (e.g. before `getBoxModel`) should log and proceed.
pub async fn scroll_into_view_if_needed(
    client: &CdpClient,
    session_id: &str,
    backend_node_id: i64,
) -> Result<(), CdpError> {
    let _: serde_json::Value = client
        .send_typed(
            Some(session_id),
            "DOM.scrollIntoViewIfNeeded",
            &ScrollIntoViewParams { backend_node_id },
        )
        .await?;
    Ok(())
}

/// Params for `DOM.getFrameOwner`.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct GetFrameOwnerParams {
    pub frame_id: String,
}

/// Response of `DOM.getFrameOwner`.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GetFrameOwnerResponse {
    #[serde(default)]
    pub backend_node_id: Option<i64>,
}

/// `DOM.getFrameOwner` - resolve the `<iframe>` element owning `frame_id`.
pub async fn get_frame_owner(
    client: &CdpClient,
    session_id: &str,
    frame_id: &str,
) -> Result<GetFrameOwnerResponse, CdpError> {
    client
        .send_typed(
            Some(session_id),
            "DOM.getFrameOwner",
            &GetFrameOwnerParams {
                frame_id: frame_id.to_string(),
            },
        )
        .await
}

/// The content document of a frame owner element, as a node id.
///
/// A frame that shares the process of its parent has no session of its own,
/// and a query on the parent document does not cross into it, so the content
/// document is what makes such a frame searchable. `None` means the element
/// owns no content document in this session, which is what a frame in another
/// process looks like from here.
pub async fn describe_frame_owner_content_document(
    client: &CdpClient,
    session_id: &str,
    owner_backend_node_id: i64,
) -> Result<Option<i64>, CdpError> {
    let value: serde_json::Value = client
        .send(
            Some(session_id),
            "DOM.describeNode",
            serde_json::json!({
                "backendNodeId": owner_backend_node_id,
                "depth": 1,
                "pierce": true,
            }),
        )
        .await?;
    Ok(value
        .get("node")
        .and_then(|node| node.get("contentDocument"))
        .and_then(|document| document.get("nodeId"))
        .and_then(serde_json::Value::as_i64))
}

/// `DOM.resolveNode` - turn a backend node id into a JS object handle.
pub async fn resolve_node(
    client: &CdpClient,
    session_id: &str,
    backend_node_id: i64,
) -> Result<ResolveNodeResponse, CdpError> {
    client
        .send_typed(
            Some(session_id),
            "DOM.resolveNode",
            &ResolveNodeParams { backend_node_id },
        )
        .await
}

/// Set files on a file input without opening the native chooser.
pub async fn set_file_input_files(
    client: &CdpClient,
    session_id: &str,
    backend_node_id: i64,
    files: Vec<String>,
) -> Result<(), CdpError> {
    let _: serde_json::Value = client
        .send_typed(
            Some(session_id),
            "DOM.setFileInputFiles",
            &SetFileInputFilesParams {
                files,
                backend_node_id,
            },
        )
        .await?;
    Ok(())
}
/// `DOM.getDocument` - the root node of a document.
pub async fn get_document(
    client: &CdpClient,
    session_id: &str,
) -> Result<GetDocumentResponse, CdpError> {
    client
        .send_typed(Some(session_id), "DOM.getDocument", &GetDocumentParams {})
        .await
}

/// `DOM.querySelectorAll` - every element in a document that matches a selector.
pub async fn query_selector_all(
    client: &CdpClient,
    session_id: &str,
    node_id: i64,
    selector: &str,
) -> Result<QuerySelectorAllResponse, CdpError> {
    client
        .send_typed(
            Some(session_id),
            "DOM.querySelectorAll",
            &QuerySelectorAllParams {
                node_id,
                selector: selector.to_string(),
            },
        )
        .await
}

/// `DOM.describeNode` - the backend node id behind a DOM node id.
pub async fn describe_node(
    client: &CdpClient,
    session_id: &str,
    node_id: i64,
) -> Result<DescribeNodeResponse, CdpError> {
    client
        .send_typed(
            Some(session_id),
            "DOM.describeNode",
            &DescribeNodeParams {
                node_id: Some(node_id),
                backend_node_id: None,
            },
        )
        .await
}

/// `DOM.describeNode` by backend node id.
///
/// A frame owner element answers with the id of the frame it owns, which is
/// how a frame is found from the accessibility tree of the page alone.
pub async fn describe_node_by_backend(
    client: &CdpClient,
    session_id: &str,
    backend_node_id: i64,
) -> Result<DescribeNodeResponse, CdpError> {
    client
        .send_typed(
            Some(session_id),
            "DOM.describeNode",
            &DescribeNodeParams {
                node_id: None,
                backend_node_id: Some(backend_node_id),
            },
        )
        .await
}

/// Params of `DOM.getDocument`.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct GetDocumentParams {}

/// Response of `DOM.getDocument`.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GetDocumentResponse {
    pub root: DomNode,
}

/// A DOM node as the DOM domain reports it.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DomNode {
    #[serde(default)]
    pub node_id: i64,
    #[serde(default)]
    pub backend_node_id: Option<i64>,
    /// The frame this element owns, for a frame owner element such as an
    /// iframe. It is how a frame the page has attached is found without
    /// waiting for a target or an event.
    #[serde(default)]
    pub frame_id: Option<String>,
}

/// Params of `DOM.querySelectorAll`.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct QuerySelectorAllParams {
    pub node_id: i64,
    pub selector: String,
}

/// Response of `DOM.querySelectorAll`.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QuerySelectorAllResponse {
    #[serde(default)]
    pub node_ids: Vec<i64>,
}

/// Params of `DOM.describeNode`.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct DescribeNodeParams {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub node_id: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub backend_node_id: Option<i64>,
}

/// Response of `DOM.describeNode`.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DescribeNodeResponse {
    pub node: DomNode,
}
