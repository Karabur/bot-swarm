//! Typed Tauri v2 IPC commands matching `@bot-swarm/skin-sdk` and Core-only security boundaries (`T6.1`, `SEC-S3`).

use crate::approval_inbox::{build_approval_queue_item, ApprovalQueueItem};
use crate::chat_attachments::{
    parse_local_image_path, read_chat_attachment, read_local_chat_image, remove_stored_attachments,
    store_chat_attachments, validate_chat_attachments, ChatAttachmentData, ChatAttachmentUpload,
};
use crate::error::{DesktopError, Result};
use crate::state::DesktopHostState;
use crate::trusted_ui::providers_window::{open_or_focus_providers_window, providers_window_sink};
use crate::trusted_ui::touchid_macos::{requires_biometric_confirmation, BiometricOutcome};
use crate::trusted_ui::{
    caller_label, is_trusted_window_label, TRUSTED_WINDOW_AUDIT, TRUSTED_WINDOW_PALETTE,
    TRUSTED_WINDOW_PROVIDERS,
};
use crate::window_manager::open_or_recreate_main_skin_window;
use base64::Engine as _;
use bs_core::{
    ApprovalResolution, BackgroundSessionRequest, GroupChatPost, GroupChatRouteOutcome,
    RegisteredProject, SenderKind, TaskCallbackEvent, UserApprovalDecision,
};
use bs_plugins::overlay::collect_relative_files;
use bs_plugins::{
    check_upgrade_status, retire_local_override, scan_workflows_in_dirs, CatalogDescriptor,
    CatalogItem, CatalogPrincipal, DiffSanitizer, ExtensionKind, ExtensionPermissions,
    PackageLayer, PermissionDelta, RedactionFinding, SettingFieldSchema, UpgradeStatus,
    UpstreamPrRequest,
};
use bs_proto::{
    BotId, BotManifest, BotState, ChangeReqId, ProjectConfig, ProjectId, ProjectManifest,
    ProjectSettings, SessionId, SessionKind, SessionState, TriggerProvenance, WorldBot,
    WorldProject, WorldSnapshot,
};
use bs_runtime::{ProviderId, ProviderStatus, SignInMethod, StepSink};
use bs_sandbox::{MergeOutcome, TaskWorktree, WorktreeSummary};
use bs_storage::{
    init_bot_workspace, load_bot_context, AppPaths, AuditLogQuery, BotRecord, ChangeRequestStatus,
    ConfigTrustVerifier, DirectChatScope, NewAuditLog, PluginKvRecord, ProjectPaths, ProjectRecord,
    SessionRecord, StoredTrustStatus, TrustStatus,
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};
use tauri::{AppHandle, State, WebviewWindow};

pub(crate) fn now_ms_i64() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// **Mandatory Security Boundary (`SEC-S3`):** only the main skin window lists or answers the
/// items that wait for the user (self-updates, package changes, configs, workflow steps,
/// upstream pull requests, access requests). It runs trusted code only: the built-in skin, or
/// an installed skin whose files passed the Core security review (architecture §5.3). Any other
/// window is refused. Core still checks every decision itself: an approval pins the exact
/// reviewed bytes, and a sensitive one needs Touch ID.
pub fn ensure_approval_caller(window_label: &str) -> Result<()> {
    if window_label == MAIN_SKIN_WINDOW_LABEL {
        Ok(())
    } else {
        Err(DesktopError::UntrustedWindowCaller {
            label: window_label.to_owned(),
        })
    }
}

/// **Mandatory Security Boundary (`SEC-U3`, `SEC-S3`):** Only the Providers & Sign-in page of the
/// Core-owned Settings window (caller label `"core-providers"`) may read provider status, drive
/// sign-in flows, or sign out.
pub fn ensure_trusted_providers_caller(window_label: &str) -> Result<()> {
    if window_label == TRUSTED_WINDOW_PROVIDERS {
        Ok(())
    } else {
        Err(DesktopError::UntrustedWindowCaller {
            label: window_label.to_owned(),
        })
    }
}

/// WebView label of the main skin window (`skin://active/...`).
pub const MAIN_SKIN_WINDOW_LABEL: &str = "main-skin";

/// Catalog id of the built-in Workflows catalog.
pub const WORKFLOWS_CATALOG_ID: &str = "workflows";

/// Largest `.zip` package accepted by `package_import_zip` (64 MiB).
pub const MAX_PACKAGE_IMPORT_BYTES: usize = bs_plugins::MAX_ZIP_ARCHIVE_BYTES;

/// **Mandatory Security Boundary (`SEC-S3`):** Only the Audit Log page of the Core-owned Settings
/// window (caller label `"core-audit"`) may page the audit log.
pub fn ensure_trusted_audit_caller(window_label: &str) -> Result<()> {
    if window_label == TRUSTED_WINDOW_AUDIT {
        Ok(())
    } else {
        Err(DesktopError::UntrustedWindowCaller {
            label: window_label.to_owned(),
        })
    }
}

/// Who issued an IPC command (`SEC-U1`, `SEC-S3`).
///
/// Derived only from the Tauri WebView label plus the Core-owned active skin id, never from
/// values supplied by skin JavaScript.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IpcCaller {
    /// Internal Rust Core code path (first-run bootstrap, tests); unreachable from any WebView.
    Core,
    /// A compiled-in Core trusted window (`core-palette`) or a page of the
    /// Settings window (`core-settings`, `core-access`, `core-audit`, …).
    TrustedWindow { label: String },
    /// `main-skin`. It runs only trusted code: a built-in skin, or an external skin whose files
    /// passed the Core security review (architecture §5.3). So it acts as Bot Swarm's own UI.
    Skin { skin_id: String },
    /// Any other WebView label.
    UnknownWindow { label: String },
}

impl IpcCaller {
    /// Core, Core windows and the skin: Bot Swarm's own UI. Any other window is not.
    pub fn is_own_ui(&self) -> bool {
        matches!(
            self,
            Self::Core | Self::TrustedWindow { .. } | Self::Skin { .. }
        )
    }

    /// Edits from Bot Swarm's own UI auto-update the trusted config hash (architecture §5.2),
    /// unless the file changed outside Bot Swarm first ([`refuse_outside_edit`]).
    pub fn may_auto_trust_config(&self) -> bool {
        self.is_own_ui()
    }

    /// Bot Swarm's own UI imports packages: each one installs after the Core security review
    /// passes.
    pub fn may_install_packages_directly(&self) -> bool {
        self.is_own_ui()
    }

    /// May roll back a package, retire a local override, review a package, or save any plugin's
    /// settings (review-3 U7): Bot Swarm's own UI.
    pub fn may_manage_installed_packages(&self) -> bool {
        self.is_own_ui()
    }

    /// Stable actor string recorded in `audit_logs` / `trusted_config_hashes`.
    pub fn audit_actor(&self) -> String {
        match self {
            Self::Core => "core".to_owned(),
            Self::TrustedWindow { label } => format!("trusted_window:{label}"),
            Self::Skin { skin_id } => format!("skin:{skin_id}"),
            Self::UnknownWindow { label } => format!("window:{label}"),
        }
    }
}

/// The audit actor of a decision made in the approval panel: the skin that showed it
/// (`skin:<id>`).
pub fn approval_actor(state: &DesktopHostState, window_label: &str) -> String {
    classify_ipc_caller(state, window_label).audit_actor()
}

/// Classifies the caller of an IPC command from its WebView label (`SEC-U1`).
pub fn classify_ipc_caller(state: &DesktopHostState, window_label: &str) -> IpcCaller {
    match window_label {
        label if is_trusted_window_label(label) => IpcCaller::TrustedWindow {
            label: window_label.to_owned(),
        },
        MAIN_SKIN_WINDOW_LABEL => IpcCaller::Skin {
            skin_id: state.active_skin_id(),
        },
        other => IpcCaller::UnknownWindow {
            label: other.to_owned(),
        },
    }
}

/// Directories scanned by the built-in Workflows catalog on this desktop node.
pub fn desktop_workflow_dirs(state: &DesktopHostState) -> Vec<PathBuf> {
    vec![state.paths.home_dir().join("workflows")]
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatSendResponse {
    pub session_id: SessionId,
    pub output_text: String,
    pub summary: String,
    pub final_state: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GroupChatPostResponse {
    pub msg_id: String,
    pub woken_bots: Vec<BotId>,
    /// `chat` sessions that received a turn for the woken Bots (`T3.3`).
    #[serde(default)]
    pub woken_sessions: Vec<SessionId>,
    pub paused_for_turn_limit: bool,
    pub pause_banner: Option<String>,
    pub consecutive_bot_turns: u32,
}

/// One stored chat message, shaped like the Skin SDK's `ChatMessage` (review-3 U5).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatHistoryMessage {
    pub msg_id: String,
    /// `"user"`, `"bot"` or `"system"`.
    pub sender_kind: String,
    pub sender_id: String,
    #[serde(default)]
    pub sender_name: Option<String>,
    pub body: String,
    pub created_at_ms: i64,
    #[serde(default)]
    pub mentions: Vec<String>,
    /// Set on the card a finished background task posts back into its origin chat.
    #[serde(default)]
    pub task_callback: Option<TaskCallbackEvent>,
    /// Files attached to a user message (metadata; `chat_attachment_get` reads one).
    #[serde(default)]
    pub attachments: Vec<bs_proto::ChatAttachment>,
    /// Origin platform of this message (e.g. `"telegram"`). Omitted for local Bot Swarm messages.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    /// Human-readable origin tag shown in the chat transcript (e.g. `"Telegram"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_label: Option<String>,
}

/// Result of `chat_history`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatHistoryResponse {
    /// The chat session the messages come from; `None` when the Bot has no direct chat yet.
    pub session_id: Option<SessionId>,
    pub messages: Vec<ChatHistoryMessage>,
}

/// One direct chat of a Bot, as `chat_list` returns it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatListItem {
    pub session_id: SessionId,
    /// The Project the chat belongs to; `None` for a chat outside any Project.
    pub project_id: Option<ProjectId>,
    /// The title the user gave it (`chat_rename`), else the first user message, shortened to
    /// one line; `New chat` until there is one.
    pub title: String,
    /// The start of the last message, in one line of plain text; `None` without a message.
    pub last_text: Option<String>,
    /// `true` when the user wrote the last message.
    pub last_from_user: bool,
    pub created_at_ms: i64,
    /// Last activity (a turn started or ended, the chat was finished or resumed).
    pub updated_at_ms: i64,
    /// When the user finished the chat (`chat_finish`); `None` while it is active.
    pub finished_at_ms: Option<i64>,
}

/// Result of `session_spawn_task`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpawnTaskResponse {
    pub session_id: SessionId,
}

/// Result of `catalog_launch`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CatalogLaunchResponse {
    /// The task or workflow session that was started.
    pub session_id: SessionId,
    /// Session state at launch (`"queued"`); progress streams as World deltas.
    pub status: String,
    /// The workflow id when the launch started a workflow run (`workflows` catalog).
    pub workflow_id: Option<String>,
}

/// What a worktree action did (`worktree_merge`, `worktree_discard`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorktreeActionOutcome {
    /// The task branch was merged into the repository `HEAD`.
    Merged,
    /// The task branch had no commits ahead of `HEAD`; nothing changed.
    NoChanges,
    /// The merge hit conflicts and was aborted; `HEAD` and the worktree are untouched.
    Conflict,
    /// The worktree and its branch were deleted without merging (`worktree_discard`).
    Discarded,
}

/// Result of `worktree_merge` and `worktree_discard`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorktreeMergeView {
    pub session_id: SessionId,
    pub outcome: WorktreeActionOutcome,
    /// `HEAD` after a merge.
    pub commit_sha: Option<String>,
    /// Files in conflict when `outcome` is `conflict`.
    pub conflicting_files: Vec<String>,
    /// `true` when the worktree directory was removed.
    pub worktree_removed: bool,
    /// One line for the user.
    pub message: String,
}

impl WorktreeMergeView {
    /// Maps a merge result to the view returned to skins.
    pub fn from_merge(
        session_id: SessionId,
        outcome: MergeOutcome,
        worktree_removed: bool,
    ) -> Self {
        match outcome {
            MergeOutcome::MergedCleanly { commit_sha } => Self {
                message: format!("Merged into HEAD at {}", short_sha(&commit_sha)),
                session_id,
                outcome: WorktreeActionOutcome::Merged,
                commit_sha: Some(commit_sha),
                conflicting_files: Vec::new(),
                worktree_removed,
            },
            MergeOutcome::NoChanges => Self {
                session_id,
                outcome: WorktreeActionOutcome::NoChanges,
                commit_sha: None,
                conflicting_files: Vec::new(),
                worktree_removed,
                message: "Nothing to merge: the task branch has no commits ahead of HEAD."
                    .to_owned(),
            },
            MergeOutcome::ConflictDetected { conflicting_files } => Self {
                message: format!(
                    "Not merged: conflict in {}. The merge was aborted; the worktree is kept.",
                    conflicting_files.join(", ")
                ),
                session_id,
                outcome: WorktreeActionOutcome::Conflict,
                commit_sha: None,
                conflicting_files,
                worktree_removed,
            },
        }
    }
}

fn short_sha(sha: &str) -> &str {
    sha.get(..12).unwrap_or(sha)
}

/// A catalog source (e.g. one workflow file) that could not be loaded.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CatalogLoadError {
    /// File name (relative to its catalog directory), or `None` for catalog-wide failures.
    pub file: Option<String>,
    pub reason: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CatalogWithItems {
    pub descriptor: CatalogDescriptor,
    pub items: Vec<CatalogItem>,
    /// Per-source failures shown next to the valid items (never hides them).
    #[serde(default)]
    pub load_errors: Vec<CatalogLoadError>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MemoryEntryView {
    pub file_name: String,
    pub content: String,
    pub modified_ms: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BotWorkspaceView {
    pub bot_id: BotId,
    pub project_id: Option<ProjectId>,
    pub workspace_path: String,
    pub manifest: BotManifest,
    /// `bot.toml` exactly as it is on disk (comments included), for raw editing.
    pub bot_toml: String,
    pub soul_md: String,
    pub agents_md: String,
    pub recent_memories: Vec<MemoryEntryView>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BotSaveResponse {
    pub bot_id: BotId,
    pub sha256: String,
    pub workspace_path: String,
    /// `true` when the saved `bot.toml` is not trusted yet and waits for the user to confirm
    /// it in the Core approval panel.
    #[serde(default)]
    pub pending_config_trust: bool,
    /// Why this save waits for approval when Bot Swarm's own UI would have trusted it: the
    /// main window runs (or ran) a skin that is not first-party (review-3 U13).
    #[serde(default)]
    pub pending_reason: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProjectSaveResponse {
    pub project_id: ProjectId,
    pub sha256: String,
    pub project_toml_path: String,
    /// `true` when the saved `project.toml` waits for user trust in the Core approval panel.
    #[serde(default)]
    pub pending_config_trust: bool,
    /// Why this save waits for approval (see [`BotSaveResponse::pending_reason`]).
    #[serde(default)]
    pub pending_reason: Option<String>,
}

/// Result of `project_delete`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectDeleteResponse {
    pub project_id: ProjectId,
    pub name: String,
    /// Number of active/running sessions cancelled before deleting the Project.
    pub cancelled_sessions: usize,
    /// Number of sessions (chats and tasks) removed with the Project.
    pub deleted_sessions: usize,
    /// `true` when the Project's internal cloud workspace folder (`<home>/projects/<id>`) was
    /// removed. Always `false` for repo-backed Projects (user repositories are never deleted).
    pub workspace_removed: bool,
}

/// One Bot of this node in `bot_list_all`, whatever Projects it is attached to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BotListItem {
    pub bot_id: BotId,
    pub name: String,
    pub role: Option<String>,
    /// `None` for a global Bot (`<home>/bots/<slug>`); a Project for an older or
    /// repository-backed Bot that belongs to that one Project.
    pub scope_project_id: Option<ProjectId>,
    /// Projects the Bot works in: those whose `project.settings.toml` lists it in `bots` (with a
    /// trusted `project.toml`), or its own Project when it is Project-scoped.
    pub project_ids: Vec<ProjectId>,
    pub workspace_path: String,
    pub pending_config_trust: bool,
    pub paused: bool,
}

/// Result of `project_read_manifest`: the stored `project.toml` of a Project, so an editor
/// starts from the existing context mounts and repo path (review-3 U6).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProjectManifestView {
    pub project_id: ProjectId,
    /// The repository the Project is anchored in; `None` for a cloud Project.
    pub repo_path: Option<String>,
    pub manifest: ProjectManifest,
    pub project_toml_path: String,
    /// `true` while the file on disk waits for user trust.
    pub pending_config_trust: bool,
}

/// Kind of hash-pinned config awaiting trust.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConfigTrustKind {
    Bot,
    Project,
}

/// A `bot.toml` / `project.toml` saved on disk but not trusted yet (`SEC-S2`), rendered in
/// the approval panel with its exact content.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingConfigTrustItem {
    pub kind: ConfigTrustKind,
    pub project_id: Option<ProjectId>,
    pub bot_id: Option<BotId>,
    pub name: String,
    pub config_path: String,
    /// Canonical SHA-256 of `content`; the approval must echo it back.
    pub sha256: String,
    /// `true` if an older version of this file was trusted before.
    pub previously_trusted: bool,
    pub content: String,
    pub trigger_count: usize,
    pub context_mount_count: usize,
    /// Parse error, if the file cannot be activated as-is.
    pub parse_error: Option<String>,
}

/// User decision from the approval panel for one [`PendingConfigTrustItem`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConfigTrustDecisionInput {
    pub kind: ConfigTrustKind,
    #[serde(default)]
    pub project_id: Option<String>,
    #[serde(default)]
    pub bot_id: Option<String>,
    /// SHA-256 of the content the user reviewed.
    pub sha256: String,
    pub approved: bool,
    #[serde(default)]
    pub note: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConfigTrustResolution {
    pub kind: ConfigTrustKind,
    pub project_id: Option<ProjectId>,
    pub bot_id: Option<BotId>,
    pub approved: bool,
    pub sha256: String,
}

/// Where `package_import_zip` reads the archive from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PackageImportSource {
    Path(PathBuf),
    Bytes { filename: String, bytes: Vec<u8> },
}

/// Result of `package_import_zip` and `package_import_git`: installed after a passing security
/// review, or refused (invalid package, failed review).
pub use bs_core::PackageImportOutcome;

/// Result of `package_export_zip`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PackageExportView {
    pub package_id: String,
    pub version: String,
    /// Layer the exported copy came from (`local`, `installed` or `bundled`).
    pub layer: String,
    /// File written (trusted callers that passed `out_path`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub out_path: Option<String>,
    /// The archive, base64 (callers that did not pass `out_path`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bytes_base64: Option<String>,
    pub size_bytes: u64,
}

