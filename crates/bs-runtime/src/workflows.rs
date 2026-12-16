//! Deterministic workflow runs (`T5.3`, `FR-U8`) in the production runtime.
//!
//! A workflow run is a `task` or `automation` session whose task seed names a `workflow_id`.
//! The session goes through the normal [`SessionScheduler`] Bot lane (concurrency cap, cancel,
//! steer, callbacks). [`WorkflowSessionExecutor`] wraps the harness executor: a session with a
//! `workflow_id` runs the [`WorkflowEngine`] instead of one harness turn.
//!
//! - `agent_prompt` steps run as harness turns of the same session through the production
//!   executor (Bot checks, sandbox, security layer, MCP token, streamed World Graph output).
//! - `exec` steps run inside the node's OS sandbox with the Bot's deny list and no network.
//! - Every step is checkpointed in the workflow journal (`workflow_runs` / `workflow_steps`).
//!   After a restart the scheduler requeues the session and the run resumes from the last
//!   completed step. The executor holds the run lease while it runs, so two processes never
//!   run one workflow at once; a step that started but did not finish is re-run only when it
//!   is idempotent, otherwise the run waits for the user (see `WorkflowStepSpec`).
//! - Progress is shown in the World Graph as `WorldSession::dag_steps` plus `FlowEdge`s.
//!
//! [`start_workflow_run`] is the one entry point that starts a run (desktop, headless, the
//! `workflow.run` MCP tool, and later triggers).

use crate::config::{binary_readable_paths, dedup_paths, denied_paths_for_bot, find_executable};
use crate::executor::{
    load_bot, resolve_workspace_root, turn_scrubber, Blocked, HarnessSessionExecutor,
};
use crate::runtime::RuntimeShared;
use bs_core::{
    BackgroundSessionRequest, BoxFuture, CancellationToken, CoreError, SessionEventSink,
    SessionExecutor, SessionScheduler, SessionTurnContext, SessionTurnResult, WorldHub,
};
use bs_harnesses::{
    AgentRunner, HarnessError, HarnessEvent, SecretScrubberAdapter, TurnOutcome, TurnRequest,
};
use bs_mcp::McpSessionPrincipal;
use bs_plugins::{
    find_workflow_in_dirs, scan_workflows_in_dirs, PluginError, WorkflowEngine, WorkflowEvent,
    WorkflowExecContext, WorkflowRunOutcome, WorkflowRunState, WorkflowRunStatus,
    WorkflowScanReport, WorkflowSpec, WorkflowStepSpec,
};
use bs_proto::{
    BotId, DagStepStatus, DagStepView, FlowEdge, FlowKind, NodeId, PolicyAction, PolicyDecision,
    PolicyGate, ProjectId, SessionId, SessionKind, TriggerProvenance, WorkflowRunId,
};
use bs_sandbox::{SandboxError, SandboxRunner, SandboxSpec, SandboxedChild, TextScrubber};
use bs_storage::{StorageDb, WorkflowRunRecord};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use tokio::sync::mpsc;

/// Catalog that lists workflows (`catalog_id`).
pub const WORKFLOWS_CATALOG_ID: &str = "workflows";

/// `harness_or_bot` value meaning "the session Bot's own harness" (the engine's default).
const BOT_HARNESS: &str = "";

