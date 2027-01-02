//! `AgentRunner` trait, normalized `HarnessEvent` telemetry, and the hierarchical `CancellationToken` (`T3.5`).

use crate::error::Result;
use bs_mcp::McpSessionPrincipal;
use bs_proto::{ActivityKind, SessionState, SubagentId, TokenUsage, WorldSubagent};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use tokio::sync::mpsc;

/// Object-safe boxed future returned by [`AgentRunner`] and [`crate::SubagentExecutor`].
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Hierarchical cancellation token for turns and subagents. It is the same type as
/// `bs_core::CancellationToken`: one implementation for the whole workspace (review-3 OPS-CANCEL).
pub use tokio_util::sync::CancellationToken;

/// Normalized live telemetry events emitted by both Native API and CLI harnesses into the World Graph.
///
/// Text arrives in two forms:
/// - Whole messages: [`HarnessEvent::ThinkingDelta`] (one complete thinking block) and
///   [`HarnessEvent::AssistantMessage`] (one complete assistant message).
/// - Token deltas: [`HarnessEvent::ThinkingTextDelta`] and [`HarnessEvent::AssistantTextDelta`].
///   Consecutive deltas of one channel join with no separator. Any other event (a tool call, a
///   whole message) ends the current streamed message.
///
/// A harness that streamed a message as deltas still ends it with an `AssistantMessage` that
/// holds the same text, so consumers that ignore deltas lose nothing. Consumers that render
/// deltas skip that repeat.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum HarnessEvent {
    ThinkingDelta(String),
    /// Streamed chunk of thinking text (continues the previous chunk).
    ThinkingTextDelta(String),
    /// Streamed chunk of assistant text (continues the previous chunk).
    AssistantTextDelta(String),
    /// Tokens used by one provider request (API harnesses) or one CLI run (CLI harnesses).
    TokenUsage {
        /// Model that used the tokens, when known.
        model: Option<String>,
        usage: TokenUsage,
    },
    ToolStarted {
        call_id: String,
        tool_name: String,
        activity_kind: ActivityKind,
        summary: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        detail: Option<String>,
    },
    ToolFinished {
        call_id: String,
        tool_name: String,
        is_error: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        output: Option<String>,
    },
    SubagentSpawned(WorldSubagent),
    /// A running subagent changed state (for example to `waiting_subagents`).
    SubagentUpdated(WorldSubagent),
    SubagentFinished {
        subagent_id: SubagentId,
        status: SessionState,
    },
    AssistantMessage(String),
    ExternalSessionId(String),
    PermissionPrompt {
        prompt_id: String,
        description: String,
    },
}

/// Conversational role for prior turn messages passed to Native API runners.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChatRole {
    User,
    Assistant,
}

/// A prior message in a multi-turn conversation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatMessage {
    pub role: ChatRole,
    pub content: String,
}

/// A file attached to the user's message of this turn (v1: an image).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TurnAttachment {
    /// `image 1`: the message text calls it `[image 1]`.
    pub label: String,
    /// `image/png`, `image/jpeg`, `image/gif` or `image/webp`.
    pub mime: String,
    /// Size in bytes.
    pub size: u64,
    /// Where the turn finds the file. For a CLI harness, a copy in the session's temp folder,
    /// which the sandboxed CLI can read; for an API harness, the stored file, which the host
    /// reads and sends to the provider.
    pub path: PathBuf,
}

