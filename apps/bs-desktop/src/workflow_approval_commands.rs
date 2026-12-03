//! Trusted answers to workflow `human_approval` steps (`T5.3`).
//!
//! A paused workflow waits until the user answers in the Core-owned approval window. Only that
//! window may list or answer the steps; a skin or an agent cannot.

use std::time::Duration;

use bs_proto::SessionId;
use bs_runtime::WorkflowApprovalItem;
use bs_storage::NewAuditLog;
use tauri::{AppHandle, Manager, State, WebviewWindow};

use crate::access_commands::PendingRequestWatcher;
use crate::error::{DesktopError, Result};
use crate::ipc_commands::ensure_trusted_approval_caller;
use crate::state::DesktopHostState;
use crate::trusted_ui::approval_window::open_or_focus_approval_window;

/// Audit action for an answered workflow approval step.
pub const AUDIT_WORKFLOW_APPROVAL: &str = "workflow.approval";
const WAITING_POLL_INTERVAL: Duration = Duration::from_millis(1500);

pub async fn workflow_approvals_list_impl(
    state: &DesktopHostState,
    caller_window_label: &str,
) -> Result<Vec<WorkflowApprovalItem>> {
    ensure_trusted_approval_caller(caller_window_label)?;
    Ok(bs_runtime::list_waiting_approvals(&state.db).await?)
}

pub async fn workflow_approval_resolve_impl(
    state: &DesktopHostState,
    caller_window_label: &str,
    session_id: &str,
    step_id: &str,
    approved: bool,
) -> Result<()> {
    ensure_trusted_approval_caller(caller_window_label)?;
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

/// Opens the approval window when a workflow pauses for a new approval.
pub fn spawn_waiting_approval_watcher(app: &AppHandle) {
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let db = app.state::<DesktopHostState>().db.clone();
        let mut watcher = PendingRequestWatcher::default();
        loop {
            match bs_runtime::list_waiting_approvals(&db).await {
                Ok(items) => {
                    let newest = items
                        .iter()
                        .max_by_key(|i| i.waiting_since_ms)
                        .map(|i| (i.waiting_since_ms, format!("{}/{}", i.run_id, i.step_id)));
                    if watcher.observe(newest.as_ref().map(|(at, id)| (*at, id.as_str()))) {
                        if let Err(err) = open_or_focus_approval_window(&app) {
                            tracing::warn!(error = %err, "could not open the approval window");
                        }
                    }
                }
                Err(err) => {
                    tracing::warn!(error = %err, "could not read waiting workflow approvals");
                }
            }
            tokio::time::sleep(WAITING_POLL_INTERVAL).await;
        }
    });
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