/// Why a workflow run could not be started.
#[derive(Debug, thiserror::Error)]
pub enum WorkflowRunError {
    /// The workflow is missing, invalid, or its journal could not be written.
    #[error(transparent)]
    Workflow(#[from] PluginError),
    /// The inputs do not match the workflow's `inputs`.
    #[error("invalid workflow inputs: {0}")]
    Inputs(String),
    /// The request itself is invalid (for example a `chat` session kind).
    #[error("{0}")]
    Invalid(String),
    /// The scheduler refused the session (policy, unknown Bot, worktree).
    #[error(transparent)]
    Core(#[from] CoreError),
    #[error(transparent)]
    Storage(#[from] bs_storage::StorageError),
}

/// A request to start one workflow run.
#[derive(Debug, Clone)]
pub struct WorkflowRunRequest {
    pub workflow_id: String,
    pub project_id: Option<ProjectId>,
    pub bot_id: Option<BotId>,
    /// `Task` (default) or `Automation`.
    pub kind: SessionKind,
    /// JSON object matched against the workflow's `inputs` (`{}` when there are none).
    pub inputs: serde_json::Value,
    pub isolate_worktree: bool,
    /// Session title; defaults to `Workflow: <name>`.
    pub title: Option<String>,
    /// Chat session that receives the task callback when the run ends.
    pub origin_session_id: Option<SessionId>,
    pub trigger_provenance: Option<TriggerProvenance>,
}

impl WorkflowRunRequest {
    /// A user-started `task` run of `workflow_id` without inputs.
    pub fn new(workflow_id: impl Into<String>) -> Self {
        Self {
            workflow_id: workflow_id.into(),
            project_id: None,
            bot_id: None,
            kind: SessionKind::Task,
            inputs: serde_json::json!({}),
            isolate_worktree: false,
            title: None,
            origin_session_id: None,
            trigger_provenance: Some(TriggerProvenance::UserInteractive),
        }
    }
}

/// A started workflow run.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct StartedWorkflowRun {
    pub session_id: SessionId,
    pub run_id: WorkflowRunId,
    pub workflow_id: String,
    pub title: String,
}

/// Global workflow definitions: `~/.bot-swarm/workflows`.
pub fn global_workflows_dir(bot_swarm_home: &Path) -> PathBuf {
    bot_swarm_home.join("workflows")
}

/// Workflow definitions of a Project: `<project config root>/workflows` (the config root is
/// `<repo>/.bot-swarm` or `~/.bot-swarm/projects/<id>`).
pub fn project_workflows_dir(project_anchor_path: &Path) -> PathBuf {
    project_anchor_path.join("workflows")
}

/// Directories searched for workflow definitions, Project first (it wins on duplicate ids),
/// then global.
pub async fn workflow_search_dirs(
    db: &StorageDb,
    bot_swarm_home: &Path,
    project_id: Option<&ProjectId>,
) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(dir) = project_dir(db, project_id).await {
        dirs.push(dir);
    }
    dirs.push(global_workflows_dir(bot_swarm_home));
    dirs
}

async fn project_dir(db: &StorageDb, project_id: Option<&ProjectId>) -> Option<PathBuf> {
    let project_id = project_id?;
    let project = db.projects().get_project(project_id).await.ok()??;
    (!project.anchor_path.trim().is_empty())
        .then(|| project_workflows_dir(Path::new(&project.anchor_path)))
}

/// Every valid workflow (plus per-file load errors) visible to `project_id`.
pub async fn scan_workflows(
    db: &StorageDb,
    bot_swarm_home: &Path,
    project_id: Option<&ProjectId>,
) -> WorkflowScanReport {
    let dirs = workflow_search_dirs(db, bot_swarm_home, project_id).await;
    tokio::task::spawn_blocking(move || scan_workflows_in_dirs(&dirs))
        .await
        .unwrap_or_default()
}

/// Finds workflow `workflow_id` visible to `project_id`.
pub async fn find_workflow(
    db: &StorageDb,
    bot_swarm_home: &Path,
    project_id: Option<&ProjectId>,
    workflow_id: &str,
) -> Result<WorkflowSpec, PluginError> {
    let dirs = workflow_search_dirs(db, bot_swarm_home, project_id).await;
    let id = workflow_id.to_owned();
    tokio::task::spawn_blocking(move || find_workflow_in_dirs(&dirs, &id))
        .await
        .map_err(|e| PluginError::WorkflowSchema(format!("workflow lookup failed: {e}")))?
}

/// Checks `inputs` against the workflow's declared inputs and fills in defaults.
fn resolve_inputs(
    spec: &WorkflowSpec,
    inputs: serde_json::Value,
) -> Result<serde_json::Value, WorkflowRunError> {
    let mut map = match inputs {
        serde_json::Value::Null => serde_json::Map::new(),
        serde_json::Value::Object(map) => map,
        other => {
            return Err(WorkflowRunError::Inputs(format!(
                "inputs must be a JSON object, got `{other}`"
            )))
        }
    };
    for field in &spec.inputs {
        let present = map.get(&field.name).is_some_and(|v| !v.is_null());
        if present {
            continue;
        }
        if let Some(default) = &field.default {
            map.insert(field.name.clone(), default.clone());
        } else if field.required {
            return Err(WorkflowRunError::Inputs(format!(
                "workflow `{}` needs input `{}`",
                spec.id, field.name
            )));
        }
    }
    Ok(serde_json::Value::Object(map))
}

/// Starts a workflow run: validates the workflow and inputs, writes the run journal, and
/// queues its session on the Bot's background lane. The run starts when the lane has room.
pub async fn start_workflow_run(
    scheduler: &SessionScheduler,
    db: &StorageDb,
    world_hub: &WorldHub,
    bot_swarm_home: &Path,
    req: WorkflowRunRequest,
) -> Result<StartedWorkflowRun, WorkflowRunError> {
    if !matches!(req.kind, SessionKind::Task | SessionKind::Automation) {
        return Err(WorkflowRunError::Invalid(format!(
            "a workflow runs in a `task` or `automation` session, not `{}`",
            req.kind
        )));
    }
    let spec = find_workflow(
        db,
        bot_swarm_home,
        req.project_id.as_ref(),
        &req.workflow_id,
    )
    .await?;
    let inputs = resolve_inputs(&spec, req.inputs)?;
    let title = req
        .title
        .filter(|t| !t.trim().is_empty())
        .unwrap_or_else(|| format!("Workflow: {}", spec.name));
    let prompt = inputs
        .get("prompt")
        .and_then(|v| v.as_str())
        .filter(|s| !s.trim().is_empty())
        .map(ToOwned::to_owned)
        .unwrap_or_else(|| format!("Run workflow `{}`", spec.id));

    // The journal row exists before the session can start, so the executor always finds the
    // inputs (and a restart before the first step still resumes this run).
    let engine = WorkflowEngine::new(db.workflows());
    let session_id = SessionId::new_ulid();
    let run_id = WorkflowRunId::new_ulid();
    let state = WorkflowRunState {
        eval: bs_plugins::WorkflowEvalContext {
            inputs,
            ..Default::default()
        },
        ..Default::default()
    };
    engine
        .journal()
        .init_run(&run_id, &session_id, &spec.id, &state)
        .await?;

    let started = scheduler
        .start_background_session_with_id(
            session_id.clone(),
            req.origin_session_id.clone(),
            BackgroundSessionRequest {
                project_id: req.project_id,
                bot_id: req.bot_id.clone(),
                kind: req.kind,
                title: title.clone(),
                prompt,
                distilled_brief: None,
                context_refs: Vec::new(),
                workflow_id: Some(spec.id.clone()),
                isolate_worktree: req.isolate_worktree,
                trigger_provenance: req.trigger_provenance,
            },
        )
        .await;
    if let Err(err) = started {
        let mut failed = state;
        failed.last_error = Some(format!("session did not start: {err}"));
        let _ = engine.journal().fail_unclaimed_run(&run_id, &failed).await;
        return Err(err.into());
    }

    world_hub.update_session_dag(
        &session_id,
        spec.to_dag_steps(&Default::default()),
        Some(0.0),
    );
    world_hub.emit_flow(FlowEdge {
        id: format!("flow_{}", ulid::Ulid::new().to_string().to_lowercase()),
        timestamp_ms: chrono::Utc::now().timestamp_millis().max(0) as u64,
        from_id: req
            .origin_session_id
            .map(|s| s.to_string())
            .or_else(|| req.bot_id.map(|b| b.into_inner()))
            .unwrap_or_else(|| world_hub.local_node_id().to_string()),
        to_id: session_id.to_string(),
        kind: FlowKind::TaskSpawned,
        summary: title.clone(),
    });

    Ok(StartedWorkflowRun {
        session_id,
        run_id,
        workflow_id: spec.id,
        title,
    })
}

/// Records the answer to a paused `human_approval` step and puts the session back on its Bot
/// lane. The run continues after the step (approved) or ends as failed (denied).
pub async fn resolve_workflow_approval(
    scheduler: &SessionScheduler,
    db: &StorageDb,
    session_id: &SessionId,
    step_id: &str,
    approved: bool,
) -> Result<WorkflowRunId, WorkflowRunError> {
    // Claim the resume first: a second answer (double click, another device) is refused before
    // it can overwrite the recorded decision (review-3 R23).
    let claim = scheduler.claim_waiting_session(session_id).await?;
    let run = latest_run(db, session_id).await?.ok_or_else(|| {
        WorkflowRunError::Invalid(format!("session `{session_id}` has no workflow run"))
    })?;
    if WorkflowRunStatus::from_db_str(&run.status) != WorkflowRunStatus::WaitingInput
        || run.current_step_id.as_deref() != Some(step_id)
    {
        return Err(WorkflowRunError::Invalid(format!(
            "workflow run `{}` is not waiting for approval at step `{step_id}`",
            run.run_id
        )));
    }
    WorkflowEngine::new(db.workflows())
        .approve_human_step(&run.run_id, step_id, approved)
        .await?;
    scheduler.resume_claimed_session(claim).await?;
    Ok(run.run_id)
}

/// A workflow step that waits for the user's approval.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct WorkflowApprovalItem {
    pub session_id: SessionId,
    pub run_id: String,
    pub workflow_id: String,
    pub step_id: String,
    /// The step's question, from the workflow file.
    pub prompt: String,
    /// Title of the session, when it is known.
    pub session_title: Option<String>,
    pub bot_id: Option<BotId>,
    pub project_id: Option<ProjectId>,
    /// When the run paused (ms since the epoch).
    pub waiting_since_ms: i64,
}

