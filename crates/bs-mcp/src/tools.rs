//! Canonical Core MCP tool definitions, session principal, and backend trait (`FR-U2`, `FR-S7`, `SEC-U4`).

use crate::error::{McpError, Result};
use crate::protocol::{CallToolParams, CallToolResult, McpToolDefinition};
use bs_proto::{
    BotId, NodeId, PolicyAction, PolicyCheckContext, PolicyDecision, PolicyGate, ProjectId,
    ReasoningEffort, SessionId, SessionKind, SubagentId, TriggerProvenance,
};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::HashSet;
use std::future::Future;
use std::pin::Pin;

/// Object-safe boxed future used by [`CoreMcpBackend`].
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

pub const TOOL_SWARM_ENVIRONMENT_INFO: &str = "swarm.environment_info";
pub const TOOL_SWARM_LIST_BOTS: &str = "swarm.list_bots";
pub const TOOL_PROJECT_LIST: &str = "project.list";
pub const TOOL_PROJECT_GET_SETTINGS: &str = "project.get_settings";
pub const TOOL_PROJECT_UPDATE_SETTINGS: &str = "project.update_settings";
pub const TOOL_GROUP_CHAT_READ: &str = "group_chat.read";
pub const TOOL_GROUP_CHAT_POST: &str = "group_chat.post";
pub const TOOL_GROUP_CHAT_ACK_NO_REPLY: &str = "group_chat.ack_no_reply";
pub const TOOL_SESSION_SPAWN_TASK: &str = "session.spawn_task";
pub const TOOL_SESSION_LIST: &str = "session.list";
pub const TOOL_SESSION_STEER: &str = "session.steer";
pub const TOOL_SESSION_CANCEL: &str = "session.cancel";
pub const TOOL_SUBAGENT_SPAWN: &str = "subagent.spawn";
pub const TOOL_SUBAGENT_STATUS: &str = "subagent.status";
pub const TOOL_SUBAGENT_CANCEL: &str = "subagent.cancel";
pub const TOOL_MEMORY_APPEND: &str = "memory.append";
pub const TOOL_MEMORY_SEARCH: &str = "memory.search";
pub const TOOL_CONTEXT_LIST_MOUNTS: &str = "context.list_mounts";
pub const TOOL_CONTEXT_SEARCH: &str = "context.search";
pub const TOOL_CONTEXT_READ: &str = "context.read";
pub const TOOL_CONTEXT_WRITE_PROJECT_NOTE: &str = "context.write_project_note";
pub const TOOL_WORKFLOW_DEFINE: &str = "workflow.define";
pub const TOOL_WORKFLOW_LIST: &str = "workflow.list";
pub const TOOL_WORKFLOW_RUN: &str = "workflow.run";
pub const TOOL_APP_REQUEST_CHANGE: &str = "app.request_change";
pub const TOOL_GROUP_CHAT_LIST_CHANNELS: &str = "group_chat.list_channels";
pub const TOOL_SESSION_GET: &str = "session.get";
pub const TOOL_MEMORY_DELETE: &str = "memory.delete";
pub const TOOL_CONTEXT_LIST: &str = "context.list";
pub const TOOL_CONTEXT_DELETE: &str = "context.delete";
pub const TOOL_WORKFLOW_GET: &str = "workflow.get";
pub const TOOL_WORKFLOW_DELETE: &str = "workflow.delete";
pub const TOOL_WORKFLOW_RUN_STATUS: &str = "workflow.run_status";
pub const TOOL_PACKAGE_LIST: &str = "package.list";
pub const TOOL_BOT_CREATE: &str = "bot.create";
pub const TOOL_BOT_DELEGATE_TASK: &str = "bot.delegate_task";
pub const TOOL_BROWSER_OPEN: &str = "browser.open";
pub const TOOL_BROWSER_NAVIGATE: &str = "browser.navigate";
pub const TOOL_BROWSER_SNAPSHOT: &str = "browser.snapshot";
pub const TOOL_BROWSER_SCREENSHOT: &str = "browser.screenshot";
pub const TOOL_BROWSER_ACT: &str = "browser.act";
pub const TOOL_BROWSER_TABS: &str = "browser.tabs";
pub const TOOL_BROWSER_CLOSE_TAB: &str = "browser.close_tab";
pub const TOOL_BROWSER_STOP: &str = "browser.stop";
pub const TOOL_BROWSER_UPLOAD_FILE: &str = "browser.upload_file";
pub const TOOL_BROWSER_LIST_DOWNLOADS: &str = "browser.list_downloads";
pub const TOOL_BROWSER_SAVE_DOWNLOAD: &str = "browser.save_download";
pub const TOOL_BROWSER_LIST_CREDENTIALS: &str = "browser.list_credentials";
pub const TOOL_BROWSER_FILL_CREDENTIAL: &str = "browser.fill_credential";
pub const TOOL_BROWSER_CREATE_AND_FILL_LOGIN: &str = "browser.create_and_fill_login";
pub const TOOL_BROWSER_CAPTURE_SESSION: &str = "browser.capture_session";
pub const TOOL_BROWSER_REQUEST_TAKEOVER: &str = "browser.request_takeover";
pub const TOOL_MCP_LIST_SERVERS: &str = "mcp.list_servers";
pub const TOOL_MCP_LIST_ACTIONS: &str = "mcp.list_actions";
pub const TOOL_MCP_CALL: &str = "mcp.call";
pub const TOOL_MCP_CREATE_SERVER: &str = "mcp.create_server";
pub const TOOL_MCP_UPDATE_SERVER: &str = "mcp.update_server";
pub const TOOL_MCP_SET_ENABLED: &str = "mcp.set_enabled";
pub const TOOL_MCP_DELETE_SERVER: &str = "mcp.delete_server";
pub const TOOL_MCP_AUTHORIZE: &str = "mcp.authorize";
pub const TOOL_MCP_REVOKE_AUTH: &str = "mcp.revoke_auth";
pub const TOOL_MCP_REQUEST_STATUS: &str = "mcp.request_status";

/// Exhaustive list of the canonical Core MCP tool names (`FR-U2`, `FR-S7`, `Plan 13`). Plugins
/// cannot register a tool with one of these names.
pub const CANONICAL_CORE_TOOL_NAMES: &[&str] = &[
    TOOL_SWARM_ENVIRONMENT_INFO,
    TOOL_SWARM_LIST_BOTS,
    TOOL_PROJECT_LIST,
    TOOL_PROJECT_GET_SETTINGS,
    TOOL_PROJECT_UPDATE_SETTINGS,
    TOOL_GROUP_CHAT_READ,
    TOOL_GROUP_CHAT_POST,
    TOOL_GROUP_CHAT_ACK_NO_REPLY,
    TOOL_SESSION_SPAWN_TASK,
    TOOL_SESSION_LIST,
    TOOL_SESSION_STEER,
    TOOL_SESSION_CANCEL,
    TOOL_SUBAGENT_SPAWN,
    TOOL_SUBAGENT_STATUS,
    TOOL_SUBAGENT_CANCEL,
    TOOL_MEMORY_APPEND,
    TOOL_MEMORY_SEARCH,
    TOOL_CONTEXT_LIST_MOUNTS,
    TOOL_CONTEXT_SEARCH,
    TOOL_CONTEXT_READ,
    TOOL_CONTEXT_WRITE_PROJECT_NOTE,
    TOOL_WORKFLOW_DEFINE,
    TOOL_WORKFLOW_LIST,
    TOOL_WORKFLOW_RUN,
    TOOL_APP_REQUEST_CHANGE,
    TOOL_GROUP_CHAT_LIST_CHANNELS,
    TOOL_SESSION_GET,
    TOOL_MEMORY_DELETE,
    TOOL_CONTEXT_LIST,
    TOOL_CONTEXT_DELETE,
    TOOL_WORKFLOW_GET,
    TOOL_WORKFLOW_DELETE,
    TOOL_WORKFLOW_RUN_STATUS,
    TOOL_PACKAGE_LIST,
    TOOL_BOT_CREATE,
    TOOL_BOT_DELEGATE_TASK,
    TOOL_BROWSER_OPEN,
    TOOL_BROWSER_NAVIGATE,
    TOOL_BROWSER_SNAPSHOT,
    TOOL_BROWSER_SCREENSHOT,
    TOOL_BROWSER_ACT,
    TOOL_BROWSER_TABS,
    TOOL_BROWSER_CLOSE_TAB,
    TOOL_BROWSER_STOP,
    TOOL_BROWSER_UPLOAD_FILE,
    TOOL_BROWSER_LIST_DOWNLOADS,
    TOOL_BROWSER_SAVE_DOWNLOAD,
    TOOL_BROWSER_LIST_CREDENTIALS,
    TOOL_BROWSER_FILL_CREDENTIAL,
    TOOL_BROWSER_CREATE_AND_FILL_LOGIN,
    TOOL_BROWSER_CAPTURE_SESSION,
    TOOL_BROWSER_REQUEST_TAKEOVER,
    TOOL_MCP_LIST_SERVERS,
    TOOL_MCP_LIST_ACTIONS,
    TOOL_MCP_CALL,
    TOOL_MCP_CREATE_SERVER,
    TOOL_MCP_UPDATE_SERVER,
    TOOL_MCP_SET_ENABLED,
    TOOL_MCP_DELETE_SERVER,
    TOOL_MCP_AUTHORIZE,
    TOOL_MCP_REVOKE_AUTH,
    TOOL_MCP_REQUEST_STATUS,
];

/// Authenticated session principal bound to each `BS_MCP_TOKEN`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpSessionPrincipal {
    pub node_id: NodeId,
    #[serde(default)]
    pub project_id: Option<ProjectId>,
    #[serde(default)]
    pub bot_id: Option<BotId>,
    pub session_id: SessionId,
    pub session_kind: SessionKind,
    pub trigger_provenance: TriggerProvenance,
    /// Set when the caller is an ad-hoc subagent of the session (`T3.5`). Subagent spawns from
    /// such a caller nest under it, so the depth limit cannot be bypassed by the caller.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subagent_id: Option<SubagentId>,
    /// The session's Bot is the swarm's coordinator (`bot.toml` `coordinator = true`). Core
    /// sets it from the Bot's trusted manifest when the turn starts.
    #[serde(default)]
    pub coordinator: bool,
}

impl McpSessionPrincipal {
    /// Converts this session principal into a [`PolicyCheckContext`] for `PolicyGate` checks.
    pub fn to_policy_context(&self) -> PolicyCheckContext {
        PolicyCheckContext {
            node_id: self.node_id.clone(),
            project_id: self.project_id.clone(),
            bot_id: self.bot_id.clone(),
            session_id: Some(self.session_id.clone()),
            session_kind: Some(self.session_kind),
            trigger_provenance: Some(self.trigger_provenance.clone()),
        }
    }

    /// Returns `true` only when `session.spawn_task` is allowed (`Chat` session bound to a `BotId`).
    pub fn can_spawn_task(&self) -> bool {
        self.session_kind == SessionKind::Chat && self.bot_id.is_some()
    }

    /// Returns `true` only when `bot.create` is allowed: the session is bound to a `BotId`.
    pub fn can_create_bot(&self) -> bool {
        self.bot_id.is_some()
    }