/// Filters for the trusted audit log viewer.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuditLogQueryInput {
    #[serde(default)]
    pub before_id: Option<i64>,
    #[serde(default)]
    pub limit: Option<usize>,
    #[serde(default)]
    pub actor: Option<String>,
    #[serde(default)]
    pub action_kind: Option<String>,
    #[serde(default)]
    pub decision: Option<String>,
    #[serde(default)]
    pub text: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AuditLogEntryView {
    pub id: i64,
    pub timestamp_ms: i64,
    pub actor: String,
    pub action_kind: String,
    pub target: String,
    pub decision: String,
    pub details: serde_json::Value,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AuditLogPage {
    pub entries: Vec<AuditLogEntryView>,
    /// Cursor for the next (older) page, or `None` at the end.
    pub next_before_id: Option<i64>,
}

/// Default and maximum page sizes for `audit_log_query`.
pub const AUDIT_PAGE_DEFAULT: usize = 50;
pub const AUDIT_PAGE_MAX: usize = 200;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PluginSettingsView {
    pub plugin_id: String,
    pub schema: BTreeMap<String, SettingFieldSchema>,
    pub values: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SkinDescriptor {
    pub id: String,
    pub name: String,
    pub description: Option<String>,
    pub layer: String,
    pub active: bool,
    pub polygon_hit_test: bool,
    /// The `[permissions]` its manifest declares (exec, net, fs, ...).
    #[serde(default)]
    pub permissions: ExtensionPermissions,
    /// The skin can be chosen: built-in, or external with a passing security review.
    pub trusted: bool,
}

/// Why config saves from `caller` wait for approval, in words for the user (review-3 U13).
/// `None` when the caller's saves are trusted at once.
pub fn config_save_approval_reason(caller: &IpcCaller) -> Option<String> {
    match caller {
        IpcCaller::Core | IpcCaller::TrustedWindow { .. } | IpcCaller::Skin { .. } => None,
        IpcCaller::UnknownWindow { .. } => {
            Some("This window is not part of Bot Swarm's own UI.".to_owned())
        }
    }
}

/// A save from the UI writes the whole file and approves it. When the file on disk changed
/// outside Bot Swarm (a Bot, `git pull`), that change waits for the user in the approval panel:
/// the save is refused, so the change is never approved together with an unrelated edit.
pub(crate) async fn refuse_outside_edit(
    state: &DesktopHostState,
    caller: &IpcCaller,
    auto_trust: bool,
    path: &Path,
) -> Result<()> {
    if !auto_trust || matches!(caller, IpcCaller::Core) || !path.is_file() {
        return Ok(());
    }
    match ConfigTrustVerifier::verify_file(&state.db, path).await? {
        TrustStatus::Trusted { .. } => Ok(()),
        _ => Err(DesktopError::InvalidArgument(format!(
            "{} changed outside Bot Swarm and waits for your approval. Approve or reject it in \
             the approval panel first, then save again.",
            path.file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| "The config".to_owned())
        ))),
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PackageInfoView {
    pub id: String,
    pub name: Option<String>,
    pub kind: ExtensionKind,
    pub version: String,
    pub layer: String,
    pub upgrade_status: UpgradeStatus,
    pub has_snapshots: bool,
    /// The package runs: built-in, a change the user approved, or an external package whose
    /// current files passed the Core security review.
    pub trusted: bool,
    /// The security review of the current files (external packages only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review: Option<bs_core::PackageReview>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PackageRollbackView {
    pub package_id: String,
    pub snapshot_id: String,
    pub restored_at_ms: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpstreamPrSubmitInput {
    pub package_id: String,
    pub upstream_owner: String,
    pub upstream_repo: String,
    pub base_branch: String,
    pub branch_name: String,
    pub title: String,
    pub body: String,
}

/// A sanitized PR, ready for the user's review. Never sent from here.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PreparedUpstreamPr {
    pub sanitized_request: UpstreamPrRequest,
    pub redactions: Vec<RedactionFinding>,
}

// ============================================================================
// Pure testable implementation functions (`*_impl`)
// ============================================================================

pub fn world_get_snapshot_impl(state: &DesktopHostState) -> WorldSnapshot {
    state.world_hub.snapshot()
}

pub async fn chat_send_message_impl(
    state: &DesktopHostState,
    bot_id: Option<String>,
    project_id: Option<String>,
    session_id: Option<String>,
    message: String,
) -> Result<ChatSendResponse> {
    chat_send_message_with_attachments_impl(
        state,
        bot_id,
        project_id,
        session_id,
        message,
        Vec::new(),
    )
    .await
}

/// Like [`chat_send_message_impl`], with files attached to the message (v1: images). The
/// uploads are checked before a session is touched; a message may then have no text. The
/// files are stored before the turn is queued and removed again if it cannot be queued.
pub async fn chat_send_message_with_attachments_impl(
    state: &DesktopHostState,
    bot_id: Option<String>,
    project_id: Option<String>,
    session_id: Option<String>,
    message: String,
    attachments: Vec<ChatAttachmentUpload>,
) -> Result<ChatSendResponse> {
    let validated = if attachments.is_empty() {
        Vec::new()
    } else {
        tokio::task::spawn_blocking(move || validate_chat_attachments(attachments))
            .await
            .map_err(|e| DesktopError::InvalidArgument(format!("attachment check failed: {e}")))??
    };
    if message.trim().is_empty() && validated.is_empty() {
        return Err(DesktopError::InvalidArgument(
            "chat message cannot be empty".to_owned(),
        ));
    }
    let parsed_bot = bot_id.as_deref().map(str::parse::<BotId>).transpose()?;
    let parsed_proj = project_id
        .as_deref()
        .map(str::parse::<ProjectId>)
        .transpose()?;

    let sess_id = match session_id {
        Some(raw) if !raw.trim().is_empty() => {
            let id = raw.parse::<SessionId>()?;
            ensure_chat_session_matches(state, &id, parsed_bot.as_ref(), parsed_proj.as_ref())
                .await?;
            id
        }
        _ => {
            let title = parsed_bot
                .as_ref()
                .map(|b| format!("Chat with {b}"))
                .unwrap_or_else(|| "Direct Chat".to_owned());
            state
                .scheduler
                .start_chat_session(
                    parsed_proj,
                    parsed_bot,
                    None,
                    title,
                    Some(TriggerProvenance::UserInteractive),
                )
                .await?
        }
    };

    let stored = if validated.is_empty() {
        Vec::new()
    } else {
        let paths = state.paths.clone();
        let sid = sess_id.clone();
        tokio::task::spawn_blocking(move || store_chat_attachments(&paths, &sid, validated))
            .await
            .map_err(|e| {
                DesktopError::InvalidArgument(format!("cannot store attachments: {e}"))
            })??
    };

    // Enqueue only (FR-S3): the reply streams to skins as `session_output_delta` /
    // `session_turn_finished` World deltas, so this IPC call never waits on the agent.
    // Dropping the completion receiver is fine; the turn still runs and persists its result.
    let _completion = match state
        .scheduler
        .submit_chat_turn_with_attachments(&sess_id, message, stored.clone())
        .await
    {
        Ok(completion) => completion,
        Err(err) => {
            remove_stored_attachments(&state.paths, &sess_id, &stored);
            return Err(err.into());
        }
    };
    Ok(ChatSendResponse {
        session_id: sess_id,
        output_text: String::new(),
        summary: String::new(),
        final_state: bs_proto::SessionState::Queued.as_str().to_owned(),
    })
}

/// Checks that `session_id` is a `chat` session of the Bot and Project the caller named, so a
/// pane that switched Bots cannot send into the previous Bot's session (review-3 U4).
///
/// When the caller names a Bot, the session must belong to that Bot and to exactly the named
/// Project (`None` included). When it names only a Project, the session must be in it.
pub(crate) async fn ensure_chat_session_matches(
    state: &DesktopHostState,
    session_id: &SessionId,
    bot_id: Option<&BotId>,
    project_id: Option<&ProjectId>,
) -> Result<SessionRecord> {
    let record = state
        .db
        .sessions()
        .get_session(session_id)
        .await?
        .ok_or_else(|| {
            DesktopError::InvalidArgument(format!("chat session `{session_id}` does not exist"))
        })?;
    if record.kind != SessionKind::Chat {
        return Err(DesktopError::InvalidArgument(format!(
            "session `{session_id}` is not a chat session"
        )));
    }
    let bot_mismatch = bot_id.is_some() && record.bot_id.as_ref() != bot_id;
    let project_mismatch =
        (bot_id.is_some() || project_id.is_some()) && record.project_id.as_ref() != project_id;
    if bot_mismatch || project_mismatch {
        return Err(DesktopError::InvalidArgument(format!(
            "chat session `{session_id}` belongs to another bot or project"
        )));
    }
    Ok(record)
}

pub async fn group_chat_post_impl(
    state: &DesktopHostState,
    channel_id: String,
    project_id: Option<String>,
    sender_id: Option<String>,
    body: String,
    reply_to_msg_id: Option<String>,
) -> Result<GroupChatPostResponse> {
    let parsed_proj = project_id
        .as_deref()
        .map(str::parse::<ProjectId>)
        .transpose()?;
    let outcome: GroupChatRouteOutcome = state
        .group_chat
        .post_message(GroupChatPost {
            channel_id,
            project_id: parsed_proj,
            sender_kind: SenderKind::User,
            sender_id: sender_id.unwrap_or_else(|| "user".to_owned()),
            body,
            reply_to_msg_id,
        })
        .await?;

    Ok(GroupChatPostResponse {
        msg_id: outcome.message.msg_id,
        woken_bots: outcome.woken_bots,
        woken_sessions: outcome.woken_sessions,
        paused_for_turn_limit: outcome.paused_for_turn_limit,
        pause_banner: outcome.pause_banner,
        consecutive_bot_turns: outcome.consecutive_bot_turns,
    })
}

/// Most messages `chat_history` / `group_chat_history` return when the caller sets no limit.
pub const DEFAULT_CHAT_HISTORY_LIMIT: usize = 200;

/// Display name of a Bot from the World snapshot, if it is known.
fn bot_display_names(state: &DesktopHostState) -> BTreeMap<String, String> {
    state
        .world_hub
        .bots()
        .into_iter()
        .map(|b| (b.id.to_string(), b.name))
        .collect()
}

fn history_limit(limit: Option<u32>) -> usize {
    limit
        .map(|l| l as usize)
        .filter(|l| *l > 0)
        .unwrap_or(DEFAULT_CHAT_HISTORY_LIMIT)
}

fn keep_last<T>(mut items: Vec<T>, limit: usize) -> Vec<T> {
    if items.len() > limit {
        items.drain(..items.len() - limit);
    }
    items
}

/// `sender_id` of the system message that opens a session started by `/new` of an older
/// build. The Skin SDK shows it as a divider ("New session started").
pub const SESSION_DIVIDER_SENDER_ID: &str = "session_divider";

/// Turns stored `session_events` of a chat session into transcript messages: user messages,
/// assistant answers (failed or cancelled turns as system notes), task callbacks, and the
/// divider of a session that an older build's `/new` started.
fn chat_messages_from_events(
    record: &SessionRecord,
    events: Vec<bs_storage::SessionEventRecord>,
    bot_names: &BTreeMap<String, String>,
) -> Vec<ChatHistoryMessage> {
    let bot_id = record
        .bot_id
        .as_ref()
        .map(ToString::to_string)
        .unwrap_or_else(|| "bot".to_owned());
    let bot_name = bot_names
        .get(&bot_id)
        .cloned()
        .unwrap_or_else(|| bot_id.clone());
    let text_of = |payload: &serde_json::Value| {
        payload
            .get("text")
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default()
            .to_owned()
    };
    let mut out = Vec::new();
    for ev in events {
        let msg_id = format!("ev_{}", ev.id);
        match ev.role.as_str() {
            "user" => {
                let raw_body = text_of(&ev.payload);
                let (source, source_label, sender_name, body) =
                    if let Some(rest) = raw_body.strip_prefix("[via Telegram, from ") {
                        if let Some((who, after)) = rest.split_once("]\n") {
                            (
                                Some("telegram".to_owned()),
                                Some("Telegram".to_owned()),
                                Some(who.to_owned()),
                                after.to_owned(),
                            )
                        } else {
                            (None, None, Some("You".to_owned()), raw_body)
                        }
                    } else {
                        (None, None, Some("You".to_owned()), raw_body)
                    };
                out.push(ChatHistoryMessage {
                    msg_id,
                    sender_kind: "user".to_owned(),
                    sender_id: "user".to_owned(),
                    sender_name,
                    body,
                    created_at_ms: ev.created_at_ms,
                    mentions: Vec::new(),
                    task_callback: None,
                    attachments: bs_proto::attachments_from_payload(&ev.payload),
                    source,
                    source_label,
                });
            }
            "assistant" => {
                let final_state = ev
                    .payload
                    .get("final_state")
                    .cloned()
                    .and_then(|v| serde_json::from_value::<SessionState>(v).ok());
                let failed = matches!(
                    final_state,
                    Some(SessionState::Failed | SessionState::Cancelled)
                );
                out.push(ChatHistoryMessage {
                    msg_id,
                    sender_kind: if failed { "system" } else { "bot" }.to_owned(),
                    sender_id: bot_id.clone(),
                    sender_name: Some(match (failed, final_state) {
                        (true, Some(s)) => format!("{bot_name} ({s})"),
                        _ => bot_name.clone(),
                    }),
                    body: text_of(&ev.payload),
                    created_at_ms: ev.created_at_ms,
                    mentions: Vec::new(),
                    task_callback: None,
                    attachments: Vec::new(),
                    source: None,
                    source_label: None,
                });
            }
            "system_task_callback" => {
                if let Ok(cb) = serde_json::from_value::<TaskCallbackEvent>(ev.payload) {
                    out.push(ChatHistoryMessage {
                        msg_id,
                        sender_kind: "system".to_owned(),
                        sender_id: cb.task_session_id.to_string(),
                        sender_name: Some("Task Completed".to_owned()),
                        body: cb.summary.clone(),
                        created_at_ms: ev.created_at_ms,
                        mentions: Vec::new(),
                        task_callback: Some(cb),
                        attachments: Vec::new(),
                        source: None,
                        source_label: None,
                    });
                }
            }
            // An older build's `/new` started this session: the transcript shows a divider.
            bs_core::CHAT_SESSION_STARTED_EVENT_ROLE => out.push(ChatHistoryMessage {
                msg_id,
                sender_kind: "system".to_owned(),
                sender_id: SESSION_DIVIDER_SENDER_ID.to_owned(),
                sender_name: Some("Bot Swarm".to_owned()),
                body: text_of(&ev.payload),
                created_at_ms: ev.created_at_ms,
                mentions: Vec::new(),
                task_callback: None,
                attachments: Vec::new(),
                source: None,
                source_label: None,
            }),
            _ => {}
        }
    }
    out
}

/// Stored transcript of a Bot's direct chat (review-3 U5).
///
/// With `session_id`, reads that chat after the same Bot/Project check as
/// `chat_send_message`. Without it, picks the Bot's most recently used direct chat in exactly
/// that Project (group chat sessions are not direct chats), so a restarted app continues the
/// conversation. Returns the last `limit` messages, oldest first.
pub async fn chat_history_impl(
    state: &DesktopHostState,
    bot_id: Option<String>,
    project_id: Option<String>,
    session_id: Option<String>,
    limit: Option<u32>,
) -> Result<ChatHistoryResponse> {
    let parsed_bot = bot_id.as_deref().map(str::parse::<BotId>).transpose()?;
    let parsed_proj = project_id
        .as_deref()
        .map(str::parse::<ProjectId>)
        .transpose()?;
    let record = match session_id {
        Some(raw) if !raw.trim().is_empty() => {
            let id = raw.parse::<SessionId>()?;
            Some(
                ensure_chat_session_matches(state, &id, parsed_bot.as_ref(), parsed_proj.as_ref())
                    .await?,
            )
        }
        _ => {
            let Some(bot) = parsed_bot.as_ref() else {
                return Err(DesktopError::InvalidArgument(
                    "chat_history needs a bot_id or a session_id".to_owned(),
                ));
            };
            state
                .scheduler
                .latest_direct_chat(parsed_proj.as_ref(), bot)
                .await?
        }
    };
    let Some(record) = record else {
        return Ok(ChatHistoryResponse {
            session_id: None,
            messages: Vec::new(),
        });
    };
    // Each of these roles is one message, so the tail query reads only what is shown
    // (review-3 R11).
    let events = state
        .db
        .sessions()
        .list_session_events_tail(
            &record.session_id,
            &[
                "user",
                "assistant",
                bs_core::TASK_CALLBACK_EVENT_ROLE,
                bs_core::CHAT_SESSION_STARTED_EVENT_ROLE,
            ],
            history_limit(limit),
        )
        .await?;
    let messages = chat_messages_from_events(&record, events, &bot_display_names(state));
    Ok(ChatHistoryResponse {
        session_id: Some(record.session_id),
        messages: keep_last(messages, history_limit(limit)),
    })
}

/// The direct chats of `bot_id`, newest activity first: in exactly `project_id` (`None`:
/// outside any Project), or, with `all_projects`, in every Project and outside any Project
/// (`project_id` is ignored then). The sidebar lists them under the Bot; `chat_history` and
/// `chat_send_message` take a chat's `session_id`.
pub async fn chat_list_impl(
    state: &DesktopHostState,
    bot_id: String,
    project_id: Option<String>,
    all_projects: Option<bool>,
) -> Result<Vec<ChatListItem>> {
    let bot = bot_id.parse::<BotId>()?;
    let project = project_id
        .as_deref()
        .map(str::parse::<ProjectId>)
        .transpose()?;
    let scope = if all_projects.unwrap_or(false) {
        DirectChatScope::AnyProject
    } else {
        DirectChatScope::Project(project.as_ref())
    };
    Ok(state
        .scheduler
        .list_direct_chats(scope, &bot)
        .await?
        .into_iter()
        .map(|chat| ChatListItem {
            session_id: chat.session_id,
            project_id: chat.project_id,
            title: chat.title,
            last_text: chat.last_text,
            last_from_user: chat.last_from_user,
            created_at_ms: chat.created_at_ms,
            updated_at_ms: chat.updated_at_ms,
            finished_at_ms: chat.finished_at_ms,
        })
        .collect())
}

/// Finishes (`finished`) or resumes the direct chat `session_id`. A finished chat is listed
/// with its `finished_at_ms` and takes no message until it is resumed; its history stays
/// readable.
pub async fn chat_set_finished_impl(
    state: &DesktopHostState,
    session_id: String,
    finished: bool,
) -> Result<()> {
    let id = session_id.parse::<SessionId>()?;
    if finished {
        state.scheduler.finish_direct_chat(&id).await?;
    } else {
        state.scheduler.resume_direct_chat(&id).await?;
    }
    Ok(())
}

/// Gives the direct chat `session_id` the title `title`. An empty title brings back the
/// automatic one (the first message).
pub async fn chat_rename_impl(
    state: &DesktopHostState,
    session_id: String,
    title: String,
) -> Result<()> {
    let id = session_id.parse::<SessionId>()?;
    state.scheduler.rename_direct_chat(&id, &title).await?;
    Ok(())
}

/// Reads an attachment of a message in `session_id`, which must be an existing direct chat
/// session (as for `chat_history`). The id is checked before it becomes a path inside that
/// session's attachment folder; no path is taken from the caller.
pub async fn chat_attachment_get_impl(
    state: &DesktopHostState,
    session_id: String,
    attachment_id: String,
) -> Result<ChatAttachmentData> {
    if !bs_proto::is_valid_attachment_id(&attachment_id) {
        return Err(DesktopError::InvalidArgument(
            "invalid attachment id".to_owned(),
        ));
    }
    let id = session_id.parse::<SessionId>()?;
    ensure_chat_session_matches(state, &id, None, None).await?;
    let paths = state.paths.clone();
    tokio::task::spawn_blocking(move || read_chat_attachment(&paths, &id, &attachment_id))
        .await
        .map_err(|e| DesktopError::InvalidArgument(format!("cannot read attachment: {e}")))?
}

/// Resolves and reads a local image referenced in a chat message (e.g. `![alt](/path/to/shot.png)`,
/// `file:///...`, `~/...`, or a relative path inside the Project / default workdir / session tmp).
///
/// Only Bot Swarm's own UI (`main-skin` and trusted Core windows) may call this. Enforces the
/// sandbox deny list (allowing explicit workspace carve-outs inside Bot Swarm home), size limits,
/// and raster image magic-byte validation (`PNG`, `JPEG`, `GIF`, `WebP`).
pub async fn chat_image_get_impl(
    state: &DesktopHostState,
    caller_window_label: &str,
    path: String,
    project_id: Option<String>,
    session_id: Option<String>,
) -> Result<ChatAttachmentData> {
    let caller = classify_ipc_caller(state, caller_window_label);
    if !caller.is_own_ui() {
        return Err(DesktopError::UntrustedWindowCaller {
            label: caller_window_label.to_owned(),
        });
    }

    let user_home = bs_storage::os_user_home();
    let parsed_path = parse_local_image_path(&path, user_home.as_deref())?;
    let parsed_project = project_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::parse::<ProjectId>)
        .transpose()?;
    let parsed_session = session_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::parse::<SessionId>)
        .transpose()?;

    let candidate_path = if parsed_path.is_absolute() {
        parsed_path
    } else {
        let mut bases: Vec<PathBuf> = Vec::new();
        if let Some(pid) = &parsed_project {
            if let Ok(Some(record)) = state.db.projects().get_project(pid).await {
                if let Some(repo_root) =
                    bs_storage::resolve_project_repo_root(&record, user_home.as_deref())
                {
                    bases.push(repo_root);
                }
                let mount_base = bs_storage::local_mount_base(&record, user_home.as_deref());
                for mount in &record.manifest.context {
                    if let bs_proto::ContextMountSpec::LocalDir {
                        path: mount_path, ..
                    } = mount
                    {
                        if let Ok(root) = bs_storage::resolve_local_mount_root(
                            mount_path,
                            &mount_base,
                            user_home.as_deref(),
                        ) {
                            bases.push(root);
                        }
                    }
                }
            }
            if let Ok(project_dir) = state.paths.project_dir(pid) {
                bases.push(project_dir.join("context"));
            }
        }
        bases.push(state.paths.default_workdir());
        if let Some(sid) = &parsed_session {
            bases.push(
                bs_runtime::RuntimeConfig::for_app_paths(&state.paths)
                    .session_tmp_root
                    .join(sid.as_str()),
            );
        }

        bases
            .iter()
            .map(|base| base.join(&parsed_path))
            .find(|p| p.is_file())
            .or_else(|| bases.first().map(|base| base.join(&parsed_path)))
            .ok_or_else(|| DesktopError::NotFound(format!("image `{path}` not found")))?
    };

    let canonical = tokio::fs::canonicalize(&candidate_path)
        .await
        .map_err(|_| DesktopError::NotFound(format!("image `{path}` not found")))?;

    let policy_paths = bs_runtime::sandbox_policy::SandboxPolicyPaths::for_app_paths(&state.paths);
    let deny_rules = bs_runtime::sandbox_policy::DenyRules::load(&state.db, &policy_paths).await?;
    if let Some(rule) = deny_rules.covering(&canonical) {
        let mut allowed_carveouts = vec![
            bs_sandbox::canonicalize_best_effort(&state.paths.default_workdir()),
            bs_sandbox::canonicalize_best_effort(&state.paths.worktrees_dir()),
            bs_sandbox::canonicalize_best_effort(&state.paths.telegram_attachments_dir()),
        ];
        if let Some(pid) = &parsed_project {
            if let Ok(project_dir) = state.paths.project_dir(pid) {
                allowed_carveouts.push(bs_sandbox::canonicalize_best_effort(
                    &project_dir.join("context"),
                ));
            }
        }
        if let Some(sid) = &parsed_session {
            if let Ok(att_dir) = state.paths.session_attachments_dir(sid) {
                allowed_carveouts.push(bs_sandbox::canonicalize_best_effort(&att_dir));
            }
        }
        let carved_out = rule.source == bs_runtime::sandbox_policy::DenySource::Core
            && allowed_carveouts
                .iter()
                .any(|root| canonical.starts_with(root));
        if !carved_out {
            return Err(DesktopError::ForbiddenPath(format!(
                "image path `{}` is blocked by sandbox policy",
                canonical.display()
            )));
        }
    }

    tokio::task::spawn_blocking(move || read_local_chat_image(&canonical))
        .await
        .map_err(|e| DesktopError::InvalidArgument(format!("cannot read image: {e}")))?
}

/// Stored messages of a group chat channel in one Project (or in none), oldest first, including
/// the answers of woken Bots (review-3 U5).
pub async fn group_chat_history_impl(
    state: &DesktopHostState,
    channel_id: String,
    project_id: Option<String>,
    limit: Option<u32>,
) -> Result<Vec<ChatHistoryMessage>> {
    let parsed_proj = project_id
        .as_deref()
        .map(str::parse::<ProjectId>)
        .transpose()?;
    // `group_chat_post` stores a message under the Project named by the post, or by a
    // `proj:<id>:<topic>` channel when the post names none.
    let effective_proj = parsed_proj
        .clone()
        .or_else(|| bs_core::project_from_channel_id(&channel_id));
    // One conversation per Project (review-3 U24): `workspace` / `group` mean
    // `proj:<id>:workspace`, and messages stored under those old names before still show.
    let canonical = bs_core::canonical_channel_id(&channel_id, effective_proj.as_ref());
    let mut channels = vec![canonical.clone()];
    if effective_proj
        .as_ref()
        .is_some_and(|p| canonical == bs_core::project_workspace_channel_id(p))
    {
        channels.extend(
            bs_core::LEGACY_PROJECT_CHANNEL_ALIASES
                .iter()
                .map(|alias| (*alias).to_owned()),
        );
    }
    let mut stored = Vec::new();
    for channel in &channels {
        stored.extend(
            state
                .db
                .group_chat()
                .list_group_messages_since_hlc(channel, None, None)
                .await?,
        );
    }
    if channels.len() > 1 {
        stored.sort_by_key(|m| m.created_at_ms);
    }
    let bot_names = bot_display_names(state);
    let messages: Vec<ChatHistoryMessage> = stored
        .into_iter()
        .filter(|m| m.project_id == effective_proj)
        .map(|m| {
            let from_telegram = m.source == bs_storage::GROUP_MESSAGE_SOURCE_TELEGRAM;
            let sender_name = match m.sender_kind.as_str() {
                "user" if from_telegram => {
                    let display = m
                        .source_meta
                        .as_ref()
                        .and_then(|meta| meta.get("display_name"))
                        .and_then(|v| v.as_str())
                        .map(str::trim)
                        .filter(|s| !s.is_empty());
                    let username = m
                        .source_meta
                        .as_ref()
                        .and_then(|meta| meta.get("username"))
                        .and_then(|v| v.as_str())
                        .map(str::trim)
                        .filter(|s| !s.is_empty());
                    match (display, username) {
                        (Some(d), Some(u)) if !d.eq_ignore_ascii_case(&format!("@{u}")) => {
                            Some(format!("{d} (@{u})"))
                        }
                        (Some(d), _) => Some(d.to_owned()),
                        (None, Some(u)) => Some(format!("@{u}")),
                        (None, None) => Some("Telegram User".to_owned()),
                    }
                }
                "user" => Some("You".to_owned()),
                _ => bot_names.get(&m.sender_id).cloned(),
            };
            ChatHistoryMessage {
                msg_id: m.msg_id,
                sender_kind: match m.sender_kind.as_str() {
                    "user" => "user",
                    "bot" => "bot",
                    _ => "system",
                }
                .to_owned(),
                sender_id: m.sender_id,
                sender_name,
                body: m.body,
                created_at_ms: m.created_at_ms,
                mentions: m.mentions,
                task_callback: None,
                attachments: m.attachments,
                source: from_telegram.then(|| bs_storage::GROUP_MESSAGE_SOURCE_TELEGRAM.to_owned()),
                source_label: from_telegram.then(|| "Telegram".to_owned()),
            }
        })
        .collect();
    Ok(keep_last(messages, history_limit(limit)))
}

pub async fn session_spawn_task_impl(
    state: &DesktopHostState,
    origin_session_id: String,
    title: String,
    distilled_brief: String,
    context_refs: Vec<String>,
    isolate_worktree: bool,
    workflow_id: Option<String>,
) -> Result<SessionId> {
    let origin = origin_session_id.parse::<SessionId>()?;
    let spawned = state
        .scheduler
        .spawn_task_from_chat(
            &origin,
            title,
            distilled_brief,
            context_refs,
            isolate_worktree,
            workflow_id,
        )
        .await?;
    Ok(spawned)
}

/// Starts a task with no origin chat session (for example from a skin's composer before any
/// chat turn). The task runs for `bot_id` in `project_id` as a user-interactive launch.
#[allow(clippy::too_many_arguments)]
pub async fn session_spawn_detached_task_impl(
    state: &DesktopHostState,
    project_id: Option<String>,
    bot_id: Option<String>,
    title: String,
    distilled_brief: String,
    context_refs: Vec<String>,
    isolate_worktree: bool,
    workflow_id: Option<String>,
) -> Result<SessionId> {
    let parsed_proj = project_id
        .as_deref()
        .map(str::parse::<ProjectId>)
        .transpose()?;
    let parsed_bot = bot_id.as_deref().map(str::parse::<BotId>).transpose()?;
    Ok(state
        .scheduler
        .start_background_session(BackgroundSessionRequest {
            project_id: parsed_proj,
            bot_id: parsed_bot,
            kind: SessionKind::Task,
            title,
            prompt: distilled_brief.clone(),
            distilled_brief: Some(distilled_brief),
            context_refs,
            workflow_id,
            isolate_worktree,
            trigger_provenance: Some(TriggerProvenance::UserInteractive),
        })
        .await?)
}

pub async fn session_steer_impl(
    state: &DesktopHostState,
    session_id: String,
    instruction: String,
) -> Result<()> {
    let sid = session_id.parse::<SessionId>()?;
    state.scheduler.steer_session(&sid, instruction).await?;
    Ok(())
}

pub async fn session_cancel_impl(state: &DesktopHostState, session_id: String) -> Result<()> {
    let sid = session_id.parse::<SessionId>()?;
    state.scheduler.cancel_session(&sid).await?;
    Ok(())
}

/// Rebuilds the task worktree handle for `sid` from the persisted session row.
///
/// The base commit is the merge base of the project repository's `HEAD` and the task branch
/// ([`bs_sandbox::WorktreeManager::reopen_task_worktree`]), the same as the headless daemon.
/// Returns the repository root together with the handle.
async fn resolve_session_worktree(
    state: &DesktopHostState,
    sid: &SessionId,
) -> Result<(PathBuf, TaskWorktree)> {
    let rec = state
        .db
        .sessions()
        .get_session(sid)
        .await?
        .ok_or_else(|| DesktopError::NotFound(format!("session `{sid}`")))?;
    let (Some(wt_path), Some(wt_branch)) =
        (rec.worktree_path.as_ref(), rec.worktree_branch.as_ref())
    else {
        return Err(DesktopError::InvalidArgument(format!(
            "session `{sid}` has no isolated worktree"
        )));
    };
    let repo_root = resolve_repo_root_for_session(state, &rec)
        .await?
        .ok_or_else(|| {
            DesktopError::InvalidArgument(format!(
                "session `{sid}` project has no local repository"
            ))
        })?;
    let bot_id = rec
        .bot_id
        .clone()
        .unwrap_or_else(|| BotId::new("bot_contractor"));

    let wt = state
        .worktree_manager
        .reopen_task_worktree(&repo_root, sid, &bot_id, wt_branch, Path::new(wt_path))
        .await?;
    Ok((repo_root, wt))
}

/// Finds the repository that the scheduler created the session's worktree in: the project's
/// `repo_path`, or else its first local directory context mount.
async fn resolve_repo_root_for_session(
    state: &DesktopHostState,
    rec: &SessionRecord,
) -> Result<Option<PathBuf>> {
    let Some(proj_id) = rec.project_id.as_ref() else {
        return Ok(None);
    };
    let Some(proj) = state.db.projects().get_project(proj_id).await? else {
        return Ok(None);
    };
    Ok(bs_storage::resolve_project_repo_root(
        &proj,
        bs_storage::os_user_home().as_deref(),
    ))
}

pub async fn worktree_get_diff_impl(
    state: &DesktopHostState,
    session_id: String,
) -> Result<WorktreeSummary> {
    let sid = session_id.parse::<SessionId>()?;
    let (_repo, wt) = resolve_session_worktree(state, &sid).await?;
    Ok(state.worktree_manager.inspect_worktree_diff(&wt).await?)
}

/// Merges a finished task's branch into the repository `HEAD`, the same as the headless daemon.
///
/// Refuses while the task can still run (cancel it first), and, in
/// [`bs_sandbox::WorktreeManager::merge_worktree_fast_forward_or_check`], when the worktree or
/// the target checkout has uncommitted changes. With `cleanup`, a clean merge removes the
/// worktree and deletes the merged branch; neither is ever forced.
pub async fn worktree_merge_impl(
    state: &DesktopHostState,
    session_id: String,
    cleanup: Option<bool>,
) -> Result<WorktreeMergeView> {
    let sid = session_id.parse::<SessionId>()?;
    require_finished_session(state, &sid, "merging").await?;
    let (repo_root, wt) = resolve_session_worktree(state, &sid).await?;
    let outcome = state
        .worktree_manager
        .merge_worktree_fast_forward_or_check(&repo_root, &wt)
        .await?;

    let merged = matches!(outcome, MergeOutcome::MergedCleanly { .. });
    let mut removed = false;
    if cleanup.unwrap_or(false) && merged {
        removed = match state
            .worktree_manager
            .remove_clean_worktree(&repo_root, &wt, true)
            .await
        {
            Ok(()) => true,
            Err(err) => {
                tracing::warn!(session_id = %sid, error = %err, "merged, but the worktree was not removed");
                false
            }
        };
    }
    if merged {
        // The task's work is in `HEAD` now: the session no longer offers Merge / Discard.
        detach_session_worktree(state, &sid, removed).await?;
    }
    Ok(WorktreeMergeView::from_merge(sid, outcome, removed))
}

/// Throws a task's work away: removes its worktree (uncommitted changes included) and deletes
/// its branch, without merging anything into the repository (review-3 U3).
///
/// Refuses while the task still runs; cancel it first.
pub async fn worktree_discard_impl(
    state: &DesktopHostState,
    session_id: String,
) -> Result<WorktreeMergeView> {
    let sid = session_id.parse::<SessionId>()?;
    require_finished_session(state, &sid, "discarding").await?;
    let (repo_root, wt) = resolve_session_worktree(state, &sid).await?;
    state
        .worktree_manager
        .cleanup_worktree(&repo_root, &wt, true)
        .await?;
    detach_session_worktree(state, &sid, true).await?;
    Ok(WorktreeMergeView {
        message: format!(
            "Discarded: worktree and branch {} deleted; nothing was merged.",
            wt.branch_name
        ),
        session_id: sid,
        outcome: WorktreeActionOutcome::Discarded,
        commit_sha: None,
        conflicting_files: Vec::new(),
        worktree_removed: true,
    })
}

/// Errors unless the session has finished (completed, failed or cancelled): a task that runs or
/// waits for input can still write to its worktree.
async fn require_finished_session(
    state: &DesktopHostState,
    sid: &SessionId,
    action: &str,
) -> Result<()> {
    let rec = state
        .db
        .sessions()
        .get_session(sid)
        .await?
        .ok_or_else(|| DesktopError::NotFound(format!("session `{sid}`")))?;
    if rec.state.is_terminal() {
        return Ok(());
    }
    Err(DesktopError::InvalidArgument(format!(
        "session `{sid}` is still {}; cancel it before {action} its worktree",
        rec.state
    )))
}

/// Forgets a session's task branch (and its worktree path when `removed`) in the database and
/// the World, so skins stop offering worktree actions for it.
async fn detach_session_worktree(
    state: &DesktopHostState,
    sid: &SessionId,
    removed: bool,
) -> Result<()> {
    if let Some(mut rec) = state.db.sessions().get_session(sid).await? {
        rec.worktree_branch = None;
        if removed {
            rec.worktree_path = None;
        }
        rec.updated_at_ms = now_ms_i64();
        state.db.sessions().upsert_session(&rec).await?;
    }
    state.world_hub.modify_session(sid, |sess| {
        sess.worktree_branch = None;
        sess.updated_at_ms = now_ms_i64().max(0) as u64;
        true
    });
    Ok(())
}

/// The catalog principal of an IPC caller: Bot Swarm's own UI is the user; any other window
/// sees only catalogs open to every agent (review-3 P8).
pub fn catalog_principal_for(caller: &IpcCaller) -> CatalogPrincipal {
    if caller.may_manage_installed_packages() {
        CatalogPrincipal::User
    } else {
        CatalogPrincipal::Untrusted
    }
}

pub async fn catalog_list_impl(
    state: &DesktopHostState,
    principal: &CatalogPrincipal,
) -> Result<Vec<CatalogWithItems>> {
    let mut descriptors = state.registry.list_catalogs(principal)?;
    descriptors.sort_by(|a, b| a.catalog_id.cmp(&b.catalog_id));
    let mut out = Vec::with_capacity(descriptors.len());
    for desc in descriptors {
        let (items, mut load_errors) = match state
            .registry
            .list_catalog_items(&desc.catalog_id, principal)
            .await
        {
            Ok(items) => (items, Vec::new()),
            Err(err) => (
                Vec::new(),
                vec![CatalogLoadError {
                    file: None,
                    reason: err.to_string(),
                }],
            ),
        };
        if desc.catalog_id == WORKFLOWS_CATALOG_ID {
            let report = scan_workflows_in_dirs(&desktop_workflow_dirs(state));
            load_errors.extend(report.errors.into_iter().map(|e| CatalogLoadError {
                file: Some(e.file),
                reason: e.reason,
            }));
        }
        out.push(CatalogWithItems {
            descriptor: desc,
            items,
            load_errors,
        });
    }
    Ok(out)
}

pub async fn catalog_launch_impl(
    state: &DesktopHostState,
    principal: &CatalogPrincipal,
    catalog_id: String,
    item_id: String,
    project_id: Option<String>,
    bot_id: Option<String>,
    params: Option<serde_json::Value>,
) -> Result<SessionId> {
    let parsed_proj = project_id
        .as_deref()
        .map(str::parse::<ProjectId>)
        .transpose()?;
    let parsed_bot = bot_id.as_deref().map(str::parse::<BotId>).transpose()?;
    // The caller must see the catalog, and the session it starts runs for this Bot and
    // Project: the plugin's `permissions.agents` must allow both (review-3 P8).
    state
        .registry
        .check_catalog_access(&catalog_id, principal)?;
    state.registry.check_catalog_access(
        &catalog_id,
        &CatalogPrincipal::Agent {
            bot_id: bot_id.clone(),
            project_id: project_id.clone(),
        },
    )?;
    if catalog_id == WORKFLOWS_CATALOG_ID {
        return launch_workflow(state, item_id, parsed_proj, parsed_bot, params).await;
    }
    let prompt_text = params
        .as_ref()
        .and_then(|v| v.get("prompt"))
        .and_then(|v| v.as_str())
        .map(ToOwned::to_owned)
        .unwrap_or_else(|| format!("Run catalog `{catalog_id}` item `{item_id}`"));

    let session_id = state
        .scheduler
        .start_background_session(BackgroundSessionRequest {
            project_id: parsed_proj,
            bot_id: parsed_bot,
            kind: SessionKind::Task,
            title: format!("{catalog_id}: {item_id}"),
            prompt: prompt_text,
            distilled_brief: params.map(|p| p.to_string()),
            context_refs: Vec::new(),
            workflow_id: None,
            isolate_worktree: false,
            trigger_provenance: Some(TriggerProvenance::UserInteractive),
        })
        .await?;

    Ok(session_id)
}

/// Starts a real workflow run (`T5.3`). The launch fields of the `workflows` catalog
/// (`project_id`, `bot_id`, `isolate_worktree`) are taken out; the other params are the
/// workflow's inputs.
async fn launch_workflow(
    state: &DesktopHostState,
    workflow_id: String,
    project_id: Option<ProjectId>,
    bot_id: Option<BotId>,
    params: Option<serde_json::Value>,
) -> Result<SessionId> {
    let mut inputs = match params {
        None | Some(serde_json::Value::Null) => serde_json::Map::new(),
        Some(serde_json::Value::Object(map)) => map,
        Some(other) => {
            return Err(DesktopError::InvalidArgument(format!(
                "workflow params must be a JSON object, got `{other}`"
            )))
        }
    };
    let isolate_worktree = inputs
        .remove("isolate_worktree")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let take_id = |inputs: &mut serde_json::Map<String, serde_json::Value>, key: &str| {
        inputs
            .remove(key)
            .and_then(|v| v.as_str().map(ToOwned::to_owned))
            .filter(|s| !s.is_empty())
    };
    let project_id = match project_id {
        Some(pid) => {
            inputs.remove("project_id");
            Some(pid)
        }
        None => take_id(&mut inputs, "project_id")
            .map(|s| s.parse::<ProjectId>())
            .transpose()?,
    };
    let bot_id = match bot_id {
        Some(bid) => {
            inputs.remove("bot_id");
            Some(bid)
        }
        None => take_id(&mut inputs, "bot_id")
            .map(|s| s.parse::<BotId>())
            .transpose()?,
    };
    let mut req = bs_runtime::WorkflowRunRequest::new(workflow_id);
    req.project_id = project_id;
    req.bot_id = bot_id;
    req.inputs = serde_json::Value::Object(inputs);
    req.isolate_worktree = isolate_worktree;
    let started = bs_runtime::start_workflow_run(
        &state.scheduler,
        &state.db,
        &state.world_hub,
        state.paths.home_dir(),
        req,
    )
    .await
    .map_err(|e| match e {
        bs_runtime::WorkflowRunError::Core(err) => DesktopError::Core(err),
        bs_runtime::WorkflowRunError::Workflow(err) => DesktopError::Plugin(err),
        other => DesktopError::InvalidArgument(other.to_string()),
    })?;
    Ok(started.session_id)
}

/// The stored record of a Bot. A skin often knows only the Bot id; its project then comes from
/// the World.
pub(crate) async fn find_bot_record(
    state: &DesktopHostState,
    bot_id: &str,
    project_id: Option<&str>,
) -> Result<(BotId, Option<ProjectId>, BotRecord)> {
    let bid = bot_id.parse::<BotId>()?;
    let mut pid = project_id.map(str::parse::<ProjectId>).transpose()?;
    if pid.is_none() {
        pid = state
            .world_hub
            .snapshot()
            .bots
            .into_iter()
            .find(|b| b.id == bid)
            .and_then(|b| b.project_id);
    }

    let mut rec = state.db.bots().get_bot(pid.as_ref(), &bid).await?;
    // A global Bot is found from any Project it works in.
    if rec.is_none() && pid.is_some() {
        rec = state.db.bots().get_bot(None, &bid).await?;
    }
    let rec = rec.ok_or_else(|| DesktopError::NotFound(format!("bot `{bid}`")))?;
    Ok((bid, rec.scope_project_id.clone(), rec))
}

/// Newest entries of a Bot's memory that its profile and its editor show.
const SHOWN_MEMORY_ENTRIES: usize = 200;

pub async fn bot_read_workspace_impl(
    state: &DesktopHostState,
    bot_id: String,
    project_id: Option<String>,
) -> Result<BotWorkspaceView> {
    let (bid, pid, rec) = find_bot_record(state, &bot_id, project_id.as_deref()).await?;

    let workspace = PathBuf::from(&rec.workspace_path);
    let ctx = load_bot_context(&workspace, SHOWN_MEMORY_ENTRIES).await?;
    let bot_toml = tokio::fs::read_to_string(workspace.join("bot.toml")).await?;
    Ok(BotWorkspaceView {
        bot_id: bid,
        project_id: pid,
        workspace_path: rec.workspace_path,
        manifest: ctx.manifest,
        bot_toml,
        soul_md: ctx.soul_md,
        agents_md: ctx.agents_md,
        recent_memories: ctx
            .recent_memories
            .into_iter()
            .map(|m| MemoryEntryView {
                file_name: m.file_name,
                content: m.content,
                modified_ms: m.modified_ms,
            })
            .collect(),
    })
}

/// Deletes one entry of a Bot's memory (a `file_name` of [`bot_read_workspace_impl`]). Only the
/// main skin, where the user looks at the Bot's profile, may do it. Audited.
pub async fn bot_memory_forget_impl(
    state: &DesktopHostState,
    caller_window_label: &str,
    bot_id: String,
    file_name: String,
) -> Result<()> {
    ensure_approval_caller(caller_window_label)?;
    let (bid, _, rec) = find_bot_record(state, &bot_id, None).await?;
    bs_storage::delete_memory_entry(Path::new(&rec.workspace_path), &file_name).await?;
    audit_best_effort(
        state,
        classify_ipc_caller(state, caller_window_label).audit_actor(),
        "memory.forget",
        bid.to_string(),
        "applied",
        serde_json::json!({ "entry": file_name }),
    )
    .await;
    Ok(())
}

/// Saves a Bot workspace as Core (always auto-trusts `bot.toml`). Used by first-run bootstrap.
pub async fn bot_save_workspace_impl(
    state: &DesktopHostState,
    bot_id: String,
    project_id: Option<String>,
    manifest: BotManifest,
    soul_md: String,
    agents_md: String,
) -> Result<BotSaveResponse> {
    bot_save_workspace_as(
        state,
        &IpcCaller::Core,
        bot_id,
        project_id,
        manifest,
        soul_md,
        agents_md,
    )
    .await
}

/// Inserts a best-effort `audit_logs` row (failures are logged, never fatal).
async fn audit_best_effort(
    state: &DesktopHostState,
    actor: String,
    action_kind: &str,
    target: String,
    decision: &str,
    details: serde_json::Value,
) {
    if let Err(err) = state
        .db
        .audit()
        .insert_audit_log(&NewAuditLog {
            timestamp_ms: now_ms_i64(),
            actor,
            action_kind: action_kind.to_owned(),
            target,
            decision: decision.to_owned(),
            details,
        })
        .await
    {
        tracing::warn!(error = %err, action_kind, "failed to write audit log");
    }
}

/// Decides trust for a just-written config file: auto-trusts it for trusted callers, otherwise
/// keeps it untrusted unless its exact hash is already trusted. Returns `(sha256, trusted)`.
async fn settle_config_trust(
    state: &DesktopHostState,
    caller: &IpcCaller,
    auto_trust: bool,
    config_path: &Path,
) -> Result<(String, bool)> {
    if auto_trust {
        // Auto-trust when saved via Bot Swarm's own UI (`SEC-S2`, architecture §5.2).
        let sha =
            ConfigTrustVerifier::trust_file(&state.db, config_path, &caller.audit_actor()).await?;
        return Ok((sha, true));
    }
    match ConfigTrustVerifier::verify_file(&state.db, config_path).await? {
        TrustStatus::Trusted { sha256 } => Ok((sha256, true)),
        TrustStatus::UntrustedNew { sha256 }
        | TrustStatus::UntrustedModified {
            new_sha256: sha256, ..
        } => {
            audit_best_effort(
                state,
                caller.audit_actor(),
                "config_trust.pending",
                config_path.to_string_lossy().into_owned(),
                "pending",
                serde_json::json!({ "sha256": sha256 }),
            )
            .await;
            Ok((sha256, false))
        }
    }
}

/// Saves a Bot workspace on behalf of `caller`.
///
/// Bot Swarm's own UI (Core, Core windows, the skin) auto-trusts the new `bot.toml` hash and
/// activates it, unless the file changed outside Bot Swarm first ([`refuse_outside_edit`]).
/// Any other caller only writes the files: the Bot goes to `PendingConfigTrust` and its new
/// manifest is not registered until the user confirms it in the approval panel (`SEC-U1`).
pub async fn bot_save_workspace_as(
    state: &DesktopHostState,
    caller: &IpcCaller,
    bot_id: String,
    project_id: Option<String>,
    manifest: BotManifest,
    soul_md: String,
    agents_md: String,
) -> Result<BotSaveResponse> {
    let bid = bot_id.parse::<BotId>()?;
    let requested_project = project_id
        .as_deref()
        .filter(|p| !p.trim().is_empty())
        .map(str::parse::<ProjectId>)
        .transpose()?;
    let slug = bid.as_str().strip_prefix("bot_").unwrap_or(bid.as_str());

    // Bots are global (`<home>/bots/<slug>`) and attached to Projects. Only a Bot that already
    // belongs to the given Project (an older or repository-backed layout) is saved in place.
    let scoped = match &requested_project {
        Some(proj_id) => state.db.bots().get_bot(Some(proj_id), &bid).await?,
        None => None,
    };
    let pid = scoped.as_ref().and_then(|r| r.scope_project_id.clone());
    let bot_dir = match scoped {
        Some(rec) => PathBuf::from(rec.workspace_path),
        None => match state.db.bots().get_bot(None, &bid).await? {
            Some(rec) => PathBuf::from(rec.workspace_path),
            None => state.paths.bot_dir(slug)?,
        },
    };

    let mut normalized_manifest = manifest;
    if normalized_manifest.id.is_none() {
        normalized_manifest.id = Some(bid.clone());
    }

    let auto_trust = caller.may_auto_trust_config();
    refuse_outside_edit(state, caller, auto_trust, &bot_dir.join("bot.toml")).await?;
    let ws_paths = init_bot_workspace(&bot_dir, &normalized_manifest, &soul_md, &agents_md).await?;
    let (sha256, trusted) =
        settle_config_trust(state, caller, auto_trust, &ws_paths.bot_toml()).await?;

    let now_ms = now_ms_i64();
    state
        .db
        .bots()
        .upsert_bot(&BotRecord {
            scope_project_id: pid.clone(),
            bot_id: bid.clone(),
            workspace_path: ws_paths.root.to_string_lossy().into_owned(),
            manifest: normalized_manifest.clone(),
            trust_status: if trusted {
                StoredTrustStatus::Trusted
            } else {
                StoredTrustStatus::PendingConfigTrust
            },
            paused: false,
            updated_at_ms: now_ms,
        })
        .await?;

    if trusted {
        state.scheduler.register_bot(
            pid.clone(),
            bid.clone(),
            normalized_manifest.clone(),
            Some(ws_paths.root.clone()),
        );
    }
    state.world_hub.upsert_bot(WorldBot {
        id: bid.clone(),
        node_id: state.world_hub.local_node_id().clone(),
        project_id: pid.clone(),
        name: normalized_manifest.name,
        role: normalized_manifest.role,
        state: if trusted {
            BotState::Idle
        } else {
            BotState::PendingConfigTrust
        },
        activity: bs_proto::ActivityKind::Idle,
        paused: false,
        project_ids: Vec::new(),
        coordinator: normalized_manifest.coordinator,
    });

    // A global Bot saved from a Project is attached to it (`project.settings.toml` `bots`,
    // applied at once).
    if let (Some(project), None) = (&requested_project, &pid) {
        let attached = state
            .db
            .projects()
            .get_project(project)
            .await?
            .is_some_and(|p| p.manifest.has_bot(&bid));
        if !attached {
            project_set_bot_attached_as(state, caller, project, &bid, true).await?;
        }
    }

    let pending = !trusted;
    Ok(BotSaveResponse {
        bot_id: bid,
        sha256,
        workspace_path: ws_paths.root.to_string_lossy().into_owned(),
        pending_config_trust: pending,
        pending_reason: pending
            .then(|| config_save_approval_reason(caller))
            .flatten(),
    })
}

/// Saves `project.toml` as Core (always auto-trusts). Used by first-run bootstrap.
pub async fn project_save_manifest_impl(
    state: &DesktopHostState,
    repo_path: Option<String>,
    manifest: ProjectManifest,
) -> Result<ProjectSaveResponse> {
    project_save_manifest_as(state, &IpcCaller::Core, repo_path, manifest).await
}

/// Scheduler registration of a trusted Project. Task worktrees go under
/// `<home>/worktrees/<project_id>`, the same place the headless daemon uses.
fn registered_project(paths: &AppPaths, record: &ProjectRecord) -> RegisteredProject {
    let repo_root =
        bs_storage::resolve_project_repo_root(record, bs_storage::os_user_home().as_deref());
    RegisteredProject {
        project_id: record.manifest.project_id.clone(),
        name: record.manifest.name.clone(),
        manifest: record.manifest.clone(),
        repo_root,
        worktrees_base_dir: Some(paths.project_worktrees_dir(&record.manifest.project_id)),
    }
}

/// Saves a Project on behalf of `caller`: its protected `project.toml` (`project_id`,
/// `[[context]]`) and its unprotected `project.settings.toml` (name, icon, Bots).
///
/// `project.toml` is written only when its content changes (a new Project, other context): a
/// save of the name, icon or Bots alone never touches its trust. When it is written, the trust
/// rules of [`bot_save_workspace_as`] apply. `project.settings.toml` is always written and
/// needs no approval.
pub async fn project_save_manifest_as(
    state: &DesktopHostState,
    caller: &IpcCaller,
    repo_path: Option<String>,
    manifest: ProjectManifest,
) -> Result<ProjectSaveResponse> {
    let existing = state
        .db
        .projects()
        .get_project(&manifest.project_id)
        .await?;
    // No repo path means "keep where the Project is": an editor that does not know the repo
    // path must not move a repo-anchored Project to the cloud anchor (review-3 U6).
    let repo_path = match repo_path.filter(|r| !r.trim().is_empty()) {
        Some(repo) => {
            let expanded = bs_storage::expand_home_path(
                Path::new(repo.trim()),
                bs_storage::os_user_home().as_deref(),
            )
            .map_err(DesktopError::InvalidArgument)?;
            Some(expanded.to_string_lossy().into_owned())
        }
        None => existing.as_ref().and_then(|p| p.repo_path.clone()),
    };
    let project_paths = match &repo_path {
        Some(repo) => ProjectPaths::for_repo(repo),
        None => ProjectPaths::for_cloud(&state.paths, &manifest.project_id)?,
    };
    let settings =
        bs_runtime::validate_project_settings(&state.db, &manifest.project_id, manifest.settings())
            .await
            .map_err(settings_error)?;
    let config = manifest.config();
    let anchor_path = project_paths.config_root().to_string_lossy().into_owned();

    project_paths.init_project_dirs().await?;
    let project_toml = project_paths.project_toml();
    let unchanged = existing
        .as_ref()
        .is_some_and(|p| p.anchor_path == anchor_path)
        && fs::read_to_string(&project_toml)
            .ok()
            .and_then(|text| toml::from_str::<ProjectConfig>(&text).ok())
            .is_some_and(|on_disk| on_disk == config);
    let (sha256, trusted) = if unchanged {
        current_config_trust(state, &project_toml).await
    } else {
        let auto_trust = caller.may_auto_trust_config();
        refuse_outside_edit(state, caller, auto_trust, &project_toml).await?;
        project_paths.write_project_config(&config).await?;
        settle_config_trust(state, caller, auto_trust, &project_toml).await?
    };
    project_paths.write_project_settings(&settings).await?;
    let manifest = ProjectManifest::from_parts(config, settings);

    let record = ProjectRecord {
        project_id: manifest.project_id.clone(),
        name: manifest.name.clone(),
        anchor_path,
        repo_path: repo_path.clone(),
        manifest: manifest.clone(),
        trust_status: if trusted {
            StoredTrustStatus::Trusted
        } else {
            StoredTrustStatus::PendingConfigTrust
        },
        updated_at_ms: now_ms_i64(),
    };
    state.db.projects().upsert_project(&record).await?;

    if trusted {
        state
            .scheduler
            .register_project(registered_project(&state.paths, &record));
    } else {
        state.scheduler.unregister_project(&manifest.project_id);
    }
    state
        .world_hub
        .upsert_project(world_project(state, &record));

    Ok(ProjectSaveResponse {
        project_id: manifest.project_id,
        sha256,
        project_toml_path: project_toml.to_string_lossy().into_owned(),
        pending_config_trust: !trusted,
        pending_reason: (!trusted && !unchanged)
            .then(|| config_save_approval_reason(caller))
            .flatten(),
    })
}

/// Hash and trust of a `project.toml` that this save does not write.
async fn current_config_trust(state: &DesktopHostState, project_toml: &Path) -> (String, bool) {
    match bs_runtime::check_config_file(&state.db, project_toml).await {
        bs_runtime::ConfigFileTrust::Trusted { sha256 } => (sha256, true),
        bs_runtime::ConfigFileTrust::New { sha256 }
        | bs_runtime::ConfigFileTrust::Modified {
            new_sha256: sha256, ..
        } => (sha256, false),
        bs_runtime::ConfigFileTrust::Missing | bs_runtime::ConfigFileTrust::Unreadable { .. } => {
            (String::new(), false)
        }
    }
}

/// The World Graph view of a stored Project.
fn world_project(state: &DesktopHostState, record: &ProjectRecord) -> WorldProject {
    WorldProject {
        id: record.project_id.clone(),
        name: record.name.clone(),
        node_id: state.world_hub.local_node_id().clone(),
        anchor_path: Some(record.anchor_path.clone()),
        pending_config_trust: record.trust_status != StoredTrustStatus::Trusted,
        icon: record.manifest.icon.clone(),
    }
}

fn settings_error(err: bs_runtime::ProjectSettingsError) -> DesktopError {
    match err {
        bs_runtime::ProjectSettingsError::Invalid(reason) => DesktopError::InvalidArgument(reason),
        bs_runtime::ProjectSettingsError::NotFound(id) => {
            DesktopError::NotFound(format!("project `{id}`"))
        }
        bs_runtime::ProjectSettingsError::Storage(err) => DesktopError::Storage(err),
    }
}

/// Changes the unprotected settings of a Project (`project.settings.toml`: name, icon, Bots)
/// with `change`. Applies at once, from any caller, and never touches the trust of
/// `project.toml`, also while it waits for approval.
async fn project_update_settings(
    state: &DesktopHostState,
    project_id: &ProjectId,
    change: impl FnOnce(&mut ProjectSettings),
) -> Result<ProjectSaveResponse> {
    let record = state
        .db
        .projects()
        .get_project(project_id)
        .await?
        .ok_or_else(|| DesktopError::NotFound(format!("project `{project_id}`")))?;
    let mut settings = record.manifest.settings();
    change(&mut settings);
    let saved = bs_runtime::save_project_settings(
        &state.db,
        &state.world_hub,
        &state.scheduler,
        project_id,
        settings,
    )
    .await
    .map_err(settings_error)?;
    let project_toml = Path::new(&saved.anchor_path).join(bs_proto::PROJECT_TOML);
    let (sha256, _) = current_config_trust(state, &project_toml).await;
    Ok(ProjectSaveResponse {
        project_id: saved.project_id,
        sha256,
        project_toml_path: project_toml.to_string_lossy().into_owned(),
        pending_config_trust: false,
        pending_reason: None,
    })
}

/// Attaches a global Bot to a Project (`attached = true`) or detaches it: a change of the
/// Project's `project.settings.toml`, so it applies at once (see [`project_update_settings`]).
pub async fn project_set_bot_attached_as(
    state: &DesktopHostState,
    _caller: &IpcCaller,
    project_id: &ProjectId,
    bot_id: &BotId,
    attached: bool,
) -> Result<ProjectSaveResponse> {
    project_update_settings(state, project_id, |settings| {
        if attached {
            if !settings.bots.contains(bot_id) {
                settings.bots.push(bot_id.clone());
            }
        } else {
            settings.bots.retain(|b| b != bot_id);
        }
    })
    .await
}

/// Sets the Lucide icon of a Project (`project.settings.toml` `icon`). `None` or a blank name
/// clears it, and the Project shows its initial again. A name is 1 to 64 characters of `a-z`,
/// `0-9` and `-`, and does not start or end with `-`. Applies at once (see
/// [`project_update_settings`]).
pub async fn project_set_icon_as(
    state: &DesktopHostState,
    _caller: &IpcCaller,
    project_id: &ProjectId,
    icon: Option<String>,
) -> Result<ProjectSaveResponse> {
    project_update_settings(state, project_id, |settings| settings.icon = icon).await
}

/// Deletes a Project as Core (used by tests and internal callers).
pub async fn project_delete_impl(
    state: &DesktopHostState,
    project_id: String,
) -> Result<ProjectDeleteResponse> {
    let pid = project_id.parse::<ProjectId>()?;
    project_delete_as(state, &IpcCaller::Core, &pid).await
}

/// Deletes a Project on behalf of `caller` (Bot Swarm's own UI only, audited with the caller).
///
/// Cancels active sessions in the Project, cleans up Bot Swarm's stored data (sessions, group
/// chat history, recent files, Project-scoped Bots, config trust hashes, and task worktrees),
/// detaches global Bots (without deleting them), and removes `<home>/projects/<id>` for
/// cloud-anchored Projects. User repositories and mounted local folders are never deleted.
pub async fn project_delete_as(
    state: &DesktopHostState,
    caller: &IpcCaller,
    project_id: &ProjectId,
) -> Result<ProjectDeleteResponse> {
    guard_package_change(
        state,
        caller,
        caller.is_own_ui(),
        "project.delete",
        project_id.as_str(),
    )
    .await?;

    let record = state
        .db
        .projects()
        .get_project(project_id)
        .await?
        .ok_or_else(|| DesktopError::NotFound(format!("project `{project_id}`")))?;

    // Unregister first so no new sessions or group-chat wakes start while we tear down.
    state.scheduler.unregister_project(project_id);

    let repo_root =
        bs_storage::resolve_project_repo_root(&record, bs_storage::os_user_home().as_deref());
    let sessions = state
        .db
        .sessions()
        .list_sessions(Some(project_id), None)
        .await?;
    let mut cancelled_sessions = 0usize;
    for sess in &sessions {
        if !sess.state.is_terminal() {
            match state.scheduler.cancel_session(&sess.session_id).await {
                Ok(()) => cancelled_sessions += 1,
                Err(err) => {
                    tracing::warn!(
                        project_id = %project_id,
                        session_id = %sess.session_id,
                        error = %err,
                        "could not cancel active session while deleting project"
                    );
                }
            }
        }
        if let (Some(repo), Some(wt_path), Some(wt_branch)) = (
            repo_root.as_ref(),
            sess.worktree_path.as_ref(),
            sess.worktree_branch.as_ref(),
        ) {
            let bot_id = sess
                .bot_id
                .clone()
                .unwrap_or_else(|| BotId::new("bot_contractor"));
            if let Ok(wt) = state
                .worktree_manager
                .reopen_task_worktree(
                    repo,
                    &sess.session_id,
                    &bot_id,
                    wt_branch,
                    Path::new(wt_path),
                )
                .await
            {
                if let Err(err) = state
                    .worktree_manager
                    .cleanup_worktree(repo, &wt, true)
                    .await
                {
                    tracing::warn!(
                        project_id = %project_id,
                        session_id = %sess.session_id,
                        error = %err,
                        "could not clean up task worktree while deleting project"
                    );
                }
            }
        }
    }

    let actor = caller.audit_actor();

    // Remove any Project-scoped Bots (global Bots are never deleted, only detached).
    let scoped_bots = state.db.bots().list_bots_in_scope(Some(project_id)).await?;
    for bot in &scoped_bots {
        state
            .scheduler
            .unregister_bot(Some(project_id), &bot.bot_id);
        let bot_toml = Path::new(&bot.workspace_path).join("bot.toml");
        let _ = ConfigTrustVerifier::revoke_trust(&state.db, &bot_toml, &actor).await;
        state
            .db
            .bots()
            .delete_bot(Some(project_id), &bot.bot_id)
            .await?;
    }

    // Revoke config trust for this Project's `project.toml`.
    let project_toml = Path::new(&record.anchor_path).join(bs_proto::PROJECT_TOML);
    let _ = ConfigTrustVerifier::revoke_trust(&state.db, &project_toml, &actor).await;

    // Clean up stored Project data in SQLite.
    let deleted_session_ids = state.db.sessions().delete_for_project(project_id).await?;
    let deleted_sessions = deleted_session_ids.len();
    let _ = state.db.group_chat().delete_for_project(project_id).await?;
    let _ = state
        .db
        .recent_files()
        .delete_for_project(project_id)
        .await?;
    let _ = state
        .db
        .browser()
        .delete_settings_for_project(project_id.as_str())
        .await?;
    state.db.projects().delete_project(project_id).await?;

    // Clear in-memory router state and live World Graph (broadcasts `EntityRemoved` deltas).
    state.group_chat.remove_project(project_id);
    state.world_hub.remove_project(project_id);

    // Clean up Bot Swarm-owned directories on disk (never user repositories or mounted folders).
    for sid in &deleted_session_ids {
        if let Ok(dir) = state.paths.session_attachments_dir(sid) {
            if dir.is_dir() {
                let _ = fs::remove_dir_all(&dir);
            }
        }
    }
    let wt_dir = state.paths.project_worktrees_dir(project_id);
    if wt_dir.is_dir() {
        let _ = fs::remove_dir_all(&wt_dir);
    }

    let workspace_removed = if record.repo_path.is_none() {
        match state.paths.project_dir(project_id) {
            Ok(expected_dir) if expected_dir.is_dir() => {
                let canonical_expected = fs::canonicalize(&expected_dir).ok();
                let canonical_anchor = fs::canonicalize(&record.anchor_path).ok();
                let canonical_projects = fs::canonicalize(state.paths.projects_dir()).ok();
                if let (Some(exp), Some(anc), Some(root)) =
                    (canonical_expected, canonical_anchor, canonical_projects)
                {
                    if exp == anc && exp.starts_with(&root) && exp != root {
                        match fs::remove_dir_all(&exp) {
                            Ok(()) => true,
                            Err(err) => {
                                tracing::warn!(
                                    project_id = %project_id,
                                    path = %exp.display(),
                                    error = %err,
                                    "could not remove cloud project workspace directory"
                                );
                                false
                            }
                        }
                    } else {
                        false
                    }
                } else {
                    false
                }
            }
            _ => false,
        }
    } else {
        false
    };

    audit_best_effort(
        state,
        actor,
        "project.delete",
        project_id.as_str().to_owned(),
        "allow",
        serde_json::json!({
            "name": record.name,
            "anchor_path": record.anchor_path,
            "repo_path": record.repo_path,
            "cancelled_sessions": cancelled_sessions,
            "deleted_sessions": deleted_sessions,
            "scoped_bots_removed": scoped_bots.len(),
            "workspace_removed": workspace_removed,
        }),
    )
    .await;

    Ok(ProjectDeleteResponse {
        project_id: record.project_id,
        name: record.name,
        cancelled_sessions,
        deleted_sessions,
        workspace_removed,
    })
}

/// The manifest of a `project_save_manifest` call. An editor that does not know `bots` or
/// `icon` (it sends no such field) keeps the Project's current Bots and icon instead of
/// clearing them.
pub async fn project_manifest_from_ipc(
    state: &DesktopHostState,
    raw: serde_json::Value,
) -> Result<ProjectManifest> {
    let has_bots = raw.get("bots").is_some_and(|b| !b.is_null());
    let has_icon = raw.get("icon").is_some();
    let mut manifest: ProjectManifest = serde_json::from_value(raw)
        .map_err(|e| DesktopError::InvalidArgument(format!("invalid project manifest: {e}")))?;
    if let Some(existing) = state
        .db
        .projects()
        .get_project(&manifest.project_id)
        .await?
    {
        if !has_bots {
            manifest.bots = existing.manifest.bots;
        }
        if !has_icon {
            manifest.icon = existing.manifest.icon;
        }
    }
    Ok(manifest)
}

/// Every Bot of this node, global or Project-scoped, with the Projects it works in.
pub async fn bot_list_all_impl(state: &DesktopHostState) -> Result<Vec<BotListItem>> {
    let mut out = Vec::new();
    for rec in state.db.bots().list_all_bots().await? {
        let project_ids = state
            .world_hub
            .bot(rec.scope_project_id.as_ref(), &rec.bot_id)
            .map(|b| b.project_ids)
            .unwrap_or_else(|| rec.scope_project_id.iter().cloned().collect());
        out.push(BotListItem {
            bot_id: rec.bot_id,
            name: rec.manifest.name,
            role: rec.manifest.role,
            scope_project_id: rec.scope_project_id,
            project_ids,
            workspace_path: rec.workspace_path,
            pending_config_trust: rec.trust_status != StoredTrustStatus::Trusted,
            paused: rec.paused,
        });
    }
    Ok(out)
}

/// Reads a Project: the context of its `project.toml` on disk (falling back to the stored
/// manifest when the file is missing or does not parse) and its stored name, icon and Bots
/// (kept in step with `project.settings.toml`). `None` for a Project this node does not know.
pub async fn project_read_manifest_impl(
    state: &DesktopHostState,
    project_id: String,
) -> Result<Option<ProjectManifestView>> {
    let pid = project_id.parse::<ProjectId>()?;
    let Some(record) = state.db.projects().get_project(&pid).await? else {
        return Ok(None);
    };
    let path = PathBuf::from(&record.anchor_path).join(bs_proto::PROJECT_TOML);
    let config = fs::read_to_string(&path)
        .ok()
        .and_then(|text| toml::from_str::<ProjectConfig>(&text).ok())
        .filter(|config| config.project_id == record.project_id)
        .unwrap_or_else(|| record.manifest.config());
    let manifest = ProjectManifest::from_parts(config, record.manifest.settings());
    Ok(Some(ProjectManifestView {
        project_id: record.project_id,
        repo_path: record.repo_path,
        manifest,
        project_toml_path: path.to_string_lossy().into_owned(),
        pending_config_trust: record.trust_status != StoredTrustStatus::Trusted,
    }))
}

fn read_config_for_review(path: &Path) -> Result<(Vec<u8>, String)> {
    let bytes = fs::read(path)?;
    let sha = ConfigTrustVerifier::sha256_canonical_hex(&bytes);
    Ok((bytes, sha))
}

/// Lists Bots and Projects whose config waits for user trust (the approval panel of the main
/// skin only, [`ensure_approval_caller`]).
pub async fn config_trust_list_pending_impl(
    state: &DesktopHostState,
    caller_window_label: &str,
) -> Result<Vec<PendingConfigTrustItem>> {
    ensure_approval_caller(caller_window_label)?;
    let mut out = Vec::new();

    for proj in state.db.projects().list_projects().await? {
        if proj.trust_status == StoredTrustStatus::Trusted {
            continue;
        }
        let path = PathBuf::from(&proj.anchor_path).join("project.toml");
        let Ok((bytes, sha256)) = read_config_for_review(&path) else {
            continue;
        };
        let content = String::from_utf8_lossy(&bytes).into_owned();
        let parsed = toml::from_str::<ProjectConfig>(&content);
        let previously_trusted = ConfigTrustVerifier::get_trusted_hash(&state.db, &path)
            .await?
            .is_some();
        out.push(PendingConfigTrustItem {
            kind: ConfigTrustKind::Project,
            project_id: Some(proj.project_id.clone()),
            bot_id: None,
            name: proj.name.clone(),
            config_path: path.to_string_lossy().into_owned(),
            sha256,
            previously_trusted,
            trigger_count: 0,
            context_mount_count: parsed.as_ref().map(|m| m.context.len()).unwrap_or(0),
            parse_error: parsed.err().map(|e| e.to_string()),
            content,
        });
    }

    for bot in state.db.bots().list_all_bots().await? {
        if bot.trust_status == StoredTrustStatus::Trusted {
            continue;
        }
        let path = PathBuf::from(&bot.workspace_path).join("bot.toml");
        let Ok((bytes, sha256)) = read_config_for_review(&path) else {
            continue;
        };
        let content = String::from_utf8_lossy(&bytes).into_owned();
        let parsed = toml::from_str::<BotManifest>(&content);
        let previously_trusted = ConfigTrustVerifier::get_trusted_hash(&state.db, &path)
            .await?
            .is_some();
        out.push(PendingConfigTrustItem {
            kind: ConfigTrustKind::Bot,
            project_id: bot.scope_project_id.clone(),
            bot_id: Some(bot.bot_id.clone()),
            name: parsed
                .as_ref()
                .map(|m| m.name.clone())
                .unwrap_or_else(|_| bot.manifest.name.clone()),
            config_path: path.to_string_lossy().into_owned(),
            sha256,
            previously_trusted,
            trigger_count: parsed.as_ref().map(|m| m.triggers.len()).unwrap_or(0),
            context_mount_count: 0,
            parse_error: parsed.err().map(|e| e.to_string()),
            content,
        });
    }
    Ok(out)
}

/// Approves or rejects one pending config from the approval panel (`SEC-S2`, `SEC-S3`).
///
/// Approval pins exactly the reviewed hash: if the file changed after it was shown, the call
/// fails and nothing is trusted.
pub async fn config_trust_resolve_impl(
    state: &DesktopHostState,
    caller_window_label: &str,
    input: ConfigTrustDecisionInput,
) -> Result<ConfigTrustResolution> {
    ensure_approval_caller(caller_window_label)?;
    let pid = input
        .project_id
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .map(str::parse::<ProjectId>)
        .transpose()?;
    let actor = approval_actor(state, caller_window_label);

    match input.kind {
        ConfigTrustKind::Bot => {
            let bid = input
                .bot_id
                .as_deref()
                .ok_or_else(|| DesktopError::InvalidArgument("bot_id is required".to_owned()))?
                .parse::<BotId>()?;
            let rec = state
                .db
                .bots()
                .get_bot(pid.as_ref(), &bid)
                .await?
                .ok_or_else(|| DesktopError::NotFound(format!("bot `{bid}`")))?;
            let path = PathBuf::from(&rec.workspace_path).join("bot.toml");
            if !input.approved {
                audit_best_effort(
                    state,
                    actor,
                    "config_trust.reject",
                    path.to_string_lossy().into_owned(),
                    "deny",
                    serde_json::json!({ "sha256": input.sha256, "note": input.note }),
                )
                .await;
                return Ok(ConfigTrustResolution {
                    kind: ConfigTrustKind::Bot,
                    project_id: pid,
                    bot_id: Some(bid),
                    approved: false,
                    sha256: input.sha256,
                });
            }

            let (bytes, sha256) = read_config_for_review(&path)?;
            if sha256 != input.sha256.to_ascii_lowercase() {
                return Err(DesktopError::InvalidArgument(
                    "bot.toml changed after it was reviewed; reload and review it again".to_owned(),
                ));
            }
            let manifest: BotManifest = toml::from_str(&String::from_utf8_lossy(&bytes))
                .map_err(|e| DesktopError::InvalidArgument(format!("invalid bot.toml: {e}")))?;
            if manifest.id.as_ref().is_some_and(|id| id != &bid) {
                return Err(DesktopError::InvalidArgument(format!(
                    "bot.toml id does not match bot `{bid}`"
                )));
            }
            ConfigTrustVerifier::trust_reviewed_hash(&state.db, &path, &sha256, &actor).await?;
            state
                .db
                .bots()
                .upsert_bot(&BotRecord {
                    scope_project_id: pid.clone(),
                    bot_id: bid.clone(),
                    workspace_path: rec.workspace_path.clone(),
                    manifest: manifest.clone(),
                    trust_status: StoredTrustStatus::Trusted,
                    paused: rec.paused,
                    updated_at_ms: now_ms_i64(),
                })
                .await?;
            state.scheduler.register_bot(
                pid.clone(),
                bid.clone(),
                manifest.clone(),
                Some(PathBuf::from(&rec.workspace_path)),
            );
            state.world_hub.upsert_bot(WorldBot {
                id: bid.clone(),
                node_id: state.world_hub.local_node_id().clone(),
                project_id: pid.clone(),
                name: manifest.name,
                role: manifest.role,
                state: if rec.paused {
                    BotState::Paused
                } else {
                    BotState::Idle
                },
                activity: bs_proto::ActivityKind::Idle,
                paused: rec.paused,
                project_ids: Vec::new(),
                coordinator: manifest.coordinator,
            });
            Ok(ConfigTrustResolution {
                kind: ConfigTrustKind::Bot,
                project_id: pid,
                bot_id: Some(bid),
                approved: true,
                sha256,
            })
        }
        ConfigTrustKind::Project => {
            let proj_id = pid.ok_or_else(|| {
                DesktopError::InvalidArgument("project_id is required".to_owned())
            })?;
            let rec = state
                .db
                .projects()
                .get_project(&proj_id)
                .await?
                .ok_or_else(|| DesktopError::NotFound(format!("project `{proj_id}`")))?;
            let path = PathBuf::from(&rec.anchor_path).join("project.toml");
            if !input.approved {
                audit_best_effort(
                    state,
                    actor,
                    "config_trust.reject",
                    path.to_string_lossy().into_owned(),
                    "deny",
                    serde_json::json!({ "sha256": input.sha256, "note": input.note }),
                )
                .await;
                return Ok(ConfigTrustResolution {
                    kind: ConfigTrustKind::Project,
                    project_id: Some(proj_id),
                    bot_id: None,
                    approved: false,
                    sha256: input.sha256,
                });
            }

            let (bytes, sha256) = read_config_for_review(&path)?;
            if sha256 != input.sha256.to_ascii_lowercase() {
                return Err(DesktopError::InvalidArgument(
                    "project.toml changed after it was reviewed; reload and review it again"
                        .to_owned(),
                ));
            }
            let config: ProjectConfig = toml::from_str(&String::from_utf8_lossy(&bytes))
                .map_err(|e| DesktopError::InvalidArgument(format!("invalid project.toml: {e}")))?;
            // Name, icon and Bots come from `project.settings.toml`, kept as stored.
            let manifest = ProjectManifest::from_parts(config, rec.manifest.settings());
            if manifest.project_id != proj_id {
                return Err(DesktopError::InvalidArgument(format!(
                    "project.toml project_id `{}` does not match `{proj_id}`",
                    manifest.project_id
                )));
            }
            ConfigTrustVerifier::trust_reviewed_hash(&state.db, &path, &sha256, &actor).await?;
            let approved = ProjectRecord {
                project_id: proj_id.clone(),
                name: manifest.name.clone(),
                anchor_path: rec.anchor_path.clone(),
                repo_path: rec.repo_path.clone(),
                manifest: manifest.clone(),
                trust_status: StoredTrustStatus::Trusted,
                updated_at_ms: now_ms_i64(),
            };
            state.db.projects().upsert_project(&approved).await?;
            state
                .scheduler
                .register_project(registered_project(&state.paths, &approved));
            state
                .world_hub
                .upsert_project(world_project(state, &approved));
            Ok(ConfigTrustResolution {
                kind: ConfigTrustKind::Project,
                project_id: Some(proj_id),
                bot_id: None,
                approved: true,
                sha256,
            })
        }
    }
}

pub async fn plugin_get_settings_impl(
    state: &DesktopHostState,
    plugin_id: String,
) -> Result<PluginSettingsView> {
    let pkg = state
        .overlay
        .resolve(&plugin_id)?
        .ok_or_else(|| DesktopError::NotFound(format!("package `{plugin_id}`")))?;
    let kv_rows = state.db.packages().list_plugin_kv(&plugin_id).await?;
    let mut values = BTreeMap::new();
    for (k, schema) in &pkg.manifest.settings {
        if let Some(default_val) = &schema.default {
            values.insert(k.clone(), default_val.clone());
        }
    }
    for row in kv_rows {
        values.insert(row.key, row.value);
    }
    Ok(PluginSettingsView {
        plugin_id,
        schema: pkg.manifest.settings,
        values,
    })
}

/// Saves plugin settings as Core.
pub async fn plugin_save_settings_impl(
    state: &DesktopHostState,
    plugin_id: String,
    values: BTreeMap<String, serde_json::Value>,
) -> Result<()> {
    plugin_save_settings_as(state, &IpcCaller::Core, plugin_id, values).await
}

/// Refuses `caller` with an audit row when `allowed` is false (review-3 U7).
async fn guard_package_change(
    state: &DesktopHostState,
    caller: &IpcCaller,
    allowed: bool,
    action_kind: &str,
    target: &str,
) -> Result<()> {
    if allowed {
        return Ok(());
    }
    audit_best_effort(
        state,
        caller.audit_actor(),
        action_kind,
        target.to_owned(),
        "deny",
        serde_json::json!({ "reason": "caller is not Bot Swarm's own UI" }),
    )
    .await;
    Err(DesktopError::UntrustedWindowCaller {
        label: caller.audit_actor(),
    })
}

/// Saves plugin settings on behalf of `caller` (review-3 U7).
///
/// Bot Swarm's own UI (Core, Core windows, the active skin) may save any package's settings; another
/// window is refused. Only keys the package declares under `[settings]` are accepted. Every save
/// is audited with the caller.
pub async fn plugin_save_settings_as(
    state: &DesktopHostState,
    caller: &IpcCaller,
    plugin_id: String,
    values: BTreeMap<String, serde_json::Value>,
) -> Result<()> {
    guard_package_change(
        state,
        caller,
        caller.may_manage_installed_packages(),
        "plugin.save_settings",
        &plugin_id,
    )
    .await?;
    let pkg = state
        .overlay
        .resolve(&plugin_id)?
        .ok_or_else(|| DesktopError::NotFound(format!("package `{plugin_id}`")))?;
    if let Some(unknown) = values
        .keys()
        .find(|k| !pkg.manifest.settings.contains_key(*k))
    {
        return Err(DesktopError::InvalidArgument(format!(
            "package `{plugin_id}` declares no setting `{unknown}`"
        )));
    }
    let keys: Vec<String> = values.keys().cloned().collect();
    let now_ms = now_ms_i64();
    for (key, value) in values {
        state
            .db
            .packages()
            .upsert_plugin_kv(&PluginKvRecord {
                plugin_id: plugin_id.clone(),
                key,
                value,
                updated_at_ms: now_ms,
            })
            .await?;
    }
    audit_best_effort(
        state,
        caller.audit_actor(),
        "plugin.save_settings",
        plugin_id,
        "allow",
        serde_json::json!({ "keys": keys }),
    )
    .await;
    Ok(())
}

pub fn skin_set_hit_regions_impl(
    state: &DesktopHostState,
    polygons: Vec<Vec<[f32; 2]>>,
) -> Result<()> {
    let mut guard = state
        .hit_test_state
        .write()
        .unwrap_or_else(|p| p.into_inner());
    guard.polygons = polygons;
    guard.last_ignored = None;
    Ok(())
}

pub fn skin_list_available_impl(state: &DesktopHostState) -> Result<Vec<SkinDescriptor>> {
    let active_id = state.active_skin_id();
    let pkgs = state.overlay.resolve_all()?;
    let mut out = Vec::new();
    for listed in pkgs
        .into_iter()
        .filter(|p| p.manifest.kind == ExtensionKind::Skin)
    {
        // The copy that runs when it is chosen; else the listed one, shown as not trusted.
        let (pkg, trusted) = match state.resolve_trusted_skin(&listed.id)? {
            Some(pkg) => (pkg, true),
            None => (listed, false),
        };
        let active = pkg.id == active_id;
        out.push(skin_descriptor(pkg, active, trusted));
    }
    Ok(out)
}

fn skin_descriptor(
    pkg: bs_plugins::ResolvedPackage,
    active: bool,
    trusted: bool,
) -> SkinDescriptor {
    let polygon_hit_test = pkg
        .manifest
        .window
        .as_ref()
        .is_some_and(|w| w.polygon_hit_test);
    SkinDescriptor {
        active,
        name: pkg.manifest.name.unwrap_or_else(|| pkg.id.clone()),
        description: pkg.manifest.description,
        layer: layer_name(pkg.layer).to_owned(),
        permissions: pkg.manifest.permissions,
        id: pkg.id,
        polygon_hit_test,
        trusted,
    }
}

/// Makes `skin_id` the skin of the main window. Only a trusted skin can be chosen: a built-in
/// one, or an external one whose files passed the Core security review.
pub fn skin_activate_impl(state: &DesktopHostState, skin_id: &str) -> Result<SkinDescriptor> {
    let Some(pkg) = state.resolve_trusted_skin(skin_id)? else {
        return Err(match state.overlay.resolve(skin_id)? {
            Some(pkg) if pkg.manifest.kind != ExtensionKind::Skin => {
                DesktopError::InvalidArgument(format!("package `{skin_id}` is not a skin"))
            }
            Some(_) => DesktopError::InvalidArgument(format!(
                "skin `{skin_id}` has not passed the security review. Review it in Packages \
                 first."
            )),
            None => DesktopError::NotFound(format!("skin `{skin_id}`")),
        });
    };

    state.set_active_skin_id(pkg.id.clone());
    let polygon_hit_test = pkg
        .manifest
        .window
        .as_ref()
        .is_some_and(|w| w.polygon_hit_test);

    {
        let mut guard = state
            .hit_test_state
            .write()
            .unwrap_or_else(|p| p.into_inner());
        guard.click_through_enabled = polygon_hit_test;
        guard.last_ignored = None;
        if !polygon_hit_test {
            guard.polygons.clear();
        }
    }

    Ok(skin_descriptor(pkg, true, true))
}

pub async fn package_list_all_impl(state: &DesktopHostState) -> Result<Vec<PackageInfoView>> {
    let pkgs = state.overlay.resolve_all()?;
    let reviews = state.approval_gate.package_reviews();
    let mut out = Vec::with_capacity(pkgs.len());
    for pkg in pkgs {
        let trust = reviews.trust_of(&pkg).await?;
        let upgrade_status = check_upgrade_status(&state.overlay, &pkg.id, &[])?;
        let has_snapshots = !state
            .db
            .packages()
            .list_snapshots(&pkg.id)
            .await?
            .is_empty();
        out.push(PackageInfoView {
            id: pkg.id,
            name: pkg.manifest.name,
            kind: pkg.manifest.kind,
            version: pkg.manifest.version.to_string(),
            layer: layer_name(pkg.layer).to_owned(),
            upgrade_status,
            has_snapshots,
            trusted: trust.trusted,
            review: trust.review,
        });
    }
    Ok(out)
}

/// Imports a package as Core (installs directly).
pub async fn package_import_zip_impl(
    state: &DesktopHostState,
    zip_path: &str,
) -> Result<PackageImportOutcome> {
    package_import_zip_as(
        state,
        &IpcCaller::Core,
        PackageImportSource::Path(PathBuf::from(zip_path)),
    )
    .await
}

/// Imports a `.zip` package on behalf of `caller` (`FR-S11`, `SEC-U1`).
///
/// Bot Swarm's own UI only. The package is verified and reviewed by the Core LLM security
/// review ([`bs_core::ApprovalGate::import_package_zip`]); it is installed only when the review
/// passes. A failed review installs nothing and returns the findings.
pub async fn package_import_zip_as(
    state: &DesktopHostState,
    caller: &IpcCaller,
    source: PackageImportSource,
) -> Result<PackageImportOutcome> {
    guard_package_change(
        state,
        caller,
        caller.may_install_packages_directly(),
        "package.import",
        "zip",
    )
    .await?;
    let (label, bytes) = match source {
        PackageImportSource::Path(path) => {
            let label = path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| "package.zip".to_owned());
            // Read at most one byte past the cap, so a huge file is never loaded whole.
            let mut bytes = Vec::new();
            fs::File::open(&path)?
                .take(MAX_PACKAGE_IMPORT_BYTES as u64 + 1)
                .read_to_end(&mut bytes)?;
            (label, bytes)
        }
        PackageImportSource::Bytes { filename, bytes } => (filename, bytes),
    };
    if bytes.len() > MAX_PACKAGE_IMPORT_BYTES {
        return Ok(PackageImportOutcome::ValidationFailed {
            errors: vec![format!(
                "package archive exceeds {MAX_PACKAGE_IMPORT_BYTES} bytes"
            )],
        });
    }
    Ok(state
        .approval_gate
        .import_package_zip(&bytes, &label, &caller.audit_actor())
        .await?)
}