/// Input parameters for a single [`AgentRunner::run_turn`] execution.
#[derive(Debug, Clone)]
pub struct TurnRequest {
    pub principal: McpSessionPrincipal,
    /// Harness descriptor (`"api:anthropic/claude-..."`, `"cli:claude"`, etc.).
    pub harness: String,
    pub workspace_root: PathBuf,
    pub system_preamble: String,
    pub prompt: String,
    /// Files attached to `prompt` (the user's message of a direct chat turn). A CLI harness
    /// lists their paths after the prompt (codex also attaches them with `--image`); an API
    /// harness sends them as image parts of the user message. Their bytes are not scrubbed
    /// for secrets.
    pub attachments: Vec<TurnAttachment>,
    pub history: Vec<ChatMessage>,
    /// Prior external CLI session ID for `--resume` continuity (`T3.7`).
    pub external_session_id: Option<String>,
    /// Model a CLI harness runs (the Bot's `model`). `None`: the CLI's own default.
    pub model: Option<String>,
    /// Reasoning effort of a CLI harness (the Bot's `effort`). `None`: the CLI's own default.
    pub effort: Option<bs_proto::ReasoningEffort>,
    /// Ephemeral `{{BS_SECRET:...}}` lease placeholder for Native API authentication (`T3.6`).
    pub api_secret_lease: Option<String>,
    /// Optional API base URL override (e.g., Ollama or test endpoint).
    pub api_base_url: Option<String>,
    /// Unix socket path for `BS_MCP_SOCK` passed to external CLI harnesses.
    pub mcp_sock_path: Option<PathBuf>,
    /// Per-session bearer token for `BS_MCP_TOKEN` passed to external CLI harnesses.
    pub mcp_token: Option<String>,
    /// Extra environment variables passed into sandboxed command invocations.
    ///
    /// CLI harnesses receive their provider credential here (never in argv).
    pub extra_env: HashMap<String, String>,
    /// Inherited environment variables removed from sandboxed CLI invocations (for example a
    /// host shell's `ANTHROPIC_API_KEY`, so only the credential Bot Swarm injects is used).
    pub env_remove: Vec<String>,
    /// Run the CLI without interactive permission prompts (`claude --permission-mode
    /// bypassPermissions`, `agy --dangerously-skip-permissions`).
    ///
    /// Turns are headless, so a prompt would hang or deny every tool call. Only set this when
    /// the CLI runs inside the OS kernel sandbox, which is then the security boundary.
    pub skip_permission_prompts: bool,
    /// Additional paths explicitly denied inside sandboxed executions.
    pub denied_paths: Vec<PathBuf>,
    /// Whole deny entries that `denied_paths` lists only in part, child by child around the
    /// session's own paths inside them. The security layer refuses every grant inside or around
    /// one of them.
    pub deny_roots: Vec<PathBuf>,
    /// Extra read-only paths granted to sandboxed CLI harnesses (e.g. the CLI's install dir).
    pub extra_readable_paths: Vec<PathBuf>,
    /// Extra read/write paths granted to sandboxed CLI harnesses (e.g. `~/.claude` state).
    pub extra_writable_paths: Vec<PathBuf>,
    /// Paths that stay readable but can never be written, even inside a writable path.
    pub write_denied_paths: Vec<PathBuf>,
    /// `AF_UNIX` sockets the sandboxed CLI may connect to. Every other socket is denied.
    pub unix_socket_connect: Vec<PathBuf>,
    /// Directories in which the sandboxed CLI may create its own `AF_UNIX` sockets.
    pub unix_socket_dirs: Vec<PathBuf>,
    /// Start the CLI with an empty environment: only `extra_env` (and the MCP variables) pass.
    pub clear_env: bool,
    /// Limit the sandbox's network to the loopback interface (proxy mode).
    pub local_network_only: bool,
    /// With `local_network_only`: the loopback ports the CLI may connect to (the session
    /// gateway, granted local services). Every other loopback port is closed.
    pub loopback_ports: Vec<u16>,
    /// Whether sandboxed subprocesses may access the network.
    pub allow_network_in_sandbox: bool,
    /// Safety cap on sequential tool-calling iterations in a single turn.
    pub max_tool_turns: usize,
}

impl TurnRequest {
    /// Creates a [`TurnRequest`] with default limits and empty optional overrides.
    pub fn new(
        principal: McpSessionPrincipal,
        harness: impl Into<String>,
        workspace_root: impl Into<PathBuf>,
        prompt: impl Into<String>,
    ) -> Self {
        Self {
            principal,
            harness: harness.into(),
            workspace_root: workspace_root.into(),
            system_preamble: String::new(),
            prompt: prompt.into(),
            attachments: Vec::new(),
            history: Vec::new(),
            external_session_id: None,
            model: None,
            effort: None,
            api_secret_lease: None,
            api_base_url: None,
            mcp_sock_path: None,
            mcp_token: None,
            extra_env: HashMap::new(),
            env_remove: Vec::new(),
            skip_permission_prompts: false,
            denied_paths: Vec::new(),
            deny_roots: Vec::new(),
            extra_readable_paths: Vec::new(),
            extra_writable_paths: Vec::new(),
            write_denied_paths: Vec::new(),
            unix_socket_connect: Vec::new(),
            unix_socket_dirs: Vec::new(),
            clear_env: false,
            local_network_only: false,
            loopback_ports: Vec::new(),
            allow_network_in_sandbox: false,
            max_tool_turns: 16,
        }
    }
}

