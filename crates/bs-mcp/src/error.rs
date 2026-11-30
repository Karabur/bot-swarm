//! Error types and JSON-RPC 2.0 error code mappings for `bs-mcp`.

use thiserror::Error;

/// JSON-RPC 2.0 parse error (`-32700`).
pub const JSONRPC_PARSE_ERROR: i64 = -32700;
/// JSON-RPC 2.0 invalid request (`-32600`).
pub const JSONRPC_INVALID_REQUEST: i64 = -32600;
/// JSON-RPC 2.0 method not found (`-32601`).
pub const JSONRPC_METHOD_NOT_FOUND: i64 = -32601;
/// JSON-RPC 2.0 invalid params (`-32602`).
pub const JSONRPC_INVALID_PARAMS: i64 = -32602;
/// JSON-RPC 2.0 internal error (`-32603`).
pub const JSONRPC_INTERNAL_ERROR: i64 = -32603;

/// MCP server-defined unauthorized / invalid token error (`-32001`).
pub const MCP_ERR_UNAUTHORIZED: i64 = -32001;
/// MCP server-defined `PolicyGate` denial error (`-32002`).
pub const MCP_ERR_POLICY_DENIED: i64 = -32002;
/// MCP server-defined invalid session kind error (`-32003`).
pub const MCP_ERR_INVALID_SESSION_KIND: i64 = -32003;

/// Convenience result alias for `bs-mcp` operations.
pub type Result<T> = std::result::Result<T, McpError>;

/// Errors returned by the local Core MCP server and stdio bridge.
#[derive(Debug, Error)]
pub enum McpError {
    /// Failed to parse an incoming JSON-RPC payload.
    #[error("parse error: {0}")]
    ParseError(String),

    /// Incoming JSON-RPC request failed structural validation.
    #[error("invalid request: {0}")]
    InvalidRequest(String),

    /// Requested JSON-RPC method or MCP tool does not exist.
    #[error("method not found: {0}")]
    MethodNotFound(String),

    /// Parameters supplied to a JSON-RPC method or MCP tool were invalid.
    #[error("invalid params: {0}")]
    InvalidParams(String),

    /// Missing, invalid, or revoked `BS_MCP_TOKEN` authentication.
    #[error("unauthorized: {0}")]
    Unauthorized(String),

    /// Tool call rejected by `PolicyGate` (`SEC-U4`).
    #[error("policy denied: {0}")]
    PolicyDenied(String),

    /// Tool is disallowed for the caller's `SessionKind` or principal state.
    #[error("invalid session kind: {0}")]
    InvalidSessionKind(String),

    /// Error returned by the underlying [`crate::CoreMcpBackend`] implementation.
    #[error("backend error: {0}")]
    Backend(String),

    /// Unexpected internal MCP server or bridge error.
    #[error("internal error: {0}")]
    Internal(String),

    /// Underlying stream or Unix domain socket I/O error.
    #[error("i/o error: {0}")]
    Io(#[from] std::io::Error),
}

impl McpError {
    /// Maps this error variant to its canonical JSON-RPC 2.0 error code.
    pub fn code(&self) -> i64 {
        match self {
            Self::ParseError(_) => JSONRPC_PARSE_ERROR,
            Self::InvalidRequest(_) => JSONRPC_INVALID_REQUEST,
            Self::MethodNotFound(_) => JSONRPC_METHOD_NOT_FOUND,
            Self::InvalidParams(_) => JSONRPC_INVALID_PARAMS,
            Self::Unauthorized(_) => MCP_ERR_UNAUTHORIZED,
            Self::PolicyDenied(_) => MCP_ERR_POLICY_DENIED,
            Self::InvalidSessionKind(_) => MCP_ERR_INVALID_SESSION_KIND,
            Self::Backend(_) | Self::Internal(_) | Self::Io(_) => JSONRPC_INTERNAL_ERROR,
        }
    }
}
