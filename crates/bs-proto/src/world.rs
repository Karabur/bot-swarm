//! Semantic World Graph types, live state enums, snapshots, and deltas.

use crate::ids::{BotId, ChangeReqId, NodeId, ProjectId, SessionId, SubagentId};
use crate::usage::TokenUsage;
use serde::{Deserialize, Serialize};
use std::fmt;

/// Typed execution lane for a session (`chat` | `task` | `automation`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionKind {
    /// Interactive command bridge (DM or Group Chat) running in an unblocked priority lane.
    Chat,
    /// Focused goal-driven execution spawned from chat or by the user (supports git worktrees).
    Task,
    /// Autonomous event-driven run spawned by the Trigger Bus.
    Automation,
}

impl SessionKind {
    /// Returns the canonical snake_case string representation.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Chat => "chat",
            Self::Task => "task",
            Self::Automation => "automation",
        }
    }
}

impl fmt::Display for SessionKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Lifecycle state of a session or subagent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionState {
    Queued,
    Thinking,
    Acting,
    WaitingInput,
    /// A subagent whose own work ended while one of its subagents still runs. It finishes
    /// when all its subagents have finished. Sessions never enter this state.
    WaitingSubagents,
    Completed,
    Failed,
    Cancelled,
}

impl SessionState {
    /// Returns the canonical snake_case string representation.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Thinking => "thinking",
            Self::Acting => "acting",
            Self::WaitingInput => "waiting_input",
            Self::WaitingSubagents => "waiting_subagents",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
        }
    }

    /// `true` for `Completed`, `Failed` and `Cancelled`: the session will not run again.
    pub fn is_terminal(&self) -> bool {
        matches!(self, Self::Completed | Self::Failed | Self::Cancelled)
    }
}

impl fmt::Display for SessionState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Aggregate operational state of a persistent Bot.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BotState {
    Idle,
    Working,
    NeedsInput,
    Error,
    Paused,
    PendingConfigTrust,
}

impl BotState {
    /// Returns the canonical snake_case string representation.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Working => "working",
            Self::NeedsInput => "needs_input",
            Self::Error => "error",
            Self::Paused => "paused",
            Self::PendingConfigTrust => "pending_config_trust",
        }
    }
}

impl fmt::Display for BotState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Fine-grained current activity rendered by skins (icons, animations, status chips).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActivityKind {
    #[default]
    Idle,
    Thinking,
    /// Waiting on a timed sleep, external MCP/remote call, or background operation.
    Waiting,
    Reading,
    Editing,
    RunningCli,
    Testing,
    Committing,
    Chatting,
    WaitingHuman,
}

/// Execution status of a deterministic workflow step inside a session's DAG view.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DagStepStatus {
    Pending,
    Running,
    Completed,
    Failed,
    Skipped,
}

/// Visual summary of a single workflow step within a [`WorldSession`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DagStepView {
    pub step_id: String,
    pub label: String,
    pub status: DagStepStatus,
    #[serde(default)]
    pub depends_on: Vec<String>,
    #[serde(default)]
    pub iteration: u32,
}

/// Physical or virtual host participating in the swarm.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorldNode {
    pub id: NodeId,
    pub name: String,
    pub online: bool,
    pub os: String,
    pub is_local: bool,
    #[serde(default)]
    pub last_seen_ms: Option<u64>,
}

/// Logical project anchored on a node.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorldProject {
    pub id: ProjectId,
    pub name: String,
    pub node_id: NodeId,
    #[serde(default)]
    pub anchor_path: Option<String>,
    #[serde(default)]
    pub pending_config_trust: bool,
    /// The Lucide icon of the Project (`project.settings.toml` `icon`); `None` shows its
    /// initial.
    #[serde(default)]
    pub icon: Option<String>,
}

/// Persistent Bot entity in the World Graph.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorldBot {
    pub id: BotId,
    pub node_id: NodeId,
    #[serde(default)]
    pub project_id: Option<ProjectId>,
    pub name: String,
    #[serde(default)]
    pub role: Option<String>,
    pub state: BotState,
    #[serde(default)]
    pub activity: ActivityKind,
    #[serde(default)]
    pub paused: bool,
    /// Projects this Bot is attached to (a global Bot listed in their `project.settings.toml`
    /// `bots`, or the one Project of a Project-scoped Bot). Empty from older nodes: use
    /// `project_id`.
    #[serde(default)]
    pub project_ids: Vec<ProjectId>,
    /// The swarm's coordinator (`bot.toml` `coordinator = true`): the UI lists it first.
    #[serde(default)]
    pub coordinator: bool,
}