/// Every workflow step that waits for approval, newest first. Only the latest run of each
/// session counts.
pub async fn list_waiting_approvals(
    db: &StorageDb,
) -> Result<Vec<WorkflowApprovalItem>, bs_storage::StorageError> {
    let runs = db
        .workflows()
        .list_workflow_runs_by_status(WorkflowRunStatus::WaitingInput.as_str())
        .await?;
    let mut items = Vec::new();
    for run in runs {
        let Some(step_id) = run.current_step_id.clone() else {
            continue;
        };
        if latest_run(db, &run.session_id)
            .await?
            .is_some_and(|latest| latest.run_id != run.run_id)
        {
            continue;
        }
        let prompt = run
            .state
            .pointer(&format!("/eval/steps/{step_id}/output/prompt"))
            .and_then(|p| p.as_str())
            .unwrap_or("Approval needed")
            .to_owned();
        let session = db.sessions().get_session(&run.session_id).await?;
        items.push(WorkflowApprovalItem {
            session_id: run.session_id.clone(),
            run_id: run.run_id.as_str().to_owned(),
            workflow_id: run.workflow_id.clone(),
            step_id,
            prompt,
            session_title: session.as_ref().map(|s| s.title.clone()),
            bot_id: session.as_ref().and_then(|s| s.bot_id.clone()),
            project_id: session.as_ref().and_then(|s| s.project_id.clone()),
            waiting_since_ms: run.updated_at_ms,
        });
    }
    Ok(items)
}

/// The newest workflow run bound to `session_id`.
async fn latest_run(
    db: &StorageDb,
    session_id: &SessionId,
) -> Result<Option<WorkflowRunRecord>, bs_storage::StorageError> {
    let mut runs = db
        .workflows()
        .list_workflow_runs_for_session(session_id)
        .await?;
    // Run ids are ULIDs: the largest one is the newest run.
    runs.sort_by(|a, b| a.run_id.as_str().cmp(b.run_id.as_str()));
    Ok(runs.pop())
}

/// The production [`SessionExecutor`]: workflow sessions run the [`WorkflowEngine`], every other
/// session runs one harness turn.
pub struct WorkflowSessionExecutor {
    shared: Arc<RuntimeShared>,
    harness: Arc<HarnessSessionExecutor>,
    engine: WorkflowEngine,
}

impl WorkflowSessionExecutor {
    pub(crate) fn new(shared: Arc<RuntimeShared>, harness: Arc<HarnessSessionExecutor>) -> Self {
        let engine = WorkflowEngine::new(shared.db.workflows());
        Self {
            shared,
            harness,
            engine,
        }
    }
}

