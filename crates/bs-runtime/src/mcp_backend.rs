//! Production [`CoreMcpBackend`] mapping Core MCP tools onto `SessionScheduler`,
//! `GroupChatRouter`, Bot memory, and `ApprovalGate`.
//!
//! `PolicyGate::check(ToolCall)` and the `FR-U2` / `spawn_task` guards run in
//! [`bs_mcp::dispatch_tool_call`] before any method here is reached. Every session-control tool
//! is restricted to sessions of the caller's own Bot and the tasks it gave to other Bots
//! (`bot.delegate_task`). The coordinator may read every session.

use crate::runtime::RuntimeShared;
use bs_core::{
    canonical_channel_id, global_channel_id, project_channel_id, project_workspace_channel_id,
    slug_from_bot_id, GroupChatPost, PostOptions, ProposedFileChange, SenderKind, SessionScheduler,
};
use bs_mcp::{
    AppRequestChangeParams, BotCreateParams, BotDelegateTaskParams, BoxFuture, CallToolResult,
    ContextDeleteParams, ContextListMountsParams, ContextListParams, ContextReadParams,
    ContextSearchParams, CoreMcpBackend, GroupChatAckParams, GroupChatListChannelsParams,
    GroupChatPostParams, GroupChatReadParams, ListBotsParams, McpError, McpSessionPrincipal,
    McpToolDefinition, MemoryAppendParams, MemoryDeleteParams, MemorySearchParams, OptionalPatch,
    PackageListParams, ProjectGetSettingsParams, ProjectListParams, ProjectUpdateSettingsParams,
    Result, SessionCancelParams, SessionGetParams, SessionListParams, SessionSteerParams,
    SpawnTaskParams, SubagentCancelParams, SubagentSpawnParams, SubagentStatusParams,
    WorkflowDefineParams, WorkflowDeleteParams, WorkflowGetParams, WorkflowListParams,
    WorkflowRunParams, WorkflowRunStatusParams, WriteProjectNoteParams,
};
use bs_proto::{BotId, HlcTimestamp, ProjectId, SessionState};
use bs_storage::{
    append_memory_entry, delete_memory_entry, search_memory, BotRecord, NewAuditLog, ProjectRecord,
    SessionRecord, StoredTrustStatus,
};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Weak};

/// Serializes read-modify-write updates to `project.settings.toml` from MCP tool calls.
static PROJECT_SETTINGS_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

const DEFAULT_GROUP_READ_LIMIT: usize = 50;
const MAX_GROUP_READ_LIMIT: usize = 200;
const DEFAULT_MEMORY_SEARCH_LIMIT: usize = 10;

/// Tool: ask the user for more access (a folder, a network host, an extension request).
pub const TOOL_ACCESS_REQUEST: &str = "access.request";
/// Tool: read the state of an earlier access request.
pub const TOOL_ACCESS_STATUS: &str = "access.status";
/// Tool: list the access requests of the calling Bot (or session).
pub const TOOL_ACCESS_REQUEST_LIST: &str = "access.request_list";
/// Most requests `access.request_list` returns.
const MAX_ACCESS_REQUEST_LIST: usize = 200;
/// Longest final output text that `session.get` returns.
const MAX_SESSION_OUTPUT_CHARS: usize = 20_000;
/// How long `access.request` waits for the user before it answers "pending".
const ACCESS_REQUEST_WAIT: std::time::Duration = std::time::Duration::from_secs(100);

/// Arguments of `access.request`.
#[derive(Debug, Clone, serde::Deserialize)]
struct AccessRequestArgs {
    /// `folder`, `network_host` or `extension`.
    kind: String,
    #[serde(default)]
    path: Option<String>,
    #[serde(default)]
    write: bool,
    #[serde(default)]
    host: Option<String>,
    #[serde(default)]
    port: Option<u16>,
    #[serde(default)]
    extension_id: Option<String>,
    #[serde(default)]
    what: Option<String>,
    #[serde(default)]
    reason: String,
}

/// Arguments of `access.status`.
#[derive(Debug, Clone, serde::Deserialize)]
struct AccessStatusArgs {
    request_id: String,
}

/// Arguments of `access.request_list`.
#[derive(Debug, Clone, Default, serde::Deserialize)]
struct AccessRequestListArgs {
    #[serde(default)]
    status: Option<String>,
    #[serde(default)]
    limit: Option<usize>,
}

fn access_tool_definitions() -> Vec<McpToolDefinition> {
    vec![
        McpToolDefinition {
            name: TOOL_ACCESS_REQUEST.to_owned(),
            description: "Ask the user for more access than your sandbox gives: a folder \
                          outside your workspace (kind `folder`), a network host that was \
                          refused (kind `network_host`), or a request that a sandbox extension \
                          handles (kind `extension`). The user decides in a window you cannot \
                          reach. The call waits up to 100 seconds. After a folder is granted \
                          you are restarted with the same conversation. Paths on the deny list \
                          are never granted.\n\
                          Kind `extension` names the extension in `extension_id` and says in \
                          `what` what you need, in that extension's terms; the user reads it \
                          and decides. Extensions that accept requests: `bundled.sandbox.git` \
                          (a change to the repository's git config), \
                          `bundled.sandbox.toolchain` (toolchain needs such as caches or \
                          registries), and every installed package of kind `sandbox-extension` \
                          that is switched on (its package id; see `package.list`). An \
                          approved request reaches the extension on your next turn. A request \
                          that no active extension handles is denied. List your requests with \
                          `access.request_list`."
                .to_owned(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "kind": { "type": "string", "enum": ["folder", "network_host", "extension"] },
                    "path": { "type": "string", "description": "Absolute folder path (kind `folder`)." },
                    "write": { "type": "boolean", "default": false, "description": "Also ask for write access (kind `folder`)." },
                    "host": { "type": "string", "description": "Host name (kind `network_host`)." },
                    "port": { "type": "integer", "minimum": 1, "maximum": 65535 },
                    "extension_id": { "type": "string", "description": "Sandbox extension that handles the request (kind `extension`)." },
                    "what": { "type": "string", "description": "What you need, in the extension's terms (kind `extension`)." },
                    "reason": { "type": "string", "description": "Why you need it. The user reads this." }
                },
                "required": ["kind", "reason"]
            }),
        },
        McpToolDefinition {
            name: TOOL_ACCESS_STATUS.to_owned(),
            description: "Read the state of an access request that was still pending when \
                          `access.request` returned."
                .to_owned(),
            input_schema: json!({
                "type": "object",
                "properties": { "request_id": { "type": "string" } },
                "required": ["request_id"]
            }),
        },
        McpToolDefinition {
            name: TOOL_ACCESS_REQUEST_LIST.to_owned(),
            description: "List your own access requests, newest first: the requests of your \
                          Bot in this Project (or of this session, when it has no Bot), with \
                          their status (`pending`, `approved`, `denied`, `expired`), the scope \
                          of a grant, the summary the user saw and your reason."
                .to_owned(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "status": { "type": "string", "enum": ["pending", "approved", "denied", "expired"] },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 200, "default": 50 }
                }
            }),
        },
    ]
}

pub(crate) fn parse_args<T: serde::de::DeserializeOwned>(
    arguments: Value,
) -> std::result::Result<T, CallToolResult> {
    let arguments = if arguments.is_null() {
        json!({})
    } else {
        arguments
    };
    serde_json::from_value(arguments).map_err(|e| fail(format!("invalid tool arguments: {e}")))
}

/// Core MCP backend bound (weakly) to the running [`crate::AgentRuntime`].
pub struct CoreRuntimeMcpBackend {
    shared: Weak<RuntimeShared>,
}

impl CoreRuntimeMcpBackend {
    pub(crate) fn new(shared: Weak<RuntimeShared>) -> Self {
        Self { shared }
    }

    fn shared(&self) -> std::result::Result<Arc<RuntimeShared>, CallToolResult> {
        self.shared
            .upgrade()
            .ok_or_else(|| CallToolResult::error("Bot Swarm runtime is shutting down"))
    }

    fn scheduler(&self) -> std::result::Result<Arc<SessionScheduler>, CallToolResult> {
        self.shared()?
            .scheduler()
            .ok_or_else(|| CallToolResult::error("session scheduler is not running"))
    }
}

/// Collapses `Result<CallToolResult, CallToolResult>` (domain errors become `isError` results
/// the agent can read, which is the MCP convention for tool failures).
fn done(res: std::result::Result<CallToolResult, CallToolResult>) -> Result<CallToolResult> {
    Ok(res.unwrap_or_else(|err| err))
}

pub(crate) fn fail(msg: impl std::fmt::Display) -> CallToolResult {
    CallToolResult::error(msg.to_string())
}