/// Imports a package from a Git repository (`FR-S11`): `git_ref` (tag, branch or commit) of
/// `url` is fetched with hardened host `git` into a temp directory, verified and reviewed
/// ([`bs_core::ApprovalGate::import_package_git`]), and installed only when the review passes.
pub async fn package_import_git_as(
    state: &DesktopHostState,
    caller: &IpcCaller,
    url: &str,
    git_ref: &str,
) -> Result<PackageImportOutcome> {
    guard_package_change(
        state,
        caller,
        caller.may_install_packages_directly(),
        "package.import",
        url,
    )
    .await?;
    Ok(state
        .approval_gate
        .import_package_git(url, git_ref, &caller.audit_actor())
        .await?)
}

/// Runs the Core security review of the installed package `package_id` again, on behalf of
/// `caller` (Bot Swarm's own UI). A pass lets it run; a fail stops it.
pub async fn package_review_as(
    state: &DesktopHostState,
    caller: &IpcCaller,
    package_id: &str,
) -> Result<bs_core::PackageReview> {
    guard_package_change(
        state,
        caller,
        caller.may_manage_installed_packages(),
        "package.review",
        package_id,
    )
    .await?;
    Ok(state
        .approval_gate
        .review_installed_package(package_id, &caller.audit_actor())
        .await?)
}

