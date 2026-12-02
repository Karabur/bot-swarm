//! SQLite persistence, migrations, CRUD repositories, workspace layout,
//! concurrent bot memory, and `direnv`-style config hash-pinning (`T1.3`, `T1.4`, `T1.5`).

pub mod bot_memory;
pub mod config_trust;
pub mod db;
pub mod error;
pub mod repos;
pub mod workspace_layout;

pub use bot_memory::{
    append_memory_entry, load_recent_memory_entries, search_memory, MemoryEntry, MemoryHit,
};
pub use config_trust::{
    ConfigChangedEvent, ConfigFileKind, ConfigTrustVerifier, ConfigWatcher, TrustStatus,
    TrustedConfigHashRecord, DEFAULT_DEBOUNCE_DURATION,
};
pub use db::StorageDb;
pub use error::{Result, StorageError};
pub use repos::{
    AuditLogQuery, AuditLogRecord, AuditRepo, BotRecord, BotsRepo, ChangeRequestRecord,
    ChangeRequestStatus, GroupChatRepo, GroupMessageRecord, NewAuditLog, NewSessionEvent,
    PackageSnapshotRecord, PackagesRepo, PeerSyncCursorRecord, PluginKvRecord, ProjectRecord,
    ProjectsRepo, SessionEventRecord, SessionRecord, SessionsRepo, StoredTrustStatus,
    TimerCursorRecord, WorkflowRunRecord, WorkflowStepRecord, WorkflowsRepo, MAX_AUDIT_PAGE_SIZE,
};
pub use workspace_layout::{
    init_bot_workspace, load_bot_context, AppPaths, BotContext, BotWorkspacePaths,
    ProjectBacking, ProjectPaths,
};
