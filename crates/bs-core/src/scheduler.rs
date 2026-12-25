//! Typed Session Scheduler (`chat` / `task` / `automation`), dual concurrency lanes per Bot,
//! `spawn_task_from_chat`, live steer/cancel, and `TaskCallbackEvent` delivery (`T3.2`, `FR-S2`, `FR-S3`).

use crate::error::{CoreError, Result};
use crate::group_chat::slug_from_bot_id;
use crate::policy_gate::enforce_policy;
use crate::prompt_builder::{PromptBuilder, PromptContext, SiblingBotInfo};
use crate::restart_notice::{with_restart_notice, RestartNotices, RESTART_NOTICE_SESSION_EVENT};
use crate::session_events::SessionEventSink;
use crate::world_hub::WorldHub;
use bs_proto::{
    ActivityKind, BotId, BotManifest, ChatAttachment, ContextMountSpec, FlowEdge, FlowKind, NodeId,
    PolicyAction, PolicyCheckContext, PolicyGate, ProjectId, ProjectManifest, ProjectSettings,
    SessionId, SessionKind, SessionState, TriggerProvenance, WorldBot, WorldSession,
    DEFAULT_MAX_CONCURRENT_SESSIONS,
};
use bs_sandbox::{TaskWorktree, WorktreeManager};
use bs_storage::retention::TASK_SEED_EVENT_ROLE;
use bs_storage::{load_bot_context, NewSessionEvent, SessionRecord, StorageDb};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;
use tokio::sync::{broadcast, mpsc, oneshot, Semaphore};

mod new_chat;
pub use new_chat::{
    direct_chat_title, message_preview, DirectChatSummary, NewDirectChat,
    CHAT_SESSION_STARTED_EVENT_ROLE, CHAT_TITLE_MAX_CHARS, NEW_CHAT_TITLE,
};

/// Boxed `Send` future returned by [`SessionExecutor`].
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

const CALLBACK_CHANNEL_CAPACITY: usize = 512;

/// How long the scheduler waits for a cancelled turn to return before it drops the turn and
/// frees its lane slot. The executor's own stop grace is shorter, so this is the backstop for an
/// executor that ignores cancellation.
pub const DEFAULT_TURN_CANCEL_DEADLINE: Duration = Duration::from_secs(15);

/// How long a chat session's worker task waits for a new turn before it exits.
pub const DEFAULT_CHAT_WORKER_IDLE_TIMEOUT: Duration = Duration::from_secs(600);

/// Hierarchical cooperative cancellation token. One implementation (`tokio_util`) is used
/// across the workspace; `bs_harnesses` re-exports the same type (review-3 OPS-CANCEL).
pub use tokio_util::sync::CancellationToken;

/// Execution context passed to [`SessionExecutor::execute_turn`].
#[derive(Debug)]
pub struct SessionTurnContext {
    pub session_id: SessionId,
    pub node_id: NodeId,
    pub project_id: Option<ProjectId>,
    pub bot_id: Option<BotId>,
    pub kind: SessionKind,
    pub origin_session_id: Option<SessionId>,
    pub title: String,
    pub input_prompt: String,
    /// Files the user attached to the message of this chat turn (the bytes are in
    /// `<home>/attachments/<session_id>/`). Empty for every other turn.
    pub attachments: Vec<ChatAttachment>,
    pub distilled_brief: Option<String>,
    pub context_refs: Vec<String>,
    pub workflow_id: Option<String>,
    pub system_context: String,
    pub worktree_path: Option<PathBuf>,
    pub worktree_branch: Option<String>,
    pub steer_rx: mpsc::UnboundedReceiver<String>,
    /// Live sink for streaming assistant text, thinking, tool activity, and subagents into the
    /// World Graph while the turn runs. The scheduler emits `SessionTurnFinished` itself.
    pub events: SessionEventSink,
}

/// Result returned by [`SessionExecutor::execute_turn`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionTurnResult {
    pub output_text: String,
    pub summary: String,
    pub final_state: SessionState,
}

impl SessionTurnResult {
    /// Creates a successful completion result.
    pub fn completed(output_text: impl Into<String>) -> Self {
        let output = output_text.into();
        let summary = truncate_summary(&output, 160);
        Self {
            output_text: output,
            summary,
            final_state: SessionState::Completed,
        }
    }

    /// Creates a result indicating the session paused awaiting human input.
    pub fn waiting_input(prompt: impl Into<String>) -> Self {
        let msg = prompt.into();
        let summary = truncate_summary(&msg, 160);
        Self {
            output_text: msg,
            summary,
            final_state: SessionState::WaitingInput,
        }
    }

    /// Creates a failed turn result.
    pub fn failed(reason: impl Into<String>) -> Self {
        let msg = reason.into();
        let summary = truncate_summary(&msg, 160);
        Self {
            output_text: msg,
            summary,
            final_state: SessionState::Failed,
        }
    }
}

/// Pluggable turn execution backend (implemented by `bs-harnesses` in Phase 3B or mock executors in tests).
pub trait SessionExecutor: Send + Sync {
    /// Executes a single turn for `ctx`, honoring `cancel` and any live instructions on `ctx.steer_rx`.
    fn execute_turn(
        &self,
        ctx: SessionTurnContext,
        cancel: CancellationToken,
    ) -> BoxFuture<'_, Result<SessionTurnResult>>;
}

/// Structured callback injected into an `origin_session_id` chat session when a spawned task
/// transitions to `Completed`, `Failed`, or `WaitingInput`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskCallbackEvent {
    pub task_session_id: SessionId,
    pub title: String,
    pub status: SessionState,
    pub summary: String,
    #[serde(default)]
    pub worktree_branch: Option<String>,
    /// The Bot that ran the task, when it is not the Bot of the chat that started it (a task
    /// the coordinator gave with `bot.delegate_task`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delegated_to: Option<BotId>,
}

/// Failure text recorded for sessions whose turn was cut off by a host restart.
pub const INTERRUPTED_BY_RESTART: &str = "interrupted by restart";

/// Failure text for a task isolated in a git worktree that cannot be checked out again.
pub const WORKTREE_UNAVAILABLE: &str = "task worktree unavailable";

/// Outcome of [`SessionScheduler::recover_interrupted_sessions`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RecoveryReport {
    /// `task` / `automation` sessions put back on their Bot lane.
    pub requeued: Vec<SessionId>,
    /// Sessions marked `Failed` with [`INTERRUPTED_BY_RESTART`] (or [`WORKTREE_UNAVAILABLE`]).
    pub failed: Vec<SessionId>,
    /// Queued chat turns (user messages) put back on their session's FIFO. Group chat wakes
    /// are left for [`crate::GroupChatRouter::replay_pending_wakes`].
    pub replayed_chat_turns: usize,
    /// Worktrees of finished sessions removed by the startup sweep because they held no work.
    pub pruned_worktrees: usize,
    /// Open access requests of ended sessions that were expired (review-3 R17).
    pub expired_access_requests: usize,
}

/// A claimed resume of a `WaitingInput` session (see
/// [`SessionScheduler::claim_waiting_session`]). Dropping it releases the claim.
#[derive(Debug)]
pub struct ResumeClaim {
    session_id: SessionId,
    in_flight: Arc<Mutex<HashSet<SessionId>>>,
}

impl ResumeClaim {
    /// The claimed session.
    pub fn session_id(&self) -> &SessionId {
        &self.session_id
    }
}

impl Drop for ResumeClaim {
    fn drop(&mut self) {
        self.in_flight
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(&self.session_id);
    }
}

/// Persisted input of a background session (`task_seed` session event).
#[derive(Debug, Clone)]
struct TaskSeed {
    prompt: String,
    distilled_brief: Option<String>,
    context_refs: Vec<String>,
    workflow_id: Option<String>,
}

/// Request parameters for launching a background `task` or `automation` session.
#[derive(Debug, Clone)]
pub struct BackgroundSessionRequest {
    pub project_id: Option<ProjectId>,
    pub bot_id: Option<BotId>,
    pub kind: SessionKind,
    pub title: String,
    pub prompt: String,
    pub distilled_brief: Option<String>,
    pub context_refs: Vec<String>,
    pub workflow_id: Option<String>,
    pub isolate_worktree: bool,
    pub trigger_provenance: Option<TriggerProvenance>,
}

/// Project metadata registered with [`SessionScheduler`] for context manifests and git worktrees.
#[derive(Debug, Clone)]
pub struct RegisteredProject {
    pub project_id: ProjectId,
    pub name: String,
    pub manifest: ProjectManifest,
    pub repo_root: Option<PathBuf>,
    pub worktrees_base_dir: Option<PathBuf>,
}

/// A Bot registered with [`SessionScheduler`], as seen by group chat routing and the system
/// preamble's sibling list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RegisteredBotInfo {
    pub scope_project_id: Option<ProjectId>,
    pub bot_id: BotId,
    pub name: String,
    pub role: Option<String>,
    /// `bot.toml` `coordinator = true` (Crewmate).
    pub coordinator: bool,
}

#[derive(Debug, Clone)]
struct RegisteredBot {
    manifest: BotManifest,
    workspace_dir: Option<PathBuf>,
}

/// One Bot's bounded background pool (`task` + `automation`).
struct BotBackgroundLane {
    queue_tx: mpsc::UnboundedSender<QueuedBackgroundJob>,
    semaphore: Arc<Semaphore>,
    /// The configured `max_concurrent_sessions`.
    capacity: usize,
    /// Permits still to retire after the cap was lowered while they were in use: a finished
    /// job forgets its permit instead of returning it while this is above 0.
    debt: Arc<AtomicUsize>,
}

impl BotBackgroundLane {
    /// Applies a changed `max_concurrent_sessions` at once: raising adds permits, lowering
    /// retires free permits now and busy ones as their jobs end (review-3 R9).
    fn resize(&mut self, capacity: usize) {
        let capacity = capacity.max(1);
        if capacity > self.capacity {
            let mut grow = capacity - self.capacity;
            // Cancel retirements that are still pending before adding permits.
            let mut debt = self.debt.load(Ordering::SeqCst);
            while debt > 0 && grow > 0 {
                let pay = debt.min(grow);
                match self.debt.compare_exchange(
                    debt,
                    debt - pay,
                    Ordering::SeqCst,
                    Ordering::SeqCst,
                ) {
                    Ok(_) => {
                        grow -= pay;
                        break;
                    }
                    Err(actual) => debt = actual,
                }
            }
            if grow > 0 {
                self.semaphore.add_permits(grow);
            }
        } else if capacity < self.capacity {
            let shrink = self.capacity - capacity;
            let forgotten = self.semaphore.forget_permits(shrink);
            self.debt.fetch_add(shrink - forgotten, Ordering::SeqCst);
        }
        self.capacity = capacity;
    }
}

/// Returns a finished job's permit to its lane, or retires it if the lane was shrunk.
fn release_lane_permit(permit: tokio::sync::OwnedSemaphorePermit, debt: &AtomicUsize) {
    let mut current = debt.load(Ordering::SeqCst);
    while current > 0 {
        match debt.compare_exchange(current, current - 1, Ordering::SeqCst, Ordering::SeqCst) {
            Ok(_) => {
                permit.forget();
                return;
            }
            Err(actual) => current = actual,
        }
    }
    drop(permit);
}

struct QueuedBackgroundJob {
    session_id: SessionId,
    record: SessionRecord,
    input_prompt: String,
    distilled_brief: Option<String>,
    context_refs: Vec<String>,
    workflow_id: Option<String>,
    system_context: String,
    worktree_path: Option<PathBuf>,
    cancel: CancellationToken,
    steer_rx: mpsc::UnboundedReceiver<String>,
}

/// Who queued a chat turn. It is persisted with the turn, so a restart can replay the turn and
/// its owner can finish it (review-3 R5).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "origin", rename_all = "snake_case")]
pub enum ChatTurnOrigin {
    /// A message the user sent (its `user` session event is already persisted), with the
    /// files attached to it. A row stored before attachments existed (`{"origin":"user"}`)
    /// reads as a message without attachments.
    User {
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        attachments: Vec<ChatAttachment>,
    },
    /// A group chat wake: the [`crate::GroupChatRouter`] posts the answer to `channel_id`.
    GroupWake {
        channel_id: String,
        trigger_msg_id: String,
        bot_id: BotId,
    },
    /// A spawned task reported back ([`TaskCallbackEvent`], review-3 R7).
    TaskCallback { task_session_id: SessionId },
    /// A self-update that this chat asked for (or whose task it started) reached an outcome
    /// the Bot must tell the user (see [`SessionScheduler::deliver_notice_turn`]).
    SelfUpdate { request_id: String },
    /// A pending MCP server approval or OAuth sign-in that this chat asked for completed after
    /// the tool call returned `pending` (see [`SessionScheduler::deliver_notice_turn`]).
    McpRequest { request_id: String },
}

impl ChatTurnOrigin {
    fn as_str(&self) -> &'static str {
        match self {
            Self::User { .. } => "user",
            Self::GroupWake { .. } => "group_wake",
            Self::TaskCallback { .. } => "task_callback",
            Self::SelfUpdate { .. } => "self_update",
            Self::McpRequest { .. } => "mcp_request",
        }
    }
}

/// A queued group chat wake turn that was not started before the last shutdown.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingGroupWake {
    /// Queue id of the persisted turn.
    pub turn_id: i64,
    pub session_id: SessionId,
    pub channel_id: String,
    pub trigger_msg_id: String,
    pub bot_id: BotId,
}

struct ChatTurn {
    /// Row in `pending_chat_turns` (removed when the turn ends).
    pending_id: i64,
    /// The worker's cancel epoch when the turn was queued (set by `ChatLane::dispatch`).
    epoch: u64,
    input_prompt: String,
    /// Files attached to the user's message (empty for other origins).
    attachments: Vec<ChatAttachment>,
    done_tx: Option<oneshot::Sender<Result<SessionTurnResult>>>,
}

/// The files of a persisted queued turn: those of a user message, read from its origin.
fn pending_turn_attachments(origin_json: Option<&serde_json::Value>) -> Vec<ChatAttachment> {
    match origin_json.and_then(|v| serde_json::from_value::<ChatTurnOrigin>(v.clone()).ok()) {
        Some(ChatTurnOrigin::User { attachments }) => attachments,
        _ => Vec::new(),
    }
}

struct ChatSessionWorker {
    /// Tells this worker apart from a later one of the same session.
    id: u64,
    tx: mpsc::UnboundedSender<ChatTurn>,
    active_cancel: Arc<Mutex<Option<CancellationToken>>>,
    /// Bumped by `cancel_session`; queued turns from an older epoch are dropped.
    epoch: Arc<AtomicU64>,
}

type BotRegistry = Arc<RwLock<HashMap<(Option<ProjectId>, BotId), RegisteredBot>>>;

/// The registered Bot `bot_id` of a session in `project_id`, with its scope. The same rule as
/// [`bs_storage::BotsRepo::find_bot`]: the Project's own Bot, else the global Bot; without a
/// Project, the global Bot, else the one Project Bot with this id.
fn registered_bot<'a>(
    bots: &'a HashMap<(Option<ProjectId>, BotId), RegisteredBot>,
    project_id: Option<&ProjectId>,
    bot_id: &BotId,
) -> Option<(Option<&'a ProjectId>, &'a RegisteredBot)> {
    let in_scope = |scope: Option<&ProjectId>| {
        bots.get_key_value(&(scope.cloned(), bot_id.clone()))
            .map(|((scope, _), bot)| (scope.as_ref(), bot))
    };
    if let Some(found) = in_scope(project_id).or_else(|| in_scope(None)) {
        return Some(found);
    }
    if project_id.is_some() {
        return None;
    }
    let mut scoped = bots
        .iter()
        .filter(|((_, id), _)| id == bot_id)
        .map(|((scope, _), bot)| (scope.as_ref(), bot));
    match (scoped.next(), scoped.next()) {
        (Some(only), None) => Some(only),
        _ => None,
    }
}

type ProjectRegistry = Arc<RwLock<HashMap<ProjectId, RegisteredProject>>>;

/// What the system preamble is built from. Shared by the scheduler and the chat workers, which
/// build the preamble when a turn starts.
#[derive(Clone)]
struct PromptSources {
    node_id: NodeId,
    world_hub: Arc<WorldHub>,
    bots: BotRegistry,
    projects: ProjectRegistry,
}

/// The interactive chat lane: one FIFO worker per chat session. Queued turns are persisted in
/// `pending_chat_turns` until they end.
struct ChatLane {
    node_id: NodeId,
    db: StorageDb,
    world_hub: Arc<WorldHub>,
    executor: Arc<dyn SessionExecutor>,
    prompts: PromptSources,
    /// Prunes the worktree of a background session that ended without work (`FR-S13`).
    worktree_manager: Arc<WorktreeManager>,
    active_sessions: Arc<RwLock<HashMap<SessionId, ActiveSessionHandle>>>,
    workers: Mutex<HashMap<SessionId, ChatSessionWorker>>,
    limits: TurnLimits,
    /// A worker with an empty queue for this long exits and leaves the map (review-3 R18).
    idle_timeout: Duration,
    next_worker_id: AtomicU64,
    /// The notice that the first turn of a session gets after a host restart.
    restart_notices: Arc<RestartNotices>,
    /// Serializes `/new` ([`SessionScheduler::start_new_direct_chat`]) with itself, so two at
    /// once find the same blank chat instead of creating two.
    session_switch: tokio::sync::Mutex<()>,
}

#[derive(Debug, Clone)]
struct ActiveSessionHandle {
    steer_tx: Arc<Mutex<mpsc::UnboundedSender<String>>>,
    cancel: Arc<Mutex<CancellationToken>>,
}

/// Orchestrates typed sessions across two per-Bot concurrency lanes:
/// 1. Unbounded interactive `chat` lane with strict per-session FIFO turn serialization.
/// 2. Bounded background `task` + `automation` worker pool capped at `max_concurrent_sessions`.
pub struct SessionScheduler {
    node_id: NodeId,
    db: StorageDb,
    world_hub: Arc<WorldHub>,
    policy_gate: Arc<dyn PolicyGate>,
    worktree_manager: Arc<WorktreeManager>,
    bots: BotRegistry,
    projects: ProjectRegistry,
    prompts: PromptSources,
    background_lanes: Mutex<HashMap<String, BotBackgroundLane>>,
    chat: Arc<ChatLane>,
    active_sessions: Arc<RwLock<HashMap<SessionId, ActiveSessionHandle>>>,
    callback_tx: broadcast::Sender<(SessionId, TaskCallbackEvent)>,
    turn_limits: TurnLimits,
    /// Sessions with a resume in progress (review-3 R23).
    resuming: Arc<Mutex<HashSet<SessionId>>>,
    /// The global *Pause All Bots & Triggers* flag (review-3 R22). While set, no new turn
    /// starts; turns already running or already queued go on.
    paused: Arc<AtomicBool>,
}

/// How turns are bounded and counted, shared by the chat workers and the background lanes.
#[derive(Debug, Clone)]
struct TurnLimits {
    cancel_deadline: Duration,
    /// Turns that are executing now (for the shutdown drain).
    running: Arc<AtomicUsize>,
}

/// Counts one executing turn while alive.
struct RunningTurn(Arc<AtomicUsize>);

impl RunningTurn {
    fn start(running: &Arc<AtomicUsize>) -> Self {
        running.fetch_add(1, Ordering::SeqCst);
        Self(Arc::clone(running))
    }
}

impl Drop for RunningTurn {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

impl std::fmt::Debug for SessionScheduler {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SessionScheduler")
            .field("node_id", &self.node_id)
            .finish_non_exhaustive()
    }
}

impl SessionScheduler {
    /// Creates a new [`SessionScheduler`].
    pub fn new(
        node_id: NodeId,
        db: StorageDb,
        world_hub: Arc<WorldHub>,
        policy_gate: Arc<dyn PolicyGate>,
        executor: Arc<dyn SessionExecutor>,
        worktree_manager: Arc<WorktreeManager>,
    ) -> Self {
        let (callback_tx, _) = broadcast::channel(CALLBACK_CHANNEL_CAPACITY);
        let bots: BotRegistry = Arc::new(RwLock::new(HashMap::new()));
        let projects: ProjectRegistry = Arc::new(RwLock::new(HashMap::new()));
        let prompts = PromptSources {
            node_id: node_id.clone(),
            world_hub: Arc::clone(&world_hub),
            bots: Arc::clone(&bots),
            projects: Arc::clone(&projects),
        };
        let active_sessions = Arc::new(RwLock::new(HashMap::new()));
        let turn_limits = TurnLimits {
            cancel_deadline: DEFAULT_TURN_CANCEL_DEADLINE,
            running: Arc::new(AtomicUsize::new(0)),
        };
        let chat = Arc::new(ChatLane {
            node_id: node_id.clone(),
            db: db.clone(),
            world_hub: Arc::clone(&world_hub),
            executor,
            prompts: prompts.clone(),
            worktree_manager: Arc::clone(&worktree_manager),
            active_sessions: Arc::clone(&active_sessions),
            workers: Mutex::new(HashMap::new()),
            limits: turn_limits.clone(),
            idle_timeout: DEFAULT_CHAT_WORKER_IDLE_TIMEOUT,
            next_worker_id: AtomicU64::new(0),
            restart_notices: Arc::new(RestartNotices::new()),
            session_switch: tokio::sync::Mutex::new(()),
        });
        Self {
            node_id,
            db,
            world_hub,
            policy_gate,
            worktree_manager,
            bots,
            projects,
            prompts,
            background_lanes: Mutex::new(HashMap::new()),
            chat,
            active_sessions,
            callback_tx,
            turn_limits,
            resuming: Arc::new(Mutex::new(HashSet::new())),
            paused: Arc::new(AtomicBool::new(false)),
        }
    }