impl SessionExecutor for WorkflowSessionExecutor {
    fn execute_turn(
        &self,
        ctx: SessionTurnContext,
        cancel: CancellationToken,
    ) -> BoxFuture<'_, bs_core::Result<SessionTurnResult>> {
        match ctx.workflow_id.clone() {
            None => self.harness.execute_turn(ctx, cancel),
            Some(workflow_id) => Box::pin(self.run_workflow_session(workflow_id, ctx, cancel)),
        }
    }
}

impl WorkflowSessionExecutor {
    async fn run_workflow_session(
        &self,
        workflow_id: String,
        ctx: SessionTurnContext,
        cancel: CancellationToken,
    ) -> bs_core::Result<SessionTurnResult> {
        if cancel.is_cancelled() {
            return Err(CoreError::Cancelled);
        }
        match self.prepare(&workflow_id, ctx, &cancel).await {
            Ok(prepared) => self.drive(prepared, &cancel).await,
            Err(Prepared::Done(result)) => Ok(result),
            Err(Prepared::Blocked(reason)) => Ok(SessionTurnResult::failed(format!(
                "Workflow `{workflow_id}` cannot run: {reason}"
            ))),
        }
    }

    /// Resolves the workflow, its run, the workspace, and the step runners.
    async fn prepare(
        &self,
        workflow_id: &str,
        mut ctx: SessionTurnContext,
        cancel: &CancellationToken,
    ) -> Result<PreparedRun, Prepared> {
        let shared = &self.shared;
        let bot = match &ctx.bot_id {
            Some(bot_id) => Some(
                load_bot(shared, ctx.project_id.as_ref(), bot_id)
                    .await
                    .map_err(|Blocked(reason)| Prepared::Blocked(reason))?,
            ),
            None => None,
        };
        let spec = find_workflow(
            &shared.db,
            &shared.config.bot_swarm_home,
            ctx.project_id.as_ref(),
            workflow_id,
        )
        .await
        .map_err(|e| Prepared::Blocked(e.to_string()))?;

        let run_id = match latest_run(&shared.db, &ctx.session_id)
            .await
            .map_err(|e| Prepared::Blocked(format!("could not read the workflow journal: {e}")))?
        {
            Some(run) if run.workflow_id == spec.id => {
                match WorkflowRunStatus::from_db_str(&run.status) {
                    WorkflowRunStatus::Completed => {
                        let state: WorkflowRunState =
                            serde_json::from_value(run.state).unwrap_or_default();
                        return Err(Prepared::Done(SessionTurnResult::completed(
                            completion_text(&spec, &state),
                        )));
                    }
                    WorkflowRunStatus::Failed => {
                        let state: WorkflowRunState =
                            serde_json::from_value(run.state).unwrap_or_default();
                        return Err(Prepared::Done(SessionTurnResult::failed(format!(
                            "Workflow `{}` failed: {}",
                            spec.name,
                            state.last_error.as_deref().unwrap_or("unknown error")
                        ))));
                    }
                    WorkflowRunStatus::Running | WorkflowRunStatus::WaitingInput => run.run_id,
                }
            }
            _ => {
                // Started without `start_workflow_run` (for example `session.spawn_task` with a
                // `workflow_id`): the seed prompt becomes the inputs.
                let inputs = inputs_from_prompt(&ctx.input_prompt);
                let inputs =
                    resolve_inputs(&spec, inputs).map_err(|e| Prepared::Blocked(e.to_string()))?;
                let run_id = WorkflowRunId::new_ulid();
                let state = WorkflowRunState {
                    eval: bs_plugins::WorkflowEvalContext {
                        inputs,
                        ..Default::default()
                    },
                    ..Default::default()
                };
                self.engine
                    .journal()
                    .init_run(&run_id, &ctx.session_id, &spec.id, &state)
                    .await
                    .map_err(|e| Prepared::Blocked(e.to_string()))?;
                run_id
            }
        };

        let bot_workspace = bot
            .as_ref()
            .map(|b| PathBuf::from(&b.workspace_path))
            .filter(|p| p.is_dir());
        let workspace_root = resolve_workspace_root(shared, &ctx, bot_workspace.as_deref())
            .await
            .map_err(|Blocked(reason)| Prepared::Blocked(reason))?;
        let provenance = shared
            .db
            .sessions()
            .get_session(&ctx.session_id)
            .await
            .ok()
            .flatten()
            .and_then(|s| s.trigger_provenance)
            .unwrap_or(TriggerProvenance::UserInteractive);
        let principal = McpSessionPrincipal {
            node_id: ctx.node_id.clone(),
            project_id: ctx.project_id.clone(),
            bot_id: ctx.bot_id.clone(),
            session_id: ctx.session_id.clone(),
            session_kind: ctx.kind,
            trigger_provenance: provenance,
            subagent_id: None,
            coordinator: false,
        };

        // Exec steps' output is scrubbed: refuse the run if a stored secret could not be read.
        turn_scrubber(shared).map_err(|Blocked(reason)| Prepared::Blocked(reason))?;
        let sandbox = step_sandbox(
            shared,
            &principal,
            bot_workspace.as_deref(),
            &workspace_root,
            cancel.clone(),
        )
        .await
        .map_err(Prepared::Blocked)?;

        // Live steering goes to the agent step that is running.
        let steer_target: Arc<Mutex<Option<mpsc::UnboundedSender<String>>>> = Arc::default();
        let steer_forwarder = {
            let (_closed_tx, closed_rx) = mpsc::unbounded_channel();
            let mut steer_rx = std::mem::replace(&mut ctx.steer_rx, closed_rx);
            let target = Arc::clone(&steer_target);
            let events = ctx.events.clone();
            tokio::spawn(async move {
                while let Some(instruction) = steer_rx.recv().await {
                    let sender = target.lock().unwrap_or_else(|p| p.into_inner()).clone();
                    match sender {
                        Some(tx) if tx.send(instruction.clone()).is_ok() => {}
                        _ => events.assistant_text(&format!(
                            "↪ Steering ignored: no agent step is running (`{instruction}`)"
                        )),
                    }
                }
            })
        };

        let step_runner = Arc::new(StepTurnRunner {
            harness: Arc::clone(&self.harness),
            template: StepTemplate::from_ctx(&ctx),
            cancel: cancel.clone(),
            steer_target,
        });

        Ok(PreparedRun {
            spec,
            run_id,
            events: ctx.events.clone(),
            session_id: ctx.session_id.clone(),
            principal,
            workspace_root,
            sandbox,
            step_runner,
            steer_forwarder,
        })
    }

