//! Production [`SessionExecutor`]: runs a Bot's configured harness (`cli:*` inside the kernel
//! sandbox, or `api:*` through the vault HTTP client) and streams its activity into the
//! World Graph.

use crate::config::{binary_readable_paths, dedup_paths, denied_paths_for_bot, find_executable};
use crate::providers::{looks_like_claude_auth_failure, CliCredential, SIGN_IN_HINT};
use crate::runtime::RuntimeShared;
use bs_core::{
    BoxFuture, CancellationToken, CoreError, SessionEventSink, SessionExecutor, SessionTurnContext,
    SessionTurnResult,
};
use bs_harnesses::{
    parse_api_harness_spec, parse_cli_harness_spec, AgentRunner, ApiAgentRunner, ApiProviderKind,
    ChatMessage, ChatRole, CliHarnessConfig, CliHarnessKind, CliHarnessRunner, HarnessError,
    HarnessEvent, TurnOutcome, TurnRequest,
};
use bs_mcp::McpSessionPrincipal;
use bs_proto::{
    ActivityKind, BotId, ProjectId, SessionId, SessionKind, TokenUsage, TriggerProvenance,
};
use bs_storage::{AppPaths, BotRecord, NewSessionEvent, NewTokenUsage, StoredTrustStatus};
use bs_vault::{SecretScrubber, SecretSinkPolicy};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use crate::session_security::TurnGuard;
use tokio::sync::mpsc;

/// Maximum number of live steering restarts within one turn.
const MAX_STEER_RESTARTS: usize = 8;
/// Maximum prior messages replayed to API harnesses.
const MAX_API_HISTORY: usize = 40;
/// Events read per history message: same-role messages merge and some events (streaming
/// leftovers, other system notices) are skipped, so read more events than messages.
const HISTORY_EVENTS_PER_MESSAGE: usize = 8;
/// Lifetime of an API key lease minted for one turn.
const API_LEASE_TTL: Duration = Duration::from_secs(60 * 60);
/// Session event role used to persist external CLI session IDs (`--resume`).
/// Retention keeps the newest event of this role per harness (`bs_storage::retention`).
pub const HARNESS_SESSION_EVENT_ROLE: &str = bs_storage::retention::HARNESS_SESSION_EVENT_ROLE;
/// Time a cancelled, steered or restarted harness gets to stop before its task is aborted.
/// Aborting drops the harness future, and with it the agent's process group.
const HARNESS_STOP_GRACE: Duration = Duration::from_secs(5);
/// Time the agent gets after a granted folder to stop on its own (it is told to), so that its
/// conversation records the tool's answer. After it, the harness is stopped.
const REGRANT_GRACE: Duration = Duration::from_millis(1500);
/// Upper bound for the event forwarder to drain after the harness ended.
const FORWARDER_DRAIN_TIMEOUT: Duration = Duration::from_secs(30);

/// A spawned task that is aborted when the handle is dropped, so a dropped turn future (the
/// scheduler gave up on it) does not leave its harness running.
struct AbortOnDrop<T>(tokio::task::JoinHandle<T>);

impl<T> Drop for AbortOnDrop<T> {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// Waits up to [`HARNESS_STOP_GRACE`] for a harness that was told to stop, then aborts it.
async fn stop_harness<T>(handle: &mut AbortOnDrop<T>, session_id: &SessionId) {
    if tokio::time::timeout(HARNESS_STOP_GRACE, &mut handle.0)
        .await
        .is_err()
    {
        tracing::warn!(
            session_id = %session_id,
            grace_secs = HARNESS_STOP_GRACE.as_secs(),
            "harness did not stop after cancel; aborting it"
        );
        handle.0.abort();
        let _ = tokio::time::timeout(Duration::from_secs(1), &mut handle.0).await;
    }
}

/// Runs real agent harnesses for scheduler turns.
pub struct HarnessSessionExecutor {
    shared: Arc<RuntimeShared>,
}

impl HarnessSessionExecutor {
    pub(crate) fn new(shared: Arc<RuntimeShared>) -> Self {
        Self { shared }
    }
}

impl SessionExecutor for HarnessSessionExecutor {
    fn execute_turn(
        &self,
        ctx: SessionTurnContext,
        cancel: CancellationToken,
    ) -> BoxFuture<'_, bs_core::Result<SessionTurnResult>> {
        Box::pin(run_turn(Arc::clone(&self.shared), ctx, cancel, None))
    }
}

impl HarnessSessionExecutor {
    /// Runs one turn like [`SessionExecutor::execute_turn`], with `harness` (for example
    /// `cli:claude`) in place of the Bot's configured harness. Workflow `agent_prompt` steps
    /// use it for their `harness_or_bot` field.
    pub(crate) async fn execute_turn_with_harness(
        &self,
        ctx: SessionTurnContext,
        cancel: CancellationToken,
        harness: Option<String>,
    ) -> bs_core::Result<SessionTurnResult> {
        run_turn(Arc::clone(&self.shared), ctx, cancel, harness).await
    }
}

/// Watches the repository's git config across one turn.
///
/// The agent may write `.git/config` (branch tracking, remotes). Some config keys name a program
/// that git runs, for example `core.fsmonitor` or a `!` alias. Such a key would run outside the
/// sandbox the next time the user runs git there. The sandbox cannot filter by file content, so
/// the guard compares the risky keys before and after the turn and tells the user about new ones.
struct GitConfigGuard {
    config_path: PathBuf,
    before: Vec<String>,
    events: SessionEventSink,
}

impl GitConfigGuard {
    fn watch(workspace_root: &Path, events: SessionEventSink) -> Option<Self> {
        use bs_security::ExtensionHost;
        let common_dir =
            bs_security::SystemExtensionHost::default().git_common_dir(workspace_root)?;
        let config_path = common_dir.join("config");
        let before = Self::risky_keys(&config_path);
        Some(Self {
            config_path,
            before,
            events,
        })
    }

    fn risky_keys(config_path: &Path) -> Vec<String> {
        std::fs::read_to_string(config_path)
            .map(|text| bs_security::risky_git_config_keys(&text))
            .unwrap_or_default()
    }
}

impl Drop for GitConfigGuard {
    fn drop(&mut self) {
        let added: Vec<String> = Self::risky_keys(&self.config_path)
            .into_iter()
            .filter(|key| !self.before.contains(key))
            .collect();
        if added.is_empty() {
            return;
        }
        tracing::warn!(
            config = %self.config_path.display(),
            keys = %added.join(", "),
            "agent turn added git config keys that run programs"
        );
        self.events.assistant_text(&format!(
            "⚠ Security notice: this turn added git settings that run programs: {}. Git will \
             run them outside the sandbox when you use this repository. Check `{}` before you \
             run git there.",
            added
                .iter()
                .map(|key| format!("`{key}`"))
                .collect::<Vec<_>>()
                .join(", "),
            self.config_path.display()
        ));
    }
}

/// Everything resolved before a harness runs.
struct TurnPlan {
    harness: String,
    runner: Arc<dyn AgentRunner>,
    request: TurnRequest,
    /// Brokers that must run until the turn ends.
    guards: Vec<TurnGuard>,
    /// Notices about what the Bot can do in this sandbox. Logged, not posted to the chat.
    notices: Vec<String>,
}

/// Lets the access-request tool restart the running CLI turn of a session, so that a folder
/// the user just granted becomes reachable. Removed when the turn ends.
struct RestartGuard {
    shared: Arc<RuntimeShared>,
    session_id: SessionId,
}