/// Final summary returned when [`AgentRunner::run_turn`] completes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TurnOutcome {
    pub final_message: String,
    pub external_session_id: Option<String>,
    pub tool_calls_executed: usize,
    pub cancelled: bool,
}

/// Object-safe async runner abstraction implemented by Native API and CLI harness backends.
pub trait AgentRunner: Send + Sync {
    /// Executes a single turn, streaming [`HarnessEvent`]s and honoring `cancel`.
    fn run_turn<'a>(
        &'a self,
        req: TurnRequest,
        events_tx: mpsc::Sender<HarnessEvent>,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<TurnOutcome>>;
}

/// Strips the Claude CLI MCP prefix (`mcp__bot-swarm__`) and maps known Core MCP namespaces
/// whose `.` separator was sanitized to `_` by an external CLI (`mcp_call` -> `mcp.call`,
/// `context_read` -> `context.read`, `group_chat_post` -> `group_chat.post`).
pub fn normalize_tool_name(tool_name: &str) -> std::borrow::Cow<'_, str> {
    let stripped = tool_name
        .strip_prefix("mcp__bot-swarm__")
        .unwrap_or(tool_name);
    if stripped.contains('.') {
        return std::borrow::Cow::Borrowed(stripped);
    }
    const NAMESPACES: &[&str] = &[
        "group_chat",
        "swarm",
        "project",
        "session",
        "subagent",
        "memory",
        "context",
        "workflow",
        "package",
        "access",
        "browser",
        "mcp",
        "bot",
        "app",
    ];
    for ns in NAMESPACES {
        if let Some(rest) = stripped
            .strip_prefix(ns)
            .and_then(|s| s.strip_prefix('_'))
            .filter(|s| !s.is_empty())
        {
            return std::borrow::Cow::Owned(format!("{ns}.{rest}"));
        }
    }
    std::borrow::Cow::Borrowed(stripped)
}

/// Builds a concise single-line summary for a tool call, suitable for live UI telemetry.
pub fn summarize_tool_call(tool_name: &str, arguments: Option<&serde_json::Value>) -> String {
    let normalized = normalize_tool_name(tool_name);
    let display_name = normalized.as_ref();

    if display_name == "mcp.call" {
        if let Some(args) = arguments {
            let server = args.get("server").and_then(|v| v.as_str());
            let action = args.get("action").and_then(|v| v.as_str());
            match (server, action) {
                (Some(s), Some(a)) if !s.is_empty() && !a.is_empty() => {
                    return truncate_single_line(&format!("{s}:{a}"), 96);
                }
                (_, Some(a)) if !a.is_empty() => {
                    return truncate_single_line(&format!("mcp:{a}"), 96);
                }
                (Some(s), None) if !s.is_empty() => {
                    return truncate_single_line(&format!("mcp:{s}"), 96);
                }
                _ => {}
            }
        }
    }

    let detail = arguments.and_then(|args| {
        args.get("file_path")
            .or_else(|| args.get("path"))
            .or_else(|| args.get("relative_path"))
            .or_else(|| args.get("command"))
            .or_else(|| args.get("cmd"))
            .or_else(|| args.get("program"))
            .or_else(|| args.get("pattern"))
            .or_else(|| args.get("query"))
            .or_else(|| args.get("url"))
            .or_else(|| args.get("channel_id"))
            .or_else(|| args.get("description"))
            .and_then(|v| v.as_str())
    });
    match detail {
        Some(raw) if !raw.trim().is_empty() => {
            let clean = truncate_single_line(raw, 80);
            format!("{display_name}({clean})")
        }
        _ => display_name.to_owned(),
    }
}