    async fn drive(
        &self,
        prepared: PreparedRun,
        cancel: &CancellationToken,
    ) -> bs_core::Result<SessionTurnResult> {
        let PreparedRun {
            spec,
            run_id,
            events,
            session_id,
            principal,
            workspace_root,
            sandbox,
            step_runner,
            steer_forwarder,
        } = prepared;

        let (events_tx, events_rx) = mpsc::channel::<WorkflowEvent>(64);
        let forwarder = tokio::spawn(forward_workflow_events(
            Arc::clone(&self.shared.world_hub),
            events.clone(),
            events_rx,
        ));

        let harness_cancel = CancellationToken::new();
        let bridge = {
            let cancel = cancel.clone();
            let harness_cancel = harness_cancel.clone();
            tokio::spawn(async move {
                cancel.cancelled().await;
                harness_cancel.cancel();
            })
        };

        let exec_ctx = WorkflowExecContext {
            principal,
            workspace_root,
            sandbox_runner: sandbox,
            agent_runner: step_runner as Arc<dyn AgentRunner>,
            scrubber: Arc::new(SecretScrubberAdapter((self.shared.scrubber)()))
                as Arc<dyn TextScrubber>,
            default_harness: BOT_HARNESS.to_owned(),
            events_tx: Some(events_tx),
            cancel: harness_cancel,
        };

        let lease_ttl = *self
            .shared
            .workflow_lease_ttl
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let outcome = self
            .engine
            .clone()
            .with_lease_ttl(lease_ttl)
            .resume_workflow_run(&spec, &run_id, &exec_ctx)
            .await;
        drop(exec_ctx);
        // Every DAG update reaches the World Graph before the scheduler reports the end.
        let _ = forwarder.await;
        bridge.abort();
        steer_forwarder.abort();

        match outcome {
            Ok(outcome) => Ok(self.finish(&spec, &session_id, outcome)),
            Err(_) if cancel.is_cancelled() => Err(CoreError::Cancelled),
            Err(err) => Ok(SessionTurnResult::failed(format!(
                "Workflow `{}` failed: {err}",
                spec.name
            ))),
        }
    }

    fn finish(
        &self,
        spec: &WorkflowSpec,
        session_id: &SessionId,
        outcome: WorkflowRunOutcome,
    ) -> SessionTurnResult {
        match outcome.status {
            WorkflowRunStatus::Completed => {
                // Branches and steps that did not run are shown as skipped.
                let dag_steps: Vec<DagStepView> = outcome
                    .dag_steps
                    .into_iter()
                    .map(|mut step| {
                        if step.status == DagStepStatus::Pending {
                            step.status = DagStepStatus::Skipped;
                        }
                        step
                    })
                    .collect();
                self.shared
                    .world_hub
                    .update_session_dag(session_id, dag_steps, Some(1.0));
                SessionTurnResult::completed(completion_text(spec, &outcome.state))
            }
            WorkflowRunStatus::WaitingInput => {
                let step = outcome.paused_at_step.unwrap_or_default();
                let prompt = outcome
                    .state
                    .eval
                    .steps
                    .get(&step)
                    .and_then(|s| s.output.get("prompt"))
                    .and_then(|p| p.as_str())
                    .unwrap_or("Approval needed")
                    .to_owned();
                SessionTurnResult::waiting_input(format!(
                    "Workflow `{}` waits for approval at step `{step}`: {prompt}",
                    spec.name
                ))
            }
            WorkflowRunStatus::Failed | WorkflowRunStatus::Running => {
                SessionTurnResult::failed(format!(
                    "Workflow `{}` failed: {}",
                    spec.name,
                    outcome
                        .state
                        .last_error
                        .as_deref()
                        .unwrap_or("the run stopped unexpectedly")
                ))
            }
        }
    }
}

/// Early end of [`WorkflowSessionExecutor::prepare`].
enum Prepared {
    /// The run already ended (a requeued session whose run finished before the restart).
    Done(SessionTurnResult),
    /// A user-visible reason the run cannot start.
    Blocked(String),
}

struct PreparedRun {
    spec: WorkflowSpec,
    run_id: WorkflowRunId,
    events: SessionEventSink,
    session_id: SessionId,
    principal: McpSessionPrincipal,
    workspace_root: PathBuf,
    sandbox: Arc<dyn SandboxRunner>,
    step_runner: Arc<StepTurnRunner>,
    steer_forwarder: tokio::task::JoinHandle<()>,
}

