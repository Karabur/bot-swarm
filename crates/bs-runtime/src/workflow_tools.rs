//! Core MCP tools `workflow.define`, `workflow.list`, `workflow.run`, `workflow.get`,
//! `workflow.delete` and `workflow.run_status` (`T5.3`).
//!
//! - `workflow.get` returns the source of a workflow the session can see (Project, then global).
//! - `workflow.delete` removes a Project workflow, with the same authority as `workflow.define`.
//! - `workflow.run_status` reads the journal of a run of the caller's own Bot.
//! - `workflow.list` lists the workflows the calling session can see (its Project's, then
//!   global ones) with their inputs, plus files that failed to load.
//! - `workflow.run` starts a run on the caller's own Bot (`FR-U2`), from a `chat` session only
//!   (like `session.spawn_task`); the chat receives the task callback.
//! - `workflow.define` validates a definition and writes it to the caller's Project
//!   (`<project config root>/workflows/<id>.yaml`). Workflow files are not packages, so this
//!   is not a `SEC-U1` change request. Global workflows (`~/.bot-swarm/workflows`) are shared
//!   by every Bot and stay user-managed: agents cannot write them.

use crate::mcp_backend::{fail, json_result};
use crate::runtime::RuntimeShared;
use crate::workflows::{
    find_workflow, project_workflows_dir, scan_workflows, start_workflow_run, workflow_search_dirs,
    WorkflowRunRequest,
};
use bs_core::SessionScheduler;
use bs_mcp::{
    CallToolResult, McpSessionPrincipal, WorkflowDefineParams, WorkflowDeleteParams,
    WorkflowGetParams, WorkflowListParams, WorkflowRunParams, WorkflowRunStatusParams,
};
use bs_plugins::WorkflowRunState;
use bs_proto::{ProjectId, SessionId, SessionKind, WorkflowRunId};
use bs_storage::{SessionRecord, WorkflowRunRecord};
use serde_json::json;
use std::path::PathBuf;
use std::sync::Arc;

type ToolResult = std::result::Result<CallToolResult, CallToolResult>;

pub(crate) async fn list(
    shared: &Arc<RuntimeShared>,
    principal: &McpSessionPrincipal,
    params: WorkflowListParams,
) -> ToolResult {
    if let Some(requested) = &params.project_id {
        if principal.project_id.as_ref() != Some(requested) {
            return Err(fail(format!(
                "project `{requested}` is not this session's project"
            )));
        }
    }
    let report = scan_workflows(
        &shared.db,
        &shared.config.bot_swarm_home,
        principal.project_id.as_ref(),
    )
    .await;
    let workflows: Vec<_> = report
        .workflows
        .iter()
        .map(|w| {
            json!({
                "id": w.id,
                "name": w.name,
                "description": w.description,
                "inputs": w.inputs,
                "step_count": w.steps.len(),
            })
        })
        .collect();
    let errors: Vec<_> = report
        .errors
        .iter()
        .map(|e| json!({ "file": e.file, "reason": e.reason }))
        .collect();
    json_result(&json!({ "workflows": workflows, "load_errors": errors }))
}

pub(crate) async fn run(
    shared: &Arc<RuntimeShared>,
    scheduler: &SessionScheduler,
    principal: &McpSessionPrincipal,
    params: WorkflowRunParams,
) -> ToolResult {
    // Same rule as `session.spawn_task`: only a Bot's chat session starts background work, and
    // only on its own Bot (`FR-U2`).
    if principal.session_kind != SessionKind::Chat || principal.bot_id.is_none() {
        return Err(fail(
            "workflow.run requires a `chat` session of a Bot (runs start on the caller's own Bot)",
        ));
    }
    let mut req = WorkflowRunRequest::new(params.workflow_id);
    req.project_id = principal.project_id.clone();
    req.bot_id = principal.bot_id.clone();
    req.inputs = params.inputs;
    req.isolate_worktree = params.isolate_worktree;
    req.origin_session_id = Some(principal.session_id.clone());
    req.trigger_provenance = Some(principal.trigger_provenance.clone());
    let started = start_workflow_run(
        scheduler,
        &shared.db,
        &shared.world_hub,
        &shared.config.bot_swarm_home,
        req,
    )
    .await
    .map_err(fail)?;
    json_result(&json!({
        "task_session_id": started.session_id,
        "workflow_run_id": started.run_id,
        "workflow_id": started.workflow_id,
        "title": started.title,
        "state": "queued",
    }))
}