/// Typed session entity (`chat`, `task`, or `automation`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WorldSession {
    pub id: SessionId,
    pub kind: SessionKind,
    pub node_id: NodeId,
    #[serde(default)]
    pub project_id: Option<ProjectId>,
    #[serde(default)]
    pub bot_id: Option<BotId>,
    #[serde(default)]
    pub origin_session_id: Option<SessionId>,
    pub title: String,
    pub state: SessionState,
    #[serde(default)]
    pub activity: ActivityKind,
    #[serde(default)]
    pub worktree_branch: Option<String>,
    /// Provider of the agent that runs the session: `claude`, `codex`, `agy`, or
    /// `api:<provider>` (see [`harness_provider_id`]). `None` until it is known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub harness: Option<String>,
    #[serde(default)]
    pub progress: Option<f32>,
    #[serde(default)]
    pub complexity: Option<u8>,
    #[serde(default)]
    pub dag_steps: Vec<DagStepView>,
    /// Tokens used by all turns of this session so far (`None` until the first report).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token_usage: Option<TokenUsage>,
    pub created_at_ms: u64,
    pub updated_at_ms: u64,
}

/// Ad-hoc recursive subagent spawned within an active session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorldSubagent {
    pub id: SubagentId,
    pub session_id: SessionId,
    #[serde(default)]
    pub parent_subagent_id: Option<SubagentId>,
    pub role: String,
    pub state: SessionState,
    #[serde(default)]
    pub activity: ActivityKind,
}

/// Semantic kind of interaction edge connecting two World Graph entities.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FlowKind {
    GroupMessage,
    TaskSpawned,
    TaskCallback,
    SubagentSpawned,
    WorkflowStep,
    ApprovalEvent,
    ContextAccess,
}

/// Directed causal or communication edge emitted between World Graph entities.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FlowEdge {
    pub id: String,
    pub timestamp_ms: u64,
    pub from_id: String,
    pub to_id: String,
    pub kind: FlowKind,
    pub summary: String,
}

/// Full point-in-time World Graph snapshot delivered to skins and remote clients.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct WorldSnapshot {
    pub generated_at_ms: u64,
    #[serde(default)]
    pub nodes: Vec<WorldNode>,
    #[serde(default)]
    pub projects: Vec<WorldProject>,
    #[serde(default)]
    pub bots: Vec<WorldBot>,
    #[serde(default)]
    pub sessions: Vec<WorldSession>,
    #[serde(default)]
    pub subagents: Vec<WorldSubagent>,
    #[serde(default)]
    pub recent_flows: Vec<FlowEdge>,
}

/// Discriminated union of World Graph entity payloads for upsert deltas.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "entity_kind", rename_all = "snake_case")]
pub enum WorldEntity {
    Node(WorldNode),
    Project(WorldProject),
    Bot(WorldBot),
    Session(WorldSession),
    Subagent(WorldSubagent),
}

/// Entity category tag used when removing an entity from the World Graph.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorldEntityKind {
    Node,
    Project,
    Bot,
    Session,
    Subagent,
}

/// Which stream a [`WorldDelta::SessionOutputDelta`] chunk belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionOutputChannel {
    /// User-visible assistant reply text.
    Assistant,
    /// Model reasoning / thinking text (skins may hide or collapse it).
    Thinking,
}

/// Incremental mutation event streamed to live World Graph subscribers.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum WorldDelta {
    /// A chunk of live output produced by an agent turn.
    ///
    /// Clients append `text` to the buffer for `(session_id, turn_id, channel)`. A chunk with
    /// `continuation == false` starts a new harness message (CLI adapters emit whole text
    /// blocks), so clients separate it from earlier text with a blank line. A chunk with
    /// `continuation == true` is a streamed token delta that continues the previous chunk of
    /// the same message; clients append it with no separator.
    SessionOutputDelta {
        session_id: SessionId,
        /// Unique ID of the turn within the session (one per executor call).
        turn_id: String,
        channel: SessionOutputChannel,
        text: String,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        continuation: bool,
    },
    /// A tool call started within the live agent turn.
    SessionToolStarted {
        session_id: SessionId,
        turn_id: String,
        call_id: String,
        tool_name: String,
        activity_kind: ActivityKind,
        summary: String,
        /// Full formatted input/arguments of the tool call for expanded inspection.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        detail: Option<String>,
        started_at_ms: u64,
    },
    /// A tool call finished within the live agent turn.
    SessionToolFinished {
        session_id: SessionId,
        turn_id: String,
        call_id: String,
        tool_name: String,
        is_error: bool,
        /// Tool output or error text, when available from the harness.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        output: Option<String>,
        finished_at_ms: u64,
    },
    /// The agent turn identified by `turn_id` ended.
    ///
    /// `output_text` is the authoritative final reply (or the error text when
    /// `final_state == failed`). Clients replace any streamed buffer with it.
    SessionTurnFinished {
        session_id: SessionId,
        turn_id: String,
        final_state: SessionState,
        output_text: String,
    },
    EntityUpserted {
        entity: WorldEntity,
    },
    EntityRemoved {
        entity_kind: WorldEntityKind,
        id: String,
    },
    FlowEmitted {
        flow: FlowEdge,
    },
    ApprovalRequested {
        change_req_id: ChangeReqId,
        target_package_id: String,
        rationale: String,
        #[serde(default)]
        bot_id: Option<BotId>,
        #[serde(default)]
        session_id: Option<SessionId>,
    },
    ApprovalResolved {
        change_req_id: ChangeReqId,
        approved: bool,
        #[serde(default)]
        reviewer_note: Option<String>,
    },
}

