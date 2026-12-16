//! Durable deterministic workflow execution engine (`T5.3`, `FR-U8`, `FR-S8`).
//!
//! One executor drives a run at a time: it holds the run lease (see [`WorkflowJournal`]) and
//! renews it while it runs. When the lease is lost, the executor stops its step and writes
//! nothing more.

use crate::error::{PluginError, Result};
use crate::registry::{
    CatalogItem, CatalogSpec, ExtensionRegistry, LaunchParamField, LaunchParamFieldType,
};
use crate::workflows::journal::{
    LeaseAttempt, RunLease, StepCheckpoints, WaitingStep, WorkflowJournal, WorkflowRunState,
    WorkflowRunStatus,
};
use crate::workflows::schema::{
    StepExecutionOutput, WorkflowEvalContext, WorkflowSpec, WorkflowStepSpec,
    HARD_MAX_LOOP_ITERATIONS, HARD_MAX_TOTAL_LOOP_PASSES,
};
use bs_harnesses::{AgentRunner, CancellationToken, HarnessEvent, TurnRequest};
use bs_mcp::McpSessionPrincipal;
use bs_proto::{DagStepStatus, DagStepView, FlowEdge, FlowKind, SessionId, WorkflowRunId};
use bs_sandbox::{SandboxError, SandboxRunner, SandboxSpec, SandboxedOutput, TextScrubber};
use bs_storage::WorkflowsRepo;
use chrono::Utc;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::mpsc;

/// How long a run lease lasts without renewal. The holder renews it every third of this.
/// After a crash, another executor can take the run once the lease expired.
pub const DEFAULT_RUN_LEASE_TTL: Duration = Duration::from_secs(30);

/// Live events emitted by [`WorkflowEngine`] for World Graph DAG & flow animations.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum WorkflowEvent {
    DagUpdated {
        run_id: WorkflowRunId,
        session_id: SessionId,
        dag_steps: Vec<DagStepView>,
    },
    FlowEmitted(FlowEdge),
    HumanApprovalRequired {
        run_id: WorkflowRunId,
        session_id: SessionId,
        step_id: String,
        prompt: String,
    },
}

/// Execution dependencies supplied to [`WorkflowEngine`].
#[derive(Clone)]
pub struct WorkflowExecContext {
    pub principal: McpSessionPrincipal,
    pub workspace_root: PathBuf,
    pub sandbox_runner: Arc<dyn SandboxRunner>,
    pub agent_runner: Arc<dyn AgentRunner>,
    pub scrubber: Arc<dyn TextScrubber>,
    pub default_harness: String,
    pub events_tx: Option<mpsc::Sender<WorkflowEvent>>,
    pub cancel: CancellationToken,
}

/// Final or paused outcome of a workflow execution/resume call.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WorkflowRunOutcome {
    pub run_id: WorkflowRunId,
    pub session_id: SessionId,
    pub workflow_id: String,
    pub status: WorkflowRunStatus,
    pub paused_at_step: Option<String>,
    pub dag_steps: Vec<DagStepView>,
    pub state: WorkflowRunState,
}

/// Durable checkpointing workflow engine.
#[derive(Debug, Clone)]
pub struct WorkflowEngine {
    journal: WorkflowJournal,
    lease_ttl: Duration,
}

/// Per-drive context: the run, its lease, and the checkpoints loaded for a resume.
struct Drive<'a> {
    spec: &'a WorkflowSpec,
    run_id: &'a WorkflowRunId,
    session_id: &'a SessionId,
    exec_ctx: &'a WorkflowExecContext,
    lease: &'a RunLease,
    checkpoints: &'a StepCheckpoints,
    /// Cancelled when the session is cancelled or the lease is lost.
    run_cancel: CancellationToken,
    lease_lost: Arc<AtomicBool>,
}

impl Drive<'_> {
    fn stop_error(&self) -> PluginError {
        if self.lease_lost.load(Ordering::SeqCst) {
            PluginError::WorkflowLeaseLost(self.run_id.as_str().to_owned())
        } else {
            PluginError::Harness(bs_harnesses::HarnessError::Cancelled)
        }
    }

    /// Execution time left in the run's time budget.
    fn remaining(&self) -> Duration {
        let budget = Duration::from_secs(self.spec.run_timeout_sec());
        let used = Duration::from_millis(self.lease.active_ms().unwrap_or(0));
        budget.saturating_sub(used)
    }

    fn deadline_error(&self) -> PluginError {
        PluginError::RunDeadlineExceeded {
            timeout_sec: self.spec.run_timeout_sec(),
        }
    }
}

/// How long a stopped step (timeout, cancel, deadline) gets to end its harness turn or kill its
/// process before its future is dropped (which kills the process group as well).
const STOP_GRACE: Duration = Duration::from_secs(5);

/// What to do with a step that started before the executor stopped and has no result.
enum Recovery {
    /// Run it again.
    Rerun,
    /// It finished: record this output.
    Done(StepExecutionOutput),
    /// Ask the user.
    Ask,
}

/// Renews the lease while a drive runs; releases it when dropped.
struct LeaseGuard {
    journal: WorkflowJournal,
    lease: RunLease,
    renewer: tokio::task::JoinHandle<()>,
    released: bool,
}

impl LeaseGuard {
    async fn release(mut self) {
        self.renewer.abort();
        self.released = true;
        if let Err(err) = self.journal.release_lease(&self.lease).await {
            tracing::warn!(run_id = %self.lease.run_id(), error = %err, "could not release workflow run lease");
        }
    }
}

impl Drop for LeaseGuard {
    fn drop(&mut self) {
        self.renewer.abort();
        if !self.released {
            if let Ok(handle) = tokio::runtime::Handle::try_current() {
                let journal = self.journal.clone();
                let lease = self.lease.clone();
                handle.spawn(async move {
                    let _ = journal.release_lease(&lease).await;
                });
            }
        }
    }
}

/// Journal iteration key of a loop body pass: unique for every pass of nested loops
/// (`parent * (HARD_MAX_LOOP_ITERATIONS + 1) + pass`; a top-level loop gives `pass`).
fn nested_iteration(parent: u32, pass: u32) -> Result<u32> {
    parent
        .checked_mul(HARD_MAX_LOOP_ITERATIONS + 1)
        .and_then(|base| base.checked_add(pass))
        .ok_or_else(|| PluginError::WorkflowSchema("loops are nested too deeply".to_owned()))
}

fn step_kind(step: &WorkflowStepSpec) -> &'static str {
    match step {
        WorkflowStepSpec::AgentPrompt { .. } => "agent_prompt",
        WorkflowStepSpec::Exec { .. } => "exec",
        WorkflowStepSpec::GitCommit { .. } => "git_commit",
        WorkflowStepSpec::Condition { .. } => "condition",
        WorkflowStepSpec::Loop { .. } => "loop",
        WorkflowStepSpec::HumanApproval { .. } => "human_approval",
    }
}

fn failed_output(iteration: u32, error: &str) -> StepExecutionOutput {
    StepExecutionOutput {
        exit_code: Some(1),
        stdout: None,
        stderr: Some(error.to_owned()),
        output: serde_json::json!({ "error": error }),
        iteration,
        status: DagStepStatus::Failed,
    }
}

impl WorkflowEngine {
    /// Creates a new [`WorkflowEngine`] persisted to `workflows_repo`.
    pub fn new(workflows_repo: WorkflowsRepo) -> Self {
        Self {
            journal: WorkflowJournal::new(workflows_repo),
            lease_ttl: DEFAULT_RUN_LEASE_TTL,
        }
    }

    /// Sets how long a run lease lasts without renewal (tests use a short one).
    pub fn with_lease_ttl(mut self, ttl: Duration) -> Self {
        self.lease_ttl = ttl.max(Duration::from_millis(100));
        self
    }

    /// Returns a reference to the underlying [`WorkflowJournal`].
    pub fn journal(&self) -> &WorkflowJournal {
        &self.journal
    }

    /// Starts a new deterministic workflow execution bound to `session_id`.
    pub async fn run_workflow(
        &self,
        spec: &WorkflowSpec,
        session_id: &SessionId,
        inputs: serde_json::Value,
        exec_ctx: &WorkflowExecContext,
    ) -> Result<WorkflowRunOutcome> {
        spec.validate()?;
        let run_id = WorkflowRunId::new_ulid();
        let state = WorkflowRunState {
            eval: WorkflowEvalContext {
                inputs,
                ..Default::default()
            },
            ..Default::default()
        };
        self.journal
            .init_run(&run_id, session_id, &spec.id, &state)
            .await?;
        self.resume_workflow_run(spec, &run_id, exec_ctx).await
    }

    /// Resumes a previously started or paused workflow run from its SQLite checkpoints
    /// without re-executing already completed steps.
    ///
    /// The run lease is taken first. When another executor holds it, this waits until that
    /// lease expires (the holder died) and fails with [`PluginError::WorkflowRunBusy`] when the
    /// holder renews it (it is alive).
    pub async fn resume_workflow_run(
        &self,
        spec: &WorkflowSpec,
        run_id: &WorkflowRunId,
        exec_ctx: &WorkflowExecContext,
    ) -> Result<WorkflowRunOutcome> {
        spec.validate()?;
        let lease = self.acquire_lease(run_id, &exec_ctx.cancel).await?;
        let guard = self.start_renewer(lease, exec_ctx);
        let result = self.drive_leased(spec, run_id, &guard, exec_ctx).await;
        guard.0.release().await;
        result
    }

    async fn drive_leased(
        &self,
        spec: &WorkflowSpec,
        run_id: &WorkflowRunId,
        guard: &(LeaseGuard, CancellationToken, Arc<AtomicBool>),
        exec_ctx: &WorkflowExecContext,
    ) -> Result<WorkflowRunOutcome> {
        let (lease_guard, run_cancel, lease_lost) = guard;
        let (run, mut state, checkpoints) = self.journal.load_checkpoint(run_id).await?;
        if run.workflow_id != spec.id {
            return Err(PluginError::WorkflowSchema(format!(
                "run {run_id} belongs to workflow `{}`, not `{}`",
                run.workflow_id, spec.id
            )));
        }

        if run.status == WorkflowRunStatus::Completed.as_str() {
            let dag_steps = spec.to_dag_steps(&state.eval.steps);
            return Ok(WorkflowRunOutcome {
                run_id: run_id.clone(),
                session_id: run.session_id,
                workflow_id: spec.id.clone(),
                status: WorkflowRunStatus::Completed,
                paused_at_step: None,
                dag_steps,
                state,
            });
        }

        // Execution time adds up over every executor that ran the run (review-3 P10).
        let lease = lease_guard.lease.clone().with_active_clock(state.active_ms);
        let drive = Drive {
            spec,
            run_id,
            session_id: &run.session_id,
            exec_ctx,
            lease: &lease,
            checkpoints: &checkpoints,
            run_cancel: run_cancel.clone(),
            lease_lost: Arc::clone(lease_lost),
        };
        self.emit_dag(&drive, &state).await;
        self.drive_steps(&drive, &mut state).await
    }

    /// Takes the run lease, waiting for a dead holder's lease to expire.
    async fn acquire_lease(
        &self,
        run_id: &WorkflowRunId,
        cancel: &CancellationToken,
    ) -> Result<RunLease> {
        let owner = format!("wfx_{}", ulid::Ulid::new().to_string().to_lowercase());
        let poll = (self.lease_ttl / 4).clamp(Duration::from_millis(25), Duration::from_secs(1));
        let mut seen: Option<(String, i64)> = None;
        loop {
            match self
                .journal
                .try_acquire_lease(run_id, &owner, self.lease_ttl)
                .await?
            {
                LeaseAttempt::Acquired(lease) => return Ok(lease),
                LeaseAttempt::Held {
                    owner: holder,
                    expires_at_ms,
                } => {
                    if let Some((seen_holder, seen_expiry)) = &seen {
                        // The holder renewed its lease, or another executor took the run:
                        // a live executor drives it.
                        if *seen_holder != holder || *seen_expiry != expires_at_ms {
                            return Err(PluginError::WorkflowRunBusy(format!(
                                "run {run_id} is being run by another executor"
                            )));
                        }
                    }
                    seen = Some((holder, expires_at_ms));
                    if cancel.is_cancelled() {
                        return Err(PluginError::Harness(bs_harnesses::HarnessError::Cancelled));
                    }
                    tokio::time::sleep(poll).await;
                }
            }
        }
    }