pub(crate) async fn define(
    shared: &Arc<RuntimeShared>,
    principal: &McpSessionPrincipal,
    params: WorkflowDefineParams,
) -> ToolResult {
    let scope = params.scope.as_deref().unwrap_or("project");
    if scope != "project" {
        return Err(fail(format!(
            "workflow.define writes Project workflows only (scope `{scope}` refused): global \
             workflows are shared by every Bot and are managed by the user"
        )));
    }
    let (project_id, dir) = project_workflow_dir(shared, principal, "workflow.define").await?;
    let id = params.id.clone();
    let body = params.spec_yaml_or_toml;
    let write_dir = dir.clone();
    let spec = tokio::task::spawn_blocking(move || {
        bs_plugins::define_workflow_in_dir(&write_dir, &id, &body)
    })
    .await
    .map_err(fail)?
    .map_err(fail)?;
    tracing::info!(
        workflow_id = %spec.id,
        project_id = %project_id,
        session_id = %principal.session_id,
        "workflow defined by agent"
    );
    json_result(&json!({
        "workflow_id": spec.id,
        "name": spec.name,
        "step_count": spec.steps.len(),
        "directory": dir,
        "scope": "project",
    }))
}

/// The caller's Project and its workflow folder: what `workflow.define` and
/// `workflow.delete` may write.
async fn project_workflow_dir(
    shared: &Arc<RuntimeShared>,
    principal: &McpSessionPrincipal,
    tool: &str,
) -> std::result::Result<(ProjectId, PathBuf), CallToolResult> {
    let Some(project_id) = principal.project_id.clone() else {
        return Err(fail(format!(
            "{tool} needs a Project session: this session has no Project to store the \
             workflow in"
        )));
    };
    let project = shared
        .db
        .projects()
        .get_project(&project_id)
        .await
        .map_err(fail)?
        .ok_or_else(|| fail(format!("project `{project_id}` is not registered")))?;
    if project.anchor_path.trim().is_empty() {
        return Err(fail(format!(
            "project `{project_id}` has no configuration folder"
        )));
    }
    let dir = project_workflows_dir(&PathBuf::from(&project.anchor_path));
    Ok((project_id, dir))
}

pub(crate) async fn get(
    shared: &Arc<RuntimeShared>,
    principal: &McpSessionPrincipal,
    params: WorkflowGetParams,
) -> ToolResult {
    let dirs = workflow_search_dirs(
        &shared.db,
        &shared.config.bot_swarm_home,
        principal.project_id.as_ref(),
    )
    .await;
    let has_project_dir = dirs.len() > 1;
    let id = params.workflow_id.clone();
    let (source, index) =
        tokio::task::spawn_blocking(move || bs_plugins::read_workflow_source_in_dirs(&dirs, &id))
            .await
            .map_err(fail)?
            .map_err(fail)?;
    let scope = if has_project_dir && index == 0 {
        "project"
    } else {
        "global"
    };
    let source = (shared.scrubber)().scrub_str(&source);
    json_result(&json!({
        "workflow_id": params.workflow_id,
        "scope": scope,
        "source": source,
    }))
}

pub(crate) async fn delete(
    shared: &Arc<RuntimeShared>,
    principal: &McpSessionPrincipal,
    params: WorkflowDeleteParams,
) -> ToolResult {
    let (project_id, dir) = project_workflow_dir(shared, principal, "workflow.delete").await?;
    let id = params.workflow_id.clone();
    let removed =
        tokio::task::spawn_blocking(move || bs_plugins::delete_workflow_in_dir(&dir, &id))
            .await
            .map_err(fail)?
            .map_err(|err| match err {
                bs_plugins::PluginError::WorkflowNotFound(_) => fail(format!(
                    "project `{project_id}` has no workflow `{}`; global workflows are managed by \
                 the user and cannot be deleted here",
                    params.workflow_id
                )),
                other => fail(other),
            })?;
    tracing::info!(
        workflow_id = %params.workflow_id,
        session_id = %principal.session_id,
        "workflow deleted by agent"
    );
    json_result(&json!({
        "deleted": true,
        "workflow_id": params.workflow_id,
        "file": removed.file_name().map(|n| n.to_string_lossy().into_owned()),
    }))
}

/// Largest text of a step output in `workflow.run_status`.
const MAX_STEP_TEXT_CHARS: usize = 2000;

fn clip(text: &str) -> String {
    let mut chars = text.chars();
    let taken: String = chars.by_ref().take(MAX_STEP_TEXT_CHARS).collect();
    if chars.next().is_some() {
        format!("{taken}…")
    } else {
        taken
    }
}