impl RestartGuard {
    fn register(
        shared: &Arc<RuntimeShared>,
        session_id: &SessionId,
    ) -> (Self, mpsc::UnboundedReceiver<String>) {
        let (tx, rx) = mpsc::unbounded_channel();
        shared
            .turn_restarts
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert(session_id.clone(), tx);
        (
            Self {
                shared: Arc::clone(shared),
                session_id: session_id.clone(),
            },
            rx,
        )
    }
}

impl Drop for RestartGuard {
    fn drop(&mut self) {
        self.shared
            .turn_restarts
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(&self.session_id);
        self.shared
            .applied_path_grants
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(&self.session_id);
    }
}

/// Writes each security notice of the sandbox to the log, once per Bot (or session) and app
/// run. These notices describe what the Bot can do in its sandbox; they are not posted to the
/// chat. (The warning of [`GitConfigGuard`] is posted: it reports a change made by a turn.)
fn log_notices(shared: &RuntimeShared, ctx: &SessionTurnContext, notices: &[String]) {
    let owner = ctx
        .bot_id
        .as_ref()
        .map(|b| b.as_str().to_owned())
        .unwrap_or_else(|| ctx.session_id.as_str().to_owned());
    for notice in notices {
        let first_time = shared
            .notices_logged
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert(format!("{owner}\n{notice}"));
        if first_time {
            tracing::info!(%owner, session_id = %ctx.session_id, %notice, "security notice");
        }
    }
}

/// Publishes the cancel token of a running turn in [`RuntimeShared::turn_cancels`] while the
/// turn lives, so access requests made during the turn can stop waiting when it is cancelled.
struct TurnCancelGuard {
    shared: Arc<RuntimeShared>,
    session_id: SessionId,
}

impl TurnCancelGuard {
    fn register(
        shared: &Arc<RuntimeShared>,
        session_id: &SessionId,
        cancel: &CancellationToken,
    ) -> Self {
        shared
            .turn_cancels
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert(session_id.clone(), cancel.clone());
        Self {
            shared: Arc::clone(shared),
            session_id: session_id.clone(),
        }
    }
}

impl Drop for TurnCancelGuard {
    fn drop(&mut self) {
        self.shared
            .turn_cancels
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(&self.session_id);
    }
}

impl RuntimeShared {
    /// Cancel token of the session's running turn, if one runs.
    pub(crate) fn turn_cancel(&self, session_id: &SessionId) -> Option<CancellationToken> {
        self.turn_cancels
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(session_id)
            .cloned()
    }
}

/// A user-visible reason the turn cannot run (becomes a `Failed` result, never an `Err`).
pub(crate) struct Blocked(pub(crate) String);

/// The output scrubber for a turn. Refuses the turn when the scrubber misses a stored secret
/// that could not be read (review-3 S-M13): the agent's output would not be redacted for it.
pub(crate) fn turn_scrubber(
    shared: &RuntimeShared,
) -> std::result::Result<Arc<SecretScrubber>, Blocked> {
    let scrubber = (shared.scrubber)();
    match scrubber.incomplete() {
        Some(reason) => Err(Blocked(format!(
            "Agent run refused: {reason}. Unlock the vault or Keychain (or remove the secret) \
             and try again."
        ))),
        None => Ok(scrubber),
    }
}

async fn run_turn(
    shared: Arc<RuntimeShared>,
    ctx: SessionTurnContext,
    cancel: CancellationToken,
    harness_override: Option<String>,
) -> bs_core::Result<SessionTurnResult> {
    let session_id = ctx.session_id.clone();
    let result = run_turn_inner(Arc::clone(&shared), ctx, cancel, harness_override).await;
    // When the Bot finishes its turn, suspend any sandboxed browser tabs owned by this session
    // (sealing cookies/storage and shutting down Chromium to free resources; profiles in user
    // takeover or shared with another active turn are left running).
    if let Some(browser) = shared.browser.as_ref() {
        browser.suspend_session(session_id.as_str()).await;
    }
    result
}

async fn run_turn_inner(
    shared: Arc<RuntimeShared>,
    ctx: SessionTurnContext,
    cancel: CancellationToken,
    harness_override: Option<String>,
) -> bs_core::Result<SessionTurnResult> {
    if cancel.is_cancelled() {
        return Err(CoreError::Cancelled);
    }
    let _cancel_guard = TurnCancelGuard::register(&shared, &ctx.session_id, &cancel);

    // The steering channel leaves the context, so that the context can be borrowed again when
    // the turn is planned a second time (after a folder grant).
    let mut ctx = ctx;
    let mut steer_rx = {
        let (_closed_tx, closed_rx) = mpsc::unbounded_channel();
        std::mem::replace(&mut ctx.steer_rx, closed_rx)
    };

    let plan = match plan_turn(&shared, &ctx, harness_override.as_deref()).await {
        Ok(plan) => plan,
        Err(Blocked(reason)) => {
            tracing::warn!(session_id = %ctx.session_id, %reason, "agent turn blocked");
            return Ok(SessionTurnResult::failed(reason));
        }
    };
    log_notices(&shared, &ctx, &plan.notices);
    let TurnPlan {
        harness,
        mut runner,
        mut request,
        guards,
        ..
    } = plan;
    // Brokers of the current sandbox. Replaced when the turn is planned again.
    let mut _broker_guards = guards;

    // Warn the user when this turn adds a git config key that runs a program (see the guard).
    let _git_config_guard = GitConfigGuard::watch(&request.workspace_root, ctx.events.clone());

    // Per-turn Core MCP bearer token (revoked when the turn ends).
    let _token_guard = McpTokenGuard::register(&shared, &request);
    if let Some(guard) = &_token_guard {
        request.mcp_sock_path = Some(guard.socket_path.clone());
        request.mcp_token = Some(guard.token.clone());
    }
    let (_restart_guard, mut restart_rx) = RestartGuard::register(&shared, &ctx.session_id);
    // Every secret lease of this session (API key, Bot secrets) ends with the turn.
    let _lease_revoker = shared.leases.as_ref().map(|leases| {
        crate::bot_secrets::LeaseRevoker::new(Arc::clone(leases), ctx.session_id.clone())
    });

    ctx.events.activity(ActivityKind::Thinking);

    let original_prompt = request.prompt.clone();
    let mut steer_open = true;
    let mut steering: Vec<String> = Vec::new();

    for _attempt in 0..=MAX_STEER_RESTARTS {
        let harness_cancel = CancellationToken::new();
        let (events_tx, events_rx) = mpsc::channel::<HarnessEvent>(256);
        let mut forwarder = AbortOnDrop(tokio::spawn(forward_events(
            Arc::clone(&shared),
            ctx.events.clone(),
            UsageScope {
                harness: harness.clone(),
                bot_id: request.principal.bot_id.clone(),
                project_id: request.principal.project_id.clone(),
            },
            events_rx,
        )));

        // Subagents spawned during this attempt run with its runner and request, and end
        // with it (the guard cancels and forgets them).
        let active_turn = crate::subagents::ActiveTurnGuard::register(
            &shared,
            &ctx.session_id,
            crate::subagents::ActiveTurn {
                runner: Arc::clone(&runner),
                request: request.clone(),
                cancel: harness_cancel.clone(),
                events_tx: events_tx.clone(),
            },
        );

        let turn_runner = Arc::clone(&runner);
        let run_req = request.clone();
        let run_cancel = harness_cancel.clone();
        let mut run_handle = AbortOnDrop(tokio::spawn(async move {
            turn_runner.run_turn(run_req, events_tx, run_cancel).await
        }));

        let step = loop {
            tokio::select! {
                joined = &mut run_handle.0 => {
                    break Step::Finished(joined.unwrap_or_else(|join_err| {
                        Err(HarnessError::ToolExecution(format!("harness task aborted: {join_err}")))
                    }));
                }
                _ = cancel.cancelled() => {
                    harness_cancel.cancel();
                    stop_harness(&mut run_handle, &ctx.session_id).await;
                    break Step::Cancelled;
                }
                steer = steer_rx.recv(), if steer_open => {
                    match steer {
                        Some(instruction) => {
                            harness_cancel.cancel();
                            stop_harness(&mut run_handle, &ctx.session_id).await;
                            break Step::Steered(instruction);
                        }
                        None => steer_open = false,
                    }
                }
                Some(note) = restart_rx.recv() => {
                    if tokio::time::timeout(REGRANT_GRACE, &mut run_handle.0).await.is_err() {
                        harness_cancel.cancel();
                        stop_harness(&mut run_handle, &ctx.session_id).await;
                    }
                    break Step::Regranted(note);
                }
            }
        };
        // The agent can stop before the restart note is read. The grant still restarts it.
        let step = match step {
            Step::Finished(result) if !cancel.is_cancelled() => match restart_rx.try_recv() {
                Ok(note) => Step::Regranted(note),
                Err(_) => Step::Finished(result),
            },
            other => other,
        };

        drop(active_turn);
        drop(run_handle);
        let captured_external_id = match tokio::time::timeout(
            FORWARDER_DRAIN_TIMEOUT,
            &mut forwarder.0,
        )
        .await
        {
            Ok(joined) => joined.unwrap_or(None),
            Err(_) => {
                tracing::warn!(session_id = %ctx.session_id, "event forwarder did not drain; aborting it");
                None
            }
        };
        drop(forwarder);
        if let Some(ext) = captured_external_id {
            request.external_session_id = Some(ext);
        }

        match step {
            Step::Cancelled => return Err(CoreError::Cancelled),
            Step::Finished(Err(HarnessError::Cancelled)) if cancel.is_cancelled() => {
                return Err(CoreError::Cancelled);
            }
            Step::Finished(Ok(outcome)) if outcome.cancelled => {
                return Err(CoreError::Cancelled);
            }
            Step::Finished(Ok(outcome)) => {
                return Ok(map_outcome(&harness, outcome));
            }
            Step::Finished(Err(err)) => {
                return Ok(SessionTurnResult::failed(describe_harness_error(
                    &harness, &err,
                )));
            }
            Step::Regranted(note) => {
                // A running sandbox cannot be widened. Stop the old brokers, plan the turn
                // again with the new grants, and resume the same CLI conversation.
                tracing::info!(session_id = %ctx.session_id, "restarting turn with new access");
                _broker_guards = Vec::new();
                let replanned = match plan_turn(&shared, &ctx, harness_override.as_deref()).await {
                    Ok(plan) => plan,
                    Err(Blocked(reason)) => return Ok(SessionTurnResult::failed(reason)),
                };
                let resume = request.external_session_id.take();
                runner = replanned.runner;
                _broker_guards = replanned.guards;
                request = replanned.request;
                if resume.is_some() {
                    request.external_session_id = resume;
                }
                if let Some(guard) = &_token_guard {
                    request.mcp_sock_path = Some(guard.socket_path.clone());
                    request.mcp_token = Some(guard.token.clone());
                }
                ctx.events
                    .assistant_text(&format!("↪ Sandbox restarted: {note}"));
                request.prompt = regranted_prompt(
                    &original_prompt,
                    &note,
                    request.external_session_id.is_some(),
                );
            }
            Step::Steered(instruction) => {
                tracing::info!(session_id = %ctx.session_id, "restarting turn with live steering");
                ctx.events
                    .assistant_text(&format!("↪ Steering applied: {instruction}"));
                steering.push(instruction);
                request.prompt = steered_prompt(
                    &original_prompt,
                    &steering,
                    request.external_session_id.is_some(),
                );
            }
        }
    }

    Ok(SessionTurnResult::failed(format!(
        "Turn stopped after {MAX_STEER_RESTARTS} steering restarts"
    )))
}