/// Replaces every known secret in the text of `result`.
fn scrub_tool_result(
    mut result: CallToolResult,
    scrubber: &bs_vault::SecretScrubber,
) -> CallToolResult {
    for content in &mut result.content {
        match content {
            bs_mcp::McpContent::Text { text } => *text = scrubber.scrub_str(text),
        }
    }
    result
}

pub(crate) fn json_result(value: &Value) -> std::result::Result<CallToolResult, CallToolResult> {
    CallToolResult::json(value).map_err(fail)
}

/// Owner of a group chat channel, read from its id.
#[derive(Debug, Clone, PartialEq, Eq)]
enum ChannelOwner {
    /// `proj:<project_id>:<topic>`: the Project's Bots are members.
    Project(ProjectId),
    /// `global:<topic>`: global Bots are members.
    Global,
}

/// Resolves a channel id to its owner. Ids outside the `proj:` and `global:` namespaces
/// have no owner and are refused (review-3 F14).
fn channel_owner(channel_id: &str) -> std::result::Result<ChannelOwner, CallToolResult> {
    if let Some(rest) = channel_id.strip_prefix("proj:") {
        if let Some((project, topic)) = rest.split_once(':') {
            if !project.is_empty() && !topic.is_empty() {
                return Ok(ChannelOwner::Project(ProjectId::new(project)));
            }
        }
    } else if let Some(topic) = channel_id.strip_prefix("global:") {
        if !topic.is_empty() {
            return Ok(ChannelOwner::Global);
        }
    }
    Err(fail(format!(
        "unknown channel `{channel_id}`: use `proj:<project_id>:<topic>` or `global:<topic>`"
    )))
}

/// The channel id meant by `raw` for a caller in `project` (F3), the same way the app maps
/// short names: `workspace`, `group` and an empty id are the Project's default channel
/// (`proj:<project>:workspace`); any other bare topic (`general`, `#design`) is that topic in
/// the caller's Project, or `global:<topic>` for a session outside any Project. Full ids
/// (`proj:…`, `global:…`) and ids with another namespace are returned unchanged, so the
/// membership check sees them as written.
fn resolve_channel_id(raw: &str, project: Option<&ProjectId>) -> String {
    let trimmed = raw.trim();
    if trimmed.contains(':') {
        return trimmed.to_owned();
    }
    let canonical = canonical_channel_id(trimmed, project);
    if canonical != trimmed {
        return canonical;
    }
    let topic = trimmed.trim_start_matches('#');
    if topic.is_empty() || topic.chars().any(char::is_whitespace) {
        return trimmed.to_owned();
    }
    match project {
        Some(project) => project_channel_id(project, topic),
        None => global_channel_id(topic),
    }
}

fn session_json(rec: &SessionRecord) -> Value {
    json!({
        "session_id": rec.session_id,
        "bot_id": rec.bot_id,
        "project_id": rec.project_id,
        "kind": rec.kind,
        "title": rec.title,
        "state": rec.state,
        "origin_session_id": rec.origin_session_id,
        "worktree_branch": rec.worktree_branch,
        "updated_at_ms": rec.updated_at_ms,
    })
}

fn project_settings_json(project: &ProjectRecord) -> Value {
    json!({
        "project_id": project.project_id,
        "name": project.name,
        "icon": project.manifest.icon,
        "bots": project.manifest.bots,
        "pending_config_trust": project.trust_status != StoredTrustStatus::Trusted,
    })
}

fn is_finished(state: SessionState) -> bool {
    matches!(
        state,
        SessionState::Completed | SessionState::Failed | SessionState::Cancelled
    )
}

impl CoreRuntimeMcpBackend {
    async fn own_bot(
        &self,
        principal: &McpSessionPrincipal,
    ) -> std::result::Result<BotRecord, CallToolResult> {
        let shared = self.shared()?;
        let Some(bot_id) = &principal.bot_id else {
            return Err(fail("this session is not bound to a Bot"));
        };
        let found = shared
            .db
            .bots()
            .find_bot(principal.project_id.as_ref(), bot_id)
            .await
            .map_err(fail)?;
        found.ok_or_else(|| fail(format!("Bot `{bot_id}` is not registered on this node")))
    }

    /// Returns `true` only when both the session principal and the stored, trusted Bot manifest
    /// confirm that the caller is the swarm's coordinator.
    async fn is_verified_coordinator(
        &self,
        principal: &McpSessionPrincipal,
    ) -> std::result::Result<bool, CallToolResult> {
        if !principal.coordinator || principal.bot_id.is_none() {
            return Ok(false);
        }
        let bot = self.own_bot(principal).await?;
        Ok(bot.manifest.coordinator && bot.trust_status == StoredTrustStatus::Trusted)
    }

    /// Loads `session_id` and checks that the caller may use it: a session of the caller's own
    /// Bot in this Project (or the caller's own session for bot-less sessions), or a task that
    /// a session of the caller's Bot gave to another Bot. With [`SessionAccess::Read`], the
    /// coordinator may load every session.
    async fn owned_session(
        &self,
        principal: &McpSessionPrincipal,
        session_id: &bs_proto::SessionId,
        access: SessionAccess,
    ) -> std::result::Result<SessionRecord, CallToolResult> {
        let shared = self.shared()?;
        let rec = shared
            .db
            .sessions()
            .get_session(session_id)
            .await
            .map_err(fail)?
            .ok_or_else(|| fail(format!("session `{session_id}` not found")))?;
        let owned = match &principal.bot_id {
            Some(bot) => {
                (rec.bot_id.as_ref() == Some(bot) && rec.project_id == principal.project_id)
                    || (access == SessionAccess::Read && principal.coordinator)
                    || self.delegated_by(bot, &rec).await?
            }
            None => rec.session_id == principal.session_id,
        };
        if !owned {
            return Err(fail(format!(
                "session `{session_id}` does not belong to this Bot"
            )));
        }
        Ok(rec)
    }

    /// `true` when `rec` is a task of another Bot that a session of `bot` started.
    async fn delegated_by(
        &self,
        bot: &BotId,
        rec: &SessionRecord,
    ) -> std::result::Result<bool, CallToolResult> {
        let Some(origin) = &rec.origin_session_id else {
            return Ok(false);
        };
        if rec.bot_id.as_ref() == Some(bot) {
            return Ok(false);
        }
        let origin = self
            .shared()?
            .db
            .sessions()
            .get_session(origin)
            .await
            .map_err(fail)?;
        Ok(origin.is_some_and(|o| o.bot_id.as_ref() == Some(bot)))
    }

    /// Checks that the caller's session is a member of `channel_id` and returns the channel's
    /// Project. Membership follows the router: a Project's Bots are members of that
    /// Project's channels, and global Bots are members of `global:*` channels. A Project Bot
    /// cannot read or post another Project's channels or the global channels (review-3 F14).
    async fn channel_membership(
        &self,
        principal: &McpSessionPrincipal,
        channel_id: &str,
    ) -> std::result::Result<Option<ProjectId>, CallToolResult> {
        match channel_owner(channel_id)? {
            ChannelOwner::Project(project) => {
                if principal.project_id.as_ref() == Some(&project) {
                    Ok(Some(project))
                } else {
                    Err(fail(format!(
                        "channel `{channel_id}` belongs to another project"
                    )))
                }
            }
            ChannelOwner::Global => {
                // A session outside any Project is global. A session inside a Project is a
                // member only when its Bot is a global Bot working in that Project.
                let member = match (&principal.project_id, &principal.bot_id) {
                    (None, _) => true,
                    (Some(_), Some(_)) => self.own_bot(principal).await?.scope_project_id.is_none(),
                    (Some(_), None) => false,
                };
                if member {
                    Ok(None)
                } else {
                    Err(fail(format!(
                        "channel `{channel_id}` is a global channel; this Project session is not a member"
                    )))
                }
            }
        }
    }
}