    /// Starts renewing `lease`. The returned token is cancelled when the session is cancelled
    /// or the lease is lost (the flag tells which).
    fn start_renewer(
        &self,
        lease: RunLease,
        exec_ctx: &WorkflowExecContext,
    ) -> (LeaseGuard, CancellationToken, Arc<AtomicBool>) {
        let run_cancel = exec_ctx.cancel.child_token();
        let lease_lost = Arc::new(AtomicBool::new(false));
        let renewer = {
            let journal = self.journal.clone();
            let lease = lease.clone();
            let ttl = self.lease_ttl;
            let run_cancel = run_cancel.clone();
            let lease_lost = Arc::clone(&lease_lost);
            tokio::spawn(async move {
                let mut tick = tokio::time::interval(ttl / 3);
                tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
                tick.tick().await;
                loop {
                    tick.tick().await;
                    match journal.renew_lease(&lease, ttl).await {
                        Ok(true) => {}
                        Ok(false) => {
                            tracing::warn!(run_id = %lease.run_id(), "workflow run lease lost; stopping this executor");
                            lease_lost.store(true, Ordering::SeqCst);
                            run_cancel.cancel();
                            return;
                        }
                        Err(err) => {
                            tracing::warn!(run_id = %lease.run_id(), error = %err, "could not renew workflow run lease");
                        }
                    }
                }
            })
        };
        (
            LeaseGuard {
                journal: self.journal.clone(),
                lease,
                renewer,
                released: false,
            },
            run_cancel,
            lease_lost,
        )
    }

    /// Resumes all incomplete workflow runs associated with `session_id`.
    pub async fn resume_incomplete_workflows(
        &self,
        session_id: &SessionId,
        specs_by_id: &HashMap<String, WorkflowSpec>,
        exec_ctx: &WorkflowExecContext,
    ) -> Result<Vec<WorkflowRunOutcome>> {
        let incomplete = self.journal.list_incomplete_for_session(session_id).await?;
        let mut outcomes = Vec::with_capacity(incomplete.len());
        for run in incomplete {
            let Some(spec) = specs_by_id.get(&run.workflow_id) else {
                return Err(PluginError::WorkflowNotFound(run.workflow_id));
            };
            outcomes.push(
                self.resume_workflow_run(spec, &run.run_id, exec_ctx)
                    .await?,
            );
        }
        Ok(outcomes)
    }

    /// Records a human approval decision for a paused `HumanApproval` step.
    pub async fn approve_human_step(
        &self,
        run_id: &WorkflowRunId,
        step_id: &str,
        approved: bool,
    ) -> Result<()> {
        self.journal
            .record_human_approval(run_id, step_id, approved)
            .await
    }

    async fn drive_steps(
        &self,
        d: &Drive<'_>,
        state: &mut WorkflowRunState,
    ) -> Result<WorkflowRunOutcome> {
        let mut prev_step_id: Option<String> = None;
        let exec_res = self
            .run_step_list(d, &d.spec.steps, 0, None, &mut prev_step_id, state)
            .await;

        match exec_res {
            Ok(Some(paused_step)) => Ok(WorkflowRunOutcome {
                run_id: d.run_id.clone(),
                session_id: d.session_id.clone(),
                workflow_id: d.spec.id.clone(),
                status: WorkflowRunStatus::WaitingInput,
                paused_at_step: Some(paused_step),
                dag_steps: d.spec.to_dag_steps(&state.eval.steps),
                state: state.clone(),
            }),
            Ok(None) => {
                self.journal
                    .checkpoint_run(d.lease, WorkflowRunStatus::Completed, None, state)
                    .await?;
                self.emit_dag(d, state).await;
                Ok(WorkflowRunOutcome {
                    run_id: d.run_id.clone(),
                    session_id: d.session_id.clone(),
                    workflow_id: d.spec.id.clone(),
                    status: WorkflowRunStatus::Completed,
                    paused_at_step: None,
                    dag_steps: d.spec.to_dag_steps(&state.eval.steps),
                    state: state.clone(),
                })
            }
            Err(err) => {
                let err = if d.lease_lost.load(Ordering::SeqCst) {
                    PluginError::WorkflowLeaseLost(d.run_id.as_str().to_owned())
                } else {
                    err
                };
                // An executor that lost the lease writes nothing (the fenced write fails).
                if !matches!(err, PluginError::WorkflowLeaseLost(_)) {
                    state.last_error = Some(err.to_string());
                    let _ = self
                        .journal
                        .checkpoint_run(d.lease, WorkflowRunStatus::Failed, None, state)
                        .await;
                    self.emit_dag(d, state).await;
                }
                Err(err)
            }
        }
    }