enum Step {
    Finished(bs_harnesses::Result<TurnOutcome>),
    Cancelled,
    Steered(String),
    /// The user granted new access; the note says what.
    Regranted(String),
}

fn regranted_prompt(original: &str, note: &str, resuming: bool) -> String {
    if resuming {
        // The CLI conversation already holds the original request.
        format!(
            "The user answered your access request: {note} Your sandbox was restarted with \
             that access. Continue the original request."
        )
    } else {
        format!("{original}\n\n## Access granted by the user\n{note}")
    }
}

fn steered_prompt(original: &str, steering: &[String], resuming: bool) -> String {
    let guidance = steering
        .iter()
        .map(|s| format!("- {s}"))
        .collect::<Vec<_>>()
        .join("\n");
    if resuming {
        // The CLI conversation already holds the original request; only add the guidance.
        format!(
            "The user interrupted you with new guidance. Take it into account and continue the \
             original request.\n\n## Live steering from the user\n{guidance}"
        )
    } else {
        format!("{original}\n\n## Live steering from the user\n{guidance}")
    }
}

fn map_outcome(harness: &str, outcome: TurnOutcome) -> SessionTurnResult {
    let text = outcome.final_message.trim();
    if text.is_empty() {
        if outcome.tool_calls_executed == 0 {
            return SessionTurnResult::failed(format!(
                "`{harness}` finished without producing any output"
            ));
        }
        return SessionTurnResult::completed(format!(
            "(Finished after {} tool call(s) without a final message.)",
            outcome.tool_calls_executed
        ));
    }
    SessionTurnResult::completed(outcome.final_message)
}

fn describe_harness_error(harness: &str, err: &HarnessError) -> String {
    let text = err.to_string();
    if is_sandbox_apply_failure(&text) {
        return format!(
            "Agent run blocked: the OS kernel sandbox could not be applied ({}). Bot Swarm \
             fails closed and does not run agents unsandboxed.",
            text.trim()
        );
    }
    if let HarnessError::Sandbox(bs_sandbox::SandboxError::SpawnFailed { program, source }) = err {
        return format!("Could not start `{harness}` (`{program}`): {source}");
    }
    if harness == "cli:claude" && looks_like_claude_auth_failure(&text) {
        return format!(
            "`{harness}` could not authenticate: {}. Sign in to Claude again in {SIGN_IN_HINT}.",
            text.trim().trim_end_matches('.')
        );
    }
    if text.contains("exited with status signal") {
        return format!(
            "`{harness}` failed: {} (the process was killed by a signal; if this repeats with no \
             output, the OS sandbox may be rejecting it)",
            text.trim()
        );
    }
    format!("`{harness}` failed: {}", text.trim())
}

fn is_sandbox_apply_failure(text: &str) -> bool {
    text.contains("sandbox_apply")
        || (text.contains("sandbox_init") && text.contains("Operation not permitted"))
        || text.contains("sandbox-exec: ")
}

