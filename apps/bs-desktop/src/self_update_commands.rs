//! Self-updates in the approval panel of the skin: list, approve or reject, then restart.
//!
//! A Bot can only ask (`self_update.request`). Core built the commit in its sandbox, and the
//! user decides here. Approve installs the build that Core made, then the app restarts into
//! it. A detached helper watches the new build and starts the previous one again if the new
//! build does not report that it is healthy.

use bs_runtime::self_update::{
    install, ApprovalView, HostInstall, SelfUpdateService, UpdateRequest, UpdateStatus,
};
use serde::Serialize;
use std::path::Path;
use std::sync::Arc;
use tauri::{AppHandle, Manager, State, WebviewWindow};

use crate::error::{DesktopError, Result};
use crate::ipc_commands::ensure_approval_caller;
use crate::live_update::InstallLayout;
use crate::state::DesktopHostState;

/// Program that opens an app bundle.
const MACOS_OPEN: &str = "/usr/bin/open";

/// What the approval panel gets back from a decision.
#[derive(Debug, Clone, Serialize)]
pub struct SelfUpdateResolution {
    pub request_id: String,
    /// `rejected`, `installed` after an approval, or `closed` when the request no longer waits
    /// for a decision (for example, the approved install failed). `closed` has no retry.
    pub status: String,
    /// Whether the app restarts now.
    pub restarting: bool,
    /// One sentence for the user.
    pub message: String,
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

/// Self-updates that wait for the user's decision. Approval panel of the main skin only ([`ensure_approval_caller`]).
pub fn self_update_list_impl(
    state: &DesktopHostState,
    caller_window_label: &str,
) -> Result<Vec<ApprovalView>> {
    ensure_approval_caller(caller_window_label)?;
    let service = service(state)?;
    Ok(service
        .pending()
        .iter()
        .filter_map(|request| service.approval_view(&request.id))
        .collect())
}

/// The self-updates that wait for a decision (for the approval inbox).
pub fn self_update_pending(state: &DesktopHostState) -> Vec<UpdateRequest> {
    service(state)
        .map(|service| service.pending())
        .unwrap_or_default()
}

/// Approves or rejects a self-update. Approval panel of the main skin only ([`ensure_approval_caller`]).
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
    ensure_approval_caller(caller_window_label)?;
    let service = service(state)?;
    service
        .get(request_id)
        .ok_or_else(|| DesktopError::NotFound(format!("self-update request `{request_id}`")))?;
    // A refusal or failure on a request that no longer waits is the end of it: the panel shows
    // why, with no buttons, instead of offering the same decision again.
    let closed = |error: String| -> Result<(SelfUpdateResolution, Option<install::RestartPlan>)> {
        if service
            .get(request_id)
            .is_some_and(|request| request.status == UpdateStatus::PendingApproval)
        {
            return Err(DesktopError::Access(error));
        }
        Ok((
            SelfUpdateResolution {
                request_id: request_id.to_owned(),
                status: "closed".to_owned(),
                restarting: false,
                message: error,
            },
            None,
        ))
    };
    if !approved {
        let request = match service.reject(request_id, note.as_deref()).await {
            Ok(request) => request,
            Err(e) => return closed(e.to_string()),
        };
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
    let plan = match service.approve(request_id).await {
        Ok(plan) => plan,
        Err(e) => return closed(e.to_string()),
    };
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
    let run_dir = state.paths.home_dir().join("run");
    match install::spawn_restart_helper(
        &plan,
        Path::new(MACOS_OPEN),
        std::process::id(),
        install::HEALTH_WAIT_SECS,
        install::START_GRACE_SECS,
        install::HelperHost::Launchd {
            label: install::RESTART_HELPER_LABEL,
            plist_dir: &run_dir,
        },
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
