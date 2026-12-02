//! Durable deterministic workflow execution engine (`T5.3`, `FR-U8`, `FR-S8`).

use crate::error::{PluginError, Result};
use crate::registry::{
    CatalogItem, CatalogSpec, ExtensionRegistry, LaunchParamField, LaunchParamFieldType,
};
use crate::workflows::journal::{WorkflowJournal, WorkflowRunState, WorkflowRunStatus};
use crate::workflows::schema::{
    StepExecutionOutput, WorkflowEvalContext, WorkflowSpec, WorkflowStepSpec,
    HARD_MAX_LOOP_ITERATIONS,
};
use bs_harnesses::{AgentRunner, HarnessCancelToken, HarnessEvent, TurnRequest};
use bs_mcp::McpSessionPrincipal;
use bs_proto::{DagStepStatus, DagStepView, FlowEdge, FlowKind, SessionId, WorkflowRunId};
use bs_sandbox::{SandboxRunner, SandboxSpec, TextScrubber};
use bs_storage::{WorkflowStepRecord, WorkflowsRepo};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;
use tokio::process::Command;
use tokio::sync::mpsc;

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
    pub cancel: HarnessCancelToken,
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
}

impl WorkflowEngine {
    /// Creates a new [`WorkflowEngine`] persisted to `workflows_repo`.
    pub fn new(workflows_repo: WorkflowsRepo) -> Self {
        Self {
            journal: WorkflowJournal::new(workflows_repo),
        }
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
        let mut state = WorkflowRunState {
            eval: WorkflowEvalContext {
                inputs,
                ..Default::default()
            },
            ..Default::default()
        };

        self.journal
            .init_run(&run_id, session_id, &spec.id, &state)
            .await?;

        self.emit_dag(spec, &run_id, session_id, &state, exec_ctx)
            .await;

        let completed_checkpoints = HashMap::new();
        self.drive_steps(
            spec,
            &run_id,
            session_id,
            &mut state,
            &completed_checkpoints,
            exec_ctx,
        )
        .await
    }

