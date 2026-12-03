//! Canonical Core MCP tool definitions, session principal, and backend trait (`FR-U2`, `FR-S7`, `SEC-U4`).

use crate::error::{McpError, Result};
use crate::protocol::{CallToolParams, CallToolResult, McpToolDefinition};
use bs_proto::{
    BotId, NodeId, PolicyAction, PolicyCheckContext, PolicyDecision, PolicyGate, ProjectId,
    SessionId, SessionKind, SubagentId, TriggerProvenance,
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

/// Exhaustive list of the 22 canonical Core MCP tool names (`FR-U2`, `FR-S7`).
pub const CANONICAL_CORE_TOOL_NAMES: &[&str] = &[
    TOOL_SWARM_ENVIRONMENT_INFO,
    TOOL_SWARM_LIST_BOTS,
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
}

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

/// Returns `true` if `name` is forbidden by the `FR-U2` No-Bot-Spawning-Bot invariant.
pub fn is_forbidden_tool_name(name: &str) -> bool {
    name == "bot.spawn" || name == "bot.create" || name.starts_with("bot.")
}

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
/// (`SessionKind::Chat` and `bot_id.is_some()`). Never includes `bot.spawn` or `bot.create` (`FR-U2`).
pub fn canonical_tool_definitions(principal: &McpSessionPrincipal) -> Vec<McpToolDefinition> {
    let mut tools = vec![
        tool_def(
            TOOL_SWARM_ENVIRONMENT_INFO,
            "Return current node, project, bot, and session environment metadata.",
            json!({
                "type": "object",
                "properties": {},
                "additionalProperties": false
            }),
        ),
        tool_def(
            TOOL_SWARM_LIST_BOTS,
            "List existing Bots and their handles/roles in the active Project or Global scope.",
            json!({
                "type": "object",
                "properties": {
                    "project_id": { "type": "string", "description": "Optional ProjectId filter." }
                }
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
                    "channel_id": { "type": "string" },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 200 },
                    "after_hlc": { "type": "string", "description": "Cursor: an `hlc` or `next_hlc` from an earlier read." }
                },
                "required": ["channel_id"]
            }),
        ),
        tool_def(
            TOOL_GROUP_CHAT_POST,
            "Post a message to a Group Chat channel (supports @bot_slug mentions).",
            json!({
                "type": "object",
                "properties": {
                    "channel_id": { "type": "string" },
                    "body": { "type": "string" }
                },
                "required": ["channel_id", "body"]
            }),
        ),
        tool_def(
            TOOL_GROUP_CHAT_ACK_NO_REPLY,
            "Acknowledge a Group Chat message without triggering another reply turn.",
            json!({
                "type": "object",
                "properties": {
                    "channel_id": { "type": "string" },
                    "message_id": { "type": "string" },
                    "emoji": { "type": "string" }
                },
                "required": ["channel_id", "message_id"]
            }),
        ),
    ];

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

    tools.extend([
        tool_def(
            TOOL_SESSION_LIST,
            "List active and recent sessions.",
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
            "Send high-priority steering guidance to an active session.",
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
            "Cancel an active or queued session.",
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
            TOOL_SUBAGENT_SPAWN,
            "Spawn an ephemeral ad-hoc subagent inside the active session. It runs the focused \
             prompt with the same harness and sandbox as this session, and returns its final \
             answer. Subagents can nest up to a fixed depth.",
            json!({
                "type": "object",
                "properties": {
                    "role": { "type": "string" },
                    "prompt": { "type": "string" },
                    "parent_subagent_id": { "type": "string" },
                    "wait": { "type": "boolean", "default": true, "description": "Wait for the subagent's answer. With false, poll `subagent.status`." }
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
            "Cancel an active subagent and its descendants.",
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
            "Append an entry to the Bot's private persistent memory.",
            json!({
                "type": "object",
                "properties": {
                    "content": { "type": "string" },
                    "tags": { "type": "array", "items": { "type": "string" } },
                    "importance": { "type": "integer", "minimum": 1, "maximum": 10 }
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
            "Read a file or resource from a Project Context mount.",
            json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string" },
                    "mount_id": { "type": "string" },
                    "start_line": { "type": "integer", "minimum": 1 },
                    "end_line": { "type": "integer", "minimum": 1 }
                },
                "required": ["path"]
            }),
        ),
        tool_def(
            TOOL_CONTEXT_WRITE_PROJECT_NOTE,
            "Write a shared durable decision or note to Project Context (.bot-swarm/context/).",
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
            TOOL_WORKFLOW_DEFINE,
            "Define or update a deterministic YAML/TOML workflow specification.",
            json!({
                "type": "object",
                "properties": {
                    "id": { "type": "string" },
                    "spec_yaml_or_toml": { "type": "string" },
                    "scope": { "type": "string", "enum": ["project", "global"] }
                },
                "required": ["id", "spec_yaml_or_toml"]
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
            "Launch a deterministic workflow run in a Task session.",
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
            TOOL_APP_REQUEST_CHANGE,
            "Submit a deterministic ChangeRequest for out-of-AI verification and human approval (SEC-U1).",
            json!({
                "type": "object",
                "properties": {
                    "target_package_id": { "type": "string" },
                    "unified_diff_or_files": {},
                    "rationale": { "type": "string" }
                },
                "required": ["target_package_id", "unified_diff_or_files", "rationale"]
            }),
        ),
    ]);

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
        if is_forbidden_tool_name(&extra.name) {
            tracing::warn!(tool = %extra.name, "filtered forbidden bot-spawning plugin tool");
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

    // FR-U2: Never allow bot-spawning tools.
    if is_forbidden_tool_name(&params.name) {
        return Err(McpError::MethodNotFound(format!(
            "tool `{}` is forbidden (FR-U2)",
            params.name
        )));
    }

    match params.name.as_str() {
        TOOL_SWARM_ENVIRONMENT_INFO => backend.environment_info(principal).await,
        TOOL_SWARM_LIST_BOTS => {
            let args: ListBotsParams = parse_tool_args(params.arguments)?;
            backend.list_bots(principal, args).await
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
        other => {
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