/// `{"…": …}` prompts are the inputs; any other prompt becomes `{"prompt": …}`.
fn inputs_from_prompt(prompt: &str) -> serde_json::Value {
    match serde_json::from_str::<serde_json::Value>(prompt.trim()) {
        Ok(value @ serde_json::Value::Object(_)) => value,
        _ => serde_json::json!({ "prompt": prompt }),
    }
}

/// Completion message: the last agent answer, or a step count.
fn completion_text(spec: &WorkflowSpec, state: &WorkflowRunState) -> String {
    let mut ordered = Vec::new();
    flatten_steps(&spec.steps, &mut ordered);
    let last_answer = ordered.iter().rev().find_map(|step| {
        if !matches!(step, WorkflowStepSpec::AgentPrompt { .. }) {
            return None;
        }
        let out = state.eval.steps.get(step.id())?;
        (out.status == DagStepStatus::Completed)
            .then(|| out.stdout.clone())
            .flatten()
            .filter(|s| !s.trim().is_empty())
    });
    let done = state
        .eval
        .steps
        .values()
        .filter(|s| s.status == DagStepStatus::Completed)
        .count();
    match last_answer {
        Some(answer) => answer,
        None => format!("Workflow `{}` completed ({done} step(s) ran).", spec.name),
    }
}

fn flatten_steps<'a>(steps: &'a [WorkflowStepSpec], out: &mut Vec<&'a WorkflowStepSpec>) {
    for step in steps {
        out.push(step);
        match step {
            WorkflowStepSpec::Condition {
                then_steps,
                else_steps,
                ..
            } => {
                flatten_steps(then_steps, out);
                flatten_steps(else_steps, out);
            }
            WorkflowStepSpec::Loop { body, .. } => flatten_steps(body, out),
            _ => {}
        }
    }
}

/// Share of finished steps (completed or skipped).
fn dag_progress(steps: &[DagStepView]) -> f32 {
    if steps.is_empty() {
        return 0.0;
    }
    let done = steps
        .iter()
        .filter(|s| matches!(s.status, DagStepStatus::Completed | DagStepStatus::Skipped))
        .count();
    done as f32 / steps.len() as f32
}

/// Moves engine events into the World Graph.
async fn forward_workflow_events(
    world_hub: Arc<WorldHub>,
    events: SessionEventSink,
    mut rx: mpsc::Receiver<WorkflowEvent>,
) {
    while let Some(event) = rx.recv().await {
        match event {
            WorkflowEvent::DagUpdated {
                session_id,
                dag_steps,
                ..
            } => {
                let progress = dag_progress(&dag_steps);
                world_hub.update_session_dag(&session_id, dag_steps, Some(progress));
            }
            WorkflowEvent::FlowEmitted(edge) => world_hub.emit_flow(edge),
            WorkflowEvent::HumanApprovalRequired {
                step_id, prompt, ..
            } => events.assistant_text(&format!(
                "⏸ Workflow paused at step `{step_id}` for your approval: {prompt}"
            )),
        }
    }
}

/// Session fields copied into every agent step turn.
struct StepTemplate {
    session_id: SessionId,
    node_id: NodeId,
    project_id: Option<ProjectId>,
    bot_id: Option<BotId>,
    kind: SessionKind,
    origin_session_id: Option<SessionId>,
    title: String,
    distilled_brief: Option<String>,
    context_refs: Vec<String>,
    system_context: String,
    worktree_path: Option<PathBuf>,
    worktree_branch: Option<String>,
    events: SessionEventSink,
}

impl StepTemplate {
    fn from_ctx(ctx: &SessionTurnContext) -> Self {
        Self {
            session_id: ctx.session_id.clone(),
            node_id: ctx.node_id.clone(),
            project_id: ctx.project_id.clone(),
            bot_id: ctx.bot_id.clone(),
            kind: ctx.kind,
            origin_session_id: ctx.origin_session_id.clone(),
            title: ctx.title.clone(),
            distilled_brief: ctx.distilled_brief.clone(),
            context_refs: ctx.context_refs.clone(),
            system_context: ctx.system_context.clone(),
            worktree_path: ctx.worktree_path.clone(),
            worktree_branch: ctx.worktree_branch.clone(),
            events: ctx.events.clone(),
        }
    }

    fn turn(
        &self,
        prompt: String,
        steer_rx: mpsc::UnboundedReceiver<String>,
    ) -> SessionTurnContext {
        SessionTurnContext {
            session_id: self.session_id.clone(),
            node_id: self.node_id.clone(),
            project_id: self.project_id.clone(),
            bot_id: self.bot_id.clone(),
            kind: self.kind,
            origin_session_id: self.origin_session_id.clone(),
            title: self.title.clone(),
            input_prompt: prompt,
            attachments: Vec::new(),
            distilled_brief: self.distilled_brief.clone(),
            context_refs: self.context_refs.clone(),
            // A step turn is a plain harness turn (never a nested workflow).
            workflow_id: None,
            system_context: self.system_context.clone(),
            worktree_path: self.worktree_path.clone(),
            worktree_branch: self.worktree_branch.clone(),
            steer_rx,
            events: self.events.clone(),
        }
    }
}

/// Runs workflow `agent_prompt` steps as harness turns of the workflow's session.
struct StepTurnRunner {
    harness: Arc<HarnessSessionExecutor>,
    template: StepTemplate,
    cancel: CancellationToken,
    steer_target: Arc<Mutex<Option<mpsc::UnboundedSender<String>>>>,
}