/// Resolves the Bot, harness, workspace, sandbox paths, and runner for a turn.
async fn plan_turn(
    shared: &Arc<RuntimeShared>,
    ctx: &SessionTurnContext,
    harness_override: Option<&str>,
) -> std::result::Result<TurnPlan, Blocked> {
    let session = shared
        .db
        .sessions()
        .get_session(&ctx.session_id)
        .await
        .map_err(|e| Blocked(format!("Could not load session: {e}")))?;
    let provenance = session
        .as_ref()
        .and_then(|s| s.trigger_provenance.clone())
        .unwrap_or(TriggerProvenance::UserInteractive);

    let bot = match &ctx.bot_id {
        Some(bot_id) => Some(load_bot(shared, ctx.project_id.as_ref(), bot_id).await?),
        None => None,
    };

    let raw_harness = harness_override
        .map(ToOwned::to_owned)
        .or_else(|| bot.as_ref().map(|b| b.manifest.harness.clone()))
        .unwrap_or_else(|| shared.config.default_harness.clone());
    let harness = normalize_harness(&raw_harness)?;
    // The UI shows the logo of the agent that runs the session.
    ctx.events.harness(&harness);
    // Before anything runs: every stored secret must be redactable from the output.
    turn_scrubber(shared)?;

    let bot_workspace = bot
        .as_ref()
        .map(|b| PathBuf::from(&b.workspace_path))
        .filter(|p| p.is_dir());
    let workspace_root = resolve_workspace_root(shared, ctx, bot_workspace.as_deref()).await?;

    let principal = McpSessionPrincipal {
        node_id: ctx.node_id.clone(),
        project_id: ctx.project_id.clone(),
        bot_id: ctx.bot_id.clone(),
        session_id: ctx.session_id.clone(),
        session_kind: ctx.kind,
        trigger_provenance: provenance,
        subagent_id: None,
        coordinator: bot.as_ref().is_some_and(|b| b.manifest.coordinator),
    };

    let mut request = TurnRequest::new(
        principal,
        harness.clone(),
        workspace_root.clone(),
        ctx.input_prompt.clone(),
    );
    request.system_preamble = ctx.system_context.clone();
    request.external_session_id =
        previous_external_session(shared, &ctx.session_id, &harness).await;
    // The files of the user's message travel beside the prompt; the prompt stays the user's
    // text, so the history reload below still finds it.
    request.attachments = crate::turn_attachments::stored_turn_attachments(
        &shared.config.bot_swarm_home,
        &ctx.session_id,
        &ctx.attachments,
    )
    .map_err(|e| Blocked(format!("Could not use the attached files: {e}")))?;

    if harness.starts_with("cli:") {
        // The Bot's model and reasoning level go with the Bot's own harness. A turn that runs
        // on another harness (a workflow step) uses that CLI's defaults.
        if let Some(manifest) = bot.as_ref().map(|b| &b.manifest) {
            if normalize_harness(&manifest.harness).ok().as_deref() == Some(harness.as_str()) {
                request.model = match manifest.model.as_deref() {
                    Some(raw) => Some(
                        bs_harnesses::validate_model_id(raw)
                            .map_err(|e| Blocked(format!("bot.toml `model`: {e}")))?
                            .to_owned(),
                    ),
                    None => None,
                };
                request.effort = manifest.effort;
            }
        }
        let runner = plan_cli(
            shared,
            &mut request,
            &harness,
            bot_workspace.as_deref(),
            &workspace_root,
        )
        .await?;
        // User deny list (read fresh every turn) and the CLI run mode (full access by default,
        // only inside the kernel sandbox).
        crate::sandbox_policy::apply_to_cli_turn(
            shared,
            &mut request,
            bot.as_ref().map(|b| &b.manifest),
            bot_workspace.as_deref(),
            &workspace_root,
        )
        .await
        .map_err(Blocked)?;
        // Last step: the security layer sees the complete deny list and closes everything that
        // no extension opened.
        let secured = crate::session_security::apply_security_layer(
            shared,
            &mut request,
            bot.as_ref().map(|b| b.manifest.name.as_str()),
            bot.as_ref()
                .map(|b| b.manifest.allowed_secrets.as_slice())
                .unwrap_or_default(),
        )
        .await
        .map_err(Blocked)?;
        return Ok(TurnPlan {
            harness,
            runner,
            request,
            guards: secured.guards,
            notices: secured.notices,
        });
    }

    // api:<provider>/<model>
    let runner = plan_api(shared, &mut request, &harness, bot.as_ref(), ctx).await?;
    Ok(TurnPlan {
        harness,
        runner,
        request,
        guards: Vec::new(),
        notices: Vec::new(),
    })
}

pub(crate) async fn load_bot(
    shared: &RuntimeShared,
    project_id: Option<&ProjectId>,
    bot_id: &BotId,
) -> std::result::Result<BotRecord, Blocked> {
    let found = shared
        .db
        .bots()
        .find_bot(project_id, bot_id)
        .await
        .map_err(|e| Blocked(format!("Could not load Bot `{bot_id}`: {e}")))?;
    let Some(bot) = found else {
        return Err(Blocked(format!(
            "Bot `{bot_id}` is not registered on this node"
        )));
    };
    // A global Bot works only in the Projects that list it (`project.settings.toml` `bots`)
    // and whose `project.toml` is trusted.
    if let (Some(project_id), None) = (project_id, &bot.scope_project_id) {
        ensure_bot_attached(shared, project_id, bot_id).await?;
    }
    if bot.trust_status != StoredTrustStatus::Trusted {
        return Err(Blocked(format!(
            "Bot `{bot_id}` has configuration changes that are not approved yet \
             (`bot.toml` trust status: {:?}). Approve them before it can run.",
            bot.trust_status
        )));
    }
    check_bot_toml_on_disk(shared, &bot).await?;
    if bot.paused {
        return Err(Blocked(format!("Bot `{bot_id}` is paused")));
    }
    Ok(bot)
}

/// Refuses a turn of a global Bot in a Project that does not attach it (the stored
/// `project.settings.toml` `bots`), or whose `project.toml` waits for the user's approval.
async fn ensure_bot_attached(
    shared: &RuntimeShared,
    project_id: &ProjectId,
    bot_id: &BotId,
) -> std::result::Result<(), Blocked> {
    let project = shared
        .db
        .projects()
        .get_project(project_id)
        .await
        .map_err(|e| Blocked(format!("Could not load project `{project_id}`: {e}")))?;
    match project {
        None => Err(Blocked(format!(
            "Project `{project_id}` is not registered on this node"
        ))),
        Some(p) if p.trust_status != StoredTrustStatus::Trusted => Err(Blocked(format!(
            "Project `{project_id}` has configuration changes that are not approved yet \
             (`project.toml`). Approve them before its Bots can run."
        ))),
        Some(p) if !p.manifest.has_bot(bot_id) => Err(Blocked(format!(
            "Bot `{bot_id}` is not attached to project `{project_id}`. Add it to the \
             project's Bots first (project.settings.toml `bots`)."
        ))),
        Some(_) => Ok(()),
    }
}

/// Checks the Bot's `bot.toml` on disk against its pinned hash before every turn (`SEC-S2`).
///
/// The config watcher can miss events (for example while the app was not running), so the stored
/// trust status alone is not enough. A changed file moves the Bot to `PendingConfigTrust`; a
/// missing or unreadable file only blocks the turn.
async fn check_bot_toml_on_disk(
    shared: &RuntimeShared,
    bot: &BotRecord,
) -> std::result::Result<(), Blocked> {
    let trust = crate::config_watch::check_config_file(
        &shared.db,
        &crate::config_watch::bot_toml_path(bot),
    )
    .await;
    if trust.is_trusted() {
        return Ok(());
    }
    if matches!(
        trust,
        crate::config_watch::ConfigFileTrust::New { .. }
            | crate::config_watch::ConfigFileTrust::Modified { .. }
    ) {
        let scheduler = shared.scheduler();
        if let Err(err) = crate::config_watch::mark_bot_pending(
            &shared.db,
            &shared.world_hub,
            scheduler.as_deref(),
            bot,
            &trust,
        )
        .await
        {
            tracing::warn!(bot_id = %bot.bot_id, error = %err, "could not mark Bot pending config trust");
        }
    }
    Err(Blocked(format!(
        "Bot `{}` has configuration changes that are not approved yet (`bot.toml` {}). \
         Approve them before it can run.",
        bot.bot_id,
        trust.describe()
    )))
}

