//! Error types for plugin sandboxing, TypeScript stripping, workflows, overlays, and upstream PRs.

use bs_proto::WorkflowRunId;
use thiserror::Error;

/// Unified error type returned by `bs-plugins` subsystems.
#[derive(Debug, Error)]
pub enum PluginError {
    /// `manifest.toml` declared an unsupported `api_version`.
    #[error("unsupported plugin api_version {found}; expected {expected}")]
    UnsupportedApiVersion { found: u32, expected: u32 },

    /// Failed to parse `manifest.toml`.
    #[error("invalid manifest.toml: {0}")]
    ManifestParse(String),

    /// `manifest.toml` failed semantic validation.
    #[error("manifest validation failed: {0}")]
    ManifestValidation(String),

    /// Extension attempted an action outside its declared permissions.
    #[error("permission denied: {0}")]
    PermissionDenied(String),

    /// QuickJS execution exceeded its configured CPU wall-time budget.
    #[error("plugin execution timed out after {limit_ms} ms")]
    ExecutionTimeout { limit_ms: u64 },

    /// The plugin already runs as many calls as it may at once, and no slot came free in time.
    #[error("plugin is busy: {limit} calls already run at once")]
    TooManyCalls { limit: usize },

    /// QuickJS execution went over its configured heap limit.
    #[error("plugin went over its memory limit of {limit_bytes} bytes")]
    MemoryLimitExceeded { limit_bytes: usize },

    /// A Git package source could not be fetched.
    #[error("git import failed: {0}")]
    GitImport(String),

    /// QuickJS runtime or evaluation failure.
    #[error("QuickJS error: {0}")]
    QuickJs(String),

    /// TypeScript could not be parsed or turned into JavaScript.
    #[error("TypeScript strip error: {0}")]
    TsStrip(String),

    /// Registered tool name is in Core's `bot.*` namespace (`FR-U2`) or collides with a Core MCP tool.
    #[error("forbidden or conflicting plugin tool name `{0}`")]
    ForbiddenToolName(String),

    /// Catalog or tool was already registered.
    #[error("duplicate registration: {0}")]
    DuplicateRegistration(String),

    /// Requested catalog or tool was not found.
    #[error("extension item not found: {0}")]
    NotFound(String),

    /// Workflow specification failed parsing or validation.
    #[error("invalid workflow schema: {0}")]
    WorkflowSchema(String),

    /// Requested workflow definition was not found.
    #[error("workflow not found: {0}")]
    WorkflowNotFound(String),

    /// Workflow `Loop` exceeded `max_iterations` without satisfying `until_expr`.
    #[error("workflow loop `{step_id}` exceeded max_iterations ({max_iterations})")]
    LoopLimitExceeded {
        step_id: String,
        max_iterations: u32,
    },

    /// Workflow step exceeded `step_timeout_sec`.
    #[error("workflow step `{step_id}` timed out after {timeout_sec}s")]
    StepTimeout { step_id: String, timeout_sec: u64 },

    /// The run made more loop body passes than the run-wide budget allows.
    #[error("workflow run went over its budget of {limit} loop passes")]
    LoopBudgetExceeded { limit: u32 },

    /// The run used up its time budget (`run_timeout_sec`).
    #[error("workflow run went over its time budget of {timeout_sec}s")]
    RunDeadlineExceeded { timeout_sec: u64 },

    /// A human decision was given for a run that does not wait for it.
    #[error("workflow run is not waiting for this decision: {0}")]
    WorkflowNotWaiting(String),

    /// Another executor holds the run lease and keeps renewing it.
    #[error("workflow run is busy: {0}")]
    WorkflowRunBusy(String),

    /// This executor lost the run lease to another executor; it stopped without writing.
    #[error("workflow run {0} was taken over by another executor")]
    WorkflowLeaseLost(String),

    /// A checkpoint tried to write over a step that already completed.
    #[error("workflow step `{step_id}` (iteration {iteration}) already completed")]
    WorkflowStepAlreadyCompleted { step_id: String, iteration: i64 },

    /// Workflow execution paused awaiting human approval.
    #[error("workflow run {run_id} paused for human approval at step `{step_id}`")]
    WorkflowPaused {
        run_id: WorkflowRunId,
        step_id: String,
    },

    /// Zip archive contained an unsafe path traversal or absolute path.
    #[error("unsafe zip entry path rejected: {0}")]
    InvalidZipPath(String),

    /// Zip archive went over an extraction limit (size, entry count) or repeats an entry.
    #[error("zip archive rejected: {0}")]
    ZipLimit(String),

    /// Requested package was not found in any overlay layer.
    #[error("package not found: {0}")]
    PackageNotFound(String),

    /// No rollback snapshot exists for the requested package.
    #[error("snapshot not found for package `{0}`")]
    SnapshotNotFound(String),

    /// Three-way merge detected conflicts.
    #[error("merge conflict in files: {}", .0.join(", "))]
    MergeConflict(Vec<String>),

    /// Upstream GitHub OAuth or PR submission error.
    #[error("upstream PR failed: {0}")]
    UpstreamPr(String),

    /// Storage error.
    #[error("storage error: {0}")]
    Storage(#[from] bs_storage::StorageError),

    /// Vault error.
    #[error("vault error: {0}")]
    Vault(#[from] bs_vault::VaultError),

    /// Sandbox execution error.
    #[error("sandbox error: {0}")]
    Sandbox(#[from] bs_sandbox::SandboxError),

    /// Git worktree error.
    #[error("worktree error: {0}")]
    Worktree(#[from] bs_sandbox::WorktreeError),

    /// MCP error.
    #[error("MCP error: {0}")]
    Mcp(#[from] bs_mcp::McpError),

    /// Agent harness error.
    #[error("harness error: {0}")]
    Harness(#[from] bs_harnesses::HarnessError),

    /// Filesystem I/O error.
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    /// Zip archive error.
    #[error("zip error: {0}")]
    Zip(#[from] zip::result::ZipError),

    /// HTTP client error.
    #[error("HTTP error: {0}")]
    Http(#[from] reqwest::Error),

    /// JSON serialization error.
    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),

    /// YAML serialization error.
    #[error("YAML error: {0}")]
    Yaml(#[from] serde_norway::Error),

    /// TOML deserialization error.
    #[error("TOML parse error: {0}")]
    TomlDe(#[from] toml::de::Error),

    /// TOML serialization error.
    #[error("TOML serialize error: {0}")]
    TomlSer(#[from] toml::ser::Error),
}

/// Convenience result alias for `bs-plugins`.
pub type Result<T> = std::result::Result<T, PluginError>;