/// Exports the active copy of `package_id` (highest overlay layer) as a `.zip` that
/// `package_import_zip` accepts (`FR-S11`).
///
/// Only Core and trusted windows may write a file (`out_path`, must end in `.zip`); other
/// callers get the archive back as base64.
pub async fn package_export_zip_as(
    state: &DesktopHostState,
    caller: &IpcCaller,
    package_id: &str,
    out_path: Option<&Path>,
) -> Result<PackageExportView> {
    bs_plugins::validate_package_id(package_id)?;
    let pkg = state.overlay.resolve(package_id)?.ok_or_else(|| {
        DesktopError::NotFound(format!("package `{package_id}` is not installed"))
    })?;
    let layer = match pkg.layer {
        PackageLayer::Local => "local",
        PackageLayer::Installed => "installed",
        PackageLayer::Bundled => "bundled",
    }
    .to_owned();
    let view = |out_path: Option<String>, bytes_base64: Option<String>, size_bytes: u64| {
        PackageExportView {
            package_id: pkg.id.clone(),
            version: pkg.manifest.version.to_string(),
            layer: layer.clone(),
            out_path,
            bytes_base64,
            size_bytes,
        }
    };
    match out_path {
        Some(out) => {
            if !caller.may_install_packages_directly() {
                // Only Bot Swarm's own windows may write an export file.
                return Err(DesktopError::UntrustedWindowCaller {
                    label: caller.audit_actor(),
                });
            }
            if out.extension().and_then(|e| e.to_str()) != Some("zip") {
                return Err(DesktopError::InvalidArgument(
                    "the export file name must end in `.zip`".to_owned(),
                ));
            }
            let src = pkg.path.clone();
            let dst = out.to_path_buf();
            tokio::task::spawn_blocking(move || bs_plugins::export_zip(&src, &dst))
                .await
                .map_err(|e| DesktopError::InvalidArgument(format!("export failed: {e}")))??;
            let size = fs::metadata(out).map(|m| m.len()).unwrap_or(0);
            audit_best_effort(
                state,
                caller.audit_actor(),
                "package.export",
                package_id.to_owned(),
                "allow",
                serde_json::json!({ "out_path": out.display().to_string() }),
            )
            .await;
            Ok(view(Some(out.display().to_string()), None, size))
        }
        None => {
            let src = pkg.path.clone();
            let bytes = tokio::task::spawn_blocking(move || bs_plugins::zip_dir_to_bytes(&src))
                .await
                .map_err(|e| DesktopError::InvalidArgument(format!("export failed: {e}")))??;
            let size = bytes.len() as u64;
            Ok(view(
                None,
                Some(base64::engine::general_purpose::STANDARD.encode(bytes)),
                size,
            ))
        }
    }
}

