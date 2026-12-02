//! Typed Tauri v2 IPC commands matching `@bot-swarm/skin-sdk` and Core-only security boundaries (`T6.1`, `SEC-S3`).

use crate::error::{DesktopError, Result};
use crate::state::DesktopHostState;
use crate::trusted_ui::approval_window::{build_approval_queue_item, ApprovalQueueItem};
use crate::trusted_ui::touchid_macos::{requires_biometric_confirmation, BiometricOutcome};
use crate::trusted_ui::TRUSTED_WINDOW_APPROVAL;
use crate::window_manager::open_or_recreate_main_skin_window;
use bs_core::{
    ApprovalResolution, BackgroundSessionRequest, GroupChatPost, GroupChatRouteOutcome,
    RegisteredProject, SenderKind, UserApprovalDecision,
};
use bs_plugins::overlay::{collect_relative_files, compute_dir_tree_hash};
use bs_plugins::{
    check_upgrade_status, import_zip, retire_local_override, CatalogDescriptor, CatalogItem,
    DiffSanitizer, ExtensionKind, ExtensionManifest, GitHubPrClient, PackageLayer,
    PermissionDelta, RedactionFinding, SettingFieldSchema, UpgradeStatus, UpstreamPrRequest,
    UpstreamPrResult,
};
use bs_proto::{
    BotId, BotManifest, ChangeReqId, ProjectId, ProjectManifest, SessionId, SessionKind,
    TriggerProvenance, WorldBot, WorldProject, WorldSnapshot,
};
use bs_sandbox::{MergeOutcome, TaskWorktree, WorktreeSummary};
use bs_storage::{
    init_bot_workspace, load_bot_context, BotRecord, ChangeRequestStatus, ConfigTrustVerifier,
    NewAuditLog, PluginKvRecord, ProjectPaths, ProjectRecord, StoredTrustStatus,
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};
use tauri::{AppHandle, State, WebviewWindow};