    fn run_step_list<'a>(
        &'a self,
        d: &'a Drive<'a>,
        steps: &'a [WorkflowStepSpec],
        iteration: u32,
        timeout_cap: Option<u64>,
        prev_step_id: &'a mut Option<String>,
        state: &'a mut WorkflowRunState,
    ) -> Pin<Box<dyn Future<Output = Result<Option<String>>> + Send + 'a>> {
        Box::pin(async move {
            for step in steps {
                if let Some(prev) = prev_step_id.as_deref() {
                    self.emit_flow(d, prev, step.id()).await;
                }
                *prev_step_id = Some(step.id().to_owned());

                if let Some(paused) = self
                    .execute_single_step(d, step, iteration, timeout_cap, state)
                    .await?
                {
                    return Ok(Some(paused));
                }
            }
            Ok(None)
        })
    }

    /// Records a failed step and returns `err`.
    async fn fail_step(
        &self,
        d: &Drive<'_>,
        step_id: &str,
        iteration: u32,
        err: PluginError,
        state: &mut WorkflowRunState,
    ) -> PluginError {
        let out = failed_output(iteration, &err.to_string());
        let _ = self
            .journal
            .checkpoint_step_finished(
                d.lease,
                step_id,
                iteration,
                DagStepStatus::Failed,
                &out,
                WorkflowRunStatus::Failed,
                state,
            )
            .await;
        self.emit_dag(d, state).await;
        err
    }

    /// Runs the side effect of a leaf step under its timeout, the run's time budget, and the
    /// run's cancel token. `work` gets a cancel token for the step (passed on to the harness
    /// turn or used to kill the child process). When the step must stop, the token is cancelled
    /// and the step gets [`STOP_GRACE`] to end before its future is dropped.
    async fn bounded<T, F>(
        &self,
        d: &Drive<'_>,
        step_id: &str,
        timeout: Option<(Duration, u64)>,
        work: impl FnOnce(CancellationToken) -> F,
    ) -> Result<T>
    where
        F: Future<Output = Result<T>> + Send,
    {
        let remaining = d.remaining();
        let (limit, stop_at_limit) = match timeout {
            Some((step_limit, secs)) if step_limit < remaining => (
                step_limit,
                PluginError::StepTimeout {
                    step_id: step_id.to_owned(),
                    timeout_sec: secs,
                },
            ),
            _ => (remaining, d.deadline_error()),
        };
        let step_cancel = d.run_cancel.child_token();
        let fut = work(step_cancel.clone());
        tokio::pin!(fut);
        let run_cancel = d.run_cancel.clone();
        let stop = tokio::select! {
            res = &mut fut => return res,
            _ = tokio::time::sleep(limit) => stop_at_limit,
            _ = run_cancel.cancelled() => d.stop_error(),
        };
        step_cancel.cancel();
        let _ = tokio::time::timeout(STOP_GRACE, &mut fut).await;
        Err(stop)
    }

    /// Records a completed leaf step.
    async fn complete_step(
        &self,
        d: &Drive<'_>,
        step_id: &str,
        iteration: u32,
        out: &StepExecutionOutput,
        state: &mut WorkflowRunState,
    ) -> Result<()> {
        self.journal
            .checkpoint_step_finished(
                d.lease,
                step_id,
                iteration,
                out.status,
                out,
                WorkflowRunStatus::Running,
                state,
            )
            .await?;
        self.emit_dag(d, state).await;
        Ok(())
    }

    /// Pauses the run at `step_id` for the user, with `prompt`.
    async fn pause_for_user(
        &self,
        d: &Drive<'_>,
        step_id: &str,
        iteration: u32,
        prompt: String,
        extra: serde_json::Value,
        state: &mut WorkflowRunState,
    ) -> Result<Option<String>> {
        let mut output = serde_json::json!({ "prompt": prompt });
        if let (Some(obj), serde_json::Value::Object(more)) = (output.as_object_mut(), extra) {
            obj.extend(more);
        }
        state.eval.steps.insert(
            step_id.to_owned(),
            StepExecutionOutput {
                output,
                iteration,
                status: DagStepStatus::Running,
                ..Default::default()
            },
        );
        state.waiting = Some(WaitingStep {
            step_id: step_id.to_owned(),
            iteration,
        });
        self.journal
            .checkpoint_run(
                d.lease,
                WorkflowRunStatus::WaitingInput,
                Some(step_id),
                state,
            )
            .await?;
        self.emit_dag(d, state).await;
        if let Some(tx) = &d.exec_ctx.events_tx {
            let _ = tx
                .send(WorkflowEvent::HumanApprovalRequired {
                    run_id: d.run_id.clone(),
                    session_id: d.session_id.clone(),
                    step_id: step_id.to_owned(),
                    prompt,
                })
                .await;
        }
        Ok(Some(step_id.to_owned()))
    }

    /// Decides what to do with a leaf step that started before the executor stopped and has
    /// no result (review-3 P2).
    async fn recover_interrupted(
        &self,
        d: &Drive<'_>,
        step: &WorkflowStepSpec,
        iteration: u32,
    ) -> Recovery {
        let Some(record) = d
            .checkpoints
            .started
            .get(&(step.id().to_owned(), iteration))
        else {
            return Recovery::Rerun;
        };
        match step {
            WorkflowStepSpec::AgentPrompt { idempotent, .. }
            | WorkflowStepSpec::Exec { idempotent, .. } => {
                if *idempotent {
                    Recovery::Rerun
                } else {
                    Recovery::Ask
                }
            }
            WorkflowStepSpec::GitCommit { .. } => {
                let started = record.output.as_ref();
                let head_before = started
                    .and_then(|o| o.get("head_before"))
                    .and_then(serde_json::Value::as_str)
                    .map(ToOwned::to_owned);
                let Some(message) = started
                    .and_then(|o| o.get("message"))
                    .and_then(serde_json::Value::as_str)
                else {
                    return Recovery::Ask;
                };
                let root = &d.exec_ctx.workspace_root;
                let head_now = git_rev(root, "HEAD").await;
                if head_now == head_before {
                    return Recovery::Rerun;
                }
                let Some(sha) = head_now else {
                    return Recovery::Ask;
                };
                let parent = git_rev(root, "HEAD^").await;
                let subject = run_git_cmd(root, &["log", "-1", "--pretty=%B"])
                    .await
                    .unwrap_or_default();
                if parent == head_before && subject.trim() == message.trim() {
                    Recovery::Done(StepExecutionOutput {
                        exit_code: Some(0),
                        stdout: Some(sha.clone()),
                        stderr: None,
                        output: serde_json::json!({ "commit_sha": sha, "message": message }),
                        iteration,
                        status: DagStepStatus::Completed,
                    })
                } else {
                    Recovery::Ask
                }
            }
            WorkflowStepSpec::Condition { .. }
            | WorkflowStepSpec::Loop { .. }
            | WorkflowStepSpec::HumanApproval { .. } => Recovery::Rerun,
        }
    }

    /// Handles an interrupted leaf step. `Ok(None)`: run it; `Ok(Some(Some(id)))`: the run
    /// paused; `Ok(Some(None))`: the step is done.
    async fn handle_interrupted(
        &self,
        d: &Drive<'_>,
        step: &WorkflowStepSpec,
        iteration: u32,
        state: &mut WorkflowRunState,
    ) -> Result<Option<Option<String>>> {
        let id = step.id();
        if !d
            .checkpoints
            .started
            .contains_key(&(id.to_owned(), iteration))
        {
            return Ok(None);
        }
        match self.recover_interrupted(d, step, iteration).await {
            Recovery::Rerun => Ok(None),
            Recovery::Done(out) => {
                self.complete_step(d, id, iteration, &out, state).await?;
                Ok(Some(None))
            }
            Recovery::Ask => match state.take_approval(id, iteration) {
                // The user approved a re-run; the decision is used once.
                Some(true) => Ok(None),
                Some(false) => Err(PluginError::PermissionDenied(format!(
                    "re-run of interrupted step `{id}` denied"
                ))),
                None => {
                    let prompt = format!(
                        "Step `{id}` ({}) started before the workflow executor stopped and has \
                         no recorded result. It may have run in part. Approve to run it again, \
                         or deny to stop the workflow.",
                        step_kind(step)
                    );
                    let paused = self
                        .pause_for_user(
                            d,
                            id,
                            iteration,
                            prompt,
                            serde_json::json!({ "interrupted": true }),
                            state,
                        )
                        .await?;
                    Ok(Some(paused))
                }
            },
        }
    }

    fn execute_single_step<'a>(
        &'a self,
        d: &'a Drive<'a>,
        step: &'a WorkflowStepSpec,
        iteration: u32,
        timeout_cap: Option<u64>,
        state: &'a mut WorkflowRunState,
    ) -> Pin<Box<dyn Future<Output = Result<Option<String>>> + Send + 'a>> {
        Box::pin(async move {
            let step_id = step.id().to_owned();
            let exec_ctx = d.exec_ctx;
            // Leaf steps run under their own timeout, capped by the enclosing loops'
            // `step_timeout_sec` and by the time left in the run budget (review-3 P10).
            let step_timeout = step.timeout_sec().map(|own| {
                let secs = timeout_cap.map_or(own, |cap| own.min(cap));
                (Duration::from_secs(secs), secs)
            });

            // Skip leaf/control steps that already finished cleanly in SQLite checkpoints,
            // except Loop/Condition which internally evaluate their nested checkpoints.
            if !matches!(
                step,
                WorkflowStepSpec::Loop { .. } | WorkflowStepSpec::Condition { .. }
            ) && d
                .checkpoints
                .completed
                .contains_key(&(step_id.clone(), iteration))
            {
                return Ok(None);
            }
            if d.run_cancel.is_cancelled() {
                return Err(d.stop_error());
            }
            if d.remaining().is_zero() {
                return Err(d.deadline_error());
            }
            if matches!(
                step,
                WorkflowStepSpec::AgentPrompt { .. }
                    | WorkflowStepSpec::Exec { .. }
                    | WorkflowStepSpec::GitCommit { .. }
            ) {
                if let Some(handled) = self.handle_interrupted(d, step, iteration, state).await? {
                    return Ok(handled);
                }
            }

            match step {
                WorkflowStepSpec::AgentPrompt {
                    id,
                    harness_or_bot,
                    prompt_template,
                    output_var,
                    ..
                } => {
                    self.journal
                        .checkpoint_step_started(d.lease, id, iteration, None, state)
                        .await?;
                    self.emit_dag(d, state).await;

                    let prompt = state.eval.render_template(prompt_template);
                    let harness = harness_or_bot
                        .clone()
                        .unwrap_or_else(|| exec_ctx.default_harness.clone());
                    let req = TurnRequest::new(
                        exec_ctx.principal.clone(),
                        harness,
                        &exec_ctx.workspace_root,
                        prompt,
                    );
                    let runner = Arc::clone(&exec_ctx.agent_runner);
                    let turn_res = self
                        .bounded(d, id, step_timeout, |cancel| async move {
                            let (ev_tx, mut ev_rx) = mpsc::channel::<HarnessEvent>(64);
                            let drain_handle =
                                tokio::spawn(async move { while ev_rx.recv().await.is_some() {} });
                            let res = runner.run_turn(req, ev_tx, cancel).await;
                            let _ = drain_handle.await;
                            res.map_err(PluginError::Harness)
                        })
                        .await;

                    match turn_res {
                        Ok(outcome) => {
                            let scrubbed_msg = exec_ctx.scrubber.scrub(&outcome.final_message);
                            if let Some(var_name) = output_var {
                                state.eval.vars.insert(
                                    var_name.clone(),
                                    serde_json::Value::String(scrubbed_msg.clone()),
                                );
                            }
                            let step_out = StepExecutionOutput {
                                exit_code: Some(0),
                                stdout: Some(scrubbed_msg.clone()),
                                stderr: None,
                                output: serde_json::json!({
                                    "final_message": scrubbed_msg,
                                    "tool_calls_executed": outcome.tool_calls_executed,
                                }),
                                iteration,
                                status: DagStepStatus::Completed,
                            };
                            self.complete_step(d, id, iteration, &step_out, state)
                                .await?;
                        }
                        Err(e) => {
                            return Err(self.fail_step(d, id, iteration, e, state).await);
                        }
                    }
                }

                WorkflowStepSpec::Exec {
                    id,
                    program,
                    args,
                    output_var,
                    allow_nonzero,
                    ..
                } => {
                    self.journal
                        .checkpoint_step_started(d.lease, id, iteration, None, state)
                        .await?;
                    self.emit_dag(d, state).await;

                    let rendered_args: Vec<String> =
                        args.iter().map(|a| state.eval.render_template(a)).collect();
                    let mut sb_spec = SandboxSpec::new(&exec_ctx.workspace_root);
                    sb_spec.readable_paths.push(exec_ctx.workspace_root.clone());
                    sb_spec.writable_paths.push(exec_ctx.workspace_root.clone());

                    let output = match self
                        .bounded(d, id, step_timeout, |cancel| {
                            run_exec(
                                exec_ctx.sandbox_runner.as_ref(),
                                &sb_spec,
                                Path::new(program),
                                &rendered_args,
                                Arc::clone(&exec_ctx.scrubber),
                                cancel,
                            )
                        })
                        .await
                    {
                        Ok(output) => output,
                        Err(err) => return Err(self.fail_step(d, id, iteration, err, state).await),
                    };

                    let succeeded = output.exit_code == Some(0);
                    let step_status = if succeeded || *allow_nonzero {
                        DagStepStatus::Completed
                    } else {
                        DagStepStatus::Failed
                    };

                    if let Some(var_name) = output_var {
                        state.eval.vars.insert(
                            var_name.clone(),
                            serde_json::Value::String(output.stdout.clone()),
                        );
                    }

                    let step_out = StepExecutionOutput {
                        exit_code: output.exit_code,
                        stdout: Some(output.stdout.clone()),
                        stderr: Some(output.stderr.clone()),
                        output: serde_json::json!({
                            "exit_code": output.exit_code,
                            "stdout": output.stdout,
                            "stderr": output.stderr,
                        }),
                        iteration,
                        status: step_status,
                    };

                    let next_run_status = if step_status == DagStepStatus::Failed {
                        WorkflowRunStatus::Failed
                    } else {
                        WorkflowRunStatus::Running
                    };

                    self.journal
                        .checkpoint_step_finished(
                            d.lease,
                            id,
                            iteration,
                            step_status,
                            &step_out,
                            next_run_status,
                            state,
                        )
                        .await?;
                    self.emit_dag(d, state).await;

                    if !succeeded && !allow_nonzero {
                        return Err(PluginError::WorkflowSchema(format!(
                            "exec step `{id}` failed with exit code {:?}",
                            output.exit_code
                        )));
                    }
                }

                WorkflowStepSpec::GitCommit {
                    id,
                    message_template,
                    add_all_tracked,
                    ..
                } => {
                    let root = &exec_ctx.workspace_root;
                    let msg = state.eval.render_template(message_template);
                    // Kept on the start record: recovery compares `HEAD` with it.
                    let head_before = git_rev(root, "HEAD").await;
                    self.journal
                        .checkpoint_step_started(
                            d.lease,
                            id,
                            iteration,
                            Some(serde_json::json!({
                                "head_before": head_before,
                                "message": msg,
                            })),
                            state,
                        )
                        .await?;
                    self.emit_dag(d, state).await;

                    // `git` is killed when the step stops (`kill_on_drop`).
                    let committed = self
                        .bounded(d, id, step_timeout, |_cancel| async {
                            if *add_all_tracked {
                                run_git_cmd(root, &["add", "-u"]).await?;
                            }
                            run_git_cmd(root, &["commit", "-m", &msg]).await?;
                            Ok::<_, PluginError>(
                                run_git_cmd(root, &["rev-parse", "HEAD"])
                                    .await?
                                    .trim()
                                    .to_owned(),
                            )
                        })
                        .await;
                    let sha = match committed {
                        Ok(sha) => sha,
                        Err(err) => return Err(self.fail_step(d, id, iteration, err, state).await),
                    };

                    let step_out = StepExecutionOutput {
                        exit_code: Some(0),
                        stdout: Some(sha.clone()),
                        stderr: None,
                        output: serde_json::json!({ "commit_sha": sha, "message": msg }),
                        iteration,
                        status: DagStepStatus::Completed,
                    };
                    self.complete_step(d, id, iteration, &step_out, state)
                        .await?;
                }

                WorkflowStepSpec::Condition {
                    id,
                    expr,
                    then_steps,
                    else_steps,
                    ..
                } => {
                    let done = d.checkpoints.completed.get(&(id.clone(), iteration));
                    let cond_result = if let Some(done) = done {
                        done.output
                            .as_ref()
                            .and_then(|v| v.get("output"))
                            .and_then(|v| v.get("matched"))
                            .and_then(serde_json::Value::as_bool)
                            .unwrap_or_else(|| expr.evaluate(&state.eval))
                    } else {
                        self.journal
                            .checkpoint_step_started(d.lease, id, iteration, None, state)
                            .await?;
                        let matched = expr.evaluate(&state.eval);
                        let step_out = StepExecutionOutput {
                            exit_code: Some(0),
                            stdout: None,
                            stderr: None,
                            output: serde_json::json!({ "matched": matched }),
                            iteration,
                            status: DagStepStatus::Completed,
                        };
                        self.complete_step(d, id, iteration, &step_out, state)
                            .await?;
                        matched
                    };

                    let branch = if cond_result { then_steps } else { else_steps };
                    let mut prev = Some(id.clone());
                    if let Some(paused) = self
                        .run_step_list(d, branch, iteration, timeout_cap, &mut prev, state)
                        .await?
                    {
                        return Ok(Some(paused));
                    }
                }

                WorkflowStepSpec::Loop {
                    id,
                    until_expr,
                    max_iterations,
                    step_timeout_sec,
                    body,
                    ..
                } => {
                    if d.checkpoints
                        .completed
                        .contains_key(&(id.clone(), iteration))
                    {
                        return Ok(None);
                    }

                    let effective_max = (*max_iterations)
                        .min(d.spec.max_loop_iterations)
                        .min(HARD_MAX_LOOP_ITERATIONS);
                    // A resumed loop continues at the pass it was in; earlier passes are done.
                    let resuming = d.checkpoints.started.contains_key(&(id.clone(), iteration));
                    let first_pass = if resuming {
                        state
                            .loop_iterations
                            .get(id)
                            .copied()
                            .unwrap_or(1)
                            .clamp(1, effective_max)
                    } else {
                        1
                    };
                    self.journal
                        .checkpoint_step_started(d.lease, id, iteration, None, state)
                        .await?;
                    self.emit_dag(d, state).await;

                    let mut satisfied = false;
                    let body_cap = Some(
                        timeout_cap.map_or(*step_timeout_sec, |cap| cap.min(*step_timeout_sec)),
                    );

                    for loop_iter in first_pass..=effective_max {
                        if d.run_cancel.is_cancelled() {
                            return Err(d.stop_error());
                        }
                        // The pass a resumed loop continues was counted before the restart.
                        if !(resuming && loop_iter == first_pass) {
                            state.loop_passes = state.loop_passes.saturating_add(1);
                            if state.loop_passes > HARD_MAX_TOTAL_LOOP_PASSES {
                                return Err(PluginError::LoopBudgetExceeded {
                                    limit: HARD_MAX_TOTAL_LOOP_PASSES,
                                });
                            }
                        }
                        state.loop_iterations.insert(id.clone(), loop_iter);
                        let body_iteration = nested_iteration(iteration, loop_iter)?;
                        let mut prev = Some(id.clone());

                        for body_step in body {
                            if let Some(p) = prev.as_deref() {
                                self.emit_flow(d, p, body_step.id()).await;
                            }
                            prev = Some(body_step.id().to_owned());

                            let res = self
                                .execute_single_step(d, body_step, body_iteration, body_cap, state)
                                .await?;

                            if let Some(paused) = res {
                                return Ok(Some(paused));
                            }
                        }

                        if until_expr.evaluate(&state.eval) {
                            satisfied = true;
                            break;
                        }
                    }

                    if !satisfied {
                        let step_out = StepExecutionOutput {
                            exit_code: Some(1),
                            stdout: None,
                            stderr: Some(format!(
                                "loop `{id}` exceeded max_iterations ({effective_max})"
                            )),
                            output: serde_json::json!({ "max_iterations": effective_max }),
                            iteration: effective_max,
                            status: DagStepStatus::Failed,
                        };
                        self.journal
                            .checkpoint_step_finished(
                                d.lease,
                                id,
                                iteration,
                                DagStepStatus::Failed,
                                &step_out,
                                WorkflowRunStatus::Failed,
                                state,
                            )
                            .await?;
                        self.emit_dag(d, state).await;
                        return Err(PluginError::LoopLimitExceeded {
                            step_id: id.clone(),
                            max_iterations: effective_max,
                        });
                    }

                    let final_iter = state.loop_iterations.get(id).copied().unwrap_or(1);
                    let step_out = StepExecutionOutput {
                        exit_code: Some(0),
                        stdout: None,
                        stderr: None,
                        output: serde_json::json!({ "iterations_completed": final_iter }),
                        iteration: final_iter,
                        status: DagStepStatus::Completed,
                    };
                    self.complete_step(d, id, iteration, &step_out, state)
                        .await?;
                }

                WorkflowStepSpec::HumanApproval {
                    id,
                    prompt_template,
                    ..
                } => match state.approval(id, iteration) {
                    Some(true) => {
                        let step_out = StepExecutionOutput {
                            exit_code: Some(0),
                            stdout: Some("approved".to_owned()),
                            stderr: None,
                            output: serde_json::json!({ "approved": true }),
                            iteration,
                            status: DagStepStatus::Completed,
                        };
                        self.complete_step(d, id, iteration, &step_out, state)
                            .await?;
                    }
                    Some(false) => {
                        return Err(PluginError::PermissionDenied(format!(
                            "human approval denied at step `{id}`"
                        )));
                    }
                    None => {
                        let prompt = state.eval.render_template(prompt_template);
                        return self
                            .pause_for_user(
                                d,
                                id,
                                iteration,
                                prompt,
                                serde_json::Value::Null,
                                state,
                            )
                            .await;
                    }
                },
            }

            Ok(None)
        })
    }

    async fn emit_dag(&self, d: &Drive<'_>, state: &WorkflowRunState) {
        if let Some(tx) = &d.exec_ctx.events_tx {
            let _ = tx
                .send(WorkflowEvent::DagUpdated {
                    run_id: d.run_id.clone(),
                    session_id: d.session_id.clone(),
                    dag_steps: d.spec.to_dag_steps(&state.eval.steps),
                })
                .await;
        }
    }

    async fn emit_flow(&self, d: &Drive<'_>, from_step: &str, to_step: &str) {
        if let Some(tx) = &d.exec_ctx.events_tx {
            let session_id = d.session_id;
            let edge = FlowEdge {
                id: format!("flow_{}", ulid::Ulid::new().to_string().to_lowercase()),
                timestamp_ms: Utc::now().timestamp_millis().max(0) as u64,
                from_id: format!("{session_id}:{from_step}"),
                to_id: format!("{session_id}:{to_step}"),
                kind: FlowKind::WorkflowStep,
                summary: format!("{from_step} -> {to_step}"),
            };
            let _ = tx.send(WorkflowEvent::FlowEmitted(edge)).await;
        }
    }
}