    /// Returns `true` only when `bot.delegate_task` is allowed: a `chat` session of the
    /// coordinator Bot (the tasks report back to that chat).
    pub fn can_delegate_task(&self) -> bool {
        self.coordinator && self.can_spawn_task()
    }

    /// Returns `true` only when coordinator-level MCP server management tools
    /// (`mcp.update_server`, `mcp.set_enabled`, `mcp.delete_server`, `mcp.revoke_auth`) are
    /// allowed: a session bound to the coordinator Bot (Crewmate). Every change still requires
    /// user approval, and Bot Swarm's own Core MCP server is always restricted.
    pub fn can_manage_mcp_servers(&self) -> bool {
        self.coordinator && self.bot_id.is_some()
    }

    /// Returns `true` when `project.update_settings` (non-security display settings: `name` and
    /// `icon`) is allowed: a session of the coordinator Bot (any Project on the node) or a Bot
    /// session inside a Project (its own current Project only).
    pub fn can_update_project_settings(&self) -> bool {
        self.bot_id.is_some() && (self.coordinator || self.project_id.is_some())
    }
}

/// Tri-state patch field for optional nullable properties (e.g. `icon` in
/// `project.update_settings`): omitted leaves the value unchanged, `null` clears it, and a
/// value sets it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum OptionalPatch<T> {
    #[default]
    Unchanged,
    Set(Option<T>),
}

impl<T> OptionalPatch<T> {
    pub fn is_unchanged(&self) -> bool {
        matches!(self, Self::Unchanged)
    }
}

impl<T: Serialize> Serialize for OptionalPatch<T> {
    fn serialize<S>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        match self {
            Self::Unchanged => serializer.serialize_none(),
            Self::Set(val) => val.serialize(serializer),
        }
    }
}

fn deserialize_optional_patch<'de, D, T>(
    deserializer: D,
) -> std::result::Result<OptionalPatch<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::<T>::deserialize(deserializer).map(OptionalPatch::Set)
}

/// Parameters for `project.list`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProjectListParams {}

/// Parameters for `project.get_settings`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProjectGetSettingsParams {
    /// Target Project ID. Optional inside a Project session (defaults to the current Project);
    /// required when outside any Project.
    #[serde(default)]
    pub project_id: Option<ProjectId>,
}

/// Parameters for `project.update_settings`.
///
/// Only non-security display settings (`name` and `icon`) may be changed here; `bots`,
/// `[[context]]` mounts, trust state, and sandbox/network security settings affect security
/// boundaries and are rejected.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProjectUpdateSettingsParams {
    /// Target Project ID. Optional inside a Project session (defaults to the current Project);
    /// required when outside any Project.
    #[serde(default)]
    pub project_id: Option<ProjectId>,
    /// New human-readable display name (title) of the Project.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// New Lucide icon name (kebab-case), or `null` / `""` to clear the icon and show letters.
    #[serde(
        default,
        skip_serializing_if = "OptionalPatch::is_unchanged",
        deserialize_with = "deserialize_optional_patch"
    )]
    pub icon: OptionalPatch<String>,
}

/// Parameters for `swarm.list_bots`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListBotsParams {
    #[serde(default)]
    pub project_id: Option<ProjectId>,
}

/// Parameters for `group_chat.read`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GroupChatReadParams {
    pub channel_id: String,
    #[serde(default)]
    pub limit: Option<u32>,
    #[serde(default)]
    pub after_hlc: Option<String>,
}

/// Parameters for `group_chat.post`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GroupChatPostParams {
    pub channel_id: String,
    pub body: String,
    /// Message this post answers (a `message_id` from `group_chat.read` in the same channel).
    #[serde(default)]
    pub reply_to_msg_id: Option<String>,
}

/// Parameters for `group_chat.list_channels`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GroupChatListChannelsParams {}

/// Parameters for `session.get`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionGetParams {
    pub session_id: SessionId,
}

/// Parameters for `memory.delete`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryDeleteParams {
    /// File name of the entry, as `memory.append` and `memory.search` return it.
    pub entry: String,
}

/// Parameters for `context.list`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextListParams {
    /// Folder to list: a path relative to the mount, or an item URI. Empty lists the root.
    #[serde(default)]
    pub path: Option<String>,
    #[serde(default)]
    pub mount_id: Option<String>,
}

/// Parameters for `context.delete`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextDeleteParams {
    /// Path of the note relative to the Project's shared notes folder (as for
    /// `context.write_project_note`), or its `local://project_context/...` URI.
    pub relative_path: String,
}

/// Parameters for `workflow.get`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkflowGetParams {
    pub workflow_id: String,
}

/// Parameters for `workflow.delete`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkflowDeleteParams {
    pub workflow_id: String,
}

/// Parameters for `workflow.run_status`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkflowRunStatusParams {
    /// The run's task session (`task_session_id` from `workflow.run`).
    #[serde(default)]
    pub session_id: Option<SessionId>,
    /// The run itself (`workflow_run_id` from `workflow.run`).
    #[serde(default)]
    pub run_id: Option<String>,
}

/// Parameters for `package.list`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PackageListParams {}

/// Parameters for `group_chat.ack_no_reply`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GroupChatAckParams {
    pub channel_id: String,
    pub message_id: String,
    #[serde(default)]
    pub emoji: Option<String>,
}

/// Parameters for `session.spawn_task` (`Chat` -> `Task` on same `BotId`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpawnTaskParams {
    pub title: String,
    pub distilled_brief: String,
    #[serde(default)]
    pub context_refs: Vec<String>,
    #[serde(default)]
    pub isolate_worktree: bool,
    #[serde(default)]
    pub workflow_id: Option<String>,
}

/// Parameters for `bot.create`. Core derives the rest of the new Bot's `bot.toml` from the
/// calling Bot, so the new Bot never has more than its creator (see `bs_core::bot_creation`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BotCreateParams {
    /// Display name. The Bot ID (`bot_<slug>`) is made from it.
    pub name: String,
    #[serde(default)]
    pub role: Option<String>,
    /// Persona (`SOUL.md`).
    #[serde(default)]
    pub soul_md: Option<String>,
    /// Operating instructions (`AGENTS.md`).
    #[serde(default)]
    pub agents_md: Option<String>,
    /// Projects to attach the new Bot to. Each must be a Project the caller works in. Empty:
    /// the caller's current Project.
    #[serde(default)]
    pub project_ids: Vec<ProjectId>,
    /// Vault secrets the new Bot may lease: a subset of the caller's `allowed_secrets`.
    #[serde(default)]
    pub allowed_secrets: Vec<String>,
    /// Background session cap, at most the caller's. Default: the caller's.
    #[serde(default)]
    pub max_concurrent_sessions: Option<usize>,
    /// Model of the (inherited) harness. Default: the caller's.
    #[serde(default)]
    pub model: Option<String>,
    /// Reasoning effort. Default: the caller's.
    #[serde(default)]
    pub effort: Option<ReasoningEffort>,
}

/// Parameters for `bot.delegate_task`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BotDelegateTaskParams {
    /// The Bot that runs the task.
    pub bot_id: BotId,
    /// The Project the task runs in: one the Bot is attached to. Empty: no Project (the
    /// default working folder).
    #[serde(default)]
    pub project_id: Option<ProjectId>,
    pub title: String,
    /// Everything the Bot needs to know: it does not see your chat.
    pub brief: String,
    #[serde(default)]
    pub isolate_worktree: bool,
}

/// Parameters for `session.list`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionListParams {
    #[serde(default)]
    pub bot_id: Option<BotId>,
    #[serde(default)]
    pub project_id: Option<ProjectId>,
    #[serde(default)]
    pub kind: Option<SessionKind>,
    #[serde(default)]
    pub include_finished: bool,
}

/// Parameters for `session.steer`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionSteerParams {
    pub session_id: SessionId,
    pub instruction: String,
}

/// Parameters for `session.cancel`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionCancelParams {
    pub session_id: SessionId,
    #[serde(default)]
    pub reason: Option<String>,
}

/// Parameters for `subagent.spawn`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubagentSpawnParams {
    pub role: String,
    pub prompt: String,
    #[serde(default)]
    pub parent_subagent_id: Option<SubagentId>,
    /// Wait for the subagent to finish and return its output (default `true`). With `false`
    /// the call returns at once; read the result later with `subagent.status`.
    #[serde(default)]
    pub wait: Option<bool>,
}

/// Parameters for `subagent.status`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubagentStatusParams {
    #[serde(default)]
    pub subagent_id: Option<SubagentId>,
}

/// Parameters for `subagent.cancel`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubagentCancelParams {
    pub subagent_id: SubagentId,
    #[serde(default)]
    pub reason: Option<String>,
}

/// Parameters for `memory.append`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryAppendParams {
    pub content: String,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub importance: Option<u8>,
}

/// Parameters for `memory.search`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemorySearchParams {
    pub query: String,
    #[serde(default)]
    pub limit: Option<u32>,
}

/// Parameters for `context.list_mounts`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextListMountsParams {
    #[serde(default)]
    pub project_id: Option<ProjectId>,
}

/// Parameters for `context.search`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextSearchParams {
    pub query: String,
    #[serde(default)]
    pub mount_id: Option<String>,
    #[serde(default)]
    pub limit: Option<u32>,
}

/// Parameters for `context.read`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextReadParams {
    pub path: String,
    #[serde(default)]
    pub mount_id: Option<String>,
    #[serde(default)]
    pub start_line: Option<u32>,
    #[serde(default)]
    pub end_line: Option<u32>,
}

/// Parameters for `context.write_project_note`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WriteProjectNoteParams {
    pub relative_path: String,
    pub content: String,
    #[serde(default)]
    pub append: bool,
}

/// Parameters for `workflow.define`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkflowDefineParams {
    pub id: String,
    pub spec_yaml_or_toml: String,
    #[serde(default)]
    pub scope: Option<String>,
}

/// Parameters for `workflow.list`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkflowListParams {
    #[serde(default)]
    pub project_id: Option<ProjectId>,
}

/// Parameters for `workflow.run`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WorkflowRunParams {
    pub workflow_id: String,
    #[serde(default)]
    pub inputs: serde_json::Value,
    #[serde(default)]
    pub isolate_worktree: bool,
}

/// Parameters for `app.request_change` (`SEC-U1`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AppRequestChangeParams {
    pub target_package_id: String,
    pub unified_diff_or_files: serde_json::Value,
    pub rationale: String,
}

