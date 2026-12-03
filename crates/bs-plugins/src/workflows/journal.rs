//! Durable SQLite checkpoint journal backed by `WorkflowsRepo` (`T5.3`).
//!
//! Every checkpoint of a running workflow is written by the executor that holds the run lease
//! (review-3 P2). The lease is a row-level claim with an expiry that the holder renews while it
//! runs; writes check the holder in the same transaction, so an executor that lost the lease
//! cannot overwrite the run, and a `completed` step row is never written again.

use crate::error::{PluginError, Result};
use crate::workflows::schema::{StepExecutionOutput, WorkflowEvalContext};
use bs_proto::{DagStepStatus, SessionId, WorkflowRunId};
use bs_storage::{
    FencedWrite, WorkflowLeaseAcquire, WorkflowRunRecord, WorkflowRunUpdate, WorkflowStepRecord,
    WorkflowsRepo,
};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::time::{Duration, Instant};

/// Execution status persisted in `workflow_runs.status`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkflowRunStatus {
    Running,
    WaitingInput,
    Completed,
    Failed,
}

impl WorkflowRunStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::WaitingInput => "waiting_input",
            Self::Completed => "completed",
            Self::Failed => "failed",
        }
    }

    pub fn from_db_str(s: &str) -> Self {
        match s {
            "waiting_input" => Self::WaitingInput,
            "completed" => Self::Completed,
            "failed" => Self::Failed,
            _ => Self::Running,
        }
    }
}

/// The step a paused run waits at.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WaitingStep {
    pub step_id: String,
    pub iteration: u32,
}

/// A recorded human decision.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApprovalDecision {
    pub approved: bool,
    pub decided_at_ms: i64,
}

/// Key of a decision in [`WorkflowRunState::approvals`]: one per step and iteration, so a
/// loop asks again on every pass (review-3 P12).
pub fn approval_key(step_id: &str, iteration: u32) -> String {
    format!("{step_id}#{iteration}")
}

/// Serializable run checkpoint stored in `workflow_runs.state_json`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct WorkflowRunState {
    pub eval: WorkflowEvalContext,
    #[serde(default)]
    pub loop_iterations: BTreeMap<String, u32>,
    /// Decisions recorded before review-3 P12, keyed by step id only. Read for iteration 0.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub approval_granted: BTreeMap<String, bool>,
    /// Human decisions keyed by [`approval_key`].
    #[serde(default)]
    pub approvals: BTreeMap<String, ApprovalDecision>,
    /// The step the run waits at, while it is `waiting_input`.
    #[serde(default)]
    pub waiting: Option<WaitingStep>,
    #[serde(default)]
    pub last_error: Option<String>,
    /// Execution time used so far, in milliseconds, over every executor that ran the run
    /// (time spent waiting for a human approval does not count). Checked against the run's
    /// time budget (review-3 P10).
    #[serde(default)]
    pub active_ms: u64,
    /// Loop body passes run so far, over all loops (review-3 P11).
    #[serde(default)]
    pub loop_passes: u32,
}

impl WorkflowRunState {
    /// The decision for `step_id` at `iteration`, if one was recorded.
    pub fn approval(&self, step_id: &str, iteration: u32) -> Option<bool> {
        self.approvals
            .get(&approval_key(step_id, iteration))
            .map(|d| d.approved)
            .or_else(|| {
                (iteration == 0)
                    .then(|| self.approval_granted.get(step_id).copied())
                    .flatten()
            })
    }

    /// Removes and returns the decision for `step_id` at `iteration` (a decision that is used
    /// once, like the approval to re-run an interrupted step).
    pub fn take_approval(&mut self, step_id: &str, iteration: u32) -> Option<bool> {
        let decision = self.approval(step_id, iteration);
        self.approvals.remove(&approval_key(step_id, iteration));
        if iteration == 0 {
            self.approval_granted.remove(step_id);
        }
        decision
    }
}

/// The run lease one executor holds while it drives a run (review-3 P2).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunLease {
    run_id: WorkflowRunId,
    owner: String,
    /// Execution time used before this executor took the run, and when it started counting.
    clock: Option<(u64, Instant)>,
}

impl RunLease {
    /// The run this lease is for.
    pub fn run_id(&self) -> &WorkflowRunId {
        &self.run_id
    }

    /// The unique id of the executor that holds the lease.
    pub fn owner(&self) -> &str {
        &self.owner
    }