/// Runs an `exec` step's command and captures its scrubbed output. When `cancel` fires, the
/// child (and its process group) is killed.
async fn run_exec(
    runner: &dyn SandboxRunner,
    spec: &SandboxSpec,
    program: &Path,
    args: &[String],
    scrubber: Arc<dyn TextScrubber>,
    cancel: CancellationToken,
) -> Result<SandboxedOutput> {
    let mut child = runner.spawn(spec, program, args, scrubber).await?;
    // Close stdin so children reading until EOF do not hang waiting on an unused pipe.
    drop(child.take_stdin());
    let stdout = child.take_stdout();
    let stderr = child.take_stderr();
    let finished = {
        let work = async {
            let out = async {
                match stdout {
                    Some(mut reader) => reader.read_all_scrubbed().await,
                    None => Ok(String::new()),
                }
            };
            let err = async {
                match stderr {
                    Some(mut reader) => reader.read_all_scrubbed().await,
                    None => Ok(String::new()),
                }
            };
            let (stdout, stderr) = tokio::try_join!(out, err)?;
            let status = child.wait().await?;
            Ok::<_, SandboxError>(SandboxedOutput {
                exit_code: status.code(),
                stdout,
                stderr,
            })
        };
        tokio::select! {
            res = work => Some(res),
            _ = cancel.cancelled() => None,
        }
    };
    match finished {
        Some(res) => Ok(res?),
        None => {
            let _ = child.kill().await;
            Err(PluginError::Harness(bs_harnesses::HarnessError::Cancelled))
        }
    }
}

/// `git rev-parse --verify <rev>`, or `None` when it does not resolve.
async fn git_rev(cwd: &Path, rev: &str) -> Option<String> {
    run_git_cmd(cwd, &["rev-parse", "--verify", "-q", rev])
        .await
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
}

async fn run_git_cmd(cwd: &Path, args: &[&str]) -> Result<String> {
    // Runs on the host in a repository the agent can write: the shared helper refuses a
    // config that names a program and switches off hooks, fsmonitor and external diffs.
    let output = bs_sandbox::host_git_output(Path::new("git"), cwd, args)
        .await
        .map_err(|err| PluginError::WorkflowSchema(err.to_string()))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(PluginError::WorkflowSchema(format!(
            "git {} failed: {}",
            args.join(" "),
            stderr.trim()
        )));
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// Validates and writes a workflow definition YAML/TOML file into `workflows_dir`
/// (backing `workflow.define`).
pub fn define_workflow_in_dir(
    workflows_dir: &Path,
    id: &str,
    spec_yaml_or_toml: &str,
) -> Result<WorkflowSpec> {
    let (spec, format) = WorkflowSpec::parse_detect(spec_yaml_or_toml)?;
    if spec.id != id {
        return Err(PluginError::WorkflowSchema(format!(
            "workflow id `{}` does not match spec id `{}`",
            id, spec.id
        )));
    }
    std::fs::create_dir_all(workflows_dir)?;
    let path = workflows_dir.join(format!("{id}.{}", format.extension()));
    std::fs::write(&path, spec_yaml_or_toml)?;
    // A definition of the same id in the other format would now be a duplicate: drop it.
    for ext in WORKFLOW_EXTENSIONS {
        let other = workflows_dir.join(format!("{id}.{ext}"));
        if other != path
            && is_regular_workflow_file(&other)
            && WorkflowSpec::from_file(&other).is_ok_and(|old| old.id == id)
        {
            std::fs::remove_file(&other)?;
        }
    }
    Ok(spec)
}

/// File extensions of workflow definitions.
const WORKFLOW_EXTENSIONS: [&str; 3] = ["yaml", "yml", "toml"];

/// Largest workflow file that [`read_workflow_source_in_dirs`] returns.
const MAX_WORKFLOW_SOURCE_BYTES: u64 = 1024 * 1024;

/// The file that defines `workflow_id` in `search_dirs`, and the index of its directory.
/// The same file wins as in [`scan_workflows_in_dirs`]: the first directory, then the first
/// file in name order. Only regular files count (a symbolic link is not followed).
pub fn locate_workflow_file(
    search_dirs: &[PathBuf],
    workflow_id: &str,
) -> Option<(PathBuf, usize)> {
    for (index, dir) in search_dirs.iter().enumerate() {
        let Ok(read_dir) = std::fs::read_dir(dir) else {
            continue;
        };
        let mut entries: Vec<PathBuf> = read_dir
            .filter_map(|e| e.ok().map(|de| de.path()))
            .filter(|p| is_regular_workflow_file(p))
            .collect();
        entries.sort();
        for path in entries {
            if WorkflowSpec::from_file(&path).is_ok_and(|spec| spec.id == workflow_id) {
                return Some((path, index));
            }
        }
    }
    None
}

/// The source text of workflow `workflow_id` and the index of the directory it came from
/// (backing `workflow.get`). Refuses files larger than 1 MB.
pub fn read_workflow_source_in_dirs(
    search_dirs: &[PathBuf],
    workflow_id: &str,
) -> Result<(String, usize)> {
    let (path, index) = locate_workflow_file(search_dirs, workflow_id)
        .ok_or_else(|| PluginError::WorkflowNotFound(workflow_id.to_owned()))?;
    let len = std::fs::symlink_metadata(&path)?.len();
    if len > MAX_WORKFLOW_SOURCE_BYTES {
        return Err(PluginError::WorkflowSchema(format!(
            "the definition of `{workflow_id}` is larger than 1 MB"
        )));
    }
    Ok((std::fs::read_to_string(&path)?, index))
}

/// Deletes the definition of `workflow_id` from `workflows_dir` (backing `workflow.delete`):
/// the file that defines it, or, when no valid file does, a file named `<id>.yaml|yml|toml`
/// that does not load. A symbolic link is removed itself, never its target.
pub fn delete_workflow_in_dir(workflows_dir: &Path, workflow_id: &str) -> Result<PathBuf> {
    if workflow_id.trim().is_empty()
        || workflow_id.contains('/')
        || workflow_id.contains('\\')
        || workflow_id.contains("..")
    {
        return Err(PluginError::WorkflowSchema(format!(
            "invalid workflow id `{workflow_id}`"
        )));
    }
    let dirs = [workflows_dir.to_path_buf()];
    let path = match locate_workflow_file(&dirs, workflow_id) {
        Some((path, _)) => path,
        None => WORKFLOW_EXTENSIONS
            .iter()
            .map(|ext| workflows_dir.join(format!("{workflow_id}.{ext}")))
            .find(|p| std::fs::symlink_metadata(p).is_ok())
            .ok_or_else(|| PluginError::WorkflowNotFound(workflow_id.to_owned()))?,
    };
    std::fs::remove_file(&path)?;
    Ok(path)
}

fn is_regular_workflow_file(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_file())
        && matches!(
            path.extension().and_then(|e| e.to_str()),
            Some("yaml") | Some("yml") | Some("toml")
        )
}