fn truncate_single_line(text: &str, max_chars: usize) -> String {
    let collapsed = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut chars = collapsed.chars();
    let head: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{head}…")
    } else {
        head
    }
}

/// Maximum number of characters retained in a tool call's expanded `detail` or `output`.
const MAX_TOOL_DETAIL_CHARS: usize = 16_384;

fn truncate_multiline(text: &str, max_chars: usize) -> String {
    let mut chars = text.chars();
    let head: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{head}\n… (truncated)")
    } else {
        head
    }
}

/// Formats full tool call arguments for expandable inspection in the UI.
///
/// Single-string arguments are rendered raw (preserving newlines without JSON escaping),
/// multi-key objects are rendered as readable `key: value` sections (pretty-printing nested
/// structures), and oversized payloads are safely capped.
pub fn format_tool_call_detail(arguments: Option<&serde_json::Value>) -> Option<String> {
    let args = arguments?;
    let formatted = match args {
        serde_json::Value::Null => return None,
        serde_json::Value::String(s) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                return None;
            }
            s.clone()
        }
        serde_json::Value::Object(map) => {
            if map.is_empty() {
                return None;
            }
            if map.len() == 1 {
                if let Some((_, serde_json::Value::String(s))) = map.iter().next() {
                    if s.trim().is_empty() {
                        return None;
                    }
                    return Some(truncate_multiline(s, MAX_TOOL_DETAIL_CHARS));
                }
            }
            let mut parts = Vec::with_capacity(map.len());
            for (k, v) in map {
                match v {
                    serde_json::Value::String(s) => {
                        if s.contains('\n') {
                            parts.push(format!("{k}:\n{s}"));
                        } else {
                            parts.push(format!("{k}: {s}"));
                        }
                    }
                    serde_json::Value::Object(_) | serde_json::Value::Array(_) => {
                        let pretty =
                            serde_json::to_string_pretty(v).unwrap_or_else(|_| v.to_string());
                        parts.push(format!("{k}:\n{pretty}"));
                    }
                    other => parts.push(format!("{k}: {other}")),
                }
            }
            parts.join("\n")
        }
        serde_json::Value::Array(arr) if arr.is_empty() => return None,
        other => serde_json::to_string_pretty(other).unwrap_or_else(|_| other.to_string()),
    };
    if formatted.trim().is_empty() {
        return None;
    }
    Some(truncate_multiline(&formatted, MAX_TOOL_DETAIL_CHARS))
}

/// Formats a raw tool output or error string for expandable inspection in the UI.
pub fn format_tool_call_output(raw: &str) -> Option<String> {
    let trimmed = raw.trim_end();
    if trimmed.trim().is_empty() {
        return None;
    }
    Some(truncate_multiline(trimmed, MAX_TOOL_DETAIL_CHARS))
}

/// Extracts readable text from a JSON tool result payload (plain string, Claude-style content
/// block array, or arbitrary JSON) for expandable inspection in the UI.
pub fn extract_tool_result_text(value: Option<&serde_json::Value>) -> Option<String> {
    let val = value?;
    match val {
        serde_json::Value::Null => None,
        serde_json::Value::String(s) => format_tool_call_output(s),
        serde_json::Value::Array(items) => {
            let texts: Vec<&str> = items
                .iter()
                .filter_map(|item| {
                    item.as_str()
                        .or_else(|| item.get("text").and_then(|t| t.as_str()))
                })
                .collect();
            if !texts.is_empty() {
                format_tool_call_output(&texts.join("\n"))
            } else if items.is_empty() {
                None
            } else {
                let pretty = serde_json::to_string_pretty(val).unwrap_or_else(|_| val.to_string());
                format_tool_call_output(&pretty)
            }
        }
        other => {
            let pretty = serde_json::to_string_pretty(other).unwrap_or_else(|_| other.to_string());
            format_tool_call_output(&pretty)
        }
    }
}