    /// The global *Pause All Bots & Triggers* flag. Share this one flag with the trigger
    /// engines, so one switch pauses triggers, new turns and group chat wakes (review-3 R22).
    pub fn pause_flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.paused)
    }

    /// `true` while all Bots are paused: new turns are refused.
    pub fn is_paused(&self) -> bool {
        self.paused.load(Ordering::SeqCst)
    }

    /// Sets the global pause. Turns already running or queued are not cancelled.
    pub fn set_paused(&self, paused: bool) {
        self.paused.store(paused, Ordering::SeqCst);
    }

    fn ensure_not_paused(&self) -> Result<()> {
        if self.is_paused() {
            return Err(CoreError::Paused);
        }
        Ok(())
    }

    /// Sets how long a cancelled turn may run on before the scheduler drops it and frees its
    /// lane slot (default [`DEFAULT_TURN_CANCEL_DEADLINE`]).
    pub fn with_turn_cancel_deadline(mut self, deadline: Duration) -> Self {
        self.turn_limits.cancel_deadline = deadline;
        match Arc::get_mut(&mut self.chat) {
            Some(chat) => chat.limits.cancel_deadline = deadline,
            None => tracing::warn!("chat lane already shared; cancel deadline not applied to chat"),
        }
        self
    }

    /// Sets how long an idle chat session keeps its worker task (default
    /// [`DEFAULT_CHAT_WORKER_IDLE_TIMEOUT`]). The next turn starts a new worker.
    pub fn with_chat_worker_idle_timeout(mut self, timeout: Duration) -> Self {
        match Arc::get_mut(&mut self.chat) {
            Some(chat) => chat.idle_timeout = timeout,
            None => tracing::warn!("chat lane already shared; idle timeout not applied"),
        }
        self
    }

    /// Number of chat sessions that have a worker task now.
    pub fn chat_worker_count(&self) -> usize {
        self.chat
            .workers
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .len()
    }

    /// Number of turns executing now.
    pub fn running_turn_count(&self) -> usize {
        self.turn_limits.running.load(Ordering::SeqCst)
    }

    /// Shutdown drain: cancels every session with a queued or running turn, then waits up to
    /// `timeout` for the running turns to return. Returns how many turns still run after that
    /// (the caller then kills their process groups).
    pub async fn drain(&self, timeout: Duration) -> usize {
        let ids: Vec<SessionId> = {
            let active = self
                .active_sessions
                .read()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            active.keys().cloned().collect()
        };
        for id in ids {
            let busy = matches!(
                self.db.sessions().get_session(&id).await,
                Ok(Some(record)) if matches!(
                    record.state,
                    SessionState::Queued | SessionState::Thinking | SessionState::Acting
                )
            );
            if busy {
                if let Err(err) = self.cancel_session(&id).await {
                    tracing::warn!(session_id = %id, error = %err, "could not cancel session on shutdown");
                }
            }
        }
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            let running = self.running_turn_count();
            if running == 0 || tokio::time::Instant::now() >= deadline {
                if running > 0 {
                    tracing::warn!(running, "turns still running after the shutdown drain");
                }
                return running;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    }

    /// Registers a persistent Bot manifest and optional workspace directory for system context loading
    /// and per-Bot background pool sizing (`max_concurrent_sessions`).
    pub fn register_bot(
        &self,
        scope_project_id: Option<ProjectId>,
        bot_id: BotId,
        manifest: BotManifest,
        workspace_dir: Option<PathBuf>,
    ) {
        let max_conc = manifest.max_concurrent_sessions.max(1);
        let registered = RegisteredBot {
            manifest: manifest.clone(),
            workspace_dir,
        };
        {
            let mut guard = self
                .bots
                .write()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard.insert((scope_project_id.clone(), bot_id.clone()), registered);
        }

        // Ensure the background lane exists with the configured concurrency cap; a changed
        // cap applies to the existing lane at once.
        let lane_key = bot_lane_key(scope_project_id.as_ref(), &bot_id);
        {
            let mut lanes = self
                .background_lanes
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            match lanes.get_mut(&lane_key) {
                Some(lane) => lane.resize(max_conc),
                None => {
                    lanes.insert(lane_key, self.spawn_background_lane(max_conc));
                }
            }
        }

        // Ensure Bot exists in WorldHub.
        let existing_in_world = self
            .world_hub
            .bot(scope_project_id.as_ref(), &bot_id)
            .is_some();
        if !existing_in_world {
            self.world_hub.upsert_bot(WorldBot {
                id: bot_id,
                node_id: self.node_id.clone(),
                project_id: scope_project_id,
                name: manifest.name,
                role: manifest.role,
                state: bs_proto::BotState::Idle,
                activity: ActivityKind::Idle,
                paused: false,
                project_ids: Vec::new(),
                coordinator: manifest.coordinator,
            });
        }
    }

    /// Registers a Project for context manifest summaries and isolated git worktree creation.
    pub fn register_project(&self, project: RegisteredProject) {
        self.world_hub
            .set_project_bots(&project.project_id, &project.manifest.bots);
        let mut guard = self
            .projects
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.insert(project.project_id.clone(), project);
    }

    /// Replaces the name, icon and Bots of a registered Project (its `project.settings.toml`).
    /// Returns `false` and changes nothing when the Project is not registered (its
    /// `project.toml` waits for approval): it is registered with its settings once trusted.
    pub fn update_project_settings(
        &self,
        project_id: &ProjectId,
        settings: &ProjectSettings,
    ) -> bool {
        let mut guard = self
            .projects
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let Some(project) = guard.get_mut(project_id) else {
            return false;
        };
        project.name = settings.name.clone();
        project.manifest = project.manifest.clone().with_settings(settings.clone());
        drop(guard);
        self.world_hub.set_project_bots(project_id, &settings.bots);
        true
    }

    /// `true` when `bot_id` may work in `project_id`: a global Bot listed in the Project's
    /// `project.settings.toml` `bots` (once its `project.toml` is trusted), or a Bot scoped to
    /// that Project.
    pub fn bot_attached_to_project(&self, project_id: &ProjectId, bot_id: &BotId) -> bool {
        self.prompts.bot_in_project(project_id, bot_id)
    }

    /// The registered Bots of a scope: for a Project, its own Bots and the global Bots attached
    /// to it; without a Project, the global Bots.
    pub fn project_bots(&self, project_id: Option<&ProjectId>) -> Vec<RegisteredBotInfo> {
        self.prompts.project_bots(project_id)
    }

    /// Refuses a session of a Bot in a registered (trusted) Project that does not include it.
    /// The executor checks again before every turn against the stored, trusted `project.toml`.
    fn ensure_bot_attached(
        &self,
        project_id: Option<&ProjectId>,
        bot_id: Option<&BotId>,
    ) -> Result<()> {
        let (Some(project_id), Some(bot_id)) = (project_id, bot_id) else {
            return Ok(());
        };
        if !self.is_project_registered(project_id)
            || self.bot_attached_to_project(project_id, bot_id)
        {
            return Ok(());
        }
        Err(CoreError::BotNotAttached {
            bot_id: bot_id.clone(),
            project_id: project_id.clone(),
        })
    }

    /// Removes a Bot registration (for example when its `bot.toml` changed outside Bot Swarm and
    /// waits for approval, `SEC-S2`). Returns `true` if the Bot was registered.
    ///
    /// Running sessions are not stopped. The executor checks trust again before every turn.
    pub fn unregister_bot(&self, scope_project_id: Option<&ProjectId>, bot_id: &BotId) -> bool {
        let mut guard = self
            .bots
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard
            .remove(&(scope_project_id.cloned(), bot_id.clone()))
            .is_some()
    }

    /// Returns `true` if the Bot is registered with this scheduler.
    pub fn is_bot_registered(&self, scope_project_id: Option<&ProjectId>, bot_id: &BotId) -> bool {
        self.bots
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .contains_key(&(scope_project_id.cloned(), bot_id.clone()))
    }

    /// Removes a Project registration (see [`Self::unregister_bot`]). Returns `true` if the
    /// Project was registered.
    pub fn unregister_project(&self, project_id: &ProjectId) -> bool {
        self.world_hub.set_project_bots(project_id, &[]);
        self.projects
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(project_id)
            .is_some()
    }

    /// Returns `true` if the Project is registered with this scheduler.
    pub fn is_project_registered(&self, project_id: &ProjectId) -> bool {
        self.projects
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .contains_key(project_id)
    }

    /// Lists the registered Bots, sorted by scope and then by `BotId` (deterministic order).
    pub fn registered_bots(&self) -> Vec<RegisteredBotInfo> {
        self.prompts.registered_bots()
    }

    /// Subscribes to [`TaskCallbackEvent`] notifications routed back to `origin_session_id`.
    pub fn subscribe_task_callbacks(&self) -> broadcast::Receiver<(SessionId, TaskCallbackEvent)> {
        self.callback_tx.subscribe()
    }

    /// The restart notices of this boot. The app declares the boot
    /// ([`RestartNotices::begin_boot`]) before [`Self::recover_interrupted_sessions`].
    pub fn restart_notices(&self) -> Arc<RestartNotices> {
        Arc::clone(&self.chat.restart_notices)
    }

    /// Wakes chat session `session_id` with a marked message from Bot Swarm (`prompt`), like a
    /// task callback: the message is recorded in the session's history (role `system`, event
    /// [`BOT_SWARM_NOTICE_SESSION_EVENT`]), and a chat turn with `origin` is persisted and
    /// queued, so the Bot reads it and can tell the user. A restart replays the turn.
    ///
    /// Returns `false` (and does nothing) when the session is unknown or not a chat. Like a
    /// task callback, it is delivered while Bots are paused, to the chat it names (a Bot's
    /// other chats do not get it).
    pub async fn deliver_notice_turn(
        &self,
        session_id: &SessionId,
        origin: ChatTurnOrigin,
        prompt: String,
    ) -> Result<bool> {
        let Some(record) = self.db.sessions().get_session(session_id).await? else {
            return Ok(false);
        };
        if record.kind != SessionKind::Chat {
            return Ok(false);
        }
        self.queue_notice_in(&record, origin, prompt).await?;
        Ok(true)
    }

    /// Records a Bot Swarm notice in chat session `record` and queues its turn there.
    async fn queue_notice_in(
        &self,
        record: &SessionRecord,
        origin: ChatTurnOrigin,
        prompt: String,
    ) -> Result<()> {
        let session_id = &record.session_id;
        let now = now_ms_i64();
        let origin_json = serde_json::to_value(&origin)?;
        self.db
            .sessions()
            .append_session_event(&NewSessionEvent {
                session_id: session_id.clone(),
                seq: None,
                role: "system".to_owned(),
                payload: serde_json::json!({
                    "event": BOT_SWARM_NOTICE_SESSION_EVENT,
                    "origin": origin_json,
                    "text": prompt,
                }),
                created_at_ms: now,
            })
            .await?;
        let pending_id = self
            .db
            .sessions()
            .insert_pending_chat_turn(
                session_id,
                &prompt,
                origin.as_str(),
                Some(&origin_json),
                now,
            )
            .await?;
        self.chat.dispatch(
            record,
            ChatTurn {
                pending_id,
                epoch: 0,
                input_prompt: prompt,
                attachments: Vec::new(),
                done_tx: None,
            },
        )
    }

    /// Creates an interactive `SessionKind::Chat` session without occupying any background worker slot.
    pub async fn start_chat_session(
        &self,
        project_id: Option<ProjectId>,
        bot_id: Option<BotId>,
        channel_key: Option<String>,
        title: String,
        trigger_provenance: Option<TriggerProvenance>,
    ) -> Result<SessionId> {
        self.ensure_bot_attached(project_id.as_ref(), bot_id.as_ref())?;
        let session_id = SessionId::new_ulid();
        let policy_ctx = PolicyCheckContext {
            node_id: self.node_id.clone(),
            project_id: project_id.clone(),
            bot_id: bot_id.clone(),
            session_id: Some(session_id.clone()),
            session_kind: Some(SessionKind::Chat),
            trigger_provenance: trigger_provenance
                .clone()
                .or(Some(TriggerProvenance::UserInteractive)),
        };
        enforce_policy(
            self.policy_gate.as_ref(),
            &policy_ctx,
            &PolicyAction::SessionStart {
                kind: SessionKind::Chat,
            },
        )?;

        let now = now_ms_i64();
        let record = SessionRecord {
            session_id: session_id.clone(),
            project_id,
            bot_id,
            kind: SessionKind::Chat,
            channel_key,
            origin_session_id: None,
            title,
            state: SessionState::Completed,
            worktree_path: None,
            worktree_branch: None,
            trigger_provenance: trigger_provenance.or(Some(TriggerProvenance::UserInteractive)),
            created_at_ms: now,
            updated_at_ms: now,
        };

        self.db.sessions().upsert_session(&record).await?;
        self.world_hub.upsert_session(session_record_to_world(
            &self.node_id,
            &record,
            ActivityKind::Idle,
        ));

        Ok(session_id)
    }

    /// Enqueues a chat turn onto the session's dedicated interactive FIFO queue.
    ///
    /// Returns a oneshot receiver yielding the turn's result once complete. This path never waits
    /// on `max_concurrent_sessions`. The turn is persisted until it ends, so a restart replays
    /// it (review-3 R5).
    pub async fn submit_chat_turn(
        &self,
        session_id: &SessionId,
        user_message: String,
    ) -> Result<oneshot::Receiver<Result<SessionTurnResult>>> {
        self.submit_chat_turn_with_attachments(session_id, user_message, Vec::new())
            .await
    }

    /// Like [`Self::submit_chat_turn`], for a user message with attached files. The files must
    /// already be stored in the session's attachment folder; the `user` session event and the
    /// queued turn keep their metadata, so the transcript shows them and a restart replays
    /// the turn with them.
    pub async fn submit_chat_turn_with_attachments(
        &self,
        session_id: &SessionId,
        user_message: String,
        attachments: Vec<ChatAttachment>,
    ) -> Result<oneshot::Receiver<Result<SessionTurnResult>>> {
        self.submit_chat_turn_with_origin(
            session_id,
            user_message,
            ChatTurnOrigin::User { attachments },
        )
        .await
    }

    /// Like [`Self::submit_chat_turn`], with the origin persisted alongside the queued turn.
    pub async fn submit_chat_turn_with_origin(
        &self,
        session_id: &SessionId,
        message: String,
        origin: ChatTurnOrigin,
    ) -> Result<oneshot::Receiver<Result<SessionTurnResult>>> {
        self.ensure_not_paused()?;
        let record = self.chat_record(session_id).await?;
        if matches!(origin, ChatTurnOrigin::User { .. }) {
            self.ensure_chat_not_finished(session_id).await?;
        }

        let now = now_ms_i64();
        let attachments = match &origin {
            ChatTurnOrigin::User { attachments } => attachments.clone(),
            _ => Vec::new(),
        };
        let mut payload = serde_json::json!({ "text": message });
        if !attachments.is_empty() {
            payload["attachments"] = serde_json::to_value(&attachments)?;
        }
        self.db
            .sessions()
            .append_session_event(&NewSessionEvent {
                session_id: session_id.clone(),
                seq: None,
                role: "user".to_owned(),
                payload,
                created_at_ms: now,
            })
            .await?;
        let origin_json = serde_json::to_value(&origin)?;
        let pending_id = self
            .db
            .sessions()
            .insert_pending_chat_turn(
                session_id,
                &message,
                origin.as_str(),
                Some(&origin_json),
                now,
            )
            .await?;

        let (done_tx, done_rx) = oneshot::channel();
        self.chat.dispatch(
            &record,
            ChatTurn {
                pending_id,
                epoch: 0,
                input_prompt: message,
                attachments,
                done_tx: Some(done_tx),
            },
        )?;
        Ok(done_rx)
    }

    /// Queued group chat wake turns that were not started before the last shutdown. The
    /// [`crate::GroupChatRouter`] replays them with [`Self::replay_pending_chat_turn`].
    pub async fn pending_group_wakes(&self) -> Result<Vec<PendingGroupWake>> {
        let mut out = Vec::new();
        for turn in self.db.sessions().list_pending_chat_turns().await? {
            if turn.started_at_ms.is_some() || turn.origin != "group_wake" {
                continue;
            }
            let origin = turn
                .origin_json
                .clone()
                .and_then(|v| serde_json::from_value::<ChatTurnOrigin>(v).ok());
            if let Some(ChatTurnOrigin::GroupWake {
                channel_id,
                trigger_msg_id,
                bot_id,
            }) = origin
            {
                out.push(PendingGroupWake {
                    turn_id: turn.id,
                    session_id: turn.session_id,
                    channel_id,
                    trigger_msg_id,
                    bot_id,
                });
            }
        }
        Ok(out)
    }

    /// Puts a persisted, not yet started chat turn back on its session's FIFO (restart replay).
    pub async fn replay_pending_chat_turn(
        &self,
        turn_id: i64,
    ) -> Result<oneshot::Receiver<Result<SessionTurnResult>>> {
        // A refused replay stays stored and is replayed at the next start.
        self.ensure_not_paused()?;
        let turn = self
            .db
            .sessions()
            .list_pending_chat_turns()
            .await?
            .into_iter()
            .find(|t| t.id == turn_id && t.started_at_ms.is_none())
            .ok_or_else(|| {
                CoreError::InvalidOperation(format!("no queued chat turn `{turn_id}`"))
            })?;
        let record = self.chat_record(&turn.session_id).await?;
        let (done_tx, done_rx) = oneshot::channel();
        self.chat.dispatch(
            &record,
            ChatTurn {
                pending_id: turn.id,
                epoch: 0,
                attachments: pending_turn_attachments(turn.origin_json.as_ref()),
                input_prompt: turn.input_prompt,
                done_tx: Some(done_tx),
            },
        )?;
        Ok(done_rx)
    }

    async fn chat_record(&self, session_id: &SessionId) -> Result<SessionRecord> {
        let record = self
            .db
            .sessions()
            .get_session(session_id)
            .await?
            .ok_or_else(|| CoreError::SessionNotFound(session_id.clone()))?;
        if record.kind != SessionKind::Chat {
            return Err(CoreError::InvalidOperation(format!(
                "session `{session_id}` is `{}`, expected `chat`",
                record.kind
            )));
        }
        Ok(record)
    }

    /// Convenience helper that submits an interactive chat turn and awaits its completion.
    pub async fn run_chat_turn(
        &self,
        session_id: &SessionId,
        user_message: String,
    ) -> Result<SessionTurnResult> {
        let rx = self.submit_chat_turn(session_id, user_message).await?;
        rx.await
            .map_err(|_| CoreError::ChannelClosed("chat turn completion"))?
    }

    /// Starts a background `task` or `automation` session in the Bot's bounded worker pool.
    ///
    /// Sessions exceeding `max_concurrent_sessions` enter `SessionState::Queued` in SQLite and
    /// `WorldHub` and promote FIFO when permits free up.
    pub async fn start_background_session(
        &self,
        req: BackgroundSessionRequest,
    ) -> Result<SessionId> {
        self.ensure_not_paused()?;
        if !matches!(req.kind, SessionKind::Task | SessionKind::Automation) {
            return Err(CoreError::InvalidOperation(format!(
                "start_background_session requires `task` or `automation`, got `{}`",
                req.kind
            )));
        }
        let session_id = SessionId::new_ulid();
        self.enqueue_background_session(session_id.clone(), None, req)
            .await?;
        Ok(session_id)
    }

    /// Like [`Self::start_background_session`], but with a caller-chosen `session_id` and an
    /// optional origin session that receives the task callback.
    ///
    /// Callers that must persist state keyed by the session before its first turn can start
    /// (for example a workflow run journal) use this entry point.
    pub async fn start_background_session_with_id(
        &self,
        session_id: SessionId,
        origin_session_id: Option<SessionId>,
        req: BackgroundSessionRequest,
    ) -> Result<()> {
        self.ensure_not_paused()?;
        if !matches!(req.kind, SessionKind::Task | SessionKind::Automation) {
            return Err(CoreError::InvalidOperation(format!(
                "start_background_session requires `task` or `automation`, got `{}`",
                req.kind
            )));
        }
        if self.db.sessions().get_session(&session_id).await?.is_some() {
            return Err(CoreError::InvalidOperation(format!(
                "session `{session_id}` already exists"
            )));
        }
        self.enqueue_background_session(session_id, origin_session_id, req)
            .await
    }

    /// Puts a `task` / `automation` session that is `WaitingInput` back on its Bot lane with its
    /// persisted seed (for example after a workflow approval step was answered).
    ///
    /// Only one resume of a session can win: a second concurrent call gets
    /// [`CoreError::InvalidOperation`] (review-3 R23).
    pub async fn resume_waiting_session(&self, session_id: &SessionId) -> Result<()> {
        let claim = self.claim_waiting_session(session_id).await?;
        self.resume_claimed_session(claim).await
    }

    /// First half of [`Self::resume_waiting_session`]: checks that the session waits for input
    /// and claims its resume for this caller. While the claim lives, other claims fail. Use it
    /// to record the answer (for example a workflow approval) only once, then call
    /// [`Self::resume_claimed_session`].
    pub async fn claim_waiting_session(&self, session_id: &SessionId) -> Result<ResumeClaim> {
        self.ensure_not_paused()?;
        let claim = {
            let mut in_flight = self
                .resuming
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if !in_flight.insert(session_id.clone()) {
                return Err(CoreError::InvalidOperation(format!(
                    "session `{session_id}` is already being resumed"
                )));
            }
            ResumeClaim {
                session_id: session_id.clone(),
                in_flight: Arc::clone(&self.resuming),
            }
        };
        let record = self
            .db
            .sessions()
            .get_session(session_id)
            .await?
            .ok_or_else(|| CoreError::SessionNotFound(session_id.clone()))?;
        if !matches!(record.kind, SessionKind::Task | SessionKind::Automation) {
            return Err(CoreError::InvalidOperation(format!(
                "only `task` and `automation` sessions can be resumed, got `{}`",
                record.kind
            )));
        }
        if record.state != SessionState::WaitingInput {
            return Err(CoreError::InvalidOperation(format!(
                "session `{session_id}` is `{}`, not waiting for input",
                record.state
            )));
        }
        let live = {
            let active = self
                .active_sessions
                .read()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            active.contains_key(session_id)
        };
        if live {
            return Err(CoreError::InvalidOperation(format!(
                "session `{session_id}` is still finishing its last turn; try again"
            )));
        }
        Ok(claim)
    }

    /// Second half of [`Self::resume_waiting_session`]: moves the claimed session from
    /// `WaitingInput` to `Queued` (compare-and-set, so a resume from another process cannot
    /// win too) and puts it on its Bot lane.
    pub async fn resume_claimed_session(&self, claim: ResumeClaim) -> Result<()> {
        let session_id = claim.session_id.clone();
        let record = self
            .db
            .sessions()
            .get_session(&session_id)
            .await?
            .ok_or_else(|| CoreError::SessionNotFound(session_id.clone()))?;
        let seed = self.load_task_seed(&session_id).await?.ok_or_else(|| {
            CoreError::InvalidOperation(format!("session `{session_id}` has no persisted input"))
        })?;
        let result = self
            .requeue_session(
                record,
                seed,
                "resumed_after_input",
                &[SessionState::WaitingInput],
            )
            .await;
        drop(claim);
        match result? {
            true => Ok(()),
            false => Err(CoreError::InvalidOperation(format!(
                "session `{session_id}` failed: {WORKTREE_UNAVAILABLE}"
            ))),
        }
    }

    /// Spawns an isolated `SessionKind::Task` from an active `SessionKind::Chat` session (`FR-U3`, `FR-S2`).
    ///
    /// Seeds the task **only** with `SOUL.md` + `AGENTS.md` + recent Bot `memory/` + Project Context
    /// Manifest + `distilled_brief` + `context_refs` (never raw noisy chat history).
    pub async fn spawn_task_from_chat(
        &self,
        origin_session_id: &SessionId,
        title: String,
        distilled_brief: String,
        context_refs: Vec<String>,
        isolate_worktree: bool,
        workflow_id: Option<String>,
    ) -> Result<SessionId> {
        let origin = self.chat_origin(origin_session_id).await?;
        let req = BackgroundSessionRequest {
            project_id: origin.project_id.clone(),
            bot_id: origin.bot_id.clone(),
            kind: SessionKind::Task,
            title,
            prompt: distilled_brief.clone(),
            distilled_brief: Some(distilled_brief),
            context_refs,
            workflow_id,
            isolate_worktree,
            trigger_provenance: origin.trigger_provenance.clone(),
        };
        self.start_task_for_chat(&origin, req).await
    }

    /// Starts a `task` session of another Bot, `bot_id` in `project_id` (`None`: no Project),
    /// for the coordinator's chat `origin_session_id` (`bot.delegate_task`). The task's
    /// callback goes to that chat. The Bot must be registered (trusted) and, in a Project,
    /// attached to it.
    pub async fn delegate_task_from_chat(
        &self,
        origin_session_id: &SessionId,
        project_id: Option<ProjectId>,
        bot_id: BotId,
        title: String,
        brief: String,
        isolate_worktree: bool,
    ) -> Result<SessionId> {
        let origin = self.chat_origin(origin_session_id).await?;
        let registered = self.is_bot_registered(None, &bot_id)
            || project_id
                .as_ref()
                .is_some_and(|p| self.is_bot_registered(Some(p), &bot_id));
        if !registered {
            return Err(CoreError::InvalidOperation(format!(
                "Bot `{bot_id}` is not ready on this node (unknown, or its bot.toml waits for \
                 the user's approval)"
            )));
        }
        if origin.bot_id.as_ref() == Some(&bot_id) && origin.project_id == project_id {
            return Err(CoreError::InvalidOperation(
                "this is your own Bot: use session.spawn_task for your own work".to_owned(),
            ));
        }
        let req = BackgroundSessionRequest {
            project_id,
            bot_id: Some(bot_id),
            kind: SessionKind::Task,
            title,
            prompt: brief.clone(),
            distilled_brief: Some(brief),
            context_refs: Vec::new(),
            workflow_id: None,
            isolate_worktree,
            trigger_provenance: origin.trigger_provenance.clone(),
        };
        self.start_task_for_chat(&origin, req).await
    }

    /// The `chat` session that starts a task.
    async fn chat_origin(&self, origin_session_id: &SessionId) -> Result<SessionRecord> {
        self.ensure_not_paused()?;
        let origin = self
            .db
            .sessions()
            .get_session(origin_session_id)
            .await?
            .ok_or_else(|| CoreError::SessionNotFound(origin_session_id.clone()))?;
        if origin.kind != SessionKind::Chat {
            return Err(CoreError::InvalidOperation(format!(
                "a task needs a `chat` origin session, got `{}`",
                origin.kind
            )));
        }
        Ok(origin)
    }

    /// Queues the task `req` with `origin` as the chat that gets its callback.
    async fn start_task_for_chat(
        &self,
        origin: &SessionRecord,
        req: BackgroundSessionRequest,
    ) -> Result<SessionId> {
        let task_session_id = SessionId::new_ulid();
        let title = req.title.clone();
        self.enqueue_background_session(
            task_session_id.clone(),
            Some(origin.session_id.clone()),
            req,
        )
        .await?;

        self.world_hub.emit_flow(FlowEdge {
            id: format!("flow_{}", ulid::Ulid::new().to_string().to_lowercase()),
            timestamp_ms: now_ms_u64(),
            from_id: origin.session_id.to_string(),
            to_id: task_session_id.to_string(),
            kind: FlowKind::TaskSpawned,
            summary: title,
        });

        Ok(task_session_id)
    }

    /// Sends a high-priority live steering instruction to a running or queued session.
    pub async fn steer_session(&self, session_id: &SessionId, instruction: String) -> Result<()> {
        let handle = {
            let guard = self
                .active_sessions
                .read()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard.get(session_id).cloned()
        };

        let Some(handle) = handle else {
            return Err(CoreError::SessionNotFound(session_id.clone()));
        };

        self.db
            .sessions()
            .append_session_event(&NewSessionEvent {
                session_id: session_id.clone(),
                seq: None,
                role: "steer".to_owned(),
                payload: serde_json::json!({ "instruction": instruction }),
                created_at_ms: now_ms_i64(),
            })
            .await?;

        let tx = {
            let guard = handle
                .steer_tx
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard.clone()
        };
        tx.send(instruction)
            .map_err(|_| CoreError::ChannelClosed("session steer receiver"))?;

        Ok(())
    }

    /// Cancels a running or queued session immediately via its [`CancellationToken`].
    ///
    /// For a `chat` session this also drops every turn still waiting in its FIFO (their
    /// receivers get [`CoreError::Cancelled`]). A background session that already ended keeps
    /// its final state.
    pub async fn cancel_session(&self, session_id: &SessionId) -> Result<()> {
        let handle = {
            let guard = self
                .active_sessions
                .read()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard.get(session_id).cloned()
        };

        let record = self
            .db
            .sessions()
            .get_session(session_id)
            .await?
            .ok_or_else(|| CoreError::SessionNotFound(session_id.clone()))?;

        if let Some(handle) = &handle {
            let token = {
                let guard = handle
                    .cancel
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                guard.clone()
            };
            token.cancel();
        }
        if record.kind == SessionKind::Chat {
            // Drop the queued turns first, then stop the running one, so the worker does not
            // start the next turn in between.
            let chat_cancel = self.chat.drop_queued_turns(session_id);
            if let Some(ct) = chat_cancel {
                ct.cancel();
            }
            self.db
                .sessions()
                .delete_pending_chat_turns_for_session(session_id)
                .await?;
        }

        let now = now_ms_i64();
        let applied = if record.kind == SessionKind::Chat {
            self.db
                .sessions()
                .update_session_state(session_id, SessionState::Cancelled, now)
                .await?
        } else {
            self.db
                .sessions()
                .transition_session_state(
                    session_id,
                    &[
                        SessionState::Queued,
                        SessionState::Thinking,
                        SessionState::Acting,
                        SessionState::WaitingInput,
                    ],
                    SessionState::Cancelled,
                    now,
                )
                .await?
        };

        if applied {
            let mut record = record;
            record.state = SessionState::Cancelled;
            record.updated_at_ms = now;
            self.world_hub.upsert_session(session_record_to_world(
                &self.node_id,
                &record,
                ActivityKind::Idle,
            ));
            expire_access_requests(&self.db, session_id).await;
        }

        Ok(())
    }

    async fn enqueue_background_session(
        &self,
        session_id: SessionId,
        origin_session_id: Option<SessionId>,
        req: BackgroundSessionRequest,
    ) -> Result<()> {
        self.ensure_bot_attached(req.project_id.as_ref(), req.bot_id.as_ref())?;
        let policy_ctx = PolicyCheckContext {
            node_id: self.node_id.clone(),
            project_id: req.project_id.clone(),
            bot_id: req.bot_id.clone(),
            session_id: Some(session_id.clone()),
            session_kind: Some(req.kind),
            trigger_provenance: req.trigger_provenance.clone(),
        };
        enforce_policy(
            self.policy_gate.as_ref(),
            &policy_ctx,
            &PolicyAction::SessionStart { kind: req.kind },
        )?;

        // A task that asked for isolation never runs in the shared checkout: no repository to
        // isolate from is an error, not a silent fallback.
        let worktree = if req.isolate_worktree {
            Some(
                self.create_task_worktree(
                    req.project_id.as_ref(),
                    req.bot_id.as_ref(),
                    &session_id,
                    &req.title,
                )
                .await?,
            )
        } else {
            None
        };

        let system_context = self
            .build_distilled_task_system_context(
                req.project_id.as_ref(),
                req.bot_id.as_ref(),
                req.distilled_brief.as_deref(),
                &req.context_refs,
            )
            .await;

        let now = now_ms_i64();
        let record = SessionRecord {
            session_id: session_id.clone(),
            project_id: req.project_id.clone(),
            bot_id: req.bot_id.clone(),
            kind: req.kind,
            channel_key: None,
            origin_session_id,
            title: req.title.clone(),
            state: SessionState::Queued,
            worktree_path: worktree
                .as_ref()
                .map(|wt| wt.worktree_path.to_string_lossy().into_owned()),
            worktree_branch: worktree.as_ref().map(|wt| wt.branch_name.clone()),
            trigger_provenance: req.trigger_provenance,
            created_at_ms: now,
            updated_at_ms: now,
        };

        self.db.sessions().upsert_session(&record).await?;
        self.db
            .sessions()
            .append_session_event(&NewSessionEvent {
                session_id: session_id.clone(),
                seq: None,
                role: TASK_SEED_EVENT_ROLE.to_owned(),
                payload: serde_json::json!({
                    "prompt": req.prompt,
                    "distilled_brief": req.distilled_brief,
                    "context_refs": req.context_refs,
                    "workflow_id": req.workflow_id,
                }),
                created_at_ms: now,
            })
            .await?;

        self.world_hub.upsert_session(session_record_to_world(
            &self.node_id,
            &record,
            ActivityKind::Idle,
        ));

        self.dispatch_to_background_lane(
            record,
            TaskSeed {
                prompt: req.prompt,
                distilled_brief: req.distilled_brief,
                context_refs: req.context_refs,
                workflow_id: req.workflow_id,
            },
            system_context,
            worktree.map(|wt| wt.worktree_path),
        )
        .await
    }

    /// Registers the live steer/cancel handle for `record` and hands the job to its Bot lane.
    async fn dispatch_to_background_lane(
        &self,
        record: SessionRecord,
        seed: TaskSeed,
        system_context: String,
        worktree_path: Option<PathBuf>,
    ) -> Result<()> {
        let session_id = record.session_id.clone();
        let cancel = CancellationToken::new();
        let (steer_tx, steer_rx) = mpsc::unbounded_channel();
        {
            let mut active = self
                .active_sessions
                .write()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            active.insert(
                session_id.clone(),
                ActiveSessionHandle {
                    steer_tx: Arc::new(Mutex::new(steer_tx)),
                    cancel: Arc::new(Mutex::new(cancel.clone())),
                },
            );
        }

        let lane_tx = self
            .ensure_background_lane(record.project_id.as_ref(), record.bot_id.as_ref())
            .await;
        lane_tx
            .send(QueuedBackgroundJob {
                session_id,
                record,
                input_prompt: seed.prompt,
                distilled_brief: seed.distilled_brief,
                context_refs: seed.context_refs,
                workflow_id: seed.workflow_id,
                system_context,
                worktree_path,
                cancel,
                steer_rx,
            })
            .map_err(|_| CoreError::ChannelClosed("bot background lane"))?;

        Ok(())
    }

    /// Restart recovery: reconciles sessions persisted as `queued` / `thinking` / `acting`
    /// that are not live in this process (the previous host process died mid-turn).
    ///
    /// - `task` / `automation` sessions whose seed input (`task_seed` event) is persisted are
    ///   requeued on their Bot lane with the same `SessionId`.
    ///   Sessions bound to a deterministic workflow are requeued the same way; the executor
    ///   resumes their run from the last workflow journal checkpoint.
    /// - Everything else (chat turns, sessions without persisted input) is marked `Failed`
    ///   with [`INTERRUPTED_BY_RESTART`]; tasks spawned from chat notify their origin session.
    ///
    /// Call once at host startup, after Bots and Projects are registered.
    ///
    /// When the app declared the boot ([`RestartNotices::begin_boot`]), recovery also records
    /// what each session lost, for the restart notice of its next turn.
    pub async fn recover_interrupted_sessions(&self) -> Result<RecoveryReport> {
        let result = self.recover_interrupted_sessions_inner().await;
        // Turns that wait for their restart notice go on, also after a failed recovery.
        self.chat.restart_notices.recovery_done();
        result
    }

    async fn recover_interrupted_sessions_inner(&self) -> Result<RecoveryReport> {
        let notices = self.chat.restart_notices.boot().is_some();
        // Taken first: failing a task below queues callback turns that must not be replayed.
        let queued_chat_turns = self.db.sessions().list_pending_chat_turns().await?;
        // Open access requests before recovery: the ones that expire below are listed in the
        // restart notices.
        let pending_access = if notices {
            self.db
                .access()
                .list_requests(Some(bs_storage::ACCESS_STATUS_PENDING), 1000)
                .await?
        } else {
            Vec::new()
        };
        let sessions = self.db.sessions().list_sessions(None, None).await?;
        let mut report = RecoveryReport::default();

        for record in sessions {
            if !matches!(
                record.state,
                SessionState::Queued | SessionState::Thinking | SessionState::Acting
            ) {
                continue;
            }
            let already_live = {
                let active = self
                    .active_sessions
                    .read()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                active.contains_key(&record.session_id)
            };
            if already_live {
                continue;
            }

            let seed = if matches!(record.kind, SessionKind::Task | SessionKind::Automation) {
                self.load_task_seed(&record.session_id).await?
            } else {
                None
            };

            let interrupted = record.clone();
            match seed {
                // Workflow-bound sessions are requeued too: the executor resumes the run from
                // its workflow journal checkpoint instead of starting over.
                Some(seed) => {
                    let session_id = record.session_id.clone();
                    if self.requeue_recovered_session(record, seed).await? {
                        report.requeued.push(session_id);
                        if notices {
                            self.record_interrupted(&interrupted, None);
                        }
                    } else {
                        report.failed.push(session_id);
                        if notices {
                            self.record_interrupted(&interrupted, Some(WORKTREE_UNAVAILABLE));
                        }
                    }
                }
                None => {
                    let session_id = record.session_id.clone();
                    self.fail_interrupted_session(record).await?;
                    report.failed.push(session_id);
                    if notices {
                        self.record_interrupted(&interrupted, Some(INTERRUPTED_BY_RESTART));
                    }
                }
            }
        }

        report.replayed_chat_turns = self.replay_queued_chat_turns(queued_chat_turns).await?;
        report.pruned_worktrees = self.sweep_task_worktrees().await;
        // After the sessions above were failed: requests of every ended session expire.
        report.expired_access_requests =
            self.db.access().expire_pending_for_ended_sessions().await?;
        if report.expired_access_requests > 0 && !pending_access.is_empty() {
            self.record_expired_access(pending_access).await?;
        }

        if !report.requeued.is_empty()
            || !report.failed.is_empty()
            || report.replayed_chat_turns > 0
        {
            tracing::info!(
                requeued = report.requeued.len(),
                failed = report.failed.len(),
                replayed_chat_turns = report.replayed_chat_turns,
                "recovered sessions interrupted by host restart"
            );
        }
        Ok(report)
    }

    /// Records, for the restart notices, that recovery requeued `record` (`failed` is `None`)
    /// or failed it with reason `failed`: in the session itself and in the chat that started
    /// it.
    fn record_interrupted(&self, record: &SessionRecord, failed: Option<&str>) {
        let notices = &self.chat.restart_notices;
        let own = match (record.kind, failed) {
            (SessionKind::Chat, _) => format!(
                "Your turn that was running was stopped and failed (`{INTERRUPTED_BY_RESTART}`). \
                 Subagents it had started ended. What it did not finish is not done."
            ),
            (_, None) => "This session was interrupted and requeued: it starts again from its \
                          task prompt. Subagents it had started ended."
                .to_owned(),
            (_, Some(reason)) => format!(
                "This session was interrupted and failed (`{reason}`). Subagents it had started \
                 ended."
            ),
        };
        notices.record_loss(&record.session_id, own);
        if let Some(origin) = &record.origin_session_id {
            let what = match failed {
                None => "was interrupted and requeued; it runs again".to_owned(),
                Some(reason) => format!("was interrupted and failed (`{reason}`)"),
            };
            notices.record_loss(
                origin,
                format!(
                    "Your task `{}` (session `{}`) {what}.",
                    record.title, record.session_id
                ),
            );
        }
    }

    /// Records, for the restart notices, the access requests of `pending` that recovery
    /// expired: in the session that asked and in the chat that started it.
    async fn record_expired_access(
        &self,
        pending: Vec<bs_storage::AccessRequestRecord>,
    ) -> Result<()> {
        let still_pending: HashSet<String> = self
            .db
            .access()
            .list_requests(Some(bs_storage::ACCESS_STATUS_PENDING), 1000)
            .await?
            .into_iter()
            .map(|request| request.id)
            .collect();
        let notices = &self.chat.restart_notices;
        for request in pending {
            if still_pending.contains(&request.id) {
                continue;
            }
            let session_id = SessionId::new(request.session_id.clone());
            notices.record_loss(
                &session_id,
                format!(
                    "Your access request `{}` ({}) expired. Ask again if you still need it.",
                    request.id, request.summary
                ),
            );
            let origin = self
                .db
                .sessions()
                .get_session(&session_id)
                .await?
                .and_then(|record| record.origin_session_id);
            if let Some(origin) = origin {
                notices.record_loss(
                    &origin,
                    format!(
                        "The access request `{}` ({}) of your task session `{session_id}` \
                         expired.",
                        request.id, request.summary
                    ),
                );
            }
        }
        Ok(())
    }

    /// Startup sweep (`FR-S13`): drops git's records of worktree directories that are gone,
    /// then removes the worktree and branch of every finished session that left no work (see
    /// [`settle_task_worktree`]). Returns how many were removed.
    async fn sweep_task_worktrees(&self) -> usize {
        let project_ids: Vec<ProjectId> = {
            let guard = self
                .projects
                .read()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard.keys().cloned().collect()
        };
        let mut repos: Vec<PathBuf> = project_ids
            .iter()
            .filter_map(|id| registered_worktree_repo(&self.projects, Some(id)).ok())
            .map(|(repo, _)| repo)
            .filter(|repo| repo.is_dir())
            .collect();
        repos.sort();
        repos.dedup();
        for repo in repos {
            if let Err(err) = self.worktree_manager.prune_stale_worktrees(&repo).await {
                tracing::debug!(repo = %repo.display(), error = %err, "git worktree prune failed");
            }
        }
        let sessions = match self.db.sessions().list_sessions(None, None).await {
            Ok(sessions) => sessions,
            Err(err) => {
                tracing::warn!(error = %err, "cannot list sessions for the worktree sweep");
                return 0;
            }
        };
        let mut pruned = 0;
        for mut record in sessions {
            if record.worktree_branch.is_none() || !record.state.is_terminal() {
                continue;
            }
            if settle_task_worktree(&self.chat, &mut record).await {
                self.world_hub.upsert_session(session_record_to_world(
                    &self.node_id,
                    &record,
                    activity_for_final_state(record.state),
                ));
                pruned += 1;
            }
        }
        pruned
    }

    /// Restart recovery for the chat lane: a turn that had started died with the old process
    /// (its session was failed above), so it is dropped; turns still waiting are put back on
    /// their session's FIFO in order. Group chat wakes stay persisted for the router, which
    /// posts their answers.
    async fn replay_queued_chat_turns(
        &self,
        queued: Vec<bs_storage::PendingChatTurnRecord>,
    ) -> Result<usize> {
        let mut replayed = 0;
        for turn in queued {
            if turn.started_at_ms.is_some() {
                self.db.sessions().delete_pending_chat_turn(turn.id).await?;
                continue;
            }
            if turn.origin == "group_wake" {
                continue;
            }
            let record = match self.chat_record(&turn.session_id).await {
                Ok(record) => record,
                Err(err) => {
                    tracing::warn!(session_id = %turn.session_id, error = %err, "dropping queued chat turn");
                    self.db.sessions().delete_pending_chat_turn(turn.id).await?;
                    continue;
                }
            };
            self.chat.dispatch(
                &record,
                ChatTurn {
                    pending_id: turn.id,
                    epoch: 0,
                    attachments: pending_turn_attachments(turn.origin_json.as_ref()),
                    input_prompt: turn.input_prompt,
                    done_tx: None,
                },
            )?;
            replayed += 1;
        }
        Ok(replayed)
    }

    async fn load_task_seed(&self, session_id: &SessionId) -> Result<Option<TaskSeed>> {
        let Some(seed_event) = self
            .db
            .sessions()
            .first_session_event_with_role(session_id, TASK_SEED_EVENT_ROLE)
            .await?
        else {
            return Ok(None);
        };
        let payload = seed_event.payload;
        let Some(prompt) = payload.get("prompt").and_then(|v| v.as_str()) else {
            return Ok(None);
        };
        let distilled_brief = payload
            .get("distilled_brief")
            .and_then(|v| v.as_str())
            .map(ToOwned::to_owned);
        let context_refs = payload
            .get("context_refs")
            .and_then(|v| v.as_array())
            .map(|items| {
                items
                    .iter()
                    .filter_map(|v| v.as_str().map(ToOwned::to_owned))
                    .collect()
            })
            .unwrap_or_default();
        let workflow_id = payload
            .get("workflow_id")
            .and_then(|v| v.as_str())
            .map(ToOwned::to_owned);
        Ok(Some(TaskSeed {
            prompt: prompt.to_owned(),
            distilled_brief,
            context_refs,
            workflow_id,
        }))
    }

    async fn requeue_recovered_session(
        &self,
        record: SessionRecord,
        seed: TaskSeed,
    ) -> Result<bool> {
        self.requeue_session(
            record,
            seed,
            "requeued_after_restart",
            &[
                SessionState::Queued,
                SessionState::Thinking,
                SessionState::Acting,
            ],
        )
        .await
    }

    /// Puts a persisted background session back on its Bot lane with the same `SessionId`.
    /// The state moves to `Queued` only from one of `from`; otherwise another caller got there
    /// first and this returns [`CoreError::InvalidOperation`].
    ///
    /// Returns `false` when the session was failed instead, because the task worktree it was
    /// isolated in cannot be restored.
    async fn requeue_session(
        &self,
        mut record: SessionRecord,
        seed: TaskSeed,
        event: &str,
        from: &[SessionState],
    ) -> Result<bool> {
        let now = now_ms_i64();
        let moved = self
            .db
            .sessions()
            .transition_session_state(&record.session_id, from, SessionState::Queued, now)
            .await?;
        if !moved {
            return Err(CoreError::InvalidOperation(format!(
                "session `{}` changed state meanwhile; not requeued",
                record.session_id
            )));
        }
        record.state = SessionState::Queued;
        record.updated_at_ms = now;
        self.db
            .sessions()
            .append_session_event(&NewSessionEvent {
                session_id: record.session_id.clone(),
                seq: None,
                role: "system".to_owned(),
                payload: serde_json::json!({ "event": event }),
                created_at_ms: now,
            })
            .await?;
        self.world_hub.upsert_session(session_record_to_world(
            &self.node_id,
            &record,
            ActivityKind::Idle,
        ));

        let system_context = self
            .build_distilled_task_system_context(
                record.project_id.as_ref(),
                record.bot_id.as_ref(),
                seed.distilled_brief.as_deref(),
                &seed.context_refs,
            )
            .await;
        let worktree_path = match self.restore_session_worktree(&mut record).await {
            Ok(path) => path,
            Err(err) => {
                // Running without the worktree would put the task in the shared checkout.
                let reason = format!(
                    "{WORKTREE_UNAVAILABLE}: {err}. The task was not run in the shared checkout."
                );
                tracing::warn!(session_id = %record.session_id, error = %err, "task worktree cannot be restored");
                self.fail_session_with(record, &reason).await?;
                return Ok(false);
            }
        };

        self.dispatch_to_background_lane(record, seed, system_context, worktree_path)
            .await?;
        Ok(true)
    }

    /// The worktree a requeued task must run in, checked out again if it went missing.
    ///
    /// `Ok(None)` when the session never had one. A new path (a session recorded only with its
    /// branch) is written back to the session row.
    async fn restore_session_worktree(
        &self,
        record: &mut SessionRecord,
    ) -> Result<Option<PathBuf>> {
        let (path, branch) = (record.worktree_path.clone(), record.worktree_branch.clone());
        let Some(branch) = branch else {
            return match path.map(PathBuf::from) {
                None => Ok(None),
                Some(p) if p.is_dir() => Ok(Some(p)),
                Some(p) => Err(CoreError::InvalidOperation(format!(
                    "task worktree `{}` is missing and its branch is unknown",
                    p.display()
                ))),
            };
        };
        let (repo_root, base_dir) = self.worktree_repo(record.project_id.as_ref())?;
        let wt_path = path
            .map(PathBuf::from)
            .unwrap_or_else(|| base_dir.join(record.session_id.as_str()));
        let bot_id = record
            .bot_id
            .clone()
            .unwrap_or_else(|| BotId::new("bot_contractor"));
        let wt = self
            .worktree_manager
            .restore_task_worktree(&repo_root, &record.session_id, &bot_id, &branch, &wt_path)
            .await?;
        let wt_path_str = wt.worktree_path.to_string_lossy().into_owned();
        if record.worktree_path.as_deref() != Some(wt_path_str.as_str()) {
            record.worktree_path = Some(wt_path_str);
            self.db.sessions().upsert_session(record).await?;
        }
        Ok(Some(wt.worktree_path))
    }

    async fn fail_interrupted_session(&self, record: SessionRecord) -> Result<()> {
        self.fail_session_with(record, INTERRUPTED_BY_RESTART).await
    }

    /// Fails a background session that cannot run, with `reason` as its final message, and
    /// tells the chat that spawned it.
    async fn fail_session_with(&self, mut record: SessionRecord, reason: &str) -> Result<()> {
        let now = now_ms_i64();
        record.state = SessionState::Failed;
        record.updated_at_ms = now;
        self.db
            .sessions()
            .append_session_event(&NewSessionEvent {
                session_id: record.session_id.clone(),
                seq: None,
                role: "assistant".to_owned(),
                payload: serde_json::json!({
                    "text": reason,
                    "summary": reason,
                    "final_state": SessionState::Failed,
                }),
                created_at_ms: now,
            })
            .await?;
        self.db
            .sessions()
            .update_session_state(&record.session_id, SessionState::Failed, now)
            .await?;
        settle_task_worktree(&self.chat, &mut record).await;
        self.world_hub.upsert_session(session_record_to_world(
            &self.node_id,
            &record,
            ActivityKind::Idle,
        ));
        SessionEventSink::new(Arc::clone(&self.world_hub), record.session_id.clone())
            .turn_finished(SessionState::Failed, reason);
        deliver_task_callback(
            &self.chat,
            &self.callback_tx,
            &record,
            SessionState::Failed,
            reason.to_owned(),
            now,
        )
        .await;
        Ok(())
    }

    /// The repository a project's task worktrees are made from, and the directory they go in.
    ///
    /// Errors when there is nothing to isolate from: no project, a project not registered with
    /// this scheduler (unknown or untrusted), or a project without a local repository.
    fn worktree_repo(&self, project_id: Option<&ProjectId>) -> Result<(PathBuf, PathBuf)> {
        registered_worktree_repo(&self.projects, project_id)
    }

    async fn create_task_worktree(
        &self,
        project_id: Option<&ProjectId>,
        bot_id: Option<&BotId>,
        session_id: &SessionId,
        slug: &str,
    ) -> Result<TaskWorktree> {
        let (repo_root, worktrees_base) = self.worktree_repo(project_id)?;
        let effective_bot = bot_id
            .cloned()
            .unwrap_or_else(|| BotId::new("bot_contractor"));

        let wt = self
            .worktree_manager
            .create_task_worktree(
                &repo_root,
                &worktrees_base,
                &effective_bot,
                session_id,
                slug,
            )
            .await?;
        Ok(wt)
    }

    /// Builds the canonical system preamble (`FR-U5`); see [`PromptSources`].
    async fn bot_system_preamble(
        &self,
        project_id: Option<&ProjectId>,
        bot_id: Option<&BotId>,
        include_project_summary: bool,
    ) -> String {
        self.prompts
            .bot_system_preamble(project_id, bot_id, include_project_summary)
            .await
    }

    async fn build_distilled_task_system_context(
        &self,
        project_id: Option<&ProjectId>,
        bot_id: Option<&BotId>,
        distilled_brief: Option<&str>,
        context_refs: &[String],
    ) -> String {
        let mut sections = Vec::new();
        let bot_ctx = self.bot_system_preamble(project_id, bot_id, false).await;
        if !bot_ctx.trim().is_empty() {
            sections.push(bot_ctx);
        }

        if let Some(proj_id) = project_id {
            let proj = {
                let guard = self
                    .projects
                    .read()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                guard.get(proj_id).cloned()
            };
            if let Some(proj) = proj {
                sections.push(format!(
                    "## Project Context Manifest\n{}",
                    project_manifest_summary(&proj)
                ));
            }
        }

        if let Some(brief) = distilled_brief {
            if !brief.trim().is_empty() {
                sections.push(format!("## Distilled Task Brief\n{}", brief.trim()));
            }
        }

        if !context_refs.is_empty() {
            let refs_list = context_refs
                .iter()
                .map(|r| format!("- {r}"))
                .collect::<Vec<_>>()
                .join("\n");
            sections.push(format!("## Context References\n{refs_list}"));
        }

        sections.join("\n\n")
    }

    async fn ensure_background_lane(
        &self,
        project_id: Option<&ProjectId>,
        bot_id: Option<&BotId>,
    ) -> mpsc::UnboundedSender<QueuedBackgroundJob> {
        let Some(bot_id) = bot_id else {
            let mut lanes = self
                .background_lanes
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let lane = lanes
                .entry("__standalone__".to_owned())
                .or_insert_with(|| self.spawn_background_lane(DEFAULT_MAX_CONCURRENT_SESSIONS));
            return lane.queue_tx.clone();
        };

        // One lane per Bot: a session of a global Bot in a Project uses the global Bot's lane,
        // so the Bot's cap is not multiplied by the Projects it works in (review-3 R9).
        let registered = {
            let guard = self
                .bots
                .read()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            registered_bot(&guard, project_id, bot_id)
                .map(|(scope, bot)| (scope.cloned(), bot.manifest.max_concurrent_sessions))
        };
        let (scope, max_conc) = match registered {
            Some((scope, max)) => (scope, Some(max)),
            None => self.persisted_bot_cap(project_id, bot_id).await,
        };
        let lane_key = bot_lane_key(scope.as_ref(), bot_id);
        let permit_count = max_conc.unwrap_or(DEFAULT_MAX_CONCURRENT_SESSIONS).max(1);

        let mut lanes = self
            .background_lanes
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let lane = lanes
            .entry(lane_key)
            .or_insert_with(|| self.spawn_background_lane(permit_count));
        lane.queue_tx.clone()
    }

    /// Scope and cap of a Bot that is not registered (yet), from its persisted record
    /// ([`bs_storage::BotsRepo::find_bot`]).
    async fn persisted_bot_cap(
        &self,
        project_id: Option<&ProjectId>,
        bot_id: &BotId,
    ) -> (Option<ProjectId>, Option<usize>) {
        match self.db.bots().find_bot(project_id, bot_id).await {
            Ok(Some(rec)) => (
                rec.scope_project_id,
                Some(rec.manifest.max_concurrent_sessions),
            ),
            _ => (project_id.cloned(), None),
        }
    }

    fn spawn_background_lane(&self, max_concurrent_sessions: usize) -> BotBackgroundLane {
        let capacity = max_concurrent_sessions.max(1);
        let semaphore = Arc::new(Semaphore::new(capacity));
        let debt = Arc::new(AtomicUsize::new(0));
        let (queue_tx, mut queue_rx) = mpsc::unbounded_channel::<QueuedBackgroundJob>();

        let sem_clone = Arc::clone(&semaphore);
        let debt_c = Arc::clone(&debt);
        let chat = Arc::clone(&self.chat);
        let active_sessions = Arc::clone(&self.active_sessions);
        let callback_tx = self.callback_tx.clone();
        let limits = self.turn_limits.clone();

        tokio::spawn(async move {
            while let Some(job) = queue_rx.recv().await {
                if job.cancel.is_cancelled() {
                    {
                        let mut active = active_sessions
                            .write()
                            .unwrap_or_else(|poisoned| poisoned.into_inner());
                        active.remove(&job.session_id);
                    }
                    settle_task_worktree_by_id(&chat, &job.session_id).await;
                    continue;
                }

                let permit = tokio::select! {
                    biased;
                    _ = job.cancel.cancelled() => {
                        {
                            let mut active = active_sessions
                                .write()
                                .unwrap_or_else(|poisoned| poisoned.into_inner());
                            active.remove(&job.session_id);
                        }
                        settle_task_worktree_by_id(&chat, &job.session_id).await;
                        continue;
                    }
                    acquired = sem_clone.clone().acquire_owned() => {
                        match acquired {
                            Ok(permit) => permit,
                            Err(_) => break,
                        }
                    }
                };

                if job.cancel.is_cancelled() {
                    release_lane_permit(permit, &debt_c);
                    {
                        let mut active = active_sessions
                            .write()
                            .unwrap_or_else(|poisoned| poisoned.into_inner());
                        active.remove(&job.session_id);
                    }
                    settle_task_worktree_by_id(&chat, &job.session_id).await;
                    continue;
                }

                let chat_c = Arc::clone(&chat);
                let active_c = Arc::clone(&active_sessions);
                let cb_tx = callback_tx.clone();
                let limits_c = limits.clone();

                let job_debt = Arc::clone(&debt_c);
                tokio::spawn(async move {
                    let sid = job.session_id.clone();
                    execute_background_job(&chat_c, cb_tx, job, &limits_c).await;
                    {
                        let mut active = active_c
                            .write()
                            .unwrap_or_else(|poisoned| poisoned.into_inner());
                        active.remove(&sid);
                    }
                    release_lane_permit(permit, &job_debt);
                });
            }
        });

        BotBackgroundLane {
            queue_tx,
            semaphore,
            capacity,
            debt,
        }
    }
}