/// A workflow definition file that could not be loaded during a directory scan.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkflowLoadError {
    /// File name relative to its search directory (e.g. `code-review.yaml`).
    pub file: String,
    /// Absolute path of the offending file (or directory, when the directory is unreadable).
    pub path: PathBuf,
    /// Human-readable parse / validation failure.
    pub reason: String,
}

/// Result of scanning workflow directories: every valid definition plus per-file failures.
///
/// One broken file never hides the valid ones (`FR-U8`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct WorkflowScanReport {
    pub workflows: Vec<WorkflowSpec>,
    pub errors: Vec<WorkflowLoadError>,
}

fn is_workflow_spec_file(path: &Path) -> bool {
    path.is_file()
        && matches!(
            path.extension().and_then(|e| e.to_str()),
            Some("yaml") | Some("yml") | Some("toml")
        )
}

fn display_file_name(path: &Path) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.display().to_string())
}

/// Scans `search_dirs` (earlier directories win on duplicate ids), loading every valid
/// workflow definition and collecting a [`WorkflowLoadError`] for each file that fails.
pub fn scan_workflows_in_dirs(search_dirs: &[PathBuf]) -> WorkflowScanReport {
    let mut by_id: HashMap<String, (WorkflowSpec, String)> = HashMap::new();
    let mut errors = Vec::new();
    for dir in search_dirs {
        if !dir.is_dir() {
            continue;
        }
        let read_dir = match std::fs::read_dir(dir) {
            Ok(rd) => rd,
            Err(err) => {
                errors.push(WorkflowLoadError {
                    file: display_file_name(dir),
                    path: dir.clone(),
                    reason: format!("cannot read workflows directory: {err}"),
                });
                continue;
            }
        };
        let mut entries: Vec<PathBuf> = read_dir
            .filter_map(|e| e.ok().map(|de| de.path()))
            .filter(|p| is_workflow_spec_file(p))
            .collect();
        entries.sort();
        for path in entries {
            let file = display_file_name(&path);
            match WorkflowSpec::from_file(&path) {
                Ok(spec) => {
                    if let Some((_, first_file)) = by_id.get(&spec.id) {
                        errors.push(WorkflowLoadError {
                            reason: format!(
                                "duplicate workflow id `{}` (already defined in `{first_file}`)",
                                spec.id
                            ),
                            file,
                            path,
                        });
                    } else {
                        by_id.insert(spec.id.clone(), (spec, file));
                    }
                }
                Err(err) => errors.push(WorkflowLoadError {
                    file,
                    path,
                    reason: err.to_string(),
                }),
            }
        }
    }
    let mut workflows: Vec<WorkflowSpec> = by_id.into_values().map(|(spec, _)| spec).collect();
    workflows.sort_by(|a, b| a.id.cmp(&b.id));
    WorkflowScanReport { workflows, errors }
}

/// Lists all valid workflow definitions across `search_dirs` (backing `workflow.list`).
///
/// Invalid files are skipped (and logged); use [`scan_workflows_in_dirs`] to get the
/// per-file errors as well.
pub fn list_workflows_in_dirs(search_dirs: &[PathBuf]) -> Result<Vec<WorkflowSpec>> {
    let report = scan_workflows_in_dirs(search_dirs);
    for err in &report.errors {
        tracing::warn!(
            file = %err.path.display(),
            reason = %err.reason,
            "skipping invalid workflow definition"
        );
    }
    Ok(report.workflows)
}

/// Finds a specific workflow definition by ID across `search_dirs`.
///
/// When the workflow is missing but a file named after it failed to load, the load
/// error is returned instead of a bare `WorkflowNotFound`.
pub fn find_workflow_in_dirs(search_dirs: &[PathBuf], workflow_id: &str) -> Result<WorkflowSpec> {
    let report = scan_workflows_in_dirs(search_dirs);
    if let Some(spec) = report.workflows.into_iter().find(|w| w.id == workflow_id) {
        return Ok(spec);
    }
    let broken = report.errors.into_iter().find(|e| {
        e.path
            .file_stem()
            .and_then(|s| s.to_str())
            .is_some_and(|stem| stem == workflow_id)
    });
    match broken {
        Some(err) => Err(PluginError::WorkflowSchema(format!(
            "workflow `{workflow_id}` failed to load from `{}`: {}",
            err.file, err.reason
        ))),
        None => Err(PluginError::WorkflowNotFound(workflow_id.to_owned())),
    }
}