impl CoreMcpBackend for CoreRuntimeMcpBackend {
    fn environment_info<'a>(
        &'a self,
        principal: &'a McpSessionPrincipal,
    ) -> BoxFuture<'a, Result<CallToolResult>> {
        Box::pin(async move {
            done(
                async {
                    let project = match &principal.project_id {
                        Some(pid) => self
                            .shared()?
                            .db
                            .projects()
                            .get_project(pid)
                            .await
                            .map_err(fail)?,
                        None => None,
                    };
                    json_result(&json!({
                        "node_id": principal.node_id,
                        "os": std::env::consts::OS,
                        "project_id": principal.project_id,
                        "project_name": project.as_ref().map(|p| &p.name),
                        "project_icon": project.as_ref().and_then(|p| p.manifest.icon.as_ref()),
                        "bot_id": principal.bot_id,
                        "session_id": principal.session_id,
                        "session_kind": principal.session_kind,
                        "default_channel_id": principal
                            .project_id
                            .as_ref()
                            .map(project_workspace_channel_id),
                    }))
                }
                .await,
            )
        })
    }

    fn project_list<'a>(
        &'a self,
        principal: &'a McpSessionPrincipal,
        _params: ProjectListParams,
    ) -> BoxFuture<'a, Result<CallToolResult>> {
        Box::pin(async move { done(self.list_projects(principal).await) })
    }

    fn project_get_settings<'a>(
        &'a self,
        principal: &'a McpSessionPrincipal,
        params: ProjectGetSettingsParams,
    ) -> BoxFuture<'a, Result<CallToolResult>> {
        Box::pin(async move { done(self.get_project_settings(principal, params).await) })
    }

    fn project_update_settings<'a>(
        &'a self,
        principal: &'a McpSessionPrincipal,
        params: ProjectUpdateSettingsParams,
    ) -> BoxFuture<'a, Result<CallToolResult>> {
        Box::pin(async move { done(self.update_project_settings(principal, params).await) })
    }

    fn list_bots<'a>(
        &'a self,
        principal: &'a McpSessionPrincipal,
        _params: ListBotsParams,
    ) -> BoxFuture<'a, Result<CallToolResult>> {
        Box::pin(async move {
            done(
                async {
                    let shared = self.shared()?;
                    if self.is_verified_coordinator(principal).await? {
                        return self.list_all_bots().await;
                    }
                    let bots_repo = shared.db.bots();
                    let mut bots = bots_repo.list_bots_in_scope(None).await.map_err(fail)?;
                    if let Some(pid) = &principal.project_id {
                        // In a Project: its own Bots and the global Bots its trusted
                        // `project.toml` attaches.
                        let attached = shared
                            .db
                            .projects()
                            .get_project(pid)
                            .await
                            .map_err(fail)?
                            .filter(|p| p.trust_status == bs_storage::StoredTrustStatus::Trusted)
                            .map(|p| p.manifest.bots)
                            .unwrap_or_default();
                        bots.retain(|b| attached.contains(&b.bot_id));
                        bots.extend(
                            bots_repo
                                .list_bots_in_scope(Some(pid))
                                .await
                                .map_err(fail)?,
                        );
                    }
                    let items: Vec<Value> = bots
                        .iter()
                        .map(|b| {
                            json!({
                                "bot_id": b.bot_id,
                                "handle": format!("@{}", slug_from_bot_id(&b.bot_id)),
                                "name": b.manifest.name,
                                "role": b.manifest.role,
                                "project_id": b.scope_project_id,
                                "paused": b.paused,
                            })
                        })
                        .collect();
                    json_result(&json!({ "bots": items }))
                }
                .await,
            )
        })
    }

    fn group_chat_read<'a>(
        &'a self,
        principal: &'a McpSessionPrincipal,
        params: GroupChatReadParams,
    ) -> BoxFuture<'a, Result<CallToolResult>> {
        Box::pin(async move {
            done(
                async {
                    let channel_id =
                        resolve_channel_id(&params.channel_id, principal.project_id.as_ref());
                    self.channel_membership(principal, &channel_id).await?;
                    let shared = self.shared()?;
                    let after = match params.after_hlc.as_deref() {
                        Some(raw) => Some(
                            raw.parse::<HlcTimestamp>()
                                .map_err(|e| fail(format!("invalid after_hlc: {e}")))?,
                        ),
                        None => None,
                    };
                    let limit = params
                        .limit
                        .map(|l| l as usize)
                        .unwrap_or(DEFAULT_GROUP_READ_LIMIT)
                        .clamp(1, MAX_GROUP_READ_LIMIT);
                    // Read one row more than asked to learn whether more messages follow.
                    // With a cursor, return the oldest page after it, so a reader that
                    // follows `next_hlc` sees every message; without one, return the newest
                    // page. Both read only `limit + 1` rows (review-3 F15).
                    let repo = shared.db.group_chat();
                    let (page, has_more) = match after.as_ref() {
                        Some(cursor) => {
                            let mut rows = repo
                                .list_group_messages_since_hlc(
                                    &channel_id,
                                    Some(cursor),
                                    Some(limit + 1),
                                )
                                .await
                                .map_err(fail)?;
                            let has_more = rows.len() > limit;
                            rows.truncate(limit);
                            (rows, has_more)
                        }
                        None => {
                            let mut rows = repo
                                .list_group_messages_tail(&channel_id, None, limit + 1)
                                .await
                                .map_err(fail)?;
                            let has_older = rows.len() > limit;
                            if has_older {
                                rows.remove(0);
                            }
                            // Nothing is newer than the tail.
                            (rows, false)
                        }
                    };
                    let next_hlc = page
                        .last()
                        .map(|m| m.hlc.to_string())
                        .or_else(|| params.after_hlc.clone());
                    let messages: Vec<Value> = page
                        .iter()
                        .map(|m| {
                            json!({
                                "message_id": m.msg_id,
                                "hlc": m.hlc.to_string(),
                                "sender_kind": m.sender_kind,
                                "sender_id": m.sender_id,
                                "body": m.body,
                                "mentions": m.mentions,
                                "reply_to_msg_id": m.reply_to_msg_id,
                                "created_at_ms": m.created_at_ms,
                            })
                        })
                        .collect();
                    json_result(&json!({
                        "channel_id": channel_id,
                        "messages": messages,
                        "next_hlc": next_hlc,
                        "has_more": has_more,
                    }))
                }
                .await,
            )
        })
    }

    fn group_chat_post<'a>(
        &'a self,
        principal: &'a McpSessionPrincipal,
        params: GroupChatPostParams,
    ) -> BoxFuture<'a, Result<CallToolResult>> {
        Box::pin(async move {
            done(
                async {
                    let channel_id =
                        resolve_channel_id(&params.channel_id, principal.project_id.as_ref());
                    let project_id = self.channel_membership(principal, &channel_id).await?;
                    let Some(bot_id) = &principal.bot_id else {
                        return Err(fail("only Bot sessions can post to group chat"));
                    };
                    let shared = self.shared()?;
                    let reply_to_msg_id = match params
                        .reply_to_msg_id
                        .as_deref()
                        .map(str::trim)
                        .filter(|id| !id.is_empty())
                    {
                        Some(id) => {
                            // Only a message of the same channel (which the caller may read).
                            let target = shared
                                .db
                                .group_chat()
                                .get_group_message(id)
                                .await
                                .map_err(fail)?;
                            match target {
                                Some(msg) if msg.channel_id == channel_id => Some(msg.msg_id),
                                _ => {
                                    return Err(fail(format!(
                                        "reply_to_msg_id `{id}` is not a message of `{channel_id}`"
                                    )))
                                }
                            }
                        }
                        None => None,
                    };
                    let router = shared
                        .group_chat()
                        .ok_or_else(|| fail("group chat is not running on this node"))?;
                    // The shared router path wakes mentioned Bots (`T3.3`).
                    let outcome = router
                        .post_message_with(
                            GroupChatPost {
                                channel_id: channel_id.clone(),
                                project_id,
                                sender_kind: SenderKind::Bot,
                                sender_id: bot_id.to_string(),
                                body: params.body,
                                reply_to_msg_id,
                            },
                            PostOptions {
                                from_session: Some(principal.session_id.clone()),
                                ..PostOptions::default()
                            },
                        )
                        .await
                        .map_err(fail)?;
                    json_result(&json!({
                        "channel_id": outcome.message.channel_id,
                        "message_id": outcome.message.msg_id,
                        "hlc": outcome.message.hlc.to_string(),
                        "woken_bots": outcome.woken_bots,
                        "woken_sessions": outcome.woken_sessions,
                        "paused_for_turn_limit": outcome.paused_for_turn_limit,
                        "pause_banner": outcome.pause_banner,
                    }))
                }
                .await,
            )
        })
    }

    fn group_chat_ack_no_reply<'a>(
        &'a self,
        principal: &'a McpSessionPrincipal,
        params: GroupChatAckParams,
    ) -> BoxFuture<'a, Result<CallToolResult>> {
        Box::pin(async move {
            done(
                async {
                    let channel_id =
                        resolve_channel_id(&params.channel_id, principal.project_id.as_ref());
                    self.channel_membership(principal, &channel_id).await?;
                    let Some(bot_id) = &principal.bot_id else {
                        return Err(fail("only Bot sessions can acknowledge messages"));
                    };
                    let router = self
                        .shared()?
                        .group_chat()
                        .ok_or_else(|| fail("group chat is not running on this node"))?;
                    let emoji = params.emoji.unwrap_or_else(|| "👍".to_owned());
                    router
                        .ack_no_reply(&channel_id, &params.message_id, bot_id, &emoji)
                        .await
                        .map_err(fail)?;
                    router.note_session_replied(&principal.session_id);
                    json_result(&json!({ "acknowledged": true }))
                }
                .await,
            )
        })
    }

    fn session_spawn_task<'a>(
        &'a self,
        principal: &'a McpSessionPrincipal,
        params: SpawnTaskParams,
    ) -> BoxFuture<'a, Result<CallToolResult>> {
        Box::pin(async move {
            done(
                async {
                    // dispatch_tool_call already enforced chat-only + bound bot (FR-U2: same BotId).
                    let scheduler = self.scheduler()?;
                    let task_id = scheduler
                        .spawn_task_from_chat(
                            &principal.session_id,
                            params.title,
                            params.distilled_brief,
                            params.context_refs,
                            params.isolate_worktree,
                            params.workflow_id,
                        )
                        .await
                        .map_err(fail)?;
                    json_result(&json!({ "task_session_id": task_id, "state": "queued" }))
                }
                .await,
            )
        })
    }

    fn session_list<'a>(
        &'a self,
        principal: &'a McpSessionPrincipal,
        params: SessionListParams,
    ) -> BoxFuture<'a, Result<CallToolResult>> {
        Box::pin(async move {
            done(
                async {
                    let shared = self.shared()?;
                    let other_bot = params
                        .bot_id
                        .as_ref()
                        .filter(|b| principal.bot_id.as_ref() != Some(*b));
                    if let Some(other) = other_bot {
                        if !principal.coordinator {
                            return Err(fail(format!(
                                "only the coordinator may list the sessions of Bot `{other}`"
                            )));
                        }
                    }
                    let records = match &principal.bot_id {
                        Some(_) if other_bot.is_some() => shared
                            .db
                            .sessions()
                            .list_sessions(params.project_id.as_ref(), other_bot)
                            .await
                            .map_err(fail)?,
                        Some(bot) => shared
                            .db
                            .sessions()
                            .list_sessions(principal.project_id.as_ref(), Some(bot))
                            .await
                            .map_err(fail)?
                            .into_iter()
                            .filter(|r| r.project_id == principal.project_id)
                            .collect::<Vec<_>>(),
                        None => shared
                            .db
                            .sessions()
                            .get_session(&principal.session_id)
                            .await
                            .map_err(fail)?
                            .into_iter()
                            .collect(),
                    };
                    let items: Vec<Value> = records
                        .iter()
                        .filter(|r| params.kind.is_none_or(|k| r.kind == k))
                        .filter(|r| params.include_finished || !is_finished(r.state))
                        .map(session_json)
                        .collect();
                    json_result(&json!({ "sessions": items }))
                }
                .await,
            )
        })
    }

    fn session_steer<'a>(
        &'a self,
        principal: &'a McpSessionPrincipal,
        params: SessionSteerParams,
    ) -> BoxFuture<'a, Result<CallToolResult>> {
        Box::pin(async move {
            done(
                async {
                    if params.session_id == principal.session_id {
                        return Err(fail("a session cannot steer itself"));
                    }
                    self.owned_session(principal, &params.session_id, SessionAccess::Control)
                        .await?;
                    self.scheduler()?
                        .steer_session(&params.session_id, params.instruction)
                        .await
                        .map_err(fail)?;
                    json_result(&json!({ "steered": true, "session_id": params.session_id }))
                }
                .await,
            )
        })
    }

    fn session_cancel<'a>(
        &'a self,
        principal: &'a McpSessionPrincipal,
        params: SessionCancelParams,
    ) -> BoxFuture<'a, Result<CallToolResult>> {
        Box::pin(async move {
            done(
                async {
                    let rec = self
                        .owned_session(principal, &params.session_id, SessionAccess::Control)
                        .await?;
                    // A session that already ended is not cancelled again (F1).
                    if is_finished(rec.state) {
                        return json_result(&json!({
                            "cancelled": false,
                            "session_id": params.session_id,
                            "state": rec.state,
                            "message": format!("the session had already ended ({})", rec.state.as_str()),
                        }));
                    }
                    self.scheduler()?
                        .cancel_session(&params.session_id)
                        .await
                        .map_err(fail)?;
                    let state = self
                        .shared()?
                        .db
                        .sessions()
                        .get_session(&params.session_id)
                        .await
                        .map_err(fail)?
                        .map_or(SessionState::Cancelled, |r| r.state);
                    json_result(&json!({
                        "cancelled": true,
                        "session_id": params.session_id,
                        "state": state,
                    }))
                }
                .await,
            )
        })
    }

    fn subagent_spawn<'a>(
        &'a self,
        principal: &'a McpSessionPrincipal,
        params: SubagentSpawnParams,
    ) -> BoxFuture<'a, Result<CallToolResult>> {
        Box::pin(async move {
            done(
                async { crate::subagents::mcp_spawn(&self.shared()?, principal, params).await }
                    .await,
            )
        })
    }

    fn subagent_status<'a>(
        &'a self,
        principal: &'a McpSessionPrincipal,
        params: SubagentStatusParams,
    ) -> BoxFuture<'a, Result<CallToolResult>> {
        Box::pin(async move {
            done(
                self.shared()
                    .and_then(|shared| crate::subagents::mcp_status(&shared, principal, params)),
            )
        })
    }

    fn subagent_cancel<'a>(
        &'a self,
        principal: &'a McpSessionPrincipal,
        params: SubagentCancelParams,
    ) -> BoxFuture<'a, Result<CallToolResult>> {
        Box::pin(async move {
            done(
                self.shared()
                    .and_then(|shared| crate::subagents::mcp_cancel(&shared, principal, params)),
            )
        })
    }

    fn memory_append<'a>(
        &'a self,
        principal: &'a McpSessionPrincipal,
        params: MemoryAppendParams,
    ) -> BoxFuture<'a, Result<CallToolResult>> {
        Box::pin(async move {
            done(
                async {
                    if params.content.trim().is_empty() {
                        return Err(fail("memory content cannot be empty"));
                    }
                    let bot = self.own_bot(principal).await?;
                    let title: String = params
                        .content
                        .lines()
                        .find(|l| !l.trim().is_empty())
                        .unwrap_or("memory")
                        .trim_start_matches('#')
                        .trim()
                        .chars()
                        .take(60)
                        .collect();
                    let mut body = params.content.clone();
                    if !params.tags.is_empty() {
                        body.push_str(&format!("\n\nTags: {}", params.tags.join(", ")));
                    }
                    if let Some(importance) = params.importance {
                        body.push_str(&format!("\nImportance: {importance}/10"));
                    }
                    let path = append_memory_entry(
                        &PathBuf::from(&bot.workspace_path),
                        &principal.session_id,
                        &title,
                        &body,
                    )
                    .await
                    .map_err(fail)?;
                    let file_name = path
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_default();
                    json_result(&json!({ "stored": true, "entry": file_name }))
                }
                .await,
            )
        })
    }

    fn memory_search<'a>(
        &'a self,
        principal: &'a McpSessionPrincipal,
        params: MemorySearchParams,
    ) -> BoxFuture<'a, Result<CallToolResult>> {
        Box::pin(async move {
            done(async {
                let bot = self.own_bot(principal).await?;
                let hits = search_memory(&PathBuf::from(&bot.workspace_path), &params.query)
                    .await
                    .map_err(fail)?;
                let limit = params
                    .limit
                    .map(|l| l as usize)
                    .unwrap_or(DEFAULT_MEMORY_SEARCH_LIMIT)
                    .max(1);
                let items: Vec<Value> = hits
                    .iter()
                    .take(limit)
                    .map(|h| json!({ "entry": h.file_name, "score": h.score, "snippet": h.snippet }))
                    .collect();
                json_result(&json!({ "hits": items }))
            }
            .await)
        })
    }

    fn context_list_mounts<'a>(
        &'a self,
        principal: &'a McpSessionPrincipal,
        params: ContextListMountsParams,
    ) -> BoxFuture<'a, Result<CallToolResult>> {
        Box::pin(async move {
            done(match self.shared() {
                Ok(shared) => {
                    Ok(crate::project_context::tool_list_mounts(shared, principal, params).await)
                }
                Err(err) => Err(err),
            })
        })
    }

    fn context_search<'a>(
        &'a self,
        principal: &'a McpSessionPrincipal,
        params: ContextSearchParams,
    ) -> BoxFuture<'a, Result<CallToolResult>> {
        Box::pin(async move {
            done(match self.shared() {
                Ok(shared) => {
                    Ok(crate::project_context::tool_search(shared, principal, params).await)
                }
                Err(err) => Err(err),
            })
        })
    }

    fn context_read<'a>(
        &'a self,
        principal: &'a McpSessionPrincipal,
        params: ContextReadParams,
    ) -> BoxFuture<'a, Result<CallToolResult>> {
        Box::pin(async move {
            done(match self.shared() {
                Ok(shared) => {
                    Ok(crate::project_context::tool_read(shared, principal, params).await)
                }
                Err(err) => Err(err),
            })
        })
    }

    fn context_write_project_note<'a>(
        &'a self,
        principal: &'a McpSessionPrincipal,
        params: WriteProjectNoteParams,
    ) -> BoxFuture<'a, Result<CallToolResult>> {
        Box::pin(async move {
            done(match self.shared() {
                Ok(shared) => Ok(crate::project_context::tool_write_project_note(
                    shared, principal, params,
                )
                .await),
                Err(err) => Err(err),
            })
        })
    }

    fn workflow_define<'a>(
        &'a self,
        principal: &'a McpSessionPrincipal,
        params: WorkflowDefineParams,
    ) -> BoxFuture<'a, Result<CallToolResult>> {
        Box::pin(async move {
            done(
                async { crate::workflow_tools::define(&self.shared()?, principal, params).await }
                    .await,
            )
        })
    }

    fn workflow_list<'a>(
        &'a self,
        principal: &'a McpSessionPrincipal,
        params: WorkflowListParams,
    ) -> BoxFuture<'a, Result<CallToolResult>> {
        Box::pin(async move {
            done(
                async { crate::workflow_tools::list(&self.shared()?, principal, params).await }
                    .await,
            )
        })
    }

    fn workflow_run<'a>(
        &'a self,
        principal: &'a McpSessionPrincipal,
        params: WorkflowRunParams,
    ) -> BoxFuture<'a, Result<CallToolResult>> {
        Box::pin(async move {
            done(
                async {
                    let scheduler = self.scheduler()?;
                    crate::workflow_tools::run(&self.shared()?, &scheduler, principal, params).await
                }
                .await,
            )
        })
    }

    fn app_request_change<'a>(
        &'a self,
        principal: &'a McpSessionPrincipal,
        params: AppRequestChangeParams,
    ) -> BoxFuture<'a, Result<CallToolResult>> {
        Box::pin(async move {
            done(
                async {
                    let gate = self
                        .shared()?
                        .approval_gate()
                        .ok_or_else(|| fail("the approval gate is not running on this node"))?;
                    let changes = parse_proposed_changes(&params.unified_diff_or_files)?;
                    let outcome = gate
                        .submit_change_request(
                            Some(&principal.session_id),
                            principal.bot_id.as_ref(),
                            &params.target_package_id,
                            &changes,
                            &params.rationale,
                        )
                        .await
                        .map_err(fail)?;
                    let value = serde_json::to_value(&outcome).map_err(fail)?;
                    json_result(&value)
                }
                .await,
            )
        })
    }

    fn group_chat_list_channels<'a>(
        &'a self,
        principal: &'a McpSessionPrincipal,
        _params: GroupChatListChannelsParams,
    ) -> BoxFuture<'a, Result<CallToolResult>> {
        Box::pin(async move { done(self.list_channels(principal).await) })
    }

    fn session_get<'a>(
        &'a self,
        principal: &'a McpSessionPrincipal,
        params: SessionGetParams,
    ) -> BoxFuture<'a, Result<CallToolResult>> {
        Box::pin(async move { done(self.get_session(principal, params).await) })
    }

    fn memory_delete<'a>(
        &'a self,
        principal: &'a McpSessionPrincipal,
        params: MemoryDeleteParams,
    ) -> BoxFuture<'a, Result<CallToolResult>> {
        Box::pin(async move {
            done(
                async {
                    // Only the caller's own Bot workspace.
                    let bot = self.own_bot(principal).await?;
                    let path =
                        delete_memory_entry(&PathBuf::from(&bot.workspace_path), &params.entry)
                            .await
                            .map_err(fail)?;
                    let file_name = path
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_default();
                    json_result(&json!({ "deleted": true, "entry": file_name }))
                }
                .await,
            )
        })
    }

    fn context_list<'a>(
        &'a self,
        principal: &'a McpSessionPrincipal,
        params: ContextListParams,
    ) -> BoxFuture<'a, Result<CallToolResult>> {
        Box::pin(async move {
            done(match self.shared() {
                Ok(shared) => {
                    Ok(crate::project_context::tool_list(shared, principal, params).await)
                }
                Err(err) => Err(err),
            })
        })
    }

    fn context_delete<'a>(
        &'a self,
        principal: &'a McpSessionPrincipal,
        params: ContextDeleteParams,
    ) -> BoxFuture<'a, Result<CallToolResult>> {
        Box::pin(async move {
            done(match self.shared() {
                Ok(shared) => {
                    Ok(crate::project_context::tool_delete(shared, principal, params).await)
                }
                Err(err) => Err(err),
            })
        })
    }

    fn workflow_get<'a>(
        &'a self,
        principal: &'a McpSessionPrincipal,
        params: WorkflowGetParams,
    ) -> BoxFuture<'a, Result<CallToolResult>> {
        Box::pin(async move {
            done(
                async { crate::workflow_tools::get(&self.shared()?, principal, params).await }
                    .await,
            )
        })
    }

    fn workflow_delete<'a>(
        &'a self,
        principal: &'a McpSessionPrincipal,
        params: WorkflowDeleteParams,
    ) -> BoxFuture<'a, Result<CallToolResult>> {
        Box::pin(async move {
            done(
                async { crate::workflow_tools::delete(&self.shared()?, principal, params).await }
                    .await,
            )
        })
    }

    fn workflow_run_status<'a>(
        &'a self,
        principal: &'a McpSessionPrincipal,
        params: WorkflowRunStatusParams,
    ) -> BoxFuture<'a, Result<CallToolResult>> {
        Box::pin(async move {
            done(
                async {
                    crate::workflow_tools::run_status(&self.shared()?, principal, params).await
                }
                .await,
            )
        })
    }

    fn package_list<'a>(
        &'a self,
        _principal: &'a McpSessionPrincipal,
        _params: PackageListParams,
    ) -> BoxFuture<'a, Result<CallToolResult>> {
        Box::pin(async move { done(self.list_packages().await) })
    }

    fn bot_create<'a>(
        &'a self,
        principal: &'a McpSessionPrincipal,
        params: BotCreateParams,
    ) -> BoxFuture<'a, Result<CallToolResult>> {
        Box::pin(async move { done(self.create_bot(principal, params).await) })
    }

    fn bot_delegate_task<'a>(
        &'a self,
        principal: &'a McpSessionPrincipal,
        params: BotDelegateTaskParams,
    ) -> BoxFuture<'a, Result<CallToolResult>> {
        Box::pin(async move { done(self.delegate_task(principal, params).await) })
    }

    fn extra_tools(&self) -> Vec<McpToolDefinition> {
        access_tool_definitions()
    }

    fn extra_tools_for(&self, principal: &McpSessionPrincipal) -> Vec<McpToolDefinition> {
        let mut tools = access_tool_definitions();
        if let Some(shared) = self.shared.upgrade() {
            // Only where the self-dev extension is active for the session's turn.
            if shared.self_update.session_enabled(&principal.session_id) {
                tools.extend(crate::self_update::tools::tool_definitions());
            }
            tools.extend(shared.logic_plugins.tools_for(principal));
        }
        tools
    }

    fn browser_tool<'a>(
        &'a self,
        principal: &'a McpSessionPrincipal,
        tool_name: &'a str,
        arguments: Value,
    ) -> BoxFuture<'a, Result<CallToolResult>> {
        Box::pin(async move {
            done(match self.shared() {
                Ok(shared) => {
                    crate::browser_tools::handle_browser_tool(
                        &shared, principal, tool_name, arguments,
                    )
                    .await
                }
                Err(err) => Err(err),
            })
        })
    }

    fn mcp_tool<'a>(
        &'a self,
        principal: &'a McpSessionPrincipal,
        tool_name: &'a str,
        arguments: Value,
    ) -> BoxFuture<'a, Result<CallToolResult>> {
        Box::pin(async move {
            done(match self.shared() {
                Ok(shared) => {
                    crate::mcp_servers::handle_mcp_tool(&shared, principal, tool_name, arguments)
                        .await
                }
                Err(err) => Err(err),
            })
        })
    }

    fn call_extra_tool<'a>(
        &'a self,
        principal: &'a McpSessionPrincipal,
        name: &'a str,
        arguments: Value,
    ) -> BoxFuture<'a, Result<CallToolResult>> {
        Box::pin(async move {
            match name {
                TOOL_ACCESS_REQUEST => done(self.access_request(principal, arguments).await),
                TOOL_ACCESS_STATUS => done(self.access_status(principal, arguments).await),
                TOOL_ACCESS_REQUEST_LIST => {
                    done(self.access_request_list(principal, arguments).await)
                }
                crate::self_update::TOOL_SELF_UPDATE_REQUEST => match self.shared() {
                    Ok(shared) => done(
                        crate::self_update::tools::request(&shared, principal, arguments).await,
                    ),
                    Err(err) => Ok(err),
                },
                crate::self_update::TOOL_SELF_UPDATE_STATUS => match self.shared() {
                    Ok(shared) => {
                        done(crate::self_update::tools::status(&shared, principal, arguments).await)
                    }
                    Err(err) => Ok(err),
                },
                other => {
                    let shared = match self.shared() {
                        Ok(shared) => shared,
                        Err(err) => return Ok(err),
                    };
                    if !shared.logic_plugins.has_tool(other) {
                        return Err(McpError::MethodNotFound(format!("unknown tool `{other}`")));
                    }
                    // The `PolicyGate` `ToolCall` check ran in `dispatch_tool_call`. Plugin
                    // output goes to an agent: scrub every known secret out of it (`SEC-U3`).
                    let scrubber = (shared.scrubber)();
                    let result = match shared.logic_plugins.call(principal, other, arguments).await
                    {
                        Ok(result) => result,
                        Err(message) => fail(message),
                    };
                    Ok(scrub_tool_result(result, &scrubber))
                }
            }
        })
    }
}

