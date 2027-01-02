//! SQLite persistence, migrations, CRUD repositories, workspace layout,
//! concurrent bot memory, and `direnv`-style config hash-pinning (`T1.3`, `T1.4`, `T1.5`).

pub mod attachments;
pub mod backup;
pub mod bot_memory;
pub mod config_trust;
pub mod db;
pub mod error;
pub mod fs_perms;
pub mod home_lock;
pub mod maintenance;
pub mod message_search;
pub mod migrate;
pub mod repos;
pub mod retention;
pub mod workspace_layout;

pub use attachments::{AttachmentSweepReport, ATTACHMENT_SWEEP_GRACE};
pub use backup::{restore_database, RestoreReport, SnapshotKind};
pub use bot_memory::{
    append_memory_entry, delete_memory_entry, load_recent_memory_entries, search_memory,
    MemoryEntry, MemoryHit,
};
pub use config_trust::{
    ConfigChangedEvent, ConfigFileKind, ConfigTrustVerifier, ConfigWatcher, TrustStatus,
    TrustedConfigHashRecord, DEFAULT_DEBOUNCE_DURATION,
};
pub use db::StorageDb;
pub use error::{Result, StorageError};
pub use home_lock::{HomeLock, HOME_LOCK_FILE};
pub use maintenance::{run_maintenance_loop, StoragePolicy};
pub use message_search::{MessageHit, MESSAGE_SEARCH_MAX_ROWS};
pub use repos::{
    bot_secret_vault_name, normalize_secret_domain, validate_bot_secret_name, VaultSecretRecord,
    VaultSecretsRepo, BOT_SECRET_NAME_PREFIX,
};
pub use repos::{
    canonical_profile_id, BrowserProfileRecord, BrowserRepo, BrowserSecretCacheRecord,
    BrowserSecretPolicyRecord, BrowserSecretProviderRecord, BrowserSettingsOverride,
    BrowserTakeoverRecord, BOT_ACCESS_DENIED, BOT_ACCESS_USE_AND_SAVE, BOT_ACCESS_USE_ONLY,
    BROWSER_SCOPE_NODE, TAKEOVER_STATUS_ACTIVE, TAKEOVER_STATUS_CANCELLED, TAKEOVER_STATUS_PENDING,
    TAKEOVER_STATUS_RETURNED,
};
pub use repos::{
    default_user_deny_seed, normalize_deny_path, AuditLogQuery, AuditLogRecord, AuditRepo,
    BotRecord, BotsRepo, ChangeRequestRecord, ChangeRequestStatus, DefaultDenyEntry, DenyUpsert,
    DirectChatRecord, DirectChatScope, GroupChatRepo, GroupMessageRecord, LastMessage, NewAuditLog,
    NewSessionEvent, PackageReviewRecord, PackageSnapshotRecord, PackagesRepo,
    PeerSyncCursorRecord, PendingChatTurnRecord, PluginKvQuota, PluginKvRecord, ProjectRecord,
    ProjectsRepo, RecentFileRecord, RecentFilesRepo, SandboxDenyRecord, SandboxPolicyRepo,
    SessionEventRecord, SessionRecord, SessionsRepo, StoredTrustStatus, TimerCursorRecord,
    WorkflowRunRecord, WorkflowStepRecord, WorkflowsRepo, DENY_ORIGIN_SEED, DENY_ORIGIN_USER,
    MAX_AUDIT_PAGE_SIZE, MAX_RECENT_PER_PROJECT,
};
pub use repos::{
    is_reserved_swarm_mcp_name, new_mcp_request_id, new_mcp_server_id, validate_mcp_auth_kind,
    validate_mcp_server_name, validate_mcp_transport_not_swarm_own, McpAuthMetadata,
    McpServerRecord, McpServerRequestRecord, McpServerScope, McpServersRepo, McpTransportConfig,
    MCP_AUTH_API_KEY, MCP_AUTH_BEARER_TOKEN, MCP_AUTH_HEADERS, MCP_AUTH_NONE, MCP_AUTH_OAUTH2,
    MCP_AUTH_STATUS_AUTHORIZED, MCP_AUTH_STATUS_ERROR, MCP_AUTH_STATUS_EXPIRED,
    MCP_AUTH_STATUS_NOT_REQUIRED, MCP_AUTH_STATUS_PENDING, MCP_AUTH_STATUS_UNAUTHORIZED,
    MCP_REQ_KIND_AUTHORIZE, MCP_REQ_KIND_CREATE, MCP_REQ_KIND_DELETE, MCP_REQ_KIND_REVOKE_AUTH,
    MCP_REQ_KIND_SET_ENABLED, MCP_REQ_KIND_UPDATE, MCP_REQ_STATUS_APPROVED, MCP_REQ_STATUS_DENIED,
    MCP_REQ_STATUS_EXPIRED, MCP_REQ_STATUS_PENDING, MCP_SCOPE_BOT, MCP_SCOPE_GLOBAL,
    MCP_SCOPE_PROJECT, MCP_TRANSPORT_HTTP, MCP_TRANSPORT_STDIO, RESERVED_SWARM_MCP_NAMES,
    SWARM_OWN_MCP_RESTRICTED_MSG,
};
pub use repos::{
    AccessGrantRecord, AccessRepo, AccessRequestRecord, NewAccessGrant, NewAccessRequest,
    ACCESS_STATUS_APPROVED, ACCESS_STATUS_DENIED, ACCESS_STATUS_EXPIRED, ACCESS_STATUS_PENDING,
    GRANT_SCOPE_BOT, GRANT_SCOPE_GLOBAL, GRANT_SCOPE_ONCE, GRANT_SCOPE_PROJECT,
    GRANT_SCOPE_SESSION,
};
pub use repos::{FencedWrite, TriggersRepo, WorkflowLeaseAcquire, WorkflowRunUpdate};
pub use repos::{
    GroupMessageHoldRecord, GROUP_MESSAGE_SOURCE_LOCAL, GROUP_MESSAGE_SOURCE_TELEGRAM,
    HOLD_REASON_CLOCK_SKEW, HOLD_REASON_INVALID_PROJECT, HOLD_REASON_UNVERIFIED_ORIGIN,
};
pub use repos::{
    TelegramBotAccountRecord, TelegramKnownChatRecord, TelegramMessageLinkRecord,
    TelegramProjectChatRecord, TelegramRepo, TelegramSeenUserRecord, TelegramSetupTokenRecord,
    TelegramUserRecord, TelegramUserWithAccess, TELEGRAM_MSG_INBOUND, TELEGRAM_MSG_OUTBOUND,
    TELEGRAM_TOKEN_LINK_PROJECT_GROUP, TELEGRAM_TOKEN_PAIR_USER,
};
pub use repos::{
    NewTokenUsage, TokenUsageQuery, TokenUsageRecord, TokenUsageRepo, TokenUsageTotal,
};
pub use retention::{RetentionPolicy, RetentionReport};
pub use workspace_layout::{
    expand_home_path, init_bot_workspace, is_plain_session_id, load_bot_context, local_mount_base,
    os_user_home, read_project_settings_file, resolve_local_mount_root, resolve_project_repo_root,
    write_project_settings_file, AppPaths, BotContext, BotWorkspacePaths, ProjectBacking,
    ProjectPaths,
};