/// Object-safe async backend implementing the 22 canonical Core MCP tools plus
/// dynamic plugin tool hooks (`T5.2`).
pub trait CoreMcpBackend: Send + Sync {
    /// Returns node, project, and active session environment metadata.
    fn environment_info<'a>(
        &'a self,
        principal: &'a McpSessionPrincipal,
    ) -> BoxFuture<'a, Result<CallToolResult>>;

    /// Lists persistent Bots visible in the caller's project or global scope.
    fn list_bots<'a>(
        &'a self,
        principal: &'a McpSessionPrincipal,
        params: ListBotsParams,
    ) -> BoxFuture<'a, Result<CallToolResult>>;

    /// Reads recent Group Chat messages from a channel.
    fn group_chat_read<'a>(
        &'a self,
        principal: &'a McpSessionPrincipal,
        params: GroupChatReadParams,
    ) -> BoxFuture<'a, Result<CallToolResult>>;

    /// Posts a message to a Group Chat channel.
    fn group_chat_post<'a>(
        &'a self,
        principal: &'a McpSessionPrincipal,
        params: GroupChatPostParams,
    ) -> BoxFuture<'a, Result<CallToolResult>>;

    /// Acknowledges a Group Chat message without triggering another bot reply turn.
    fn group_chat_ack_no_reply<'a>(
        &'a self,
        principal: &'a McpSessionPrincipal,
        params: GroupChatAckParams,
    ) -> BoxFuture<'a, Result<CallToolResult>>;

    /// Spawns a focused `Task` session on the caller's own `BotId` (`Chat`-only).
    fn session_spawn_task<'a>(
        &'a self,
        principal: &'a McpSessionPrincipal,
        params: SpawnTaskParams,
    ) -> BoxFuture<'a, Result<CallToolResult>>;

    /// Lists sessions visible to the caller.
    fn session_list<'a>(
        &'a self,
        principal: &'a McpSessionPrincipal,
        params: SessionListParams,
    ) -> BoxFuture<'a, Result<CallToolResult>>;

    /// Sends a live steering instruction to an active session.
    fn session_steer<'a>(
        &'a self,
        principal: &'a McpSessionPrincipal,
        params: SessionSteerParams,
    ) -> BoxFuture<'a, Result<CallToolResult>>;

    /// Cancels a running or queued session.
    fn session_cancel<'a>(
        &'a self,
        principal: &'a McpSessionPrincipal,
        params: SessionCancelParams,
    ) -> BoxFuture<'a, Result<CallToolResult>>;

    /// Spawns an ephemeral recursive subagent within the active session.
    fn subagent_spawn<'a>(
        &'a self,
        principal: &'a McpSessionPrincipal,
        params: SubagentSpawnParams,
    ) -> BoxFuture<'a, Result<CallToolResult>>;

    /// Queries the status of one or all subagents in the active session.
    fn subagent_status<'a>(
        &'a self,
        principal: &'a McpSessionPrincipal,
        params: SubagentStatusParams,
    ) -> BoxFuture<'a, Result<CallToolResult>>;

    /// Cancels an active subagent and its descendants.
    fn subagent_cancel<'a>(
        &'a self,
        principal: &'a McpSessionPrincipal,
        params: SubagentCancelParams,
    ) -> BoxFuture<'a, Result<CallToolResult>>;

    /// Appends a durable entry to the Bot's private memory store.
    fn memory_append<'a>(
        &'a self,
        principal: &'a McpSessionPrincipal,
        params: MemoryAppendParams,
    ) -> BoxFuture<'a, Result<CallToolResult>>;

    /// Searches the Bot's private memory store.
    fn memory_search<'a>(
        &'a self,
        principal: &'a McpSessionPrincipal,
        params: MemorySearchParams,
    ) -> BoxFuture<'a, Result<CallToolResult>>;

    /// Lists Project Context mounts configured for the project.
    fn context_list_mounts<'a>(
        &'a self,
        principal: &'a McpSessionPrincipal,
        params: ContextListMountsParams,
    ) -> BoxFuture<'a, Result<CallToolResult>>;

    /// Searches across mounted Project Context sources.
    fn context_search<'a>(
        &'a self,
        principal: &'a McpSessionPrincipal,
        params: ContextSearchParams,
    ) -> BoxFuture<'a, Result<CallToolResult>>;

    /// Reads content from a Project Context mount or file.
    fn context_read<'a>(
        &'a self,
        principal: &'a McpSessionPrincipal,
        params: ContextReadParams,
    ) -> BoxFuture<'a, Result<CallToolResult>>;

    /// Writes or appends a shared note inside Project Context (`.bot-swarm/context/`).
    fn context_write_project_note<'a>(
        &'a self,
        principal: &'a McpSessionPrincipal,
        params: WriteProjectNoteParams,
    ) -> BoxFuture<'a, Result<CallToolResult>>;

    /// Defines or updates a deterministic workflow specification.
    fn workflow_define<'a>(
        &'a self,
        principal: &'a McpSessionPrincipal,
        params: WorkflowDefineParams,
    ) -> BoxFuture<'a, Result<CallToolResult>>;

    /// Lists available deterministic workflows.
    fn workflow_list<'a>(
        &'a self,
        principal: &'a McpSessionPrincipal,
        params: WorkflowListParams,
    ) -> BoxFuture<'a, Result<CallToolResult>>;

    /// Launches a deterministic workflow execution as a `Task` session.
    fn workflow_run<'a>(
        &'a self,
        principal: &'a McpSessionPrincipal,
        params: WorkflowRunParams,
    ) -> BoxFuture<'a, Result<CallToolResult>>;

    /// Submits a deterministic `ChangeRequest` for human approval (`SEC-U1`).
    fn app_request_change<'a>(
        &'a self,
        principal: &'a McpSessionPrincipal,
        params: AppRequestChangeParams,
    ) -> BoxFuture<'a, Result<CallToolResult>>;

    /// Lists the Group Chat channels the caller is a member of.
    fn group_chat_list_channels<'a>(
        &'a self,
        _principal: &'a McpSessionPrincipal,
        _params: GroupChatListChannelsParams,
    ) -> BoxFuture<'a, Result<CallToolResult>> {
        not_supported(TOOL_GROUP_CHAT_LIST_CHANNELS)
    }

    /// Reads the state and final output of a session of the caller's own Bot.
    fn session_get<'a>(
        &'a self,
        _principal: &'a McpSessionPrincipal,
        _params: SessionGetParams,
    ) -> BoxFuture<'a, Result<CallToolResult>> {
        not_supported(TOOL_SESSION_GET)
    }

    /// Deletes one entry of the caller's own Bot memory.
    fn memory_delete<'a>(
        &'a self,
        _principal: &'a McpSessionPrincipal,
        _params: MemoryDeleteParams,
    ) -> BoxFuture<'a, Result<CallToolResult>> {
        not_supported(TOOL_MEMORY_DELETE)
    }

    /// Lists a folder of a Project Context mount.
    fn context_list<'a>(
        &'a self,
        _principal: &'a McpSessionPrincipal,
        _params: ContextListParams,
    ) -> BoxFuture<'a, Result<CallToolResult>> {
        not_supported(TOOL_CONTEXT_LIST)
    }

    /// Deletes a shared note from Project Context (`.bot-swarm/context/`).
    fn context_delete<'a>(
        &'a self,
        _principal: &'a McpSessionPrincipal,
        _params: ContextDeleteParams,
    ) -> BoxFuture<'a, Result<CallToolResult>> {
        not_supported(TOOL_CONTEXT_DELETE)
    }

    /// Returns the definition source of a workflow visible to the caller.
    fn workflow_get<'a>(
        &'a self,
        _principal: &'a McpSessionPrincipal,
        _params: WorkflowGetParams,
    ) -> BoxFuture<'a, Result<CallToolResult>> {
        not_supported(TOOL_WORKFLOW_GET)
    }

    /// Deletes a workflow definition of the caller's Project.
    fn workflow_delete<'a>(
        &'a self,
        _principal: &'a McpSessionPrincipal,
        _params: WorkflowDeleteParams,
    ) -> BoxFuture<'a, Result<CallToolResult>> {
        not_supported(TOOL_WORKFLOW_DELETE)
    }

    /// Returns the per-step progress of a workflow run of the caller's own Bot.
    fn workflow_run_status<'a>(
        &'a self,
        _principal: &'a McpSessionPrincipal,
        _params: WorkflowRunStatusParams,
    ) -> BoxFuture<'a, Result<CallToolResult>> {
        not_supported(TOOL_WORKFLOW_RUN_STATUS)
    }

    /// Creates a Bot with at most the caller's privileges, in the caller's Projects.
    fn bot_create<'a>(
        &'a self,
        _principal: &'a McpSessionPrincipal,
        _params: BotCreateParams,
    ) -> BoxFuture<'a, Result<CallToolResult>> {
        not_supported(TOOL_BOT_CREATE)
    }

    /// Starts a `task` session on another Bot for the coordinator; its callback goes to the
    /// coordinator's chat.
    fn bot_delegate_task<'a>(
        &'a self,
        _principal: &'a McpSessionPrincipal,
        _params: BotDelegateTaskParams,
    ) -> BoxFuture<'a, Result<CallToolResult>> {
        not_supported(TOOL_BOT_DELEGATE_TASK)
    }

    /// Lists Projects visible to the caller (every Project on the node for the coordinator;
    /// the caller's own Project(s) for regular Bots).
    fn project_list<'a>(
        &'a self,
        _principal: &'a McpSessionPrincipal,
        _params: ProjectListParams,
    ) -> BoxFuture<'a, Result<CallToolResult>> {
        not_supported(TOOL_PROJECT_LIST)
    }

    /// Reads non-security settings (`name`, `icon`) and read-only metadata (`bots`,
    /// `pending_config_trust`) of a Project visible to the caller.
    fn project_get_settings<'a>(
        &'a self,
        _principal: &'a McpSessionPrincipal,
        _params: ProjectGetSettingsParams,
    ) -> BoxFuture<'a, Result<CallToolResult>> {
        not_supported(TOOL_PROJECT_GET_SETTINGS)
    }

    /// Updates non-security settings (`name`, `icon`) of a Project (`project.settings.toml`).
    fn project_update_settings<'a>(
        &'a self,
        _principal: &'a McpSessionPrincipal,
        _params: ProjectUpdateSettingsParams,
    ) -> BoxFuture<'a, Result<CallToolResult>> {
        not_supported(TOOL_PROJECT_UPDATE_SETTINGS)
    }

    /// Lists the installed packages (targets of `app.request_change`).
    fn package_list<'a>(
        &'a self,
        _principal: &'a McpSessionPrincipal,
        _params: PackageListParams,
    ) -> BoxFuture<'a, Result<CallToolResult>> {
        not_supported(TOOL_PACKAGE_LIST)
    }

    /// Executes a Core-brokered `browser.*` tool against the OS-sandboxed browser (`Plan 13`).
    fn browser_tool<'a>(
        &'a self,
        _principal: &'a McpSessionPrincipal,
        tool_name: &'a str,
        _arguments: serde_json::Value,
    ) -> BoxFuture<'a, Result<CallToolResult>> {
        let name = tool_name.to_owned();
        Box::pin(async move {
            Ok(CallToolResult::error(format!(
                "`{name}` is not available on this node"
            )))
        })
    }

    /// Executes a Core-brokered `mcp.*` tool against Bot Swarm's managed external MCP servers.
    fn mcp_tool<'a>(
        &'a self,
        _principal: &'a McpSessionPrincipal,
        tool_name: &'a str,
        _arguments: serde_json::Value,
    ) -> BoxFuture<'a, Result<CallToolResult>> {
        let name = tool_name.to_owned();
        Box::pin(async move {
            Ok(CallToolResult::error(format!(
                "`{name}` is not available on this node"
            )))
        })
    }

    /// Dynamic plugin tools hook merged into `tools/list` (`T5.2`).
    fn extra_tools(&self) -> Vec<McpToolDefinition> {
        Vec::new()
    }

    /// Dynamic tools that `principal` may see and call (`T5.2`). Plugin tools are limited to
    /// the sessions their manifest allows. Defaults to [`CoreMcpBackend::extra_tools`].
    fn extra_tools_for(&self, _principal: &McpSessionPrincipal) -> Vec<McpToolDefinition> {
        self.extra_tools()
    }

    /// Dispatches a dynamic plugin tool registered via [`CoreMcpBackend::extra_tools`] (`T5.2`).
    fn call_extra_tool<'a>(
        &'a self,
        _principal: &'a McpSessionPrincipal,
        name: &'a str,
        _arguments: serde_json::Value,
    ) -> BoxFuture<'a, Result<CallToolResult>> {
        Box::pin(async move { Err(McpError::MethodNotFound(format!("unknown tool `{name}`"))) })
    }
}