/// What a session tool does with a session: read it, or steer or cancel it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SessionAccess {
    Read,
    Control,
}

impl CoreRuntimeMcpBackend {
    /// `bot.create`: a Bot with at most the caller's privileges, in the caller's Projects.
    async fn create_bot(
        &self,
        principal: &McpSessionPrincipal,
        params: BotCreateParams,
    ) -> std::result::Result<CallToolResult, CallToolResult> {
        let shared = self.shared()?;
        let scheduler = self.scheduler()?;
        let creator = self.own_bot(principal).await?;
        let paths = bs_storage::AppPaths::new(&shared.config.bot_swarm_home);
        let host = crate::bots::BotHost {
            db: &shared.db,
            scheduler: &scheduler,
            world_hub: &shared.world_hub,
            paths: &paths,
        };
        let request = crate::bots::CreateBotRequest {
            bot: bs_core::NewBotRequest {
                name: params.name,
                role: params.role,
                allowed_secrets: params.allowed_secrets,
                max_concurrent_sessions: params.max_concurrent_sessions,
                model: params.model,
                effort: params.effort,
            },
            soul_md: params.soul_md,
            agents_md: params.agents_md,
            project_ids: params.project_ids,
        };
        let created =
            crate::bots::create_bot_for(host, &creator, principal.project_id.as_ref(), request)
                .await
                .map_err(fail)?;
        json_result(&json!({
            "bot_id": created.bot_id,
            "handle": format!("@{}", slug_from_bot_id(&created.bot_id)),
            "name": created.manifest.name,
            "role": created.manifest.role,
            "harness": created.manifest.harness,
            "project_ids": created.project_ids,
            "allowed_secrets": created.manifest.allowed_secrets,
            "max_concurrent_sessions": created.manifest.max_concurrent_sessions,
        }))
    }