    /// Starts counting this executor's execution time on top of `base_ms` (the time earlier
    /// executors used). Every checkpoint written with the lease stores the total in
    /// [`WorkflowRunState::active_ms`].
    pub fn with_active_clock(mut self, base_ms: u64) -> Self {
        self.clock = Some((base_ms, Instant::now()));
        self
    }

    /// Execution time of the run so far, when the clock runs.
    pub fn active_ms(&self) -> Option<u64> {
        self.clock.map(|(base, since)| {
            base.saturating_add(u64::try_from(since.elapsed().as_millis()).unwrap_or(u64::MAX))
        })
    }
}

/// Result of [`WorkflowJournal::try_acquire_lease`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LeaseAttempt {
    Acquired(RunLease),
    /// Another executor holds a live lease until `expires_at_ms`.
    Held {
        owner: String,
        expires_at_ms: i64,
    },
}

/// Step rows of a run, as loaded for a resume.
#[derive(Debug, Clone, Default)]
pub struct StepCheckpoints {
    /// Steps that finished successfully, keyed by `(step_id, iteration)`.
    pub completed: HashMap<(String, u32), WorkflowStepRecord>,
    /// Steps with a start record and no finish record (status `running`): the executor
    /// stopped while they ran, or they are paused (`human_approval`, control steps).
    pub started: HashMap<(String, u32), WorkflowStepRecord>,
}

/// Durable checkpoint wrapper over [`WorkflowsRepo`].
#[derive(Debug, Clone)]
pub struct WorkflowJournal {
    repo: WorkflowsRepo,
}

fn now_ms() -> i64 {
    Utc::now().timestamp_millis()
}

fn ttl_ms(ttl: Duration) -> i64 {
    i64::try_from(ttl.as_millis()).unwrap_or(i64::MAX)
}

fn step_status_str(status: DagStepStatus) -> &'static str {
    match status {
        DagStepStatus::Pending => "pending",
        DagStepStatus::Running => "running",
        DagStepStatus::Completed => "completed",
        DagStepStatus::Failed => "failed",
        DagStepStatus::Skipped => "skipped",
    }
}

impl WorkflowJournal {
    pub fn new(repo: WorkflowsRepo) -> Self {
        Self { repo }
    }

    /// Persists the initial workflow run row before step 1 begins. Fails when the run exists.
    pub async fn init_run(
        &self,
        run_id: &WorkflowRunId,
        session_id: &SessionId,
        workflow_id: &str,
        state: &WorkflowRunState,
    ) -> Result<()> {
        let record = WorkflowRunRecord {
            run_id: run_id.clone(),
            session_id: session_id.clone(),
            workflow_id: workflow_id.to_owned(),
            status: WorkflowRunStatus::Running.as_str().to_owned(),
            current_step_id: None,
            state: serde_json::to_value(state)?,
            updated_at_ms: now_ms(),
        };
        self.repo.insert_workflow_run(&record).await?;
        Ok(())
    }

    /// Tries to take the run lease for `owner` for `ttl`.
    pub async fn try_acquire_lease(
        &self,
        run_id: &WorkflowRunId,
        owner: &str,
        ttl: Duration,
    ) -> Result<LeaseAttempt> {
        match self
            .repo
            .try_acquire_workflow_run_lease(run_id, owner, now_ms(), ttl_ms(ttl))
            .await?
        {
            WorkflowLeaseAcquire::Acquired => Ok(LeaseAttempt::Acquired(RunLease {
                run_id: run_id.clone(),
                owner: owner.to_owned(),
                clock: None,
            })),
            WorkflowLeaseAcquire::Held {
                owner,
                expires_at_ms,
            } => Ok(LeaseAttempt::Held {
                owner,
                expires_at_ms,
            }),
            WorkflowLeaseAcquire::Missing => {
                Err(PluginError::WorkflowNotFound(format!("run {run_id}")))
            }
        }
    }

    /// Extends `lease` by `ttl`. Returns `false` when another executor took the run.
    pub async fn renew_lease(&self, lease: &RunLease, ttl: Duration) -> Result<bool> {
        Ok(self
            .repo
            .renew_workflow_run_lease(&lease.run_id, &lease.owner, now_ms(), ttl_ms(ttl))
            .await?)
    }

    /// Gives up `lease`.
    pub async fn release_lease(&self, lease: &RunLease) -> Result<()> {
        Ok(self
            .repo
            .release_workflow_run_lease(&lease.run_id, &lease.owner)
            .await?)
    }

