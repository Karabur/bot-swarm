//! Typed errors for OS-sandboxed browser management, CDP transport, proxy, and secrets.

use thiserror::Error;

/// Errors returned by `bs-browser`.
#[derive(Debug, Error)]
pub enum BrowserError {
    /// No compatible Chrome / Chromium binary was found.
    #[error("browser runtime not found: {0}")]
    RuntimeNotFound(String),

    /// OS sandbox refused or could not enforce the browser policy (fail closed).
    #[error("browser sandbox error: {0}")]
    Sandbox(String),

    /// Failed to spawn or communicate with Chromium over `--remote-debugging-pipe`.
    #[error("CDP transport error: {0}")]
    Cdp(String),

    /// CDP returned a protocol error for a method call.
    #[error("CDP method `{method}` failed ({code}): {message}")]
    CdpProtocol {
        method: String,
        code: i64,
        message: String,
    },

    /// Tab or profile was not found or belongs to another session.
    #[error("browser target not found or unauthorized: {0}")]
    TargetNotFound(String),

    /// Browser tab is currently locked for temporary user handover (`Owner::User`).
    #[error("browser is paused for user takeover (request `{request_id}`)")]
    PausedForUserTakeover { request_id: String },

    /// URL, origin, element type, or file path violated a security policy.
    #[error("browser security policy denied: {0}")]
    PolicyDenied(String),

    /// Profile envelope encryption / decryption failed.
    #[error("profile envelope error: {0}")]
    Envelope(String),

    /// Underlying secret provider / vault error.
    #[error("secret provider error: {0}")]
    Vault(#[from] bs_vault::VaultError),

    /// Underlying storage error.
    #[error("storage error: {0}")]
    Storage(#[from] bs_storage::StorageError),

    /// Underlying filesystem / process I/O error.
    #[error("browser I/O error: {0}")]
    Io(#[from] std::io::Error),
}

pub type Result<T> = std::result::Result<T, BrowserError>;