impl StepTurnRunner {
    /// `harness_or_bot`: empty or the session's Bot → the Bot's harness; a harness spec
    /// (`cli:claude`, `api:<provider>/<model>`) → that harness. Another Bot is refused
    /// (`FR-U2`: a workflow never runs as a different Bot).
    fn harness_override(&self, requested: &str) -> Result<Option<String>, HarnessError> {
        let requested = requested.trim();
        if requested.is_empty() {
            return Ok(None);
        }
        if requested.starts_with("bot_") {
            return match &self.template.bot_id {
                Some(bot) if bot.as_str() == requested => Ok(None),
                _ => Err(HarnessError::PolicyDenied(format!(
                    "workflow steps run as the session's Bot; step asks for `{requested}`"
                ))),
            };
        }
        Ok(Some(requested.to_owned()))
    }
}

impl AgentRunner for StepTurnRunner {
    fn run_turn<'a>(
        &'a self,
        req: TurnRequest,
        _events_tx: mpsc::Sender<HarnessEvent>,
        cancel: CancellationToken,
    ) -> bs_harnesses::BoxFuture<'a, bs_harnesses::Result<TurnOutcome>> {
        Box::pin(async move {
            if self.cancel.is_cancelled() || cancel.is_cancelled() {
                return Err(HarnessError::Cancelled);
            }
            let harness = self.harness_override(&req.harness)?;
            // The engine cancels the step's token on a step timeout, the run time budget, or a
            // lost run lease; that stops this turn as a session cancel does (review-3 P10).
            let turn_cancel = self.cancel.child_token();
            let bridge = {
                let turn_cancel = turn_cancel.clone();
                let cancel = cancel;
                tokio::spawn(async move {
                    cancel.cancelled().await;
                    turn_cancel.cancel();
                })
            };
            let (steer_tx, steer_rx) = mpsc::unbounded_channel();
            *self.steer_target.lock().unwrap_or_else(|p| p.into_inner()) = Some(steer_tx);
            let ctx = self.template.turn(req.prompt, steer_rx);
            let result = self
                .harness
                .execute_turn_with_harness(ctx, turn_cancel, harness)
                .await;
            bridge.abort();
            *self.steer_target.lock().unwrap_or_else(|p| p.into_inner()) = None;
            match result {
                Ok(turn) => match turn.final_state {
                    bs_proto::SessionState::Failed => {
                        Err(HarnessError::ToolExecution(turn.output_text))
                    }
                    _ => Ok(TurnOutcome {
                        final_message: turn.output_text,
                        external_session_id: None,
                        tool_calls_executed: 0,
                        cancelled: false,
                    }),
                },
                Err(CoreError::Cancelled) => Err(HarnessError::Cancelled),
                Err(err) => Err(HarnessError::ToolExecution(err.to_string())),
            }
        })
    }
}