impl ChatLane {
    /// Hands `turn` to the session's FIFO worker, starting the worker if needed.
    fn dispatch(self: &Arc<Self>, record: &SessionRecord, mut turn: ChatTurn) -> Result<()> {
        let mut workers = self
            .workers
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        // Sends happen under the map lock, so an idle worker that checks its queue under the
        // same lock cannot exit with a turn in it.
        if let Some(existing) = workers.get(&record.session_id) {
            turn.epoch = existing.epoch.load(Ordering::SeqCst);
            match existing.tx.send(turn) {
                Ok(()) => return Ok(()),
                Err(mpsc::error::SendError(returned)) => {
                    // The worker died (a panic outside a turn): start a new one.
                    tracing::warn!(session_id = %record.session_id, "chat worker is gone; restarting it");
                    workers.remove(&record.session_id);
                    turn = returned;
                }
            }
        }
        let worker = self.spawn_worker(record.clone());
        turn.epoch = worker.epoch.load(Ordering::SeqCst);
        let sent = worker
            .tx
            .send(turn)
            .map_err(|_| CoreError::ChannelClosed("chat session worker"));
        workers.insert(record.session_id.clone(), worker);
        sent
    }

    fn spawn_worker(self: &Arc<Self>, record: SessionRecord) -> ChatSessionWorker {
        let (tx, rx) = mpsc::unbounded_channel::<ChatTurn>();
        let active_cancel = Arc::new(Mutex::new(None::<CancellationToken>));
        let (steer_tx, steer_rx) = mpsc::unbounded_channel::<String>();
        let steer_tx_handle = Arc::new(Mutex::new(steer_tx));
        {
            let mut active = self
                .active_sessions
                .write()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            active.insert(
                record.session_id.clone(),
                ActiveSessionHandle {
                    steer_tx: Arc::clone(&steer_tx_handle),
                    cancel: Arc::new(Mutex::new(CancellationToken::new())),
                },
            );
        }
        let epoch = Arc::new(AtomicU64::new(0));
        let id = self.next_worker_id.fetch_add(1, Ordering::SeqCst);
        tokio::spawn(run_chat_worker(
            Arc::clone(self),
            record,
            rx,
            ChatWorkerHandles {
                id,
                active_cancel: Arc::clone(&active_cancel),
                epoch: Arc::clone(&epoch),
                steer_tx: steer_tx_handle,
            },
            steer_rx,
        ));
        ChatSessionWorker {
            id,
            tx,
            active_cancel,
            epoch,
        }
    }

