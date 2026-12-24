//! MCP JSON-RPC 2.0 wire types and protocol constants (`initialize`, `tools/list`, `tools/call`).

use crate::error::{McpError, Result};
use bs_proto::{SessionId, SessionKind};
use serde::{Deserialize, Deserializer, Serialize};

/// Supported Model Context Protocol revision returned during `initialize`.
pub const MCP_PROTOCOL_VERSION: &str = "2024-11-05";

/// Server name advertised in `initialize`.
pub const SERVER_NAME: &str = "bot-swarm-core-mcp";

/// Server version advertised in `initialize`.
pub const SERVER_VERSION: &str = env!("CARGO_PKG_VERSION");

/// JSON-RPC method for MCP capability handshake.
pub const METHOD_INITIALIZE: &str = "initialize";
/// JSON-RPC notification sent by MCP clients once initialization completes.
pub const METHOD_NOTIFICATIONS_INITIALIZED: &str = "notifications/initialized";
/// JSON-RPC liveness check method.
pub const METHOD_PING: &str = "ping";
/// JSON-RPC method listing available MCP tools for the authenticated session.
pub const METHOD_TOOLS_LIST: &str = "tools/list";
/// JSON-RPC method invoking a named MCP tool.
pub const METHOD_TOOLS_CALL: &str = "tools/call";
/// JSON-RPC method listing available MCP resources.
pub const METHOD_RESOURCES_LIST: &str = "resources/list";
/// JSON-RPC method reading a named MCP resource by URI.
pub const METHOD_RESOURCES_READ: &str = "resources/read";
/// JSON-RPC method listing available MCP prompts.
pub const METHOD_PROMPTS_LIST: &str = "prompts/list";
/// JSON-RPC method fetching a rendered MCP prompt.
pub const METHOD_PROMPTS_GET: &str = "prompts/get";
/// Bot Swarm Unix-socket authentication handshake method.
pub const METHOD_AUTHENTICATE: &str = "bs/authenticate";

/// Deserializes an explicit `"id": null` as `Some(Value::Null)` while treating
/// an omitted `"id"` field as `None` (a JSON-RPC 2.0 notification).
fn deserialize_present_id<'de, D>(
    deserializer: D,
) -> std::result::Result<Option<serde_json::Value>, D::Error>
where
    D: Deserializer<'de>,
{
    serde_json::Value::deserialize(deserializer).map(Some)
}

/// Incoming JSON-RPC 2.0 request or notification frame.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct JsonRpcRequest {
    pub jsonrpc: String,
    #[serde(
        default,
        deserialize_with = "deserialize_present_id",
        skip_serializing_if = "Option::is_none"
    )]
    pub id: Option<serde_json::Value>,
    pub method: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub params: Option<serde_json::Value>,
}

impl JsonRpcRequest {
    /// Returns `true` when the message omits `"id"` and is therefore a notification.
    pub fn is_notification(&self) -> bool {
        self.id.is_none()
    }
}

/// Structured JSON-RPC 2.0 error payload.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JsonRpcError {
    pub code: i64,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<serde_json::Value>,
}

impl From<&McpError> for JsonRpcError {
    fn from(err: &McpError) -> Self {
        Self {
            code: err.code(),
            message: err.to_string(),
            data: None,
        }
    }
}

impl From<McpError> for JsonRpcError {
    fn from(err: McpError) -> Self {
        Self::from(&err)
    }
}

/// Outgoing JSON-RPC 2.0 response frame.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct JsonRpcResponse {
    pub jsonrpc: String,
    pub id: serde_json::Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<JsonRpcError>,
}

impl JsonRpcResponse {
    /// Builds a successful JSON-RPC 2.0 response for `id`.
    pub fn success(id: serde_json::Value, result: serde_json::Value) -> Self {
        Self {
            jsonrpc: "2.0".to_owned(),
            id,
            result: Some(result),
            error: None,
        }
    }

    /// Builds an error JSON-RPC 2.0 response for `id`.
    pub fn error(id: serde_json::Value, error: JsonRpcError) -> Self {
        Self {
            jsonrpc: "2.0".to_owned(),
            id,
            result: None,
            error: Some(error),
        }
    }

    /// Maps an [`McpError`] into a JSON-RPC 2.0 error response for `id`.
    pub fn from_mcp_error(id: serde_json::Value, err: &McpError) -> Self {
        Self::error(id, JsonRpcError::from(err))
    }
}