    /// `bot.delegate_task`: a task of another Bot for the coordinator's chat.
    async fn delegate_task(
        &self,
        principal: &McpSessionPrincipal,
        params: BotDelegateTaskParams,
    ) -> std::result::Result<CallToolResult, CallToolResult> {
        // The principal says coordinator; the stored, trusted manifest must say so too.
        if !self.own_bot(principal).await?.manifest.coordinator {
            return Err(fail(
                "only the coordinator Bot may give tasks to other Bots",
            ));
        }
        let shared = self.shared()?;
        let project_id = params.project_id.filter(|p| !p.as_str().trim().is_empty());
        let target = shared
            .db
            .bots()
            .find_bot(project_id.as_ref(), &params.bot_id)
            .await
            .map_err(fail)?
            .ok_or_else(|| {
                fail(format!(
                    "Bot `{}` does not exist on this node",
                    params.bot_id
                ))
            })?;
        if let Some(project) = &project_id {
            let attached = target.scope_project_id.as_ref() == Some(project)
                || crate::bots::bot_project_ids(&shared.db, &target)
                    .await
                    .map_err(fail)?
                    .contains(project);
            if !attached {
                return Err(fail(format!(
                    "Bot `{}` is not attached to Project `{project}`; pick one of its Projects \
                     (see `swarm.list_bots`) or no Project",
                    params.bot_id
                )));
            }
        }
        if target.paused {
            return Err(fail(format!(
                "Bot `{}` is paused; the user resumes it in the app",
                params.bot_id
            )));
        }
        let task_id = self
            .scheduler()?
            .delegate_task_from_chat(
                &principal.session_id,
                project_id.clone(),
                params.bot_id.clone(),
                params.title,
                params.brief,
                params.isolate_worktree,
            )
            .await
            .map_err(fail)?;
        json_result(&json!({
            "task_session_id": task_id,
            "bot_id": params.bot_id,
            "project_id": project_id,
            "state": "queued",
        }))
    }

