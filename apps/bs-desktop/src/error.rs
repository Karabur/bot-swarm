//! Error types for the Bot Swarm desktop host (`bs-desktop`).

use serde::Serialize;
use thiserror::Error;

/// Canonical error enum for desktop host subsystems and Tauri IPC commands.
#[derive(Debug, Error)]
pub enum DesktopError {
    /// Security violation: a sensitive Core-only command or trusted asset was invoked
    /// from a WebView window other than the expected trusted Core window label.
    #[error("untrusted window caller `{label}`: security boundary violation")]
    UntrustedWindowCaller { label: String },

    /// Attempted path traversal, null-byte smuggling, or symlink escape outside a root directory.
    #[error("forbidden asset path: {0}")]
    ForbiddenPath(String),

    /// Requested skin, package, session, bot, or resource was not found.
    #[error("not found: {0}")]
    NotFound(String),

    /// Caller supplied invalid parameters or an unsupported operation.
    #[error("invalid argument: {0}")]
    InvalidArgument(String),

    /// Biometric (TouchID) confirmation failed or was cancelled by the user.
    #[error("biometric verification failed: {0}")]
    BiometricRejected(String),

    /// Storage / SQLite layer error.
    #[error("storage error: {0}")]
    Storage(#[from] bs_storage::StorageError),

    /// Core orchestrator error.
    #[error("core error: {0}")]
    Core(#[from] bs_core::CoreError),

    /// Plugin / overlay / sanitizer error.
    #[error("plugin error: {0}")]
    Plugin(#[from] bs_plugins::PluginError),

    /// Git worktree / sandbox error.
    #[error("worktree error: {0}")]
    Sandbox(#[from] bs_sandbox::WorktreeError),

    /// Vault / secret scrubber error.
    #[error("vault error: {0}")]
    Vault(#[from] bs_vault::VaultError),

    /// Filesystem I/O error.
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    /// JSON serialization or deserialization error.
    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),

    /// Canonical identifier parse error.
    #[error("invalid identifier: {0}")]
    ProtoId(#[from] bs_proto::IdParseError),

    /// Provider sign-in error (never contains a credential).
    #[error("provider sign-in error: {0}")]
    Provider(#[from] bs_runtime::ProviderError),

    /// No secret store is available, so Bot Swarm cannot keep SSH keys.
    #[error("no secret store is available on this computer")]
    SecretStoreUnavailable,

    /// The access layer refused a request, a grant or a setting. The text is a full sentence
    /// for the user.
    #[error("{0}")]
    Access(String),

    /// Tauri runtime or window management error.
    #[error("tauri error: {0}")]
    Tauri(String),
}

impl Serialize for DesktopError {
    fn serialize<S>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        serializer.serialize_str(&self.to_string())
    }
}

impl From<tauri::Error> for DesktopError {
    fn from(err: tauri::Error) -> Self {
        Self::Tauri(err.to_string())
    }
}

/// Convenience result alias for `bs-desktop`.
pub type Result<T> = std::result::Result<T, DesktopError>;