/// Default answer of a [`CoreMcpBackend`] method that a backend does not implement.
fn not_supported<'a>(tool: &'static str) -> BoxFuture<'a, Result<CallToolResult>> {
    Box::pin(async move {
        Ok(CallToolResult::error(format!(
            "`{tool}` is not available on this node"
        )))
    })
}

/// Returns `true` if `name` is in Core's reserved `bot.*`, `browser.*`, `mcp.*`, or `project.*`
/// namespace (`FR-U2`, `Plan 13`). Only Core's own tools live there: a plugin or backend extra
/// tool with such a name is never listed or called.
pub fn is_reserved_tool_name(name: &str) -> bool {
    name.starts_with("bot.")
        || name.starts_with("browser.")
        || name.starts_with("mcp.")
        || name.starts_with("project.")
}

/// How a channel id may be written (`group_chat.*`).
const CHANNEL_ID_DOC: &str = "`proj:<project_id>:<topic>` or `global:<topic>`. A short topic \
    such as `general` means that topic in your Project (`proj:<your project>:general`), or \
    `global:<topic>` for a session outside any Project. `workspace`, `group` or an empty id \
    mean your Project's default channel, the one people see in the app. See \
    `group_chat.list_channels`.";

/// `workflow.define` description: the spec schema, derived from `bs_plugins::WorkflowSpec`.
const WORKFLOW_DEFINE_DOC: &str = "Define or update a deterministic workflow of your Project \
    (written to `<project>/.bot-swarm/workflows/<id>.yaml|toml`). The format (YAML or TOML) is \
    detected from the text; when it does not parse, the error of each parser is returned.\n\
    Top level: `id` (equals the `id` argument; no `/`, `\\` or `..`), `name`, optional \
    `description`, `inputs` (list of launch fields: `name`, `label`, `kind` = prompt | text | \
    number | boolean | select (with `options`) | file_list | context_items | project | bot, \
    optional `required`, `default`, `description`), `max_loop_iterations` (1-25, default 5), \
    `run_timeout_sec` (default 14400), and `steps` (a non-empty list).\n\
    Every step has `type` and an `id` that is unique in the workflow. Step types:\n\
    - `agent_prompt`: `title`, `prompt_template`, optional `output_var`, `harness_or_bot` (empty = \
    this Bot's harness, or a harness such as `cli:claude`; another Bot is refused), `idempotent`, \
    `timeout_sec` (default 1800). Runs one agent turn as this Bot; the final answer is stored in \
    `output_var`.\n\
    - `exec`: `title`, `program`, optional `args` (list), `output_var` (gets stdout), \
    `allow_nonzero`, `idempotent`, `timeout_sec` (default 600). Runs in the sandbox, without \
    network.\n\
    - `git_commit`: `title`, `message_template`, optional `add_all_tracked`, `timeout_sec` \
    (default 120).\n\
    - `condition`: `expr`, optional `then_steps`, `else_steps`, `title`.\n\
    - `loop`: `until_expr`, `body` (non-empty), optional `max_iterations` (default 5, at most the \
    workflow's `max_loop_iterations`), `step_timeout_sec` (default 300), `title`. Loops nest at \
    most 3 deep and run at most 100 body passes per run.\n\
    - `human_approval`: `prompt_template`, optional `title`. The run waits until the user \
    approves; a denial fails the run.\n\
    Conditions are objects with `op`: `equals` / `not_equals` (`left`, `right`), `contains` \
    (`haystack`, `needle`), `exit_code_zero` (`step_id`), `and` / `or` (`conditions`), `not` \
    (`condition`). `left` and `haystack` are value paths such as `steps.test.exit_code`.\n\
    Templates (`prompt_template`, `message_template`, `needle`) replace `{{inputs.<name>}}`, \
    `{{vars.<output_var>}}` and `{{steps.<step_id>.exit_code|stdout|stderr|status|iteration|\
    output}}`; a missing value becomes empty text.";

fn tool_def(name: &str, description: &str, input_schema: serde_json::Value) -> McpToolDefinition {
    McpToolDefinition {
        name: name.to_owned(),
        description: description.to_owned(),
        input_schema,
    }
}