fn now_ms_i64() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// **Mandatory Security Boundary (`SEC-S3`):** Only the Core-owned `"core-approval"` WebView window
/// may list or resolve pending self-update / trust approvals.
pub fn ensure_trusted_approval_caller(window_label: &str) -> Result<()> {
    if window_label == TRUSTED_WINDOW_APPROVAL {
        Ok(())
    } else {
        Err(DesktopError::UntrustedWindowCaller {
            label: window_label.to_owned(),
        })
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatSendResponse {
    pub session_id: SessionId,
    pub output_text: String,
    pub summary: String,
    pub final_state: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GroupChatPostResponse {
    pub msg_id: String,
    pub woken_bots: Vec<BotId>,
    pub paused_for_turn_limit: bool,
    pub pause_banner: Option<String>,
    pub consecutive_bot_turns: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CatalogWithItems {
    pub descriptor: CatalogDescriptor,
    pub items: Vec<CatalogItem>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MemoryEntryView {
    pub file_name: String,
    pub content: String,
    pub modified_ms: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BotWorkspaceView {
    pub bot_id: BotId,
    pub project_id: Option<ProjectId>,
    pub workspace_path: String,
    pub manifest: BotManifest,
    pub soul_md: String,
    pub agents_md: String,
    pub recent_memories: Vec<MemoryEntryView>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BotSaveResponse {
    pub bot_id: BotId,
    pub sha256: String,
    pub workspace_path: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProjectSaveResponse {
    pub project_id: ProjectId,
    pub sha256: String,
    pub project_toml_path: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PluginSettingsView {
    pub plugin_id: String,
    pub schema: BTreeMap<String, SettingFieldSchema>,
    pub values: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SkinDescriptor {
    pub id: String,
    pub name: String,
    pub description: Option<String>,
    pub layer: String,
    pub active: bool,
    pub polygon_hit_test: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PackageInfoView {
    pub id: String,
    pub name: Option<String>,
    pub kind: ExtensionKind,
    pub version: String,
    pub layer: String,
    pub upgrade_status: UpgradeStatus,
    pub has_snapshots: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PackageRollbackView {
    pub package_id: String,
    pub snapshot_id: String,
    pub restored_at_ms: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpstreamPrSubmitInput {
    pub package_id: String,
    pub upstream_owner: String,
    pub upstream_repo: String,
    pub base_branch: String,
    pub branch_name: String,
    pub title: String,
    pub body: String,
    #[serde(default)]
    pub github_access_token: Option<String>,
    #[serde(default)]
    pub dry_run: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpstreamPrSubmitOutput {
    pub sanitized_request: UpstreamPrRequest,
    pub redactions: Vec<RedactionFinding>,
    pub pr_result: Option<UpstreamPrResult>,
}

// ============================================================================
// Pure testable implementation functions (`*_impl`)
// ============================================================================

pub fn world_get_snapshot_impl(state: &DesktopHostState) -> WorldSnapshot {
    state.world_hub.snapshot()
}

pub async fn chat_send_message_impl(
    state: &DesktopHostState,
    bot_id: Option<String>,
    project_id: Option<String>,
    session_id: Option<String>,
    message: String,
) -> Result<ChatSendResponse> {
    if message.trim().is_empty() {
        return Err(DesktopError::InvalidArgument(
            "chat message cannot be empty".to_owned(),
        ));
    }
    let parsed_bot = bot_id.as_deref().map(str::parse::<BotId>).transpose()?;
    let parsed_proj = project_id
        .as_deref()
        .map(str::parse::<ProjectId>)
        .transpose()?;

    let sess_id = match session_id {
        Some(raw) if !raw.trim().is_empty() => raw.parse::<SessionId>()?,
        _ => {
            let title = parsed_bot
                .as_ref()
                .map(|b| format!("Chat with {b}"))
                .unwrap_or_else(|| "Direct Chat".to_owned());
            state
                .scheduler
                .start_chat_session(
                    parsed_proj,
                    parsed_bot,
                    None,
                    title,
                    Some(TriggerProvenance::UserInteractive),
                )
                .await?
        }
    };

    // Enqueue only (FR-S3): the reply streams to skins as `session_output_delta` /
    // `session_turn_finished` World deltas, so this IPC call never waits on the agent.
    // Dropping the completion receiver is fine; the turn still runs and persists its result.
    let _completion = state.scheduler.submit_chat_turn(&sess_id, message).await?;
    Ok(ChatSendResponse {
        session_id: sess_id,
        output_text: String::new(),
        summary: String::new(),
        final_state: bs_proto::SessionState::Queued.as_str().to_owned(),
    })
}

pub async fn group_chat_post_impl(
    state: &DesktopHostState,
    channel_id: String,
    project_id: Option<String>,
    sender_id: Option<String>,
    body: String,
    reply_to_msg_id: Option<String>,
) -> Result<GroupChatPostResponse> {
    let parsed_proj = project_id
        .as_deref()
        .map(str::parse::<ProjectId>)
        .transpose()?;
    let outcome: GroupChatRouteOutcome = state
        .group_chat
        .post_message(GroupChatPost {
            channel_id,
            project_id: parsed_proj,
            sender_kind: SenderKind::User,
            sender_id: sender_id.unwrap_or_else(|| "user".to_owned()),
            body,
            reply_to_msg_id,
        })
        .await?;

    Ok(GroupChatPostResponse {
        msg_id: outcome.message.msg_id,
        woken_bots: outcome.woken_bots,
        paused_for_turn_limit: outcome.paused_for_turn_limit,
        pause_banner: outcome.pause_banner,
        consecutive_bot_turns: outcome.consecutive_bot_turns,
    })
}

pub async fn session_spawn_task_impl(
    state: &DesktopHostState,
    origin_session_id: String,
    title: String,
    distilled_brief: String,
    context_refs: Vec<String>,
    isolate_worktree: bool,
    workflow_id: Option<String>,
) -> Result<SessionId> {
    let origin = origin_session_id.parse::<SessionId>()?;
    let spawned = state
        .scheduler
        .spawn_task_from_chat(
            &origin,
            title,
            distilled_brief,
            context_refs,
            isolate_worktree,
            workflow_id,
        )
        .await?;
    Ok(spawned)
}

pub async fn session_steer_impl(
    state: &DesktopHostState,
    session_id: String,
    instruction: String,
) -> Result<()> {
    let sid = session_id.parse::<SessionId>()?;
    state.scheduler.steer_session(&sid, instruction).await?;
    Ok(())
}

pub async fn session_cancel_impl(state: &DesktopHostState, session_id: String) -> Result<()> {
    let sid = session_id.parse::<SessionId>()?;
    state.scheduler.cancel_session(&sid).await?;
    Ok(())
}

async fn resolve_session_worktree(
    state: &DesktopHostState,
    sid: &SessionId,
) -> Result<(Option<PathBuf>, TaskWorktree)> {
    let tracked_wt = {
        state
            .worktrees
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .get(sid)
            .cloned()
    };
    if let Some(wt) = tracked_wt {
        let repo_root = resolve_repo_root_for_session(state, sid).await?;
        return Ok((repo_root, wt));
    }

    let rec = state
        .db
        .sessions()
        .get_session(sid)
        .await?
        .ok_or_else(|| DesktopError::NotFound(format!("session `{sid}`")))?;
    let wt_path = rec.worktree_path.as_ref().ok_or_else(|| {
        DesktopError::InvalidArgument(format!("session `{sid}` has no isolated worktree"))
    })?;
    let wt_branch = rec.worktree_branch.clone().unwrap_or_else(|| "HEAD".to_owned());
    let bot_id = rec.bot_id.clone().unwrap_or_else(|| BotId::new("bot_main"));
    let repo_root = resolve_repo_root_for_session(state, sid).await?;

    let wt = TaskWorktree {
        session_id: sid.clone(),
        bot_id,
        branch_name: wt_branch,
        worktree_path: PathBuf::from(wt_path),
        base_commit: "HEAD~1".to_owned(),
    };
    Ok((repo_root, wt))
}

async fn resolve_repo_root_for_session(
    state: &DesktopHostState,
    sid: &SessionId,
) -> Result<Option<PathBuf>> {
    let Some(rec) = state.db.sessions().get_session(sid).await? else {
        return Ok(None);
    };
    let Some(proj_id) = rec.project_id else {
        return Ok(None);
    };
    let Some(proj) = state.db.projects().get_project(&proj_id).await? else {
        return Ok(None);
    };
    Ok(proj.repo_path.map(PathBuf::from))
}

pub async fn worktree_get_diff_impl(
    state: &DesktopHostState,
    session_id: String,
) -> Result<WorktreeSummary> {
    let sid = session_id.parse::<SessionId>()?;
    let (_repo, wt) = resolve_session_worktree(state, &sid).await?;
    Ok(state.worktree_manager.inspect_worktree_diff(&wt).await?)
}

pub async fn worktree_merge_impl(
    state: &DesktopHostState,
    session_id: String,
    cleanup: Option<bool>,
) -> Result<MergeOutcome> {
    let sid = session_id.parse::<SessionId>()?;
    let (repo_opt, wt) = resolve_session_worktree(state, &sid).await?;
    let repo_root = repo_opt.ok_or_else(|| {
        DesktopError::InvalidArgument(format!("session `{sid}` project has no local repo_path"))
    })?;
    let outcome = state
        .worktree_manager
        .merge_worktree_fast_forward_or_check(&repo_root, &wt)
        .await?;

    if cleanup.unwrap_or(false) && matches!(outcome, MergeOutcome::MergedCleanly { .. }) {
        let _ = state
            .worktree_manager
            .cleanup_worktree(&repo_root, &wt, false)
            .await;
    }
    Ok(outcome)
}

pub async fn catalog_list_impl(state: &DesktopHostState) -> Result<Vec<CatalogWithItems>> {
    let descriptors = state.registry.list_catalogs()?;
    let mut out = Vec::with_capacity(descriptors.len());
    for desc in descriptors {
        let items = state
            .registry
            .list_catalog_items(&desc.catalog_id)
            .await
            .unwrap_or_default();
        out.push(CatalogWithItems {
            descriptor: desc,
            items,
        });
    }
    Ok(out)
}

pub async fn catalog_launch_impl(
    state: &DesktopHostState,
    catalog_id: String,
    item_id: String,
    project_id: Option<String>,
    bot_id: Option<String>,
    params: Option<serde_json::Value>,
) -> Result<SessionId> {
    let parsed_proj = project_id
        .as_deref()
        .map(str::parse::<ProjectId>)
        .transpose()?;
    let parsed_bot = bot_id.as_deref().map(str::parse::<BotId>).transpose()?;
    let prompt_text = params
        .as_ref()
        .and_then(|v| v.get("prompt"))
        .and_then(|v| v.as_str())
        .map(ToOwned::to_owned)
        .unwrap_or_else(|| format!("Run catalog `{catalog_id}` item `{item_id}`"));

    let session_id = state
        .scheduler
        .start_background_session(BackgroundSessionRequest {
            project_id: parsed_proj,
            bot_id: parsed_bot,
            kind: SessionKind::Task,
            title: format!("{catalog_id}: {item_id}"),
            prompt: prompt_text,
            distilled_brief: params.map(|p| p.to_string()),
            context_refs: Vec::new(),
            workflow_id: if catalog_id == "workflows" {
                Some(item_id)
            } else {
                None
            },
            isolate_worktree: false,
            trigger_provenance: Some(TriggerProvenance::UserInteractive),
        })
        .await?;

    Ok(session_id)
}

pub async fn bot_read_workspace_impl(
    state: &DesktopHostState,
    bot_id: String,
    project_id: Option<String>,
) -> Result<BotWorkspaceView> {
    let bid = bot_id.parse::<BotId>()?;
    let pid = project_id
        .as_deref()
        .map(str::parse::<ProjectId>)
        .transpose()?;

    let rec = state
        .db
        .bots()
        .get_bot(pid.as_ref(), &bid)
        .await?
        .ok_or_else(|| DesktopError::NotFound(format!("bot `{bid}`")))?;

    let ctx = load_bot_context(&PathBuf::from(&rec.workspace_path), 10).await?;
    Ok(BotWorkspaceView {
        bot_id: bid,
        project_id: pid,
        workspace_path: rec.workspace_path,
        manifest: ctx.manifest,
        soul_md: ctx.soul_md,
        agents_md: ctx.agents_md,
        recent_memories: ctx
            .recent_memories
            .into_iter()
            .map(|m| MemoryEntryView {
                file_name: m.file_name,
                content: m.content,
                modified_ms: m.modified_ms,
            })
            .collect(),
    })
}

pub async fn bot_save_workspace_impl(
    state: &DesktopHostState,
    bot_id: String,
    project_id: Option<String>,
    manifest: BotManifest,
    soul_md: String,
    agents_md: String,
) -> Result<BotSaveResponse> {
    let bid = bot_id.parse::<BotId>()?;
    let pid = project_id
        .as_deref()
        .map(str::parse::<ProjectId>)
        .transpose()?;
    let slug = bid.as_str().strip_prefix("bot_").unwrap_or(bid.as_str());

    let bot_dir = match &pid {
        Some(proj_id) => {
            if let Some(proj) = state.db.projects().get_project(proj_id).await? {
                if let Some(repo) = proj.repo_path {
                    ProjectPaths::for_repo(repo).bot_workspace(slug)?.root
                } else {
                    ProjectPaths::for_cloud(&state.paths, proj_id)?
                        .bot_workspace(slug)?
                        .root
                }
            } else {
                ProjectPaths::for_cloud(&state.paths, proj_id)?
                    .bot_workspace(slug)?
                    .root
            }
        }
        None => state.paths.bot_dir(slug)?,
    };

    let mut normalized_manifest = manifest;
    if normalized_manifest.id.is_none() {
        normalized_manifest.id = Some(bid.clone());
    }

    let ws_paths = init_bot_workspace(&bot_dir, &normalized_manifest, &soul_md, &agents_md).await?;
    // Auto-trust `bot.toml` SHA-256 hash when saved via desktop UI (`SEC-S2`).
    let sha256 = ConfigTrustVerifier::trust_file(&state.db, &ws_paths.bot_toml(), "desktop_ui").await?;

    let now_ms = now_ms_i64();
    state
        .db
        .bots()
        .upsert_bot(&BotRecord {
            scope_project_id: pid.clone(),
            bot_id: bid.clone(),
            workspace_path: ws_paths.root.to_string_lossy().into_owned(),
            manifest: normalized_manifest.clone(),
            trust_status: StoredTrustStatus::Trusted,
            paused: false,
            updated_at_ms: now_ms,
        })
        .await?;

    state.scheduler.register_bot(
        pid.clone(),
        bid.clone(),
        normalized_manifest.clone(),
        Some(ws_paths.root.clone()),
    );
    state.world_hub.upsert_bot(WorldBot {
        id: bid.clone(),
        node_id: state.world_hub.local_node_id().clone(),
        project_id: pid,
        name: normalized_manifest.name,
        role: normalized_manifest.role,
        state: bs_proto::BotState::Idle,
        activity: bs_proto::ActivityKind::Idle,
        paused: false,
    });

    Ok(BotSaveResponse {
        bot_id: bid,
        sha256,
        workspace_path: ws_paths.root.to_string_lossy().into_owned(),
    })
}

pub async fn project_save_manifest_impl(
    state: &DesktopHostState,
    repo_path: Option<String>,
    manifest: ProjectManifest,
) -> Result<ProjectSaveResponse> {
    let project_paths = match &repo_path {
        Some(repo) if !repo.trim().is_empty() => ProjectPaths::for_repo(repo),
        _ => ProjectPaths::for_cloud(&state.paths, &manifest.project_id)?,
    };

    project_paths.init_project_workspace(&manifest).await?;
    let project_toml = project_paths.project_toml();
    // Auto-trust `project.toml` SHA-256 hash when saved via desktop UI (`SEC-S2`).
    let sha256 = ConfigTrustVerifier::trust_file(&state.db, &project_toml, "desktop_ui").await?;

    let now_ms = now_ms_i64();
    let anchor_path = project_paths.config_root().to_string_lossy().into_owned();
    state
        .db
        .projects()
        .upsert_project(&ProjectRecord {
            project_id: manifest.project_id.clone(),
            name: manifest.name.clone(),
            anchor_path: anchor_path.clone(),
            repo_path: repo_path.clone(),
            manifest: manifest.clone(),
            trust_status: StoredTrustStatus::Trusted,
            updated_at_ms: now_ms,
        })
        .await?;

    let repo_root_buf = repo_path.map(PathBuf::from);
    let worktrees_base_dir = Some(project_paths.worktrees_dir());
    state.scheduler.register_project(RegisteredProject {
        project_id: manifest.project_id.clone(),
        name: manifest.name.clone(),
        manifest: manifest.clone(),
        repo_root: repo_root_buf,
        worktrees_base_dir,
    });

    state.world_hub.upsert_project(WorldProject {
        id: manifest.project_id.clone(),
        name: manifest.name,
        node_id: state.world_hub.local_node_id().clone(),
        anchor_path: Some(anchor_path),
        pending_config_trust: false,
    });

    Ok(ProjectSaveResponse {
        project_id: manifest.project_id,
        sha256,
        project_toml_path: project_toml.to_string_lossy().into_owned(),
    })
}

pub async fn plugin_get_settings_impl(
    state: &DesktopHostState,
    plugin_id: String,
) -> Result<PluginSettingsView> {
    let pkg = state
        .overlay
        .resolve(&plugin_id)?
        .ok_or_else(|| DesktopError::NotFound(format!("package `{plugin_id}`")))?;
    let kv_rows = state.db.packages().list_plugin_kv(&plugin_id).await?;
    let mut values = BTreeMap::new();
    for (k, schema) in &pkg.manifest.settings {
        if let Some(default_val) = &schema.default {
            values.insert(k.clone(), default_val.clone());
        }
    }
    for row in kv_rows {
        values.insert(row.key, row.value);
    }
    Ok(PluginSettingsView {
        plugin_id,
        schema: pkg.manifest.settings,
        values,
    })
}

pub async fn plugin_save_settings_impl(
    state: &DesktopHostState,
    plugin_id: String,
    values: BTreeMap<String, serde_json::Value>,
) -> Result<()> {
    let now_ms = now_ms_i64();
    for (key, value) in values {
        state
            .db
            .packages()
            .upsert_plugin_kv(&PluginKvRecord {
                plugin_id: plugin_id.clone(),
                key,
                value,
                updated_at_ms: now_ms,
            })
            .await?;
    }
    Ok(())
}

pub fn skin_set_hit_regions_impl(
    state: &DesktopHostState,
    polygons: Vec<Vec<[f32; 2]>>,
) -> Result<()> {
    let mut guard = state
        .hit_test_state
        .write()
        .unwrap_or_else(|p| p.into_inner());
    guard.polygons = polygons;
    guard.last_ignored = None;
    Ok(())
}

pub fn skin_list_available_impl(state: &DesktopHostState) -> Result<Vec<SkinDescriptor>> {
    let active_id = state.active_skin_id();
    let pkgs = state.overlay.resolve_all()?;
    let out = pkgs
        .into_iter()
        .filter(|p| p.manifest.kind == ExtensionKind::Skin)
        .map(|p| {
            let polygon_hit_test = p
                .manifest
                .window
                .as_ref()
                .is_some_and(|w| w.polygon_hit_test);
            SkinDescriptor {
                active: p.id == active_id,
                name: p.manifest.name.unwrap_or_else(|| p.id.clone()),
                description: p.manifest.description,
                layer: layer_name(p.layer).to_owned(),
                id: p.id,
                polygon_hit_test,
            }
        })
        .collect();
    Ok(out)
}

pub fn skin_activate_impl(state: &DesktopHostState, skin_id: &str) -> Result<SkinDescriptor> {
    let pkg = state
        .overlay
        .resolve(skin_id)?
        .ok_or_else(|| DesktopError::NotFound(format!("skin `{skin_id}`")))?;
    if pkg.manifest.kind != ExtensionKind::Skin {
        return Err(DesktopError::InvalidArgument(format!(
            "package `{skin_id}` is not a skin"
        )));
    }

    state.set_active_skin_id(pkg.id.clone());
    let polygon_hit_test = pkg
        .manifest
        .window
        .as_ref()
        .is_some_and(|w| w.polygon_hit_test);

    {
        let mut guard = state
            .hit_test_state
            .write()
            .unwrap_or_else(|p| p.into_inner());
        guard.click_through_enabled = polygon_hit_test;
        guard.last_ignored = None;
        if !polygon_hit_test {
            guard.polygons.clear();
        }
    }

    Ok(SkinDescriptor {
        id: pkg.id,
        name: pkg.manifest.name.unwrap_or_else(|| skin_id.to_owned()),
        description: pkg.manifest.description,
        layer: layer_name(pkg.layer).to_owned(),
        active: true,
        polygon_hit_test,
    })
}

pub async fn package_list_all_impl(state: &DesktopHostState) -> Result<Vec<PackageInfoView>> {
    let pkgs = state.overlay.resolve_all()?;
    let mut out = Vec::with_capacity(pkgs.len());
    for pkg in pkgs {
        let upgrade_status = check_upgrade_status(&state.overlay, &pkg.id, &[])?;
        let has_snapshots = !state.db.packages().list_snapshots(&pkg.id).await?.is_empty();
        out.push(PackageInfoView {
            id: pkg.id,
            name: pkg.manifest.name,
            kind: pkg.manifest.kind,
            version: pkg.manifest.version.to_string(),
            layer: layer_name(pkg.layer).to_owned(),
            upgrade_status,
            has_snapshots,
        });
    }
    Ok(out)
}

pub fn package_import_zip_impl(
    state: &DesktopHostState,
    zip_path: &str,
) -> Result<ExtensionManifest> {
    let manifest = import_zip(&PathBuf::from(zip_path), &state.overlay.installed_dir)?;
    Ok(manifest)
}

pub async fn package_rollback_impl(
    state: &DesktopHostState,
    package_id: &str,
) -> Result<PackageRollbackView> {
    let snap = state.snapshots.rollback_latest(package_id).await?;
    Ok(PackageRollbackView {
        package_id: snap.package_id,
        snapshot_id: snap.snapshot_id,
        restored_at_ms: now_ms_i64(),
    })
}

pub fn package_graduate_override_impl(state: &DesktopHostState, package_id: &str) -> Result<()> {
    retire_local_override(&state.overlay, package_id)?;
    Ok(())
}

pub async fn package_submit_upstream_pr_impl(
    state: &DesktopHostState,
    input: UpstreamPrSubmitInput,
) -> Result<UpstreamPrSubmitOutput> {
    let local_pkg = state
        .overlay
        .resolve_in_layer(PackageLayer::Local, &input.package_id)?
        .ok_or_else(|| {
            DesktopError::NotFound(format!(
                "local override for package `{}` not found",
                input.package_id
            ))
        })?;

    let sanitizer = {
        let scrubber_guard = state
            .scrubber
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .clone();
        DiffSanitizer::new(scrubber_guard)?
    };

    let rel_files = collect_relative_files(&local_pkg.path)?;
    let mut sanitized_files = Vec::with_capacity(rel_files.len());
    let mut all_redactions = Vec::new();

    for (rel, full_path) in rel_files {
        let Ok(raw_text) = fs::read_to_string(&full_path) else {
            continue;
        };
        let (clean_text, findings) = sanitizer.sanitize(&raw_text);
        all_redactions.extend(findings);
        sanitized_files.push((rel, clean_text));
    }

    let (clean_title, title_findings) = sanitizer.sanitize(&input.title);
    let (clean_body, body_findings) = sanitizer.sanitize(&input.body);
    all_redactions.extend(title_findings);
    all_redactions.extend(body_findings);

    let sanitized_request = UpstreamPrRequest {
        upstream_owner: input.upstream_owner,
        upstream_repo: input.upstream_repo,
        base_branch: input.base_branch,
        branch_name: input.branch_name,
        title: clean_title,
        body: clean_body,
        files: sanitized_files,
    };

    let pr_result = if !input.dry_run {
        if let Some(token) = input.github_access_token.filter(|t| !t.trim().is_empty()) {
            let client = GitHubPrClient::new()?;
            Some(client.submit_pr_over_https(&token, &sanitized_request).await?)
        } else {
            None
        }
    } else {
        None
    };

    let _ = compute_dir_tree_hash(&local_pkg.path);

    Ok(UpstreamPrSubmitOutput {
        sanitized_request,
        redactions: all_redactions,
        pr_result,
    })
}

pub async fn approval_list_pending_impl(
    state: &DesktopHostState,
    caller_window_label: &str,
) -> Result<Vec<ApprovalQueueItem>> {
    ensure_trusted_approval_caller(caller_window_label)?;
    let records = state
        .db
        .packages()
        .list_change_requests(Some(ChangeRequestStatus::Pending))
        .await?;
    Ok(records.iter().map(build_approval_queue_item).collect())
}

pub async fn approval_resolve_impl(
    state: &DesktopHostState,
    caller_window_label: &str,
    req_id: String,
    approved: bool,
    note: Option<String>,
) -> Result<ApprovalResolution> {
    ensure_trusted_approval_caller(caller_window_label)?;
    let parsed_id = req_id.parse::<ChangeReqId>()?;

    if approved {
        if let Some(rec) = state.db.packages().get_change_request(&parsed_id).await? {
            let delta: PermissionDelta =
                serde_json::from_value(rec.permission_delta).unwrap_or_default();
            if requires_biometric_confirmation(&delta, &rec.rationale) {
                let reason = format!(
                    "Approve Bot Swarm permission change for {}",
                    rec.target_package_id
                );
                match state.biometric_verifier.verify_approval(&reason)? {
                    BiometricOutcome::Authenticated => {}
                    BiometricOutcome::Unavailable(msg) => {
                        let _ = state
                            .db
                            .audit()
                            .insert_audit_log(&NewAuditLog {
                                timestamp_ms: now_ms_i64(),
                                actor: caller_window_label.to_owned(),
                                action_kind: "approval.biometric_unavailable".to_owned(),
                                target: rec.target_package_id,
                                decision: "fallback_core_window".to_owned(),
                                details: serde_json::json!({ "reason": msg }),
                            })
                            .await;
                    }
                    BiometricOutcome::Failed(reason_msg) => {
                        return Err(DesktopError::BiometricRejected(reason_msg));
                    }
                }
            }
        }
    }

    let decision = if approved {
        UserApprovalDecision::Approve { note }
    } else {
        UserApprovalDecision::Reject { note }
    };

    let resolution = state
        .approval_gate
        .resolve_change_request(&parsed_id, decision, caller_window_label)
        .await?;
    Ok(resolution)
}

fn layer_name(layer: PackageLayer) -> &'static str {
    match layer {
        PackageLayer::Local => "local",
        PackageLayer::Installed => "installed",
        PackageLayer::Bundled => "bundled",
    }
}

// ============================================================================
// Tauri v2 #[tauri::command] wrappers (25 commands)
// ============================================================================

#[tauri::command]
pub async fn world_get_snapshot(state: State<'_, DesktopHostState>) -> Result<WorldSnapshot> {
    Ok(world_get_snapshot_impl(state.inner()))
}

/// Accepts the message as `message` or `body` (the Skin SDK sends `body`) with snake_case
/// argument names, and returns as soon as the turn is enqueued.
#[tauri::command(rename_all = "snake_case")]
pub async fn chat_send_message(
    state: State<'_, DesktopHostState>,
    bot_id: Option<String>,
    project_id: Option<String>,
    session_id: Option<String>,
    message: Option<String>,
    body: Option<String>,
) -> Result<ChatSendResponse> {
    let text = message.or(body).unwrap_or_default();
    chat_send_message_impl(state.inner(), bot_id, project_id, session_id, text).await
}

#[tauri::command]
pub async fn group_chat_post(
    state: State<'_, DesktopHostState>,
    channel_id: String,
    project_id: Option<String>,
    sender_id: Option<String>,
    body: String,
    reply_to_msg_id: Option<String>,
) -> Result<GroupChatPostResponse> {
    group_chat_post_impl(
        state.inner(),
        channel_id,
        project_id,
        sender_id,
        body,
        reply_to_msg_id,
    )
    .await
}

#[tauri::command]
pub async fn session_spawn_task(
    state: State<'_, DesktopHostState>,
    origin_session_id: String,
    title: String,
    distilled_brief: String,
    context_refs: Vec<String>,
    isolate_worktree: bool,
    workflow_id: Option<String>,
) -> Result<SessionId> {
    session_spawn_task_impl(
        state.inner(),
        origin_session_id,
        title,
        distilled_brief,
        context_refs,
        isolate_worktree,
        workflow_id,
    )
    .await
}

#[tauri::command]
pub async fn session_steer(
    state: State<'_, DesktopHostState>,
    session_id: String,
    instruction: String,
) -> Result<()> {
    session_steer_impl(state.inner(), session_id, instruction).await
}

#[tauri::command]
pub async fn session_cancel(
    state: State<'_, DesktopHostState>,
    session_id: String,
) -> Result<()> {
    session_cancel_impl(state.inner(), session_id).await
}

#[tauri::command]
pub async fn worktree_get_diff(
    state: State<'_, DesktopHostState>,
    session_id: String,
) -> Result<WorktreeSummary> {
    worktree_get_diff_impl(state.inner(), session_id).await
}

#[tauri::command]
pub async fn worktree_merge(
    state: State<'_, DesktopHostState>,
    session_id: String,
    cleanup: Option<bool>,
) -> Result<MergeOutcome> {
    worktree_merge_impl(state.inner(), session_id, cleanup).await
}

#[tauri::command]
pub async fn catalog_list(state: State<'_, DesktopHostState>) -> Result<Vec<CatalogWithItems>> {
    catalog_list_impl(state.inner()).await
}

#[tauri::command]
pub async fn catalog_launch(
    state: State<'_, DesktopHostState>,
    catalog_id: String,
    item_id: String,
    project_id: Option<String>,
    bot_id: Option<String>,
    params: Option<serde_json::Value>,
) -> Result<SessionId> {
    catalog_launch_impl(state.inner(), catalog_id, item_id, project_id, bot_id, params).await
}

#[tauri::command]
pub async fn bot_read_workspace(
    state: State<'_, DesktopHostState>,
    bot_id: String,
    project_id: Option<String>,
) -> Result<BotWorkspaceView> {
    bot_read_workspace_impl(state.inner(), bot_id, project_id).await
}

#[tauri::command]
pub async fn bot_save_workspace(
    state: State<'_, DesktopHostState>,
    bot_id: String,
    project_id: Option<String>,
    manifest: BotManifest,
    soul_md: String,
    agents_md: String,
) -> Result<BotSaveResponse> {
    bot_save_workspace_impl(
        state.inner(),
        bot_id,
        project_id,
        manifest,
        soul_md,
        agents_md,
    )
    .await
}

#[tauri::command]
pub async fn project_save_manifest(
    state: State<'_, DesktopHostState>,
    repo_path: Option<String>,
    manifest: ProjectManifest,
) -> Result<ProjectSaveResponse> {
    project_save_manifest_impl(state.inner(), repo_path, manifest).await
}

#[tauri::command]
pub async fn plugin_get_settings(
    state: State<'_, DesktopHostState>,
    plugin_id: String,
) -> Result<PluginSettingsView> {
    plugin_get_settings_impl(state.inner(), plugin_id).await
}

#[tauri::command]
pub async fn plugin_save_settings(
    state: State<'_, DesktopHostState>,
    plugin_id: String,
    values: BTreeMap<String, serde_json::Value>,
) -> Result<()> {
    plugin_save_settings_impl(state.inner(), plugin_id, values).await
}

#[tauri::command]
pub async fn skin_set_hit_regions(
    state: State<'_, DesktopHostState>,
    polygons: Vec<Vec<[f32; 2]>>,
) -> Result<()> {
    skin_set_hit_regions_impl(state.inner(), polygons)
}

#[tauri::command]
pub async fn skin_list_available(state: State<'_, DesktopHostState>) -> Result<Vec<SkinDescriptor>> {
    skin_list_available_impl(state.inner())
}

#[tauri::command]
pub async fn skin_activate(
    app: AppHandle,
    state: State<'_, DesktopHostState>,
    skin_id: String,
) -> Result<SkinDescriptor> {
    let desc = skin_activate_impl(state.inner(), &skin_id)?;
    let manifest = state.resolve_skin_manifest(&skin_id)?;
    let saved_pos = state
        .window_positions
        .read()
        .unwrap_or_else(|p| p.into_inner())
        .get(&skin_id)
        .copied();
    open_or_recreate_main_skin_window(&app, manifest.as_ref(), &state.hit_test_state, saved_pos)?;
    Ok(desc)
}

#[tauri::command]
pub async fn package_list_all(state: State<'_, DesktopHostState>) -> Result<Vec<PackageInfoView>> {
    package_list_all_impl(state.inner()).await
}

#[tauri::command]
pub async fn package_import_zip(
    state: State<'_, DesktopHostState>,
    zip_path: String,
) -> Result<ExtensionManifest> {
    package_import_zip_impl(state.inner(), &zip_path)
}

#[tauri::command]
pub async fn package_rollback(
    app: AppHandle,
    state: State<'_, DesktopHostState>,
    package_id: String,
) -> Result<PackageRollbackView> {
    let res = package_rollback_impl(state.inner(), &package_id).await?;
    if state.active_skin_id() == package_id {
        let manifest = state.resolve_skin_manifest(&package_id)?;
        let _ = open_or_recreate_main_skin_window(
            &app,
            manifest.as_ref(),
            &state.hit_test_state,
            None,
        );
    }
    Ok(res)
}

#[tauri::command]
pub async fn package_graduate_override(
    state: State<'_, DesktopHostState>,
    package_id: String,
) -> Result<()> {
    package_graduate_override_impl(state.inner(), &package_id)
}

#[tauri::command]
pub async fn package_submit_upstream_pr(
    state: State<'_, DesktopHostState>,
    input: UpstreamPrSubmitInput,
) -> Result<UpstreamPrSubmitOutput> {
    package_submit_upstream_pr_impl(state.inner(), input).await
}

#[tauri::command]
pub async fn approval_list_pending(
    window: WebviewWindow,
    state: State<'_, DesktopHostState>,
) -> Result<Vec<ApprovalQueueItem>> {
    approval_list_pending_impl(state.inner(), window.label()).await
}

#[tauri::command]
pub async fn approval_resolve(
    window: WebviewWindow,
    state: State<'_, DesktopHostState>,
    req_id: String,
    approved: bool,
    note: Option<String>,
) -> Result<ApprovalResolution> {
    approval_resolve_impl(state.inner(), window.label(), req_id, approved, note).await
}