    /// Called by an idle worker: returns a turn that arrived meanwhile, or removes the worker
    /// (and its live session handle) from the maps and returns `None` so it exits.
    fn reap_idle_worker(
        &self,
        session_id: &SessionId,
        worker_id: u64,
        rx: &mut mpsc::UnboundedReceiver<ChatTurn>,
    ) -> Option<ChatTurn> {
        let mut workers = self
            .workers
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Ok(turn) = rx.try_recv() {
            return Some(turn);
        }
        if workers.get(session_id).is_some_and(|w| w.id == worker_id) {
            workers.remove(session_id);
            self.active_sessions
                .write()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .remove(session_id);
        }
        None
    }

    /// Makes the session's worker drop every turn queued so far and returns the running turn's
    /// cancel token, if a turn runs.
    fn drop_queued_turns(&self, session_id: &SessionId) -> Option<CancellationToken> {
        let workers = self
            .workers
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let worker = workers.get(session_id)?;
        worker.epoch.fetch_add(1, Ordering::SeqCst);
        let token = worker
            .active_cancel
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        token
    }
}

/// Shared handles between a chat worker and the scheduler.
struct ChatWorkerHandles {
    id: u64,
    active_cancel: Arc<Mutex<Option<CancellationToken>>>,
    epoch: Arc<AtomicU64>,
    steer_tx: Arc<Mutex<mpsc::UnboundedSender<String>>>,
}

/// The FIFO loop of one chat session: runs its turns one at a time.
async fn run_chat_worker(
    lane: Arc<ChatLane>,
    record: SessionRecord,
    mut rx: mpsc::UnboundedReceiver<ChatTurn>,
    handles: ChatWorkerHandles,
    steer_rx: mpsc::UnboundedReceiver<String>,
) {
    let ChatWorkerHandles {
        id: worker_id,
        active_cancel,
        epoch,
        steer_tx: steer_tx_handle,
    } = handles;
    let mut steer_rx = Some(steer_rx);
    loop {
        let turn = match tokio::time::timeout(lane.idle_timeout, rx.recv()).await {
            Ok(Some(turn)) => turn,
            Ok(None) => break,
            Err(_idle) => match lane.reap_idle_worker(&record.session_id, worker_id, &mut rx) {
                Some(turn) => turn,
                None => break,
            },
        };
        let turn_cancel = CancellationToken::new();
        {
            let mut guard = active_cancel
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            // `cancel_session` bumps the epoch before it reads `active_cancel`, so a cancel
            // either drops this turn here or finds its token and cancels it while it runs.
            if turn.epoch < epoch.load(Ordering::SeqCst) {
                drop(guard);
                drop_cancelled_chat_turn(&lane, turn).await;
                continue;
            }
            *guard = Some(turn_cancel.clone());
        }
        let turn_steer_rx = steer_rx.take().unwrap_or_else(|| {
            let (_, rx_fallback) = mpsc::unbounded_channel();
            rx_fallback
        });

        run_chat_turn_once(&lane, &record, turn, turn_cancel, turn_steer_rx).await;

        // Install a fresh steer channel for the next sequential turn on this chat session.
        let (next_tx, next_rx) = mpsc::unbounded_channel();
        {
            let mut guard = steer_tx_handle
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            *guard = next_tx;
        }
        steer_rx = Some(next_rx);
        let mut guard = active_cancel
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *guard = None;
    }
}

/// A turn queued before `cancel_session`: it never runs.
async fn drop_cancelled_chat_turn(lane: &ChatLane, turn: ChatTurn) {
    if let Err(err) = lane
        .db
        .sessions()
        .delete_pending_chat_turn(turn.pending_id)
        .await
    {
        tracing::warn!(error = %err, "cannot remove cancelled chat turn");
    }
    if let Some(done_tx) = turn.done_tx {
        let _ = done_tx.send(Err(CoreError::Cancelled));
    }
}

/// Runs one queued chat turn, records its result, and removes it from `pending_chat_turns`.
async fn run_chat_turn_once(
    lane: &Arc<ChatLane>,
    record: &SessionRecord,
    turn: ChatTurn,
    turn_cancel: CancellationToken,
    turn_steer_rx: mpsc::UnboundedReceiver<String>,
) {
    let db = &lane.db;
    let world_hub = &lane.world_hub;
    let node_id = &lane.node_id;
    let now = now_ms_i64();
    if let Err(err) = db
        .sessions()
        .mark_pending_chat_turn_started(turn.pending_id, now)
        .await
    {
        tracing::warn!(session_id = %record.session_id, error = %err, "cannot mark chat turn started");
    }
    let _ = db
        .sessions()
        .update_session_state(&record.session_id, SessionState::Thinking, now)
        .await;
    let mut live_rec = record.clone();
    live_rec.state = SessionState::Thinking;
    live_rec.updated_at_ms = now;
    world_hub.upsert_session(session_record_to_world(
        node_id,
        &live_rec,
        ActivityKind::Chatting,
    ));

    let system_context = lane
        .prompts
        .bot_system_preamble(record.project_id.as_ref(), record.bot_id.as_ref(), true)
        .await;
    let input_prompt = apply_restart_notice(lane, record, turn.input_prompt).await;
    let ctx = SessionTurnContext {
        session_id: record.session_id.clone(),
        node_id: node_id.clone(),
        project_id: record.project_id.clone(),
        bot_id: record.bot_id.clone(),
        kind: SessionKind::Chat,
        origin_session_id: None,
        title: record.title.clone(),
        input_prompt,
        attachments: turn.attachments,
        distilled_brief: None,
        context_refs: Vec::new(),
        workflow_id: None,
        system_context,
        worktree_path: None,
        worktree_branch: None,
        steer_rx: turn_steer_rx,
        events: SessionEventSink::new(Arc::clone(world_hub), record.session_id.clone()),
    };
    let turn_events = ctx.events.clone();

    // The turn runs in its own task: a panic in the executor fails this turn, not the
    // session's worker (review-3 R18).
    let turn_task = {
        let lane = Arc::clone(lane);
        let cancel = turn_cancel.clone();
        tokio::spawn(async move {
            execute_turn_bounded(lane.executor.as_ref(), ctx, cancel, &lane.limits).await
        })
    };
    let exec_res = match turn_task.await {
        Ok(result) => result,
        Err(join_err) => {
            tracing::error!(session_id = %record.session_id, error = %join_err, "chat turn panicked");
            Err(CoreError::ExecutorFailed(format!(
                "chat turn crashed: {join_err}"
            )))
        }
    };

    let finish_now = now_ms_i64();
    // A result that arrives after the user cancelled does not count (review-3 R19).
    let exec_res = match exec_res {
        Ok(_) if turn_cancel.is_cancelled() => Err(CoreError::Cancelled),
        other => other,
    };
    let (final_state, text, summary, reply) = match exec_res {
        Ok(result) => (
            result.final_state,
            result.output_text.clone(),
            result.summary.clone(),
            Ok(result),
        ),
        Err(err) => {
            let fail_state = if matches!(err, CoreError::Cancelled) || turn_cancel.is_cancelled() {
                SessionState::Cancelled
            } else {
                SessionState::Failed
            };
            let fail_text = if fail_state == SessionState::Cancelled {
                "Turn cancelled".to_owned()
            } else {
                err.to_string()
            };
            let summary = truncate_summary(&fail_text, 160);
            (fail_state, fail_text, summary, Err(err))
        }
    };
    let _ = db
        .sessions()
        .append_session_event(&NewSessionEvent {
            session_id: record.session_id.clone(),
            seq: None,
            role: "assistant".to_owned(),
            payload: serde_json::json!({
                "text": text,
                "summary": summary,
                "final_state": final_state,
            }),
            created_at_ms: finish_now,
        })
        .await;
    // Conditional: a state written meanwhile (`Cancelled` by `cancel_session`) wins.
    let applied = db
        .sessions()
        .transition_session_state(
            &record.session_id,
            &[SessionState::Thinking, SessionState::Acting],
            final_state,
            finish_now,
        )
        .await
        .unwrap_or(false);
    if applied {
        live_rec.state = final_state;
        live_rec.updated_at_ms = finish_now;
        let activity = if reply.is_ok() {
            activity_for_final_state(final_state)
        } else {
            ActivityKind::Idle
        };
        world_hub.upsert_session(session_record_to_world(node_id, &live_rec, activity));
    }
    turn_events.turn_finished(final_state, &text);
    if let Err(err) = db
        .sessions()
        .delete_pending_chat_turn(turn.pending_id)
        .await
    {
        tracing::warn!(session_id = %record.session_id, error = %err, "cannot remove finished chat turn");
    }
    if let Some(done_tx) = turn.done_tx {
        let _ = done_tx.send(reply);
    }
}

impl PromptSources {
    fn bot_in_project(&self, project_id: &ProjectId, bot_id: &BotId) -> bool {
        let scoped = self
            .bots
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .contains_key(&(Some(project_id.clone()), bot_id.clone()));
        scoped
            || self
                .projects
                .read()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .get(project_id)
                .is_some_and(|p| p.manifest.has_bot(bot_id))
    }

    fn project_bots(&self, project_id: Option<&ProjectId>) -> Vec<RegisteredBotInfo> {
        let attached: Vec<BotId> = project_id
            .and_then(|pid| {
                self.projects
                    .read()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .get(pid)
                    .map(|p| p.manifest.bots.clone())
            })
            .unwrap_or_default();
        let all = self.registered_bots();
        let mut out: Vec<RegisteredBotInfo> = all
            .iter()
            .filter(|b| b.scope_project_id.as_ref() == project_id)
            .cloned()
            .collect();
        for bot in all {
            if bot.scope_project_id.is_none()
                && attached.contains(&bot.bot_id)
                && !out.iter().any(|b| b.bot_id == bot.bot_id)
            {
                out.push(bot);
            }
        }
        out
    }

    fn registered_bots(&self) -> Vec<RegisteredBotInfo> {
        let mut out: Vec<RegisteredBotInfo> = self
            .bots
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .iter()
            .map(|((scope, bot_id), bot)| RegisteredBotInfo {
                scope_project_id: scope.clone(),
                bot_id: bot_id.clone(),
                name: bot.manifest.name.clone(),
                role: bot.manifest.role.clone(),
                coordinator: bot.manifest.coordinator,
            })
            .collect();
        out.sort_by(|a, b| {
            let a_scope = a.scope_project_id.as_ref().map(|p| p.as_str());
            let b_scope = b.scope_project_id.as_ref().map(|p| p.as_str());
            (a_scope, a.bot_id.as_str()).cmp(&(b_scope, b.bot_id.as_str()))
        });
        out
    }

    /// Builds the canonical system preamble (`FR-U5`): environment, `SOUL.md`, `AGENTS.md`,
    /// recent memory, sibling Bots in the same scope, and the Project-State Hygiene rule.
    /// Returns an empty string for sessions without a Bot.
    async fn bot_system_preamble(
        &self,
        project_id: Option<&ProjectId>,
        bot_id: Option<&BotId>,
        include_project_summary: bool,
    ) -> String {
        let Some(bot_id) = bot_id else {
            return String::new();
        };
        let registered = {
            let guard = self
                .bots
                .read()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            registered_bot(&guard, project_id, bot_id).map(|(_, bot)| bot.clone())
        };
        let bot_ctx = match registered.as_ref().and_then(|b| b.workspace_dir.clone()) {
            Some(dir) => match load_bot_context(&dir, 8).await {
                Ok(ctx) => Some(ctx),
                Err(err) => {
                    tracing::debug!(error = %err, bot_dir = %dir.display(), "unable to load bot context");
                    None
                }
            },
            None => None,
        };
        let project = project_id.and_then(|pid| {
            self.projects
                .read()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .get(pid)
                .cloned()
        });
        let (bot_name, bot_role) = match registered.as_ref().map(|b| &b.manifest) {
            Some(manifest) => (manifest.name.clone(), manifest.role.clone()),
            None => (bot_id.to_string(), None),
        };
        let sibling_bots = self
            .project_bots(project_id)
            .into_iter()
            .map(|b| SiblingBotInfo {
                slug: slug_from_bot_id(&b.bot_id),
                bot_id: b.bot_id,
                name: b.name,
                role: b.role,
            })
            .collect();
        let node_name = self
            .world_hub
            .node(&self.node_id)
            .map(|n| n.name)
            .filter(|name| !name.trim().is_empty())
            .unwrap_or_else(|| self.node_id.to_string());

        let mut ctx = PromptContext {
            node_id: self.node_id.clone(),
            node_name,
            os: std::env::consts::OS.to_owned(),
            project_id: project_id.cloned(),
            project_name: project.as_ref().map(|p| p.name.clone()),
            bot_id: bot_id.clone(),
            bot_name,
            bot_role,
            soul_md: String::new(),
            agents_md: String::new(),
            recent_memories: Vec::new(),
            sibling_bots,
            project_context_summary: project
                .as_ref()
                .filter(|_| include_project_summary)
                .map(project_manifest_summary),
        };
        if let Some(bot_ctx) = &bot_ctx {
            ctx = ctx.with_bot_context(bot_ctx);
        }
        PromptBuilder::new().build_system_preamble(&ctx)
    }
}

/// The repository a registered project's task worktrees are made from, and the directory they
/// go in (see [`SessionScheduler::create_task_worktree`]).
fn registered_worktree_repo(
    projects: &ProjectRegistry,
    project_id: Option<&ProjectId>,
) -> Result<(PathBuf, PathBuf)> {
    let Some(proj_id) = project_id else {
        return Err(CoreError::InvalidOperation(
            "worktree isolation needs a project with a git repository; the task has no project"
                .to_owned(),
        ));
    };
    let proj = {
        let guard = projects
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.get(proj_id).cloned()
    };
    let Some(proj) = proj else {
        return Err(CoreError::InvalidOperation(format!(
            "worktree isolation needs a project with a git repository; project `{proj_id}` is \
             not registered (unknown or not trusted)"
        )));
    };

    let home = bs_storage::os_user_home();
    let repo_root = proj
        .repo_root
        .and_then(|path| bs_storage::expand_home_path(&path, home.as_deref()).ok())
        .or_else(|| {
            proj.manifest.context.iter().find_map(|mount| match mount {
                ContextMountSpec::LocalDir { path, .. } => {
                    bs_storage::expand_home_path(path, home.as_deref()).ok()
                }
                _ => None,
            })
        });
    let Some(repo_root) = repo_root else {
        return Err(CoreError::InvalidOperation(format!(
            "worktree isolation needs a project with a git repository; project `{proj_id}` \
             has no local repository"
        )));
    };

    let worktrees_base = proj
        .worktrees_base_dir
        .unwrap_or_else(|| repo_root.join(".bot-swarm").join("worktrees"));
    Ok((repo_root, worktrees_base))
}

/// Runs one turn, but gives up on it `cancel_deadline` after `cancel` fires: a turn that ignores
/// cancellation must not hold its lane slot (or the chat FIFO) forever. Dropping the turn future
/// drops the executor's harness task with it.
async fn execute_turn_bounded(
    executor: &dyn SessionExecutor,
    ctx: SessionTurnContext,
    cancel: CancellationToken,
    limits: &TurnLimits,
) -> Result<SessionTurnResult> {
    let _running = RunningTurn::start(&limits.running);
    let cancel_deadline = limits.cancel_deadline;
    let session_id = ctx.session_id.clone();
    let turn = executor.execute_turn(ctx, cancel.clone());
    let give_up = async {
        cancel.cancelled().await;
        tokio::time::sleep(cancel_deadline).await;
    };
    tokio::select! {
        result = turn => result,
        () = give_up => {
            tracing::warn!(
                session_id = %session_id,
                deadline_ms = u64::try_from(cancel_deadline.as_millis()).unwrap_or(u64::MAX),
                "cancelled turn did not return in time; dropping it"
            );
            Err(CoreError::Cancelled)
        }
    }
}

async fn execute_background_job(
    chat: &Arc<ChatLane>,
    callback_tx: broadcast::Sender<(SessionId, TaskCallbackEvent)>,
    mut job: QueuedBackgroundJob,
    limits: &TurnLimits,
) {
    let node_id = chat.node_id.clone();
    let db = chat.db.clone();
    let world_hub = Arc::clone(&chat.world_hub);
    let executor = Arc::clone(&chat.executor);
    let start_now = now_ms_i64();
    // Conditional: a session cancelled while it waited for a slot does not start.
    let started = db
        .sessions()
        .transition_session_state(
            &job.session_id,
            &[SessionState::Queued],
            SessionState::Thinking,
            start_now,
        )
        .await
        .unwrap_or(false);
    if !started {
        tracing::debug!(session_id = %job.session_id, "background session left the queue before it started");
        settle_task_worktree_by_id(chat, &job.session_id).await;
        return;
    }
    job.record.state = SessionState::Thinking;
    job.record.updated_at_ms = start_now;
    world_hub.upsert_session(session_record_to_world(
        &node_id,
        &job.record,
        ActivityKind::Thinking,
    ));

    // A workflow-bound session resumes from its journal: its input is the run's, not a message.
    let input_prompt = if job.workflow_id.is_some() {
        job.input_prompt
    } else {
        apply_restart_notice(chat, &job.record, job.input_prompt).await
    };
    let ctx = SessionTurnContext {
        session_id: job.session_id.clone(),
        node_id: node_id.clone(),
        project_id: job.record.project_id.clone(),
        bot_id: job.record.bot_id.clone(),
        kind: job.record.kind,
        origin_session_id: job.record.origin_session_id.clone(),
        title: job.record.title.clone(),
        input_prompt,
        attachments: Vec::new(),
        distilled_brief: job.distilled_brief,
        context_refs: job.context_refs,
        workflow_id: job.workflow_id,
        system_context: job.system_context,
        worktree_path: job.worktree_path,
        worktree_branch: job.record.worktree_branch.clone(),
        steer_rx: job.steer_rx,
        events: SessionEventSink::new(Arc::clone(&world_hub), job.session_id.clone()),
    };
    let turn_events = ctx.events.clone();

    let result = execute_turn_bounded(executor.as_ref(), ctx, job.cancel.clone(), limits).await;
    let end_now = now_ms_i64();

    let (final_state, summary, output_text) = match result {
        // A result that arrives after the user cancelled does not count (review-3 R19).
        Ok(_) if job.cancel.is_cancelled() => (
            SessionState::Cancelled,
            "Task cancelled".to_owned(),
            String::new(),
        ),
        Ok(res) => (res.final_state, res.summary, res.output_text),
        Err(CoreError::Cancelled) => (
            SessionState::Cancelled,
            "Task cancelled".to_owned(),
            String::new(),
        ),
        Err(_) if job.cancel.is_cancelled() => (
            SessionState::Cancelled,
            "Task cancelled".to_owned(),
            String::new(),
        ),
        Err(err) => {
            let msg = err.to_string();
            (SessionState::Failed, truncate_summary(&msg, 160), msg)
        }
    };
    turn_events.turn_finished(final_state, &output_text);

    let _ = db
        .sessions()
        .append_session_event(&NewSessionEvent {
            session_id: job.session_id.clone(),
            seq: None,
            role: "assistant".to_owned(),
            payload: serde_json::json!({
                "text": output_text,
                "summary": summary,
                "final_state": final_state,
            }),
            created_at_ms: end_now,
        })
        .await;

    // Conditional: a state written meanwhile (`Cancelled` by `cancel_session`) wins.
    let applied = db
        .sessions()
        .transition_session_state(
            &job.session_id,
            &[SessionState::Thinking, SessionState::Acting],
            final_state,
            end_now,
        )
        .await
        .unwrap_or(false);
    if !applied {
        // Cancelled meanwhile; the turn has returned, so nothing writes to the worktree now.
        settle_task_worktree_by_id(chat, &job.session_id).await;
        return;
    }

    job.record.state = final_state;
    job.record.updated_at_ms = end_now;
    if final_state.is_terminal() {
        expire_access_requests(&db, &job.session_id).await;
    }
    settle_task_worktree(chat, &mut job.record).await;
    world_hub.upsert_session(session_record_to_world(
        &node_id,
        &job.record,
        activity_for_final_state(final_state),
    ));

    deliver_task_callback(
        chat,
        &callback_tx,
        &job.record,
        final_state,
        summary,
        end_now,
    )
    .await;
}

/// Expires the open access requests of a session that ended, so they cannot be approved later
/// and create grants for a session that no longer runs (review-3 R17).
async fn expire_access_requests(db: &StorageDb, session_id: &SessionId) {
    if let Err(err) = db
        .access()
        .expire_pending_for_session(session_id.as_str())
        .await
    {
        tracing::warn!(session_id = %session_id, error = %err, "cannot expire access requests of an ended session");
    }
}

/// `FR-S13`: once a background session has ended (completed, failed or cancelled), removes its
/// worktree and branch if they hold no work. A worktree with commits or uncommitted files is
/// kept, and the session keeps its branch: that is the mark skins offer Merge / Discard on.
///
/// Returns `true` when the worktree was removed and `record` no longer names it.
async fn settle_task_worktree(chat: &ChatLane, record: &mut SessionRecord) -> bool {
    if !record.state.is_terminal() {
        return false;
    }
    let (Some(path), Some(branch)) = (record.worktree_path.clone(), record.worktree_branch.clone())
    else {
        return false;
    };
    let wt_path = PathBuf::from(&path);
    if !wt_path.is_dir() {
        return false;
    }
    let Ok((repo_root, _)) =
        registered_worktree_repo(&chat.prompts.projects, record.project_id.as_ref())
    else {
        return false;
    };
    let bot_id = record
        .bot_id
        .clone()
        .unwrap_or_else(|| BotId::new("bot_contractor"));
    let removed = async {
        let wt = chat
            .worktree_manager
            .reopen_task_worktree(&repo_root, &record.session_id, &bot_id, &branch, &wt_path)
            .await?;
        chat.worktree_manager
            .remove_if_no_work(&repo_root, &wt)
            .await
    }
    .await;
    match removed {
        Ok(true) => {
            let now = now_ms_i64();
            if let Err(err) = chat
                .db
                .sessions()
                .clear_session_worktree(&record.session_id, now)
                .await
            {
                tracing::warn!(session_id = %record.session_id, error = %err, "removed the task worktree but cannot record it");
            }
            record.worktree_path = None;
            record.worktree_branch = None;
            record.updated_at_ms = now;
            tracing::debug!(session_id = %record.session_id, %branch, "removed the task worktree: no work to review");
            true
        }
        Ok(false) => {
            tracing::info!(session_id = %record.session_id, %branch, worktree = %path, "task worktree kept for review");
            false
        }
        Err(err) => {
            tracing::warn!(session_id = %record.session_id, %branch, error = %err, "cannot check the task worktree for pruning");
            false
        }
    }
}

