//! IPC commands of the Sandbox page of the trusted `core-settings` window (sandbox deny list,
//! file tree, CLI run mode).
//!
//! **Security boundary (`SEC-U2`, `SEC-S3`):** the deny list decides what every sandboxed agent
//! can read, so only the compiled-in Sandbox page of the `core-settings` window may read or
//! change it (the caller label of the page: [`crate::trusted_ui::caller_label`]). Skins may
//! only *open* the window ([`settings_open_window`]); they never see or edit its contents.

use crate::error::{DesktopError, Result};
use crate::ipc_commands::IpcCaller;
use crate::state::DesktopHostState;
use crate::trusted_ui::settings_window::open_or_focus_settings_window;
use crate::trusted_ui::{caller_label, TRUSTED_WINDOW_SETTINGS};
use bs_proto::CliMode;
use bs_runtime::sandbox_policy::{
    self, PathCheck, SandboxPolicyPaths, SandboxPolicyView, UserDenyView,
};
use bs_runtime::sandbox_tree::{self, TreeListing};
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, State, WebviewWindow};

/// Only the Sandbox page of the Core-owned Settings window (caller label `"core-settings"`)
/// may read or change sandbox settings.
pub fn ensure_trusted_settings_caller(window_label: &str) -> Result<()> {
    if window_label == TRUSTED_WINDOW_SETTINGS {
        Ok(())
    } else {
        Err(DesktopError::UntrustedWindowCaller {
            label: window_label.to_owned(),
        })
    }
}

/// Settings → Sandbox view: the policy plus the active kernel sandbox backend.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SandboxSettingsView {
    #[serde(flatten)]
    pub policy: SandboxPolicyView,
    /// Active kernel sandbox backend (`nono`, `macos_seatbelt`, `linux_landlock`), if any.
    pub sandbox_backend: Option<String>,
    /// Why no kernel sandbox is available (every CLI turn is then blocked).
    pub sandbox_unavailable: Option<String>,
}

/// Input of [`sandbox_deny_add`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SandboxDenyInput {
    pub path: String,
    #[serde(default)]
    pub note: Option<String>,
}

fn policy_paths(state: &DesktopHostState) -> SandboxPolicyPaths {
    SandboxPolicyPaths::for_app_paths(&state.paths)
}

fn actor() -> String {
    IpcCaller::TrustedWindow {
        label: TRUSTED_WINDOW_SETTINGS.to_owned(),
    }
    .audit_actor()
}

pub async fn sandbox_settings_get_impl(
    state: &DesktopHostState,
    caller_window_label: &str,
) -> Result<SandboxSettingsView> {
    ensure_trusted_settings_caller(caller_window_label)?;
    let policy = sandbox_policy::load_policy_view(&state.db, &policy_paths(state)).await?;
    let (sandbox_backend, sandbox_unavailable) = match &state.agent_runtime {
        Some(runtime) => match runtime.sandbox_status() {
            Ok(name) => (Some(name.to_owned()), None),
            Err(reason) => (None, Some(reason)),
        },
        None => (None, None),
    };
    Ok(SandboxSettingsView {
        policy,
        sandbox_backend,
        sandbox_unavailable,
    })
}

/// Adds a path to the user deny list, or updates its note. Audited.
pub async fn sandbox_deny_add_impl(
    state: &DesktopHostState,
    caller_window_label: &str,
    input: SandboxDenyInput,
) -> Result<UserDenyView> {
    ensure_trusted_settings_caller(caller_window_label)?;
    let note = input.note.unwrap_or_default();
    let upsert = sandbox_policy::add_user_deny(&state.db, &actor(), &input.path, &note).await?;
    let view = sandbox_policy::load_policy_view(&state.db, &policy_paths(state)).await?;
    view.user
        .into_iter()
        .find(|u| u.path == upsert.record.path)
        .ok_or_else(|| DesktopError::NotFound(upsert.record.path))
}

