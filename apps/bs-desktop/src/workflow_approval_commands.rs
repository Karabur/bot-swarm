//! Trusted answers to workflow `human_approval` steps (`T5.3`).
//!
//! A paused workflow waits until the user answers in the approval panel of the skin. Only the
//! main skin window may list or answer the steps ([`ensure_approval_caller`]); an agent cannot.

use bs_proto::SessionId;
use bs_runtime::WorkflowApprovalItem;
use bs_storage::NewAuditLog;
use tauri::{State, WebviewWindow};

use crate::error::{DesktopError, Result};
use crate::ipc_commands::ensure_approval_caller;
use crate::state::DesktopHostState;

/// Audit action for an answered workflow approval step.
pub const AUDIT_WORKFLOW_APPROVAL: &str = "workflow.approval";

pub async fn workflow_approvals_list_impl(
    state: &DesktopHostState,
    caller_window_label: &str,
) -> Result<Vec<WorkflowApprovalItem>> {
    ensure_approval_caller(caller_window_label)?;
    Ok(bs_runtime::list_waiting_approvals(&state.db).await?)
}

pub async fn workflow_approval_resolve_impl(
    state: &DesktopHostState,
    caller_window_label: &str,
    session_id: &str,
    step_id: &str,
    approved: bool,
) -> Result<()> {
    ensure_approval_caller(caller_window_label)?;
    let session_id: SessionId = session_id
        .parse()
        .map_err(|_| DesktopError::Access(format!("`{session_id}` is not a session id")))?;
    let run_id = bs_runtime::resolve_workflow_approval(
        &state.scheduler,
        &state.db,
        &session_id,
        step_id,
        approved,
    )
    .await
    .map_err(|e| DesktopError::Access(e.to_string()))?;
    state
        .db
        .audit()
        .insert_audit_log(&NewAuditLog {
            timestamp_ms: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_millis() as i64)
                .unwrap_or_default(),
            actor: "user".to_owned(),
            action_kind: AUDIT_WORKFLOW_APPROVAL.to_owned(),
            target: format!("{run_id}/{step_id}"),
            decision: if approved { "allow" } else { "deny" }.to_owned(),
            details: serde_json::json!({ "session_id": session_id.as_str() }),
        })
        .await?;
    Ok(())
}

#[tauri::command(rename_all = "snake_case")]
pub async fn workflow_approvals_list(
    window: WebviewWindow,
    state: State<'_, DesktopHostState>,
) -> Result<Vec<WorkflowApprovalItem>> {
    workflow_approvals_list_impl(state.inner(), window.label()).await
}

#[tauri::command(rename_all = "snake_case")]
pub async fn workflow_approval_resolve(
    window: WebviewWindow,
    state: State<'_, DesktopHostState>,
    session_id: String,
    step_id: String,
    approved: bool,
) -> Result<()> {
    workflow_approval_resolve_impl(
        state.inner(),
        window.label(),
        &session_id,
        &step_id,
        approved,
    )
    .await
}