/// Rolls a package back to its latest snapshot as Core.
pub async fn package_rollback_impl(
    state: &DesktopHostState,
    package_id: &str,
) -> Result<PackageRollbackView> {
    package_rollback_as(state, &IpcCaller::Core, package_id).await
}

/// Rolls a package back on behalf of `caller`: Bot Swarm's own UI only, audited with the
/// caller (review-3 U7).
pub async fn package_rollback_as(
    state: &DesktopHostState,
    caller: &IpcCaller,
    package_id: &str,
) -> Result<PackageRollbackView> {
    guard_package_change(
        state,
        caller,
        caller.may_manage_installed_packages(),
        "package.rollback",
        package_id,
    )
    .await?;
    let snap = state.snapshots.rollback_latest(package_id).await?;
    audit_best_effort(
        state,
        caller.audit_actor(),
        "package.rollback",
        package_id.to_owned(),
        "allow",
        serde_json::json!({ "snapshot_id": snap.snapshot_id }),
    )
    .await;
    Ok(PackageRollbackView {
        package_id: snap.package_id,
        snapshot_id: snap.snapshot_id,
        restored_at_ms: now_ms_i64(),
    })
}

/// Retires a local override as Core.
pub async fn package_graduate_override_impl(
    state: &DesktopHostState,
    package_id: &str,
) -> Result<()> {
    package_graduate_override_as(state, &IpcCaller::Core, package_id).await
}

