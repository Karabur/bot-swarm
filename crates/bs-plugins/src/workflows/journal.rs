//! Durable SQLite checkpoint journal backed by `WorkflowsRepo` (`T5.3`).

use crate::error::{PluginError, Result};
use crate::workflows::schema::{StepExecutionOutput, WorkflowEvalContext};
use bs_proto::{DagStepStatus, SessionId, WorkflowRunId};
use bs_storage::{WorkflowRunRecord, WorkflowStepRecord, WorkflowsRepo};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};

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

/// Serializable run checkpoint stored in `workflow_runs.state_json`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct WorkflowRunState {
    pub eval: WorkflowEvalContext,
    #[serde(default)]
    pub loop_iterations: BTreeMap<String, u32>,
    #[serde(default)]
    pub approval_granted: BTreeMap<String, bool>,
    #[serde(default)]
    pub last_error: Option<String>,
}

/// Durable checkpoint wrapper over [`WorkflowsRepo`].
#[derive(Debug, Clone)]
pub struct WorkflowJournal {
    repo: WorkflowsRepo,
}

impl WorkflowJournal {
    pub fn new(repo: WorkflowsRepo) -> Self {
        Self { repo }
    }

    /// Persists the initial workflow run row before step 1 begins.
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
            updated_at_ms: Utc::now().timestamp_millis(),
        };
        self.repo.upsert_workflow_run(&record).await?;
        Ok(())
    }

    /// Records that `step_id` (at `iteration`) has started and updates the run checkpoint.
    pub async fn checkpoint_step_started(
        &self,
        run_id: &WorkflowRunId,
        session_id: &SessionId,
        workflow_id: &str,
        step_id: &str,
        iteration: u32,
        state: &mut WorkflowRunState,
    ) -> Result<()> {
        let now = Utc::now().timestamp_millis();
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

        self.repo
            .upsert_workflow_step(&WorkflowStepRecord {
                run_id: run_id.clone(),
                step_id: step_id.to_owned(),
                iteration: i64::from(iteration),
                status: "running".to_owned(),
                output: None,
                started_at_ms: Some(now),
                finished_at_ms: None,
            })
            .await?;

        self.checkpoint_run(
            run_id,
            session_id,
            workflow_id,
            WorkflowRunStatus::Running,
            Some(step_id),
            state,
        )
        .await
    }

    /// Records completion/failure/pause of `step_id` (at `iteration`) and updates the run checkpoint.
    #[allow(clippy::too_many_arguments)]
    pub async fn checkpoint_step_finished(
        &self,
        run_id: &WorkflowRunId,
        session_id: &SessionId,
        workflow_id: &str,
        step_id: &str,
        iteration: u32,
        status: DagStepStatus,
        output: &StepExecutionOutput,
        run_status: WorkflowRunStatus,
        state: &mut WorkflowRunState,
    ) -> Result<()> {
        let now = Utc::now().timestamp_millis();
        state.eval.steps.insert(step_id.to_owned(), output.clone());

        let step_status_str = match status {
            DagStepStatus::Pending => "pending",
            DagStepStatus::Running => "running",
            DagStepStatus::Completed => "completed",
            DagStepStatus::Failed => "failed",
            DagStepStatus::Skipped => "skipped",
        };

        self.repo
            .upsert_workflow_step(&WorkflowStepRecord {
                run_id: run_id.clone(),
                step_id: step_id.to_owned(),
                iteration: i64::from(iteration),
                status: step_status_str.to_owned(),
                output: Some(serde_json::to_value(output)?),
                started_at_ms: None,
                finished_at_ms: Some(now),
            })
            .await?;

        self.checkpoint_run(
            run_id,
            session_id,
            workflow_id,
            run_status,
            Some(step_id),
            state,
        )
        .await
    }

    /// Updates the top-level `workflow_runs` checkpoint row.
    pub async fn checkpoint_run(
        &self,
        run_id: &WorkflowRunId,
        session_id: &SessionId,
        workflow_id: &str,
        status: WorkflowRunStatus,
        current_step_id: Option<&str>,
        state: &WorkflowRunState,
    ) -> Result<()> {
        self.repo
            .upsert_workflow_run(&WorkflowRunRecord {
                run_id: run_id.clone(),
                session_id: session_id.clone(),
                workflow_id: workflow_id.to_owned(),
                status: status.as_str().to_owned(),
                current_step_id: current_step_id.map(ToOwned::to_owned),
                state: serde_json::to_value(state)?,
                updated_at_ms: Utc::now().timestamp_millis(),
            })
            .await?;
        Ok(())
    }

    /// Loads a persisted run record, decoded [`WorkflowRunState`], and completed step checkpoints.
    pub async fn load_checkpoint(
        &self,
        run_id: &WorkflowRunId,
    ) -> Result<(
        WorkflowRunRecord,
        WorkflowRunState,
        HashMap<(String, u32), WorkflowStepRecord>,
    )> {
        let run = self
            .repo
            .get_workflow_run(run_id)
            .await?
            .ok_or_else(|| PluginError::WorkflowNotFound(format!("run {run_id}")))?;
        let state: WorkflowRunState = serde_json::from_value(run.state.clone())?;
        let steps = self.repo.list_workflow_steps(run_id).await?;
        let mut completed = HashMap::new();
        for step in steps {
            if step.status == "completed" {
                let iter_u32 = u32::try_from(step.iteration).unwrap_or(0);
                completed.insert((step.step_id.clone(), iter_u32), step);
            }
        }
        Ok((run, state, completed))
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

    /// Records a human approval decision for a paused `HumanApproval` step.
    pub async fn record_human_approval(
        &self,
        run_id: &WorkflowRunId,
        step_id: &str,
        approved: bool,
    ) -> Result<()> {
        let (run, mut state, _) = self.load_checkpoint(run_id).await?;
        state
            .approval_granted
            .insert(step_id.to_owned(), approved);
        let next_status = if approved {
            WorkflowRunStatus::Running
        } else {
            WorkflowRunStatus::Failed
        };
        if !approved {
            state.last_error = Some(format!("human approval denied at step `{step_id}`"));
        }
        self.checkpoint_run(
            run_id,
            &run.session_id,
            &run.workflow_id,
            next_status,
            Some(step_id),
            &state,
        )
        .await
    }
}