/// Removes a path from the user deny list. Audited. Returns `false` if it was not listed.
pub async fn sandbox_deny_remove_impl(
    state: &DesktopHostState,
    caller_window_label: &str,
    path: &str,
) -> Result<bool> {
    ensure_trusted_settings_caller(caller_window_label)?;
    Ok(sandbox_policy::remove_user_deny(&state.db, &actor(), path)
        .await?
        .is_some())
}

/// "Test a path": is it readable by bots under the effective policy?
pub async fn sandbox_check_path_impl(
    state: &DesktopHostState,
    caller_window_label: &str,
    path: &str,
) -> Result<PathCheck> {
    ensure_trusted_settings_caller(caller_window_label)?;
    Ok(sandbox_policy::check_path(&state.db, &policy_paths(state), path).await?)
}

/// The Sandbox tree: the roots for an empty `path`, else the children of `path` with their
/// status (allowed, denied, mixed). Never lists inside a denied folder.
pub async fn sandbox_tree_children_impl(
    state: &DesktopHostState,
    caller_window_label: &str,
    path: Option<&str>,
) -> Result<TreeListing> {
    ensure_trusted_settings_caller(caller_window_label)?;
    Ok(sandbox_tree::sandbox_tree_children(&state.db, &policy_paths(state), path).await?)
}

/// Sets the node-wide default CLI run mode. Audited. Returns the new mode.
pub async fn sandbox_set_cli_mode_impl(
    state: &DesktopHostState,
    caller_window_label: &str,
    mode: &str,
) -> Result<CliMode> {
    ensure_trusted_settings_caller(caller_window_label)?;
    let mode = CliMode::parse(mode).ok_or_else(|| {
        DesktopError::InvalidArgument(format!(
            "unknown CLI mode `{mode}` (expected full_access or cli_default)"
        ))
    })?;
    sandbox_policy::set_cli_mode_default(&state.db, &actor(), mode).await?;
    Ok(mode)
}

/// Opens (or focuses) the trusted Settings window. Any window may call this: it only shows
/// the Core-owned window, which then reads its data through its own trusted label.
#[tauri::command(rename_all = "snake_case")]
pub async fn settings_open_window(app: AppHandle) -> Result<()> {
    open_or_focus_settings_window(&app)
}

#[tauri::command(rename_all = "snake_case")]
pub async fn sandbox_settings_get(
    window: WebviewWindow,
    state: State<'_, DesktopHostState>,
) -> Result<SandboxSettingsView> {
    sandbox_settings_get_impl(state.inner(), &caller_label(&window)).await
}

#[tauri::command(rename_all = "snake_case")]
pub async fn sandbox_deny_add(
    window: WebviewWindow,
    state: State<'_, DesktopHostState>,
    input: SandboxDenyInput,
) -> Result<UserDenyView> {
    sandbox_deny_add_impl(state.inner(), &caller_label(&window), input).await
}

#[tauri::command(rename_all = "snake_case")]
pub async fn sandbox_deny_remove(
    window: WebviewWindow,
    state: State<'_, DesktopHostState>,
    path: String,
) -> Result<bool> {
    sandbox_deny_remove_impl(state.inner(), &caller_label(&window), &path).await
}

#[tauri::command(rename_all = "snake_case")]
pub async fn sandbox_check_path(
    window: WebviewWindow,
    state: State<'_, DesktopHostState>,
    path: String,
) -> Result<PathCheck> {
    sandbox_check_path_impl(state.inner(), &caller_label(&window), &path).await
}

#[tauri::command(rename_all = "snake_case")]
pub async fn sandbox_tree_children(
    window: WebviewWindow,
    state: State<'_, DesktopHostState>,
    path: Option<String>,
) -> Result<TreeListing> {
    sandbox_tree_children_impl(state.inner(), &caller_label(&window), path.as_deref()).await
}

#[tauri::command(rename_all = "snake_case")]
pub async fn sandbox_set_cli_mode(
    window: WebviewWindow,
    state: State<'_, DesktopHostState>,
    mode: String,
) -> Result<CliMode> {
    sandbox_set_cli_mode_impl(state.inner(), &caller_label(&window), &mode).await
}