/// Maps built-in, Core MCP, and external CLI tool names to [`ActivityKind`] for spatial skins.
pub fn activity_kind_for_tool(
    tool_name: &str,
    arguments: Option<&serde_json::Value>,
) -> ActivityKind {
    let normalized = normalize_tool_name(tool_name);

    match normalized.as_ref() {
        "fs_read"
        | "glob"
        | "grep"
        | "Read"
        | "Glob"
        | "Grep"
        | "LS"
        | "context.list_mounts"
        | "context.search"
        | "context.read"
        | "context.list"
        | "memory.search"
        | "swarm.environment_info"
        | "swarm.list_bots"
        | "project.list"
        | "project.get_settings"
        | "session.list"
        | "session.get"
        | "subagent.status"
        | "workflow.list"
        | "workflow.get"
        | "workflow.run_status"
        | "package.list"
        | "access.request_list"
        | "mcp.list_servers"
        | "mcp.list_actions"
        | "mcp.request_status"
        | "browser.open"
        | "browser.navigate"
        | "browser.snapshot"
        | "browser.screenshot"
        | "browser.tabs"
        | "browser.list_downloads"
        | "browser.list_credentials"
        // Antigravity `agy` and Grok `grok` built-in tools.
        | "read_file"
        | "view_file"
        | "list_dir"
        | "find_by_name"
        | "grep_search"
        | "read_url_content"
        | "search_web"
        | "web_search"
        | "web_fetch"
        | "search_tool"
        | "lsp"
        | "get_task_output" => ActivityKind::Reading,

        "fs_edit"
        | "Edit"
        | "Write"
        | "MultiEdit"
        | "NotebookEdit"
        | "context.write_project_note"
        | "context.delete"
        | "memory.append"
        | "memory.delete"
        | "workflow.define"
        | "workflow.delete"
        | "project.update_settings"
        | "app.request_change"
        | "write_to_file"
        | "write_file"
        | "edit_file"
        | "search_replace"
        | "todo_write"
        | "replace_file_content"
        | "multi_replace_file_content"
        | "sed_file"
        | "notebook_edit" => ActivityKind::Editing,

        "group_chat.read"
        | "group_chat.post"
        | "group_chat.ack_no_reply"
        | "group_chat.list_channels" => ActivityKind::Chatting,

        // The agent waits for the user's answer in the trusted approval panel or browser takeover.
        "access.request"
        | "access.status"
        | "browser.request_takeover"
        | "mcp.create_server"
        | "mcp.update_server"
        | "mcp.set_enabled"
        | "mcp.delete_server"
        | "mcp.authorize"
        | "mcp.revoke_auth" => ActivityKind::WaitingHuman,

        // External MCP server calls wait on a remote tool/service response.
        "mcp.call" | "subagent.wait" | "use_tool" => ActivityKind::Waiting,

        "session.spawn_task" | "session.steer" | "session.cancel" | "subagent.spawn"
        | "subagent.cancel" | "workflow.run" | "Task" | "task" | "kill_task"
        | "invoke_subagent" | "browser_subagent" => ActivityKind::Thinking,

        "exec" | "Bash" | "bash" | "command_execution" | "run_command" => {
            classify_exec_activity(arguments)
        }

        _ => ActivityKind::RunningCli,
    }
}

fn is_wait_command(cmd: &str) -> bool {
    let trimmed = cmd.trim();
    let first_word = trimmed.split_whitespace().next().unwrap_or("");
    matches!(first_word, "sleep" | "wait" | "watch")
}

fn classify_exec_activity(arguments: Option<&serde_json::Value>) -> ActivityKind {
    let cmd_text = arguments.and_then(|args| {
        args.get("command")
            .or_else(|| args.get("cmd"))
            .or_else(|| args.get("program"))
            .and_then(|v| v.as_str())
    });

    let Some(cmd) = cmd_text else {
        return ActivityKind::RunningCli;
    };

    let lower = cmd.to_ascii_lowercase();
    if lower.contains("git commit") || lower.contains("git merge") {
        ActivityKind::Committing
    } else if lower.contains("cargo test")
        || lower.contains("pytest")
        || lower.contains("npm test")
        || lower.contains("vitest")
        || lower.contains("jest")
    {
        ActivityKind::Testing
    } else if is_wait_command(&lower) {
        ActivityKind::Waiting
    } else {
        ActivityKind::RunningCli
    }
}
