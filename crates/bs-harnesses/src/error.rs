//! Error types for `bs-harnesses` (`T3.5`, `T3.6`, `T3.7`).

use thiserror::Error;

/// Convenience result alias for harness operations.
pub type Result<T> = std::result::Result<T, HarnessError>;

/// Errors returned by [`crate::AgentRunner`], [`crate::SubagentManager`], and runner backends.
#[derive(Debug, Error)]
pub enum HarnessError {
    /// Unrecognized or malformed harness specification string.
    #[error("invalid harness spec: {0}")]
    InvalidHarnessSpec(String),

    /// Recursive subagent spawn exceeded `max_subagent_depth` (`T3.5`).
    #[error("maximum subagent depth exceeded: depth {depth} > max {max_depth}")]
    MaxSubagentDepthExceeded { depth: u8, max_depth: u8 },

    /// Referenced parent or target subagent was not found.
    #[error("subagent not found: {0}")]
    SubagentNotFound(String),

    /// Operation denied by `PolicyGate` (`SEC-U4`).
    #[error("policy denied: {0}")]
    PolicyDenied(String),

    /// Requested workspace file path escaped `workspace_root`.
    #[error("path traversal denied: {0}")]
    PathTraversalDenied(String),

    /// Turn or subagent was cancelled via [`crate::HarnessCancelToken`].
    #[error("harness execution cancelled")]
    Cancelled,

    /// Native tool or built-in workspace tool failed.
    #[error("tool execution error: {0}")]
    ToolExecution(String),

    /// Core MCP dispatch error (`T3.4`).
    #[error("mcp error: {0}")]
    Mcp(#[from] bs_mcp::McpError),

    /// Vault secret lease or HTTP gateway error (`T2.3`).
    #[error("vault error: {0}")]
    Vault(#[from] bs_vault::VaultError),

    /// Sandbox execution error (`T2.5`).
    #[error("sandbox error: {0}")]
    Sandbox(#[from] bs_sandbox::SandboxError),

    /// Upstream LLM HTTP or protocol error.
    #[error("llm http error: {0}")]
    Http(String),

    /// JSON serialization or deserialization failure.
    #[error("serialization error: {0}")]
    Serialization(#[from] serde_json::Error),

    /// Underlying filesystem or process I/O error.
    #[error("i/o error: {0}")]
    Io(#[from] std::io::Error),
}
