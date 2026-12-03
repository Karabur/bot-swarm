//! Bot Swarm Mobile Tauri v2 shell (`T9.1`–`T9.4`).
//!
//! Thin remote-only client bundling `bs-proto` and the client-only subset of `bs-federation`
//! (**zero** local bot execution, SQLite agent state, or plugin sandbox).

pub mod mobile_identity;
pub mod peer_client;

use bs_federation::{PairedPeerRecord, WireGroupMessage};
use bs_proto::{
    BotId, ChangeReqId, NodeId, ProjectId, RemoteCatalogWithItems, RemoteNodeStatus,
    RemotePendingApprovalsBundle, RemoteSessionControlAction, SessionId, VaultLockState,
    WorkflowRunId, WorldSnapshot,
};
use mobile_identity::{
    FileProtectedKeyStore, MobileAdminIdentity, OsKeychainKeyStore, PlatformBiometricGate,
};
use peer_client::MobilePeerClient;
use serde::Serialize;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};
use tauri::{Emitter, Manager, State};

/// Shared Tauri application state holding the thin [`MobilePeerClient`].
#[derive(Clone)]
pub struct MobileAppState {
    pub client: Arc<MobilePeerClient>,
}

#[derive(Debug, Serialize)]
pub struct SetNodePausedResponse {
    pub paused: bool,
}