/// The provider id of a harness spec, as the UI names providers: `claude`, `codex`, `agy` or
/// `grok` for a CLI harness (with or without `cli:`), and `api:<provider>` for an
/// `api:<provider>/<model>` harness. `None` for a spec that names no known provider.
pub fn harness_provider_id(harness: &str) -> Option<String> {
    let spec = harness.trim();
    if let Some(api) = spec.strip_prefix("api:") {
        let provider = api.split('/').next().unwrap_or_default().trim();
        return (!provider.is_empty()).then(|| format!("api:{provider}"));
    }
    match spec.strip_prefix("cli:").unwrap_or(spec) {
        cli @ ("claude" | "codex" | "agy" | "grok") => Some(cli.to_owned()),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::Result;

    #[test]
    fn harness_provider_id_names_the_provider() {
        assert_eq!(harness_provider_id("claude").as_deref(), Some("claude"));
        assert_eq!(harness_provider_id("cli:codex").as_deref(), Some("codex"));
        assert_eq!(harness_provider_id(" cli:agy ").as_deref(), Some("agy"));
        assert_eq!(harness_provider_id("grok").as_deref(), Some("grok"));
        assert_eq!(harness_provider_id("cli:grok").as_deref(), Some("grok"));
        assert_eq!(
            harness_provider_id("api:anthropic/claude-sonnet-4-5").as_deref(),
            Some("api:anthropic")
        );
        assert_eq!(
            harness_provider_id("api:xai/grok-4.6").as_deref(),
            Some("api:xai")
        );
        assert_eq!(
            harness_provider_id("api:openrouter").as_deref(),
            Some("api:openrouter")
        );
        assert_eq!(harness_provider_id("api:/model"), None);
        assert_eq!(harness_provider_id("cli:gemini"), None);
        assert_eq!(harness_provider_id(""), None);
    }

    #[test]
    fn waiting_subagents_is_a_live_state() -> Result<()> {
        let state = SessionState::WaitingSubagents;
        assert_eq!(state.as_str(), "waiting_subagents");
        assert_eq!(serde_json::to_value(state)?, "waiting_subagents");
        assert_eq!(
            serde_json::from_value::<SessionState>(serde_json::json!("waiting_subagents"))?,
            state
        );
        assert!(!state.is_terminal());
        Ok(())
    }

    #[test]
    fn world_snapshot_and_deltas_json_round_trip() -> Result<()> {
        let node_id = NodeId::new("node_local_mac");
        let project_id = ProjectId::new("proj_acme_billing");
        let bot_id = BotId::new("bot_main");
        let chat_id = SessionId::new("sess_01j9x9a1b2c3d4e5f6g7h8j9k0");
        let task_id = SessionId::new("sess_01j9x9a1b2c3d4e5f6g7h8j9k1");
        let sub_id = SubagentId::new("sub_01j9x9c3d4e5f6g7h8j9k0m1n2");

        let snapshot = WorldSnapshot {
            generated_at_ms: 1_764_470_000_500,
            nodes: vec![WorldNode {
                id: node_id.clone(),
                name: "MacBook Pro".to_owned(),
                online: true,
                os: "macos".to_owned(),
                is_local: true,
                last_seen_ms: Some(1_764_470_000_500),
            }],
            projects: vec![WorldProject {
                id: project_id.clone(),
                name: "Acme Billing".to_owned(),
                node_id: node_id.clone(),
                anchor_path: Some("/Users/dev/acme".to_owned()),
                pending_config_trust: false,
                icon: None,
            }],
            bots: vec![WorldBot {
                id: bot_id.clone(),
                node_id: node_id.clone(),
                project_id: Some(project_id.clone()),
                name: "Main".to_owned(),
                role: Some("Coordinator".to_owned()),
                state: BotState::Working,
                activity: ActivityKind::Editing,
                paused: false,
                project_ids: Vec::new(),
                coordinator: false,
            }],
            sessions: vec![WorldSession {
                id: task_id.clone(),
                kind: SessionKind::Task,
                node_id,
                project_id: Some(project_id),
                bot_id: Some(bot_id.clone()),
                origin_session_id: Some(chat_id.clone()),
                title: "Implement billing tax fix".to_owned(),
                state: SessionState::Acting,
                activity: ActivityKind::Testing,
                worktree_branch: Some("bs/main/billing-tax-fix".to_owned()),
                harness: Some("claude".to_owned()),
                progress: Some(0.65),
                complexity: Some(3),
                dag_steps: vec![DagStepView {
                    step_id: "run_tests".to_owned(),
                    label: "Run unit tests".to_owned(),
                    status: DagStepStatus::Running,
                    depends_on: vec!["edit_code".to_owned()],
                    iteration: 1,
                }],
                token_usage: Some(TokenUsage {
                    input_tokens: 1200,
                    output_tokens: 340,
                    ..TokenUsage::default()
                }),
                created_at_ms: 1_764_470_000_100,
                updated_at_ms: 1_764_470_000_500,
            }],
            subagents: vec![WorldSubagent {
                id: sub_id.clone(),
                session_id: task_id.clone(),
                parent_subagent_id: None,
                role: "test-runner".to_owned(),
                state: SessionState::Acting,
                activity: ActivityKind::RunningCli,
            }],
            recent_flows: vec![FlowEdge {
                id: "flow_1".to_owned(),
                timestamp_ms: 1_764_470_000_200,
                from_id: chat_id.to_string(),
                to_id: task_id.to_string(),
                kind: FlowKind::TaskSpawned,
                summary: "Spawned billing tax fix task".to_owned(),
            }],
        };

        let snapshot_json = serde_json::to_string(&snapshot)?;
        let decoded_snapshot: WorldSnapshot = serde_json::from_str(&snapshot_json)?;
        assert_eq!(decoded_snapshot, snapshot);

        let deltas = vec![
            WorldDelta::EntityUpserted {
                entity: WorldEntity::Subagent(WorldSubagent {
                    id: sub_id.clone(),
                    session_id: task_id.clone(),
                    parent_subagent_id: None,
                    role: "test-runner".to_owned(),
                    state: SessionState::Completed,
                    activity: ActivityKind::Idle,
                }),
            },
            WorldDelta::EntityRemoved {
                entity_kind: WorldEntityKind::Subagent,
                id: sub_id.into_inner(),
            },
            WorldDelta::FlowEmitted {
                flow: FlowEdge {
                    id: "flow_2".to_owned(),
                    timestamp_ms: 1_764_470_000_900,
                    from_id: task_id.to_string(),
                    to_id: chat_id.to_string(),
                    kind: FlowKind::TaskCallback,
                    summary: "Tax fix tests passed".to_owned(),
                },
            },
            WorldDelta::ApprovalRequested {
                change_req_id: ChangeReqId::new("chg_01j9x9h7j8k9m0n1p2q3r4s5t6"),
                target_package_id: "bundled.skin-classic-dashboard".to_owned(),
                rationale: "Adjust header spacing".to_owned(),
                bot_id: Some(bot_id),
                session_id: Some(task_id),
            },
            WorldDelta::ApprovalResolved {
                change_req_id: ChangeReqId::new("chg_01j9x9h7j8k9m0n1p2q3r4s5t6"),
                approved: true,
                reviewer_note: Some("Looks good".to_owned()),
            },
            WorldDelta::SessionOutputDelta {
                session_id: chat_id.clone(),
                turn_id: "turn_1".to_owned(),
                channel: SessionOutputChannel::Assistant,
                text: "Working on it".to_owned(),
                continuation: false,
            },
            WorldDelta::SessionOutputDelta {
                session_id: chat_id.clone(),
                turn_id: "turn_1".to_owned(),
                channel: SessionOutputChannel::Assistant,
                text: " now".to_owned(),
                continuation: true,
            },
            WorldDelta::SessionTurnFinished {
                session_id: chat_id,
                turn_id: "turn_1".to_owned(),
                final_state: SessionState::Completed,
                output_text: "Done".to_owned(),
            },
        ];

        let deltas_json = serde_json::to_string(&deltas)?;
        let decoded_deltas: Vec<WorldDelta> = serde_json::from_str(&deltas_json)?;
        assert_eq!(decoded_deltas, deltas);
        Ok(())
    }
}
