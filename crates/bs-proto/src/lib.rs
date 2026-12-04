//! Pure domain types, canonical IDs, config schemas, World Graph types, and `PolicyGate` traits.

pub mod config;
pub mod hlc;
pub mod ids;
pub mod policy;
pub mod remote;
pub mod usage;
pub mod world;

pub use config::{
    BotManifest, CatchUpPolicy, CliMode, ContextMountSpec, EnvEventKind, ProjectManifest,
    ReasoningEffort, TriggerAction, TriggerSpec, DEFAULT_MAX_CONCURRENT_SESSIONS,
};
pub use hlc::{ClockDriftError, HlcClock, HlcParseError, HlcTimestamp, MAX_CLOCK_DRIFT_MS};
pub use ids::{
    BotId, ChangeReqId, IdParseError, NodeId, ProjectId, SecretLeaseId, SessionId, SubagentId,
    WorkflowRunId,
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
    ActivityKind, BotState, DagStepStatus, DagStepView, FlowEdge, FlowKind, SessionKind,
    SessionOutputChannel, SessionState, WorldBot, WorldDelta, WorldEntity, WorldEntityKind,
    WorldNode, WorldProject, WorldSession, WorldSnapshot, WorldSubagent,
};