    /// Resumes a previously started or paused workflow run from its SQLite checkpoints
    /// without re-executing already completed steps.
    pub async fn resume_workflow_run(
        &self,
        spec: &WorkflowSpec,
        run_id: &WorkflowRunId,
        exec_ctx: &WorkflowExecContext,
    ) -> Result<WorkflowRunOutcome> {
        spec.validate()?;
        let (run, mut state, completed_checkpoints) = self.journal.load_checkpoint(run_id).await?;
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

        self.emit_dag(spec, run_id, &run.session_id, &state, exec_ctx)
            .await;

        self.drive_steps(
            spec,
            run_id,
            &run.session_id,
            &mut state,
            &completed_checkpoints,
            exec_ctx,
        )
        .await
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
        spec: &WorkflowSpec,
        run_id: &WorkflowRunId,
        session_id: &SessionId,
        state: &mut WorkflowRunState,
        completed: &HashMap<(String, u32), WorkflowStepRecord>,
        exec_ctx: &WorkflowExecContext,
    ) -> Result<WorkflowRunOutcome> {
        let mut prev_step_id: Option<String> = None;
        let exec_res = self
            .run_step_list(
                spec,
                &spec.steps,
                0,
                &mut prev_step_id,
                run_id,
                session_id,
                state,
                completed,
                exec_ctx,
            )
            .await;

        match exec_res {
            Ok(Some(paused_step)) => {
                let dag_steps = spec.to_dag_steps(&state.eval.steps);
                Ok(WorkflowRunOutcome {
                    run_id: run_id.clone(),
                    session_id: session_id.clone(),
                    workflow_id: spec.id.clone(),
                    status: WorkflowRunStatus::WaitingInput,
                    paused_at_step: Some(paused_step),
                    dag_steps,
                    state: state.clone(),
                })
            }
            Ok(None) => {
                self.journal
                    .checkpoint_run(
                        run_id,
                        session_id,
                        &spec.id,
                        WorkflowRunStatus::Completed,
                        None,
                        state,
                    )
                    .await?;
                self.emit_dag(spec, run_id, session_id, state, exec_ctx)
                    .await;
                let dag_steps = spec.to_dag_steps(&state.eval.steps);
                Ok(WorkflowRunOutcome {
                    run_id: run_id.clone(),
                    session_id: session_id.clone(),
                    workflow_id: spec.id.clone(),
                    status: WorkflowRunStatus::Completed,
                    paused_at_step: None,
                    dag_steps,
                    state: state.clone(),
                })
            }
            Err(err) => {
                state.last_error = Some(err.to_string());
                let _ = self
                    .journal
                    .checkpoint_run(
                        run_id,
                        session_id,
                        &spec.id,
                        WorkflowRunStatus::Failed,
                        None,
                        state,
                    )
                    .await;
                self.emit_dag(spec, run_id, session_id, state, exec_ctx)
                    .await;
                Err(err)
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn run_step_list<'a>(
        &'a self,
        spec: &'a WorkflowSpec,
        steps: &'a [WorkflowStepSpec],
        iteration: u32,
        prev_step_id: &'a mut Option<String>,
        run_id: &'a WorkflowRunId,
        session_id: &'a SessionId,
        state: &'a mut WorkflowRunState,
        completed: &'a HashMap<(String, u32), WorkflowStepRecord>,
        exec_ctx: &'a WorkflowExecContext,
    ) -> Pin<Box<dyn Future<Output = Result<Option<String>>> + Send + 'a>> {
        Box::pin(async move {
            for step in steps {
                if let Some(prev) = prev_step_id.as_deref() {
                    self.emit_flow(session_id, prev, step.id(), exec_ctx).await;
                }
                *prev_step_id = Some(step.id().to_owned());

                if let Some(paused) = self
                    .execute_single_step(
                        spec, step, iteration, run_id, session_id, state, completed, exec_ctx,
                    )
                    .await?
                {
                    return Ok(Some(paused));
                }
            }
            Ok(None)
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn execute_single_step<'a>(
        &'a self,
        spec: &'a WorkflowSpec,
        step: &'a WorkflowStepSpec,
        iteration: u32,
        run_id: &'a WorkflowRunId,
        session_id: &'a SessionId,
        state: &'a mut WorkflowRunState,
        completed: &'a HashMap<(String, u32), WorkflowStepRecord>,
        exec_ctx: &'a WorkflowExecContext,
    ) -> Pin<Box<dyn Future<Output = Result<Option<String>>> + Send + 'a>> {
        Box::pin(async move {
            let step_id = step.id().to_owned();

            // Skip leaf/control steps that already finished cleanly in SQLite checkpoints,
            // except Loop/Condition which internally evaluate their nested checkpoints.
            if !matches!(
                step,
                WorkflowStepSpec::Loop { .. } | WorkflowStepSpec::Condition { .. }
            ) && completed.contains_key(&(step_id.clone(), iteration))
            {
                return Ok(None);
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
                        .checkpoint_step_started(run_id, session_id, &spec.id, id, iteration, state)
                        .await?;
                    self.emit_dag(spec, run_id, session_id, state, exec_ctx)
                        .await;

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
                    let (ev_tx, mut ev_rx) = mpsc::channel::<HarnessEvent>(64);
                    let drain_handle =
                        tokio::spawn(async move { while ev_rx.recv().await.is_some() {} });
                    let turn_res = exec_ctx
                        .agent_runner
                        .run_turn(req, ev_tx, exec_ctx.cancel.child_token())
                        .await;
                    let _ = drain_handle.await;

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
                            self.journal
                                .checkpoint_step_finished(
                                    run_id,
                                    session_id,
                                    &spec.id,
                                    id,
                                    iteration,
                                    DagStepStatus::Completed,
                                    &step_out,
                                    WorkflowRunStatus::Running,
                                    state,
                                )
                                .await?;
                            self.emit_dag(spec, run_id, session_id, state, exec_ctx)
                                .await;
                        }
                        Err(e) => {
                            let step_out = StepExecutionOutput {
                                exit_code: Some(1),
                                stdout: None,
                                stderr: Some(e.to_string()),
                                output: serde_json::json!({ "error": e.to_string() }),
                                iteration,
                                status: DagStepStatus::Failed,
                            };
                            self.journal
                                .checkpoint_step_finished(
                                    run_id,
                                    session_id,
                                    &spec.id,
                                    id,
                                    iteration,
                                    DagStepStatus::Failed,
                                    &step_out,
                                    WorkflowRunStatus::Failed,
                                    state,
                                )
                                .await?;
                            return Err(PluginError::Harness(e));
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
                        .checkpoint_step_started(run_id, session_id, &spec.id, id, iteration, state)
                        .await?;
                    self.emit_dag(spec, run_id, session_id, state, exec_ctx)
                        .await;

                    let rendered_args: Vec<String> =
                        args.iter().map(|a| state.eval.render_template(a)).collect();
                    let mut sb_spec = SandboxSpec::new(&exec_ctx.workspace_root);
                    sb_spec.readable_paths.push(exec_ctx.workspace_root.clone());
                    sb_spec.writable_paths.push(exec_ctx.workspace_root.clone());

                    let output = exec_ctx
                        .sandbox_runner
                        .run_captured(
                            &sb_spec,
                            Path::new(program),
                            &rendered_args,
                            Arc::clone(&exec_ctx.scrubber),
                        )
                        .await?;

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
                            run_id,
                            session_id,
                            &spec.id,
                            id,
                            iteration,
                            step_status,
                            &step_out,
                            next_run_status,
                            state,
                        )
                        .await?;
                    self.emit_dag(spec, run_id, session_id, state, exec_ctx)
                        .await;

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
                    self.journal
                        .checkpoint_step_started(run_id, session_id, &spec.id, id, iteration, state)
                        .await?;
                    self.emit_dag(spec, run_id, session_id, state, exec_ctx)
                        .await;

                    let msg = state.eval.render_template(message_template);
                    if *add_all_tracked {
                        run_git_cmd(&exec_ctx.workspace_root, &["add", "-u"]).await?;
                    }
                    run_git_cmd(&exec_ctx.workspace_root, &["commit", "-m", &msg]).await?;
                    let sha = run_git_cmd(&exec_ctx.workspace_root, &["rev-parse", "HEAD"])
                        .await?
                        .trim()
                        .to_owned();

                    let step_out = StepExecutionOutput {
                        exit_code: Some(0),
                        stdout: Some(sha.clone()),
                        stderr: None,
                        output: serde_json::json!({ "commit_sha": sha, "message": msg }),
                        iteration,
                        status: DagStepStatus::Completed,
                    };
                    self.journal
                        .checkpoint_step_finished(
                            run_id,
                            session_id,
                            &spec.id,
                            id,
                            iteration,
                            DagStepStatus::Completed,
                            &step_out,
                            WorkflowRunStatus::Running,
                            state,
                        )
                        .await?;
                    self.emit_dag(spec, run_id, session_id, state, exec_ctx)
                        .await;
                }

                WorkflowStepSpec::Condition {
                    id,
                    expr,
                    then_steps,
                    else_steps,
                    ..
                } => {
                    let already_done = completed.contains_key(&(id.clone(), iteration));
                    let cond_result = if already_done {
                        completed
                            .get(&(id.clone(), iteration))
                            .and_then(|r| r.output.as_ref())
                            .and_then(|v| v.get("output"))
                            .and_then(|v| v.get("matched"))
                            .and_then(serde_json::Value::as_bool)
                            .unwrap_or_else(|| expr.evaluate(&state.eval))
                    } else {
                        self.journal
                            .checkpoint_step_started(
                                run_id, session_id, &spec.id, id, iteration, state,
                            )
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
                        self.journal
                            .checkpoint_step_finished(
                                run_id,
                                session_id,
                                &spec.id,
                                id,
                                iteration,
                                DagStepStatus::Completed,
                                &step_out,
                                WorkflowRunStatus::Running,
                                state,
                            )
                            .await?;
                        matched
                    };

                    let branch = if cond_result { then_steps } else { else_steps };
                    let mut prev = Some(id.clone());
                    if let Some(paused) = self
                        .run_step_list(
                            spec, branch, iteration, &mut prev, run_id, session_id, state,
                            completed, exec_ctx,
                        )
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
                    if completed.contains_key(&(id.clone(), iteration)) {
                        return Ok(None);
                    }

                    let effective_max = (*max_iterations)
                        .min(spec.max_loop_iterations)
                        .min(HARD_MAX_LOOP_ITERATIONS);
                    self.journal
                        .checkpoint_step_started(run_id, session_id, &spec.id, id, iteration, state)
                        .await?;
                    self.emit_dag(spec, run_id, session_id, state, exec_ctx)
                        .await;

                    let mut satisfied = false;
                    let step_timeout = Duration::from_secs(*step_timeout_sec);

                    for loop_iter in 1..=effective_max {
                        state.loop_iterations.insert(id.clone(), loop_iter);
                        let mut prev = Some(id.clone());

                        for body_step in body {
                            if let Some(p) = prev.as_deref() {
                                self.emit_flow(session_id, p, body_step.id(), exec_ctx)
                                    .await;
                            }
                            prev = Some(body_step.id().to_owned());

                            let fut = self.execute_single_step(
                                spec, body_step, loop_iter, run_id, session_id, state, completed,
                                exec_ctx,
                            );
                            let res =
                                tokio::time::timeout(step_timeout, fut)
                                    .await
                                    .map_err(|_| PluginError::StepTimeout {
                                        step_id: body_step.id().to_owned(),
                                        timeout_sec: *step_timeout_sec,
                                    })??;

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
                                run_id,
                                session_id,
                                &spec.id,
                                id,
                                iteration,
                                DagStepStatus::Failed,
                                &step_out,
                                WorkflowRunStatus::Failed,
                                state,
                            )
                            .await?;
                        self.emit_dag(spec, run_id, session_id, state, exec_ctx)
                            .await;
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
                    self.journal
                        .checkpoint_step_finished(
                            run_id,
                            session_id,
                            &spec.id,
                            id,
                            iteration,
                            DagStepStatus::Completed,
                            &step_out,
                            WorkflowRunStatus::Running,
                            state,
                        )
                        .await?;
                    self.emit_dag(spec, run_id, session_id, state, exec_ctx)
                        .await;
                }

                WorkflowStepSpec::HumanApproval {
                    id,
                    prompt_template,
                    ..
                } => match state.approval_granted.get(id).copied() {
                    Some(true) => {
                        let step_out = StepExecutionOutput {
                            exit_code: Some(0),
                            stdout: Some("approved".to_owned()),
                            stderr: None,
                            output: serde_json::json!({ "approved": true }),
                            iteration,
                            status: DagStepStatus::Completed,
                        };
                        self.journal
                            .checkpoint_step_finished(
                                run_id,
                                session_id,
                                &spec.id,
                                id,
                                iteration,
                                DagStepStatus::Completed,
                                &step_out,
                                WorkflowRunStatus::Running,
                                state,
                            )
                            .await?;
                        self.emit_dag(spec, run_id, session_id, state, exec_ctx)
                            .await;
                    }
                    Some(false) => {
                        return Err(PluginError::PermissionDenied(format!(
                            "human approval denied at step `{id}`"
                        )));
                    }
                    None => {
                        let prompt = state.eval.render_template(prompt_template);
                        let step_out = StepExecutionOutput {
                            exit_code: None,
                            stdout: None,
                            stderr: None,
                            output: serde_json::json!({ "prompt": prompt }),
                            iteration,
                            status: DagStepStatus::Running,
                        };
                        self.journal
                            .checkpoint_step_finished(
                                run_id,
                                session_id,
                                &spec.id,
                                id,
                                iteration,
                                DagStepStatus::Running,
                                &step_out,
                                WorkflowRunStatus::WaitingInput,
                                state,
                            )
                            .await?;
                        self.emit_dag(spec, run_id, session_id, state, exec_ctx)
                            .await;
                        if let Some(tx) = &exec_ctx.events_tx {
                            let _ = tx
                                .send(WorkflowEvent::HumanApprovalRequired {
                                    run_id: run_id.clone(),
                                    session_id: session_id.clone(),
                                    step_id: id.clone(),
                                    prompt,
                                })
                                .await;
                        }
                        return Ok(Some(id.clone()));
                    }
                },
            }

            Ok(None)
        })
    }

    async fn emit_dag(
        &self,
        spec: &WorkflowSpec,
        run_id: &WorkflowRunId,
        session_id: &SessionId,
        state: &WorkflowRunState,
        exec_ctx: &WorkflowExecContext,
    ) {
        if let Some(tx) = &exec_ctx.events_tx {
            let _ = tx
                .send(WorkflowEvent::DagUpdated {
                    run_id: run_id.clone(),
                    session_id: session_id.clone(),
                    dag_steps: spec.to_dag_steps(&state.eval.steps),
                })
                .await;
        }
    }

    async fn emit_flow(
        &self,
        session_id: &SessionId,
        from_step: &str,
        to_step: &str,
        exec_ctx: &WorkflowExecContext,
    ) {
        if let Some(tx) = &exec_ctx.events_tx {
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

async fn run_git_cmd(cwd: &Path, args: &[&str]) -> Result<String> {
    // Runs on the host in a repository the agent can write: never run its hooks or fsmonitor.
    let output = Command::new("git")
        .args(bs_sandbox::HOST_GIT_HARDENING)
        .args(args)
        .current_dir(cwd)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .await?;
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
    let spec = WorkflowSpec::parse_yaml_or_toml(spec_yaml_or_toml)?;
    if spec.id != id {
        return Err(PluginError::WorkflowSchema(format!(
            "workflow id `{}` does not match spec id `{}`",
            id, spec.id
        )));
    }
    std::fs::create_dir_all(workflows_dir)?;
    let is_toml = toml::from_str::<WorkflowSpec>(spec_yaml_or_toml).is_ok()
        && serde_yaml::from_str::<WorkflowSpec>(spec_yaml_or_toml).is_err();
    let ext = if is_toml { "toml" } else { "yaml" };
    let path = workflows_dir.join(format!("{id}.{ext}"));
    std::fs::write(path, spec_yaml_or_toml)?;
    Ok(spec)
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
    })
}

#[cfg(test)]
mod tests {
    use super::*;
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
            _cancel: HarnessCancelToken,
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
        let items = registry.list_catalog_items("workflows").await?;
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
            cancel: HarnessCancelToken::new(),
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
            cancel: HarnessCancelToken::new(),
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
                _cancel: HarnessCancelToken,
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
                cancel: HarnessCancelToken::new(),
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
            cancel: HarnessCancelToken::new(),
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
        let items = registry.list_catalog_items("workflows").await?;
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
}