/// Builds the canonical Core MCP tool definitions visible to `principal`.
///
/// `session.spawn_task` is included **only** when `principal.can_spawn_task()`
/// (`SessionKind::Chat` and `bot_id.is_some()`), `bot.create` only for a session of a Bot, and
/// `bot.delegate_task` only for a chat of the coordinator Bot (`FR-U2`).
pub fn canonical_tool_definitions(principal: &McpSessionPrincipal) -> Vec<McpToolDefinition> {
    let mut tools = vec![
        tool_def(
            TOOL_SWARM_ENVIRONMENT_INFO,
            "Return current node, project, bot, and session environment metadata. \
             `default_channel_id` is the Project's group chat channel that people see in the \
             app (`proj:<project_id>:workspace`).",
            json!({
                "type": "object",
                "properties": {},
                "additionalProperties": false
            }),
        ),
        tool_def(
            TOOL_SWARM_LIST_BOTS,
            "List existing Bots and their handles/roles in the active Project or Global scope. \
             For the coordinator: every Bot of the node, with its Projects and its running \
             sessions.",
            json!({
                "type": "object",
                "properties": {
                    "project_id": { "type": "string", "description": "Optional ProjectId filter." }
                }
            }),
        ),
        tool_def(
            TOOL_PROJECT_LIST,
            "List Projects visible to this session, with each Project's `project_id`, `name` \
             (title), `icon` (Lucide icon name or null), attached `bots`, and \
             `pending_config_trust`. For the coordinator (Crewmate): every Project on this node. \
             For other sessions: only the current Project (or, outside a Project, trusted Projects \
             the Bot is attached to).",
            json!({
                "type": "object",
                "properties": {},
                "additionalProperties": false
            }),
        ),
        tool_def(
            TOOL_PROJECT_GET_SETTINGS,
            "Read a Project's non-security settings (`name` title and `icon` Lucide icon name) \
             along with read-only metadata (`project_id`, attached `bots`, `pending_config_trust`). \
             The coordinator (Crewmate) may read any Project on this node; other sessions may read \
             only their own Project. Omit `project_id` inside a Project session to read the \
             current Project.",
            json!({
                "type": "object",
                "properties": {
                    "project_id": { "type": "string", "description": "Target Project ID (see `project.list`). Optional inside a Project session; required outside a Project." }
                },
                "additionalProperties": false
            }),
        ),
        tool_def(
            TOOL_GROUP_CHAT_READ,
            "Read messages from a Group Chat channel. Without `after_hlc`, returns the newest \
             `limit` messages. With `after_hlc`, returns the oldest `limit` messages after it; \
             pass the returned `next_hlc` as `after_hlc` to read the next page while \
             `has_more` is true.",
            json!({
                "type": "object",
                "properties": {
                    "channel_id": { "type": "string", "description": CHANNEL_ID_DOC },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 200 },
                    "after_hlc": { "type": "string", "description": "Cursor: an `hlc` or `next_hlc` from an earlier read." }
                },
                "required": ["channel_id"]
            }),
        ),
        tool_def(
            TOOL_GROUP_CHAT_POST,
            "Post a message to a Group Chat channel (supports @bot_slug mentions). Messages \
             are signed for federation, so they cannot be edited or deleted later.",
            json!({
                "type": "object",
                "properties": {
                    "channel_id": { "type": "string", "description": CHANNEL_ID_DOC },
                    "body": { "type": "string" },
                    "reply_to_msg_id": { "type": "string", "description": "Optional: the `message_id` (from `group_chat.read`) of a message in the same channel that this post answers." }
                },
                "required": ["channel_id", "body"]
            }),
        ),
        tool_def(
            TOOL_GROUP_CHAT_LIST_CHANNELS,
            "List the Group Chat channels you can read and post to: your Project's default \
             channel (the one people see in the app), other channels of your Project that have \
             messages, and global channels with messages when you are a member of them.",
            json!({
                "type": "object",
                "properties": {},
                "additionalProperties": false
            }),
        ),
        tool_def(
            TOOL_GROUP_CHAT_ACK_NO_REPLY,
            "Acknowledge a Group Chat message without triggering another reply turn.",
            json!({
                "type": "object",
                "properties": {
                    "channel_id": { "type": "string", "description": CHANNEL_ID_DOC },
                    "message_id": { "type": "string" },
                    "emoji": { "type": "string" }
                },
                "required": ["channel_id", "message_id"]
            }),
        ),
    ];

    if principal.can_update_project_settings() {
        tools.push(tool_def(
            TOOL_PROJECT_UPDATE_SETTINGS,
            "Change a Project's non-security settings (`name` title and/or `icon` Lucide icon \
             name) in `project.settings.toml`. Applies immediately without changing `project.toml` \
             trust. Security-boundary settings (attached `bots`, `[[context]]` mounts, sandbox, \
             network, credentials) cannot be modified here. The coordinator (Crewmate) may update \
             any Project on this node; other Bots may update only their current Project.",
            json!({
                "type": "object",
                "properties": {
                    "project_id": { "type": "string", "description": "Target Project ID (see `project.list`). Optional inside a Project session; required outside a Project." },
                    "name": { "type": "string", "description": "New Project title (1 to 200 characters, no control characters)." },
                    "icon": { "type": ["string", "null"], "description": "New Lucide icon name (1 to 64 chars of a-z, 0-9, `-`, not starting/ending with `-`), or `null` / `\"\"` to clear and show letters." }
                },
                "additionalProperties": false
            }),
        ));
    }

    if principal.can_spawn_task() {
        tools.push(tool_def(
            TOOL_SESSION_SPAWN_TASK,
            "Spawn a focused background Task session on the caller's own BotId with distilled context.",
            json!({
                "type": "object",
                "properties": {
                    "title": { "type": "string" },
                    "distilled_brief": { "type": "string" },
                    "context_refs": { "type": "array", "items": { "type": "string" } },
                    "isolate_worktree": { "type": "boolean", "default": false },
                    "workflow_id": { "type": "string" }
                },
                "required": ["title", "distilled_brief"]
            }),
        ));
    }

    if principal.can_create_bot() {
        tools.push(tool_def(
            TOOL_BOT_CREATE,
            "Create a new Bot. It is a global Bot attached to Projects you work in (`project_ids`; \
             default: your current Project), and it never gets more than you have: it runs on \
             your harness with your CLI mode, may lease only secrets from your own \
             `allowed_secrets`, has at most your `max_concurrent_sessions`, has no triggers, and \
             is never a coordinator. Core writes and pins its `bot.toml`; the Bot is ready at \
             once and the user sees it in the app. Give it a clear role, a persona (`soul_md`) \
             and instructions (`agents_md`). Returns its `bot_id` and `@handle`. Talk to it with \
             an @mention in your Project's group chat.",
            json!({
                "type": "object",
                "properties": {
                    "name": { "type": "string", "description": "Display name; the Bot ID is made from it." },
                    "role": { "type": "string", "description": "One-line role, shown in the app." },
                    "soul_md": { "type": "string", "description": "Persona and style (SOUL.md)." },
                    "agents_md": { "type": "string", "description": "Operating instructions (AGENTS.md)." },
                    "project_ids": { "type": "array", "items": { "type": "string" }, "description": "Projects to attach it to; each must be one of yours. Default: your current Project." },
                    "allowed_secrets": { "type": "array", "items": { "type": "string" }, "description": "Vault secret names it may lease; each must be in your own allowed_secrets." },
                    "max_concurrent_sessions": { "type": "integer", "minimum": 1, "description": "Background session cap; at most yours. Default: yours." },
                    "model": { "type": "string", "description": "Model of your harness. Default: yours." },
                    "effort": { "type": "string", "enum": ["low", "medium", "high", "xhigh", "max"], "description": "Reasoning effort. Default: yours." }
                },
                "required": ["name"],
                "additionalProperties": false
            }),
        ));
    }

    if principal.can_delegate_task() {
        tools.push(tool_def(
            TOOL_BOT_DELEGATE_TASK,
            "Coordinator only. Give a task or a request to another Bot: Core starts a `task` \
             session of that Bot (in `project_id`, a Project it is attached to, or without a \
             Project) with your `brief` as its prompt. The Bot does not see this chat, so put \
             everything it needs in the brief. When the task finishes, fails or waits for \
             input, its outcome comes back to this chat as a `[Task callback]` message. Read \
             its full output with `session.get`; steer or cancel it with `session.steer` / \
             `session.cancel`. See every Bot and what it is doing with `swarm.list_bots`.",
            json!({
                "type": "object",
                "properties": {
                    "bot_id": { "type": "string", "description": "The Bot that does the task (see `swarm.list_bots`)." },
                    "project_id": { "type": "string", "description": "A Project the Bot is attached to. Leave out for no Project." },
                    "title": { "type": "string" },
                    "brief": { "type": "string", "description": "The full task: goal, context, constraints, and what to report back." },
                    "isolate_worktree": { "type": "boolean", "default": false, "description": "Run in its own git worktree of the Project's repository." }
                },
                "required": ["bot_id", "title", "brief"],
                "additionalProperties": false
            }),
        ));
    }

    tools.extend([
        tool_def(
            TOOL_SESSION_LIST,
            "List active and recent sessions of your own Bot in this Project. The coordinator \
             may name another Bot in `bot_id` (all its Projects, or `project_id`).",
            json!({
                "type": "object",
                "properties": {
                    "bot_id": { "type": "string" },
                    "project_id": { "type": "string" },
                    "kind": { "type": "string", "enum": ["chat", "task", "automation"] },
                    "include_finished": { "type": "boolean", "default": false }
                }
            }),
        ),
        tool_def(
            TOOL_SESSION_STEER,
            "Send high-priority steering guidance to an active session of your own Bot, or to a \
             task you gave to another Bot.",
            json!({
                "type": "object",
                "properties": {
                    "session_id": { "type": "string" },
                    "instruction": { "type": "string" }
                },
                "required": ["session_id", "instruction"]
            }),
        ),
        tool_def(
            TOOL_SESSION_CANCEL,
            "Cancel an active or queued session of your own Bot, or a task you gave to another \
             Bot. Returns `cancelled: true` when \
             the session was stopped, or `cancelled: false` with its `state` when it had \
             already ended (completed, failed or cancelled).",
            json!({
                "type": "object",
                "properties": {
                    "session_id": { "type": "string" },
                    "reason": { "type": "string" }
                },
                "required": ["session_id"]
            }),
        ),
        tool_def(
            TOOL_SESSION_GET,
            "Read one session of your own Bot (for example a task you spawned or gave to \
             another Bot): its state, title, kind, and, once a turn has ended, the final output \
             text and summary. Other sessions of other Bots are refused, except for the \
             coordinator, which may read every session.",
            json!({
                "type": "object",
                "properties": {
                    "session_id": { "type": "string" }
                },
                "required": ["session_id"]
            }),
        ),
        tool_def(
            TOOL_SUBAGENT_SPAWN,
            "Spawn an ephemeral ad-hoc subagent inside the active session, while this \
             session's turn runs. It runs the focused prompt with the same harness, sandbox, \
             workspace and access as this session (the same deny list and the folder and host \
             grants of this session, Bot and Project; it gets nothing more), as the same Bot, \
             with no conversation history. It returns its final answer to you, not to the user. \
             Subagents nest at most 4 deep: a subagent you spawn is depth 1, a subagent it \
             spawns is depth 2, and so on. A subagent cannot reset its depth by naming a \
             shallower parent. A subagent finishes only when its own subagents have finished: if \
             its work ends first, it is `waiting_subagents` until they finish. All subagents are \
             cancelled when this session's turn ends.",
            json!({
                "type": "object",
                "properties": {
                    "role": { "type": "string" },
                    "prompt": { "type": "string" },
                    "parent_subagent_id": { "type": "string" },
                    "wait": { "type": "boolean", "default": true, "description": "Wait until the subagent and all its subagents have finished, then return its answer. With false, poll `subagent.status`." }
                },
                "required": ["role", "prompt"]
            }),
        ),
        tool_def(
            TOOL_SUBAGENT_STATUS,
            "Inspect status of one or all subagents in the active session.",
            json!({
                "type": "object",
                "properties": {
                    "subagent_id": { "type": "string" }
                }
            }),
        ),
        tool_def(
            TOOL_SUBAGENT_CANCEL,
            "Cancel a subagent that has not finished (running or `waiting_subagents`) and every \
             subagent below it. On a subagent that already finished, it cancels nothing and \
             returns `cancelled: false` with its state.",
            json!({
                "type": "object",
                "properties": {
                    "subagent_id": { "type": "string" },
                    "reason": { "type": "string" }
                },
                "required": ["subagent_id"]
            }),
        ),
        tool_def(
            TOOL_MEMORY_APPEND,
            "Append an entry to the Bot's private persistent memory (one Markdown file under \
             `memory/entries/` of the Bot workspace). Returns the entry's file name.",
            json!({
                "type": "object",
                "properties": {
                    "content": { "type": "string" },
                    "tags": { "type": "array", "items": { "type": "string" }, "description": "Written into the entry as a `Tags: a, b` line, so `memory.search` finds them." },
                    "importance": { "type": "integer", "minimum": 1, "maximum": 10, "description": "Your own rating (10 = most important). It is written into the entry text as `Importance: N/10` only; search ranking, recall and retention do not use it." }
                },
                "required": ["content"]
            }),
        ),
        tool_def(
            TOOL_MEMORY_SEARCH,
            "Search the Bot's private persistent memory.",
            json!({
                "type": "object",
                "properties": {
                    "query": { "type": "string" },
                    "limit": { "type": "integer", "minimum": 1 }
                },
                "required": ["query"]
            }),
        ),
        tool_def(
            TOOL_MEMORY_DELETE,
            "Delete one entry of your own Bot's private memory. `entry` is the file name that \
             `memory.append` or `memory.search` returned.",
            json!({
                "type": "object",
                "properties": {
                    "entry": { "type": "string" }
                },
                "required": ["entry"]
            }),
        ),
        tool_def(
            TOOL_CONTEXT_LIST_MOUNTS,
            "List Project Context mounts visible to this session.",
            json!({
                "type": "object",
                "properties": {
                    "project_id": { "type": "string" }
                }
            }),
        ),
        tool_def(
            TOOL_CONTEXT_SEARCH,
            "Search across mounted Project Context files and connectors.",
            json!({
                "type": "object",
                "properties": {
                    "query": { "type": "string" },
                    "mount_id": { "type": "string" },
                    "limit": { "type": "integer", "minimum": 1 }
                },
                "required": ["query"]
            }),
        ),
        tool_def(
            TOOL_CONTEXT_READ,
            "Read a file or resource from a Project Context mount. `path` is an item URI from \
             `context.list` or `context.search` (the mount is taken from it), or a path relative \
             to a mount. Without `mount_id`, a relative path is used when exactly one mount \
             matches: the Project has one mount, or the path exists in exactly one local mount.",
            json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string" },
                    "mount_id": { "type": "string", "description": "Optional; see `context.list_mounts`." },
                    "start_line": { "type": "integer", "minimum": 1 },
                    "end_line": { "type": "integer", "minimum": 1 }
                },
                "required": ["path"]
            }),
        ),
        tool_def(
            TOOL_CONTEXT_LIST,
            "List a folder of a Project Context mount (same read rules as `context.read`). \
             `path` is a folder relative to the mount or an item URI; empty lists the mount \
             root. Without `mount_id`, the mount is chosen as for `context.read`.",
            json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string" },
                    "mount_id": { "type": "string" }
                }
            }),
        ),
        tool_def(
            TOOL_CONTEXT_WRITE_PROJECT_NOTE,
            "Write a shared durable decision or note to Project Context (.bot-swarm/context/, \
             mount `project_context`; the only writable mount).",
            json!({
                "type": "object",
                "properties": {
                    "relative_path": { "type": "string" },
                    "content": { "type": "string" },
                    "append": { "type": "boolean", "default": false }
                },
                "required": ["relative_path", "content"]
            }),
        ),
        tool_def(
            TOOL_CONTEXT_DELETE,
            "Delete one shared note file from Project Context (.bot-swarm/context/, mount \
             `project_context`). Same rules as `context.write_project_note`: only that writable \
             mount, only paths inside it. Folders are not deleted.",
            json!({
                "type": "object",
                "properties": {
                    "relative_path": { "type": "string" }
                },
                "required": ["relative_path"]
            }),
        ),
        tool_def(
            TOOL_WORKFLOW_DEFINE,
            WORKFLOW_DEFINE_DOC,
            json!({
                "type": "object",
                "properties": {
                    "id": { "type": "string", "description": "Workflow id; must equal the `id` inside the spec." },
                    "spec_yaml_or_toml": { "type": "string" },
                    "scope": { "type": "string", "enum": ["project"], "description": "Only `project` is accepted; global workflows are managed by the user." }
                },
                "required": ["id", "spec_yaml_or_toml"]
            }),
        ),
        tool_def(
            TOOL_WORKFLOW_GET,
            "Return the definition source (YAML or TOML) of a workflow that `workflow.list` \
             shows, with the scope it comes from (`project` or `global`).",
            json!({
                "type": "object",
                "properties": {
                    "workflow_id": { "type": "string" }
                },
                "required": ["workflow_id"]
            }),
        ),
        tool_def(
            TOOL_WORKFLOW_DELETE,
            "Delete a workflow definition of your Project (the same files `workflow.define` \
             writes). Global workflows are managed by the user and cannot be deleted here.",
            json!({
                "type": "object",
                "properties": {
                    "workflow_id": { "type": "string" }
                },
                "required": ["workflow_id"]
            }),
        ),
        tool_def(
            TOOL_WORKFLOW_LIST,
            "List deterministic workflows available in the Project or Global scope.",
            json!({
                "type": "object",
                "properties": {
                    "project_id": { "type": "string" }
                }
            }),
        ),
        tool_def(
            TOOL_WORKFLOW_RUN,
            "Launch a deterministic workflow run in a Task session (from a chat session of a \
             Bot; the run starts on your own Bot). `inputs` is an object keyed by the \
             workflow's input names; missing inputs take their defaults. Follow the run with \
             `workflow.run_status`.",
            json!({
                "type": "object",
                "properties": {
                    "workflow_id": { "type": "string" },
                    "inputs": { "type": "object" },
                    "isolate_worktree": { "type": "boolean", "default": false }
                },
                "required": ["workflow_id"]
            }),
        ),
        tool_def(
            TOOL_WORKFLOW_RUN_STATUS,
            "Per-step progress of a workflow run of your own Bot: the run status, the current \
             step, each step's status, iteration and timing, and the last error. Give the \
             `task_session_id` (as `session_id`) or the `workflow_run_id` (as `run_id`) that \
             `workflow.run` returned.",
            json!({
                "type": "object",
                "properties": {
                    "session_id": { "type": "string" },
                    "run_id": { "type": "string" }
                }
            }),
        ),
        tool_def(
            TOOL_APP_REQUEST_CHANGE,
            "Propose a change to an installed package for out-of-AI verification and human \
             approval (SEC-U1). A package is an extension of Bot Swarm (a skin, a plugin, a \
             bundle such as workflows, or a sandbox extension) with a `manifest.toml` at its \
             root; you cannot write packages directly. Find `target_package_id` with \
             `package.list`. Core copies the package, applies your files, verifies the result \
             and shows the user the diff; the approved change is written to the local package \
             layer. Unified diffs are not supported: send whole files.",
            json!({
                "type": "object",
                "properties": {
                    "target_package_id": { "type": "string", "description": "A package `id` from `package.list`." },
                    "unified_diff_or_files": {
                        "type": "object",
                        "description": "Map of package-relative file paths to the complete new file content, or null to delete that file. Example: {\"skin.css\": \"body { color: red; }\", \"old.js\": null}. Diff text is refused.",
                        "additionalProperties": { "type": ["string", "null"] }
                    },
                    "rationale": { "type": "string", "description": "Why the change is needed. The user reads this." }
                },
                "required": ["target_package_id", "unified_diff_or_files", "rationale"]
            }),
        ),
        tool_def(
            TOOL_PACKAGE_LIST,
            "List installed packages (read-only): `id` (use it as `target_package_id` of \
             `app.request_change`), name, description, kind (`skin`, `plugin`, `bundle`, \
             `sandbox-extension`), version and layer (`local` overrides `installed` overrides \
             `bundled`).",
            json!({
                "type": "object",
                "properties": {},
                "additionalProperties": false
            }),
        ),
        tool_def(
            TOOL_BROWSER_OPEN,
            "Open a new tab in your OS-sandboxed Chromium instance (with your persistent Bot \
             profile by default) and optionally navigate to an http/https URL.",
            json!({
                "type": "object",
                "properties": {
                    "url": { "type": "string", "description": "Optional initial http/https URL." }
                }
            }),
        ),
        tool_def(
            TOOL_BROWSER_NAVIGATE,
            "Navigate an open browser tab to a new http/https URL.",
            json!({
                "type": "object",
                "properties": {
                    "tab_id": { "type": "string" },
                    "url": { "type": "string" }
                },
                "required": ["tab_id", "url"]
            }),
        ),
        tool_def(
            TOOL_BROWSER_SNAPSHOT,
            "Read the structured accessibility tree of a tab (element refs `e1`, `e2`, ...; \
             password inputs are masked) plus metadata of any stored credentials matching the \
             current origin.",
            json!({
                "type": "object",
                "properties": {
                    "tab_id": { "type": "string" }
                },
                "required": ["tab_id"]
            }),
        ),
        tool_def(
            TOOL_BROWSER_SCREENSHOT,
            "Capture a PNG screenshot of the browser tab and save it into your session temp \
             directory so you can inspect it.",
            json!({
                "type": "object",
                "properties": {
                    "tab_id": { "type": "string" }
                },
                "required": ["tab_id"]
            }),
        ),
        tool_def(
            TOOL_BROWSER_ACT,
            "Perform a structured action on a tab using refs from `browser.snapshot`: `click`, \
             `type`, `press`, `scroll`, `back`, `forward`, or `reload`.",
            json!({
                "type": "object",
                "properties": {
                    "tab_id": { "type": "string" },
                    "action": { "type": "string", "enum": ["click", "type", "press", "scroll", "back", "forward", "reload"] },
                    "ref_id": { "type": "string" },
                    "text": { "type": "string" },
                    "clear_first": { "type": "boolean", "default": false },
                    "key": { "type": "string" },
                    "delta_x": { "type": "number", "default": 0 },
                    "delta_y": { "type": "number", "default": 0 }
                },
                "required": ["tab_id", "action"]
            }),
        ),
        tool_def(
            TOOL_BROWSER_TABS,
            "List active browser tabs owned by this session.",
            json!({ "type": "object", "properties": {}, "additionalProperties": false }),
        ),
        tool_def(
            TOOL_BROWSER_CLOSE_TAB,
            "Close an owned browser tab.",
            json!({
                "type": "object",
                "properties": { "tab_id": { "type": "string" } },
                "required": ["tab_id"]
            }),
        ),
        tool_def(
            TOOL_BROWSER_STOP,
            "Stop and close your sandboxed browser completely when you no longer need it. \
             Saves persistent session state (cookies/storage), closes all tabs owned by this \
             session, frees browser resources, and dismisses the browser indicator.",
            json!({ "type": "object", "properties": {}, "additionalProperties": false }),
        ),
        tool_def(
            TOOL_BROWSER_UPLOAD_FILE,
            "Upload a file from your own authorized workspace into a `<input type=\"file\">` \
             element (`ref_id`). Core validates the path against your sandbox policy and stages \
             a copy for the browser.",
            json!({
                "type": "object",
                "properties": {
                    "tab_id": { "type": "string" },
                    "ref_id": { "type": "string" },
                    "path": { "type": "string", "description": "Absolute or workspace-relative file path." }
                },
                "required": ["tab_id", "ref_id", "path"]
            }),
        ),
        tool_def(
            TOOL_BROWSER_LIST_DOWNLOADS,
            "List files downloaded inside the sandboxed browser's isolated downloads folder.",
            json!({
                "type": "object",
                "properties": { "tab_id": { "type": "string" } },
                "required": ["tab_id"]
            }),
        ),
        tool_def(
            TOOL_BROWSER_SAVE_DOWNLOAD,
            "Copy a downloaded file from the browser's isolated downloads folder into your \
             workspace (`dest_path`).",
            json!({
                "type": "object",
                "properties": {
                    "tab_id": { "type": "string" },
                    "download_name": { "type": "string" },
                    "dest_path": { "type": "string" }
                },
                "required": ["tab_id", "download_name", "dest_path"]
            }),
        ),
        tool_def(
            TOOL_BROWSER_LIST_CREDENTIALS,
            "List non-sensitive metadata of browser login credentials available for the tab's \
             current origin (or all scoped credentials when `tab_id` is omitted). Never returns \
             passwords or TOTP seeds.",
            json!({
                "type": "object",
                "properties": { "tab_id": { "type": "string" } }
            }),
        ),
        tool_def(
            TOOL_BROWSER_FILL_CREDENTIAL,
            "Blindly autofill a stored login credential (username, password, optional TOTP) \
             into the tab without ever exposing the secret to you. Core verifies the committed \
             frame origin and that `password_ref` is `<input type=\"password\">`.",
            json!({
                "type": "object",
                "properties": {
                    "tab_id": { "type": "string" },
                    "secret_id": { "type": "string" },
                    "username_ref": { "type": "string" },
                    "password_ref": { "type": "string" },
                    "totp_ref": { "type": "string" },
                    "submit": { "type": "boolean", "default": false }
                },
                "required": ["tab_id", "secret_id"]
            }),
        ),
        tool_def(
            TOOL_BROWSER_CREATE_AND_FILL_LOGIN,
            "Have Core generate a strong random password, save a new Login item into the \
             selected secret provider (`builtin` or `1password`), and blindly fill the signup \
             form fields without exposing the password.",
            json!({
                "type": "object",
                "properties": {
                    "tab_id": { "type": "string" },
                    "provider_id": { "type": "string", "default": "builtin" },
                    "label": { "type": "string" },
                    "username": { "type": "string" },
                    "username_ref": { "type": "string" },
                    "password_ref": { "type": "string" },
                    "confirm_password_ref": { "type": "string" }
                },
                "required": ["tab_id", "label", "username", "password_ref"]
            }),
        ),
        tool_def(
            TOOL_BROWSER_CAPTURE_SESSION,
            "Save the current tab's origin cookies into Bot Swarm's native encrypted secret \
             storage (never 1Password) for reuse.",
            json!({
                "type": "object",
                "properties": {
                    "tab_id": { "type": "string" },
                    "label": { "type": "string" }
                },
                "required": ["tab_id", "label"]
            }),
        ),
        tool_def(
            TOOL_BROWSER_REQUEST_TAKEOVER,
            "Pause browser automation and ask the user to temporarily take control (e.g. for \
             CAPTCHA, 2FA, or SSO). The request waits in this chat's approval panel without \
             interrupting the user and resumes when they hand control back.",
            json!({
                "type": "object",
                "properties": {
                    "tab_id": { "type": "string" },
                    "reason": { "type": "string" }
                },
                "required": ["tab_id", "reason"]
            }),
        ),
        tool_def(
            TOOL_MCP_LIST_SERVERS,
            "List external MCP servers managed by Bot Swarm, along with their scope, transport, \
             enabled state, and authorization status. Regular Bots see servers in their own \
             scope (their Bot, their Project, and Global). The coordinator (Crewmate) sees every \
             managed MCP server across all Bots, Projects, and Global scope (including disabled \
             ones unless `include_disabled: false`), and may filter by `bot_id` or `project_id`. \
             Bot Swarm's own built-in Core MCP server is never listed here and cannot be modified.",
            json!({
                "type": "object",
                "properties": {
                    "scope": { "type": "string", "enum": ["global", "project", "bot"], "description": "Optional scope filter." },
                    "bot_id": { "type": "string", "description": "Coordinator only: filter to servers belonging to a specific Bot." },
                    "project_id": { "type": "string", "description": "Coordinator only: filter to servers belonging to a specific Project." },
                    "include_disabled": { "type": "boolean", "description": "Include disabled servers (default `false` for regular Bots, `true` for the coordinator)." }
                }
            }),
        ),
        tool_def(
            TOOL_MCP_LIST_ACTIONS,
            "List the available actions (tools with input schemas, resources, and prompts) exposed \
             by one managed MCP server (by `server` name or `server_id`) or across all enabled \
             servers in your scope when `server` is omitted. The coordinator may inspect any \
             managed MCP server by `server_id` or unambiguous name.",
            json!({
                "type": "object",
                "properties": {
                    "server": { "type": "string", "description": "Server name or server_id. Omit to inspect all enabled servers in your scope." },
                    "refresh": { "type": "boolean", "default": false, "description": "Force reconnect/refresh the server's action list." }
                }
            }),
        ),
        tool_def(
            TOOL_MCP_CALL,
            "Run a command/action on a managed MCP server. Supports tools (`kind: \"tool\"`, \
             default), resources (`kind: \"resource\"`, where `action` is the resource URI), and \
             prompts (`kind: \"prompt\"`). Bot Swarm injects credentials from its encrypted vault \
             and scrubs secrets from outputs.",
            json!({
                "type": "object",
                "properties": {
                    "server": { "type": "string", "description": "Managed MCP server name or server_id." },
                    "action": { "type": "string", "description": "Tool name, resource URI, or prompt name." },
                    "kind": { "type": "string", "enum": ["tool", "resource", "prompt"], "default": "tool" },
                    "arguments": { "type": "object", "description": "JSON arguments for the tool or prompt." }
                },
                "required": ["server", "action"]
            }),
        ),
        tool_def(
            TOOL_MCP_CREATE_SERVER,
            "Request registering a new Bot Swarm-managed MCP server at `bot`, `project`, or \
             `global` scope. The coordinator (Crewmate) may target any Bot (`bot_id`) or any \
             Project (`project_id`). Bot Swarm's own built-in Core MCP server is always \
             restricted and cannot be shadowed or modified. The request waits in the user's \
             approval panel (up to 100s) so the user can review the URL or command and approve \
             or deny it. Check a pending request later with `mcp.request_status`.",
            json!({
                "type": "object",
                "properties": {
                    "name": { "type": "string", "description": "Short slug identifier (a-z, 0-9, -, _), e.g. `linear` or `github`." },
                    "display_name": { "type": "string", "description": "Human-readable name." },
                    "description": { "type": "string", "description": "What this MCP server provides." },
                    "scope": { "type": "string", "enum": ["bot", "project", "global"], "default": "bot" },
                    "project_id": { "type": "string", "description": "Coordinator only (when scope is `project`): target Project ID. Defaults to the current Project." },
                    "bot_id": { "type": "string", "description": "Coordinator only (when scope is `bot`): target Bot ID. Defaults to the calling Bot." },
                    "transport": { "type": "string", "enum": ["http", "stdio"] },
                    "url": { "type": "string", "description": "HTTP/HTTPS endpoint URL (required when transport is `http`)." },
                    "headers": { "type": "object", "additionalProperties": { "type": "string" }, "description": "Optional non-secret HTTP headers (never put secrets here)." },
                    "command": { "type": "string", "description": "Executable name or path (required when transport is `stdio`)." },
                    "args": { "type": "array", "items": { "type": "string" }, "description": "Command arguments (when transport is `stdio`)." },
                    "cwd": { "type": "string", "description": "Optional working directory (when transport is `stdio`)." },
                    "env": { "type": "object", "additionalProperties": { "type": "string" }, "description": "Optional non-secret environment variables." },
                    "secret_env_keys": { "type": "array", "items": { "type": "string" }, "description": "Names of secret env vars the user should store in Vault for this stdio server." },
                    "auth_kind": { "type": "string", "enum": ["none", "bearer_token", "api_key", "headers", "oauth2"], "default": "none" },
                    "auth_header_name": { "type": "string", "description": "Header name for `api_key` auth (default `Authorization`)." },
                    "oauth_scopes": { "type": "array", "items": { "type": "string" }, "description": "Optional OAuth 2.1 scopes to request." },
                    "reason": { "type": "string", "description": "Why you need this MCP server. The user reads this." }
                },
                "required": ["name", "transport", "reason"]
            }),
        ),
        tool_def(
            TOOL_MCP_AUTHORIZE,
            "Request user authorization for a managed MCP server (OAuth 2.1 browser sign-in, \
             Bearer token, API key, secret headers, or secret env vars). The coordinator may \
             target any managed MCP server on the node. Bot Swarm's own built-in Core MCP server \
             is always restricted. The request waits in this chat's approval panel (up to 100s) \
             without interrupting the user; credentials are stored encrypted in Bot Swarm's \
             vault and never exposed to you.",
            json!({
                "type": "object",
                "properties": {
                    "server": { "type": "string", "description": "Managed MCP server name or server_id." },
                    "reason": { "type": "string", "description": "Why authorization is needed. The user reads this." },
                    "scopes": { "type": "array", "items": { "type": "string" }, "description": "Optional OAuth scopes override." }
                },
                "required": ["server", "reason"]
            }),
        ),
        tool_def(
            TOOL_MCP_REQUEST_STATUS,
            "Read the status of an earlier MCP management or authorization request \
             (`mcp.create_server`, `mcp.update_server`, `mcp.set_enabled`, `mcp.delete_server`, \
             `mcp.revoke_auth`, or `mcp.authorize`) started by this session.",
            json!({
                "type": "object",
                "properties": {
                    "request_id": { "type": "string" }
                },
                "required": ["request_id"]
            }),
        ),
    ]);

    if principal.can_manage_mcp_servers() {
        tools.extend([
            tool_def(
                TOOL_MCP_UPDATE_SERVER,
                "Coordinator only. Request updating an existing Bot Swarm-managed MCP server \
                 (its name, display name, description, scope/target Bot or Project, transport \
                 settings, auth configuration, or enabled state). Bot Swarm's own built-in Core \
                 MCP server is always restricted and cannot be changed. The request waits in \
                 the user's approval panel (up to 100s); check later with `mcp.request_status`.",
                json!({
                    "type": "object",
                    "properties": {
                        "server": { "type": "string", "description": "Existing managed MCP server_id or unambiguous slug name." },
                        "name": { "type": "string", "description": "Optional new slug name." },
                        "display_name": { "type": "string", "description": "Optional new display name." },
                        "description": { "type": "string", "description": "Optional new description." },
                        "scope": { "type": "string", "enum": ["bot", "project", "global"], "description": "Optional new scope." },
                        "project_id": { "type": "string", "description": "Target Project ID when scope is `project`." },
                        "bot_id": { "type": "string", "description": "Target Bot ID when scope is `bot`." },
                        "transport": { "type": "string", "enum": ["http", "stdio"], "description": "Optional transport kind change." },
                        "url": { "type": "string", "description": "New HTTP/HTTPS URL (for `http` transport)." },
                        "headers": { "type": "object", "additionalProperties": { "type": "string" }, "description": "Replacement non-secret HTTP headers (for `http` transport)." },
                        "command": { "type": "string", "description": "New executable command (for `stdio` transport)." },
                        "args": { "type": "array", "items": { "type": "string" }, "description": "Replacement command arguments (for `stdio` transport)." },
                        "cwd": { "type": ["string", "null"], "description": "New working directory or null to clear (for `stdio` transport)." },
                        "env": { "type": "object", "additionalProperties": { "type": "string" }, "description": "Replacement non-secret environment variables (for `stdio` transport)." },
                        "secret_env_keys": { "type": "array", "items": { "type": "string" }, "description": "Replacement list of secret env var names in Vault (for `stdio` transport)." },
                        "auth_kind": { "type": "string", "enum": ["none", "bearer_token", "api_key", "headers", "oauth2"] },
                        "auth_header_name": { "type": ["string", "null"], "description": "Header name for `api_key` auth, or null to clear." },
                        "oauth_scopes": { "type": "array", "items": { "type": "string" }, "description": "Replacement OAuth 2.1 scopes." },
                        "enabled": { "type": "boolean", "description": "Optional enabled state." },
                        "reason": { "type": "string", "description": "Why this change is needed. The user reads this." }
                    },
                    "required": ["server", "reason"]
                }),
            ),
            tool_def(
                TOOL_MCP_SET_ENABLED,
                "Coordinator only. Request enabling or disabling a Bot Swarm-managed MCP server. \
                 Bot Swarm's own built-in Core MCP server is always restricted and cannot be \
                 disabled or changed. The request waits in the user's approval panel (up to \
                 100s); check later with `mcp.request_status`.",
                json!({
                    "type": "object",
                    "properties": {
                        "server": { "type": "string", "description": "Managed MCP server_id or unambiguous slug name." },
                        "enabled": { "type": "boolean", "description": "`true` to enable, `false` to disable." },
                        "reason": { "type": "string", "description": "Why this change is needed. The user reads this." }
                    },
                    "required": ["server", "enabled", "reason"]
                }),
            ),
            tool_def(
                TOOL_MCP_DELETE_SERVER,
                "Coordinator only. Request deleting a Bot Swarm-managed MCP server and removing \
                 its stored Vault credentials. Bot Swarm's own built-in Core MCP server is \
                 always restricted and cannot be removed or changed. The request waits in the \
                 user's approval panel (up to 100s); check later with `mcp.request_status`.",
                json!({
                    "type": "object",
                    "properties": {
                        "server": { "type": "string", "description": "Managed MCP server_id or unambiguous slug name." },
                        "reason": { "type": "string", "description": "Why this server should be removed. The user reads this." }
                    },
                    "required": ["server", "reason"]
                }),
            ),
            tool_def(
                TOOL_MCP_REVOKE_AUTH,
                "Coordinator only. Request revoking stored credentials and OAuth tokens for a \
                 Bot Swarm-managed MCP server. Bot Swarm's own built-in Core MCP server is \
                 always restricted and cannot be changed. The request waits in the user's \
                 approval panel (up to 100s); check later with `mcp.request_status`.",
                json!({
                    "type": "object",
                    "properties": {
                        "server": { "type": "string", "description": "Managed MCP server_id or unambiguous slug name." },
                        "reason": { "type": "string", "description": "Why credentials should be revoked. The user reads this." }
                    },
                    "required": ["server", "reason"]
                }),
            ),
        ]);
    }

    tools
}

