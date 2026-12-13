//! Unified error types for `bs-core`.

use bs_proto::{BotId, ProjectId, SessionId};
use thiserror::Error;

/// Unified error type returned by orchestrator components in `bs-core`.
#[derive(Debug, Error)]
pub enum CoreError {
    /// Underlying SQLite/workspace storage error.
    #[error("storage error: {0}")]
    Storage(#[from] bs_storage::StorageError),

    /// Git worktree management error.
    #[error("worktree error: {0}")]
    Worktree(#[from] bs_sandbox::WorktreeError),

    /// JSON serialization or deserialization error.
    #[error("json error: {0}")]
    Json(#[from] serde_json::Error),

    /// Identifier parsing error.
    #[error("identifier parse error: {0}")]
    IdParse(#[from] bs_proto::IdParseError),

    /// HLC timestamp parsing error.
    #[error("hlc parse error: {0}")]
    HlcParse(#[from] bs_proto::HlcParseError),

    /// Filesystem or OS I/O error.
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),

    /// Vault secret store, lease, or HTTP injection error.
    #[error("vault error: {0}")]
    Vault(#[from] bs_vault::VaultError),

    /// Project context connector or path containment error.
    #[error("context error: {0}")]
    Context(#[from] crate::context::ContextError),

    /// Plugin manifest, QuickJS sandbox, overlay, or snapshot error.
    #[error("plugin error: {0}")]
    Plugin(#[from] bs_plugins::PluginError),

    /// Invalid cron or interval trigger schedule.
    #[error("invalid trigger schedule: {0}")]
    InvalidSchedule(String),

    /// PolicyGate denied the requested operation (`SEC-U4`).
    #[error("policy denied: {reason}")]
    PolicyDenied { reason: String },

    /// PolicyGate requires explicit interactive user approval (`SEC-U4`).
    #[error("policy requires user approval: {prompt}")]
    PolicyRequiresApproval { prompt: String },

    /// Target session could not be found.
    #[error("session not found: {0}")]
    SessionNotFound(SessionId),

    /// Target Bot could not be found in the requested scope.
    #[error("bot not found: {bot_id} (project: {scope_project_id:?})")]
    BotNotFound {
        scope_project_id: Option<ProjectId>,
        bot_id: BotId,
    },

    /// A Bot was asked to work in a Project that does not list it in `project.settings.toml`
    /// `bots`.
    #[error(
        "Bot `{bot_id}` is not attached to project `{project_id}`. Add it to the project's Bots \
         first (project.settings.toml `bots`)."
    )]
    BotNotAttached {
        bot_id: BotId,
        project_id: ProjectId,
    },

    /// Target project could not be found.
    #[error("project not found: {0}")]
    ProjectNotFound(ProjectId),

    /// Caller attempted an operation that violates lifecycle or domain invariants.
    #[error("invalid operation: {0}")]
    InvalidOperation(String),

    /// Session execution or queued wait was cancelled.
    #[error("session cancelled")]
    Cancelled,

    /// Underlying harness/executor reported a failure.
    #[error("session executor failed: {0}")]
    ExecutorFailed(String),

    /// *Pause All Bots & Triggers* is on: no new turn starts until it is turned off.
    #[error("all Bots are paused (Pause All Bots & Triggers); resume to start new turns")]
    Paused,

    /// Internal background worker or channel was closed unexpectedly.
    #[error("internal channel closed: {0}")]
    ChannelClosed(&'static str),
}

/// Convenience result alias for `bs-core`.
pub type Result<T> = std::result::Result<T, CoreError>;