/// [`settle_task_worktree`] for a session known by id; updates the World when it removed one.
async fn settle_task_worktree_by_id(chat: &ChatLane, session_id: &SessionId) {
    let Ok(Some(mut record)) = chat.db.sessions().get_session(session_id).await else {
        return;
    };
    if settle_task_worktree(chat, &mut record).await {
        chat.world_hub.upsert_session(session_record_to_world(
            &chat.node_id,
            &record,
            activity_for_final_state(record.state),
        ));
    }
}

/// Injects a [`TaskCallbackEvent`] into the origin chat session (if any) when a background
/// session reached `Completed`, `Failed`, or `WaitingInput`: the event is persisted in the
/// origin session, and a marked chat turn is queued there so the spawning Bot learns the
/// outcome and can tell the user (`FR-S2`, review-3 R7).
async fn deliver_task_callback(
    chat: &Arc<ChatLane>,
    callback_tx: &broadcast::Sender<(SessionId, TaskCallbackEvent)>,
    record: &SessionRecord,
    final_state: SessionState,
    summary: String,
    now: i64,
) {
    if !matches!(
        final_state,
        SessionState::Completed | SessionState::Failed | SessionState::WaitingInput
    ) {
        return;
    }
    let Some(origin_id) = record.origin_session_id.clone() else {
        return;
    };
    let mut callback = TaskCallbackEvent {
        task_session_id: record.session_id.clone(),
        title: record.title.clone(),
        status: final_state,
        summary: summary.clone(),
        worktree_branch: record.worktree_branch.clone(),
        delegated_to: None,
    };
    // The callback goes to the chat that started the task, even when the user has opened
    // another chat of the Bot since: each chat keeps its own tasks.
    match chat.db.sessions().get_session(&origin_id).await {
        Ok(Some(origin)) => {
            if origin.bot_id != record.bot_id {
                callback.delegated_to = record.bot_id.clone();
            }
            if let Err(err) = new_chat::queue_callback_in(chat, &origin, &callback, now).await {
                tracing::warn!(origin = %origin_id, task = %record.session_id, error = %err, "cannot queue the task callback turn");
            }
        }
        Ok(None) => {}
        Err(err) => {
            tracing::warn!(origin = %origin_id, error = %err, "cannot read the chat session of a task callback");
        }
    }
    let to_id = origin_id;

    let _ = callback_tx.send((to_id.clone(), callback));

    chat.world_hub.emit_flow(FlowEdge {
        id: format!("flow_{}", ulid::Ulid::new().to_string().to_lowercase()),
        timestamp_ms: now.max(0) as u64,
        from_id: record.session_id.to_string(),
        to_id: to_id.to_string(),
        kind: FlowKind::TaskCallback,
        summary,
    });
}

/// Session event role of a persisted [`TaskCallbackEvent`] in the origin chat session.
pub const TASK_CALLBACK_EVENT_ROLE: &str = "system_task_callback";

/// `event` of the `system` session event that records a marked Bot Swarm message delivered as
/// a chat turn ([`SessionScheduler::deliver_notice_turn`]). Its `text` is the turn's input,
/// and the chat history shows it to the model as a user message.
pub const BOT_SWARM_NOTICE_SESSION_EVENT: &str = "bot_swarm_notice";

/// Prepends the restart notice to `input` when this turn is the first one of `record` after a
/// host restart, and records the notice in the session log. Every chat turn and every
/// background turn passes through here before it reaches the executor.
async fn apply_restart_notice(chat: &ChatLane, record: &SessionRecord, input: String) -> String {
    let Some(notice) = chat
        .restart_notices
        .take(&record.session_id, record.created_at_ms)
        .await
    else {
        return input;
    };
    let _ = chat
        .db
        .sessions()
        .append_session_event(&NewSessionEvent {
            session_id: record.session_id.clone(),
            seq: None,
            role: "system".to_owned(),
            payload: serde_json::json!({
                "event": RESTART_NOTICE_SESSION_EVENT,
                "text": notice,
            }),
            created_at_ms: now_ms_i64(),
        })
        .await;
    with_restart_notice(&notice, &input)
}

/// The marked chat message a [`TaskCallbackEvent`] becomes in the origin chat session: the
/// prompt of the callback turn and the history entry of the event.
pub fn task_callback_prompt(callback: &TaskCallbackEvent) -> String {
    let outcome = match callback.status {
        SessionState::Completed => "finished",
        SessionState::Failed => "failed",
        SessionState::WaitingInput => "is waiting for input",
        _ => "changed state",
    };
    let mut lines = vec![match &callback.delegated_to {
        Some(bot) => format!(
            "[Task callback] The task `{}` that you gave to @{} (session `{}`) {outcome}.",
            callback.title,
            crate::group_chat::slug_from_bot_id(bot),
            callback.task_session_id
        ),
        None => format!(
            "[Task callback] Your task `{}` (session `{}`) {outcome}.",
            callback.title, callback.task_session_id
        ),
    }];
    if !callback.summary.trim().is_empty() {
        lines.push(format!("Summary: {}", callback.summary.trim()));
    }
    if let Some(branch) = &callback.worktree_branch {
        lines.push(format!("Branch: `{branch}`"));
    }
    lines.push(
        "This message is from Bot Swarm, not from the user. Tell the user the outcome and \
         what comes next, if anything."
            .to_owned(),
    );
    lines.join("\n")
}

/// One-paragraph summary of a Project's context manifest (name and mounts).
fn project_manifest_summary(proj: &RegisteredProject) -> String {
    let mut summary = format!("Project: {} ({})", proj.name, proj.project_id);
    if !proj.manifest.context.is_empty() {
        summary.push_str("\nMounts:");
        for mount in &proj.manifest.context {
            summary.push_str(&format!("\n- {mount:?}"));
        }
    }
    summary
}

fn bot_lane_key(project_id: Option<&ProjectId>, bot_id: &BotId) -> String {
    match project_id {
        Some(pid) => format!("{pid}::{bot_id}"),
        None => format!("::{bot_id}"),
    }
}

fn session_record_to_world(
    node_id: &NodeId,
    rec: &SessionRecord,
    activity: ActivityKind,
) -> WorldSession {
    WorldSession {
        id: rec.session_id.clone(),
        kind: rec.kind,
        node_id: node_id.clone(),
        project_id: rec.project_id.clone(),
        bot_id: rec.bot_id.clone(),
        origin_session_id: rec.origin_session_id.clone(),
        title: rec.title.clone(),
        state: rec.state,
        activity,
        worktree_branch: rec.worktree_branch.clone(),
        harness: None,
        progress: None,
        complexity: None,
        dag_steps: Vec::new(),
        token_usage: None,
        created_at_ms: rec.created_at_ms.max(0) as u64,
        updated_at_ms: rec.updated_at_ms.max(0) as u64,
    }
}

fn activity_for_final_state(state: SessionState) -> ActivityKind {
    match state {
        SessionState::WaitingInput => ActivityKind::WaitingHuman,
        _ => ActivityKind::Idle,
    }
}

fn truncate_summary(input: &str, max_chars: usize) -> String {
    let mut chars = input.chars();
    let taken: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{taken}...")
    } else {
        taken
    }
}

fn now_ms_i64() -> i64 {
    Utc::now().timestamp_millis()
}

