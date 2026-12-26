//! Core-trusted IPC commands for Settings -> MCP Servers (`core-mcp`) and the
//! Approval Panel MCP request cards (`main-skin`).

use std::process::{Command, Stdio};

use bs_runtime::{
    McpRequestView, McpServerActionsView, McpServerSummary, OAuthStartResult, SetMcpAuthInput,
    UpsertMcpServerInput,
};
use serde::{Deserialize, Serialize};
use tauri::{State, WebviewWindow};

use crate::error::{DesktopError, Result};
use crate::ipc_commands::ensure_approval_caller;
use crate::state::DesktopHostState;
use crate::trusted_ui::{caller_label, TRUSTED_WINDOW_MCP};

fn ensure_mcp_settings_caller(label: &str) -> Result<()> {
    if label == TRUSTED_WINDOW_MCP {
        Ok(())
    } else {
        Err(DesktopError::UntrustedWindowCaller {
            label: label.to_owned(),
        })
    }
}

fn open_system_browser_url(raw: &str) -> Result<()> {
    let parsed = url::Url::parse(raw.trim())
        .map_err(|e| DesktopError::InvalidArgument(format!("invalid OAuth URL: {e}")))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(DesktopError::InvalidArgument(
            "OAuth URL must use http or https".to_owned(),
        ));
    }
    let opener = if cfg!(target_os = "macos") {
        "/usr/bin/open"
    } else {
        "xdg-open"
    };
    Command::new(opener)
        .arg(parsed.as_str())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    Ok(())
}

/// Complete view returned to Settings -> MCP Servers (`core-mcp`). Never includes secrets.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct McpSettingsView {
    pub servers: Vec<McpServerSummary>,
    pub pending_requests: Vec<McpRequestView>,
    pub recent_requests: Vec<McpRequestView>,
    pub bots: Vec<(String, String)>,
    pub projects: Vec<(String, String)>,
}

/// Combined upsert payload from Settings UI (server config + optional initial secrets).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct McpServerUpsertPayload {
    pub server: UpsertMcpServerInput,
    #[serde(default)]
    pub auth: Option<SetMcpAuthInput>,
}

/// Payload for approving or denying a bot MCP create/authorize request.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct McpRequestResolvePayload {
    pub request_id: String,
    pub approve: bool,
    #[serde(default)]
    pub auth: Option<SetMcpAuthInput>,
    #[serde(default)]
    pub user_note: Option<String>,
}

// ============================================================================
// Core Settings page (`core-mcp`) implementations
// ============================================================================

pub async fn mcp_settings_view_impl(
    state: &DesktopHostState,
    caller_window_label: &str,
) -> Result<McpSettingsView> {
    ensure_mcp_settings_caller(caller_window_label)?;
    let servers = state
        .mcp_servers
        .list_all_servers()
        .await
        .map_err(DesktopError::InvalidArgument)?;
    let pending_requests = state
        .mcp_servers
        .list_pending_requests()
        .await
        .map_err(DesktopError::InvalidArgument)?;
    let recent_requests = state
        .mcp_servers
        .list_recent_requests(30)
        .await
        .map_err(DesktopError::InvalidArgument)?;
    let bots = state
        .db
        .bots()
        .list_all_bots()
        .await?
        .into_iter()
        .map(|b| (b.bot_id.as_str().to_owned(), b.manifest.name))
        .collect();
    let projects = state
        .db
        .projects()
        .list_projects()
        .await?
        .into_iter()
        .map(|p| (p.project_id.as_str().to_owned(), p.name))
        .collect();
    Ok(McpSettingsView {
        servers,
        pending_requests,
        recent_requests,
        bots,
        projects,
    })
}

pub async fn mcp_server_upsert_impl(
    state: &DesktopHostState,
    caller_window_label: &str,
    payload: McpServerUpsertPayload,
) -> Result<McpServerSummary> {
    ensure_mcp_settings_caller(caller_window_label)?;
    let actor = format!("trusted_window:{TRUSTED_WINDOW_MCP}");
    let summary = state
        .mcp_servers
        .upsert_server(payload.server, &actor)
        .await
        .map_err(DesktopError::InvalidArgument)?;
    if let Some(auth) = payload.auth {
        return state
            .mcp_servers
            .set_server_auth(&summary.server_id, auth, &actor)
            .await
            .map_err(DesktopError::InvalidArgument);
    }
    Ok(summary)
}

pub async fn mcp_server_delete_impl(
    state: &DesktopHostState,
    caller_window_label: &str,
    server_id: &str,
) -> Result<bool> {
    ensure_mcp_settings_caller(caller_window_label)?;
    let actor = format!("trusted_window:{TRUSTED_WINDOW_MCP}");
    state
        .mcp_servers
        .delete_server(server_id, &actor)
        .await
        .map_err(DesktopError::InvalidArgument)
}

