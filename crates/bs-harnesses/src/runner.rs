//! `AgentRunner` trait, normalized `HarnessEvent` telemetry, and hierarchical `HarnessCancelToken` (`T3.5`).

use crate::error::Result;
use bs_mcp::McpSessionPrincipal;
use bs_proto::{ActivityKind, SessionState, SubagentId, TokenUsage, WorldSubagent};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::Arc;
use tokio::sync::{mpsc, watch};

/// Object-safe boxed future returned by [`AgentRunner`] and [`crate::SubagentExecutor`].
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Lightweight hierarchical cancellation token backed by `tokio::sync::watch`.
///
/// Cancelling a parent token immediately propagates to all child tokens created via
/// [`HarnessCancelToken::child_token`], while cancelling a child leaves its parent intact.
#[derive(Clone, Debug)]
pub struct HarnessCancelToken {
    tx: Arc<watch::Sender<bool>>,
    rx: watch::Receiver<bool>,
    parent: Option<Box<HarnessCancelToken>>,
}

impl Default for HarnessCancelToken {
    fn default() -> Self {
        Self::new()
    }
}

impl HarnessCancelToken {
    /// Creates an uncancelled root cancellation token.
    pub fn new() -> Self {
        let (tx, rx) = watch::channel(false);
        Self {
            tx: Arc::new(tx),
            rx,
            parent: None,
        }
    }

    /// Triggers cancellation on this token and all descendant child tokens.
    pub fn cancel(&self) {
        let _ = self.tx.send(true);
    }

    /// Returns `true` if this token or any ancestor token has been cancelled.
    pub fn is_cancelled(&self) -> bool {
        *self.rx.borrow()
            || self
                .parent
                .as_deref()
                .is_some_and(HarnessCancelToken::is_cancelled)
    }

    /// Creates a child token that automatically cancels whenever `self` cancels.
    pub fn child_token(&self) -> Self {
        let (tx, rx) = watch::channel(self.is_cancelled());
        let tx = Arc::new(tx);

        if !self.is_cancelled() {
            if let Ok(handle) = tokio::runtime::Handle::try_current() {
                let mut parent_rx = self.rx.clone();
                let child_tx = Arc::clone(&tx);
                handle.spawn(async move {
                    while !*parent_rx.borrow() {
                        if parent_rx.changed().await.is_err() {
                            return;
                        }
                    }
                    let _ = child_tx.send(true);
                });
            }
        }

        Self {
            tx,
            rx,
            parent: Some(Box::new(self.clone())),
        }
    }

    /// Waits asynchronously until this token (or any ancestor) is cancelled.
    pub async fn cancelled(&mut self) {
        while !self.is_cancelled() {
            if self.rx.changed().await.is_err() {
                break;
            }
        }
    }
}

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
    },
    ToolFinished {
        call_id: String,
        tool_name: String,
        is_error: bool,
    },
    SubagentSpawned(WorldSubagent),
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

/// Input parameters for a single [`AgentRunner::run_turn`] execution.
#[derive(Debug, Clone)]
pub struct TurnRequest {
    pub principal: McpSessionPrincipal,
    /// Harness descriptor (`"api:anthropic/claude-..."`, `"cli:claude"`, etc.).
    pub harness: String,
    pub workspace_root: PathBuf,
    pub system_preamble: String,
    pub prompt: String,
    pub history: Vec<ChatMessage>,
    /// Prior external CLI session ID for `--resume` continuity (`T3.7`).
    pub external_session_id: Option<String>,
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
            history: Vec::new(),
            external_session_id: None,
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
        cancel: HarnessCancelToken,
    ) -> BoxFuture<'a, Result<TurnOutcome>>;
}

/// Maps built-in, Core MCP, and external CLI tool names to [`ActivityKind`] for spatial skins.
pub fn activity_kind_for_tool(
    tool_name: &str,
    arguments: Option<&serde_json::Value>,
) -> ActivityKind {
    // Strip Claude MCP prefix if present (e.g. `mcp__bot-swarm__group_chat.post`).
    let normalized = tool_name
        .strip_prefix("mcp__bot-swarm__")
        .unwrap_or(tool_name);

    match normalized {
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
        | "memory.search"
        | "swarm.environment_info"
        | "swarm.list_bots"
        | "session.list"
        | "subagent.status"
        | "workflow.list"
        // Antigravity `agy` built-in tools.
        | "read_file"
        | "view_file"
        | "list_dir"
        | "find_by_name"
        | "grep_search"
        | "read_url_content"
        | "search_web" => ActivityKind::Reading,

        "fs_edit"
        | "Edit"
        | "Write"
        | "MultiEdit"
        | "NotebookEdit"
        | "context.write_project_note"
        | "memory.append"
        | "workflow.define"
        | "app.request_change"
        | "write_to_file"
        | "replace_file_content"
        | "multi_replace_file_content"
        | "sed_file"
        | "notebook_edit" => ActivityKind::Editing,

        "group_chat.read" | "group_chat.post" | "group_chat.ack_no_reply" => ActivityKind::Chatting,

        // The agent waits for the user's answer in the trusted Access window.
        "access.request" | "access.status" => ActivityKind::WaitingHuman,

        "session.spawn_task" | "session.steer" | "session.cancel" | "subagent.spawn"
        | "subagent.cancel" | "workflow.run" | "Task" | "invoke_subagent" | "browser_subagent" => {
            ActivityKind::Thinking
        }

        "exec" | "Bash" | "command_execution" | "run_command" => classify_exec_activity(arguments),

        _ => ActivityKind::RunningCli,
    }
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
    } else {
        ActivityKind::RunningCli
    }
}