    /// `swarm.list_bots` for the coordinator: every Bot of the node, its Projects, and its
    /// sessions that are not finished.
    async fn list_all_bots(&self) -> std::result::Result<CallToolResult, CallToolResult> {
        let shared = self.shared()?;
        let bots = shared.db.bots().list_all_bots().await.map_err(fail)?;
        let all_projects = shared.db.projects().list_projects().await.map_err(fail)?;
        let project_names: HashMap<&ProjectId, &str> = all_projects
            .iter()
            .map(|p| (&p.project_id, p.name.as_str()))
            .collect();
        let sessions = shared
            .db
            .sessions()
            .list_sessions(None, None)
            .await
            .map_err(fail)?;
        let mut items = Vec::with_capacity(bots.len());
        for bot in &bots {
            let mut project_ids: Vec<ProjectId> = bot.scope_project_id.iter().cloned().collect();
            for project in &all_projects {
                if project.trust_status == StoredTrustStatus::Trusted
                    && project.manifest.has_bot(&bot.bot_id)
                    && !project_ids.contains(&project.project_id)
                {
                    project_ids.push(project.project_id.clone());
                }
            }
            let projects: Vec<Value> = project_ids
                .iter()
                .map(|pid| {
                    json!({
                        "project_id": pid,
                        "name": project_names.get(pid).copied().unwrap_or_else(|| pid.as_str()),
                    })
                })
                .collect();
            let active: Vec<Value> = sessions
                .iter()
                .filter(|s| s.bot_id.as_ref() == Some(&bot.bot_id) && !is_finished(s.state))
                .map(session_json)
                .collect();
            items.push(json!({
                "bot_id": bot.bot_id,
                "handle": format!("@{}", slug_from_bot_id(&bot.bot_id)),
                "name": bot.manifest.name,
                "role": bot.manifest.role,
                "coordinator": bot.manifest.coordinator,
                "project_ids": project_ids,
                "projects": projects,
                "paused": bot.paused,
                "ready": bot.trust_status == StoredTrustStatus::Trusted,
                "active_sessions": active,
            }));
        }
        json_result(&json!({ "bots": items }))
    }

    /// `project.list`: every Project on this node for the coordinator; otherwise the caller's
    /// current Project (or, outside any Project, the trusted Projects the Bot is attached to).
    async fn list_projects(
        &self,
        principal: &McpSessionPrincipal,
    ) -> std::result::Result<CallToolResult, CallToolResult> {
        let shared = self.shared()?;
        let projects = if self.is_verified_coordinator(principal).await? {
            shared.db.projects().list_projects().await.map_err(fail)?
        } else if let Some(pid) = &principal.project_id {
            shared
                .db
                .projects()
                .get_project(pid)
                .await
                .map_err(fail)?
                .into_iter()
                .collect()
        } else if principal.bot_id.is_some() {
            let bot = self.own_bot(principal).await?;
            let attached = crate::bots::bot_project_ids(&shared.db, &bot)
                .await
                .map_err(fail)?;
            shared
                .db
                .projects()
                .list_projects()
                .await
                .map_err(fail)?
                .into_iter()
                .filter(|p| attached.contains(&p.project_id))
                .collect()
        } else {
            Vec::new()
        };
        let items: Vec<Value> = projects.iter().map(project_settings_json).collect();
        json_result(&json!({ "projects": items }))
    }