/// Builds the sandbox for `exec` steps: the node's OS sandbox with the Bot's deny list, the
/// user's deny list, a per-session `TMPDIR`, and no network.
async fn step_sandbox(
    shared: &Arc<RuntimeShared>,
    principal: &McpSessionPrincipal,
    bot_workspace: Option<&Path>,
    workspace_root: &Path,
    cancel: CancellationToken,
) -> Result<Arc<dyn SandboxRunner>, String> {
    let config = &shared.config;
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
    // The user's deny list (read fresh every run) is merged the same way as for CLI turns.
    let mut scratch = TurnRequest::new(
        principal.clone(),
        String::new(),
        workspace_root.to_path_buf(),
        String::new(),
    );
    scratch.denied_paths = denied_paths_for_bot(config, bot_workspace, workspace_root, &all_bots);
    crate::sandbox_policy::apply_to_cli_turn(
        shared,
        &mut scratch,
        None,
        bot_workspace,
        workspace_root,
    )
    .await?;

    let session_tmp = config.session_tmp_root.join(principal.session_id.as_str());
    std::fs::create_dir_all(&session_tmp).map_err(|e| {
        format!(
            "could not create session temp dir `{}`: {e}",
            session_tmp.display()
        )
    })?;

    let mut search_path = config.search_path.clone();
    search_path.extend(
        ["/usr/bin", "/bin", "/usr/sbin", "/sbin"]
            .into_iter()
            .map(PathBuf::from),
    );
    let search_path = dedup_paths(search_path);
    let mut env = HashMap::new();
    if let Ok(joined) = std::env::join_paths(&search_path) {
        env.insert("PATH".to_owned(), joined.to_string_lossy().into_owned());
    }
    env.insert(
        "TMPDIR".to_owned(),
        session_tmp.to_string_lossy().into_owned(),
    );
    if let Some(home) = &config.user_home {
        env.insert("HOME".to_owned(), home.to_string_lossy().into_owned());
    }

    // The Project's own folder in the Bot Swarm home, as for CLI turns.
    let project = match &principal.project_id {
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

    // The Bot Swarm home is denied except the step's own paths (as for CLI turns).
    let keep: Vec<PathBuf> = std::iter::once(workspace_root.to_path_buf())
        .chain(bot_workspace.map(Path::to_path_buf))
        .chain(std::iter::once(session_tmp.clone()))
        .chain(project_grants.readable.iter().cloned())
        .chain(project_grants.writable.iter().cloned())
        .collect();
    let mut denied = scratch.denied_paths;
    denied.extend(crate::config::bot_swarm_home_denies(config, &keep));

    Ok(Arc::new(StepSandbox {
        inner: shared.sandbox.clone(),
        policy_gate: Arc::clone(&shared.policy_gate),
        principal: principal.clone(),
        denied: dedup_paths(denied),
        readable: bot_workspace
            .map(Path::to_path_buf)
            .into_iter()
            .chain(project_grants.readable)
            .collect(),
        writable: std::iter::once(session_tmp)
            .chain(project_grants.writable)
            .collect(),
        write_denied: project_grants.write_denied,
        env,
        search_path,
        user_home: config.user_home.clone(),
        cancel,
    }))
}

/// [`SandboxRunner`] for workflow `exec` steps: adds the session's sandbox policy to the
/// engine's minimal spec, resolves the program on the search path, and checks the policy gate.
/// Without an OS sandbox every `exec` step fails closed.
struct StepSandbox {
    inner: Result<Arc<dyn SandboxRunner>, String>,
    policy_gate: Arc<dyn PolicyGate>,
    principal: McpSessionPrincipal,
    denied: Vec<PathBuf>,
    readable: Vec<PathBuf>,
    writable: Vec<PathBuf>,
    write_denied: Vec<PathBuf>,
    env: HashMap<String, String>,
    search_path: Vec<PathBuf>,
    user_home: Option<PathBuf>,
    cancel: CancellationToken,
}

impl StepSandbox {
    fn resolve_program(&self, program: &Path, cwd: &Path) -> Result<PathBuf, SandboxError> {
        let text = program.to_string_lossy();
        if text.contains('/') {
            return Ok(if program.is_absolute() {
                program.to_path_buf()
            } else {
                cwd.join(program)
            });
        }
        find_executable(&text, &self.search_path)
            .ok_or_else(|| SandboxError::BinaryNotFound(text.into_owned()))
    }
}

impl SandboxRunner for StepSandbox {
    fn name(&self) -> &'static str {
        match &self.inner {
            Ok(inner) => inner.name(),
            Err(_) => "unavailable",
        }
    }

    fn capabilities(&self) -> bs_sandbox::BackendCapabilities {
        match &self.inner {
            Ok(inner) => inner.capabilities(),
            Err(_) => bs_sandbox::BackendCapabilities::NONE,
        }
    }

    fn spawn<'a>(
        &'a self,
        spec: &'a SandboxSpec,
        program: &'a Path,
        args: &'a [String],
        scrubber: Arc<dyn TextScrubber>,
    ) -> bs_sandbox::BoxFuture<'a, Result<SandboxedChild, SandboxError>> {
        Box::pin(async move {
            if self.cancel.is_cancelled() {
                return Err(SandboxError::InvalidSpec(
                    "the workflow session was cancelled".to_owned(),
                ));
            }
            let inner = self.inner.as_ref().map_err(|reason| {
                SandboxError::UnsupportedPlatform(format!(
                    "no OS kernel sandbox is available on this node ({reason}); workflow exec \
                     steps fail closed"
                ))
            })?;
            let program = self.resolve_program(program, &spec.cwd)?;
            // SEC-U4: every subprocess is gated.
            let action = PolicyAction::ExecSpawn {
                binary: program.to_string_lossy().into_owned(),
                cwd: spec.cwd.clone(),
            };
            match self
                .policy_gate
                .check(&self.principal.to_policy_context(), &action)
            {
                PolicyDecision::Allow => {}
                PolicyDecision::Deny { reason } => {
                    return Err(SandboxError::InvalidSpec(format!(
                        "policy denied: {reason}"
                    )))
                }
                PolicyDecision::RequireUserApproval { prompt } => {
                    return Err(SandboxError::InvalidSpec(format!(
                        "policy denied: user approval required: {prompt}"
                    )))
                }
            }

            let mut full = spec.clone();
            full.denied_paths.extend(self.denied.iter().cloned());
            full.denied_paths = dedup_paths(std::mem::take(&mut full.denied_paths));
            full.readable_paths.extend(self.readable.iter().cloned());
            full.readable_paths
                .extend(binary_readable_paths(&program, self.user_home.as_deref()));
            full.readable_paths = dedup_paths(std::mem::take(&mut full.readable_paths));
            full.writable_paths.extend(self.writable.iter().cloned());
            full.writable_paths = dedup_paths(std::mem::take(&mut full.writable_paths));
            full.write_denied_paths
                .extend(self.write_denied.iter().cloned());
            for (key, value) in &self.env {
                full.env.entry(key.clone()).or_insert_with(|| value.clone());
            }
            inner.spawn(&full, &program, args, scrubber).await
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec_with_inputs() -> WorkflowSpec {
        WorkflowSpec::from_yaml(
            r#"
id: wf
name: WF
inputs:
  - name: prompt
    label: Prompt
    kind: prompt
    required: true
  - name: level
    label: Level
    kind: text
    default: "low"
steps:
  - type: exec
    id: a
    title: A
    program: echo
"#,
        )
        .expect("valid spec")
    }

    #[test]
    fn inputs_are_checked_and_defaults_filled() {
        let spec = spec_with_inputs();
        let resolved =
            resolve_inputs(&spec, serde_json::json!({ "prompt": "go" })).expect("valid inputs");
        assert_eq!(resolved["level"], "low");
        assert!(matches!(
            resolve_inputs(&spec, serde_json::json!({})),
            Err(WorkflowRunError::Inputs(_))
        ));
        assert!(matches!(
            resolve_inputs(&spec, serde_json::json!("text")),
            Err(WorkflowRunError::Inputs(_))
        ));
    }

    #[test]
    fn prompt_becomes_inputs() {
        assert_eq!(
            inputs_from_prompt(r#"{"prompt":"x","n":1}"#),
            serde_json::json!({ "prompt": "x", "n": 1 })
        );
        assert_eq!(
            inputs_from_prompt("fix the bug"),
            serde_json::json!({ "prompt": "fix the bug" })
        );
    }
}