/// Accepts `claude`/`codex`/`agy`/`grok`, `cli:<name>`, and `api:<provider>/<model>`.
fn normalize_harness(raw: &str) -> std::result::Result<String, Blocked> {
    let trimmed = raw.trim();
    if trimmed.starts_with("api:") {
        parse_api_harness_spec(trimmed).map_err(|e| Blocked(format!("Invalid harness: {e}")))?;
        return Ok(trimmed.to_owned());
    }
    let kind = parse_cli_harness_spec(trimmed).map_err(|_| {
        Blocked(format!(
            "Unsupported harness `{trimmed}` (expected cli:claude, cli:codex, cli:agy, cli:grok, \
             or api:<provider>/<model>)"
        ))
    })?;
    Ok(format!("cli:{}", cli_name(kind)))
}

fn cli_name(kind: CliHarnessKind) -> &'static str {
    match kind {
        CliHarnessKind::Claude => "claude",
        CliHarnessKind::Codex => "codex",
        CliHarnessKind::Agy => "agy",
        CliHarnessKind::Grok => "grok",
    }
}

/// The repository of a project, from its record: the repo path, else its first local-dir
/// context mount (with `~` and relative paths resolved). Task worktrees are made from the same
/// repository.
pub(crate) async fn project_repo_root(
    shared: &RuntimeShared,
    project_id: &bs_proto::ProjectId,
) -> Option<PathBuf> {
    let project = shared.db.projects().get_project(project_id).await.ok()??;
    bs_storage::resolve_project_repo_root(&project, shared.config.user_home.as_deref())
        .filter(|p| p.is_dir())
}

/// Task worktree > project repo root > the default working folder (no Project) > Bot workspace.
pub(crate) async fn resolve_workspace_root(
    shared: &RuntimeShared,
    ctx: &SessionTurnContext,
    bot_workspace: Option<&Path>,
) -> std::result::Result<PathBuf, Blocked> {
    // A task isolated in a worktree runs there or not at all, never in the shared checkout.
    match (&ctx.worktree_path, &ctx.worktree_branch) {
        (Some(wt), _) if wt.is_dir() => return Ok(wt.clone()),
        (Some(wt), _) => {
            return Err(Blocked(format!(
                "The task worktree `{}` is missing; the task was not run in the shared checkout",
                wt.display()
            )))
        }
        (None, Some(branch)) => {
            return Err(Blocked(format!(
                "The task asked for an isolated worktree (branch `{branch}`) but has none; the \
                 task was not run in the shared checkout"
            )))
        }
        (None, None) => {}
    }
    match &ctx.project_id {
        Some(project_id) => {
            if let Some(repo) = project_repo_root(shared, project_id).await {
                return Ok(repo);
            }
        }
        // A session without a Project works in the default working folder, which every Bot
        // shares.
        None => {
            let workdir = AppPaths::new(&shared.config.bot_swarm_home).default_workdir();
            bs_storage::fs_perms::create_private_dir_all(&workdir).map_err(|e| {
                Blocked(format!(
                    "Could not create the default working folder `{}`: {e}",
                    workdir.display()
                ))
            })?;
            return Ok(workdir);
        }
    }
    if let Some(ws) = bot_workspace {
        return Ok(ws.to_path_buf());
    }
    Err(Blocked(
        "No workspace to run in: the session has no task worktree, project repository, or Bot \
         workspace directory"
            .to_owned(),
    ))
}

async fn plan_cli(
    shared: &Arc<RuntimeShared>,
    request: &mut TurnRequest,
    harness: &str,
    bot_workspace: Option<&Path>,
    workspace_root: &Path,
) -> std::result::Result<Arc<dyn AgentRunner>, Blocked> {
    let kind =
        parse_cli_harness_spec(harness).map_err(|e| Blocked(format!("Invalid harness: {e}")))?;
    let name = cli_name(kind);
    let config = &shared.config;
    let user_home = config.user_home.as_deref();

    // Sandbox paths and environment (also applied with an injected runner so tests see them).
    let all_bots: Vec<PathBuf> = shared
        .db
        .bots()
        .list_all_bots()
        .await
        .map(|bots| {
            bots.into_iter()
                .map(|b| PathBuf::from(b.workspace_path))
                .collect()
        })
        .unwrap_or_default();
    request.denied_paths = denied_paths_for_bot(config, bot_workspace, workspace_root, &all_bots);
    request.allow_network_in_sandbox = true; // hosted CLI agents must reach their provider API

    let session_tmp = config
        .session_tmp_root
        .join(request.principal.session_id.as_str());
    std::fs::create_dir_all(&session_tmp).map_err(|e| {
        Blocked(format!(
            "Could not create session temp dir `{}`: {e}",
            session_tmp.display()
        ))
    })?;
    // The sandboxed CLI cannot read the home: it gets copies in its own temp folder.
    crate::turn_attachments::copy_into_session_tmp(&mut request.attachments, &session_tmp)
        .await
        .map_err(|e| Blocked(format!("Could not prepare the attached files: {e}")))?;

    let mut search_path = config.search_path.clone();
    let mut readable = Vec::new();
    if let Some(ws) = bot_workspace {
        readable.push(ws.to_path_buf());
    }
    // The Project's own folder in the Bot Swarm home: `context/` and `project.settings.toml`
    // read-write, `workflows/` and `project.toml` read-only. A global Bot reaches this point
    // only when the Project attaches it (`load_bot`). In a repository-backed Project the
    // protected `project.toml` sits in the repository: it stays read-only there too.
    let project = match &request.principal.project_id {
        Some(project_id) => shared
            .db
            .projects()
            .get_project(project_id)
            .await
            .ok()
            .flatten(),
        None => None,
    };
    let project_grants = project
        .as_ref()
        .map(|project| crate::config::project_home_grants(config, project))
        .unwrap_or_default();
    request
        .write_denied_paths
        .extend(project_grants.write_denied.iter().cloned());
    readable.extend(project_grants.readable);
    if let Some(dir) = config.bot_swarm_bin.parent() {
        readable.push(dir.to_path_buf());
    }
    // The `internal-mcp-stdio` bridge (a child of the CLI) connects to the Core MCP socket.
    // A connection needs only the socket rule the security layer adds for that one file; its
    // folder (`run/`, with the admin socket and other sessions' brokers) stays denied.

    let credential: Option<CliCredential>;
    let runner: Arc<dyn AgentRunner> = if let Some(runner) = &shared.runner_override {
        credential = resolve_cli_credential(shared, kind).await?;
        Arc::clone(runner)
    } else {
        let sandbox = match &shared.sandbox {
            Ok(sandbox) => Arc::clone(sandbox),
            Err(reason) => {
                return Err(Blocked(format!(
                    "Agent run blocked: no OS kernel sandbox is available on this node \
                     ({reason}). Bot Swarm fails closed and does not run CLI agents unsandboxed."
                )));
            }
        };
        let Some(binary) = find_executable(name, &config.search_path) else {
            return Err(Blocked(format!(
                "The `{name}` CLI was not found. Searched: {}. Install `{name}` or change \
                 this Bot's harness in bot.toml.",
                config
                    .search_path
                    .iter()
                    .map(|p| p.display().to_string())
                    .collect::<Vec<_>>()
                    .join(":")
            )));
        };
        credential = resolve_cli_credential(shared, kind).await?;
        readable.extend(binary_readable_paths(&binary, user_home));
        if let Some(dir) = binary.parent() {
            search_path.insert(0, dir.to_path_buf());
        }
        let mut cli_config = CliHarnessConfig {
            bot_swarm_bin: config.bot_swarm_bin.clone(),
            mcp_config_dir: config.mcp_config_dir.clone(),
            // agy and grok read MCP servers from their app-owned home configs.
            agy_home: shared
                .providers
                .as_ref()
                .map(|providers| providers.config().agy_home()),
            grok_home: shared
                .providers
                .as_ref()
                .map(|providers| providers.config().grok_home()),
            ..CliHarnessConfig::default()
        };
        match kind {
            CliHarnessKind::Claude => cli_config.claude_bin = binary,
            CliHarnessKind::Codex => cli_config.codex_bin = binary,
            CliHarnessKind::Agy => cli_config.agy_bin = binary,
            CliHarnessKind::Grok => cli_config.grok_bin = binary,
        }
        let mut runner = CliHarnessRunner::new(
            cli_config,
            Arc::clone(&shared.policy_gate),
            sandbox,
            turn_scrubber(shared)?,
        );
        if let Some(cred) = credential.as_ref().filter(|c| !c.scrub.is_empty()) {
            let extra = SecretScrubber::from_secrets(cred.scrub.iter().map(|(n, v)| (n, v)))
                .map_err(|e| Blocked(format!("Could not prepare output scrubbing: {e}")))?;
            runner = runner.with_extra_scrubber(Arc::new(extra));
        }
        Arc::new(runner)
    };

    request.extra_readable_paths = dedup_paths(readable);
    // Only app-owned provider state is writable: never the user's ~/.claude, ~/.codex, …
    let mut writable = credential
        .as_ref()
        .map(|c| c.writable.clone())
        .unwrap_or_default();
    writable.push(session_tmp.clone());
    writable.extend(project_grants.writable);
    request.extra_writable_paths = dedup_paths(writable);
    if let Some(cred) = &credential {
        request.denied_paths.extend(cred.denied.iter().cloned());
        request.denied_paths = dedup_paths(std::mem::take(&mut request.denied_paths));
    }

    // Shell utilities must always resolve inside the CLI, whatever the configured search path.
    search_path.extend(
        ["/usr/bin", "/bin", "/usr/sbin", "/sbin"]
            .into_iter()
            .map(PathBuf::from),
    );
    let search_path = dedup_paths(search_path);
    if let Ok(joined) = std::env::join_paths(&search_path) {
        request
            .extra_env
            .insert("PATH".to_owned(), joined.to_string_lossy().into_owned());
    }
    request.extra_env.insert(
        "TMPDIR".to_owned(),
        session_tmp.to_string_lossy().into_owned(),
    );
    // `claude` keeps internal temp files under `/tmp/claude-<uid>` unless this is set. The
    // sandbox does not grant the shared `/tmp`, so every session gets its own directory.
    request.extra_env.insert(
        "CLAUDE_CODE_TMPDIR".to_owned(),
        session_tmp.to_string_lossy().into_owned(),
    );
    if let Some(home) = user_home {
        request
            .extra_env
            .insert("HOME".to_owned(), home.to_string_lossy().into_owned());
    }
    // Provider config dirs and the credential (env only, never argv). May override `HOME`.
    if let Some(cred) = credential {
        request.env_remove = cred.env_remove;
        request.extra_env.extend(cred.env);
    }
    Ok(runner)
}