/// Lists canonical Core MCP tools for `principal` merged with dynamic plugin `extra_tools`.
pub fn list_tools_for_principal(
    backend: &dyn CoreMcpBackend,
    principal: &McpSessionPrincipal,
) -> Vec<McpToolDefinition> {
    let mut tools = canonical_tool_definitions(principal);
    let mut seen: HashSet<String> = CANONICAL_CORE_TOOL_NAMES
        .iter()
        .map(|name| (*name).to_owned())
        .collect();

    for extra in backend.extra_tools_for(principal) {
        if is_reserved_tool_name(&extra.name) {
            tracing::warn!(tool = %extra.name, "filtered an extra tool in Core's `bot.*` namespace");
            continue;
        }
        if seen.insert(extra.name.clone()) {
            tools.push(extra);
        }
    }

    tools
}

fn parse_tool_args<T: DeserializeOwned>(arguments: serde_json::Value) -> Result<T> {
    let normalized = if arguments.is_null() {
        serde_json::Value::Object(serde_json::Map::new())
    } else {
        arguments
    };
    serde_json::from_value(normalized)
        .map_err(|err| McpError::InvalidParams(format!("invalid tool arguments: {err}")))
}

/// Enforces `PolicyGate::check(ToolCall)`, `SessionKind` guards, and dispatches to `backend`.
pub async fn dispatch_tool_call(
    backend: &dyn CoreMcpBackend,
    policy_gate: &dyn PolicyGate,
    principal: &McpSessionPrincipal,
    params: CallToolParams,
) -> Result<CallToolResult> {
    // SEC-U4: Every tools/call MUST be gated by PolicyGate before execution.
    let policy_ctx = principal.to_policy_context();
    let policy_action = PolicyAction::ToolCall {
        tool_name: params.name.clone(),
    };
    match policy_gate.check(&policy_ctx, &policy_action) {
        PolicyDecision::Allow => {}
        PolicyDecision::Deny { reason } => return Err(McpError::PolicyDenied(reason)),
        PolicyDecision::RequireUserApproval { prompt } => {
            return Err(McpError::PolicyDenied(format!(
                "user approval required: {prompt}"
            )));
        }
    }

    match params.name.as_str() {
        TOOL_SWARM_ENVIRONMENT_INFO => backend.environment_info(principal).await,
        TOOL_SWARM_LIST_BOTS => {
            let args: ListBotsParams = parse_tool_args(params.arguments)?;
            backend.list_bots(principal, args).await
        }
        TOOL_PROJECT_LIST => {
            let args: ProjectListParams = parse_tool_args(params.arguments)?;
            backend.project_list(principal, args).await
        }
        TOOL_PROJECT_GET_SETTINGS => {
            let args: ProjectGetSettingsParams = parse_tool_args(params.arguments)?;
            backend.project_get_settings(principal, args).await
        }
        TOOL_PROJECT_UPDATE_SETTINGS => {
            if !principal.can_update_project_settings() {
                return Err(McpError::InvalidSessionKind(
                    "project.update_settings requires the coordinator Bot or a Bot session inside a Project"
                        .to_owned(),
                ));
            }
            let args: ProjectUpdateSettingsParams = parse_tool_args(params.arguments)?;
            backend.project_update_settings(principal, args).await
        }
        TOOL_GROUP_CHAT_READ => {
            let args: GroupChatReadParams = parse_tool_args(params.arguments)?;
            backend.group_chat_read(principal, args).await
        }
        TOOL_GROUP_CHAT_POST => {
            let args: GroupChatPostParams = parse_tool_args(params.arguments)?;
            backend.group_chat_post(principal, args).await
        }
        TOOL_GROUP_CHAT_ACK_NO_REPLY => {
            let args: GroupChatAckParams = parse_tool_args(params.arguments)?;
            backend.group_chat_ack_no_reply(principal, args).await
        }
        TOOL_SESSION_SPAWN_TASK => {
            if !principal.can_spawn_task() {
                return Err(McpError::InvalidSessionKind(format!(
                    "session.spawn_task requires session_kind=chat with a bound bot_id (got session_kind={}, bot_id={})",
                    principal.session_kind,
                    principal
                        .bot_id
                        .as_ref()
                        .map_or("<none>", BotId::as_str)
                )));
            }
            let args: SpawnTaskParams = parse_tool_args(params.arguments)?;
            backend.session_spawn_task(principal, args).await
        }
        TOOL_SESSION_LIST => {
            let args: SessionListParams = parse_tool_args(params.arguments)?;
            backend.session_list(principal, args).await
        }
        TOOL_SESSION_STEER => {
            let args: SessionSteerParams = parse_tool_args(params.arguments)?;
            backend.session_steer(principal, args).await
        }
        TOOL_SESSION_CANCEL => {
            let args: SessionCancelParams = parse_tool_args(params.arguments)?;
            backend.session_cancel(principal, args).await
        }
        TOOL_SUBAGENT_SPAWN => {
            let args: SubagentSpawnParams = parse_tool_args(params.arguments)?;
            backend.subagent_spawn(principal, args).await
        }
        TOOL_SUBAGENT_STATUS => {
            let args: SubagentStatusParams = parse_tool_args(params.arguments)?;
            backend.subagent_status(principal, args).await
        }
        TOOL_SUBAGENT_CANCEL => {
            let args: SubagentCancelParams = parse_tool_args(params.arguments)?;
            backend.subagent_cancel(principal, args).await
        }
        TOOL_MEMORY_APPEND => {
            let args: MemoryAppendParams = parse_tool_args(params.arguments)?;
            backend.memory_append(principal, args).await
        }
        TOOL_MEMORY_SEARCH => {
            let args: MemorySearchParams = parse_tool_args(params.arguments)?;
            backend.memory_search(principal, args).await
        }
        TOOL_CONTEXT_LIST_MOUNTS => {
            let args: ContextListMountsParams = parse_tool_args(params.arguments)?;
            backend.context_list_mounts(principal, args).await
        }
        TOOL_CONTEXT_SEARCH => {
            let args: ContextSearchParams = parse_tool_args(params.arguments)?;
            backend.context_search(principal, args).await
        }
        TOOL_CONTEXT_READ => {
            let args: ContextReadParams = parse_tool_args(params.arguments)?;
            backend.context_read(principal, args).await
        }
        TOOL_CONTEXT_WRITE_PROJECT_NOTE => {
            let args: WriteProjectNoteParams = parse_tool_args(params.arguments)?;
            backend.context_write_project_note(principal, args).await
        }
        TOOL_WORKFLOW_DEFINE => {
            let args: WorkflowDefineParams = parse_tool_args(params.arguments)?;
            backend.workflow_define(principal, args).await
        }
        TOOL_WORKFLOW_LIST => {
            let args: WorkflowListParams = parse_tool_args(params.arguments)?;
            backend.workflow_list(principal, args).await
        }
        TOOL_WORKFLOW_RUN => {
            let args: WorkflowRunParams = parse_tool_args(params.arguments)?;
            backend.workflow_run(principal, args).await
        }
        TOOL_APP_REQUEST_CHANGE => {
            let args: AppRequestChangeParams = parse_tool_args(params.arguments)?;
            backend.app_request_change(principal, args).await
        }
        TOOL_GROUP_CHAT_LIST_CHANNELS => {
            let args: GroupChatListChannelsParams = parse_tool_args(params.arguments)?;
            backend.group_chat_list_channels(principal, args).await
        }
        TOOL_SESSION_GET => {
            let args: SessionGetParams = parse_tool_args(params.arguments)?;
            backend.session_get(principal, args).await
        }
        TOOL_MEMORY_DELETE => {
            let args: MemoryDeleteParams = parse_tool_args(params.arguments)?;
            backend.memory_delete(principal, args).await
        }
        TOOL_CONTEXT_LIST => {
            let args: ContextListParams = parse_tool_args(params.arguments)?;
            backend.context_list(principal, args).await
        }
        TOOL_CONTEXT_DELETE => {
            let args: ContextDeleteParams = parse_tool_args(params.arguments)?;
            backend.context_delete(principal, args).await
        }
        TOOL_WORKFLOW_GET => {
            let args: WorkflowGetParams = parse_tool_args(params.arguments)?;
            backend.workflow_get(principal, args).await
        }
        TOOL_WORKFLOW_DELETE => {
            let args: WorkflowDeleteParams = parse_tool_args(params.arguments)?;
            backend.workflow_delete(principal, args).await
        }
        TOOL_WORKFLOW_RUN_STATUS => {
            let args: WorkflowRunStatusParams = parse_tool_args(params.arguments)?;
            backend.workflow_run_status(principal, args).await
        }
        TOOL_PACKAGE_LIST => {
            let args: PackageListParams = parse_tool_args(params.arguments)?;
            backend.package_list(principal, args).await
        }
        TOOL_BOT_CREATE => {
            if !principal.can_create_bot() {
                return Err(McpError::InvalidSessionKind(
                    "bot.create requires a session bound to a Bot".to_owned(),
                ));
            }
            let args: BotCreateParams = parse_tool_args(params.arguments)?;
            backend.bot_create(principal, args).await
        }
        TOOL_BOT_DELEGATE_TASK => {
            if !principal.can_delegate_task() {
                return Err(McpError::InvalidSessionKind(
                    "bot.delegate_task requires a chat session of the coordinator Bot".to_owned(),
                ));
            }
            let args: BotDelegateTaskParams = parse_tool_args(params.arguments)?;
            backend.bot_delegate_task(principal, args).await
        }
        TOOL_BROWSER_OPEN
        | TOOL_BROWSER_NAVIGATE
        | TOOL_BROWSER_SNAPSHOT
        | TOOL_BROWSER_SCREENSHOT
        | TOOL_BROWSER_ACT
        | TOOL_BROWSER_TABS
        | TOOL_BROWSER_CLOSE_TAB
        | TOOL_BROWSER_STOP
        | TOOL_BROWSER_UPLOAD_FILE
        | TOOL_BROWSER_LIST_DOWNLOADS
        | TOOL_BROWSER_SAVE_DOWNLOAD
        | TOOL_BROWSER_LIST_CREDENTIALS
        | TOOL_BROWSER_FILL_CREDENTIAL
        | TOOL_BROWSER_CREATE_AND_FILL_LOGIN
        | TOOL_BROWSER_CAPTURE_SESSION
        | TOOL_BROWSER_REQUEST_TAKEOVER => {
            backend
                .browser_tool(principal, params.name.as_str(), params.arguments)
                .await
        }
        TOOL_MCP_LIST_SERVERS
        | TOOL_MCP_LIST_ACTIONS
        | TOOL_MCP_CALL
        | TOOL_MCP_CREATE_SERVER
        | TOOL_MCP_AUTHORIZE
        | TOOL_MCP_REQUEST_STATUS => {
            backend
                .mcp_tool(principal, params.name.as_str(), params.arguments)
                .await
        }
        TOOL_MCP_UPDATE_SERVER
        | TOOL_MCP_SET_ENABLED
        | TOOL_MCP_DELETE_SERVER
        | TOOL_MCP_REVOKE_AUTH => {
            if !principal.can_manage_mcp_servers() {
                return Err(McpError::InvalidSessionKind(format!(
                    "{} requires a session of the coordinator Bot",
                    params.name
                )));
            }
            backend
                .mcp_tool(principal, params.name.as_str(), params.arguments)
                .await
        }
        other => {
            // `bot.*` belongs to Core (`FR-U2`): no extra tool answers there.
            if is_reserved_tool_name(other) {
                return Err(McpError::MethodNotFound(format!("unknown tool `{other}`")));
            }
            let registered = backend
                .extra_tools_for(principal)
                .into_iter()
                .any(|t| t.name == other);
            if !registered {
                return Err(McpError::MethodNotFound(format!("unknown tool `{other}`")));
            }
            backend
                .call_extra_tool(principal, other, params.arguments)
                .await
        }
    }
}
