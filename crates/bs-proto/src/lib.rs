//! Pure domain types, canonical IDs, config schemas, World Graph types, and `PolicyGate` traits.

pub mod attachments;
pub mod config;
pub mod hlc;
pub mod ids;
pub mod policy;
pub mod remote;
pub mod usage;
pub mod world;

pub use attachments::{
    attachment_extension, attachment_file_name, attachments_from_payload, human_size,
    is_valid_attachment_id, is_valid_attachment_label, new_attachment_id, sniff_image_mime,
    ChatAttachment, CHAT_ATTACHMENT_TYPES, MAX_CHAT_ATTACHMENTS, MAX_CHAT_ATTACHMENT_BYTES,
};
pub use config::{
    is_valid_icon_name, BotManifest, BrowserConfig, BrowserNetworkPolicy, BrowserProfileScope,
    BrowserSecretScope, CatchUpPolicy, CliMode, ContextMountSpec, EnvEventKind, ProjectConfig,
    ProjectManifest, ProjectSettings, ReasoningEffort, TriggerAction, TriggerSpec,
    DEFAULT_MAX_CONCURRENT_SESSIONS, MAX_PROJECT_NAME_LEN, PROJECT_SETTINGS_TOML, PROJECT_TOML,
};
pub use hlc::{ClockDriftError, HlcClock, HlcParseError, HlcTimestamp, MAX_CLOCK_DRIFT_MS};
pub use ids::{
    BotId, BrowserProfileId, ChangeReqId, IdParseError, NodeId, ProjectId, SecretLeaseId,
    SessionId, SubagentId, WorkflowRunId,
};
pub use policy::{PolicyAction, PolicyCheckContext, PolicyDecision, PolicyGate, TriggerProvenance};
pub use remote::{
    RemoteAskpassPrompt, RemoteCatalogDescriptor, RemoteCatalogItem, RemoteCatalogWithItems,
    RemoteLaunchParamField, RemoteLaunchParamFieldType, RemoteNodeStatus,
    RemotePendingApprovalsBundle, RemotePendingChangeRequest, RemoteSessionControlAction,
    RemoteUntrustedConfig, VaultLockState,
};
pub use usage::TokenUsage;
pub use world::{
    harness_provider_id, ActivityKind, BotState, DagStepStatus, DagStepView, FlowEdge, FlowKind,
    SessionKind, SessionOutputChannel, SessionState, WorldBot, WorldDelta, WorldEntity,
    WorldEntityKind, WorldNode, WorldProject, WorldSession, WorldSnapshot, WorldSubagent,
};