    /// `project.get_settings`: reads non-security settings (`name`, `icon`) and read-only
    /// metadata (`bots`, `pending_config_trust`) of a Project visible to the caller.
    async fn get_project_settings(
        &self,
        principal: &McpSessionPrincipal,
        params: ProjectGetSettingsParams,
    ) -> std::result::Result<CallToolResult, CallToolResult> {
        let shared = self.shared()?;
        let project_id = params
            .project_id
            .filter(|p| !p.as_str().trim().is_empty())
            .or_else(|| principal.project_id.clone())
            .ok_or_else(|| {
                fail(
                    "specify `project_id` (this session is not in a Project; call `project.list` \
                     to see available Projects)",
                )
            })?;
        let is_coordinator = self.is_verified_coordinator(principal).await?;
        if !is_coordinator {
            let visible = if let Some(current) = &principal.project_id {
                current == &project_id
            } else if principal.bot_id.is_some() {
                let bot = self.own_bot(principal).await?;
                crate::bots::bot_project_ids(&shared.db, &bot)
                    .await
                    .map_err(fail)?
                    .contains(&project_id)
            } else {
                false
            };
            if !visible {
                return Err(fail(format!(
                    "Project `{project_id}` is outside this session's scope"
                )));
            }
        }
        let project = shared
            .db
            .projects()
            .get_project(&project_id)
            .await
            .map_err(fail)?
            .ok_or_else(|| fail(format!("Project `{project_id}` not found")))?;
        json_result(&project_settings_json(&project))
    }

    /// `project.update_settings`: updates non-security settings (`name` and/or `icon`) in
    /// `project.settings.toml`. Never modifies `bots`, `[[context]]` mounts, or `project.toml`
    /// trust status.
    async fn update_project_settings(
        &self,
        principal: &McpSessionPrincipal,
        params: ProjectUpdateSettingsParams,
    ) -> std::result::Result<CallToolResult, CallToolResult> {
        if params.name.is_none() && params.icon.is_unchanged() {
            return Err(fail(
                "specify at least one setting to change (`name` or `icon`)",
            ));
        }
        let project_id = params
            .project_id
            .filter(|p| !p.as_str().trim().is_empty())
            .or_else(|| principal.project_id.clone())
            .ok_or_else(|| {
                fail(
                    "specify `project_id` (this session is not in a Project; call `project.list` \
                     to see available Projects)",
                )
            })?;

        let shared = self.shared()?;
        let scheduler = self.scheduler()?;
        let own_bot = self.own_bot(principal).await?;
        if own_bot.trust_status != StoredTrustStatus::Trusted {
            return Err(fail("your bot.toml waits for the user's approval"));
        }
        let is_coordinator = principal.coordinator && own_bot.manifest.coordinator;
        if !is_coordinator && principal.project_id.as_ref() != Some(&project_id) {
            return Err(fail(format!(
                "only the coordinator may change settings of Project `{project_id}`"
            )));
        }

        let _guard = PROJECT_SETTINGS_LOCK.lock().await;
        let record = shared
            .db
            .projects()
            .get_project(&project_id)
            .await
            .map_err(fail)?
            .ok_or_else(|| fail(format!("Project `{project_id}` not found")))?;
        if !is_coordinator {
            if record.trust_status != StoredTrustStatus::Trusted {
                return Err(fail(format!(
                    "Project `{project_id}` waits for the user's approval"
                )));
            }
            let attached = own_bot.scope_project_id.as_ref() == Some(&project_id)
                || record.manifest.has_bot(&own_bot.bot_id);
            if !attached {
                return Err(fail(format!(
                    "Bot `{}` is not attached to Project `{project_id}`",
                    own_bot.bot_id
                )));
            }
        }

        let previous_name = record.name.clone();
        let previous_icon = record.manifest.icon.clone();
        let mut settings = record.manifest.settings();
        if let Some(name) = params.name {
            settings.name = name;
        }
        if let OptionalPatch::Set(icon) = params.icon {
            settings.icon = icon;
        }
        let saved = crate::project_settings::save_project_settings(
            &shared.db,
            &shared.world_hub,
            &scheduler,
            &project_id,
            settings,
        )
        .await
        .map_err(fail)?;

        let entry = NewAuditLog {
            timestamp_ms: chrono::Utc::now().timestamp_millis(),
            actor: format!("bot:{}", own_bot.bot_id),
            action_kind: "project.update_settings".to_owned(),
            target: project_id.as_str().to_owned(),
            decision: "allow".to_owned(),
            details: json!({
                "name": saved.name,
                "icon": saved.manifest.icon,
                "previous_name": previous_name,
                "previous_icon": previous_icon,
            }),
        };
        if let Err(err) = shared.db.audit().insert_audit_log(&entry).await {
            tracing::warn!(
                error = %err,
                project_id = %project_id,
                "failed to write audit log for project.update_settings"
            );
        }
        json_result(&project_settings_json(&saved))
    }

    /// `group_chat.list_channels`: the caller's Project channels (its default channel always,
    /// others when they have messages) and, for members, the global channels with messages.
    async fn list_channels(
        &self,
        principal: &McpSessionPrincipal,
    ) -> std::result::Result<CallToolResult, CallToolResult> {
        let shared = self.shared()?;
        let default_channel = principal
            .project_id
            .as_ref()
            .map(project_workspace_channel_id);
        let global_member = match (&principal.project_id, &principal.bot_id) {
            (None, _) => true,
            (Some(_), Some(_)) => self.own_bot(principal).await?.scope_project_id.is_none(),
            (Some(_), None) => false,
        };
        let mut channels: Vec<String> = default_channel.iter().cloned().collect();
        for (channel_id, _) in shared.db.group_chat().list_channels().await.map_err(fail)? {
            let visible = match channel_owner(&channel_id) {
                Ok(ChannelOwner::Project(project)) => {
                    principal.project_id.as_ref() == Some(&project)
                }
                Ok(ChannelOwner::Global) => global_member,
                Err(_) => false,
            };
            if visible && !channels.contains(&channel_id) {
                channels.push(channel_id);
            }
        }
        let items: Vec<Value> = channels
            .iter()
            .map(|id| {
                let topic = id.rsplit_once(':').map_or(id.as_str(), |(_, t)| t);
                json!({
                    "channel_id": id,
                    "topic": topic,
                    "scope": if id.starts_with("global:") { "global" } else { "project" },
                    "default": Some(id) == default_channel.as_ref(),
                })
            })
            .collect();
        json_result(&json!({
            "default_channel_id": default_channel,
            "channels": items,
        }))
    }

    /// `session.get`: state and final output of a session of the caller's own Bot.
    async fn get_session(
        &self,
        principal: &McpSessionPrincipal,
        params: SessionGetParams,
    ) -> std::result::Result<CallToolResult, CallToolResult> {
        let rec = self
            .owned_session(principal, &params.session_id, SessionAccess::Read)
            .await?;
        let shared = self.shared()?;
        let last = shared
            .db
            .sessions()
            .list_session_events_tail(&rec.session_id, &["assistant"], 1)
            .await
            .map_err(fail)?
            .pop();
        let scrubber = (shared.scrubber)();
        let mut value = session_json(&rec);
        if let Some(object) = value.as_object_mut() {
            object.insert("created_at_ms".to_owned(), json!(rec.created_at_ms));
            object.insert("finished".to_owned(), json!(is_finished(rec.state)));
            if let Some(event) = last {
                let text = event
                    .payload
                    .get("text")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let total = text.chars().count();
                let clipped: String = text.chars().take(MAX_SESSION_OUTPUT_CHARS).collect();
                object.insert("output".to_owned(), json!(scrubber.scrub_str(&clipped)));
                object.insert(
                    "output_truncated".to_owned(),
                    json!(total > MAX_SESSION_OUTPUT_CHARS),
                );
                let summary = event
                    .payload
                    .get("summary")
                    .and_then(Value::as_str)
                    .map(|s| scrubber.scrub_str(s));
                object.insert("summary".to_owned(), json!(summary));
                object.insert("output_at_ms".to_owned(), json!(event.created_at_ms));
            }
        }
        json_result(&value)
    }

