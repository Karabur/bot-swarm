//! Typed async CRUD repositories backed by [`crate::db::StorageDb`].

pub mod access;
pub mod audit;
pub mod bots;
pub mod browser;
pub mod group_chat;
pub mod mcp_servers;
pub mod packages;
pub mod projects;
pub mod recent_files;
pub mod sandbox_policy;
pub mod sessions;
pub mod telegram;
pub mod token_usage;
pub mod triggers;
pub mod vault_secrets;
pub mod workflows;

pub use access::{
    AccessGrantRecord, AccessRepo, AccessRequestRecord, NewAccessGrant, NewAccessRequest,
    ACCESS_STATUS_APPROVED, ACCESS_STATUS_DENIED, ACCESS_STATUS_EXPIRED, ACCESS_STATUS_PENDING,
    GRANT_SCOPE_BOT, GRANT_SCOPE_GLOBAL, GRANT_SCOPE_ONCE, GRANT_SCOPE_PROJECT,
    GRANT_SCOPE_SESSION,
};
pub use audit::{AuditLogQuery, AuditLogRecord, AuditRepo, NewAuditLog, MAX_AUDIT_PAGE_SIZE};
pub use bots::{BotRecord, BotsRepo};
pub use browser::{
    canonical_profile_id, BrowserProfileRecord, BrowserRepo, BrowserSecretCacheRecord,
    BrowserSecretPolicyRecord, BrowserSecretProviderRecord, BrowserSettingsOverride,
    BrowserTakeoverRecord, BOT_ACCESS_DENIED, BOT_ACCESS_USE_AND_SAVE, BOT_ACCESS_USE_ONLY,
    BROWSER_SCOPE_NODE, TAKEOVER_STATUS_ACTIVE, TAKEOVER_STATUS_CANCELLED, TAKEOVER_STATUS_PENDING,
    TAKEOVER_STATUS_RETURNED,
};
pub use group_chat::{
    GroupChatRepo, GroupMessageHoldRecord, GroupMessageRecord, PeerSyncCursorRecord,
    GROUP_MESSAGE_SOURCE_LOCAL, GROUP_MESSAGE_SOURCE_TELEGRAM, HOLD_REASON_CLOCK_SKEW,
    HOLD_REASON_INVALID_PROJECT, HOLD_REASON_UNVERIFIED_ORIGIN,
};
pub use telegram::{
    TelegramBotAccountRecord, TelegramKnownChatRecord, TelegramMessageLinkRecord,
    TelegramProjectChatRecord, TelegramRepo, TelegramSeenUserRecord, TelegramSetupTokenRecord,
    TelegramUserRecord, TelegramUserWithAccess, TELEGRAM_MSG_INBOUND, TELEGRAM_MSG_OUTBOUND,
    TELEGRAM_TOKEN_LINK_PROJECT_GROUP, TELEGRAM_TOKEN_PAIR_USER,
};
pub use mcp_servers::{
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
pub use packages::{
    ChangeRequestRecord, ChangeRequestStatus, PackageReviewRecord, PackageSnapshotRecord,
    PackagesRepo, PluginKvQuota, PluginKvRecord,
};
pub use projects::{ProjectRecord, ProjectsRepo};
pub use recent_files::{RecentFileRecord, RecentFilesRepo, MAX_RECENT_PER_PROJECT};
pub use sandbox_policy::{
    default_user_deny_seed, normalize_deny_path, DefaultDenyEntry, DenyUpsert, SandboxDenyRecord,
    SandboxPolicyRepo, DENY_ORIGIN_SEED, DENY_ORIGIN_USER,
};
pub use sessions::{
    DirectChatRecord, DirectChatScope, LastMessage, NewSessionEvent, PendingChatTurnRecord,
    SessionEventRecord, SessionRecord, SessionsRepo,
};
pub use token_usage::{
    NewTokenUsage, TokenUsageQuery, TokenUsageRecord, TokenUsageRepo, TokenUsageTotal,
};
pub use triggers::TriggersRepo;
pub use vault_secrets::{
    bot_secret_vault_name, normalize_secret_domain, validate_bot_secret_name, VaultSecretRecord,
    VaultSecretsRepo, BOT_SECRET_NAME_PREFIX,
};
pub use workflows::{
    FencedWrite, TimerCursorRecord, WorkflowLeaseAcquire, WorkflowRunRecord, WorkflowRunUpdate,
    WorkflowStepRecord, WorkflowsRepo,
};

use crate::error::{Result, StorageError};
use serde::{Deserialize, Serialize};
use std::str::FromStr;

/// Persisted trust state for a project or bot manifest (`SEC-S2`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StoredTrustStatus {
    Trusted,
    PendingConfigTrust,
    UntrustedNew,
    UntrustedModified,
}

impl StoredTrustStatus {
    /// Returns the canonical snake_case string stored in SQLite.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Trusted => "trusted",
            Self::PendingConfigTrust => "pending_config_trust",
            Self::UntrustedNew => "untrusted_new",
            Self::UntrustedModified => "untrusted_modified",
        }
    }
}

impl FromStr for StoredTrustStatus {
    type Err = StorageError;

    fn from_str(s: &str) -> Result<Self> {
        match s {
            "trusted" => Ok(Self::Trusted),
            "pending_config_trust" => Ok(Self::PendingConfigTrust),
            "untrusted_new" => Ok(Self::UntrustedNew),
            "untrusted_modified" => Ok(Self::UntrustedModified),
            other => Err(StorageError::InvalidPersistedValue {
                field: "trust_status",
                value: other.to_owned(),
            }),
        }
    }
}
