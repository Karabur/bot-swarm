//! Core MCP tools `workflow.define`, `workflow.list`, and `workflow.run` (`T5.3`).
//!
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
    project_workflows_dir, scan_workflows, start_workflow_run, WorkflowRunRequest,
};
use bs_core::SessionScheduler;
use bs_mcp::{
    CallToolResult, McpSessionPrincipal, WorkflowDefineParams, WorkflowListParams,
    WorkflowRunParams,
};
use bs_proto::SessionKind;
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
    let Some(project_id) = principal.project_id.clone() else {
        return Err(fail(
            "workflow.define needs a Project session: this session has no Project to store the \
             workflow in",
        ));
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