/// Parameters optionally supplied to `initialize`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InitializeParams {
    #[serde(default)]
    pub protocol_version: Option<String>,
    #[serde(default)]
    pub capabilities: Option<serde_json::Value>,
    #[serde(default)]
    pub client_info: Option<serde_json::Value>,
    #[serde(default, rename = "_meta")]
    pub meta: Option<serde_json::Value>,
}

/// Server tool capability object returned in `initialize`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolsCapability {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub list_changed: Option<bool>,
}

/// Server capabilities block returned in `initialize`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ServerCapabilities {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tools: Option<ToolsCapability>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resources: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompts: Option<serde_json::Value>,
}

/// Server identity metadata returned in `initialize`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ServerInfo {
    pub name: String,
    pub version: String,
}

/// Result payload returned by `initialize`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InitializeResult {
    pub protocol_version: String,
    pub capabilities: ServerCapabilities,
    pub server_info: ServerInfo,
}

impl InitializeResult {
    /// Returns the canonical Core MCP server initialization payload.
    pub fn core_default() -> Self {
        Self {
            protocol_version: MCP_PROTOCOL_VERSION.to_owned(),
            capabilities: ServerCapabilities {
                tools: Some(ToolsCapability::default()),
                resources: None,
                prompts: None,
            },
            server_info: ServerInfo {
                name: SERVER_NAME.to_owned(),
                version: SERVER_VERSION.to_owned(),
            },
        }
    }
}

/// Tool schema descriptor returned in `tools/list`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpToolDefinition {
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default = "default_tool_input_schema", alias = "input_schema")]
    pub input_schema: serde_json::Value,
}

fn default_tool_input_schema() -> serde_json::Value {
    serde_json::json!({ "type": "object", "properties": {} })
}

/// Result payload returned by `tools/list`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolsListResult {
    pub tools: Vec<McpToolDefinition>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
}

/// Resource descriptor returned by external MCP servers in `resources/list`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpResourceDefinition {
    pub uri: String,
    #[serde(default)]
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mime_type: Option<String>,
}

/// Result payload returned by `resources/list`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResourcesListResult {
    #[serde(default)]
    pub resources: Vec<McpResourceDefinition>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
}

/// Prompt argument descriptor returned in `prompts/list`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpPromptArgument {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default)]
    pub required: bool,
}

/// Prompt descriptor returned by external MCP servers in `prompts/list`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpPromptDefinition {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default)]
    pub arguments: Vec<McpPromptArgument>,
}

/// Result payload returned by `prompts/list`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PromptsListResult {
    #[serde(default)]
    pub prompts: Vec<McpPromptDefinition>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
}

/// Parameters supplied to `tools/call`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CallToolParams {
    pub name: String,
    #[serde(default)]
    pub arguments: serde_json::Value,
    #[serde(default, rename = "_meta", skip_serializing_if = "Option::is_none")]
    pub meta: Option<serde_json::Value>,
}

/// Content item inside a [`CallToolResult`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum McpContent {
    Text { text: String },
}

impl McpContent {
    /// Constructs a plain text MCP content block.
    pub fn text(text: impl Into<String>) -> Self {
        Self::Text { text: text.into() }
    }
}

/// Result payload returned by `tools/call`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CallToolResult {
    pub content: Vec<McpContent>,
    #[serde(default)]
    pub is_error: bool,
}

impl CallToolResult {
    /// Creates a successful text tool result.
    pub fn text(text: impl Into<String>) -> Self {
        Self {
            content: vec![McpContent::text(text)],
            is_error: false,
        }
    }

    /// Serializes `value` as JSON inside a successful text tool result.
    pub fn json<T: Serialize>(value: &T) -> Result<Self> {
        let serialized = serde_json::to_string(value)
            .map_err(|err| McpError::Internal(format!("failed to serialize tool result: {err}")))?;
        Ok(Self::text(serialized))
    }

    /// Creates an error tool result carrying `message`.
    pub fn error(message: impl Into<String>) -> Self {
        Self {
            content: vec![McpContent::text(message)],
            is_error: true,
        }
    }
}

/// Parameters for `bs/authenticate` handshake over Unix domain socket or duplex stream.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuthenticateParams {
    pub token: String,
}

/// Result returned by `bs/authenticate` on success.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuthenticateResult {
    pub authenticated: bool,
    pub session_id: SessionId,
    pub session_kind: SessionKind,
}

/// Extracts `_meta.auth_token` from JSON-RPC `params` if present.
pub fn extract_meta_auth_token(params: Option<&serde_json::Value>) -> Option<&str> {
    params
        .and_then(|value| value.get("_meta"))
        .and_then(|meta| meta.get("auth_token"))
        .and_then(|token| token.as_str())
}