/// The app-owned credential for a CLI turn, or the user-facing reason the turn cannot run.
async fn resolve_cli_credential(
    shared: &RuntimeShared,
    kind: CliHarnessKind,
) -> std::result::Result<Option<CliCredential>, Blocked> {
    match &shared.providers {
        Some(providers) => {
            // Keychain / vault reads block (and may prompt): keep them off async workers.
            let providers = Arc::clone(providers);
            tokio::task::spawn_blocking(move || providers.cli_credential(kind))
                .await
                .map_err(|e| Blocked(format!("Could not read the provider credential: {e}")))?
                .map(Some)
                .map_err(Blocked)
        }
        // Test runners may skip provider auth entirely.
        None if shared.runner_override.is_some() => Ok(None),
        None => Err(Blocked(format!(
            "Provider sign-in is not configured on this node, so `{}` has no credential. \
             Sign in from {SIGN_IN_HINT}.",
            cli_name(kind)
        ))),
    }
}

async fn plan_api(
    shared: &Arc<RuntimeShared>,
    request: &mut TurnRequest,
    harness: &str,
    bot: Option<&BotRecord>,
    ctx: &SessionTurnContext,
) -> std::result::Result<Arc<dyn AgentRunner>, Blocked> {
    let provider =
        parse_api_harness_spec(harness).map_err(|e| Blocked(format!("Invalid harness: {e}")))?;
    request.history = load_chat_history(shared, ctx).await;
    request.allow_network_in_sandbox = false;

    if let Some(runner) = &shared.runner_override {
        return Ok(Arc::clone(runner));
    }
    let Some(api) = &shared.api else {
        return Err(Blocked(format!(
            "`{harness}` needs the vault-backed API client, which is not configured on this node"
        )));
    };
    let sandbox = match &shared.sandbox {
        Ok(sandbox) => Arc::clone(sandbox),
        Err(reason) => {
            return Err(Blocked(format!(
                "Agent run blocked: no OS kernel sandbox is available for built-in tools \
                 ({reason}). Bot Swarm fails closed."
            )));
        }
    };

    if let Some((secret, domain)) = provider_secret(&provider) {
        let allowed = bot.is_some_and(|b| b.manifest.allowed_secrets.iter().any(|s| s == secret));
        if !allowed {
            return Err(Blocked(format!(
                "`{harness}` needs the vault secret `{secret}`, but it is not listed in this \
                 Bot's `allowed_secrets`"
            )));
        }
        crate::bot_secrets::check_secret_lease(shared, &request.principal, secret, "https")
            .map_err(|reason| Blocked(format!("`{harness}` cannot run: {reason}")))?;
        // Whatever hosts the user stored for it, an API key goes only to its provider.
        let policy = SecretSinkPolicy {
            allowed_domains: vec![domain.to_owned()],
            ..SecretSinkPolicy::default()
        };
        let leases = Arc::clone(&api.leases);
        let session_id = request.principal.session_id.clone();
        // Provider sign-in stores API keys under the provider's own name.
        let vault_name = secret.to_owned();
        // Minting reads the store (the Keychain may block): keep it off the async workers.
        let lease = tokio::task::spawn_blocking(move || {
            leases.mint_lease(&session_id, &vault_name, policy, API_LEASE_TTL)
        })
        .await
        .map_err(|e| Blocked(format!("Could not lease API key `{secret}`: {e}")))?
        .map_err(|e| {
            Blocked(format!(
                "Could not lease API key `{secret}` from the vault: {e}. Sign in to `{secret}` \
                 in {SIGN_IN_HINT}."
            ))
        })?;
        request.api_secret_lease = Some(lease.as_str().to_owned());
    }

    let runner = ApiAgentRunner::new(
        Arc::clone(&api.http_client),
        Arc::clone(&shared.policy_gate),
        sandbox,
        turn_scrubber(shared)?,
        shared.mcp_backend(),
    )
    // `subagent.*` tool calls go straight to the node's subagent manager (`T3.5`).
    .with_subagent_manager(Arc::clone(&shared.subagents));
    Ok(Arc::new(runner))
}

fn provider_secret(provider: &ApiProviderKind) -> Option<(&'static str, &'static str)> {
    match provider {
        ApiProviderKind::Anthropic { .. } => Some(("anthropic", "api.anthropic.com")),
        ApiProviderKind::OpenAi { .. } => Some(("openai", "api.openai.com")),
        ApiProviderKind::Gemini { .. } => Some(("gemini", "generativelanguage.googleapis.com")),
        ApiProviderKind::Xai { .. } => Some(("xai", "api.x.ai")),
        ApiProviderKind::Ollama { .. } => None,
    }
}