/// Retires a local override on behalf of `caller`: Bot Swarm's own UI only, audited with the
/// caller (review-3 U7).
pub async fn package_graduate_override_as(
    state: &DesktopHostState,
    caller: &IpcCaller,
    package_id: &str,
) -> Result<()> {
    guard_package_change(
        state,
        caller,
        caller.may_manage_installed_packages(),
        "package.graduate_override",
        package_id,
    )
    .await?;
    // Only a graduated override (its content is already in `bundled/`) can be retired.
    match check_upgrade_status(&state.overlay, package_id, &[])? {
        UpgradeStatus::GraduationReady { .. } => {}
        other => {
            return Err(DesktopError::InvalidArgument(format!(
                "package `{package_id}` cannot be retired: its local override has not graduated \
                 ({other:?})"
            )))
        }
    }
    // Snapshot first: `package_rollback` brings the override back.
    let snapshot = state.snapshots.create_snapshot(package_id).await?;
    retire_local_override(&state.overlay, package_id)?;
    audit_best_effort(
        state,
        caller.audit_actor(),
        "package.graduate_override",
        package_id.to_owned(),
        "allow",
        serde_json::json!({ "snapshot_id": snapshot.snapshot_id }),
    )
    .await;
    Ok(())
}

/// Sanitizes a local override into a PR request (secrets, keys, e-mail addresses and home
/// paths removed). Sends nothing: only the trusted approval panel may submit it.
pub async fn prepare_upstream_pr(
    state: &DesktopHostState,
    input: UpstreamPrSubmitInput,
) -> Result<PreparedUpstreamPr> {
    let local_pkg = state
        .overlay
        .resolve_in_layer(PackageLayer::Local, &input.package_id)?
        .ok_or_else(|| {
            DesktopError::NotFound(format!(
                "local override for package `{}` not found",
                input.package_id
            ))
        })?;

    let sanitizer = {
        let scrubber = state.scrubber.current();
        DiffSanitizer::new(scrubber.as_ref().clone())?
    };

    let rel_files = collect_relative_files(&local_pkg.path)?;
    let mut sanitized_files = Vec::with_capacity(rel_files.len());
    let mut all_redactions = Vec::new();

    for (rel, full_path) in rel_files {
        let Ok(raw_text) = fs::read_to_string(&full_path) else {
            continue;
        };
        let (clean_text, findings) = sanitizer.sanitize(&raw_text);
        all_redactions.extend(findings);
        sanitized_files.push((rel, clean_text));
    }

    let (clean_title, title_findings) = sanitizer.sanitize(&input.title);
    let (clean_body, body_findings) = sanitizer.sanitize(&input.body);
    all_redactions.extend(title_findings);
    all_redactions.extend(body_findings);

    let sanitized_request = UpstreamPrRequest {
        upstream_owner: input.upstream_owner,
        upstream_repo: input.upstream_repo,
        base_branch: input.base_branch,
        branch_name: input.branch_name,
        title: clean_title,
        body: clean_body,
        files: sanitized_files,
    };

    Ok(PreparedUpstreamPr {
        sanitized_request,
        redactions: all_redactions,
    })
}