fn now_ms_u64() -> u64 {
    Utc::now().timestamp_millis().max(0) as u64
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::policy_gate::{AllowAllV1PolicyGate, RuleMockPolicyGate};
    use anyhow::Result;
    use bs_proto::PolicyDecision;
    use bs_storage::{init_bot_workspace, DirectChatScope};
    use std::path::Path;
    use std::time::{Duration, Instant};
    use tempfile::TempDir;
    use tokio::process::Command;
    use tokio::sync::Notify;

    struct RecordedContext {
        session_id: SessionId,
        input_prompt: String,
        attachments: Vec<ChatAttachment>,
        system_context: String,
        worktree_path: Option<PathBuf>,
    }

    struct ControlledMockExecutor {
        task_release: Arc<Notify>,
        recorded_contexts: Mutex<Vec<RecordedContext>>,
        recorded_steers: Mutex<Vec<(SessionId, String)>>,
    }

    impl ControlledMockExecutor {
        fn new() -> Self {
            Self {
                task_release: Arc::new(Notify::new()),
                recorded_contexts: Mutex::new(Vec::new()),
                recorded_steers: Mutex::new(Vec::new()),
            }
        }
    }

    impl SessionExecutor for ControlledMockExecutor {
        fn execute_turn(
            &self,
            mut ctx: SessionTurnContext,
            cancel: CancellationToken,
        ) -> BoxFuture<'_, crate::error::Result<SessionTurnResult>> {
            Box::pin(async move {
                {
                    let mut guard = self
                        .recorded_contexts
                        .lock()
                        .unwrap_or_else(|p| p.into_inner());
                    guard.push(RecordedContext {
                        session_id: ctx.session_id.clone(),
                        input_prompt: ctx.input_prompt.clone(),
                        attachments: ctx.attachments.clone(),
                        system_context: ctx.system_context.clone(),
                        worktree_path: ctx.worktree_path.clone(),
                    });
                }

                match ctx.kind {
                    SessionKind::Chat => {
                        if ctx.input_prompt.contains("panic_chat") {
                            panic!("executor bug");
                        }
                        if ctx.input_prompt.contains("hold_chat") {
                            tokio::select! {
                                _ = self.task_release.notified() => {}
                                _ = cancel.cancelled() => {
                                    return Err(CoreError::Cancelled);
                                }
                            }
                        }
                        // Interactive chat completes immediately without blocking on tasks.
                        Ok(SessionTurnResult::completed(format!(
                            "chat-reply: {}",
                            ctx.input_prompt
                        )))
                    }
                    SessionKind::Task | SessionKind::Automation => {
                        // A task in a worktree leaves work there unless told not to.
                        if let Some(wt) = ctx
                            .worktree_path
                            .as_ref()
                            .filter(|_| !ctx.input_prompt.contains("no_edit"))
                        {
                            let _ = std::fs::write(wt.join("task-output.txt"), "work\n");
                        }
                        if ctx.input_prompt.contains("ask_input") {
                            return Ok(SessionTurnResult::waiting_input("need input"));
                        }
                        if ctx.input_prompt.contains("late_result") {
                            // Finishes its work after the cancel and reports success anyway.
                            cancel.cancelled().await;
                            return Ok(SessionTurnResult::completed("late result"));
                        }
                        if ctx.input_prompt.contains("ignore_cancel") {
                            // A turn whose tool never returns and never looks at `cancel`.
                            std::future::pending::<()>().await;
                        } else if ctx.input_prompt.contains("hold") {
                            tokio::select! {
                                _ = self.task_release.notified() => {}
                                _ = cancel.cancelled() => {
                                    return Err(CoreError::Cancelled);
                                }
                            }
                        } else if ctx.input_prompt.contains("wait_steer") {
                            tokio::select! {
                                steer = ctx.steer_rx.recv() => {
                                    if let Some(msg) = steer {
                                        let mut s = self.recorded_steers.lock().unwrap_or_else(|p| p.into_inner());
                                        s.push((ctx.session_id.clone(), msg));
                                    }
                                }
                                _ = cancel.cancelled() => {
                                    return Err(CoreError::Cancelled);
                                }
                            }
                        }

                        if cancel.is_cancelled() {
                            return Err(CoreError::Cancelled);
                        }

                        Ok(SessionTurnResult::completed(format!(
                            "task-done: {}",
                            ctx.title
                        )))
                    }
                }
            })
        }
    }

    async fn git(repo: &Path, args: &[&str]) -> Result<()> {
        let output = Command::new("git")
            .arg("-C")
            .arg(repo)
            .args(args)
            .output()
            .await?;
        if !output.status.success() {
            anyhow::bail!(
                "git {:?} failed: {}",
                args,
                String::from_utf8_lossy(&output.stderr)
            );
        }
        Ok(())
    }

    async fn init_temp_git_repo() -> Result<TempDir> {
        let dir = TempDir::new()?;
        let root = dir.path();
        git(root, &["init", "-b", "main"]).await?;
        git(root, &["config", "user.name", "Bot Swarm Test"]).await?;
        git(root, &["config", "user.email", "test@botswarm.local"]).await?;
        tokio::fs::write(root.join("README.md"), "# Test Repo\n").await?;
        git(root, &["add", "README.md"]).await?;
        git(root, &["commit", "-m", "init"]).await?;
        Ok(dir)
    }

    /// Cancelling a session and the startup recovery expire open access requests of ended
    /// sessions (review-3 R17).
    #[tokio::test]
    async fn ended_sessions_lose_their_open_access_requests() -> Result<()> {
        let dir = TempDir::new()?;
        let db = StorageDb::open_and_migrate(dir.path().join("state.db")).await?;
        let node_id = NodeId::new("node_local");
        let hub = Arc::new(WorldHub::with_local_node_id(node_id.clone()));
        let gate = Arc::new(AllowAllV1PolicyGate::new(db.clone()));
        let scheduler = SessionScheduler::new(
            node_id,
            db.clone(),
            Arc::clone(&hub),
            gate,
            Arc::new(ControlledMockExecutor::new()) as Arc<dyn SessionExecutor>,
            Arc::new(WorktreeManager::new()),
        );
        let ask = |session: &SessionId| bs_storage::NewAccessRequest {
            session_id: session.as_str().to_owned(),
            bot_id: None,
            project_id: None,
            source: "bot".to_owned(),
            request_json: "{}".to_owned(),
            what_key: "net:example.com".to_owned(),
            summary: "net".to_owned(),
            reason: String::new(),
        };
        let status = |id: String| {
            let db = db.clone();
            async move {
                db.access()
                    .get_request(&id)
                    .await
                    .map(|r| r.map(|r| r.status))
            }
        };

        let chat = scheduler
            .start_chat_session(None, None, None, "Chat".to_owned(), None)
            .await?;
        let cancelled_req = db.access().create_request(ask(&chat)).await?;
        scheduler.cancel_session(&chat).await?;
        assert_eq!(
            status(cancelled_req.id).await?.as_deref(),
            Some(bs_storage::ACCESS_STATUS_EXPIRED)
        );

        // A request of a session that no longer exists expires at startup recovery; one of a
        // live chat session stays.
        let live = scheduler
            .start_chat_session(None, None, None, "Live".to_owned(), None)
            .await?;
        let live_req = db.access().create_request(ask(&live)).await?;
        let orphan_req = db
            .access()
            .create_request(ask(&SessionId::new_ulid()))
            .await?;
        let report = scheduler.recover_interrupted_sessions().await?;
        assert_eq!(report.expired_access_requests, 1);
        assert_eq!(
            status(orphan_req.id).await?.as_deref(),
            Some(bs_storage::ACCESS_STATUS_EXPIRED)
        );
        assert_eq!(
            status(live_req.id).await?.as_deref(),
            Some(bs_storage::ACCESS_STATUS_PENDING)
        );
        Ok(())
    }

    /// Pause All Bots & Triggers refuses new turns until it is turned off (review-3 R22).
    #[tokio::test]
    async fn global_pause_refuses_new_turns() -> Result<()> {
        let dir = TempDir::new()?;
        let db = StorageDb::open_and_migrate(dir.path().join("state.db")).await?;
        let node_id = NodeId::new("node_local");
        let hub = Arc::new(WorldHub::with_local_node_id(node_id.clone()));
        let gate = Arc::new(AllowAllV1PolicyGate::new(db.clone()));
        let exec = Arc::new(ControlledMockExecutor::new());
        let scheduler = SessionScheduler::new(
            node_id,
            db.clone(),
            Arc::clone(&hub),
            gate,
            Arc::clone(&exec) as Arc<dyn SessionExecutor>,
            Arc::new(WorktreeManager::new()),
        );
        let bot_id = BotId::new("bot_worker");
        scheduler.register_bot(
            None,
            bot_id.clone(),
            BotManifest {
                id: Some(bot_id.clone()),
                name: "Worker".to_owned(),
                role: None,
                harness: "claude".to_owned(),
                max_concurrent_sessions: 2,
                triggers: Vec::new(),
                allowed_secrets: Vec::new(),
                cli_mode: None,
                model: None,
                effort: None,
                coordinator: false,
            },
            None,
        );
        let chat_id = scheduler
            .start_chat_session(
                None,
                Some(bot_id.clone()),
                None,
                "Chat".to_owned(),
                Some(TriggerProvenance::UserInteractive),
            )
            .await?;
        let task = || BackgroundSessionRequest {
            project_id: None,
            bot_id: Some(bot_id.clone()),
            kind: SessionKind::Task,
            title: "Task".to_owned(),
            prompt: "work".to_owned(),
            distilled_brief: None,
            context_refs: Vec::new(),
            workflow_id: None,
            isolate_worktree: false,
            trigger_provenance: Some(TriggerProvenance::UserInteractive),
        };

        // The flag handed to the trigger engines is the scheduler's own flag.
        let flag = scheduler.pause_flag();
        flag.store(true, Ordering::SeqCst);
        assert!(scheduler.is_paused());
        assert!(matches!(
            scheduler.start_background_session(task()).await,
            Err(CoreError::Paused)
        ));
        assert!(matches!(
            scheduler.submit_chat_turn(&chat_id, "hi".to_owned()).await,
            Err(CoreError::Paused)
        ));
        assert!(db.sessions().list_pending_chat_turns().await?.is_empty());

        scheduler.set_paused(false);
        assert!(!flag.load(Ordering::SeqCst));
        scheduler.start_background_session(task()).await?;
        let reply = scheduler.run_chat_turn(&chat_id, "hi".to_owned()).await?;
        assert!(reply.output_text.contains("chat-reply"));
        Ok(())
    }

    #[tokio::test]
    async fn chat_completes_under_50ms_while_background_pool_is_saturated_and_queues_fifo(
    ) -> Result<()> {
        let dir = TempDir::new()?;
        let db = StorageDb::open_and_migrate(dir.path().join("state.db")).await?;
        let node_id = NodeId::new("node_local");
        let hub = Arc::new(WorldHub::with_local_node_id(node_id.clone()));
        let gate = Arc::new(AllowAllV1PolicyGate::new(db.clone()));
        let exec = Arc::new(ControlledMockExecutor::new());
        let wt_mgr = Arc::new(WorktreeManager::new());

        let scheduler = SessionScheduler::new(
            node_id,
            db.clone(),
            Arc::clone(&hub),
            gate,
            Arc::clone(&exec) as Arc<dyn SessionExecutor>,
            wt_mgr,
        );

        let bot_id = BotId::new("bot_worker");
        scheduler.register_bot(
            None,
            bot_id.clone(),
            BotManifest {
                id: Some(bot_id.clone()),
                name: "Worker".to_owned(),
                role: Some("Builder".to_owned()),
                harness: "claude".to_owned(),
                max_concurrent_sessions: 2,
                triggers: Vec::new(),
                allowed_secrets: Vec::new(),
                cli_mode: None,
                model: None,
                effort: None,
                coordinator: false,
            },
            None,
        );

        // Saturate max_concurrent_sessions = 2 with 3 background tasks (2 running, 1 queued).
        let mut task_ids = Vec::new();
        for i in 1..=3 {
            let sid = scheduler
                .start_background_session(BackgroundSessionRequest {
                    project_id: None,
                    bot_id: Some(bot_id.clone()),
                    kind: SessionKind::Task,
                    title: format!("Task {i}"),
                    prompt: "hold until notified".to_owned(),
                    distilled_brief: None,
                    context_refs: Vec::new(),
                    workflow_id: None,
                    isolate_worktree: false,
                    trigger_provenance: Some(TriggerProvenance::UserInteractive),
                })
                .await?;
            task_ids.push(sid);
        }

        // Wait briefly until tasks 1 & 2 are Thinking and task 3 remains Queued.
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            let snap = hub.snapshot();
            let s1 = snap
                .sessions
                .iter()
                .find(|s| s.id == task_ids[0])
                .map(|s| s.state);
            let s2 = snap
                .sessions
                .iter()
                .find(|s| s.id == task_ids[1])
                .map(|s| s.state);
            let s3 = snap
                .sessions
                .iter()
                .find(|s| s.id == task_ids[2])
                .map(|s| s.state);
            if s1 == Some(SessionState::Thinking)
                && s2 == Some(SessionState::Thinking)
                && s3 == Some(SessionState::Queued)
            {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "timed out waiting for 2 Thinking + 1 Queued"
            );
            tokio::time::sleep(Duration::from_millis(5)).await;
        }

        // Interactive chat on the SAME bot must complete in < 50ms despite saturated background pool!
        let chat_id = scheduler
            .start_chat_session(
                None,
                Some(bot_id.clone()),
                Some("dm:bot_worker".to_owned()),
                "DM".to_owned(),
                None,
            )
            .await?;

        let started = Instant::now();
        let reply = scheduler
            .run_chat_turn(&chat_id, "Status check?".to_owned())
            .await?;
        let elapsed = started.elapsed();
        assert_eq!(reply.output_text, "chat-reply: Status check?");
        assert!(
            elapsed < Duration::from_millis(50),
            "chat turn took {elapsed:?}, expected < 50ms"
        );

        // Release 1 running task -> task 3 promotes Queued -> Thinking.
        exec.task_release.notify_one();
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            let snap = hub.snapshot();
            let s3 = snap
                .sessions
                .iter()
                .find(|s| s.id == task_ids[2])
                .map(|s| s.state);
            if matches!(s3, Some(SessionState::Thinking | SessionState::Completed)) {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "task 3 did not promote from Queued"
            );
            tokio::time::sleep(Duration::from_millis(5)).await;
        }

        // Release remaining tasks so everything completes cleanly.
        exec.task_release.notify_waiters();
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            let snap = hub.snapshot();
            let all_done = task_ids.iter().all(|id| {
                snap.sessions
                    .iter()
                    .find(|s| &s.id == id)
                    .is_some_and(|s| s.state == SessionState::Completed)
            });
            if all_done {
                break;
            }
            if Instant::now() >= deadline {
                exec.task_release.notify_waiters();
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        Ok(())
    }

    #[tokio::test]
    async fn spawn_task_from_chat_isolates_context_creates_worktree_and_delivers_callback(
    ) -> Result<()> {
        let dir = TempDir::new()?;
        let repo = init_temp_git_repo().await?;
        let db = StorageDb::open_and_migrate(dir.path().join("state.db")).await?;
        let node_id = NodeId::new("node_local");
        let hub = Arc::new(WorldHub::with_local_node_id(node_id.clone()));
        let gate = Arc::new(AllowAllV1PolicyGate::new(db.clone()));
        let exec = Arc::new(ControlledMockExecutor::new());
        let wt_mgr = Arc::new(WorktreeManager::new());

        let scheduler = SessionScheduler::new(
            node_id,
            db.clone(),
            Arc::clone(&hub),
            gate,
            Arc::clone(&exec) as Arc<dyn SessionExecutor>,
            wt_mgr,
        );

        let project_id = ProjectId::new("proj_billing");
        let bot_id = BotId::new("bot_main");
        let bot_dir = dir.path().join("bots").join("bot_main");
        let bot_manifest = BotManifest {
            id: Some(bot_id.clone()),
            name: "Main".to_owned(),
            role: Some("Engineer".to_owned()),
            harness: "claude".to_owned(),
            max_concurrent_sessions: 2,
            triggers: Vec::new(),
            allowed_secrets: Vec::new(),
            cli_mode: None,
            model: None,
            effort: None,
            coordinator: false,
        };
        init_bot_workspace(
            &bot_dir,
            &bot_manifest,
            "# SOUL\nStay focused.",
            "# AGENTS\nWrite tests.",
        )
        .await?;

        scheduler.register_project(RegisteredProject {
            project_id: project_id.clone(),
            name: "Billing".to_owned(),
            manifest: ProjectManifest {
                icon: None,
                project_id: project_id.clone(),
                name: "Billing".to_owned(),
                bots: Vec::new(),
                context: vec![ContextMountSpec::LocalDir {
                    path: repo.path().to_path_buf(),
                    label: Some("repo".to_owned()),
                }],
            },
            repo_root: Some(repo.path().to_path_buf()),
            worktrees_base_dir: Some(dir.path().join("worktrees")),
        });
        scheduler.register_bot(
            Some(project_id.clone()),
            bot_id.clone(),
            bot_manifest,
            Some(bot_dir),
        );

        let mut callbacks_rx = scheduler.subscribe_task_callbacks();

        let chat_id = scheduler
            .start_chat_session(
                Some(project_id),
                Some(bot_id),
                Some("dm:bot_main".to_owned()),
                "Chat".to_owned(),
                None,
            )
            .await?;

        // Put noisy raw chat chatter in origin session.
        scheduler
            .run_chat_turn(&chat_id, "NOISY_RAW_CHAT_BANTER_12345".to_owned())
            .await?;

        let task_id = scheduler
            .spawn_task_from_chat(
                &chat_id,
                "Fix tax rounding".to_owned(),
                "Update tax rounding to half-even in billing.rs".to_owned(),
                vec!["src/billing.rs".to_owned()],
                true,
                None,
            )
            .await?;

        let (cb_origin, cb_event) =
            tokio::time::timeout(Duration::from_secs(2), callbacks_rx.recv()).await??;
        assert_eq!(cb_origin, chat_id);
        assert_eq!(cb_event.task_session_id, task_id);
        assert_eq!(cb_event.status, SessionState::Completed);
        assert!(cb_event
            .worktree_branch
            .as_deref()
            .is_some_and(|b| b.starts_with("bs/main/fix-tax-rounding-")));

        // Verify task received distilled context + SOUL/AGENTS, NEVER raw noisy chat chatter.
        {
            let contexts = exec
                .recorded_contexts
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            let task_ctx = contexts
                .iter()
                .find(|c| c.session_id == task_id)
                .expect("task should have executed");
            assert!(task_ctx.system_context.contains("Stay focused."));
            assert!(task_ctx
                .system_context
                .contains("Update tax rounding to half-even"));
            assert!(task_ctx.system_context.contains("src/billing.rs"));
            assert!(!task_ctx
                .system_context
                .contains("NOISY_RAW_CHAT_BANTER_12345"));
            assert!(task_ctx.worktree_path.as_ref().is_some_and(|p| p.exists()));
        }

        // Verify callback persisted on origin session and FlowEdge emitted (task -> chat).
        let origin_events = db
            .sessions()
            .list_session_events(&chat_id, None, None)
            .await?;
        assert!(origin_events
            .iter()
            .any(|e| e.role == "system_task_callback"));

        let snap = hub.snapshot();
        assert!(snap.recent_flows.iter().any(|f| {
            f.kind == FlowKind::TaskCallback
                && f.from_id == task_id.to_string()
                && f.to_id == chat_id.to_string()
        }));

        // R7: the callback became a marked chat turn, so the chat Bot answered it.
        let wait_until = Instant::now() + Duration::from_secs(2);
        loop {
            let answered = db
                .sessions()
                .list_session_events(&chat_id, None, None)
                .await?
                .into_iter()
                .filter(|e| e.role == "assistant")
                .filter_map(|e| e.payload["text"].as_str().map(ToOwned::to_owned))
                .any(|text| {
                    text.starts_with("chat-reply: [Task callback] Your task `Fix tax rounding`")
                        && text.contains("finished")
                        && text.contains("Branch: `bs/main/fix-tax-rounding-")
                });
            if answered {
                break;
            }
            assert!(Instant::now() < wait_until, "callback turn did not run");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        Ok(())
    }

    /// R7: a task failed by restart recovery reports back to its chat exactly once.
    #[tokio::test]
    async fn recovery_callback_turn_runs_once() -> Result<()> {
        let dir = TempDir::new()?;
        let db = StorageDb::open_and_migrate(dir.path().join("state.db")).await?;
        let node_id = NodeId::new("node_local");
        let hub = Arc::new(WorldHub::with_local_node_id(node_id.clone()));
        let scheduler = SessionScheduler::new(
            node_id,
            db.clone(),
            hub,
            Arc::new(AllowAllV1PolicyGate::new(db.clone())),
            Arc::new(ControlledMockExecutor::new()) as Arc<dyn SessionExecutor>,
            Arc::new(WorktreeManager::new()),
        );
        let chat_id = scheduler
            .start_chat_session(None, None, None, "DM".to_owned(), None)
            .await?;
        let task_id = SessionId::new_ulid();
        db.sessions()
            .upsert_session(&SessionRecord {
                session_id: task_id.clone(),
                project_id: None,
                bot_id: None,
                kind: SessionKind::Task,
                channel_key: None,
                origin_session_id: Some(chat_id.clone()),
                title: "Orphan".to_owned(),
                state: SessionState::Thinking,
                worktree_path: None,
                worktree_branch: None,
                trigger_provenance: None,
                created_at_ms: 1,
                updated_at_ms: 1,
            })
            .await?;

        let report = scheduler.recover_interrupted_sessions().await?;
        assert_eq!(report.failed, vec![task_id]);
        assert_eq!(report.replayed_chat_turns, 0);
        let wait_until = Instant::now() + Duration::from_secs(2);
        while !db.sessions().list_pending_chat_turns().await?.is_empty() {
            assert!(Instant::now() < wait_until, "callback turn did not finish");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let replies = db
            .sessions()
            .list_session_events(&chat_id, None, None)
            .await?
            .into_iter()
            .filter(|e| e.role == "assistant")
            .count();
        assert_eq!(replies, 1);
        Ok(())
    }

    fn test_attachment(label: &str) -> ChatAttachment {
        ChatAttachment {
            id: bs_proto::new_attachment_id(),
            label: label.to_owned(),
            mime: "image/png".to_owned(),
            size: 1234,
            name: Some("shot.png".to_owned()),
        }
    }

    /// Queued turns stored before attachments existed (`{"origin":"user"}`) still read.
    #[test]
    fn old_user_origin_rows_read_without_attachments() -> Result<()> {
        let old: ChatTurnOrigin = serde_json::from_value(serde_json::json!({ "origin": "user" }))?;
        assert_eq!(
            old,
            ChatTurnOrigin::User {
                attachments: Vec::new()
            }
        );
        // A message without files is stored in the old form.
        assert_eq!(
            serde_json::to_value(&old)?,
            serde_json::json!({ "origin": "user" })
        );
        assert!(
            pending_turn_attachments(Some(&serde_json::json!({ "origin": "user" }))).is_empty()
        );
        assert!(pending_turn_attachments(None).is_empty());
        let att = test_attachment("image 1");
        let origin = ChatTurnOrigin::User {
            attachments: vec![att.clone()],
        };
        let json = serde_json::to_value(&origin)?;
        assert_eq!(pending_turn_attachments(Some(&json)), vec![att]);
        Ok(())
    }

    /// A message with files: the `user` event and the queued turn keep their metadata, the
    /// executor gets them, and a restart replays the queued turn with them.
    #[tokio::test]
    async fn chat_turn_attachments_are_stored_and_replayed() -> Result<()> {
        let dir = TempDir::new()?;
        let db = StorageDb::open_and_migrate(dir.path().join("state.db")).await?;
        let node_id = NodeId::new("node_local");
        let make = |exec: Arc<ControlledMockExecutor>| {
            SessionScheduler::new(
                node_id.clone(),
                db.clone(),
                Arc::new(WorldHub::with_local_node_id(node_id.clone())),
                Arc::new(AllowAllV1PolicyGate::new(db.clone())),
                exec as Arc<dyn SessionExecutor>,
                Arc::new(WorktreeManager::new()),
            )
        };
        let exec = Arc::new(ControlledMockExecutor::new());
        let first = make(Arc::clone(&exec));
        let chat_id = first
            .start_chat_session(None, None, None, "DM".to_owned(), None)
            .await?;
        let att = test_attachment("image 1");
        let done = first
            .submit_chat_turn_with_attachments(
                &chat_id,
                "see [image 1]".to_owned(),
                vec![att.clone()],
            )
            .await?;
        done.await??;
        let user_event = db
            .sessions()
            .list_session_events(&chat_id, None, None)
            .await?
            .into_iter()
            .find(|e| e.role == "user")
            .ok_or_else(|| anyhow::anyhow!("no user event"))?;
        assert_eq!(user_event.payload["text"], "see [image 1]");
        assert_eq!(
            bs_proto::attachments_from_payload(&user_event.payload),
            vec![att.clone()]
        );
        {
            let recorded = exec
                .recorded_contexts
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            assert_eq!(recorded.len(), 1);
            // The prompt stays the user's text; the files travel beside it.
            assert_eq!(recorded[0].input_prompt, "see [image 1]");
            assert_eq!(recorded[0].attachments, vec![att.clone()]);
        }

        // A turn queued behind a running one, then the process dies.
        let _running = first
            .submit_chat_turn(&chat_id, "hold_chat forever".to_owned())
            .await?;
        let wait_until = Instant::now() + Duration::from_secs(2);
        while first.running_turn_count() == 0 {
            assert!(Instant::now() < wait_until, "first turn never started");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        let second_att = test_attachment("image 2");
        let _queued = first
            .submit_chat_turn_with_attachments(&chat_id, String::new(), vec![second_att.clone()])
            .await?;
        // An old row queued by a build without attachments.
        db.sessions()
            .insert_pending_chat_turn(
                &chat_id,
                "old message",
                "user",
                Some(&serde_json::json!({ "origin": "user" })),
                now_ms_i64(),
            )
            .await?;

        let replay_exec = Arc::new(ControlledMockExecutor::new());
        let second = make(Arc::clone(&replay_exec));
        let report = second.recover_interrupted_sessions().await?;
        assert_eq!(report.replayed_chat_turns, 2);
        let wait_until = Instant::now() + Duration::from_secs(2);
        while !db.sessions().list_pending_chat_turns().await?.is_empty() {
            assert!(Instant::now() < wait_until, "replayed turns did not finish");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let recorded = replay_exec
            .recorded_contexts
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let seen: Vec<(String, Vec<ChatAttachment>)> = recorded
            .iter()
            .map(|c| (c.input_prompt.clone(), c.attachments.clone()))
            .collect();
        assert_eq!(seen.len(), 2);
        assert_eq!(seen[0].0, "");
        assert_eq!(seen[0].1, vec![second_att]);
        assert!(seen[1].0.ends_with("old message"));
        assert!(seen[1].1.is_empty());
        Ok(())
    }

    /// R3: a task that asked for a worktree never runs in the shared checkout. Without a
    /// repository the launch fails; a worktree lost over a restart is checked out again, and a
    /// task whose worktree cannot come back is failed instead of run.
    #[tokio::test]
    async fn isolated_task_never_falls_back_to_the_shared_checkout() -> Result<()> {
        let dir = TempDir::new()?;
        let repo = init_temp_git_repo().await?;
        let db = StorageDb::open_and_migrate(dir.path().join("state.db")).await?;
        let node_id = NodeId::new("node_local");
        let hub = Arc::new(WorldHub::with_local_node_id(node_id.clone()));
        let exec = Arc::new(ControlledMockExecutor::new());
        let scheduler = SessionScheduler::new(
            node_id,
            db.clone(),
            hub,
            Arc::new(AllowAllV1PolicyGate::new(db.clone())),
            Arc::clone(&exec) as Arc<dyn SessionExecutor>,
            Arc::new(WorktreeManager::new()),
        );
        let project_id = ProjectId::new("proj_repo");
        let wt_base = dir.path().join("worktrees");
        scheduler.register_project(RegisteredProject {
            project_id: project_id.clone(),
            name: "Repo".to_owned(),
            manifest: ProjectManifest {
                icon: None,
                project_id: project_id.clone(),
                name: "Repo".to_owned(),
                bots: Vec::new(),
                context: Vec::new(),
            },
            repo_root: Some(repo.path().to_path_buf()),
            worktrees_base_dir: Some(wt_base.clone()),
        });

        let isolated = |project_id: Option<ProjectId>| BackgroundSessionRequest {
            project_id,
            bot_id: None,
            kind: SessionKind::Task,
            title: "Isolated".to_owned(),
            prompt: "work".to_owned(),
            distilled_brief: None,
            context_refs: Vec::new(),
            workflow_id: None,
            isolate_worktree: true,
            trigger_provenance: Some(TriggerProvenance::UserInteractive),
        };
        for missing in [None, Some(ProjectId::new("proj_unknown"))] {
            let err = scheduler
                .start_background_session(isolated(missing))
                .await
                .expect_err("isolation without a repository must fail");
            assert!(err.to_string().contains("worktree isolation"), "{err}");
        }
        assert!(db.sessions().list_sessions(None, None).await?.is_empty());

        // Two tasks interrupted by a restart: one lost its worktree directory and branch, the
        // other belongs to a project this host no longer knows.
        let interrupted = |project: &str, path: PathBuf, branch: &str| SessionRecord {
            session_id: SessionId::new_ulid(),
            project_id: Some(ProjectId::new(project)),
            bot_id: None,
            kind: SessionKind::Task,
            channel_key: None,
            origin_session_id: None,
            title: "Interrupted".to_owned(),
            state: SessionState::Acting,
            worktree_path: Some(path.to_string_lossy().into_owned()),
            worktree_branch: Some(branch.to_owned()),
            trigger_provenance: None,
            created_at_ms: 1,
            updated_at_ms: 1,
        };
        let lost = interrupted("proj_repo", wt_base.join("lost"), "bs/contractor/lost-1");
        let orphan = interrupted(
            "proj_gone",
            wt_base.join("orphan"),
            "bs/contractor/orphan-1",
        );
        for rec in [&lost, &orphan] {
            db.sessions().upsert_session(rec).await?;
            db.sessions()
                .append_session_event(&NewSessionEvent {
                    session_id: rec.session_id.clone(),
                    seq: None,
                    role: TASK_SEED_EVENT_ROLE.to_owned(),
                    payload: serde_json::json!({ "prompt": "work" }),
                    created_at_ms: 1,
                })
                .await?;
        }

        let report = scheduler.recover_interrupted_sessions().await?;
        assert_eq!(report.requeued, vec![lost.session_id.clone()]);
        assert_eq!(report.failed, vec![orphan.session_id.clone()]);

        let wait_until = Instant::now() + Duration::from_secs(2);
        let ran_in = loop {
            let ran = {
                let guard = exec
                    .recorded_contexts
                    .lock()
                    .unwrap_or_else(|p| p.into_inner());
                guard
                    .iter()
                    .find(|c| c.session_id == lost.session_id)
                    .map(|c| c.worktree_path.clone())
            };
            if let Some(path) = ran {
                break path;
            }
            assert!(Instant::now() < wait_until, "recovered task did not run");
            tokio::time::sleep(Duration::from_millis(10)).await;
        };
        assert_eq!(ran_in, Some(wt_base.join("lost")));
        assert!(wt_base.join("lost").join("README.md").is_file());
        assert!(!exec
            .recorded_contexts
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .iter()
            .any(|c| c.session_id == orphan.session_id));
        let orphan_rec = db
            .sessions()
            .get_session(&orphan.session_id)
            .await?
            .ok_or_else(|| anyhow::anyhow!("orphan row missing"))?;
        assert_eq!(orphan_rec.state, SessionState::Failed);
        Ok(())
    }

    /// R6: a finished task's worktree is removed with its branch when it holds no work, kept
    /// for review when it does, and swept at startup.
    #[tokio::test]
    async fn finished_task_worktrees_are_pruned_unless_they_hold_work() -> Result<()> {
        let dir = TempDir::new()?;
        let repo = init_temp_git_repo().await?;
        let db = StorageDb::open_and_migrate(dir.path().join("state.db")).await?;
        let node_id = NodeId::new("node_local");
        let hub = Arc::new(WorldHub::with_local_node_id(node_id.clone()));
        let exec = Arc::new(ControlledMockExecutor::new());
        let wt_mgr = Arc::new(WorktreeManager::new());
        let scheduler = SessionScheduler::new(
            node_id,
            db.clone(),
            Arc::clone(&hub),
            Arc::new(AllowAllV1PolicyGate::new(db.clone())),
            Arc::clone(&exec) as Arc<dyn SessionExecutor>,
            Arc::clone(&wt_mgr),
        );
        let project_id = ProjectId::new("proj_repo");
        let wt_base = dir.path().join("worktrees");
        scheduler.register_project(RegisteredProject {
            project_id: project_id.clone(),
            name: "Repo".to_owned(),
            manifest: ProjectManifest {
                icon: None,
                project_id: project_id.clone(),
                name: "Repo".to_owned(),
                bots: Vec::new(),
                context: Vec::new(),
            },
            repo_root: Some(repo.path().to_path_buf()),
            worktrees_base_dir: Some(wt_base.clone()),
        });
        let start = |title: &str, prompt: &str| {
            scheduler.start_background_session(BackgroundSessionRequest {
                project_id: Some(project_id.clone()),
                bot_id: None,
                kind: SessionKind::Task,
                title: title.to_owned(),
                prompt: prompt.to_owned(),
                distilled_brief: None,
                context_refs: Vec::new(),
                workflow_id: None,
                isolate_worktree: true,
                trigger_provenance: Some(TriggerProvenance::UserInteractive),
            })
        };
        let wait_for = |sid: SessionId, done: fn(&SessionRecord) -> bool| {
            let db = db.clone();
            async move {
                let wait_until = Instant::now() + Duration::from_secs(5);
                loop {
                    let rec = db
                        .sessions()
                        .get_session(&sid)
                        .await?
                        .ok_or_else(|| anyhow::anyhow!("session row missing"))?;
                    if done(&rec) {
                        return Ok::<_, anyhow::Error>(rec);
                    }
                    assert!(Instant::now() < wait_until, "session {sid} stuck: {rec:?}");
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            }
        };
        let branch_exists = |branch: String| {
            let repo = repo.path().to_path_buf();
            async move {
                let out = Command::new("git")
                    .arg("-C")
                    .arg(&repo)
                    .args(["branch", "--list", &branch])
                    .output()
                    .await?;
                Ok::<_, anyhow::Error>(!String::from_utf8_lossy(&out.stdout).trim().is_empty())
            }
        };

        // No work: the worktree and the branch go away, and the session forgets them.
        let idle = start("Idle", "no_edit").await?;
        let idle_branch = db
            .sessions()
            .get_session(&idle)
            .await?
            .and_then(|r| r.worktree_branch)
            .ok_or_else(|| anyhow::anyhow!("isolated task has a branch"))?;
        let rec = wait_for(idle.clone(), |r| {
            r.state == SessionState::Completed && r.worktree_branch.is_none()
        })
        .await?;
        assert!(rec.worktree_path.is_none());
        assert!(!wt_base.join(idle.as_str()).exists());
        assert!(!branch_exists(idle_branch).await?);
        assert!(hub
            .snapshot()
            .sessions
            .iter()
            .any(|s| s.id == idle && s.worktree_branch.is_none()));

        // Work left behind: kept for review.
        let busy = start("Busy", "edit").await?;
        let rec = wait_for(busy.clone(), |r| r.state == SessionState::Completed).await?;
        let busy_branch = rec
            .worktree_branch
            .clone()
            .ok_or_else(|| anyhow::anyhow!("a task with work keeps its branch"))?;
        assert!(wt_base
            .join(busy.as_str())
            .join("task-output.txt")
            .is_file());
        assert!(branch_exists(busy_branch).await?);

        // Cancelled before it did anything: pruned too.
        let held = start("Held", "no_edit hold").await?;
        wait_for(held.clone(), |r| r.state == SessionState::Thinking).await?;
        scheduler.cancel_session(&held).await?;
        wait_for(held.clone(), |r| {
            r.state == SessionState::Cancelled && r.worktree_branch.is_none()
        })
        .await?;
        assert!(!wt_base.join(held.as_str()).exists());

        // Startup sweep: a finished session whose worktree holds no work.
        let swept = SessionId::new_ulid();
        let wt = wt_mgr
            .create_task_worktree(
                repo.path(),
                &wt_base,
                &BotId::new("bot_contractor"),
                &swept,
                "swept",
            )
            .await?;
        db.sessions()
            .upsert_session(&SessionRecord {
                session_id: swept.clone(),
                project_id: Some(project_id.clone()),
                bot_id: None,
                kind: SessionKind::Task,
                channel_key: None,
                origin_session_id: None,
                title: "Swept".to_owned(),
                state: SessionState::Failed,
                worktree_path: Some(wt.worktree_path.to_string_lossy().into_owned()),
                worktree_branch: Some(wt.branch_name.clone()),
                trigger_provenance: None,
                created_at_ms: 1,
                updated_at_ms: 1,
            })
            .await?;
        let report = scheduler.recover_interrupted_sessions().await?;
        assert_eq!(report.pruned_worktrees, 1);
        assert!(!wt.worktree_path.exists());
        assert!(wt_base.join(busy.as_str()).exists(), "work is never swept");
        Ok(())
    }

    /// R1: a cancelled turn that never returns gives its lane slot back within the deadline.
    #[tokio::test]
    async fn cancelled_turn_that_ignores_cancel_releases_its_lane_slot() -> Result<()> {
        let dir = TempDir::new()?;
        let db = StorageDb::open_and_migrate(dir.path().join("state.db")).await?;
        let node_id = NodeId::new("node_local");
        let hub = Arc::new(WorldHub::with_local_node_id(node_id.clone()));
        let gate = Arc::new(AllowAllV1PolicyGate::new(db.clone()));
        let exec = Arc::new(ControlledMockExecutor::new());
        let deadline = Duration::from_millis(200);
        let scheduler = SessionScheduler::new(
            node_id,
            db.clone(),
            Arc::clone(&hub),
            gate,
            Arc::clone(&exec) as Arc<dyn SessionExecutor>,
            Arc::new(WorktreeManager::new()),
        )
        .with_turn_cancel_deadline(deadline);

        let bot_id = BotId::new("bot_single");
        scheduler.register_bot(
            None,
            bot_id.clone(),
            BotManifest {
                id: Some(bot_id.clone()),
                name: "Single".to_owned(),
                role: None,
                harness: "claude".to_owned(),
                max_concurrent_sessions: 1,
                triggers: Vec::new(),
                allowed_secrets: Vec::new(),
                cli_mode: None,
                model: None,
                effort: None,
                coordinator: false,
            },
            None,
        );
        let request = |title: &str, prompt: &str| BackgroundSessionRequest {
            project_id: None,
            bot_id: Some(bot_id.clone()),
            kind: SessionKind::Task,
            title: title.to_owned(),
            prompt: prompt.to_owned(),
            distilled_brief: None,
            context_refs: Vec::new(),
            workflow_id: None,
            isolate_worktree: false,
            trigger_provenance: Some(TriggerProvenance::UserInteractive),
        };

        let stuck = scheduler
            .start_background_session(request("Stuck", "ignore_cancel"))
            .await?;
        let state_of = |id: &SessionId| {
            hub.snapshot()
                .sessions
                .iter()
                .find(|s| &s.id == id)
                .map(|s| s.state)
        };
        let wait_until = Instant::now() + Duration::from_secs(2);
        while state_of(&stuck) != Some(SessionState::Thinking) {
            assert!(Instant::now() < wait_until, "stuck task never started");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        let next = scheduler
            .start_background_session(request("Next", "quick"))
            .await?;

        scheduler.cancel_session(&stuck).await?;
        let cancelled_at = Instant::now();
        loop {
            if state_of(&next) == Some(SessionState::Completed) {
                break;
            }
            assert!(
                cancelled_at.elapsed() < deadline + Duration::from_secs(2),
                "the lane slot was not released after the cancel deadline"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(state_of(&stuck), Some(SessionState::Cancelled));
        Ok(())
    }

    /// R2: the shutdown drain cancels running turns and waits for them to return.
    #[tokio::test]
    async fn drain_cancels_running_turns_and_waits_for_them() -> Result<()> {
        let dir = TempDir::new()?;
        let db = StorageDb::open_and_migrate(dir.path().join("state.db")).await?;
        let node_id = NodeId::new("node_local");
        let hub = Arc::new(WorldHub::with_local_node_id(node_id.clone()));
        let gate = Arc::new(AllowAllV1PolicyGate::new(db.clone()));
        let exec = Arc::new(ControlledMockExecutor::new());
        let scheduler = SessionScheduler::new(
            node_id,
            db.clone(),
            Arc::clone(&hub),
            gate,
            Arc::clone(&exec) as Arc<dyn SessionExecutor>,
            Arc::new(WorktreeManager::new()),
        )
        .with_turn_cancel_deadline(Duration::from_millis(200));
        let bot_id = BotId::new("bot_drain");
        scheduler.register_bot(
            None,
            bot_id.clone(),
            BotManifest {
                id: Some(bot_id.clone()),
                name: "Drain".to_owned(),
                role: None,
                harness: "claude".to_owned(),
                max_concurrent_sessions: 2,
                triggers: Vec::new(),
                allowed_secrets: Vec::new(),
                cli_mode: None,
                model: None,
                effort: None,
                coordinator: false,
            },
            None,
        );
        let mut ids = Vec::new();
        for prompt in ["hold until notified", "ignore_cancel"] {
            ids.push(
                scheduler
                    .start_background_session(BackgroundSessionRequest {
                        project_id: None,
                        bot_id: Some(bot_id.clone()),
                        kind: SessionKind::Task,
                        title: prompt.to_owned(),
                        prompt: prompt.to_owned(),
                        distilled_brief: None,
                        context_refs: Vec::new(),
                        workflow_id: None,
                        isolate_worktree: false,
                        trigger_provenance: Some(TriggerProvenance::UserInteractive),
                    })
                    .await?,
            );
        }
        let wait_until = Instant::now() + Duration::from_secs(2);
        while scheduler.running_turn_count() < 2 {
            assert!(Instant::now() < wait_until, "turns never started");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }

        assert_eq!(scheduler.drain(Duration::from_secs(3)).await, 0);
        assert_eq!(scheduler.running_turn_count(), 0);
        for id in &ids {
            let record = db
                .sessions()
                .get_session(id)
                .await?
                .ok_or_else(|| anyhow::anyhow!("missing session"))?;
            assert_eq!(record.state, SessionState::Cancelled);
        }
        Ok(())
    }

    /// R5: chat turns queued behind a running turn survive a restart and run afterwards.
    #[tokio::test]
    async fn queued_chat_turns_are_replayed_after_a_restart() -> Result<()> {
        let dir = TempDir::new()?;
        let db = StorageDb::open_and_migrate(dir.path().join("state.db")).await?;
        let node_id = NodeId::new("node_local");
        let make = |exec: Arc<ControlledMockExecutor>| {
            let hub = Arc::new(WorldHub::with_local_node_id(node_id.clone()));
            SessionScheduler::new(
                node_id.clone(),
                db.clone(),
                hub,
                Arc::new(AllowAllV1PolicyGate::new(db.clone())),
                exec as Arc<dyn SessionExecutor>,
                Arc::new(WorktreeManager::new()),
            )
        };

        let first = make(Arc::new(ControlledMockExecutor::new()));
        let chat_id = first
            .start_chat_session(None, None, None, "DM".to_owned(), None)
            .await?;
        let _running = first
            .submit_chat_turn(&chat_id, "hold_chat forever".to_owned())
            .await?;
        let wait_until = Instant::now() + Duration::from_secs(2);
        while first.running_turn_count() == 0 {
            assert!(Instant::now() < wait_until, "first turn never started");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        let _second = first
            .submit_chat_turn(&chat_id, "second".to_owned())
            .await?;
        let _third = first.submit_chat_turn(&chat_id, "third".to_owned()).await?;
        assert_eq!(db.sessions().list_pending_chat_turns().await?.len(), 3);

        // The process dies here; a new scheduler on the same database recovers.
        let exec = Arc::new(ControlledMockExecutor::new());
        let second = make(Arc::clone(&exec));
        let report = second.recover_interrupted_sessions().await?;
        assert_eq!(report.failed, vec![chat_id.clone()]);
        assert_eq!(report.replayed_chat_turns, 2);

        let wait_until = Instant::now() + Duration::from_secs(2);
        loop {
            let replies: Vec<String> = db
                .sessions()
                .list_session_events(&chat_id, None, None)
                .await?
                .into_iter()
                .filter(|e| e.role == "assistant")
                .filter_map(|e| e.payload["text"].as_str().map(ToOwned::to_owned))
                .collect();
            if replies.len() == 3 {
                assert_eq!(
                    replies,
                    vec![
                        INTERRUPTED_BY_RESTART.to_owned(),
                        "chat-reply: second".to_owned(),
                        "chat-reply: third".to_owned(),
                    ]
                );
                break;
            }
            assert!(
                Instant::now() < wait_until,
                "queued turns were not replayed"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let wait_until = Instant::now() + Duration::from_secs(2);
        while !db.sessions().list_pending_chat_turns().await?.is_empty() {
            assert!(Instant::now() < wait_until, "finished turns stay queued");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let record = db
            .sessions()
            .get_session(&chat_id)
            .await?
            .ok_or_else(|| anyhow::anyhow!("missing session"))?;
        assert_eq!(record.state, SessionState::Completed);
        Ok(())
    }

    /// Waits until `session` has `count` assistant replies and returns their texts.
    async fn wait_for_replies(
        db: &StorageDb,
        session: &SessionId,
        count: usize,
    ) -> Result<Vec<String>> {
        let wait_until = Instant::now() + Duration::from_secs(5);
        loop {
            let replies: Vec<String> = db
                .sessions()
                .list_session_events(session, None, None)
                .await?
                .into_iter()
                .filter(|e| e.role == "assistant")
                .filter_map(|e| e.payload["text"].as_str().map(ToOwned::to_owned))
                .collect();
            if replies.len() >= count {
                return Ok(replies);
            }
            assert!(
                Instant::now() < wait_until,
                "session {session} has {} of {count} replies: {replies:?}",
                replies.len()
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    /// After a restart, the first turn of each session created before the boot starts with
    /// the restart notice: the build change, the reason, and what the session lost. Later
    /// turns, and sessions created after the boot, get none.
    #[tokio::test]
    async fn a_restart_notice_reaches_the_first_turn_of_older_sessions_only() -> Result<()> {
        let dir = TempDir::new()?;
        let db = StorageDb::open_and_migrate(dir.path().join("state.db")).await?;
        let node_id = NodeId::new("node_local");
        let make = || {
            let hub = Arc::new(WorldHub::with_local_node_id(node_id.clone()));
            SessionScheduler::new(
                node_id.clone(),
                db.clone(),
                hub,
                Arc::new(AllowAllV1PolicyGate::new(db.clone())),
                Arc::new(ControlledMockExecutor::new()) as Arc<dyn SessionExecutor>,
                Arc::new(WorktreeManager::new()),
            )
        };

        // Before the restart: an idle chat that started a task, which asked for access, and a
        // chat whose turn runs.
        let first = make();
        let idle_chat = first
            .start_chat_session(None, None, None, "Idle".to_owned(), None)
            .await?;
        let busy_chat = first
            .start_chat_session(None, None, None, "Busy".to_owned(), None)
            .await?;
        let task_id = SessionId::new_ulid();
        db.sessions()
            .upsert_session(&SessionRecord {
                session_id: task_id.clone(),
                project_id: None,
                bot_id: None,
                kind: SessionKind::Task,
                channel_key: None,
                origin_session_id: Some(idle_chat.clone()),
                title: "Orphan".to_owned(),
                state: SessionState::Thinking,
                worktree_path: None,
                worktree_branch: None,
                trigger_provenance: None,
                created_at_ms: 1,
                updated_at_ms: 1,
            })
            .await?;
        let access = db
            .access()
            .create_request(bs_storage::NewAccessRequest {
                session_id: task_id.as_str().to_owned(),
                bot_id: None,
                project_id: None,
                source: "bot".to_owned(),
                request_json: "{}".to_owned(),
                what_key: "net:example.com".to_owned(),
                summary: "network example.com".to_owned(),
                reason: String::new(),
            })
            .await?;
        let _running = first
            .submit_chat_turn(&busy_chat, "hold_chat forever".to_owned())
            .await?;
        let wait_until = Instant::now() + Duration::from_secs(2);
        while first.running_turn_count() == 0 {
            assert!(Instant::now() < wait_until, "the busy turn never started");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;

        // The process dies; the next one declares its boot and recovers.
        let second = make();
        second
            .restart_notices()
            .begin_boot(crate::restart_notice::BootInfo {
                booted_at_ms: now_ms_i64(),
                build_id: Some("build-new".to_owned()),
                previous_build_id: Some("build-old".to_owned()),
                reason: crate::restart_notice::RestartReason::SelfUpdateActive {
                    request_id: "sup_test".to_owned(),
                },
            });
        let report = second.recover_interrupted_sessions().await?;
        assert_eq!(report.expired_access_requests, 1);

        // The task callback is the idle chat's first turn: it carries the notice.
        let replies = wait_for_replies(&db, &idle_chat, 1).await?;
        let first_reply = &replies[0];
        assert!(
            first_reply.starts_with(&format!("chat-reply: {}", crate::RESTART_NOTICE_MARKER)),
            "{first_reply}"
        );
        for part in [
            "build `build-old` → `build-new`",
            "self-update `sup_test` is active",
            &format!("Your task `Orphan` (session `{task_id}`) was interrupted and failed"),
            &format!("access request `{}`", access.id),
            "This message is from Bot Swarm, not from the user.",
            "[Task callback]",
        ] {
            assert!(
                first_reply.contains(part),
                "missing {part:?} in {first_reply}"
            );
        }
        assert_eq!(first_reply.matches(crate::RESTART_NOTICE_MARKER).count(), 1);

        // Its next turn has no notice.
        let rx = second
            .submit_chat_turn(&idle_chat, "hello again".to_owned())
            .await?;
        assert_eq!(rx.await??.output_text, "chat-reply: hello again");

        // The chat whose turn was cut off learns it on its next message.
        let rx = second.submit_chat_turn(&busy_chat, "hi".to_owned()).await?;
        let text = rx.await??.output_text;
        assert!(text.contains(crate::RESTART_NOTICE_MARKER), "{text}");
        assert!(
            text.contains("Your turn that was running was stopped"),
            "{text}"
        );
        assert!(text.ends_with("\n\nhi"), "{text}");
        let logged = db
            .sessions()
            .list_session_events(&busy_chat, None, None)
            .await?
            .into_iter()
            .filter(|e| e.payload["event"] == crate::RESTART_NOTICE_SESSION_EVENT)
            .count();
        assert_eq!(logged, 1, "the notice is in the session log");

        // A session created after the boot gets no notice.
        let fresh = second
            .start_chat_session(None, None, None, "Fresh".to_owned(), None)
            .await?;
        let rx = second.submit_chat_turn(&fresh, "fresh".to_owned()).await?;
        assert_eq!(rx.await??.output_text, "chat-reply: fresh");
        Ok(())
    }

    /// Without a declared boot (a scheduler the app did not start), no turn gets a notice.
    #[tokio::test]
    async fn no_restart_notice_without_a_declared_boot() -> Result<()> {
        let dir = TempDir::new()?;
        let db = StorageDb::open_and_migrate(dir.path().join("state.db")).await?;
        let node_id = NodeId::new("node_local");
        let scheduler = SessionScheduler::new(
            node_id.clone(),
            db.clone(),
            Arc::new(WorldHub::with_local_node_id(node_id)),
            Arc::new(AllowAllV1PolicyGate::new(db.clone())),
            Arc::new(ControlledMockExecutor::new()) as Arc<dyn SessionExecutor>,
            Arc::new(WorktreeManager::new()),
        );
        let chat = scheduler
            .start_chat_session(None, None, None, "DM".to_owned(), None)
            .await?;
        scheduler.recover_interrupted_sessions().await?;
        let rx = scheduler.submit_chat_turn(&chat, "hi".to_owned()).await?;
        assert_eq!(rx.await??.output_text, "chat-reply: hi");
        Ok(())
    }

    /// A marked Bot Swarm message wakes a chat once and is kept in its history; a task
    /// session is never woken this way.
    #[tokio::test]
    async fn a_notice_turn_wakes_a_chat_but_not_a_task() -> Result<()> {
        let dir = TempDir::new()?;
        let db = StorageDb::open_and_migrate(dir.path().join("state.db")).await?;
        let node_id = NodeId::new("node_local");
        let scheduler = SessionScheduler::new(
            node_id.clone(),
            db.clone(),
            Arc::new(WorldHub::with_local_node_id(node_id)),
            Arc::new(AllowAllV1PolicyGate::new(db.clone())),
            Arc::new(ControlledMockExecutor::new()) as Arc<dyn SessionExecutor>,
            Arc::new(WorktreeManager::new()),
        );
        let chat = scheduler
            .start_chat_session(None, None, None, "DM".to_owned(), None)
            .await?;
        let origin = ChatTurnOrigin::SelfUpdate {
            request_id: "sup_1".to_owned(),
        };
        assert!(
            scheduler
                .deliver_notice_turn(&chat, origin.clone(), "[Self-update] live".to_owned())
                .await?
        );
        let replies = wait_for_replies(&db, &chat, 1).await?;
        assert_eq!(replies, vec!["chat-reply: [Self-update] live".to_owned()]);
        let events = db.sessions().list_session_events(&chat, None, None).await?;
        assert!(events.iter().any(|e| e.role == "system"
            && e.payload["event"] == BOT_SWARM_NOTICE_SESSION_EVENT
            && e.payload["origin"]["origin"] == "self_update"));

        let task = SessionId::new_ulid();
        db.sessions()
            .upsert_session(&SessionRecord {
                session_id: task.clone(),
                project_id: None,
                bot_id: None,
                kind: SessionKind::Task,
                channel_key: None,
                origin_session_id: Some(chat.clone()),
                title: "Task".to_owned(),
                state: SessionState::Thinking,
                worktree_path: None,
                worktree_branch: None,
                trigger_provenance: None,
                created_at_ms: 1,
                updated_at_ms: 1,
            })
            .await?;
        assert!(
            !scheduler
                .deliver_notice_turn(&task, origin, "[Self-update] live".to_owned())
                .await?
        );
        assert!(!db
            .sessions()
            .list_pending_chat_turns()
            .await?
            .iter()
            .any(|turn| turn.session_id == task));
        Ok(())
    }

    /// R19: cancelling a chat session drops its queued turns, and a late result does not
    /// overwrite `Cancelled`.
    #[tokio::test]
    async fn cancel_drops_queued_chat_turns_and_late_results_keep_cancelled() -> Result<()> {
        let dir = TempDir::new()?;
        let db = StorageDb::open_and_migrate(dir.path().join("state.db")).await?;
        let node_id = NodeId::new("node_local");
        let hub = Arc::new(WorldHub::with_local_node_id(node_id.clone()));
        let exec = Arc::new(ControlledMockExecutor::new());
        let scheduler = SessionScheduler::new(
            node_id,
            db.clone(),
            Arc::clone(&hub),
            Arc::new(AllowAllV1PolicyGate::new(db.clone())),
            Arc::clone(&exec) as Arc<dyn SessionExecutor>,
            Arc::new(WorktreeManager::new()),
        );

        let chat_id = scheduler
            .start_chat_session(None, None, None, "DM".to_owned(), None)
            .await?;
        let running = scheduler
            .submit_chat_turn(&chat_id, "hold_chat".to_owned())
            .await?;
        let wait_until = Instant::now() + Duration::from_secs(2);
        while scheduler.running_turn_count() == 0 {
            assert!(Instant::now() < wait_until, "first turn never started");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        let queued_a = scheduler
            .submit_chat_turn(&chat_id, "queued a".to_owned())
            .await?;
        let queued_b = scheduler
            .submit_chat_turn(&chat_id, "queued b".to_owned())
            .await?;

        scheduler.cancel_session(&chat_id).await?;
        for rx in [running, queued_a, queued_b] {
            let outcome = tokio::time::timeout(Duration::from_secs(2), rx).await??;
            assert!(matches!(outcome, Err(CoreError::Cancelled)));
        }
        let replies: Vec<String> = db
            .sessions()
            .list_session_events(&chat_id, None, None)
            .await?
            .into_iter()
            .filter(|e| e.role == "assistant")
            .filter_map(|e| e.payload["text"].as_str().map(ToOwned::to_owned))
            .collect();
        assert_eq!(replies, vec!["Turn cancelled".to_owned()]);
        assert!(db.sessions().list_pending_chat_turns().await?.is_empty());
        let state = |db: StorageDb, id: SessionId| async move {
            db.sessions()
                .get_session(&id)
                .await?
                .map(|r| r.state)
                .ok_or_else(|| anyhow::anyhow!("missing session"))
        };
        assert_eq!(
            state(db.clone(), chat_id.clone()).await?,
            SessionState::Cancelled
        );

        // The session takes new turns after the cancel.
        let reply = scheduler
            .run_chat_turn(&chat_id, "again".to_owned())
            .await?;
        assert_eq!(reply.output_text, "chat-reply: again");

        // A background turn that reports success after the cancel stays `Cancelled`.
        let mut callbacks = scheduler.subscribe_task_callbacks();
        let task = scheduler
            .spawn_task_from_chat(
                &chat_id,
                "Late".to_owned(),
                "late_result".to_owned(),
                Vec::new(),
                false,
                None,
            )
            .await?;
        let wait_until = Instant::now() + Duration::from_secs(2);
        while state(db.clone(), task.clone()).await? != SessionState::Thinking {
            assert!(Instant::now() < wait_until, "task never started");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        scheduler.cancel_session(&task).await?;
        let wait_until = Instant::now() + Duration::from_secs(2);
        while scheduler.running_turn_count() > 0 {
            assert!(Instant::now() < wait_until, "task never returned");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(
            state(db.clone(), task.clone()).await?,
            SessionState::Cancelled
        );
        assert!(callbacks.try_recv().is_err());
        Ok(())
    }

    /// R18: an idle chat worker exits and leaves the maps; a panicking turn fails that turn
    /// only, and the session keeps working.
    #[tokio::test]
    async fn idle_chat_workers_are_reaped_and_a_panicking_turn_does_not_kill_the_session(
    ) -> Result<()> {
        let dir = TempDir::new()?;
        let db = StorageDb::open_and_migrate(dir.path().join("state.db")).await?;
        let node_id = NodeId::new("node_local");
        let hub = Arc::new(WorldHub::with_local_node_id(node_id.clone()));
        let scheduler = SessionScheduler::new(
            node_id,
            db.clone(),
            hub,
            Arc::new(AllowAllV1PolicyGate::new(db.clone())),
            Arc::new(ControlledMockExecutor::new()) as Arc<dyn SessionExecutor>,
            Arc::new(WorktreeManager::new()),
        )
        .with_chat_worker_idle_timeout(Duration::from_millis(100));
        let chat_id = scheduler
            .start_chat_session(None, None, None, "DM".to_owned(), None)
            .await?;

        scheduler
            .run_chat_turn(&chat_id, "hello".to_owned())
            .await?;
        assert_eq!(scheduler.chat_worker_count(), 1);
        let wait_until = Instant::now() + Duration::from_secs(2);
        while scheduler.chat_worker_count() > 0 {
            assert!(
                Instant::now() < wait_until,
                "idle chat worker was not reaped"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(matches!(
            scheduler.steer_session(&chat_id, "x".to_owned()).await,
            Err(CoreError::SessionNotFound(_))
        ));
        let reply = scheduler.run_chat_turn(&chat_id, "back".to_owned()).await?;
        assert_eq!(reply.output_text, "chat-reply: back");

        let crashed = scheduler
            .run_chat_turn(&chat_id, "panic_chat".to_owned())
            .await;
        assert!(matches!(crashed, Err(CoreError::ExecutorFailed(_))));
        let record = db
            .sessions()
            .get_session(&chat_id)
            .await?
            .ok_or_else(|| anyhow::anyhow!("missing session"))?;
        assert_eq!(record.state, SessionState::Failed);
        let reply = scheduler
            .run_chat_turn(&chat_id, "after crash".to_owned())
            .await?;
        assert_eq!(reply.output_text, "chat-reply: after crash");
        assert!(db.sessions().list_pending_chat_turns().await?.is_empty());
        Ok(())
    }

    /// R23: two resumes of one `WaitingInput` session run it once; a resume whose session
    /// changed state meanwhile (another process) is refused.
    #[tokio::test]
    async fn a_waiting_session_is_resumed_only_once() -> Result<()> {
        let dir = TempDir::new()?;
        let db = StorageDb::open_and_migrate(dir.path().join("state.db")).await?;
        let node_id = NodeId::new("node_local");
        let hub = Arc::new(WorldHub::with_local_node_id(node_id.clone()));
        let exec = Arc::new(ControlledMockExecutor::new());
        let scheduler = SessionScheduler::new(
            node_id,
            db.clone(),
            hub,
            Arc::new(AllowAllV1PolicyGate::new(db.clone())),
            Arc::clone(&exec) as Arc<dyn SessionExecutor>,
            Arc::new(WorktreeManager::new()),
        );
        let task = scheduler
            .start_background_session(BackgroundSessionRequest {
                project_id: None,
                bot_id: None,
                kind: SessionKind::Task,
                title: "Ask".to_owned(),
                prompt: "ask_input".to_owned(),
                distilled_brief: None,
                context_refs: Vec::new(),
                workflow_id: None,
                isolate_worktree: false,
                trigger_provenance: Some(TriggerProvenance::UserInteractive),
            })
            .await?;
        let runs = || {
            exec.recorded_contexts
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .iter()
                .filter(|c| c.session_id == task)
                .count()
        };
        let waiting = |expected_runs: usize| {
            let db = db.clone();
            let task = task.clone();
            let scheduler = &scheduler;
            async move {
                let wait_until = Instant::now() + Duration::from_secs(2);
                loop {
                    let state = db.sessions().get_session(&task).await?.map(|r| r.state);
                    let live = scheduler
                        .active_sessions
                        .read()
                        .unwrap_or_else(|p| p.into_inner())
                        .contains_key(&task);
                    if state == Some(SessionState::WaitingInput) && !live && runs() == expected_runs
                    {
                        return Ok::<_, anyhow::Error>(());
                    }
                    assert!(Instant::now() < wait_until, "task did not wait for input");
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            }
        };
        waiting(1).await?;

        let (a, b) = tokio::join!(
            scheduler.resume_waiting_session(&task),
            scheduler.resume_waiting_session(&task)
        );
        assert!(
            a.is_ok() != b.is_ok(),
            "exactly one resume wins: {a:?} {b:?}"
        );
        waiting(2).await?;
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(runs(), 2);

        // Another process resumes between our claim and our state change.
        let claim = scheduler.claim_waiting_session(&task).await?;
        db.sessions()
            .update_session_state(&task, SessionState::Queued, now_ms_i64())
            .await?;
        assert!(matches!(
            scheduler.resume_claimed_session(claim).await,
            Err(CoreError::InvalidOperation(_))
        ));
        assert_eq!(runs(), 2);
        Ok(())
    }

    /// R9: a changed `max_concurrent_sessions` applies at once (up and down), and a global
    /// Bot has one pool across Projects.
    #[tokio::test]
    async fn bot_pool_resizes_live_and_is_shared_across_projects() -> Result<()> {
        let dir = TempDir::new()?;
        let db = StorageDb::open_and_migrate(dir.path().join("state.db")).await?;
        let node_id = NodeId::new("node_local");
        let hub = Arc::new(WorldHub::with_local_node_id(node_id.clone()));
        let exec = Arc::new(ControlledMockExecutor::new());
        let scheduler = SessionScheduler::new(
            node_id,
            db.clone(),
            Arc::clone(&hub),
            Arc::new(AllowAllV1PolicyGate::new(db.clone())),
            Arc::clone(&exec) as Arc<dyn SessionExecutor>,
            Arc::new(WorktreeManager::new()),
        );
        let bot_id = BotId::new("bot_pool");
        let manifest = |max: usize| BotManifest {
            id: Some(bot_id.clone()),
            name: "Pool".to_owned(),
            role: None,
            harness: "claude".to_owned(),
            max_concurrent_sessions: max,
            triggers: Vec::new(),
            allowed_secrets: Vec::new(),
            cli_mode: None,
            model: None,
            effort: None,
            coordinator: false,
        };
        scheduler.register_bot(None, bot_id.clone(), manifest(1), None);
        let start = |project: &str| {
            scheduler.start_background_session(BackgroundSessionRequest {
                project_id: Some(ProjectId::new(project)),
                bot_id: Some(bot_id.clone()),
                kind: SessionKind::Task,
                title: format!("in {project}"),
                prompt: "hold".to_owned(),
                distilled_brief: None,
                context_refs: Vec::new(),
                workflow_id: None,
                isolate_worktree: false,
                trigger_provenance: Some(TriggerProvenance::UserInteractive),
            })
        };
        let state_of = |id: &SessionId| {
            hub.snapshot()
                .sessions
                .iter()
                .find(|s| &s.id == id)
                .map(|s| s.state)
        };
        let wait_for = |id: SessionId, want: SessionState| {
            let state_of = &state_of;
            async move {
                let wait_until = Instant::now() + Duration::from_secs(2);
                while state_of(&id) != Some(want) {
                    assert!(Instant::now() < wait_until, "{id} never became {want}");
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            }
        };

        // The global Bot's cap of 1 holds across two Projects.
        let a = start("proj_a").await?;
        let b = start("proj_b").await?;
        wait_for(a.clone(), SessionState::Thinking).await;
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(state_of(&b), Some(SessionState::Queued));

        // Raising the cap starts the queued task at once.
        scheduler.register_bot(None, bot_id.clone(), manifest(2), None);
        wait_for(b.clone(), SessionState::Thinking).await;

        // Lowering it while both run: after one ends, a new task still waits.
        scheduler.register_bot(None, bot_id.clone(), manifest(1), None);
        exec.task_release.notify_one();
        let wait_until = Instant::now() + Duration::from_secs(2);
        while scheduler.running_turn_count() != 1 {
            assert!(Instant::now() < wait_until, "one task should have finished");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        let c = start("proj_a").await?;
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(state_of(&c), Some(SessionState::Queued));
        assert_eq!(scheduler.running_turn_count(), 1);

        // When the last old task ends, the new one runs.
        exec.task_release.notify_one();
        wait_for(c.clone(), SessionState::Thinking).await;
        exec.task_release.notify_one();
        wait_for(c, SessionState::Completed).await;
        Ok(())
    }

    #[tokio::test]
    async fn steer_cancel_child_token_and_policy_denial_work() -> Result<()> {
        let dir = TempDir::new()?;
        let db = StorageDb::open_and_migrate(dir.path().join("state.db")).await?;
        let node_id = NodeId::new("node_local");
        let hub = Arc::new(WorldHub::with_local_node_id(node_id.clone()));

        let gate = Arc::new(RuleMockPolicyGate::new(db.clone()).with_rule(|_, action| {
            if matches!(
                action,
                PolicyAction::SessionStart {
                    kind: SessionKind::Automation
                }
            ) {
                Some(PolicyDecision::Deny {
                    reason: "automations disabled in test".to_owned(),
                })
            } else {
                None
            }
        }));
        let exec = Arc::new(ControlledMockExecutor::new());
        let scheduler = SessionScheduler::new(
            node_id,
            db.clone(),
            Arc::clone(&hub),
            gate,
            Arc::clone(&exec) as Arc<dyn SessionExecutor>,
            Arc::new(WorktreeManager::new()),
        );

        // Policy denial blocks Automation session start.
        let denied = scheduler
            .start_background_session(BackgroundSessionRequest {
                project_id: None,
                bot_id: None,
                kind: SessionKind::Automation,
                title: "Denied Auto".to_owned(),
                prompt: "run".to_owned(),
                distilled_brief: None,
                context_refs: Vec::new(),
                workflow_id: None,
                isolate_worktree: false,
                trigger_provenance: Some(TriggerProvenance::Timer),
            })
            .await;
        assert!(matches!(denied, Err(CoreError::PolicyDenied { .. })));

        // Steer unblocks waiting task.
        let steer_task = scheduler
            .start_background_session(BackgroundSessionRequest {
                project_id: None,
                bot_id: None,
                kind: SessionKind::Task,
                title: "Steerable".to_owned(),
                prompt: "wait_steer".to_owned(),
                distilled_brief: None,
                context_refs: Vec::new(),
                workflow_id: None,
                isolate_worktree: false,
                trigger_provenance: Some(TriggerProvenance::UserInteractive),
            })
            .await?;

        tokio::time::sleep(Duration::from_millis(20)).await;
        scheduler
            .steer_session(&steer_task, "Use approach B".to_owned())
            .await?;

        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            if let Some(rec) = db.sessions().get_session(&steer_task).await? {
                if rec.state == SessionState::Completed {
                    break;
                }
            }
            assert!(Instant::now() < deadline, "steered task did not finish");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        {
            let steers = exec
                .recorded_steers
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            assert_eq!(steers.len(), 1);
            assert_eq!(steers[0].1, "Use approach B");
        }

        // Cancel stops a held task.
        let held_task = scheduler
            .start_background_session(BackgroundSessionRequest {
                project_id: None,
                bot_id: None,
                kind: SessionKind::Task,
                title: "Cancelable".to_owned(),
                prompt: "hold".to_owned(),
                distilled_brief: None,
                context_refs: Vec::new(),
                workflow_id: None,
                isolate_worktree: false,
                trigger_provenance: Some(TriggerProvenance::UserInteractive),
            })
            .await?;
        tokio::time::sleep(Duration::from_millis(20)).await;
        scheduler.cancel_session(&held_task).await?;
        let rec = db
            .sessions()
            .get_session(&held_task)
            .await?
            .expect("session exists");
        assert_eq!(rec.state, SessionState::Cancelled);

        // Child CancellationToken propagates from parent.
        let parent = CancellationToken::new();
        let child = parent.child_token();
        let grandchild = child.child_token();
        assert!(!grandchild.is_cancelled());
        parent.cancel();
        assert!(child.is_cancelled());
        assert!(grandchild.is_cancelled());
        Ok(())
    }

    /// A global Bot works only in the Projects that list it (`project.settings.toml` `bots`).
    #[tokio::test]
    async fn a_global_bot_runs_only_in_projects_that_attach_it() -> Result<()> {
        let dir = TempDir::new()?;
        let db = StorageDb::open_and_migrate(dir.path().join("state.db")).await?;
        let node_id = NodeId::new("node_local");
        let hub = Arc::new(WorldHub::with_local_node_id(node_id.clone()));
        let scheduler = SessionScheduler::new(
            node_id,
            db.clone(),
            Arc::clone(&hub),
            Arc::new(AllowAllV1PolicyGate::new(db.clone())),
            Arc::new(ControlledMockExecutor::new()) as Arc<dyn SessionExecutor>,
            Arc::new(WorktreeManager::new()),
        );
        let bot_id = BotId::new("bot_helper");
        scheduler.register_bot(
            None,
            bot_id.clone(),
            BotManifest {
                id: Some(bot_id.clone()),
                name: "Helper".to_owned(),
                role: None,
                harness: "claude".to_owned(),
                max_concurrent_sessions: 1,
                triggers: Vec::new(),
                allowed_secrets: Vec::new(),
                cli_mode: None,
                model: None,
                effort: None,
                coordinator: false,
            },
            None,
        );
        let project = |id: &str, bots: Vec<BotId>| RegisteredProject {
            project_id: ProjectId::new(id),
            name: id.to_owned(),
            manifest: ProjectManifest {
                icon: None,
                project_id: ProjectId::new(id),
                name: id.to_owned(),
                bots,
                context: Vec::new(),
            },
            repo_root: None,
            worktrees_base_dir: None,
        };
        scheduler.register_project(project("proj_a", vec![bot_id.clone()]));
        scheduler.register_project(project("proj_b", Vec::new()));

        let chat = |p: &str| {
            scheduler.start_chat_session(
                Some(ProjectId::new(p)),
                Some(bot_id.clone()),
                None,
                "chat".to_owned(),
                None,
            )
        };
        chat("proj_a").await?;
        let refused = chat("proj_b").await;
        assert!(
            matches!(refused, Err(CoreError::BotNotAttached { .. })),
            "{refused:?}"
        );
        let task = scheduler
            .start_background_session(BackgroundSessionRequest {
                project_id: Some(ProjectId::new("proj_b")),
                bot_id: Some(bot_id.clone()),
                kind: SessionKind::Task,
                title: "t".to_owned(),
                prompt: "p".to_owned(),
                distilled_brief: None,
                context_refs: Vec::new(),
                workflow_id: None,
                isolate_worktree: false,
                trigger_provenance: Some(TriggerProvenance::UserInteractive),
            })
            .await;
        assert!(
            matches!(task, Err(CoreError::BotNotAttached { .. })),
            "{task:?}"
        );

        // The roster of each Project, and the World's view of the Bot.
        let ids = |p: &str| -> Vec<BotId> {
            scheduler
                .project_bots(Some(&ProjectId::new(p)))
                .into_iter()
                .map(|b| b.bot_id)
                .collect()
        };
        assert_eq!(ids("proj_a"), vec![bot_id.clone()]);
        assert!(ids("proj_b").is_empty());
        let world_bot = |hub: &WorldHub| {
            hub.snapshot()
                .bots
                .into_iter()
                .find(|b| b.id == bot_id)
                .map(|b| b.project_ids)
        };
        assert_eq!(world_bot(&hub), Some(vec![ProjectId::new("proj_a")]));

        // Attaching it in proj_b (a new trusted manifest) lets it work there.
        scheduler.register_project(project("proj_b", vec![bot_id.clone()]));
        chat("proj_b").await?;
        assert_eq!(
            world_bot(&hub),
            Some(vec![ProjectId::new("proj_a"), ProjectId::new("proj_b")])
        );
        scheduler.unregister_project(&ProjectId::new("proj_a"));
        assert_eq!(world_bot(&hub), Some(vec![ProjectId::new("proj_b")]));
        Ok(())
    }

    fn new_chat_scheduler(db: &StorageDb) -> (SessionScheduler, Arc<ControlledMockExecutor>) {
        let node_id = NodeId::new("node_local");
        let hub = Arc::new(WorldHub::with_local_node_id(node_id.clone()));
        let exec = Arc::new(ControlledMockExecutor::new());
        let scheduler = SessionScheduler::new(
            node_id,
            db.clone(),
            hub,
            Arc::new(AllowAllV1PolicyGate::new(db.clone())),
            Arc::clone(&exec) as Arc<dyn SessionExecutor>,
            Arc::new(WorktreeManager::new()),
        );
        (scheduler, exec)
    }

    async fn session_state(db: &StorageDb, id: &SessionId) -> Result<SessionState> {
        db.sessions()
            .get_session(id)
            .await?
            .map(|r| r.state)
            .ok_or_else(|| anyhow::anyhow!("missing session {id}"))
    }

    async fn events_with_role(
        db: &StorageDb,
        id: &SessionId,
        role: &str,
    ) -> Result<Vec<serde_json::Value>> {
        Ok(db
            .sessions()
            .list_session_events(id, None, None)
            .await?
            .into_iter()
            .filter(|e| e.role == role)
            .map(|e| e.payload)
            .collect())
    }

    async fn wait_for_running_turn(scheduler: &SessionScheduler) {
        let wait_until = Instant::now() + Duration::from_secs(2);
        while scheduler.running_turn_count() == 0 {
            assert!(Instant::now() < wait_until, "the turn never started");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    async fn chat_ids(scheduler: &SessionScheduler, bot: &BotId) -> Result<Vec<SessionId>> {
        Ok(scheduler
            .list_direct_chats(DirectChatScope::Project(None), bot)
            .await?
            .into_iter()
            .map(|c| c.session_id)
            .collect())
    }

    /// A Bot has several direct chats. `/new` returns a blank chat while there is one, and
    /// otherwise starts a new chat without ending the others. The list holds only the Bot's
    /// direct chats (not group chat sessions, not other Bots' chats), newest activity first,
    /// each named by its first message.
    #[tokio::test]
    async fn several_chats_per_bot_are_listed_newest_first() -> Result<()> {
        let dir = TempDir::new()?;
        let db = StorageDb::open_and_migrate(dir.path().join("state.db")).await?;
        let (scheduler, _exec) = new_chat_scheduler(&db);
        let bot = BotId::new("bot_a");
        let other_bot = BotId::new("bot_b");
        assert!(scheduler
            .list_direct_chats(DirectChatScope::Project(None), &bot)
            .await?
            .is_empty());
        assert_eq!(scheduler.latest_direct_chat(None, &bot).await?, None);

        let first = scheduler
            .start_new_direct_chat(None, bot.clone(), "Chat".to_owned())
            .await?;
        assert!(!first.reused);
        let again = scheduler
            .start_new_direct_chat(None, bot.clone(), "Chat".to_owned())
            .await?;
        assert!(again.reused, "a blank chat is returned again");
        assert_eq!(again.session_id, first.session_id);

        scheduler
            .run_chat_turn(
                &first.session_id,
                "Plan the release\nwith details".to_owned(),
            )
            .await?;
        tokio::time::sleep(Duration::from_millis(5)).await;
        let second = scheduler
            .start_new_direct_chat(None, bot.clone(), "Chat".to_owned())
            .await?;
        assert!(!second.reused);
        assert_ne!(second.session_id, first.session_id);
        // A group chat session and another Bot's chat are not direct chats of this Bot.
        scheduler
            .start_chat_session(
                None,
                Some(bot.clone()),
                Some("proj:none:workspace".to_owned()),
                "Group".to_owned(),
                None,
            )
            .await?;
        scheduler
            .start_chat_session(None, Some(other_bot.clone()), None, "B".to_owned(), None)
            .await?;

        // The first chat did not end: no marker, still `Completed`, and it is listed.
        assert_eq!(
            session_state(&db, &first.session_id).await?,
            SessionState::Completed
        );
        assert!(
            events_with_role(&db, &first.session_id, "chat_session_ended")
                .await?
                .is_empty()
        );
        let chats = scheduler
            .list_direct_chats(DirectChatScope::Project(None), &bot)
            .await?;
        let listed: Vec<(&SessionId, &str)> = chats
            .iter()
            .map(|c| (&c.session_id, c.title.as_str()))
            .collect();
        assert_eq!(
            listed,
            vec![
                (&second.session_id, NEW_CHAT_TITLE),
                (&first.session_id, "Plan the release"),
            ]
        );
        assert_eq!(
            scheduler
                .latest_direct_chat(None, &bot)
                .await?
                .map(|r| r.session_id),
            Some(second.session_id.clone())
        );
        assert_eq!(
            scheduler
                .list_direct_chats(DirectChatScope::Project(None), &other_bot)
                .await?
                .len(),
            1
        );

        // Talking in the first chat again makes it the newest.
        tokio::time::sleep(Duration::from_millis(5)).await;
        scheduler
            .run_chat_turn(&first.session_id, "next".to_owned())
            .await?;
        assert_eq!(
            chat_ids(&scheduler, &bot).await?,
            vec![first.session_id.clone(), second.session_id.clone()]
        );
        // The blank second chat is still the one `/new` returns.
        let third = scheduler
            .start_new_direct_chat(None, bot.clone(), "Chat".to_owned())
            .await?;
        assert!(third.reused);
        assert_eq!(third.session_id, second.session_id);
        Ok(())
    }

    /// A finished chat takes no user message until it is resumed, is never the Bot's latest
    /// chat, and `/new` does not reuse it even when it is blank. Resuming makes it the newest
    /// chat. Only a direct chat can be finished.
    #[tokio::test]
    async fn a_finished_chat_takes_no_message_until_resumed() -> Result<()> {
        let dir = TempDir::new()?;
        let db = StorageDb::open_and_migrate(dir.path().join("state.db")).await?;
        let (scheduler, _exec) = new_chat_scheduler(&db);
        let bot = BotId::new("bot_a");
        let done = scheduler
            .start_new_direct_chat(None, bot.clone(), "Chat".to_owned())
            .await?
            .session_id;
        scheduler.run_chat_turn(&done, "hello".to_owned()).await?;
        tokio::time::sleep(Duration::from_millis(5)).await;
        let blank = scheduler
            .start_new_direct_chat(None, bot.clone(), "Chat".to_owned())
            .await?
            .session_id;

        tokio::time::sleep(Duration::from_millis(5)).await;
        scheduler.finish_direct_chat(&done).await?;
        scheduler.finish_direct_chat(&blank).await?;
        let chats = scheduler
            .list_direct_chats(DirectChatScope::Project(None), &bot)
            .await?;
        assert!(chats.iter().all(|c| c.finished_at_ms.is_some()));
        assert_eq!(scheduler.latest_direct_chat(None, &bot).await?, None);
        let err = scheduler
            .submit_chat_turn(&done, "more".to_owned())
            .await
            .err()
            .map(|e| e.to_string())
            .unwrap_or_default();
        assert!(err.contains("is finished"), "{err}");
        let fresh = scheduler
            .start_new_direct_chat(None, bot.clone(), "Chat".to_owned())
            .await?;
        assert!(!fresh.reused, "a finished blank chat is not reused");
        assert_ne!(fresh.session_id, blank);

        tokio::time::sleep(Duration::from_millis(5)).await;
        scheduler.resume_direct_chat(&done).await?;
        let chats = scheduler
            .list_direct_chats(DirectChatScope::Project(None), &bot)
            .await?;
        assert_eq!(chats[0].session_id, done);
        assert_eq!(chats[0].finished_at_ms, None);
        assert_eq!(
            scheduler
                .latest_direct_chat(None, &bot)
                .await?
                .map(|r| r.session_id),
            Some(done.clone())
        );
        let reply = scheduler.run_chat_turn(&done, "more".to_owned()).await?;
        assert_eq!(reply.output_text, "chat-reply: more");

        let group = scheduler
            .start_chat_session(
                None,
                Some(bot.clone()),
                Some("proj:none:workspace".to_owned()),
                "Group".to_owned(),
                None,
            )
            .await?;
        assert!(scheduler.finish_direct_chat(&group).await.is_err());
        assert!(scheduler
            .finish_direct_chat(&SessionId::new("sess_missing"))
            .await
            .is_err());
        Ok(())
    }

    /// An older chat can be reopened: a message sent to it runs there, with that chat's own
    /// session, and the newer chat is not touched.
    #[tokio::test]
    async fn an_older_chat_can_be_reopened_and_takes_new_messages() -> Result<()> {
        let dir = TempDir::new()?;
        let db = StorageDb::open_and_migrate(dir.path().join("state.db")).await?;
        let (scheduler, exec) = new_chat_scheduler(&db);
        let bot = BotId::new("bot_a");
        let old = scheduler
            .start_new_direct_chat(None, bot.clone(), "Chat".to_owned())
            .await?
            .session_id;
        scheduler.run_chat_turn(&old, "hello".to_owned()).await?;
        let new = scheduler
            .start_new_direct_chat(None, bot.clone(), "Chat".to_owned())
            .await?
            .session_id;
        scheduler.run_chat_turn(&new, "fresh".to_owned()).await?;

        let reply = scheduler
            .run_chat_turn(&old, "back again".to_owned())
            .await?;
        assert_eq!(reply.output_text, "chat-reply: back again");
        let last = exec
            .recorded_contexts
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .last()
            .map(|c| c.session_id.clone());
        assert_eq!(last, Some(old.clone()));
        let in_old: Vec<String> = events_with_role(&db, &old, "user")
            .await?
            .into_iter()
            .filter_map(|p| p["text"].as_str().map(ToOwned::to_owned))
            .collect();
        assert_eq!(in_old, vec!["hello".to_owned(), "back again".to_owned()]);
        assert_eq!(
            wait_for_replies(&db, &new, 1).await?,
            vec!["chat-reply: fresh"]
        );
        assert_eq!(events_with_role(&db, &new, "user").await?.len(), 1);
        Ok(())
    }

    /// A chat with a running turn cannot be finished; once the turn ends, it can.
    #[tokio::test]
    async fn a_working_chat_cannot_be_finished() -> Result<()> {
        let dir = TempDir::new()?;
        let db = StorageDb::open_and_migrate(dir.path().join("state.db")).await?;
        let (scheduler, exec) = new_chat_scheduler(&db);
        let bot = BotId::new("bot_a");
        let chat = scheduler
            .start_new_direct_chat(None, bot.clone(), "Chat".to_owned())
            .await?
            .session_id;
        let running = scheduler
            .submit_chat_turn(&chat, "hold_chat".to_owned())
            .await?;
        wait_for_running_turn(&scheduler).await;

        let err = scheduler
            .finish_direct_chat(&chat)
            .await
            .err()
            .map(|e| e.to_string())
            .unwrap_or_default();
        assert!(err.contains("still working or waiting"), "{err}");
        assert!(scheduler
            .list_direct_chats(DirectChatScope::Project(None), &bot)
            .await?
            .iter()
            .all(|c| c.finished_at_ms.is_none()));

        exec.task_release.notify_one();
        tokio::time::timeout(Duration::from_secs(2), running).await???;
        scheduler.finish_direct_chat(&chat).await?;
        Ok(())
    }

    /// `/new` while the current chat is working starts a new chat and leaves the old one as it
    /// is: its running turn is not cancelled and finishes in the old chat.
    #[tokio::test]
    async fn new_chat_keeps_the_old_chat_and_its_running_turn() -> Result<()> {
        let dir = TempDir::new()?;
        let db = StorageDb::open_and_migrate(dir.path().join("state.db")).await?;
        let (scheduler, exec) = new_chat_scheduler(&db);
        let bot = BotId::new("bot_a");
        let old = scheduler
            .start_new_direct_chat(None, bot.clone(), "Chat".to_owned())
            .await?
            .session_id;
        let running = scheduler
            .submit_chat_turn(&old, "hold_chat".to_owned())
            .await?;
        wait_for_running_turn(&scheduler).await;

        let new = scheduler
            .start_new_direct_chat(None, bot.clone(), "Chat".to_owned())
            .await?;
        assert!(!new.reused, "a working chat is not blank");
        assert_ne!(new.session_id, old);
        let reply = scheduler
            .run_chat_turn(&new.session_id, "next".to_owned())
            .await?;
        assert_eq!(reply.output_text, "chat-reply: next");

        exec.task_release.notify_one();
        let outcome = tokio::time::timeout(Duration::from_secs(2), running).await??;
        assert_eq!(outcome?.output_text, "chat-reply: hold_chat");
        assert_eq!(session_state(&db, &old).await?, SessionState::Completed);
        assert_eq!(wait_for_replies(&db, &old, 1).await?.len(), 1);
        let ids = chat_ids(&scheduler, &bot).await?;
        assert_eq!(ids.len(), 2);
        assert!(ids.contains(&old) && ids.contains(&new.session_id));
        Ok(())
    }

    /// Two `/new` at once are serialized: one creates the chat, the other finds it blank and
    /// returns it.
    #[tokio::test]
    async fn two_new_chats_at_once_create_one_chat() -> Result<()> {
        let dir = TempDir::new()?;
        let db = StorageDb::open_and_migrate(dir.path().join("state.db")).await?;
        let (scheduler, _exec) = new_chat_scheduler(&db);
        let bot = BotId::new("bot_a");
        let old = scheduler
            .start_new_direct_chat(None, bot.clone(), "Chat".to_owned())
            .await?
            .session_id;
        scheduler.run_chat_turn(&old, "hello".to_owned()).await?;

        let (a, b) = tokio::join!(
            scheduler.start_new_direct_chat(None, bot.clone(), "Chat".to_owned()),
            scheduler.start_new_direct_chat(None, bot.clone(), "Chat".to_owned()),
        );
        let (a, b) = (a?, b?);
        assert_eq!(a.session_id, b.session_id);
        assert_eq!(a.reused as u8 + b.reused as u8, 1, "{a:?} {b:?}");
        assert_eq!(chat_ids(&scheduler, &bot).await?.len(), 2);
        Ok(())
    }

    /// A task's callback goes to the chat that started it, also when the user has started and
    /// used another chat of the Bot since: the other chat gets nothing.
    #[tokio::test]
    async fn task_callbacks_go_to_the_chat_that_spawned_the_task() -> Result<()> {
        let dir = TempDir::new()?;
        let db = StorageDb::open_and_migrate(dir.path().join("state.db")).await?;
        let (scheduler, exec) = new_chat_scheduler(&db);
        let mut callbacks = scheduler.subscribe_task_callbacks();
        let bot = BotId::new("bot_a");
        let origin = scheduler
            .start_new_direct_chat(None, bot.clone(), "Chat".to_owned())
            .await?
            .session_id;
        scheduler.run_chat_turn(&origin, "hello".to_owned()).await?;
        let task = scheduler
            .spawn_task_from_chat(
                &origin,
                "Slow".to_owned(),
                "hold no_edit".to_owned(),
                Vec::new(),
                false,
                None,
            )
            .await?;
        let other = scheduler
            .start_new_direct_chat(None, bot.clone(), "Chat".to_owned())
            .await?
            .session_id;
        assert_ne!(other, origin);
        scheduler
            .run_chat_turn(&other, "elsewhere".to_owned())
            .await?;

        exec.task_release.notify_one();
        let (to, callback) =
            tokio::time::timeout(Duration::from_secs(5), callbacks.recv()).await??;
        assert_eq!(callback.task_session_id, task);
        assert_eq!(
            to, origin,
            "the callback goes to the chat that spawned the task"
        );

        let replies = wait_for_replies(&db, &origin, 2).await?;
        assert!(
            replies[1].contains("[Task callback]") && replies[1].contains(task.as_str()),
            "{replies:?}"
        );
        assert!(!replies[1].contains("earlier session"), "{replies:?}");
        assert_eq!(
            events_with_role(&db, &origin, TASK_CALLBACK_EVENT_ROLE)
                .await?
                .len(),
            1
        );
        assert!(events_with_role(&db, &other, TASK_CALLBACK_EVENT_ROLE)
            .await?
            .is_empty());
        assert_eq!(wait_for_replies(&db, &other, 1).await?.len(), 1);
        Ok(())
    }

    /// The coordinator gives a task to another Bot: the task runs as that Bot, and its callback
    /// comes back to the coordinator's chat, naming the Bot.
    #[tokio::test]
    async fn a_delegated_task_runs_as_the_other_bot_and_reports_to_the_coordinator() -> Result<()> {
        let dir = TempDir::new()?;
        let db = StorageDb::open_and_migrate(dir.path().join("state.db")).await?;
        let (scheduler, exec) = new_chat_scheduler(&db);
        let mut callbacks = scheduler.subscribe_task_callbacks();
        let coordinator = BotId::new("bot_crewmate");
        let worker = BotId::new("bot_docs");
        let origin = scheduler
            .start_new_direct_chat(None, coordinator.clone(), "Chat".to_owned())
            .await?
            .session_id;
        scheduler.run_chat_turn(&origin, "hello".to_owned()).await?;
        let delegate = |bot: &BotId| {
            scheduler.delegate_task_from_chat(
                &origin,
                None,
                bot.clone(),
                "Write docs".to_owned(),
                "hold no_edit".to_owned(),
                false,
            )
        };

        let unknown = delegate(&worker)
            .await
            .expect_err("bot_docs is not registered");
        assert!(unknown.to_string().contains("not ready"), "{unknown}");
        let manifest = BotManifest {
            id: None,
            name: "Docs".to_owned(),
            role: None,
            harness: "claude".to_owned(),
            max_concurrent_sessions: 1,
            triggers: Vec::new(),
            allowed_secrets: Vec::new(),
            cli_mode: None,
            model: None,
            effort: None,
            coordinator: false,
        };
        scheduler.register_bot(None, worker.clone(), manifest.clone(), None);
        scheduler.register_bot(None, coordinator.clone(), manifest, None);
        let own = delegate(&coordinator).await.expect_err("own Bot");
        assert!(own.to_string().contains("spawn_task"), "{own}");

        let task = delegate(&worker).await?;
        let record = db
            .sessions()
            .get_session(&task)
            .await?
            .ok_or_else(|| anyhow::anyhow!("missing task"))?;
        assert_eq!(record.bot_id.as_ref(), Some(&worker));
        assert_eq!(record.kind, SessionKind::Task);
        assert_eq!(record.origin_session_id.as_ref(), Some(&origin));

        exec.task_release.notify_one();
        let (to, callback) =
            tokio::time::timeout(Duration::from_secs(5), callbacks.recv()).await??;
        assert_eq!(to, origin);
        assert_eq!(callback.delegated_to.as_ref(), Some(&worker));
        let replies = wait_for_replies(&db, &origin, 2).await?;
        assert!(replies[1].contains("that you gave to @docs"), "{replies:?}");
        Ok(())
    }

    /// A self-update notice goes to the chat it names, not to the Bot's newest chat.
    #[tokio::test]
    async fn a_notice_turn_goes_to_the_chat_it_names() -> Result<()> {
        let dir = TempDir::new()?;
        let db = StorageDb::open_and_migrate(dir.path().join("state.db")).await?;
        let (scheduler, _exec) = new_chat_scheduler(&db);
        let bot = BotId::new("bot_a");
        let asked = scheduler
            .start_new_direct_chat(None, bot.clone(), "Chat".to_owned())
            .await?
            .session_id;
        scheduler.run_chat_turn(&asked, "update".to_owned()).await?;
        let newer = scheduler
            .start_new_direct_chat(None, bot, "Chat".to_owned())
            .await?
            .session_id;

        let delivered = scheduler
            .deliver_notice_turn(
                &asked,
                ChatTurnOrigin::SelfUpdate {
                    request_id: "sup_1".to_owned(),
                },
                "[Self-update] live".to_owned(),
            )
            .await?;
        assert!(delivered);
        let replies = wait_for_replies(&db, &asked, 2).await?;
        assert_eq!(replies[1], "chat-reply: [Self-update] live");
        assert!(wait_for_replies(&db, &newer, 0).await?.is_empty());
        Ok(())
    }

    /// A session that `/new` creates after a restart is new: its first turn gets no restart
    /// notice.
    #[tokio::test]
    async fn a_session_from_new_after_a_restart_gets_no_restart_notice() -> Result<()> {
        let dir = TempDir::new()?;
        let db = StorageDb::open_and_migrate(dir.path().join("state.db")).await?;
        let (first, _) = new_chat_scheduler(&db);
        let bot = BotId::new("bot_a");
        let old = first
            .start_new_direct_chat(None, bot.clone(), "Chat".to_owned())
            .await?
            .session_id;
        first.run_chat_turn(&old, "hello".to_owned()).await?;
        tokio::time::sleep(Duration::from_millis(5)).await;

        let (second, exec) = new_chat_scheduler(&db);
        second
            .restart_notices()
            .begin_boot(crate::restart_notice::BootInfo {
                booted_at_ms: now_ms_i64(),
                build_id: None,
                previous_build_id: None,
                reason: crate::restart_notice::RestartReason::SelfUpdateActive {
                    request_id: "sup_test".to_owned(),
                },
            });
        second.recover_interrupted_sessions().await?;
        tokio::time::sleep(Duration::from_millis(5)).await;
        let new = second
            .start_new_direct_chat(None, bot, "Chat".to_owned())
            .await?;
        assert!(!new.reused);
        assert_ne!(new.session_id, old);
        let reply = second
            .run_chat_turn(&new.session_id, "fresh".to_owned())
            .await?;
        assert_eq!(reply.output_text, "chat-reply: fresh");
        let inputs: Vec<String> = exec
            .recorded_contexts
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .iter()
            .map(|c| c.input_prompt.clone())
            .collect();
        assert_eq!(inputs, vec!["fresh".to_owned()]);

        // The older chat, reopened, gets the restart notice in front of its next turn.
        second.run_chat_turn(&old, "back".to_owned()).await?;
        let last = exec
            .recorded_contexts
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .last()
            .map(|c| (c.session_id.clone(), c.input_prompt.clone()));
        let (session, input) = last.ok_or_else(|| anyhow::anyhow!("no turn ran"))?;
        assert_eq!(session, old);
        assert!(
            input.contains(crate::restart_notice::RESTART_NOTICE_MARKER) && input.ends_with("back"),
            "{input}"
        );
        Ok(())
    }
}