/// Prior user/assistant messages of a chat session (excluding the current prompt).
async fn load_chat_history(shared: &RuntimeShared, ctx: &SessionTurnContext) -> Vec<ChatMessage> {
    if ctx.kind != SessionKind::Chat {
        return Vec::new();
    }
    // Only the tail of the log can reach the prompt (at most MAX_API_HISTORY messages after
    // merging), so read only the tail (review-3 R11).
    let Ok(events) = shared
        .db
        .sessions()
        .list_session_events_tail(
            &ctx.session_id,
            &[
                "user",
                "assistant",
                "system",
                bs_core::TASK_CALLBACK_EVENT_ROLE,
            ],
            MAX_API_HISTORY * HISTORY_EVENTS_PER_MESSAGE,
        )
        .await
    else {
        return Vec::new();
    };
    // Each message with the note about its attached files, if it had any. The note is added
    // after the current prompt is found, which is compared by its text alone.
    let mut notes: Vec<Option<String>> = Vec::new();
    let mut history: Vec<ChatMessage> = events
        .into_iter()
        .filter_map(|ev| {
            let text = ev.payload.get("text").and_then(|v| v.as_str())?.to_owned();
            let note = (ev.role == "user")
                .then(|| {
                    crate::turn_attachments::history_note(&bs_proto::attachments_from_payload(
                        &ev.payload,
                    ))
                })
                .flatten();
            let message = match ev.role.as_str() {
                "user" => Some(ChatMessage {
                    role: ChatRole::User,
                    content: text,
                }),
                "assistant"
                    if ev.payload.get("final_state").and_then(|v| v.as_str())
                        == Some("completed") =>
                {
                    Some(ChatMessage {
                        role: ChatRole::Assistant,
                        content: text,
                    })
                }
                // A task this chat spawned reported back (review-3 R7).
                bs_core::TASK_CALLBACK_EVENT_ROLE => Some(ChatMessage {
                    role: ChatRole::User,
                    content: text,
                }),
                // The user approved or rejected a change this session asked for, or Bot Swarm
                // woke the chat with a marked message (a self-update outcome).
                "system"
                    if matches!(
                        ev.payload.get("event").and_then(|v| v.as_str()),
                        Some(
                            bs_core::CHANGE_RESOLVED_SESSION_EVENT
                                | bs_core::BOT_SWARM_NOTICE_SESSION_EVENT
                        )
                    ) =>
                {
                    Some(ChatMessage {
                        role: ChatRole::User,
                        content: text,
                    })
                }
                _ => None,
            };
            if message.is_some() {
                notes.push(note);
            }
            message
        })
        .collect();
    // The scheduler persisted the current prompt (a user message or a task callback) before
    // running the turn. After a restart the turn input starts with a restart notice that is
    // not in the history, so the persisted prompt is the end of the input.
    if history.last().is_some_and(|m| {
        m.role == ChatRole::User
            && (m.content == ctx.input_prompt
                || ctx
                    .input_prompt
                    .strip_suffix(m.content.as_str())
                    .is_some_and(|head| {
                        head.ends_with("\n\n") && head.starts_with(bs_core::RESTART_NOTICE_MARKER)
                    }))
    }) {
        history.pop();
        notes.pop();
    }
    for (message, note) in history.iter_mut().zip(notes) {
        if let Some(note) = note {
            if message.content.is_empty() {
                message.content = note;
            } else {
                message.content = format!("{}\n\n{note}", message.content);
            }
        }
    }
    // Providers expect user and assistant turns to alternate (a change request notice is a
    // user message).
    let history = history
        .into_iter()
        .fold(Vec::new(), |mut merged: Vec<ChatMessage>, message| {
            match merged.last_mut() {
                Some(last) if last.role == message.role => {
                    last.content.push_str("\n\n");
                    last.content.push_str(&message.content);
                }
                _ => merged.push(message),
            }
            merged
        });
    let skip = history.len().saturating_sub(MAX_API_HISTORY);
    history.into_iter().skip(skip).collect()
}

async fn previous_external_session(
    shared: &RuntimeShared,
    session_id: &SessionId,
    harness: &str,
) -> Option<String> {
    {
        let cache = shared
            .external_sessions
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        if let Some((h, id)) = cache.get(session_id) {
            return (h == harness).then(|| id.clone());
        }
    }
    let event = shared
        .db
        .sessions()
        .latest_session_event_with_role_and_field(
            session_id,
            HARNESS_SESSION_EVENT_ROLE,
            "harness",
            harness,
        )
        .await
        .ok()??;
    event
        .payload
        .get("external_session_id")
        .and_then(|v| v.as_str())
        .map(ToOwned::to_owned)
}

/// Labels that token usage of one turn is stored under.
struct UsageScope {
    harness: String,
    bot_id: Option<BotId>,
    project_id: Option<ProjectId>,
}

/// Maps [`HarnessEvent`]s to World Graph deltas; returns the external session ID if one was
/// announced (and persists it for `--resume` on the next turn).
///
/// Streamed text deltas go out as continuation chunks. The whole `AssistantMessage` that ends a
/// streamed message repeats its text, so it is not sent again. Token usage updates the
/// session's live total at once and is stored per model when the harness run ends.
async fn forward_events(
    shared: Arc<RuntimeShared>,
    sink: SessionEventSink,
    scope: UsageScope,
    mut rx: mpsc::Receiver<HarnessEvent>,
) -> Option<String> {
    let mut external_id: Option<String> = None;
    // Assistant text streamed as deltas since the current streamed message began.
    let mut streamed_text: Option<String> = None;
    let mut thinking_open = false;
    let mut active_tools: Vec<(String, ActivityKind)> = Vec::new();
    let mut usage_by_model: Vec<(Option<String>, TokenUsage)> = Vec::new();
    while let Some(event) = rx.recv().await {
        match event {
            HarnessEvent::AssistantTextDelta(text) => {
                sink.assistant_delta(&text, streamed_text.is_some());
                streamed_text
                    .get_or_insert_with(String::new)
                    .push_str(&text);
                continue;
            }
            HarnessEvent::ThinkingTextDelta(text) => {
                sink.thinking_delta(&text, thinking_open);
                thinking_open = true;
                continue;
            }
            HarnessEvent::TokenUsage { model, usage } => {
                sink.token_usage(usage);
                match usage_by_model.iter_mut().find(|(m, _)| *m == model) {
                    Some((_, total)) => *total += usage,
                    None => usage_by_model.push((model, usage)),
                }
                continue;
            }
            HarnessEvent::ExternalSessionId(id) => {
                if external_id.as_deref() != Some(id.as_str()) {
                    record_external_session(&shared, sink.session_id(), &scope.harness, &id).await;
                    external_id = Some(id);
                }
                continue;
            }
            HarnessEvent::AssistantMessage(text) => {
                let repeats_stream = streamed_text.as_deref() == Some(text.as_str());
                if !repeats_stream {
                    sink.assistant_text(&text);
                }
            }
            HarnessEvent::ThinkingDelta(text) => sink.thinking(&text),
            HarnessEvent::ToolStarted {
                call_id,
                tool_name,
                activity_kind,
                summary,
                detail,
            } => {
                if let Some(existing) = active_tools.iter_mut().find(|(id, _)| id == &call_id) {
                    existing.1 = activity_kind;
                } else {
                    active_tools.push((call_id.clone(), activity_kind));
                }
                let effective =
                    dominant_active_tool_activity(&active_tools).unwrap_or(activity_kind);
                sink.tool_call_started(
                    &call_id,
                    &tool_name,
                    activity_kind,
                    &summary,
                    detail,
                    effective,
                );
            }
            HarnessEvent::ToolFinished {
                call_id,
                tool_name,
                is_error,
                output,
            } => {
                active_tools.retain(|(id, _)| id != &call_id);
                let remaining = dominant_active_tool_activity(&active_tools);
                sink.tool_call_finished(&call_id, &tool_name, is_error, output, remaining);
            }
            HarnessEvent::SubagentSpawned(sub) => sink.subagent_spawned(sub),
            HarnessEvent::SubagentUpdated(sub) => sink.subagent_updated(sub),
            HarnessEvent::SubagentFinished {
                subagent_id,
                status,
            } => sink.subagent_finished(&subagent_id, status),
            HarnessEvent::PermissionPrompt { .. } => sink.activity(ActivityKind::WaitingHuman),
        }
        // Every other event ends the streamed message.
        streamed_text = None;
        thinking_open = false;
    }
    record_token_usage(&shared, &sink, &scope, usage_by_model).await;
    external_id
}