pub async fn approval_list_pending_impl(
    state: &DesktopHostState,
    caller_window_label: &str,
) -> Result<Vec<ApprovalQueueItem>> {
    ensure_approval_caller(caller_window_label)?;
    let records = state
        .db
        .packages()
        .list_change_requests(Some(ChangeRequestStatus::Pending))
        .await?;
    Ok(records.iter().map(build_approval_queue_item).collect())
}

pub async fn approval_resolve_impl(
    state: &DesktopHostState,
    caller_window_label: &str,
    req_id: String,
    approved: bool,
    note: Option<String>,
) -> Result<ApprovalResolution> {
    ensure_approval_caller(caller_window_label)?;
    let parsed_id = req_id.parse::<ChangeReqId>()?;

    if approved {
        if let Some(rec) = state.db.packages().get_change_request(&parsed_id).await? {
            let delta: PermissionDelta =
                serde_json::from_value(rec.permission_delta).unwrap_or_default();
            if requires_biometric_confirmation(&delta, &rec.rationale) {
                let reason = format!(
                    "Approve Bot Swarm permission change for {}",
                    rec.target_package_id
                );
                match state.biometric_verifier.verify_approval(&reason)? {
                    BiometricOutcome::Authenticated => {}
                    BiometricOutcome::Unavailable(msg) => {
                        let _ = state
                            .db
                            .audit()
                            .insert_audit_log(&NewAuditLog {
                                timestamp_ms: now_ms_i64(),
                                actor: approval_actor(state, caller_window_label),
                                action_kind: "approval.biometric_unavailable".to_owned(),
                                target: rec.target_package_id,
                                decision: "fallback_core_window".to_owned(),
                                details: serde_json::json!({ "reason": msg }),
                            })
                            .await;
                    }
                    BiometricOutcome::Failed(reason_msg) => {
                        return Err(DesktopError::BiometricRejected(reason_msg));
                    }
                }
            }
        }
    }

    let decision = if approved {
        UserApprovalDecision::Approve { note }
    } else {
        UserApprovalDecision::Reject { note }
    };

    let resolution = state
        .approval_gate
        .resolve_change_request(
            &parsed_id,
            decision,
            &approval_actor(state, caller_window_label),
        )
        .await?;
    Ok(resolution)
}

/// Pages `audit_logs` newest-first for the Audit Log page of the trusted Settings window only (`FR-U14`).
///
/// Details are already scrubbed at write time; they are passed through the live
/// [`bs_vault::SecretScrubber`] once more as defense in depth.
pub async fn audit_log_query_impl(
    state: &DesktopHostState,
    caller_window_label: &str,
    input: AuditLogQueryInput,
) -> Result<AuditLogPage> {
    ensure_trusted_audit_caller(caller_window_label)?;
    let limit = input
        .limit
        .unwrap_or(AUDIT_PAGE_DEFAULT)
        .clamp(1, AUDIT_PAGE_MAX);
    let mut rows = state
        .db
        .audit()
        .query_audit_logs(&AuditLogQuery {
            before_id: input.before_id,
            limit: limit + 1,
            actor: input.actor,
            action_kind: input.action_kind,
            decision: input.decision,
            text: input.text,
        })
        .await?;
    let has_more = rows.len() > limit;
    rows.truncate(limit);
    let next_before_id = if has_more {
        rows.last().map(|r| r.id)
    } else {
        None
    };

    let scrubber = state.scrubber.current();
    let entries = rows
        .into_iter()
        .map(|r| {
            let details_raw = r.details.to_string();
            let details_clean = scrubber.scrub_str(&details_raw);
            let details = if details_clean == details_raw {
                r.details
            } else {
                serde_json::from_str(&details_clean)
                    .unwrap_or(serde_json::Value::String(details_clean))
            };
            AuditLogEntryView {
                id: r.id,
                timestamp_ms: r.timestamp_ms,
                actor: scrubber.scrub_str(&r.actor),
                action_kind: r.action_kind,
                target: scrubber.scrub_str(&r.target),
                decision: r.decision,
                details,
            }
        })
        .collect();
    Ok(AuditLogPage {
        entries,
        next_before_id,
    })
}

fn layer_name(layer: PackageLayer) -> &'static str {
    match layer {
        PackageLayer::Local => "local",
        PackageLayer::Installed => "installed",
        PackageLayer::Bundled => "bundled",
    }
}

// ============================================================================
// Tauri v2 #[tauri::command] wrappers
// ============================================================================

#[tauri::command(rename_all = "snake_case")]
pub async fn world_get_snapshot(state: State<'_, DesktopHostState>) -> Result<WorldSnapshot> {
    Ok(world_get_snapshot_impl(state.inner()))
}

/// Accepts the message as `message` or `body` (the Skin SDK sends `body`) with snake_case
/// argument names, and returns as soon as the turn is enqueued. `attachments`: images sent
/// with the message as bytes (see [`chat_send_message_with_attachments_impl`]).
#[tauri::command(rename_all = "snake_case")]
pub async fn chat_send_message(
    state: State<'_, DesktopHostState>,
    bot_id: Option<String>,
    project_id: Option<String>,
    session_id: Option<String>,
    message: Option<String>,
    body: Option<String>,
    attachments: Option<Vec<ChatAttachmentUpload>>,
) -> Result<ChatSendResponse> {
    let text = message.or(body).unwrap_or_default();
    chat_send_message_with_attachments_impl(
        state.inner(),
        bot_id,
        project_id,
        session_id,
        text,
        attachments.unwrap_or_default(),
    )
    .await
}

/// One stored attachment of a direct chat message, for the transcript. Only ids of that
/// session's own files are found; see [`chat_attachment_get_impl`].
#[tauri::command(rename_all = "snake_case")]
pub async fn chat_attachment_get(
    state: State<'_, DesktopHostState>,
    session_id: String,
    attachment_id: String,
) -> Result<ChatAttachmentData> {
    chat_attachment_get_impl(state.inner(), session_id, attachment_id).await
}

/// One local image file referenced in a chat message, returned as a `data:` URL; see
/// [`chat_image_get_impl`].
#[tauri::command(rename_all = "snake_case")]
pub async fn chat_image_get(
    window: WebviewWindow,
    state: State<'_, DesktopHostState>,
    path: String,
    project_id: Option<String>,
    session_id: Option<String>,
) -> Result<ChatAttachmentData> {
    chat_image_get_impl(
        state.inner(),
        &caller_label(&window),
        path,
        project_id,
        session_id,
    )
    .await
}

#[tauri::command(rename_all = "snake_case")]
pub async fn group_chat_post(
    state: State<'_, DesktopHostState>,
    channel_id: String,
    project_id: Option<String>,
    sender_id: Option<String>,
    body: String,
    reply_to_msg_id: Option<String>,
) -> Result<GroupChatPostResponse> {
    group_chat_post_impl(
        state.inner(),
        channel_id,
        project_id,
        sender_id,
        body,
        reply_to_msg_id,
    )
    .await
}

/// Stored transcript of a Bot's direct chat; see [`chat_history_impl`].
#[tauri::command(rename_all = "snake_case")]
pub async fn chat_history(
    state: State<'_, DesktopHostState>,
    bot_id: Option<String>,
    project_id: Option<String>,
    session_id: Option<String>,
    limit: Option<u32>,
) -> Result<ChatHistoryResponse> {
    chat_history_impl(state.inner(), bot_id, project_id, session_id, limit).await
}

/// The direct chats of a Bot in a Project, or in all of them; see [`chat_list_impl`].
#[tauri::command(rename_all = "snake_case")]
pub async fn chat_list(
    state: State<'_, DesktopHostState>,
    bot_id: String,
    project_id: Option<String>,
    all_projects: Option<bool>,
) -> Result<Vec<ChatListItem>> {
    chat_list_impl(state.inner(), bot_id, project_id, all_projects).await
}

/// The default working folder, where a chat without a Project runs: its absolute path.
pub fn default_workdir_impl(state: &DesktopHostState) -> String {
    state.paths.default_workdir().display().to_string()
}

/// See [`default_workdir_impl`].
#[tauri::command(rename_all = "snake_case")]
pub fn default_workdir(state: State<'_, DesktopHostState>) -> String {
    default_workdir_impl(state.inner())
}

/// Finishes a direct chat; see [`chat_set_finished_impl`].
#[tauri::command(rename_all = "snake_case")]
pub async fn chat_finish(state: State<'_, DesktopHostState>, session_id: String) -> Result<()> {
    chat_set_finished_impl(state.inner(), session_id, true).await
}

/// Resumes a finished direct chat; see [`chat_set_finished_impl`].
#[tauri::command(rename_all = "snake_case")]
pub async fn chat_resume(state: State<'_, DesktopHostState>, session_id: String) -> Result<()> {
    chat_set_finished_impl(state.inner(), session_id, false).await
}

/// Gives a direct chat another title; see [`chat_rename_impl`].
#[tauri::command(rename_all = "snake_case")]
pub async fn chat_rename(
    state: State<'_, DesktopHostState>,
    session_id: String,
    title: String,
) -> Result<()> {
    chat_rename_impl(state.inner(), session_id, title).await
}

/// Stored messages of a group chat channel; see [`group_chat_history_impl`].
#[tauri::command(rename_all = "snake_case")]
pub async fn group_chat_history(
    state: State<'_, DesktopHostState>,
    channel_id: String,
    project_id: Option<String>,
    limit: Option<u32>,
) -> Result<Vec<ChatHistoryMessage>> {
    group_chat_history_impl(state.inner(), channel_id, project_id, limit).await
}

/// Spawns a task. With `origin_session_id` it branches off that chat session (and inherits
/// its Bot and Project); without it, it starts for `bot_id` / `project_id`.
#[tauri::command(rename_all = "snake_case")]
#[allow(clippy::too_many_arguments)]
pub async fn session_spawn_task(
    state: State<'_, DesktopHostState>,
    origin_session_id: Option<String>,
    bot_id: Option<String>,
    project_id: Option<String>,
    title: String,
    distilled_brief: String,
    context_refs: Option<Vec<String>>,
    isolate_worktree: Option<bool>,
    workflow_id: Option<String>,
) -> Result<SpawnTaskResponse> {
    let context_refs = context_refs.unwrap_or_default();
    let isolate_worktree = isolate_worktree.unwrap_or(false);
    let session_id = match origin_session_id.filter(|s| !s.trim().is_empty()) {
        Some(origin) => {
            session_spawn_task_impl(
                state.inner(),
                origin,
                title,
                distilled_brief,
                context_refs,
                isolate_worktree,
                workflow_id,
            )
            .await?
        }
        None => {
            session_spawn_detached_task_impl(
                state.inner(),
                project_id,
                bot_id,
                title,
                distilled_brief,
                context_refs,
                isolate_worktree,
                workflow_id,
            )
            .await?
        }
    };
    Ok(SpawnTaskResponse { session_id })
}

#[tauri::command(rename_all = "snake_case")]
pub async fn session_steer(
    state: State<'_, DesktopHostState>,
    session_id: String,
    instruction: String,
) -> Result<()> {
    session_steer_impl(state.inner(), session_id, instruction).await
}

#[tauri::command(rename_all = "snake_case")]
pub async fn session_cancel(state: State<'_, DesktopHostState>, session_id: String) -> Result<()> {
    session_cancel_impl(state.inner(), session_id).await
}

#[tauri::command(rename_all = "snake_case")]
pub async fn worktree_get_diff(
    state: State<'_, DesktopHostState>,
    session_id: String,
) -> Result<WorktreeSummary> {
    worktree_get_diff_impl(state.inner(), session_id).await
}

#[tauri::command(rename_all = "snake_case")]
pub async fn worktree_merge(
    state: State<'_, DesktopHostState>,
    session_id: String,
    cleanup: Option<bool>,
) -> Result<WorktreeMergeView> {
    worktree_merge_impl(state.inner(), session_id, cleanup).await
}

/// Deletes a finished task's worktree and branch without merging (see
/// [`worktree_discard_impl`]).
#[tauri::command(rename_all = "snake_case")]
pub async fn worktree_discard(
    state: State<'_, DesktopHostState>,
    session_id: String,
) -> Result<WorktreeMergeView> {
    worktree_discard_impl(state.inner(), session_id).await
}

#[tauri::command(rename_all = "snake_case")]
pub async fn catalog_list(
    window: WebviewWindow,
    state: State<'_, DesktopHostState>,
) -> Result<Vec<CatalogWithItems>> {
    let caller = classify_ipc_caller(state.inner(), window.label());
    catalog_list_impl(state.inner(), &catalog_principal_for(&caller)).await
}

#[tauri::command(rename_all = "snake_case")]
pub async fn catalog_launch(
    window: WebviewWindow,
    state: State<'_, DesktopHostState>,
    catalog_id: String,
    item_id: String,
    project_id: Option<String>,
    bot_id: Option<String>,
    params: Option<serde_json::Value>,
) -> Result<CatalogLaunchResponse> {
    let workflow_id = (catalog_id == WORKFLOWS_CATALOG_ID).then(|| item_id.clone());
    let caller = classify_ipc_caller(state.inner(), window.label());
    let session_id = catalog_launch_impl(
        state.inner(),
        &catalog_principal_for(&caller),
        catalog_id,
        item_id,
        project_id,
        bot_id,
        params,
    )
    .await?;
    Ok(CatalogLaunchResponse {
        session_id,
        status: bs_proto::SessionState::Queued.as_str().to_owned(),
        workflow_id,
    })
}

#[tauri::command(rename_all = "snake_case")]
pub async fn bot_read_workspace(
    state: State<'_, DesktopHostState>,
    bot_id: String,
    project_id: Option<String>,
) -> Result<BotWorkspaceView> {
    bot_read_workspace_impl(state.inner(), bot_id, project_id).await
}

/// Deletes one entry of a Bot's memory; see [`bot_memory_forget_impl`].
#[tauri::command(rename_all = "snake_case")]
pub async fn bot_memory_forget(
    window: WebviewWindow,
    state: State<'_, DesktopHostState>,
    bot_id: String,
    file_name: String,
) -> Result<()> {
    bot_memory_forget_impl(state.inner(), window.label(), bot_id, file_name).await
}

/// `bot_save_workspace` takes the manifest either parsed (`manifest`) or as the raw text the
/// editor shows (`bot_toml`). The raw form is parsed here; the file is written from the parsed
/// manifest, so TOML comments are not kept.
pub fn resolve_bot_manifest_arg(
    manifest: Option<BotManifest>,
    bot_toml: Option<String>,
) -> Result<BotManifest> {
    match (manifest, bot_toml) {
        (Some(manifest), None) => Ok(manifest),
        (None, Some(raw)) => toml::from_str::<BotManifest>(&raw)
            .map_err(|e| DesktopError::InvalidArgument(format!("bot.toml is not valid: {e}"))),
        (Some(_), Some(_)) => Err(DesktopError::InvalidArgument(
            "bot_save_workspace takes `manifest` or `bot_toml`, not both".to_owned(),
        )),
        (None, None) => Err(DesktopError::InvalidArgument(
            "bot_save_workspace needs `manifest` or `bot_toml`".to_owned(),
        )),
    }
}

#[tauri::command(rename_all = "snake_case")]
#[allow(clippy::too_many_arguments)]
pub async fn bot_save_workspace(
    window: WebviewWindow,
    state: State<'_, DesktopHostState>,
    bot_id: String,
    project_id: Option<String>,
    manifest: Option<BotManifest>,
    bot_toml: Option<String>,
    soul_md: String,
    agents_md: String,
) -> Result<BotSaveResponse> {
    let manifest = resolve_bot_manifest_arg(manifest, bot_toml)?;
    let caller = classify_ipc_caller(state.inner(), window.label());
    let resp = bot_save_workspace_as(
        state.inner(),
        &caller,
        bot_id,
        project_id,
        manifest,
        soul_md,
        agents_md,
    )
    .await?;
    Ok(resp)
}

/// The stored manifest and repo path of a Project; see [`project_read_manifest_impl`].
#[tauri::command(rename_all = "snake_case")]
pub async fn project_read_manifest(
    state: State<'_, DesktopHostState>,
    project_id: String,
) -> Result<Option<ProjectManifestView>> {
    project_read_manifest_impl(state.inner(), project_id).await
}

/// Saves a Project (see [`project_save_manifest_as`]): the context to `project.toml`, the
/// name, icon and `bots` (the global Bots attached to it; each must exist) to
/// `project.settings.toml`. A manifest without a `bots` or `icon` field keeps the current ones.
#[tauri::command(rename_all = "snake_case")]
pub async fn project_save_manifest(
    window: WebviewWindow,
    state: State<'_, DesktopHostState>,
    repo_path: Option<String>,
    manifest: serde_json::Value,
) -> Result<ProjectSaveResponse> {
    let caller = classify_ipc_caller(state.inner(), window.label());
    let manifest = project_manifest_from_ipc(state.inner(), manifest).await?;
    let resp = project_save_manifest_as(state.inner(), &caller, repo_path, manifest).await?;
    Ok(resp)
}

/// Attaches a global Bot to a Project (adds it to `project.settings.toml` `bots`).
#[tauri::command(rename_all = "snake_case")]
pub async fn project_attach_bot(
    window: WebviewWindow,
    state: State<'_, DesktopHostState>,
    project_id: String,
    bot_id: String,
) -> Result<ProjectSaveResponse> {
    project_set_bot_attached(window, state, project_id, bot_id, true).await
}

/// Detaches a Bot from a Project (removes it from `project.toml` `bots`). The Bot itself and
/// its other Projects stay.
#[tauri::command(rename_all = "snake_case")]
pub async fn project_detach_bot(
    window: WebviewWindow,
    state: State<'_, DesktopHostState>,
    project_id: String,
    bot_id: String,
) -> Result<ProjectSaveResponse> {
    project_set_bot_attached(window, state, project_id, bot_id, false).await
}

/// Sets or clears the Lucide icon of a Project; see [`project_set_icon_as`].
#[tauri::command(rename_all = "snake_case")]
pub async fn project_set_icon(
    window: WebviewWindow,
    state: State<'_, DesktopHostState>,
    project_id: String,
    icon: Option<String>,
) -> Result<ProjectSaveResponse> {
    let caller = classify_ipc_caller(state.inner(), window.label());
    project_set_icon_as(
        state.inner(),
        &caller,
        &project_id.parse::<ProjectId>()?,
        icon,
    )
    .await
}