pub async fn mcp_server_set_enabled_impl(
    state: &DesktopHostState,
    caller_window_label: &str,
    server_id: &str,
    enabled: bool,
) -> Result<bool> {
    ensure_mcp_settings_caller(caller_window_label)?;
    let actor = format!("trusted_window:{TRUSTED_WINDOW_MCP}");
    state
        .mcp_servers
        .set_enabled(server_id, enabled, &actor)
        .await
        .map_err(DesktopError::InvalidArgument)
}

pub async fn mcp_server_set_auth_impl(
    state: &DesktopHostState,
    caller_window_label: &str,
    server_id: &str,
    auth: SetMcpAuthInput,
) -> Result<McpServerSummary> {
    ensure_mcp_settings_caller(caller_window_label)?;
    let actor = format!("trusted_window:{TRUSTED_WINDOW_MCP}");
    state
        .mcp_servers
        .set_server_auth(server_id, auth, &actor)
        .await
        .map_err(DesktopError::InvalidArgument)
}

pub async fn mcp_server_revoke_auth_impl(
    state: &DesktopHostState,
    caller_window_label: &str,
    server_id: &str,
) -> Result<()> {
    ensure_mcp_settings_caller(caller_window_label)?;
    let actor = format!("trusted_window:{TRUSTED_WINDOW_MCP}");
    state
        .mcp_servers
        .revoke_server_auth(server_id, &actor)
        .await
        .map_err(DesktopError::InvalidArgument)
}

pub async fn mcp_server_start_oauth_impl(
    state: &DesktopHostState,
    caller_window_label: &str,
    server_id: &str,
    scopes: Option<Vec<String>>,
    open_browser: bool,
) -> Result<OAuthStartResult> {
    ensure_mcp_settings_caller(caller_window_label)?;
    let actor = format!("trusted_window:{TRUSTED_WINDOW_MCP}");
    let res = state
        .mcp_servers
        .start_oauth_flow(server_id, scopes, None, &actor)
        .await
        .map_err(DesktopError::InvalidArgument)?;
    if open_browser {
        open_system_browser_url(&res.authorize_url)?;
    }
    Ok(res)
}

pub async fn mcp_server_inspect_actions_impl(
    state: &DesktopHostState,
    caller_window_label: &str,
    server_id: &str,
    refresh: bool,
) -> Result<McpServerActionsView> {
    ensure_mcp_settings_caller(caller_window_label)?;
    state
        .mcp_servers
        .inspect_server_actions(server_id, refresh)
        .await
        .map_err(DesktopError::InvalidArgument)
}

// ============================================================================
// Approval Panel (`main-skin` and `core-mcp`) implementations
// ============================================================================

pub async fn mcp_requests_pending_impl(
    state: &DesktopHostState,
    caller_window_label: &str,
) -> Result<Vec<McpRequestView>> {
    if caller_window_label != TRUSTED_WINDOW_MCP {
        ensure_approval_caller(caller_window_label)?;
    }
    state
        .mcp_servers
        .list_pending_requests()
        .await
        .map_err(DesktopError::InvalidArgument)
}

pub async fn mcp_request_resolve_impl(
    state: &DesktopHostState,
    caller_window_label: &str,
    payload: McpRequestResolvePayload,
) -> Result<McpRequestView> {
    if caller_window_label != TRUSTED_WINDOW_MCP {
        ensure_approval_caller(caller_window_label)?;
    }
    let actor = format!("approval_caller:{caller_window_label}");
    if payload.approve {
        state
            .mcp_servers
            .approve_request(&payload.request_id, payload.auth, payload.user_note, &actor)
            .await
            .map_err(DesktopError::InvalidArgument)
    } else {
        state
            .mcp_servers
            .deny_request(&payload.request_id, payload.user_note, &actor)
            .await
            .map_err(DesktopError::InvalidArgument)
    }
}