    /// `package.list`: installed packages, without their paths.
    async fn list_packages(&self) -> std::result::Result<CallToolResult, CallToolResult> {
        let gate = self
            .shared()?
            .approval_gate()
            .ok_or_else(|| fail("the approval gate is not running on this node"))?;
        let overlay = gate.overlay().clone();
        let packages = tokio::task::spawn_blocking(move || overlay.resolve_all())
            .await
            .map_err(fail)?
            .map_err(fail)?;
        let items: Vec<Value> = packages
            .iter()
            .map(|p| {
                json!({
                    "id": p.id,
                    "name": p.manifest.name,
                    "description": p.manifest.description,
                    "kind": p.manifest.kind,
                    "version": p.manifest.version.to_string(),
                    "layer": format!("{:?}", p.layer).to_lowercase(),
                })
            })
            .collect();
        json_result(&json!({ "packages": items }))
    }

    /// `access.request_list`: the caller's own requests (its Bot's in its Project, or its
    /// session's when it has no Bot).
    async fn access_request_list(
        &self,
        principal: &McpSessionPrincipal,
        arguments: Value,
    ) -> std::result::Result<CallToolResult, CallToolResult> {
        let shared = self.shared()?;
        let args: AccessRequestListArgs = parse_args(arguments)?;
        let limit = args.limit.unwrap_or(50).clamp(1, MAX_ACCESS_REQUEST_LIST);
        let rows = shared
            .db
            .access()
            .list_requests_of(
                principal.bot_id.as_ref().map(|b| b.as_str()),
                principal.project_id.as_ref().map(|p| p.as_str()),
                principal.session_id.as_str(),
                args.status.as_deref(),
                limit,
            )
            .await
            .map_err(fail)?;
        let items: Vec<Value> = rows
            .iter()
            .map(|r| {
                let request: Value = serde_json::from_str(&r.request_json).unwrap_or(Value::Null);
                json!({
                    "request_id": r.id,
                    "session_id": r.session_id,
                    "request": request,
                    "summary": r.summary,
                    "reason": r.reason,
                    "status": r.status,
                    "grant_scope": r.grant_scope,
                    "created_at_ms": r.created_at_ms,
                    "resolved_at_ms": r.resolved_at_ms,
                })
            })
            .collect();
        json_result(&json!({ "requests": items }))
    }

    async fn access_request(
        &self,
        principal: &McpSessionPrincipal,
        arguments: Value,
    ) -> std::result::Result<CallToolResult, CallToolResult> {
        use crate::access::{request_access, AccessOutcome, AccessSubject, SOURCE_BOT};
        use bs_security::AccessRequest;

        let shared = self.shared()?;
        let args: AccessRequestArgs = parse_args(arguments)?;
        let request = match args.kind.as_str() {
            "folder" | "path" => AccessRequest::Path {
                path: PathBuf::from(
                    args.path
                        .ok_or_else(|| fail("kind `folder` needs `path`"))?,
                ),
                write: args.write,
            },
            "network_host" => AccessRequest::NetworkHost {
                host: args
                    .host
                    .ok_or_else(|| fail("kind `network_host` needs `host`"))?,
                port: args.port,
            },
            "extension" => AccessRequest::Extension {
                extension_id: args
                    .extension_id
                    .ok_or_else(|| fail("kind `extension` needs `extension_id`"))?,
                what: args
                    .what
                    .ok_or_else(|| fail("kind `extension` needs `what`"))?,
            },
            other => {
                return Err(fail(format!(
                    "unknown kind `{other}` (use folder, network_host or extension)"
                )))
            }
        };
        let subject = AccessSubject::new(
            principal.session_id.clone(),
            principal.bot_id.clone(),
            principal.project_id.clone(),
            &principal.trigger_provenance,
        )
        .with_cancel(shared.turn_cancel(&principal.session_id));
        let policy_paths = crate::sandbox_policy::SandboxPolicyPaths::from_config(&shared.config);
        let outcome = request_access(
            &shared.db,
            Some(&shared.security),
            &policy_paths,
            &subject,
            request.clone(),
            &args.reason,
            SOURCE_BOT,
            ACCESS_REQUEST_WAIT,
        )
        .await;

        let message = match (&outcome, &request) {
            (AccessOutcome::Granted { .. }, AccessRequest::Path { path, write }) => {
                // A granted folder is reachable only after the sandbox restarts. A grant that
                // the running sandbox already has needs no restart.
                let applied = shared
                    .applied_path_grants
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .get(&principal.session_id)
                    .is_some_and(|grants| {
                        grants.iter().any(|(granted, granted_write)| {
                            path.starts_with(granted) && (*granted_write || !*write)
                        })
                    });
                if applied {
                    "This folder is already available in your sandbox.".to_owned()
                } else {
                    let note = format!(
                        "The user granted {} access to {}.",
                        if *write { "read and write" } else { "read" },
                        path.display()
                    );
                    // Sent now, while the turn surely runs. The executor lets the agent
                    // record this answer before it restarts the turn.
                    if let Some(sender) = shared
                        .turn_restarts
                        .lock()
                        .unwrap_or_else(|p| p.into_inner())
                        .get(&principal.session_id)
                    {
                        let _ = sender.send(note);
                    }
                    "Granted. Your sandbox restarts in a moment with the new access, and your \
                     conversation continues. Stop here and wait for the restart."
                        .to_owned()
                }
            }
            (AccessOutcome::Granted { .. }, AccessRequest::NetworkHost { host, .. }) => {
                format!("Granted. You can reach {host} now; try the connection again.")
            }
            (AccessOutcome::Granted { .. }, _) => "Granted.".to_owned(),
            (AccessOutcome::Denied { reason }, _) => reason.clone(),
            (AccessOutcome::Pending { request_id }, _) => format!(
                "The user has not answered yet. Continue with other work, or tell the user \
                 that the request waits for an answer in this chat (the approval panel above the \
                 message box). Ask again later with \
                 `access.status` and the request id {request_id}."
            ),
        };
        let mut value = serde_json::to_value(&outcome).map_err(fail)?;
        if let Some(object) = value.as_object_mut() {
            object.insert("message".to_owned(), Value::String(message));
        }
        json_result(&value)
    }

    async fn access_status(
        &self,
        principal: &McpSessionPrincipal,
        arguments: Value,
    ) -> std::result::Result<CallToolResult, CallToolResult> {
        let shared = self.shared()?;
        let args: AccessStatusArgs = parse_args(arguments)?;
        // A session may read only its own requests.
        let owned = shared
            .db
            .access()
            .get_request(&args.request_id)
            .await
            .map_err(fail)?
            .is_some_and(|record| record.session_id == principal.session_id.as_str());
        if !owned {
            return Err(fail("no request of this session has that id"));
        }
        let outcome = crate::access::request_status(&shared.db, &args.request_id)
            .await
            .map_err(fail)?;
        json_result(&serde_json::to_value(&outcome).map_err(fail)?)
    }
}

/// Accepts `{"<rel_path>": "<content>" | null}` or
/// `[{"rel_path"|"path": ..., "new_content"|"content": ... | null}]`.
fn parse_proposed_changes(
    value: &Value,
) -> std::result::Result<Vec<ProposedFileChange>, CallToolResult> {
    let content_of = |v: &Value| -> std::result::Result<Option<String>, CallToolResult> {
        match v {
            Value::Null => Ok(None),
            Value::String(s) => Ok(Some(s.clone())),
            other => Err(fail(format!(
                "file content must be a string or null, got {other}"
            ))),
        }
    };
    match value {
        Value::Object(map) => map
            .iter()
            .map(|(path, content)| {
                Ok(ProposedFileChange {
                    rel_path: path.clone(),
                    new_content: content_of(content)?,
                })
            })
            .collect(),
        Value::Array(items) => items
            .iter()
            .map(|item| {
                let path = item
                    .get("rel_path")
                    .or_else(|| item.get("path"))
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| fail("each change needs `rel_path`"))?;
                let content = item
                    .get("new_content")
                    .or_else(|| item.get("content"))
                    .unwrap_or(&Value::Null);
                Ok(ProposedFileChange {
                    rel_path: path.to_owned(),
                    new_content: content_of(content)?,
                })
            })
            .collect(),
        Value::String(_) => Err(fail(
            "unified diffs are not supported yet; pass a map of package-relative paths to full \
             file contents (null deletes a file)",
        )),
        _ => Err(fail("`unified_diff_or_files` must be an object or array")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn channel_owner_resolves_known_namespaces_only() {
        assert_eq!(
            channel_owner("proj:proj_a:general").ok(),
            Some(ChannelOwner::Project(ProjectId::new("proj_a")))
        );
        assert_eq!(
            channel_owner("global:general").ok(),
            Some(ChannelOwner::Global)
        );
        for bad in [
            "general",
            "proj::general",
            "proj:proj_a",
            "proj:proj_a:",
            "global:",
            "dm:x",
        ] {
            assert!(channel_owner(bad).is_err(), "{bad} must have no owner");
        }
    }
}