/// Picks the activity to display while one or more tool calls are in flight:
/// `WaitingHuman` wins, then `Waiting`, otherwise the most recently started active tool.
fn dominant_active_tool_activity(active_tools: &[(String, ActivityKind)]) -> Option<ActivityKind> {
    if active_tools
        .iter()
        .any(|(_, a)| *a == ActivityKind::WaitingHuman)
    {
        return Some(ActivityKind::WaitingHuman);
    }
    if active_tools
        .iter()
        .any(|(_, a)| *a == ActivityKind::Waiting)
    {
        return Some(ActivityKind::Waiting);
    }
    active_tools.last().map(|(_, a)| *a)
}

async fn record_token_usage(
    shared: &RuntimeShared,
    sink: &SessionEventSink,
    scope: &UsageScope,
    usage_by_model: Vec<(Option<String>, TokenUsage)>,
) {
    let repo = shared.db.token_usage();
    let now_ms = chrono::Utc::now().timestamp_millis();
    for (model, usage) in usage_by_model {
        if usage.is_empty() {
            continue;
        }
        let entry = NewTokenUsage {
            session_id: sink.session_id().clone(),
            turn_id: sink.turn_id().to_owned(),
            bot_id: scope.bot_id.clone(),
            project_id: scope.project_id.clone(),
            harness: scope.harness.clone(),
            model,
            usage,
            created_at_ms: now_ms,
        };
        if let Err(err) = repo.record(&entry).await {
            tracing::warn!(session_id = %entry.session_id, %err, "failed to store token usage");
        }
    }
}

async fn record_external_session(
    shared: &RuntimeShared,
    session_id: &SessionId,
    harness: &str,
    external_id: &str,
) {
    {
        let mut cache = shared
            .external_sessions
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        if cache
            .get(session_id)
            .is_some_and(|(h, id)| h == harness && id == external_id)
        {
            return;
        }
        cache.insert(
            session_id.clone(),
            (harness.to_owned(), external_id.to_owned()),
        );
    }
    let _ = shared
        .db
        .sessions()
        .append_session_event(&NewSessionEvent {
            session_id: session_id.clone(),
            seq: None,
            role: HARNESS_SESSION_EVENT_ROLE.to_owned(),
            payload: serde_json::json!({
                "harness": harness,
                "external_session_id": external_id,
            }),
            created_at_ms: chrono::Utc::now().timestamp_millis(),
        })
        .await;
}

/// Registers a per-turn `BS_MCP_TOKEN` and revokes it on drop.
struct McpTokenGuard {
    shared: Arc<RuntimeShared>,
    session_id: SessionId,
    token: String,
    socket_path: PathBuf,
}

impl McpTokenGuard {
    fn register(shared: &Arc<RuntimeShared>, request: &TurnRequest) -> Option<Self> {
        let (server, socket_path) = shared.mcp_server()?;
        let token = server.register_session_token(request.principal.clone());
        Some(Self {
            shared: Arc::clone(shared),
            session_id: request.principal.session_id.clone(),
            token,
            socket_path,
        })
    }
}

impl Drop for McpTokenGuard {
    fn drop(&mut self) {
        if let Some((server, _)) = self.shared.mcp_server() {
            server.revoke_session_token(&self.session_id);
        }
    }
}

#[cfg(test)]
mod tool_activity_tests {
    use super::*;
    use bs_core::WorldHub;
    use bs_proto::{NodeId, SessionState, WorldDelta, WorldSession};

    #[test]
    fn parallel_tool_finish_keeps_remaining_wait_activity_until_all_tools_end() {
        let node = NodeId::new("node_local");
        let hub = Arc::new(WorldHub::with_local_node_id(node.clone()));
        let sid = SessionId::new("sess_parallel_tools");
        hub.upsert_session(WorldSession {
            id: sid.clone(),
            kind: SessionKind::Chat,
            node_id: node,
            project_id: None,
            bot_id: None,
            origin_session_id: None,
            title: "Chat".to_owned(),
            state: SessionState::Thinking,
            activity: ActivityKind::Thinking,
            worktree_branch: None,
            harness: None,
            progress: None,
            complexity: None,
            dag_steps: Vec::new(),
            token_usage: None,
            created_at_ms: 1,
            updated_at_ms: 1,
        });
        let mut rx = hub.subscribe();
        let sink = SessionEventSink::new(Arc::clone(&hub), sid.clone());

        let mut active = vec![
            ("c1".to_owned(), ActivityKind::Reading),
            ("c2".to_owned(), ActivityKind::Waiting),
        ];
        let eff = dominant_active_tool_activity(&active).unwrap_or(ActivityKind::Reading);
        assert_eq!(eff, ActivityKind::Waiting);
        sink.tool_call_started(
            "c1",
            "Read",
            ActivityKind::Reading,
            "Read(a.png)",
            Some("a.png".to_owned()),
            eff,
        );
        sink.tool_call_started(
            "c2",
            "Bash",
            ActivityKind::Waiting,
            "Bash(sleep 420)",
            Some("sleep 420".to_owned()),
            eff,
        );

        // Quick tool finishes while sleep is still running: session must stay Acting + Waiting.
        active.retain(|(id, _)| id != "c1");
        sink.tool_call_finished(
            "c1",
            "Read",
            false,
            Some("ok".to_owned()),
            dominant_active_tool_activity(&active),
        );
        let mid = hub.session(&sid).expect("session exists");
        assert_eq!(mid.state, SessionState::Acting);
        assert_eq!(mid.activity, ActivityKind::Waiting);

        // Last tool finishes: session returns to Thinking.
        active.retain(|(id, _)| id != "c2");
        sink.tool_call_finished(
            "c2",
            "Bash",
            false,
            None,
            dominant_active_tool_activity(&active),
        );
        let after = hub.session(&sid).expect("session exists");
        assert_eq!(after.state, SessionState::Thinking);
        assert_eq!(after.activity, ActivityKind::Thinking);

        let mut saw_started = Vec::new();
        let mut saw_finished = Vec::new();
        while let Ok(delta) = rx.try_recv() {
            match delta {
                WorldDelta::SessionToolStarted {
                    call_id,
                    summary,
                    activity_kind,
                    ..
                } => saw_started.push((call_id, summary, activity_kind)),
                WorldDelta::SessionToolFinished {
                    call_id, is_error, ..
                } => saw_finished.push((call_id, is_error)),
                _ => {}
            }
        }
        assert_eq!(
            saw_started,
            vec![
                (
                    "c1".to_owned(),
                    "Read(a.png)".to_owned(),
                    ActivityKind::Reading
                ),
                (
                    "c2".to_owned(),
                    "Bash(sleep 420)".to_owned(),
                    ActivityKind::Waiting
                ),
            ]
        );
        assert_eq!(
            saw_finished,
            vec![("c1".to_owned(), false), ("c2".to_owned(), false)]
        );
    }
}