/// Registers the built-in `"workflows"` [`CatalogSpec`] (`T5.3`) in [`ExtensionRegistry`].
pub fn register_workflows_catalog(
    registry: &ExtensionRegistry,
    search_dirs: Vec<PathBuf>,
) -> Result<()> {
    let dirs = Arc::new(search_dirs);
    registry.register_catalog(CatalogSpec {
        catalog_id: "workflows".to_owned(),
        plugin_id: "plugin-workflows".to_owned(),
        title: "Workflows".to_owned(),
        icon: Some("workflow".to_owned()),
        launch_schema: vec![
            LaunchParamField {
                name: "project_id".to_owned(),
                label: "Project".to_owned(),
                description: Some("Target project workspace".to_owned()),
                field_type: LaunchParamFieldType::Project,
                required: false,
                default: None,
            },
            LaunchParamField {
                name: "bot_id".to_owned(),
                label: "Bot".to_owned(),
                description: Some("Bot executing the workflow".to_owned()),
                field_type: LaunchParamFieldType::Bot,
                required: false,
                default: None,
            },
            LaunchParamField {
                name: "isolate_worktree".to_owned(),
                label: "Isolate Git Worktree".to_owned(),
                description: Some("Run in a dedicated task worktree branch".to_owned()),
                field_type: LaunchParamFieldType::Boolean,
                required: false,
                default: Some(serde_json::Value::Bool(true)),
            },
        ],
        list_items_fn: Arc::new(move || {
            let dirs = Arc::clone(&dirs);
            Box::pin(async move {
                let specs = list_workflows_in_dirs(&dirs)?;
                Ok(specs
                    .into_iter()
                    .map(|w| CatalogItem {
                        id: w.id,
                        title: w.name,
                        description: Some(w.description),
                        metadata: serde_json::json!({ "step_count": w.steps.len() }),
                        inputs: w.inputs,
                    })
                    .collect())
            })
        }),
        // Built into the app: open to every caller.
        agents: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workflows::journal::approval_key;
    use anyhow::Result;
    use bs_harnesses::TurnOutcome;
    use bs_proto::{BotId, NodeId, SessionKind, TriggerProvenance};
    use bs_sandbox::{DirectUnsandboxedTestRunner, NoopScrubber, WorktreeManager};
    use bs_storage::StorageDb;
    use std::sync::atomic::{AtomicU32, Ordering};
    use tempfile::TempDir;

    struct MockClaudeRunner {
        file_to_edit: String,
    }

    impl AgentRunner for MockClaudeRunner {
        fn run_turn<'a>(
            &'a self,
            req: TurnRequest,
            _events_tx: mpsc::Sender<HarnessEvent>,
            _cancel: CancellationToken,
        ) -> bs_harnesses::BoxFuture<'a, bs_harnesses::Result<TurnOutcome>> {
            let rel = self.file_to_edit.clone();
            Box::pin(async move {
                std::fs::write(req.workspace_root.join(&rel), "fixed = true\n")
                    .map_err(bs_harnesses::HarnessError::Io)?;
                Ok(TurnOutcome {
                    final_message: "implemented tax fix".to_owned(),
                    external_session_id: Some("mock_claude_1".to_owned()),
                    tool_calls_executed: 1,
                    cancelled: false,
                })
            })
        }
    }

    fn test_principal(session_id: &SessionId) -> McpSessionPrincipal {
        McpSessionPrincipal {
            node_id: NodeId::new("node_test"),
            project_id: None,
            bot_id: Some(BotId::new("bot_main")),
            session_id: session_id.clone(),
            session_kind: SessionKind::Task,
            trigger_provenance: TriggerProvenance::UserInteractive,
            subagent_id: None,
            coordinator: false,
        }
    }

    async fn init_git_repo(dir: &Path) -> Result<()> {
        run_git_cmd(dir, &["init"]).await?;
        run_git_cmd(dir, &["config", "user.email", "test@example.com"]).await?;
        run_git_cmd(dir, &["config", "user.name", "Test User"]).await?;
        std::fs::write(dir.join("solution.txt"), "fixed = false\n")?;
        run_git_cmd(dir, &["add", "solution.txt"]).await?;
        run_git_cmd(dir, &["commit", "-m", "initial"]).await?;
        Ok(())
    }

    #[tokio::test]
    async fn end_to_end_workflow_with_loop_worktree_commit_and_catalog() -> Result<()> {
        let tmp = TempDir::new()?;
        let repo_dir = tmp.path().join("repo");
        let worktrees_dir = tmp.path().join("worktrees");
        std::fs::create_dir_all(&repo_dir)?;
        init_git_repo(&repo_dir).await?;

        let session_id = SessionId::new_ulid();
        let wt_mgr = WorktreeManager::new();
        let wt = wt_mgr
            .create_task_worktree(
                &repo_dir,
                &worktrees_dir,
                &BotId::new("bot_main"),
                &session_id,
                "tax-fix",
            )
            .await?;

        // Marker script: fails on iter 1, creates pass marker, succeeds on iter 2.
        let marker = wt.worktree_path.join(".iter_once");
        let script = format!(
            "if [ -f '{}' ]; then echo 'PASS'; exit 0; else touch '{}'; echo 'FAIL_ITER_1' >&2; exit 1; fi",
            marker.display(),
            marker.display()
        );

        let yaml = format!(
            r#"
id: implement-loop-commit
name: Implement, Test Loop, & Commit
description: Runs mock claude, retries test loop, and commits inside TaskWorktree.
max_loop_iterations: 5
steps:
  - type: agent_prompt
    id: implement
    title: Implement via mock claude
    harness_or_bot: claude
    prompt_template: "Fix {{{{inputs.task}}}}"
    output_var: impl_summary
  - type: loop
    id: test_loop
    title: Run tests up to 3x
    until_expr:
      op: exit_code_zero
      step_id: run_tests
    max_iterations: 3
    step_timeout_sec: 30
    body:
      - type: exec
        id: run_tests
        title: Run test script
        program: sh
        args: ["-c", {script_json}]
        allow_nonzero: true
  - type: git_commit
    id: commit
    title: Commit fix
    message_template: "fix: {{{{vars.impl_summary}}}}"
    add_all_tracked: true
"#,
            script_json = serde_json::to_string(&script)?
        );

        let wf_dir = tmp.path().join("workflows");
        let spec = define_workflow_in_dir(&wf_dir, "implement-loop-commit", &yaml)?;

        // Register workflows catalog and verify listing
        let registry = ExtensionRegistry::new();
        register_workflows_catalog(&registry, vec![wf_dir.clone()])?;
        let items = registry
            .list_catalog_items("workflows", &crate::registry::CatalogPrincipal::User)
            .await?;
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].id, "implement-loop-commit");

        let db = StorageDb::open_in_memory().await?;
        db.run_migrations().await?;
        let engine = WorkflowEngine::new(db.workflows());
        let (ev_tx, mut ev_rx) = mpsc::channel(64);

        let exec_ctx = WorkflowExecContext {
            principal: test_principal(&session_id),
            workspace_root: wt.worktree_path.clone(),
            sandbox_runner: Arc::new(DirectUnsandboxedTestRunner::new_for_tests()),
            agent_runner: Arc::new(MockClaudeRunner {
                file_to_edit: "solution.txt".to_owned(),
            }),
            scrubber: Arc::new(NoopScrubber),
            default_harness: "claude".to_owned(),
            events_tx: Some(ev_tx),
            cancel: CancellationToken::new(),
        };

        let outcome = engine
            .run_workflow(
                &spec,
                &session_id,
                serde_json::json!({ "task": "billing tax" }),
                &exec_ctx,
            )
            .await?;

        assert_eq!(outcome.status, WorkflowRunStatus::Completed);
        assert!(outcome
            .dag_steps
            .iter()
            .all(|s| s.status == DagStepStatus::Completed));

        // Verify both loop iterations recorded in SQLite `workflow_steps`
        let steps = engine.journal().list_steps(&outcome.run_id).await?;
        let test_iters: Vec<i64> = steps
            .iter()
            .filter(|s| s.step_id == "run_tests" && s.status == "completed")
            .map(|s| s.iteration)
            .collect();
        assert_eq!(test_iters, vec![1, 2]);

        // Verify git commit created inside TaskWorktree
        let log_msg = run_git_cmd(&wt.worktree_path, &["log", "-1", "--pretty=%s"]).await?;
        assert_eq!(log_msg.trim(), "fix: implemented tax fix");

        // Verify DAG/Flow events emitted
        let mut saw_dag = false;
        let mut saw_flow = false;
        while let Ok(ev) = ev_rx.try_recv() {
            match ev {
                WorkflowEvent::DagUpdated { .. } => saw_dag = true,
                WorkflowEvent::FlowEmitted(_) => saw_flow = true,
                _ => {}
            }
        }
        assert!(saw_dag && saw_flow);
        Ok(())
    }

    #[tokio::test]
    async fn infinite_loop_terminates_at_max_iterations_with_loop_limit_exceeded() -> Result<()> {
        let tmp = TempDir::new()?;
        let yaml = r#"
id: always-fail-loop
name: Always Fail Loop
max_loop_iterations: 5
steps:
  - type: loop
    id: fail_loop
    until_expr:
      op: exit_code_zero
      step_id: fail_cmd
    max_iterations: 2
    step_timeout_sec: 10
    body:
      - type: exec
        id: fail_cmd
        title: Always fails
        program: sh
        args: ["-c", "exit 1"]
        allow_nonzero: true
"#;
        let spec = WorkflowSpec::from_yaml(yaml)?;
        let db = StorageDb::open_in_memory().await?;
        db.run_migrations().await?;
        let engine = WorkflowEngine::new(db.workflows());
        let session_id = SessionId::new_ulid();

        let exec_ctx = WorkflowExecContext {
            principal: test_principal(&session_id),
            workspace_root: tmp.path().to_path_buf(),
            sandbox_runner: Arc::new(DirectUnsandboxedTestRunner::new_for_tests()),
            agent_runner: Arc::new(MockClaudeRunner {
                file_to_edit: "unused.txt".to_owned(),
            }),
            scrubber: Arc::new(NoopScrubber),
            default_harness: "claude".to_owned(),
            events_tx: None,
            cancel: CancellationToken::new(),
        };

        let err = engine
            .run_workflow(&spec, &session_id, serde_json::json!({}), &exec_ctx)
            .await;
        assert!(
            matches!(
                err,
                Err(PluginError::LoopLimitExceeded {
                    ref step_id,
                    max_iterations: 2
                }) if step_id == "fail_loop"
            ),
            "expected LoopLimitExceeded, got {err:?}"
        );
        Ok(())
    }

    #[tokio::test]
    async fn resumes_from_sqlite_checkpoint_without_reexecuting_completed_steps() -> Result<()> {
        struct CountingRunner {
            calls: Arc<AtomicU32>,
        }

        impl AgentRunner for CountingRunner {
            fn run_turn<'a>(
                &'a self,
                _req: TurnRequest,
                _events_tx: mpsc::Sender<HarnessEvent>,
                _cancel: CancellationToken,
            ) -> bs_harnesses::BoxFuture<'a, bs_harnesses::Result<TurnOutcome>> {
                let calls = Arc::clone(&self.calls);
                Box::pin(async move {
                    calls.fetch_add(1, Ordering::SeqCst);
                    Ok(TurnOutcome {
                        final_message: "step1-ok".to_owned(),
                        external_session_id: None,
                        tool_calls_executed: 0,
                        cancelled: false,
                    })
                })
            }
        }

        let tmp = TempDir::new()?;
        let db_path = tmp.path().join("state.db");
        let spec = WorkflowSpec::from_yaml(
            r#"
id: checkpoint-resume
name: Checkpoint Resume
max_loop_iterations: 5
steps:
  - type: agent_prompt
    id: step1
    title: Expensive step 1
    prompt_template: "Analyze"
    output_var: analysis
  - type: human_approval
    id: gate
    title: Approve deploy
    prompt_template: "Proceed with {{vars.analysis}}?"
  - type: exec
    id: step3
    title: Finalize
    program: echo
    args: ["done-{{vars.analysis}}"]
"#,
        )?;

        let calls = Arc::new(AtomicU32::new(0));
        let session_id = SessionId::new_ulid();

        let paused_run_id = {
            let db = StorageDb::open_and_migrate(&db_path).await?;
            let engine = WorkflowEngine::new(db.workflows());
            let ctx = WorkflowExecContext {
                principal: test_principal(&session_id),
                workspace_root: tmp.path().to_path_buf(),
                sandbox_runner: Arc::new(DirectUnsandboxedTestRunner::new_for_tests()),
                agent_runner: Arc::new(CountingRunner {
                    calls: Arc::clone(&calls),
                }),
                scrubber: Arc::new(NoopScrubber),
                default_harness: "claude".to_owned(),
                events_tx: None,
                cancel: CancellationToken::new(),
            };
            let outcome = engine
                .run_workflow(&spec, &session_id, serde_json::json!({}), &ctx)
                .await?;
            assert_eq!(outcome.status, WorkflowRunStatus::WaitingInput);
            assert_eq!(outcome.paused_at_step.as_deref(), Some("gate"));
            assert_eq!(calls.load(Ordering::SeqCst), 1);
            outcome.run_id
        };

        // Simulate daemon restart by opening a fresh StorageDb + WorkflowEngine on the same SQLite file.
        let db2 = StorageDb::open_and_migrate(&db_path).await?;
        let engine2 = WorkflowEngine::new(db2.workflows());
        engine2
            .approve_human_step(&paused_run_id, "gate", true)
            .await?;

        let ctx2 = WorkflowExecContext {
            principal: test_principal(&session_id),
            workspace_root: tmp.path().to_path_buf(),
            sandbox_runner: Arc::new(DirectUnsandboxedTestRunner::new_for_tests()),
            agent_runner: Arc::new(CountingRunner {
                calls: Arc::clone(&calls),
            }),
            scrubber: Arc::new(NoopScrubber),
            default_harness: "claude".to_owned(),
            events_tx: None,
            cancel: CancellationToken::new(),
        };

        let mut specs_map = HashMap::new();
        specs_map.insert(spec.id.clone(), spec.clone());
        let resumed = engine2
            .resume_incomplete_workflows(&session_id, &specs_map, &ctx2)
            .await?;

        assert_eq!(resumed.len(), 1);
        assert_eq!(resumed[0].status, WorkflowRunStatus::Completed);
        // Crucial assertion: step1 was NOT re-executed after restart!
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert_eq!(
            resumed[0]
                .state
                .eval
                .steps
                .get("step3")
                .and_then(|s| s.stdout.as_deref())
                .map(str::trim),
            Some("done-step1-ok")
        );
        Ok(())
    }

    #[tokio::test]
    async fn catalog_scan_skips_invalid_files_and_reports_per_file_errors() -> Result<()> {
        let tmp = TempDir::new()?;
        let wf_dir = tmp.path().join("workflows");
        std::fs::create_dir_all(&wf_dir)?;
        std::fs::write(
            wf_dir.join("good.yaml"),
            "id: good\nname: Good Flow\nsteps:\n  - type: agent_prompt\n    id: s1\n    title: Step one\n    prompt_template: Do the thing.\n",
        )?;
        // Old (pre-fix) first-run seed: top-level `title` and untyped steps.
        std::fs::write(
            wf_dir.join("code-review.yaml"),
            "id: code-review\ntitle: Automated Branch Review\nsteps:\n  - id: analyze\n    label: Analyze\n    prompt: Summarize.\n",
        )?;
        std::fs::write(wf_dir.join("zz-dupe.toml"), "id = \"good\"\nname = \"Dupe\"\n\n[[steps]]\ntype = \"agent_prompt\"\nid = \"s1\"\ntitle = \"t\"\nprompt_template = \"p\"\n")?;
        std::fs::write(wf_dir.join("notes.md"), "ignored")?;

        let report = scan_workflows_in_dirs(std::slice::from_ref(&wf_dir));
        assert_eq!(report.workflows.len(), 1);
        assert_eq!(report.workflows[0].id, "good");
        assert_eq!(report.errors.len(), 2, "errors: {:?}", report.errors);
        let seed_err = report
            .errors
            .iter()
            .find(|e| e.file == "code-review.yaml")
            .expect("broken seed reported");
        assert!(seed_err.reason.contains("name") || seed_err.reason.contains("type"));
        assert!(report
            .errors
            .iter()
            .any(|e| e.file == "zz-dupe.toml" && e.reason.contains("duplicate")));

        // `list_workflows_in_dirs` / catalog keep serving the valid items.
        assert_eq!(
            list_workflows_in_dirs(std::slice::from_ref(&wf_dir))?.len(),
            1
        );
        let registry = ExtensionRegistry::new();
        register_workflows_catalog(&registry, vec![wf_dir.clone()])?;
        let items = registry
            .list_catalog_items("workflows", &crate::registry::CatalogPrincipal::User)
            .await?;
        assert_eq!(items.len(), 1);

        // `find_workflow_in_dirs` surfaces the load error for a broken file.
        assert_eq!(
            find_workflow_in_dirs(std::slice::from_ref(&wf_dir), "good")?.name,
            "Good Flow"
        );
        let err = find_workflow_in_dirs(std::slice::from_ref(&wf_dir), "code-review")
            .expect_err("broken workflow must not load");
        assert!(err.to_string().contains("code-review.yaml"), "{err}");
        assert!(matches!(
            find_workflow_in_dirs(std::slice::from_ref(&wf_dir), "missing"),
            Err(PluginError::WorkflowNotFound(_))
        ));
        Ok(())
    }

    fn plain_ctx(
        session_id: &SessionId,
        root: &Path,
        agent: Arc<dyn AgentRunner>,
    ) -> WorkflowExecContext {
        WorkflowExecContext {
            principal: test_principal(session_id),
            workspace_root: root.to_path_buf(),
            sandbox_runner: Arc::new(DirectUnsandboxedTestRunner::new_for_tests()),
            agent_runner: agent,
            scrubber: Arc::new(NoopScrubber),
            default_harness: "claude".to_owned(),
            events_tx: None,
            cancel: CancellationToken::new(),
        }
    }

    fn mock_agent() -> Arc<dyn AgentRunner> {
        Arc::new(MockClaudeRunner {
            file_to_edit: "unused.txt".to_owned(),
        })
    }

    /// Simulates an executor that recorded the start of `step_id` and then died: its lease is
    /// still in the row until it expires.
    async fn crash_during_step(
        engine: &WorkflowEngine,
        spec: &WorkflowSpec,
        session_id: &SessionId,
        step_id: &str,
        start_output: Option<serde_json::Value>,
    ) -> Result<WorkflowRunId> {
        let run_id = WorkflowRunId::new_ulid();
        let mut state = WorkflowRunState::default();
        let journal = engine.journal();
        journal
            .init_run(&run_id, session_id, &spec.id, &state)
            .await?;
        let LeaseAttempt::Acquired(lease) = journal
            .try_acquire_lease(&run_id, "dead_executor", Duration::from_millis(200))
            .await?
        else {
            anyhow::bail!("fresh run must be free");
        };
        journal
            .checkpoint_step_started(&lease, step_id, 0, start_output, &mut state)
            .await?;
        Ok(run_id)
    }

    /// Review-3 P2: while one executor runs (and renews its lease), another one is refused.
    #[tokio::test]
    async fn second_executor_is_refused_while_the_lease_is_renewed() -> Result<()> {
        struct BlockingRunner {
            started: Arc<tokio::sync::Notify>,
            release: Arc<tokio::sync::Notify>,
        }
        impl AgentRunner for BlockingRunner {
            fn run_turn<'a>(
                &'a self,
                _req: TurnRequest,
                _events_tx: mpsc::Sender<HarnessEvent>,
                _cancel: CancellationToken,
            ) -> bs_harnesses::BoxFuture<'a, bs_harnesses::Result<TurnOutcome>> {
                Box::pin(async move {
                    self.started.notify_one();
                    self.release.notified().await;
                    Ok(TurnOutcome {
                        final_message: "ok".to_owned(),
                        external_session_id: None,
                        tool_calls_executed: 0,
                        cancelled: false,
                    })
                })
            }
        }

        let tmp = TempDir::new()?;
        let spec = WorkflowSpec::from_yaml(
            "id: one\nname: One\nsteps:\n  - type: agent_prompt\n    id: a\n    title: A\n    prompt_template: go\n",
        )?;
        let db = StorageDb::open_in_memory().await?;
        db.run_migrations().await?;
        let engine = WorkflowEngine::new(db.workflows()).with_lease_ttl(Duration::from_millis(300));
        let session_id = SessionId::new_ulid();
        let run_id = WorkflowRunId::new_ulid();
        engine
            .journal()
            .init_run(&run_id, &session_id, &spec.id, &WorkflowRunState::default())
            .await?;

        let started = Arc::new(tokio::sync::Notify::new());
        let release = Arc::new(tokio::sync::Notify::new());
        let ctx = plain_ctx(
            &session_id,
            tmp.path(),
            Arc::new(BlockingRunner {
                started: Arc::clone(&started),
                release: Arc::clone(&release),
            }),
        );
        let first = {
            let (engine, spec, run_id, ctx) =
                (engine.clone(), spec.clone(), run_id.clone(), ctx.clone());
            tokio::spawn(async move { engine.resume_workflow_run(&spec, &run_id, &ctx).await })
        };
        started.notified().await;

        // Longer than the TTL: the first executor keeps renewing, so the second one gives up.
        let second = engine
            .resume_workflow_run(
                &spec,
                &run_id,
                &plain_ctx(&session_id, tmp.path(), mock_agent()),
            )
            .await;
        assert!(
            matches!(second, Err(PluginError::WorkflowRunBusy(_))),
            "{second:?}"
        );

        release.notify_one();
        let outcome = first.await??;
        assert_eq!(outcome.status, WorkflowRunStatus::Completed);
        Ok(())
    }

    /// Review-3 P2: an `exec` step that started before a crash is not run again blindly.
    /// The run waits for the user; approving runs it once more.
    #[tokio::test]
    async fn interrupted_exec_step_waits_for_the_user_before_it_runs_again() -> Result<()> {
        let tmp = TempDir::new()?;
        let counter = tmp.path().join("count.txt");
        let spec = WorkflowSpec::from_yaml(&format!(
            "id: deploy\nname: Deploy\nsteps:\n  - type: exec\n    id: push\n    title: Push\n    program: sh\n    args: [\"-c\", {}]\n",
            serde_json::to_string(&format!("echo x >> '{}'", counter.display()))?
        ))?;
        let db = StorageDb::open_in_memory().await?;
        db.run_migrations().await?;
        let engine = WorkflowEngine::new(db.workflows()).with_lease_ttl(Duration::from_millis(200));
        let session_id = SessionId::new_ulid();
        let run_id = crash_during_step(&engine, &spec, &session_id, "push", None).await?;
        let ctx = plain_ctx(&session_id, tmp.path(), mock_agent());

        let outcome = engine.resume_workflow_run(&spec, &run_id, &ctx).await?;
        assert_eq!(outcome.status, WorkflowRunStatus::WaitingInput);
        assert_eq!(outcome.paused_at_step.as_deref(), Some("push"));
        let prompt = outcome.state.eval.steps["push"].output["prompt"]
            .as_str()
            .unwrap_or_default()
            .to_owned();
        assert!(prompt.contains("no recorded result"), "{prompt}");
        assert!(!counter.exists(), "the step must not run again by itself");

        engine.approve_human_step(&run_id, "push", true).await?;
        let outcome = engine.resume_workflow_run(&spec, &run_id, &ctx).await?;
        assert_eq!(outcome.status, WorkflowRunStatus::Completed);
        assert_eq!(std::fs::read_to_string(&counter)?.lines().count(), 1);
        Ok(())
    }

    /// Review-3 P2: an `idempotent` exec step runs again after a crash without asking.
    #[tokio::test]
    async fn interrupted_idempotent_exec_step_runs_again() -> Result<()> {
        let tmp = TempDir::new()?;
        let spec = WorkflowSpec::from_yaml(
            "id: check\nname: Check\nsteps:\n  - type: exec\n    id: test\n    title: Test\n    program: echo\n    args: [ok]\n    idempotent: true\n",
        )?;
        let db = StorageDb::open_in_memory().await?;
        db.run_migrations().await?;
        let engine = WorkflowEngine::new(db.workflows()).with_lease_ttl(Duration::from_millis(200));
        let session_id = SessionId::new_ulid();
        let run_id = crash_during_step(&engine, &spec, &session_id, "test", None).await?;
        let outcome = engine
            .resume_workflow_run(
                &spec,
                &run_id,
                &plain_ctx(&session_id, tmp.path(), mock_agent()),
            )
            .await?;
        assert_eq!(outcome.status, WorkflowRunStatus::Completed);
        assert_eq!(
            outcome.state.eval.steps["test"]
                .stdout
                .as_deref()
                .map(str::trim),
            Some("ok")
        );
        Ok(())
    }

    /// Review-3 P2: a `git_commit` step that committed before the crash is recorded as done
    /// instead of committing a second time.
    #[tokio::test]
    async fn interrupted_git_commit_that_already_committed_is_not_repeated() -> Result<()> {
        let tmp = TempDir::new()?;
        init_git_repo(tmp.path()).await?;
        let spec = WorkflowSpec::from_yaml(
            "id: save\nname: Save\nsteps:\n  - type: git_commit\n    id: commit\n    title: Commit\n    message_template: \"save work\"\n    add_all_tracked: true\n",
        )?;
        let head_before = git_rev(tmp.path(), "HEAD").await;
        std::fs::write(tmp.path().join("solution.txt"), "fixed = true\n")?;
        run_git_cmd(tmp.path(), &["commit", "-am", "save work"]).await?;

        let db = StorageDb::open_in_memory().await?;
        db.run_migrations().await?;
        let engine = WorkflowEngine::new(db.workflows()).with_lease_ttl(Duration::from_millis(200));
        let session_id = SessionId::new_ulid();
        let run_id = crash_during_step(
            &engine,
            &spec,
            &session_id,
            "commit",
            Some(serde_json::json!({ "head_before": head_before, "message": "save work" })),
        )
        .await?;
        let outcome = engine
            .resume_workflow_run(
                &spec,
                &run_id,
                &plain_ctx(&session_id, tmp.path(), mock_agent()),
            )
            .await?;
        assert_eq!(outcome.status, WorkflowRunStatus::Completed);
        let count = run_git_cmd(tmp.path(), &["rev-list", "--count", "HEAD"]).await?;
        assert_eq!(
            count.trim(),
            "2",
            "exactly one commit on top of the initial one"
        );
        Ok(())
    }

    /// Review-3 P2: nested loops give every body pass its own journal row, so a completed row
    /// of an earlier outer pass is never written again.
    #[tokio::test]
    async fn nested_loop_passes_have_distinct_journal_rows() -> Result<()> {
        let tmp = TempDir::new()?;
        let spec = WorkflowSpec::from_yaml(
            r#"
id: nested
name: Nested
steps:
  - type: loop
    id: outer
    until_expr: { op: equals, left: "{{steps.inner_step.iteration}}", right: 53 }
    max_iterations: 2
    body:
      - type: loop
        id: inner
        until_expr: { op: equals, left: "x", right: "x" }
        max_iterations: 2
        body:
          - type: exec
            id: inner_step
            title: Inner
            program: echo
            args: [hi]
"#,
        )?;
        let db = StorageDb::open_in_memory().await?;
        db.run_migrations().await?;
        let engine = WorkflowEngine::new(db.workflows());
        let session_id = SessionId::new_ulid();
        let outcome = engine
            .run_workflow(
                &spec,
                &session_id,
                serde_json::json!({}),
                &plain_ctx(&session_id, tmp.path(), mock_agent()),
            )
            .await?;
        assert_eq!(outcome.status, WorkflowRunStatus::Completed);
        let steps = engine.journal().list_steps(&outcome.run_id).await?;
        let mut inner: Vec<i64> = steps
            .iter()
            .filter(|s| s.step_id == "inner_step" && s.status == "completed")
            .map(|s| s.iteration)
            .collect();
        inner.sort_unstable();
        assert_eq!(inner, vec![27, 53]);
        Ok(())
    }

    /// Review-3 P10: an `exec` step outside a loop has a timeout; its process is killed.
    #[tokio::test]
    async fn exec_step_outside_a_loop_times_out_and_its_process_is_killed() -> Result<()> {
        let tmp = TempDir::new()?;
        let late = tmp.path().join("late.txt");
        let spec = WorkflowSpec::from_yaml(&format!(
            "id: slow\nname: Slow\nsteps:\n  - type: exec\n    id: hang\n    title: Hang\n    program: sh\n    args: [\"-c\", {}]\n    timeout_sec: 1\n",
            serde_json::to_string(&format!("sleep 2; echo late > '{}'", late.display()))?
        ))?;
        let db = StorageDb::open_in_memory().await?;
        db.run_migrations().await?;
        let engine = WorkflowEngine::new(db.workflows());
        let session_id = SessionId::new_ulid();
        let started = std::time::Instant::now();
        let err = engine
            .run_workflow(
                &spec,
                &session_id,
                serde_json::json!({}),
                &plain_ctx(&session_id, tmp.path(), mock_agent()),
            )
            .await;
        assert!(
            matches!(err, Err(PluginError::StepTimeout { ref step_id, timeout_sec: 1 }) if step_id == "hang"),
            "{err:?}"
        );
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "{:?}",
            started.elapsed()
        );
        tokio::time::sleep(Duration::from_millis(1500)).await;
        assert!(!late.exists(), "the timed-out process must be killed");
        let runs = db
            .workflows()
            .list_workflow_runs_for_session(&session_id)
            .await?;
        assert_eq!(runs[0].status, "failed");
        let steps = engine.journal().list_steps(&runs[0].run_id).await?;
        assert_eq!(steps[0].status, "failed");
        Ok(())
    }

    /// Review-3 P10: a cancel reaches the running agent turn, and no later step starts.
    #[tokio::test]
    async fn cancel_reaches_the_agent_turn_and_stops_the_run() -> Result<()> {
        struct WaitForCancel {
            started: Arc<tokio::sync::Notify>,
            saw_cancel: Arc<AtomicBool>,
        }
        impl AgentRunner for WaitForCancel {
            fn run_turn<'a>(
                &'a self,
                _req: TurnRequest,
                _events_tx: mpsc::Sender<HarnessEvent>,
                cancel: CancellationToken,
            ) -> bs_harnesses::BoxFuture<'a, bs_harnesses::Result<TurnOutcome>> {
                Box::pin(async move {
                    self.started.notify_one();
                    cancel.cancelled().await;
                    self.saw_cancel.store(true, Ordering::SeqCst);
                    Err(bs_harnesses::HarnessError::Cancelled)
                })
            }
        }

        let tmp = TempDir::new()?;
        let after = tmp.path().join("after.txt");
        let spec = WorkflowSpec::from_yaml(&format!(
            "id: c\nname: C\nsteps:\n  - type: agent_prompt\n    id: think\n    title: Think\n    prompt_template: go\n  - type: exec\n    id: after\n    title: After\n    program: touch\n    args: [{}]\n",
            serde_json::to_string(&after.display().to_string())?
        ))?;
        let db = StorageDb::open_in_memory().await?;
        db.run_migrations().await?;
        let engine = WorkflowEngine::new(db.workflows());
        let session_id = SessionId::new_ulid();
        let started = Arc::new(tokio::sync::Notify::new());
        let saw_cancel = Arc::new(AtomicBool::new(false));
        let ctx = plain_ctx(
            &session_id,
            tmp.path(),
            Arc::new(WaitForCancel {
                started: Arc::clone(&started),
                saw_cancel: Arc::clone(&saw_cancel),
            }),
        );
        let run = {
            let (engine, spec, session_id, ctx) = (
                engine.clone(),
                spec.clone(),
                session_id.clone(),
                ctx.clone(),
            );
            tokio::spawn(async move {
                engine
                    .run_workflow(&spec, &session_id, serde_json::json!({}), &ctx)
                    .await
            })
        };
        started.notified().await;
        ctx.cancel.cancel();
        let res = tokio::time::timeout(Duration::from_secs(5), run).await??;
        assert!(res.is_err(), "{res:?}");
        assert!(saw_cancel.load(Ordering::SeqCst));
        assert!(!after.exists(), "no step may start after a cancel");
        Ok(())
    }

    /// Review-3 P10: the run has a time budget that adds up over resumes.
    #[tokio::test]
    async fn run_time_budget_stops_a_long_step_and_counts_across_resumes() -> Result<()> {
        let tmp = TempDir::new()?;
        let spec = WorkflowSpec::from_yaml(
            "id: b\nname: B\nrun_timeout_sec: 1\nsteps:\n  - type: exec\n    id: long\n    title: Long\n    program: sleep\n    args: [\"5\"]\n",
        )?;
        let db = StorageDb::open_in_memory().await?;
        db.run_migrations().await?;
        let engine = WorkflowEngine::new(db.workflows());
        let session_id = SessionId::new_ulid();
        let ctx = plain_ctx(&session_id, tmp.path(), mock_agent());
        let err = engine
            .run_workflow(&spec, &session_id, serde_json::json!({}), &ctx)
            .await;
        assert!(
            matches!(
                err,
                Err(PluginError::RunDeadlineExceeded { timeout_sec: 1 })
            ),
            "{err:?}"
        );

        // A run that already used its budget in earlier drives stops before its next step.
        let run_id = WorkflowRunId::new_ulid();
        let used = WorkflowRunState {
            active_ms: 1_500,
            ..Default::default()
        };
        engine
            .journal()
            .init_run(&run_id, &session_id, &spec.id, &used)
            .await?;
        let started = std::time::Instant::now();
        let err = engine.resume_workflow_run(&spec, &run_id, &ctx).await;
        assert!(
            matches!(err, Err(PluginError::RunDeadlineExceeded { .. })),
            "{err:?}"
        );
        assert!(started.elapsed() < Duration::from_millis(500));
        Ok(())
    }

    /// Review-3 P11: loop passes are counted over the whole run and across resumes, so the
    /// run stops at the run-wide budget even if the workflow file changed between resumes.
    #[tokio::test]
    async fn loop_passes_are_counted_against_a_run_wide_budget() -> Result<()> {
        let tmp = TempDir::new()?;
        let spec = WorkflowSpec::from_yaml(
            "id: l\nname: L\nsteps:\n  - type: loop\n    id: again\n    until_expr: {op: equals, left: a, right: b}\n    max_iterations: 3\n    body:\n      - {type: exec, id: tick, title: Tick, program: echo}\n",
        )?;
        let db = StorageDb::open_in_memory().await?;
        db.run_migrations().await?;
        let engine = WorkflowEngine::new(db.workflows());
        let session_id = SessionId::new_ulid();
        let run_id = WorkflowRunId::new_ulid();
        let used = WorkflowRunState {
            loop_passes: HARD_MAX_TOTAL_LOOP_PASSES - 1,
            ..Default::default()
        };
        engine
            .journal()
            .init_run(&run_id, &session_id, &spec.id, &used)
            .await?;
        let err = engine
            .resume_workflow_run(
                &spec,
                &run_id,
                &plain_ctx(&session_id, tmp.path(), mock_agent()),
            )
            .await;
        assert!(
            matches!(err, Err(PluginError::LoopBudgetExceeded { limit }) if limit == HARD_MAX_TOTAL_LOOP_PASSES),
            "{err:?}"
        );
        let steps = engine.journal().list_steps(&run_id).await?;
        let ticks = steps.iter().filter(|s| s.step_id == "tick").count();
        assert_eq!(ticks, 1, "only the one pass left in the budget ran");
        Ok(())
    }

    /// Review-3 P12: an approval inside a loop asks again on every pass, and a decision is
    /// only accepted while the run waits at that step.
    #[tokio::test]
    async fn loop_approval_asks_on_every_pass_and_needs_a_waiting_run() -> Result<()> {
        let tmp = TempDir::new()?;
        let counter = tmp.path().join("ticks.txt");
        let spec = WorkflowSpec::from_yaml(&format!(
            r#"
id: gated
name: Gated
steps:
  - type: loop
    id: rounds
    until_expr: {{ op: equals, left: "{{{{steps.gate.iteration}}}}", right: 2 }}
    max_iterations: 3
    body:
      - type: exec
        id: tick
        title: Tick
        program: sh
        args: ["-c", {script}]
      - type: human_approval
        id: gate
        prompt_template: "Go on?"
"#,
            script = serde_json::to_string(&format!("echo x >> '{}'", counter.display()))?
        ))?;
        let db = StorageDb::open_in_memory().await?;
        db.run_migrations().await?;
        let engine = WorkflowEngine::new(db.workflows());
        let session_id = SessionId::new_ulid();
        let ctx = plain_ctx(&session_id, tmp.path(), mock_agent());

        let first = engine
            .run_workflow(&spec, &session_id, serde_json::json!({}), &ctx)
            .await?;
        assert_eq!(first.status, WorkflowRunStatus::WaitingInput);
        let run_id = first.run_id;
        assert_eq!(
            first.state.waiting,
            Some(WaitingStep {
                step_id: "gate".to_owned(),
                iteration: 1
            })
        );
        // A decision for another step is refused.
        assert!(matches!(
            engine.approve_human_step(&run_id, "tick", true).await,
            Err(PluginError::WorkflowNotWaiting(_))
        ));
        engine.approve_human_step(&run_id, "gate", true).await?;
        // A second answer is refused: the run no longer waits.
        assert!(matches!(
            engine.approve_human_step(&run_id, "gate", false).await,
            Err(PluginError::WorkflowNotWaiting(_))
        ));

        // The second pass asks again instead of reusing the first decision.
        let second = engine.resume_workflow_run(&spec, &run_id, &ctx).await?;
        assert_eq!(second.status, WorkflowRunStatus::WaitingInput, "{second:?}");
        assert_eq!(
            second.state.waiting,
            Some(WaitingStep {
                step_id: "gate".to_owned(),
                iteration: 2
            })
        );
        assert_eq!(std::fs::read_to_string(&counter)?.lines().count(), 2);
        let decision = second
            .state
            .approvals
            .get(&approval_key("gate", 1))
            .copied();
        assert!(decision.is_some_and(|d| d.approved && d.decided_at_ms > 0));

        engine.approve_human_step(&run_id, "gate", true).await?;
        let done = engine.resume_workflow_run(&spec, &run_id, &ctx).await?;
        assert_eq!(done.status, WorkflowRunStatus::Completed);
        assert_eq!(std::fs::read_to_string(&counter)?.lines().count(), 2);

        // A finished run takes no decision.
        assert!(matches!(
            engine.approve_human_step(&run_id, "gate", true).await,
            Err(PluginError::WorkflowNotWaiting(_))
        ));
        Ok(())
    }

    #[test]
    fn define_get_and_delete_workflow_files() -> Result<()> {
        let tmp = TempDir::new()?;
        let dir = tmp.path().join("workflows");
        let yaml = "id: w\nname: W\nsteps:\n  - {type: exec, id: a, title: A, program: echo}\n";
        let toml_text = "id = \"w\"\nname = \"W2\"\n[[steps]]\ntype = \"exec\"\nid = \"a\"\ntitle = \"A\"\nprogram = \"echo\"\n";
        define_workflow_in_dir(&dir, "w", yaml)?;
        assert!(dir.join("w.yaml").is_file());
        // Redefining in TOML replaces the YAML file instead of leaving a duplicate id.
        define_workflow_in_dir(&dir, "w", toml_text)?;
        assert!(dir.join("w.toml").is_file());
        assert!(!dir.join("w.yaml").exists());
        // Another workflow's file is never removed.
        std::fs::write(
            dir.join("other.yaml"),
            "id: other\nname: O\nsteps:\n  - {type: exec, id: a, title: A, program: echo}\n",
        )?;

        let dirs = [dir.clone(), tmp.path().join("global")];
        let (source, index) = read_workflow_source_in_dirs(&dirs, "w")?;
        assert_eq!((source.as_str(), index), (toml_text, 0));
        assert!(matches!(
            read_workflow_source_in_dirs(&dirs, "missing"),
            Err(PluginError::WorkflowNotFound(_))
        ));

        // A symbolic link is not read as a definition.
        #[cfg(unix)]
        {
            std::fs::write(
                tmp.path().join("secret.yaml"),
                yaml.replace("id: w", "id: s"),
            )?;
            std::os::unix::fs::symlink(tmp.path().join("secret.yaml"), dir.join("s.yaml"))?;
            assert!(read_workflow_source_in_dirs(&dirs, "s").is_err());
            // Deleting it removes the link only.
            delete_workflow_in_dir(&dir, "s")?;
            assert!(tmp.path().join("secret.yaml").is_file());
            assert!(std::fs::symlink_metadata(dir.join("s.yaml")).is_err());
        }

        let removed = delete_workflow_in_dir(&dir, "w")?;
        assert_eq!(removed, dir.join("w.toml"));
        assert!(dir.join("other.yaml").is_file());
        assert!(matches!(
            delete_workflow_in_dir(&dir, "w"),
            Err(PluginError::WorkflowNotFound(_))
        ));
        for bad in ["../other", "a/b", ""] {
            assert!(delete_workflow_in_dir(&dir, bad).is_err(), "{bad}");
        }
        // A file that does not load can still be deleted by its name.
        std::fs::write(dir.join("broken.yaml"), "id: [")?;
        delete_workflow_in_dir(&dir, "broken")?;
        assert!(!dir.join("broken.yaml").exists());
        Ok(())
    }
}