#[derive(Debug, Serialize)]
pub struct UnsealVaultResponse {
    pub ok: bool,
    pub lock_state: VaultLockState,
    pub error: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct SubmitSignedApprovalResponse {
    pub req_id: String,
    pub accepted: bool,
    pub error: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct SendChatMessageResponse {
    pub msg_id: String,
    pub hlc: String,
}

#[derive(Debug, Serialize)]
pub struct SpinOffTaskResponse {
    pub session_id: SessionId,
}

#[derive(Debug, Serialize)]
pub struct ControlSessionResponse {
    pub session_id: SessionId,
    pub ok: bool,
    pub detail: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct LaunchCatalogItemResponse {
    pub session_id: SessionId,
    pub workflow_run_id: Option<WorkflowRunId>,
}

fn parse_node_id(raw: &str) -> Result<NodeId, String> {
    raw.parse::<NodeId>().map_err(|e| e.to_string())
}

fn parse_project_id(raw: Option<String>) -> Result<Option<ProjectId>, String> {
    raw.filter(|s| !s.trim().is_empty())
        .map(|s| s.parse::<ProjectId>().map_err(|e| e.to_string()))
        .transpose()
}

fn parse_bot_id(raw: &str) -> Result<BotId, String> {
    raw.parse::<BotId>().map_err(|e| e.to_string())
}

fn parse_opt_bot_id(raw: Option<String>) -> Result<Option<BotId>, String> {
    raw.filter(|s| !s.trim().is_empty())
        .map(|s| s.parse::<BotId>().map_err(|e| e.to_string()))
        .transpose()
}

fn parse_session_id(raw: &str) -> Result<SessionId, String> {
    raw.parse::<SessionId>().map_err(|e| e.to_string())
}

fn parse_opt_session_id(raw: Option<String>) -> Result<Option<SessionId>, String> {
    raw.filter(|s| !s.trim().is_empty())
        .map(|s| s.parse::<SessionId>().map_err(|e| e.to_string()))
        .transpose()
}

fn current_unix_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

#[tauri::command]
async fn mobile_get_world_snapshot(
    state: State<'_, MobileAppState>,
) -> Result<WorldSnapshot, String> {
    Ok(state.client.world_snapshot())
}

#[tauri::command]
async fn mobile_pair_node(
    state: State<'_, MobileAppState>,
    uri: String,
) -> Result<PairedPeerRecord, String> {
    let record = state
        .client
        .pair_with_uri(&uri)
        .await
        .map_err(|e| e.to_string())?;
    let _ = state.client.ensure_connected(&record.peer_id).await;
    Ok(record)
}

#[tauri::command]
async fn mobile_list_nodes_status(
    state: State<'_, MobileAppState>,
) -> Result<Vec<RemoteNodeStatus>, String> {
    Ok(state.client.list_nodes_status().await)
}

#[tauri::command]
async fn mobile_set_node_paused(
    state: State<'_, MobileAppState>,
    node_id: String,
    paused: bool,
) -> Result<SetNodePausedResponse, String> {
    let nid = parse_node_id(&node_id)?;
    let _ = state.client.ensure_connected(&nid).await;
    let next = state
        .client
        .set_node_paused(&nid, paused)
        .await
        .map_err(|e| e.to_string())?;
    Ok(SetNodePausedResponse { paused: next })
}

#[tauri::command]
async fn mobile_unseal_vault(
    state: State<'_, MobileAppState>,
    node_id: String,
    passphrase: String,
) -> Result<UnsealVaultResponse, String> {
    let nid = parse_node_id(&node_id)?;
    let _ = state.client.ensure_connected(&nid).await;
    let (ok, lock_state, error) = state
        .client
        .unseal_vault(&nid, passphrase)
        .await
        .map_err(|e| e.to_string())?;
    Ok(UnsealVaultResponse {
        ok,
        lock_state,
        error,
    })
}

#[tauri::command]
async fn mobile_list_pending_approvals(
    state: State<'_, MobileAppState>,
) -> Result<Vec<RemotePendingApprovalsBundle>, String> {
    state
        .client
        .list_pending_approvals()
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn mobile_submit_signed_approval(
    state: State<'_, MobileAppState>,
    node_id: String,
    req_id: String,
    payload_sha256: String,
    approved: bool,
    note: Option<String>,
) -> Result<SubmitSignedApprovalResponse, String> {
    let nid = parse_node_id(&node_id)?;
    let parsed_req_id = req_id.parse::<ChangeReqId>().map_err(|e| e.to_string())?;
    let _ = state.client.ensure_connected(&nid).await;
    let (accepted, error) = state
        .client
        .submit_signed_approval(
            &nid,
            parsed_req_id,
            payload_sha256,
            approved,
            note,
            current_unix_ms(),
        )
        .await
        .map_err(|e| e.to_string())?;
    Ok(SubmitSignedApprovalResponse {
        req_id,
        accepted,
        error,
    })
}

#[tauri::command]
async fn mobile_sync_chat_messages(
    state: State<'_, MobileAppState>,
    node_id: String,
    channel_id: String,
    project_id: Option<String>,
) -> Result<Vec<WireGroupMessage>, String> {
    let nid = parse_node_id(&node_id)?;
    let pid = parse_project_id(project_id)?;
    let _ = state.client.ensure_connected(&nid).await;
    state
        .client
        .sync_chat_messages(&nid, channel_id, pid)
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn mobile_send_chat_message(
    state: State<'_, MobileAppState>,
    node_id: String,
    channel_id: String,
    project_id: Option<String>,
    bot_id: Option<String>,
    body: String,
    mentions: Vec<String>,
) -> Result<SendChatMessageResponse, String> {
    let nid = parse_node_id(&node_id)?;
    let pid = parse_project_id(project_id)?;
    let bid = parse_opt_bot_id(bot_id)?;
    let _ = state.client.ensure_connected(&nid).await;
    let (msg_id, hlc) = state
        .client
        .send_chat_message(&nid, channel_id, pid, bid, body, mentions)
        .await
        .map_err(|e| e.to_string())?;
    Ok(SendChatMessageResponse {
        msg_id,
        hlc: hlc.to_string(),
    })
}

#[tauri::command]
#[allow(clippy::too_many_arguments)]
async fn mobile_spin_off_task(
    state: State<'_, MobileAppState>,
    node_id: String,
    project_id: Option<String>,
    bot_id: String,
    origin_session_id: Option<String>,
    title: String,
    prompt: String,
    use_worktree: bool,
) -> Result<SpinOffTaskResponse, String> {
    let nid = parse_node_id(&node_id)?;
    let pid = parse_project_id(project_id)?;
    let bid = parse_bot_id(&bot_id)?;
    let origin = parse_opt_session_id(origin_session_id)?;
    let _ = state.client.ensure_connected(&nid).await;
    let session_id = state
        .client
        .spin_off_task(&nid, pid, bid, origin, title, prompt, use_worktree)
        .await
        .map_err(|e| e.to_string())?;
    Ok(SpinOffTaskResponse { session_id })
}

#[tauri::command]
async fn mobile_control_session(
    state: State<'_, MobileAppState>,
    node_id: String,
    session_id: String,
    action: RemoteSessionControlAction,
) -> Result<ControlSessionResponse, String> {
    let nid = parse_node_id(&node_id)?;
    let sid = parse_session_id(&session_id)?;
    let _ = state.client.ensure_connected(&nid).await;
    let (ok, detail) = state
        .client
        .control_session(&nid, sid.clone(), action)
        .await
        .map_err(|e| e.to_string())?;
    Ok(ControlSessionResponse {
        session_id: sid,
        ok,
        detail,
    })
}

#[tauri::command]
async fn mobile_list_catalogs(
    state: State<'_, MobileAppState>,
    node_id: String,
    project_id: Option<String>,
) -> Result<Vec<RemoteCatalogWithItems>, String> {
    let nid = parse_node_id(&node_id)?;
    let pid = parse_project_id(project_id)?;
    let _ = state.client.ensure_connected(&nid).await;
    state
        .client
        .list_catalogs(&nid, pid)
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn mobile_launch_catalog_item(
    state: State<'_, MobileAppState>,
    node_id: String,
    catalog_id: String,
    item_id: String,
    project_id: Option<String>,
    bot_id: Option<String>,
    params: serde_json::Value,
) -> Result<LaunchCatalogItemResponse, String> {
    let nid = parse_node_id(&node_id)?;
    let pid = parse_project_id(project_id)?;
    let bid = parse_opt_bot_id(bot_id)?;
    let _ = state.client.ensure_connected(&nid).await;
    let (session_id, workflow_run_id) = state
        .client
        .launch_catalog_item(&nid, catalog_id, item_id, pid, bid, params)
        .await
        .map_err(|e| e.to_string())?;
    Ok(LaunchCatalogItemResponse {
        session_id,
        workflow_run_id,
    })
}

#[tauri::command]
async fn mobile_search_project_context(
    state: State<'_, MobileAppState>,
    node_id: String,
    project_id: String,
    query: String,
    limit: Option<usize>,
) -> Result<Vec<String>, String> {
    let nid = parse_node_id(&node_id)?;
    let pid = project_id.parse::<ProjectId>().map_err(|e| e.to_string())?;
    let _ = state.client.ensure_connected(&nid).await;
    state
        .client
        .search_project_context(&nid, pid, query, limit)
        .await
        .map_err(|e| e.to_string())
}

fn resolve_mobile_data_dir(app: &tauri::App) -> PathBuf {
    if let Ok(dir) = app.path().app_data_dir() {
        return dir;
    }
    if let Some(home) = std::env::var_os("HOME") {
        return PathBuf::from(home).join(".bot-swarm-mobile");
    }
    std::env::temp_dir().join("bot-swarm-mobile")
}

/// Initializes the Tauri v2 Mobile application runtime.
#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run_mobile_app() -> anyhow::Result<()> {
    tauri::Builder::default()
        .setup(|app| {
            let data_dir = resolve_mobile_data_dir(app);
            std::fs::create_dir_all(&data_dir)?;

            let keychain = OsKeychainKeyStore::default();
            let admin_identity = match MobileAdminIdentity::load_or_create(&keychain) {
                Ok(id) => id,
                Err(err) => {
                    tracing::warn!(error = %err, "OS keychain unavailable; falling back to 0600 file keystore");
                    let fallback = FileProtectedKeyStore::new(data_dir.join("admin_identity.json"));
                    MobileAdminIdentity::load_or_create(&fallback)?
                }
            };

            let client = Arc::new(MobilePeerClient::new(
                &data_dir,
                Arc::new(admin_identity),
                Arc::new(PlatformBiometricGate::new()),
            )?);

            let mut delta_rx = client.subscribe_world_deltas();
            let app_handle = app.handle().clone();
            let relay_client = Arc::clone(&client);
            tauri::async_runtime::spawn(async move {
                loop {
                    match delta_rx.recv().await {
                        Ok(delta) => {
                            let _ = app_handle.emit("bs://world-delta", &delta);
                        }
                        // Deltas were lost: subscribe again first, then send the merged
                        // snapshot so the UI replaces its state (review-3 R21). A delta that
                        // lands in between is in the snapshot too; applying it again is a no-op.
                        Err(tokio::sync::broadcast::error::RecvError::Lagged(skipped)) => {
                            tracing::warn!(skipped, "world delta relay lagged; resyncing UI");
                            delta_rx = relay_client.subscribe_world_deltas();
                            let snapshot = relay_client.world_snapshot();
                            let _ = app_handle.emit("bs://world-resync", &snapshot);
                        }
                        Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                    }
                }
            });

            app.manage(MobileAppState { client });
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            mobile_get_world_snapshot,
            mobile_pair_node,
            mobile_list_nodes_status,
            mobile_set_node_paused,
            mobile_unseal_vault,
            mobile_list_pending_approvals,
            mobile_submit_signed_approval,
            mobile_sync_chat_messages,
            mobile_send_chat_message,
            mobile_spin_off_task,
            mobile_control_session,
            mobile_list_catalogs,
            mobile_launch_catalog_item,
            mobile_search_project_context,
        ])
        .run(tauri::generate_context!())?;
    Ok(())
}