/// Session `session_id` when it belongs to the caller's own Bot (or is the caller's own
/// session, for a session without a Bot).
async fn own_session(
    shared: &Arc<RuntimeShared>,
    principal: &McpSessionPrincipal,
    session_id: &SessionId,
) -> std::result::Result<SessionRecord, CallToolResult> {
    let rec = shared
        .db
        .sessions()
        .get_session(session_id)
        .await
        .map_err(fail)?
        .ok_or_else(|| fail(format!("session `{session_id}` not found")))?;
    let owned = match &principal.bot_id {
        Some(bot) => rec.bot_id.as_ref() == Some(bot) && rec.project_id == principal.project_id,
        None => rec.session_id == principal.session_id,
    };
    if owned {
        Ok(rec)
    } else {
        Err(fail(format!(
            "session `{session_id}` does not belong to this Bot"
        )))
    }
}

pub(crate) async fn run_status(
    shared: &Arc<RuntimeShared>,
    principal: &McpSessionPrincipal,
    params: WorkflowRunStatusParams,
) -> ToolResult {
    let workflows = shared.db.workflows();
    let run: WorkflowRunRecord = match (&params.run_id, &params.session_id) {
        (Some(run_id), _) => {
            let run = workflows
                .get_workflow_run(&WorkflowRunId::new(run_id.clone()))
                .await
                .map_err(fail)?
                .ok_or_else(|| fail(format!("workflow run `{run_id}` not found")))?;
            if let Some(session_id) = &params.session_id {
                if *session_id != run.session_id {
                    return Err(fail(format!(
                        "workflow run `{run_id}` does not belong to session `{session_id}`"
                    )));
                }
            }
            run
        }
        (None, Some(session_id)) => {
            let mut runs = workflows
                .list_workflow_runs_for_session(session_id)
                .await
                .map_err(fail)?;
            runs.sort_by(|a, b| a.run_id.as_str().cmp(b.run_id.as_str()));
            runs.pop()
                .ok_or_else(|| fail(format!("session `{session_id}` has no workflow run")))?
        }
        (None, None) => return Err(fail("give `session_id` or `run_id`")),
    };
    // Only runs of the caller's own Bot: step outputs are that Bot's data.
    let session = own_session(shared, principal, &run.session_id).await?;
    let state: WorkflowRunState = serde_json::from_value(run.state.clone()).unwrap_or_default();
    let journal = workflows
        .list_workflow_steps(&run.run_id)
        .await
        .map_err(fail)?;
    let scrubber = (shared.scrubber)();
    let journal: Vec<_> = journal
        .iter()
        .map(|step| {
            let exit_code = step
                .output
                .as_ref()
                .and_then(|o| o.get("exit_code"))
                .cloned();
            json!({
                "step_id": step.step_id,
                "iteration": step.iteration,
                "status": step.status,
                "exit_code": exit_code,
                "started_at_ms": step.started_at_ms,
                "finished_at_ms": step.finished_at_ms,
            })
        })
        .collect();
    // The steps of the definition in order, with their state (pending steps included).
    let steps = match find_workflow(
        &shared.db,
        &shared.config.bot_swarm_home,
        session.project_id.as_ref(),
        &run.workflow_id,
    )
    .await
    {
        Ok(spec) => {
            let views = spec.to_dag_steps(&state.eval.steps);
            Some(
                views
                    .iter()
                    .map(|v| {
                        let out = state.eval.steps.get(&v.step_id);
                        json!({
                            "step_id": v.step_id,
                            "label": v.label,
                            "status": v.status,
                            "iteration": v.iteration,
                            "exit_code": out.and_then(|o| o.exit_code),
                            "stderr": out
                                .and_then(|o| o.stderr.as_deref())
                                .filter(|t| !t.trim().is_empty())
                                .map(|t| clip(&scrubber.scrub_str(t))),
                        })
                    })
                    .collect::<Vec<_>>(),
            )
        }
        Err(_) => None,
    };
    json_result(&json!({
        "run_id": run.run_id,
        "session_id": run.session_id,
        "workflow_id": run.workflow_id,
        "status": run.status,
        "session_state": session.state,
        "current_step_id": run.current_step_id,
        "waiting_for_approval": state.waiting.as_ref().map(|_| run.current_step_id.clone()),
        "last_error": state.last_error.as_deref().map(|e| clip(&scrubber.scrub_str(e))),
        "steps": steps,
        "journal": journal,
        "updated_at_ms": run.updated_at_ms,
    }))
}