    async fn write_fenced(
        &self,
        lease: &RunLease,
        step: Option<&WorkflowStepRecord>,
        status: WorkflowRunStatus,
        current_step_id: Option<&str>,
        state: &mut WorkflowRunState,
    ) -> Result<()> {
        if let Some(active_ms) = lease.active_ms() {
            state.active_ms = active_ms;
        }
        let update = WorkflowRunUpdate {
            status: status.as_str().to_owned(),
            current_step_id: current_step_id.map(ToOwned::to_owned),
            state: serde_json::to_value(state)?,
            updated_at_ms: now_ms(),
        };
        match self
            .repo
            .write_workflow_checkpoint(&lease.run_id, &lease.owner, step, &update)
            .await?
        {
            FencedWrite::Written => Ok(()),
            FencedWrite::LeaseLost => Err(PluginError::WorkflowLeaseLost(
                lease.run_id.as_str().to_owned(),
            )),
            FencedWrite::StepAlreadyCompleted => {
                let (step_id, iteration) = step
                    .map(|s| (s.step_id.clone(), s.iteration))
                    .unwrap_or_default();
                Err(PluginError::WorkflowStepAlreadyCompleted { step_id, iteration })
            }
        }
    }

    /// Records that `step_id` (at `iteration`) has started and updates the run checkpoint.
    /// `start_output` is kept on the step row for recovery (for example the commit a
    /// `git_commit` step started from).
    pub async fn checkpoint_step_started(
        &self,
        lease: &RunLease,
        step_id: &str,
        iteration: u32,
        start_output: Option<serde_json::Value>,
        state: &mut WorkflowRunState,
    ) -> Result<()> {
        state
            .eval
            .steps
            .entry(step_id.to_owned())
            .and_modify(|s| {
                s.status = DagStepStatus::Running;
                s.iteration = iteration;
            })
            .or_insert_with(|| StepExecutionOutput {
                iteration,
                status: DagStepStatus::Running,
                ..Default::default()
            });
        let step = WorkflowStepRecord {
            run_id: lease.run_id.clone(),
            step_id: step_id.to_owned(),
            iteration: i64::from(iteration),
            status: "running".to_owned(),
            output: start_output,
            started_at_ms: Some(now_ms()),
            finished_at_ms: None,
        };
        self.write_fenced(
            lease,
            Some(&step),
            WorkflowRunStatus::Running,
            Some(step_id),
            state,
        )
        .await
    }

    /// Records completion/failure/pause of `step_id` (at `iteration`) and updates the run
    /// checkpoint, in one transaction.
    #[allow(clippy::too_many_arguments)]
    pub async fn checkpoint_step_finished(
        &self,
        lease: &RunLease,
        step_id: &str,
        iteration: u32,
        status: DagStepStatus,
        output: &StepExecutionOutput,
        run_status: WorkflowRunStatus,
        state: &mut WorkflowRunState,
    ) -> Result<()> {
        state.eval.steps.insert(step_id.to_owned(), output.clone());
        let step = WorkflowStepRecord {
            run_id: lease.run_id.clone(),
            step_id: step_id.to_owned(),
            iteration: i64::from(iteration),
            status: step_status_str(status).to_owned(),
            output: Some(serde_json::to_value(output)?),
            started_at_ms: None,
            finished_at_ms: Some(now_ms()),
        };
        self.write_fenced(lease, Some(&step), run_status, Some(step_id), state)
            .await
    }

    /// Updates the top-level `workflow_runs` checkpoint row as the lease holder.
    pub async fn checkpoint_run(
        &self,
        lease: &RunLease,
        status: WorkflowRunStatus,
        current_step_id: Option<&str>,
        state: &mut WorkflowRunState,
    ) -> Result<()> {
        self.write_fenced(lease, None, status, current_step_id, state)
            .await
    }

    /// Marks a run that no executor has claimed yet as failed (for example when its session
    /// could not start). Returns `false` when the run already moved on.
    pub async fn fail_unclaimed_run(
        &self,
        run_id: &WorkflowRunId,
        state: &WorkflowRunState,
    ) -> Result<bool> {
        let now = now_ms();
        Ok(self
            .repo
            .update_workflow_run_if(
                run_id,
                WorkflowRunStatus::Running.as_str(),
                None,
                now,
                &WorkflowRunUpdate {
                    status: WorkflowRunStatus::Failed.as_str().to_owned(),
                    current_step_id: None,
                    state: serde_json::to_value(state)?,
                    updated_at_ms: now,
                },
            )
            .await?)
    }

