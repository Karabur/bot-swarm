//! Self-updates in the trusted approval window: list, approve or reject, then restart.
//!
//! A Bot can only ask (`self_update.request`). Core built the commit in its sandbox, and the
//! user decides here. Approve installs the build that Core made, then the app restarts into
//! it. A detached helper watches the new build and starts the previous one again if the new
//! build does not report that it is healthy.

use bs_runtime::self_update::{
    install, ApprovalView, HostInstall, SelfUpdateService, UpdateRequest,
};
use bs_storage::NewAuditLog;
use serde::Serialize;
use std::path::Path;
use std::sync::Arc;
use tauri::{AppHandle, Manager, State, WebviewWindow};

use crate::error::{DesktopError, Result};
use crate::ipc_commands::ensure_trusted_approval_caller;
use crate::live_update::InstallLayout;
use crate::state::DesktopHostState;
use crate::trusted_ui::touchid_macos::BiometricOutcome;

/// Program that opens an app bundle.
const MACOS_OPEN: &str = "/usr/bin/open";

/// What the approval window gets back from a decision.
#[derive(Debug, Clone, Serialize)]
pub struct SelfUpdateResolution {
    pub request_id: String,
    /// `rejected`, or `installed` after an approval.
    pub status: String,
    /// Whether the app restarts now.
    pub restarting: bool,
    /// One sentence for the user.
    pub message: String,
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or_default()
}

fn service(state: &DesktopHostState) -> Result<Arc<SelfUpdateService>> {
    state
        .agent_runtime
        .as_ref()
        .map(|runtime| runtime.self_update())
        .ok_or_else(|| DesktopError::Access("The agent runtime is not running.".to_owned()))
}

/// Tells the self-update service which versioned install this app runs from, and reports a
/// self-update that was installed before this start. Call once, after the app state exists.
pub fn start(app: &AppHandle) {
    let state = app.state::<DesktopHostState>();
    let Ok(service) = service(state.inner()) else {
        return;
    };
    match InstallLayout::detect() {
        Some(layout) => service.attach_host(HostInstall {
            running_build_id: layout.running_build(),
            install_root: layout.root,
            app_bundle_name: layout.app_bundle_name,
        }),
        None => tracing::info!(
            "self-update is off: the app does not run from a versioned install (./run.sh)"
        ),
    }
    tauri::async_runtime::spawn(async move {
        if let Some(request) = service.confirm_startup().await {
            tracing::info!(request = %request.id, status = ?request.status, "self-update confirmed at startup");
        }
    });
}

/// Self-updates that wait for the user's decision. Trusted approval window only.
pub fn self_update_list_impl(
    state: &DesktopHostState,
    caller_window_label: &str,
) -> Result<Vec<ApprovalView>> {
    ensure_trusted_approval_caller(caller_window_label)?;
    let service = service(state)?;
    Ok(service
        .pending()
        .iter()
        .filter_map(|request| service.approval_view(&request.id))
        .collect())
}

/// Identifiers of the self-updates that wait for a decision (for the tray count).
pub fn self_update_pending_ids(state: &DesktopHostState) -> Vec<String> {
    service(state)
        .map(|service| service.pending().into_iter().map(|r| r.id).collect())
        .unwrap_or_default()
}

/// Touch ID for an update that touches a sensitive area. Without a sensor the decision in the
/// Core window stands, as for package approvals, and the fallback is audited.
async fn confirm_sensitive(
    state: &DesktopHostState,
    caller_window_label: &str,
    request: &UpdateRequest,
) -> Result<()> {
    if request.flags.is_empty() {
        return Ok(());
    }
    let reason = "Approve a Bot Swarm self-update that changes sensitive code";
    match state.biometric_verifier.verify_approval(reason)? {
        BiometricOutcome::Authenticated => Ok(()),
        BiometricOutcome::Unavailable(why) => {
            let _ = state
                .db
                .audit()
                .insert_audit_log(&NewAuditLog {
                    timestamp_ms: now_ms(),
                    actor: caller_window_label.to_owned(),
                    action_kind: "self_update.biometric_unavailable".to_owned(),
                    target: "bot-swarm".to_owned(),
                    decision: "fallback_core_window".to_owned(),
                    details: serde_json::json!({ "request_id": request.id, "reason": why }),
                })
                .await;
            Ok(())
        }
        BiometricOutcome::Failed(why) => Err(DesktopError::BiometricRejected(why)),
    }
}

/// Approves or rejects a self-update. Trusted approval window only.
///
/// On approval the build is installed. The returned plan tells the caller to restart; the
/// `_impl` does not restart, so tests can call it.
pub async fn self_update_resolve_impl(
    state: &DesktopHostState,
    caller_window_label: &str,
    request_id: &str,
    approved: bool,
    note: Option<String>,
) -> Result<(SelfUpdateResolution, Option<install::RestartPlan>)> {
    ensure_trusted_approval_caller(caller_window_label)?;
    let service = service(state)?;
    let request = service
        .get(request_id)
        .ok_or_else(|| DesktopError::NotFound(format!("self-update request `{request_id}`")))?;
    if !approved {
        let request = service
            .reject(request_id, note.as_deref())
            .await
            .map_err(|e| DesktopError::Access(e.to_string()))?;
        return Ok((
            SelfUpdateResolution {
                request_id: request.id,
                status: "rejected".to_owned(),
                restarting: false,
                message: "Rejected. Nothing was installed.".to_owned(),
            },
            None,
        ));
    }
    confirm_sensitive(state, caller_window_label, &request).await?;
    let plan = service
        .approve(request_id)
        .await
        .map_err(|e| DesktopError::Access(e.to_string()))?;
    Ok((
        SelfUpdateResolution {
            request_id: request_id.to_owned(),
            status: "installed".to_owned(),
            restarting: true,
            message: format!(
                "Installed build {}. Bot Swarm restarts now.",
                plan.new_build_id
            ),
        },
        Some(plan),
    ))
}

#[tauri::command(rename_all = "snake_case")]
pub async fn self_update_list(
    window: WebviewWindow,
    state: State<'_, DesktopHostState>,
) -> Result<Vec<ApprovalView>> {
    self_update_list_impl(state.inner(), window.label())
}

#[tauri::command(rename_all = "snake_case")]
pub async fn self_update_resolve(
    app: AppHandle,
    window: WebviewWindow,
    state: State<'_, DesktopHostState>,
    request_id: String,
    approved: bool,
    note: Option<String>,
) -> Result<SelfUpdateResolution> {
    let (mut resolution, plan) =
        self_update_resolve_impl(state.inner(), window.label(), &request_id, approved, note)
            .await?;
    let Some(plan) = plan else {
        return Ok(resolution);
    };
    match install::spawn_restart_helper(
        &plan,
        Path::new(MACOS_OPEN),
        std::process::id(),
        install::HEALTH_WAIT_SECS,
        install::START_GRACE_SECS,
    ) {
        Ok(()) => {
            tracing::info!(new_build = %plan.new_build_id, "self-update installed; restarting");
            // Let the window show the result before the app goes away.
            tauri::async_runtime::spawn(async move {
                tokio::time::sleep(std::time::Duration::from_millis(1200)).await;
                crate::tray::exit_for_self_update(&app);
            });
        }
        Err(err) => {
            // The build is installed and `current` names it; the tray offers the restart.
            tracing::warn!(error = %err, "could not start the self-update restart helper");
            resolution.restarting = false;
            resolution.message = format!(
                "Installed build {}, but the automatic restart could not start ({err}). Use \
                 \"Restart to Update\" in the tray menu.",
                plan.new_build_id
            );
        }
    }
    Ok(resolution)
}
