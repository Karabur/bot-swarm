//! Core orchestrator: PolicyGate interceptor, Semantic World Graph hub,
//! typed SessionScheduler, GroupChatRouter, PromptBuilder, Trigger Bus,
//! Composable Multi-Source Project Context Connectors, and Deterministic ApprovalGate
//! (`T1.6`, `T3.1`–`T3.3`, `T4.1`–`T4.6`, `T5.5`).

pub mod approval_gate;
pub mod bot_creation;
pub mod context;
pub mod crewmate;
pub mod error;
pub mod group_chat;
pub mod node_clock;
pub mod package_review;
pub mod panic_hook;
pub mod policy_gate;
pub mod prompt_builder;
pub mod restart_notice;
pub mod scheduler;
pub mod session_events;
pub mod triggers;
pub mod world_hub;

pub use approval_gate::{
    ApprovalGate, ApprovalResolution, ChangeSubmissionOutcome, PackageImportOutcome,
    ProposedFileChange, ReloadNotification, UserApprovalDecision, CHANGE_RESOLVED_SESSION_EVENT,
    DEFAULT_VERIFICATION_TIMEOUT_MS, RESERVED_BUNDLED_PREFIX,
};
pub use bot_creation::{
    bot_slug, child_projects, derive_child_manifest, unique_bot_id, NewBotRequest,
    MAX_BOTS_FOR_BOT_CREATE,
};
pub use crewmate::{
    crewmate_manifest, CREWMATE_AGENTS_MD, CREWMATE_BOT_ID, CREWMATE_NAME, CREWMATE_ROLE,
    CREWMATE_SOUL_MD,
};
pub use package_review::{
    FixedReviewer, PackageReview, PackageReviewRequest, PackageReviewer, PackageReviews,
    PackageTrust, ReviewFinding, ReviewFuture, ReviewVerdict, MAX_REVIEW_BYTES, MAX_REVIEW_FILES,
    REVIEW_MODEL, REVIEW_SYSTEM_PROMPT,
};

pub use context::{
    ContextBoxFuture, ContextConnector, ContextError, ContextItemContent, ContextItemMeta,
    ContextMountSummary, ContextRawBytes, ContextSearchHit, GoogleDriveConnector, LinearConnector,
    LocalDirConnector, MockSshTransport, OpenSshCliTransport, ProjectContextManager,
    SshDirConnector, SshTarget, SshTransport, SyncStats, MAX_CONTEXT_ITEM_BYTES,
};
pub use error::{CoreError, Result};
pub use group_chat::{
    canonical_channel_id, global_channel_id, group_session_channel_key, is_broadcast_mention,
    parse_mentions, project_channel_id, project_from_channel_id, project_workspace_channel_id,
    slug_from_bot_id, wake_prompt, GroupChatParticipant, GroupChatPauseBanner, GroupChatPost,
    GroupChatRouteOutcome, GroupChatRouter, PostOptions, SenderKind, DEFAULT_MAX_AUTONOMOUS_TURNS,
    LEGACY_PROJECT_CHANNEL_ALIASES, MAIN_BOT_ID, NO_REPLY_SENTINEL, PROJECT_WORKSPACE_TOPIC,
    WAKE_CONTEXT_MESSAGES,
};
pub use node_clock::{NodeClock, NodeClockGuard};
pub use policy_gate::{enforce_policy, AllowAllV1PolicyGate, RuleMockPolicyGate};
pub use prompt_builder::{
    PromptBuilder, PromptContext, SiblingBotInfo, BOT_MEMORY_RULE, PROJECT_STATE_HYGIENE_RULE,
};
pub use restart_notice::{
    render_notice, with_restart_notice, BootInfo, RestartNotices, RestartReason,
    RESTART_NOTICE_MARKER, RESTART_NOTICE_SESSION_EVENT,
};
pub use scheduler::{
    direct_chat_title, message_preview, task_callback_prompt, DirectChatSummary, NewDirectChat,
    BOT_SWARM_NOTICE_SESSION_EVENT, CHAT_SESSION_STARTED_EVENT_ROLE, CHAT_TITLE_MAX_CHARS,
    NEW_CHAT_TITLE, TASK_CALLBACK_EVENT_ROLE,
};
pub use scheduler::{
    BackgroundSessionRequest, BoxFuture, CancellationToken, ChatTurnOrigin, PendingGroupWake,
    RecoveryReport, RegisteredBotInfo, RegisteredProject, ResumeClaim, SessionExecutor,
    SessionScheduler, SessionTurnContext, SessionTurnResult, TaskCallbackEvent,
    INTERRUPTED_BY_RESTART, WORKTREE_UNAVAILABLE,
};
pub use session_events::SessionEventSink;
#[cfg(target_os = "linux")]
pub use triggers::spawn_linux_dbus_monitor;
#[cfg(target_os = "macos")]
pub use triggers::spawn_macos_event_monitor;
pub use triggers::{
    map_logind_dbus_line, parse_logind_dbus_line, process_dbus_lines, webhook_router, Clock,
    EnvEvent, EnvTriggerEngine, IntegrationDispatcher, IntegrationEvent, LinuxDbusSignal,
    ManualTestClock, SlackFrameOutcome, SlackSocketClient, SystemClock, TriggerScheduler,
    WebhookHookConfig, WebhookState, WorkflowTriggerEvent, DEFAULT_FS_DEBOUNCE_MS, SLACK_API_BASE,
    SLEEP_JUMP_THRESHOLD_MS,
};
pub use world_hub::{WorldHub, MAX_RECENT_FLOWS, WORLD_DELTA_CHANNEL_CAPACITY};
