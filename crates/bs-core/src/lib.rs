//! Core orchestrator: PolicyGate interceptor, Semantic World Graph hub,
//! typed SessionScheduler, GroupChatRouter, and PromptBuilder (`T1.6`, `T3.1`, `T3.2`, `T3.3`).

pub mod error;
pub mod group_chat;
pub mod policy_gate;
pub mod prompt_builder;
pub mod scheduler;
pub mod world_hub;

pub use error::{CoreError, Result};
pub use group_chat::{
    global_channel_id, parse_mentions, project_channel_id, slug_from_bot_id, GroupChatParticipant,
    GroupChatPauseBanner, GroupChatPost, GroupChatRouteOutcome, GroupChatRouter, SenderKind,
    DEFAULT_MAX_AUTONOMOUS_TURNS,
};
pub use policy_gate::{enforce_policy, AllowAllV1PolicyGate, RuleMockPolicyGate};
pub use prompt_builder::{
    PromptBuilder, PromptContext, SiblingBotInfo, PROJECT_STATE_HYGIENE_RULE,
};
pub use scheduler::{
    BackgroundSessionRequest, BoxFuture, CancellationToken, RegisteredProject, SessionExecutor,
    SessionScheduler, SessionTurnContext, SessionTurnResult, TaskCallbackEvent,
};
pub use world_hub::{WorldHub, MAX_RECENT_FLOWS, WORLD_DELTA_CHANNEL_CAPACITY};