    /// Loads a persisted run record, decoded [`WorkflowRunState`], and step checkpoints.
    pub async fn load_checkpoint(
        &self,
        run_id: &WorkflowRunId,
    ) -> Result<(WorkflowRunRecord, WorkflowRunState, StepCheckpoints)> {
        let run = self
            .repo
            .get_workflow_run(run_id)
            .await?
            .ok_or_else(|| PluginError::WorkflowNotFound(format!("run {run_id}")))?;
        let state: WorkflowRunState = serde_json::from_value(run.state.clone())?;
        let steps = self.repo.list_workflow_steps(run_id).await?;
        let mut checkpoints = StepCheckpoints::default();
        for step in steps {
            let Ok(iter_u32) = u32::try_from(step.iteration) else {
                continue;
            };
            let key = (step.step_id.clone(), iter_u32);
            match step.status.as_str() {
                "completed" => {
                    checkpoints.completed.insert(key, step);
                }
                "running" => {
                    checkpoints.started.insert(key, step);
                }
                _ => {}
            }
        }
        Ok((run, state, checkpoints))
    }

    /// Lists all step execution records for `run_id`.
    pub async fn list_steps(&self, run_id: &WorkflowRunId) -> Result<Vec<WorkflowStepRecord>> {
        Ok(self.repo.list_workflow_steps(run_id).await?)
    }

    /// Lists incomplete runs (`running` or `waiting_input`) bound to `session_id`.
    pub async fn list_incomplete_for_session(
        &self,
        session_id: &SessionId,
    ) -> Result<Vec<WorkflowRunRecord>> {
        let runs = self.repo.list_workflow_runs_for_session(session_id).await?;
        Ok(runs
            .into_iter()
            .filter(|r| r.status == "running" || r.status == "waiting_input")
            .collect())
    }

    /// Records a human decision for the step a paused run waits at (review-3 P12).
    ///
    /// The run must be `waiting_input` at `step_id`. The decision is keyed by the step and the
    /// iteration it waits in, so a loop asks again on its next pass, and it is written with a
    /// compare-and-set on the waiting state: a second answer, or an answer for a run that moved
    /// on, is refused.
    pub async fn record_human_approval(
        &self,
        run_id: &WorkflowRunId,
        step_id: &str,
        approved: bool,
    ) -> Result<()> {
        let (run, mut state, _) = self.load_checkpoint(run_id).await?;
        if WorkflowRunStatus::from_db_str(&run.status) != WorkflowRunStatus::WaitingInput
            || run.current_step_id.as_deref() != Some(step_id)
        {
            return Err(PluginError::WorkflowNotWaiting(format!(
                "run {run_id} is not waiting for a decision at step `{step_id}`"
            )));
        }
        let iteration = match &state.waiting {
            Some(waiting) if waiting.step_id == step_id => waiting.iteration,
            Some(waiting) => {
                return Err(PluginError::WorkflowNotWaiting(format!(
                    "run {run_id} waits at step `{}`, not `{step_id}`",
                    waiting.step_id
                )))
            }
            // A run paused before decisions had iterations.
            None => state.eval.steps.get(step_id).map_or(0, |s| s.iteration),
        };
        if state.approval(step_id, iteration).is_some() {
            return Err(PluginError::WorkflowNotWaiting(format!(
                "step `{step_id}` of run {run_id} already has a decision"
            )));
        }
        let now = now_ms();
        state.approvals.insert(
            approval_key(step_id, iteration),
            ApprovalDecision {
                approved,
                decided_at_ms: now,
            },
        );
        state.waiting = None;
        let next_status = if approved {
            WorkflowRunStatus::Running
        } else {
            WorkflowRunStatus::Failed
        };
        if !approved {
            state.last_error = Some(format!("human approval denied at step `{step_id}`"));
        }
        let written = self
            .repo
            .update_workflow_run_if(
                run_id,
                WorkflowRunStatus::WaitingInput.as_str(),
                Some(step_id),
                now,
                &WorkflowRunUpdate {
                    status: next_status.as_str().to_owned(),
                    current_step_id: Some(step_id.to_owned()),
                    state: serde_json::to_value(&state)?,
                    updated_at_ms: now,
                },
            )
            .await?;
        if !written {
            return Err(PluginError::WorkflowNotWaiting(format!(
                "run {run_id} changed while the decision was recorded"
            )));
        }
        Ok(())
    }
}