/// Deletes a Project and its Bot Swarm state (chats, tasks, recent files); see
/// [`project_delete_as`]. User repositories and mounted local folders are never deleted.
#[tauri::command(rename_all = "snake_case")]
pub async fn project_delete(
    window: WebviewWindow,
    state: State<'_, DesktopHostState>,
    project_id: String,
) -> Result<ProjectDeleteResponse> {
    let caller = classify_ipc_caller(state.inner(), window.label());
    project_delete_as(state.inner(), &caller, &project_id.parse::<ProjectId>()?).await
}

async fn project_set_bot_attached(
    window: WebviewWindow,
    state: State<'_, DesktopHostState>,
    project_id: String,
    bot_id: String,
    attached: bool,
) -> Result<ProjectSaveResponse> {
    let caller = classify_ipc_caller(state.inner(), window.label());
    let resp = project_set_bot_attached_as(
        state.inner(),
        &caller,
        &project_id.parse::<ProjectId>()?,
        &bot_id.parse::<BotId>()?,
        attached,
    )
    .await?;
    Ok(resp)
}

/// Every Bot of this node with the Projects it is attached to (for pickers such as "Create
/// project"). The World snapshot carries the same `project_ids` per Bot.
#[tauri::command(rename_all = "snake_case")]
pub async fn bot_list_all(state: State<'_, DesktopHostState>) -> Result<Vec<BotListItem>> {
    bot_list_all_impl(state.inner()).await
}

#[tauri::command(rename_all = "snake_case")]
pub async fn plugin_get_settings(
    state: State<'_, DesktopHostState>,
    plugin_id: String,
) -> Result<PluginSettingsView> {
    plugin_get_settings_impl(state.inner(), plugin_id).await
}

/// Saves plugin settings from Bot Swarm's own UI (review-3 U7).
#[tauri::command(rename_all = "snake_case")]
pub async fn plugin_save_settings(
    window: WebviewWindow,
    state: State<'_, DesktopHostState>,
    plugin_id: String,
    values: BTreeMap<String, serde_json::Value>,
) -> Result<()> {
    let caller = classify_ipc_caller(state.inner(), window.label());
    plugin_save_settings_as(state.inner(), &caller, plugin_id, values).await
}

#[tauri::command(rename_all = "snake_case")]
pub async fn skin_set_hit_regions(
    state: State<'_, DesktopHostState>,
    polygons: Vec<Vec<[f32; 2]>>,
) -> Result<()> {
    skin_set_hit_regions_impl(state.inner(), polygons)
}

/// Refuses a window-control command from anything but the main skin window (review-3 U11).
pub fn require_main_skin_window(label: &str) -> Result<()> {
    require_window_label(label, MAIN_SKIN_WINDOW_LABEL)
}

/// Hides the Command Palette when it asks (Escape, or after an action ran). Only the palette
/// window itself may call it (review-3 U16); the tray or the shortcut shows it again.
#[tauri::command(rename_all = "snake_case")]
pub async fn palette_hide(window: WebviewWindow) -> Result<()> {
    require_window_label(window.label(), TRUSTED_WINDOW_PALETTE)?;
    window.hide()?;
    Ok(())
}

/// Refuses a command meant for one window when another window calls it.
pub fn require_window_label(label: &str, expected: &str) -> Result<()> {
    if label == expected {
        Ok(())
    } else {
        Err(DesktopError::UntrustedWindowCaller {
            label: label.to_owned(),
        })
    }
}

/// Starts a native window drag of the calling skin window, from a `mousedown` on a drag handle.
/// A frameless skin (Iron HUD) has no title bar, so without this it cannot be moved (review-3
/// U11). Acts only on the caller's own window, and only on `main-skin`.
#[tauri::command(rename_all = "snake_case")]
pub async fn skin_window_start_drag(window: WebviewWindow) -> Result<()> {
    require_main_skin_window(window.label())?;
    window.start_dragging()?;
    Ok(())
}

/// Hides the calling skin window. The tray's *Show Bot Swarm* and the Dock icon bring it back
/// (review-3 U11). Acts only on `main-skin`.
#[tauri::command(rename_all = "snake_case")]
pub async fn skin_window_hide(window: WebviewWindow) -> Result<()> {
    require_main_skin_window(window.label())?;
    window.hide()?;
    Ok(())
}

#[tauri::command(rename_all = "snake_case")]
pub async fn skin_list_available(
    state: State<'_, DesktopHostState>,
) -> Result<Vec<SkinDescriptor>> {
    skin_list_available_impl(state.inner())
}

#[tauri::command(rename_all = "snake_case")]
pub async fn skin_activate(
    app: AppHandle,
    state: State<'_, DesktopHostState>,
    skin_id: String,
) -> Result<SkinDescriptor> {
    let desc = skin_activate_impl(state.inner(), &skin_id)?;
    let manifest = state.resolve_skin_manifest(&skin_id)?;
    open_or_recreate_main_skin_window(&app, manifest.as_ref(), &state.hit_test_state, None)?;
    // The tray marks the active skin.
    crate::tray::refresh_tray(&app);
    Ok(desc)
}

#[tauri::command(rename_all = "snake_case")]
pub async fn package_list_all(state: State<'_, DesktopHostState>) -> Result<Vec<PackageInfoView>> {
    package_list_all_impl(state.inner()).await
}

/// Accepts either `zip_path` or the SDK's `{ filename, bytes_base64 }` upload (snake_case args).
#[tauri::command(rename_all = "snake_case")]
pub async fn package_import_zip(
    window: WebviewWindow,
    state: State<'_, DesktopHostState>,
    zip_path: Option<String>,
    filename: Option<String>,
    bytes_base64: Option<String>,
) -> Result<PackageImportOutcome> {
    let caller = classify_ipc_caller(state.inner(), window.label());
    let source = match (zip_path.filter(|p| !p.trim().is_empty()), bytes_base64) {
        (Some(path), _) => PackageImportSource::Path(PathBuf::from(path)),
        (None, Some(b64)) => {
            if b64.len() > MAX_PACKAGE_IMPORT_BYTES / 3 * 4 + 4 {
                return Ok(PackageImportOutcome::ValidationFailed {
                    errors: vec![format!(
                        "package archive exceeds {MAX_PACKAGE_IMPORT_BYTES} bytes"
                    )],
                });
            }
            let bytes = base64::engine::general_purpose::STANDARD
                .decode(b64.trim())
                .map_err(|e| DesktopError::InvalidArgument(format!("invalid base64: {e}")))?;
            PackageImportSource::Bytes {
                filename: filename.unwrap_or_else(|| "package.zip".to_owned()),
                bytes,
            }
        }
        (None, None) => {
            return Err(DesktopError::InvalidArgument(
                "package_import_zip needs `zip_path` or `bytes_base64`".to_owned(),
            ));
        }
    };
    package_import_zip_as(state.inner(), &caller, source).await
}

/// Queues a Git package import for approval (`url`, `git_ref`: tag, branch or commit).
#[tauri::command(rename_all = "snake_case")]
pub async fn package_import_git(
    window: WebviewWindow,
    state: State<'_, DesktopHostState>,
    url: String,
    git_ref: String,
) -> Result<PackageImportOutcome> {
    let caller = classify_ipc_caller(state.inner(), window.label());
    package_import_git_as(state.inner(), &caller, &url, &git_ref).await
}

/// Runs the Core security review of an installed package again (Bot Swarm's own UI only).
#[tauri::command(rename_all = "snake_case")]
pub async fn package_review(
    window: WebviewWindow,
    state: State<'_, DesktopHostState>,
    package_id: String,
) -> Result<bs_core::PackageReview> {
    let caller = classify_ipc_caller(state.inner(), window.label());
    package_review_as(state.inner(), &caller, &package_id).await
}

/// Exports a package as `.zip` (to `out_path` for trusted windows, else as base64).
#[tauri::command(rename_all = "snake_case")]
pub async fn package_export_zip(
    window: WebviewWindow,
    state: State<'_, DesktopHostState>,
    package_id: String,
    out_path: Option<String>,
) -> Result<PackageExportView> {
    let caller = classify_ipc_caller(state.inner(), window.label());
    let out = out_path.filter(|p| !p.trim().is_empty()).map(PathBuf::from);
    package_export_zip_as(state.inner(), &caller, &package_id, out.as_deref()).await
}

/// Rolls a package back to its latest snapshot (Bot Swarm's own UI only, review-3 U7).
#[tauri::command(rename_all = "snake_case")]
pub async fn package_rollback(
    app: AppHandle,
    window: WebviewWindow,
    state: State<'_, DesktopHostState>,
    package_id: String,
) -> Result<PackageRollbackView> {
    let caller = classify_ipc_caller(state.inner(), window.label());
    let res = package_rollback_as(state.inner(), &caller, &package_id).await?;
    if state.active_skin_id() == package_id {
        let manifest = state.resolve_skin_manifest(&package_id)?;
        let _ =
            open_or_recreate_main_skin_window(&app, manifest.as_ref(), &state.hit_test_state, None);
    }
    Ok(res)
}

/// Retires a local override (Bot Swarm's own UI only, review-3 U7).
#[tauri::command(rename_all = "snake_case")]
pub async fn package_graduate_override(
    window: WebviewWindow,
    state: State<'_, DesktopHostState>,
    package_id: String,
) -> Result<()> {
    let caller = classify_ipc_caller(state.inner(), window.label());
    package_graduate_override_as(state.inner(), &caller, &package_id).await
}

#[tauri::command(rename_all = "snake_case")]
pub async fn approval_list_pending(
    window: WebviewWindow,
    state: State<'_, DesktopHostState>,
) -> Result<Vec<ApprovalQueueItem>> {
    approval_list_pending_impl(state.inner(), window.label()).await
}

#[tauri::command(rename_all = "snake_case")]
pub async fn approval_resolve(
    window: WebviewWindow,
    state: State<'_, DesktopHostState>,
    req_id: String,
    approved: bool,
    note: Option<String>,
) -> Result<ApprovalResolution> {
    approval_resolve_impl(state.inner(), window.label(), req_id, approved, note).await
}

#[tauri::command(rename_all = "snake_case")]
pub async fn config_trust_list_pending(
    window: WebviewWindow,
    state: State<'_, DesktopHostState>,
) -> Result<Vec<PendingConfigTrustItem>> {
    config_trust_list_pending_impl(state.inner(), window.label()).await
}

#[tauri::command(rename_all = "snake_case")]
pub async fn config_trust_resolve(
    window: WebviewWindow,
    state: State<'_, DesktopHostState>,
    decision: ConfigTrustDecisionInput,
) -> Result<ConfigTrustResolution> {
    config_trust_resolve_impl(state.inner(), window.label(), decision).await
}

#[tauri::command(rename_all = "snake_case")]
pub async fn audit_log_query(
    window: WebviewWindow,
    state: State<'_, DesktopHostState>,
    query: Option<AuditLogQueryInput>,
) -> Result<AuditLogPage> {
    audit_log_query_impl(
        state.inner(),
        &caller_label(&window),
        query.unwrap_or_default(),
    )
    .await
}

// ---------------------------------------------------------------------------------------------
// Providers & Sign-in (that page of the trusted Settings window only)
// ---------------------------------------------------------------------------------------------

fn parse_provider(raw: &str) -> Result<ProviderId> {
    ProviderId::parse(raw)
        .ok_or_else(|| DesktopError::InvalidArgument(format!("unknown provider `{raw}`")))
}

/// Status of every provider (no credentials).
pub async fn providers_status_impl(
    state: &DesktopHostState,
    caller_window_label: &str,
) -> Result<Vec<ProviderStatus>> {
    ensure_trusted_providers_caller(caller_window_label)?;
    Ok(state.providers.status_all().await)
}

/// Starts a sign-in flow; steps go to `sink`. Returns the flow ID.
pub fn providers_begin_sign_in_impl(
    state: &DesktopHostState,
    caller_window_label: &str,
    provider: &str,
    method: &str,
    sink: StepSink,
) -> Result<String> {
    ensure_trusted_providers_caller(caller_window_label)?;
    let provider = parse_provider(provider)?;
    let method = SignInMethod::parse(method).ok_or_else(|| {
        DesktopError::InvalidArgument(format!("unknown sign-in method `{method}`"))
    })?;
    Ok(state.providers.begin_sign_in(provider, method, sink)?)
}

/// Delivers a pasted code, token, or key to a waiting flow.
pub async fn providers_submit_input_impl(
    state: &DesktopHostState,
    caller_window_label: &str,
    flow_id: &str,
    value: String,
) -> Result<()> {
    ensure_trusted_providers_caller(caller_window_label)?;
    let value = zeroize::Zeroizing::new(value);
    Ok(state.providers.submit_input(flow_id, value).await?)
}

/// Cancels a running flow.
pub fn providers_cancel_impl(
    state: &DesktopHostState,
    caller_window_label: &str,
    flow_id: &str,
) -> Result<()> {
    ensure_trusted_providers_caller(caller_window_label)?;
    Ok(state.providers.cancel(flow_id)?)
}

/// Removes a provider's credential.
pub async fn providers_sign_out_impl(
    state: &DesktopHostState,
    caller_window_label: &str,
    provider: &str,
) -> Result<()> {
    ensure_trusted_providers_caller(caller_window_label)?;
    let provider = parse_provider(provider)?;
    Ok(state.providers.sign_out(provider).await?)
}

/// Validates a sign-in URL before the host opens it: `https` only, no credentials, no
/// control characters.
pub fn validate_sign_in_url(raw: &str) -> Result<url::Url> {
    let parsed = url::Url::parse(raw.trim())
        .map_err(|e| DesktopError::InvalidArgument(format!("invalid URL: {e}")))?;
    if parsed.scheme() != "https"
        || parsed.host_str().is_none()
        || !parsed.username().is_empty()
        || parsed.password().is_some()
        || raw.chars().any(char::is_control)
    {
        return Err(DesktopError::InvalidArgument(
            "only plain https:// sign-in URLs can be opened".to_owned(),
        ));
    }
    Ok(parsed)
}

/// Validates an external link URL before the host opens it in the user's default browser.
/// Allows `http://`, `https://` (excluding internal `skin.localhost` / `ipc.localhost`), and
/// `mailto:` with no control characters.
pub fn validate_external_url(raw: &str) -> Result<url::Url> {
    if raw.chars().any(char::is_control) {
        return Err(DesktopError::InvalidArgument(
            "URL contains control characters".to_owned(),
        ));
    }
    let parsed = url::Url::parse(raw.trim())
        .map_err(|e| DesktopError::InvalidArgument(format!("invalid URL: {e}")))?;
    match parsed.scheme() {
        "http" | "https" => {
            let Some(host) = parsed.host_str() else {
                return Err(DesktopError::InvalidArgument(
                    "external URL must include a host".to_owned(),
                ));
            };
            if host.eq_ignore_ascii_case("skin.localhost")
                || host.eq_ignore_ascii_case("ipc.localhost")
            {
                return Err(DesktopError::InvalidArgument(
                    "internal app URLs cannot be opened externally".to_owned(),
                ));
            }
            Ok(parsed)
        }
        "mailto" => {
            if parsed.path().trim().is_empty() {
                return Err(DesktopError::InvalidArgument(
                    "mailto URL must include an address".to_owned(),
                ));
            }
            Ok(parsed)
        }
        _ => Err(DesktopError::InvalidArgument(
            "only http://, https://, and mailto: URLs can be opened in the browser".to_owned(),
        )),
    }
}

/// Spawns the OS default browser/handler for an already-validated external URL.
pub fn spawn_default_browser(url: &url::Url) -> Result<()> {
    let opener = if cfg!(target_os = "macos") {
        "/usr/bin/open"
    } else {
        "xdg-open"
    };
    std::process::Command::new(opener)
        .arg(url.as_str())
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()?;
    Ok(())
}

/// Opens an external link (`http://`, `https://`, `mailto:`) in the user's default browser.
/// Only Bot Swarm's own UI (`main-skin` and trusted Core windows) may call this.
pub fn open_external_url_impl(
    state: &DesktopHostState,
    caller_window_label: &str,
    raw: &str,
) -> Result<()> {
    if !classify_ipc_caller(state, caller_window_label).is_own_ui() {
        return Err(DesktopError::UntrustedWindowCaller {
            label: caller_window_label.to_owned(),
        });
    }
    let url = validate_external_url(raw)?;
    spawn_default_browser(&url)
}

/// Opens a sign-in URL in the user's default browser (host `open`, never a WebView).
pub fn providers_open_url_impl(caller_window_label: &str, raw: &str) -> Result<()> {
    ensure_trusted_providers_caller(caller_window_label)?;
    let url = validate_sign_in_url(raw)?;
    spawn_default_browser(&url)
}

#[tauri::command(rename_all = "snake_case")]
pub async fn providers_status(
    window: WebviewWindow,
    state: State<'_, DesktopHostState>,
) -> Result<Vec<ProviderStatus>> {
    providers_status_impl(state.inner(), &caller_label(&window)).await
}

#[tauri::command(rename_all = "snake_case")]
pub async fn providers_begin_sign_in(
    window: WebviewWindow,
    app: AppHandle,
    state: State<'_, DesktopHostState>,
    provider: String,
    method: String,
) -> Result<String> {
    let sink = providers_window_sink(&app);
    providers_begin_sign_in_impl(
        state.inner(),
        &caller_label(&window),
        &provider,
        &method,
        sink,
    )
}

#[tauri::command(rename_all = "snake_case")]
pub async fn providers_submit_input(
    window: WebviewWindow,
    state: State<'_, DesktopHostState>,
    flow_id: String,
    value: String,
) -> Result<()> {
    providers_submit_input_impl(state.inner(), &caller_label(&window), &flow_id, value).await
}

#[tauri::command(rename_all = "snake_case")]
pub async fn providers_cancel(
    window: WebviewWindow,
    state: State<'_, DesktopHostState>,
    flow_id: String,
) -> Result<()> {
    providers_cancel_impl(state.inner(), &caller_label(&window), &flow_id)
}

#[tauri::command(rename_all = "snake_case")]
pub async fn providers_sign_out(
    window: WebviewWindow,
    state: State<'_, DesktopHostState>,
    provider: String,
) -> Result<()> {
    providers_sign_out_impl(state.inner(), &caller_label(&window), &provider).await
}

#[tauri::command(rename_all = "snake_case")]
pub async fn providers_open_url(window: WebviewWindow, url: String) -> Result<()> {
    providers_open_url_impl(&caller_label(&window), &url)
}

/// Opens an external link (`http://`, `https://`, `mailto:`) in the user's default browser.
#[tauri::command(rename_all = "snake_case")]
pub async fn open_external_url(
    window: WebviewWindow,
    state: State<'_, DesktopHostState>,
    url: String,
) -> Result<()> {
    open_external_url_impl(state.inner(), &caller_label(&window), &url)
}

/// Skin-callable: only opens (or focuses) the trusted Providers & Sign-in window. Returns no
/// status, so any skin may call it.
#[tauri::command(rename_all = "snake_case")]
pub async fn providers_open_window(app: AppHandle) -> Result<()> {
    open_or_focus_providers_window(&app)
}