pub async fn mcp_request_start_oauth_impl(
    state: &DesktopHostState,
    caller_window_label: &str,
    request_id: &str,
    open_browser: bool,
) -> Result<OAuthStartResult> {
    if caller_window_label != TRUSTED_WINDOW_MCP {
        ensure_approval_caller(caller_window_label)?;
    }
    let req = state
        .db
        .mcp_servers()
        .get_request(request_id)
        .await?
        .ok_or_else(|| DesktopError::NotFound(format!("MCP request `{request_id}` not found")))?;
    let server_id = req.server_id.ok_or_else(|| {
        DesktopError::InvalidArgument(
            "MCP request does not reference an existing server".to_owned(),
        )
    })?;
    let payload: serde_json::Value = serde_json::from_str(&req.payload_json).unwrap_or_default();
    let scopes = payload
        .get("scopes")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(ToOwned::to_owned))
                .collect::<Vec<_>>()
        })
        .filter(|v| !v.is_empty());
    let actor = format!("approval_caller:{caller_window_label}");
    let res = state
        .mcp_servers
        .start_oauth_flow(&server_id, scopes, Some(request_id.to_owned()), &actor)
        .await
        .map_err(DesktopError::InvalidArgument)?;
    if open_browser {
        open_system_browser_url(&res.authorize_url)?;
    }
    Ok(res)
}

// ============================================================================
// Tauri IPC commands
// ============================================================================

#[tauri::command(rename_all = "snake_case")]
pub async fn mcp_settings_view(
    window: WebviewWindow,
    state: State<'_, DesktopHostState>,
) -> Result<McpSettingsView> {
    mcp_settings_view_impl(state.inner(), &caller_label(&window)).await
}

#[tauri::command(rename_all = "snake_case")]
pub async fn mcp_server_upsert(
    window: WebviewWindow,
    state: State<'_, DesktopHostState>,
    payload: McpServerUpsertPayload,
) -> Result<McpServerSummary> {
    mcp_server_upsert_impl(state.inner(), &caller_label(&window), payload).await
}

#[tauri::command(rename_all = "snake_case")]
pub async fn mcp_server_delete(
    window: WebviewWindow,
    state: State<'_, DesktopHostState>,
    server_id: String,
) -> Result<bool> {
    mcp_server_delete_impl(state.inner(), &caller_label(&window), &server_id).await
}

#[tauri::command(rename_all = "snake_case")]
pub async fn mcp_server_set_enabled(
    window: WebviewWindow,
    state: State<'_, DesktopHostState>,
    server_id: String,
    enabled: bool,
) -> Result<bool> {
    mcp_server_set_enabled_impl(state.inner(), &caller_label(&window), &server_id, enabled).await
}

#[tauri::command(rename_all = "snake_case")]
pub async fn mcp_server_set_auth(
    window: WebviewWindow,
    state: State<'_, DesktopHostState>,
    server_id: String,
    auth: SetMcpAuthInput,
) -> Result<McpServerSummary> {
    mcp_server_set_auth_impl(state.inner(), &caller_label(&window), &server_id, auth).await
}

#[tauri::command(rename_all = "snake_case")]
pub async fn mcp_server_revoke_auth(
    window: WebviewWindow,
    state: State<'_, DesktopHostState>,
    server_id: String,
) -> Result<()> {
    mcp_server_revoke_auth_impl(state.inner(), &caller_label(&window), &server_id).await
}

#[tauri::command(rename_all = "snake_case")]
pub async fn mcp_server_start_oauth(
    window: WebviewWindow,
    state: State<'_, DesktopHostState>,
    server_id: String,
    scopes: Option<Vec<String>>,
) -> Result<OAuthStartResult> {
    mcp_server_start_oauth_impl(
        state.inner(),
        &caller_label(&window),
        &server_id,
        scopes,
        true,
    )
    .await
}

#[tauri::command(rename_all = "snake_case")]
pub async fn mcp_server_inspect_actions(
    window: WebviewWindow,
    state: State<'_, DesktopHostState>,
    server_id: String,
    refresh: Option<bool>,
) -> Result<McpServerActionsView> {
    mcp_server_inspect_actions_impl(
        state.inner(),
        &caller_label(&window),
        &server_id,
        refresh.unwrap_or(false),
    )
    .await
}

#[tauri::command(rename_all = "snake_case")]
pub async fn mcp_requests_pending(
    window: WebviewWindow,
    state: State<'_, DesktopHostState>,
) -> Result<Vec<McpRequestView>> {
    mcp_requests_pending_impl(state.inner(), &caller_label(&window)).await
}

#[tauri::command(rename_all = "snake_case")]
pub async fn mcp_request_resolve(
    window: WebviewWindow,
    state: State<'_, DesktopHostState>,
    payload: McpRequestResolvePayload,
) -> Result<McpRequestView> {
    mcp_request_resolve_impl(state.inner(), &caller_label(&window), payload).await
}

#[tauri::command(rename_all = "snake_case")]
pub async fn mcp_request_start_oauth(
    window: WebviewWindow,
    state: State<'_, DesktopHostState>,
    request_id: String,
) -> Result<OAuthStartResult> {
    mcp_request_start_oauth_impl(state.inner(), &caller_label(&window), &request_id, true).await
}
