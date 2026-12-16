//! Bots that Core creates on its own authority: Bots made by other Bots (`bot.create`) and the
//! default coordinator, Crewmate (`FR-U2`).
//!
//! Core writes the workspace, pins the `bot.toml` it wrote (no approval: Core checked that the
//! new Bot has no more than its creator, or it is Core's own default), registers the Bot, and
//! attaches it to its Projects through `project.settings.toml`.

use crate::project_settings::{save_project_settings, ProjectSettingsError};
use bs_core::{
    child_projects, crewmate_manifest, derive_child_manifest, unique_bot_id, NewBotRequest,
    SessionScheduler, WorldHub, CREWMATE_AGENTS_MD, CREWMATE_BOT_ID, CREWMATE_SOUL_MD,
    MAX_BOTS_FOR_BOT_CREATE,
};
use bs_proto::{ActivityKind, BotId, BotManifest, BotState, ProjectId, WorldBot};
use bs_storage::{
    init_bot_workspace, AppPaths, BotRecord, ConfigTrustVerifier, NewAuditLog, StorageDb,
    StorageError, StoredTrustStatus,
};
use std::path::{Path, PathBuf};

/// One `bot.create` at a time: the free Bot ID and the Projects' `bots` lists are read, then
/// written.
static CREATE_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// Why a Bot was not created.
#[derive(Debug, thiserror::Error)]
pub enum BotCreateError {
    /// The request asks for more than the creator has, or is not valid.
    #[error("{0}")]
    Refused(String),
    #[error(transparent)]
    Settings(#[from] ProjectSettingsError),
    #[error(transparent)]
    Storage(#[from] StorageError),
}

/// What `bot.create` asks for.
#[derive(Debug, Clone, Default)]
pub struct CreateBotRequest {
    pub bot: NewBotRequest,
    pub soul_md: Option<String>,
    pub agents_md: Option<String>,
    pub project_ids: Vec<ProjectId>,
}

/// The Bot `bot.create` made.
#[derive(Debug, Clone)]
pub struct CreatedBot {
    pub bot_id: BotId,
    pub manifest: BotManifest,
    pub workspace_path: PathBuf,
    pub project_ids: Vec<ProjectId>,
}

/// The Core services a new Bot is registered with.
#[derive(Clone, Copy)]
pub struct BotHost<'a> {
    pub db: &'a StorageDb,
    pub scheduler: &'a SessionScheduler,
    pub world_hub: &'a WorldHub,
    pub paths: &'a AppPaths,
}

/// The trusted Projects `bot` works in: those whose `project.settings.toml` lists it, and its own
/// Project for a Project-scoped Bot.
pub async fn bot_project_ids(
    db: &StorageDb,
    bot: &BotRecord,
) -> Result<Vec<ProjectId>, StorageError> {
    let mut out: Vec<ProjectId> = bot.scope_project_id.iter().cloned().collect();
    for project in db.projects().list_projects().await? {
        if project.trust_status == StoredTrustStatus::Trusted
            && project.manifest.has_bot(&bot.bot_id)
            && !out.contains(&project.project_id)
        {
            out.push(project.project_id);
        }
    }
    Ok(out)
}

/// `bot.create`: makes a global Bot for `creator` (a trusted Bot), with at most the creator's
/// privileges, attached to Projects the creator works in. `current_project` is the Project of
/// the creator's session.
pub async fn create_bot_for(
    host: BotHost<'_>,
    creator: &BotRecord,
    current_project: Option<&ProjectId>,
    request: CreateBotRequest,
) -> Result<CreatedBot, BotCreateError> {
    if creator.trust_status != StoredTrustStatus::Trusted {
        return Err(BotCreateError::Refused(
            "your bot.toml waits for the user's approval".to_owned(),
        ));
    }
    let manifest =
        derive_child_manifest(&creator.manifest, &request.bot).map_err(BotCreateError::Refused)?;
    let creator_projects = bot_project_ids(host.db, creator).await?;
    let project_ids = child_projects(&creator_projects, current_project, &request.project_ids)
        .map_err(BotCreateError::Refused)?;

    let _guard = CREATE_LOCK.lock().await;
    let existing = host.db.bots().list_all_bots().await?;
    if existing.len() >= MAX_BOTS_FOR_BOT_CREATE {
        return Err(BotCreateError::Refused(format!(
            "this node has {} Bots, the most that Bots may create; ask the user to remove some \
             or to add the Bot in the app",
            existing.len()
        )));
    }
    let bots_dir = host.paths.bots_dir();
    let bot_id = unique_bot_id(&manifest.name, |id| {
        existing.iter().any(|b| &b.bot_id == id) || bots_dir.join(slug_of(id)).exists()
    });
    let manifest = BotManifest {
        id: Some(bot_id.clone()),
        ..manifest
    };
    let soul_md = request
        .soul_md
        .unwrap_or_else(|| format!("# {}\n", manifest.name));
    let agents_md = request.agents_md.unwrap_or_default();
    let actor = format!("bot:{}", creator.bot_id);
    let record = install_bot(
        host,
        &bots_dir.join(slug_of(&bot_id)),
        &bot_id,
        &manifest,
        &soul_md,
        &agents_md,
        &actor,
    )
    .await?;
    for project in &project_ids {
        attach_bot(host, project, &bot_id).await?;
    }
    audit(
        host.db,
        &actor,
        "bot.create",
        bot_id.as_str(),
        serde_json::json!({
            "name": manifest.name,
            "harness": manifest.harness,
            "projects": project_ids,
            "allowed_secrets": manifest.allowed_secrets,
            "max_concurrent_sessions": manifest.max_concurrent_sessions,
        }),
    )
    .await;
    Ok(CreatedBot {
        bot_id,
        manifest,
        workspace_path: PathBuf::from(record.workspace_path),
        project_ids,
    })
}

/// Creates Crewmate, the default coordinator, with `harness` when no Bot of this node is a
/// coordinator, and attaches it to `project`. Returns its ID when it was created.
pub async fn ensure_coordinator(
    host: BotHost<'_>,
    harness: &str,
    project: Option<&ProjectId>,
) -> Result<Option<BotId>, BotCreateError> {
    let _guard = CREATE_LOCK.lock().await;
    let bots = host.db.bots().list_all_bots().await?;
    if bots.iter().any(|b| b.manifest.coordinator) {
        return Ok(None);
    }
    let bot_id = BotId::new(CREWMATE_BOT_ID);
    if bots.iter().any(|b| b.bot_id == bot_id) {
        // The user turned Crewmate's coordinator role off: that is their choice.
        return Ok(None);
    }
    install_bot(
        host,
        &host.paths.bots_dir().join(slug_of(&bot_id)),
        &bot_id,
        &crewmate_manifest(harness),
        CREWMATE_SOUL_MD,
        CREWMATE_AGENTS_MD,
        "core",
    )
    .await?;
    if let Some(project) = project {
        attach_bot(host, project, &bot_id).await?;
    }
    audit(
        host.db,
        "core",
        "bot.create",
        bot_id.as_str(),
        serde_json::json!({ "name": "Crewmate", "harness": harness, "coordinator": true }),
    )
    .await;
    Ok(Some(bot_id))
}

/// Writes a global Bot's workspace, pins its `bot.toml` for `actor`, stores it as trusted, and
/// registers it with the scheduler and the World Graph.
async fn install_bot(
    host: BotHost<'_>,
    bot_dir: &Path,
    bot_id: &BotId,
    manifest: &BotManifest,
    soul_md: &str,
    agents_md: &str,
    actor: &str,
) -> Result<BotRecord, BotCreateError> {
    let paths = init_bot_workspace(bot_dir, manifest, soul_md, agents_md).await?;
    ConfigTrustVerifier::trust_file(host.db, &paths.bot_toml(), actor).await?;
    let record = BotRecord {
        scope_project_id: None,
        bot_id: bot_id.clone(),
        workspace_path: paths.root.to_string_lossy().into_owned(),
        manifest: manifest.clone(),
        trust_status: StoredTrustStatus::Trusted,
        paused: false,
        updated_at_ms: chrono::Utc::now().timestamp_millis(),
    };
    host.db.bots().upsert_bot(&record).await?;
    host.scheduler.register_bot(
        None,
        bot_id.clone(),
        manifest.clone(),
        Some(paths.root.clone()),
    );
    host.world_hub.upsert_bot(WorldBot {
        id: bot_id.clone(),
        node_id: host.world_hub.local_node_id().clone(),
        project_id: None,
        name: manifest.name.clone(),
        role: manifest.role.clone(),
        state: BotState::Idle,
        activity: ActivityKind::Idle,
        paused: false,
        project_ids: Vec::new(),
        coordinator: manifest.coordinator,
    });
    Ok(record)
}

/// Adds `bot_id` to the `bots` of `project` (`project.settings.toml`, applied at once).
async fn attach_bot(
    host: BotHost<'_>,
    project: &ProjectId,
    bot_id: &BotId,
) -> Result<(), BotCreateError> {
    let record = host
        .db
        .projects()
        .get_project(project)
        .await?
        .ok_or_else(|| ProjectSettingsError::NotFound(project.clone()))?;
    let mut settings = record.manifest.settings();
    if settings.bots.contains(bot_id) {
        return Ok(());
    }
    settings.bots.push(bot_id.clone());
    save_project_settings(host.db, host.world_hub, host.scheduler, project, settings).await?;
    Ok(())
}

/// The workspace folder name of a global Bot: its ID without `bot_`.
fn slug_of(bot_id: &BotId) -> &str {
    bot_id
        .as_str()
        .strip_prefix("bot_")
        .unwrap_or(bot_id.as_str())
}

async fn audit(db: &StorageDb, actor: &str, kind: &str, target: &str, details: serde_json::Value) {
    let entry = NewAuditLog {
        timestamp_ms: chrono::Utc::now().timestamp_millis(),
        actor: actor.to_owned(),
        action_kind: kind.to_owned(),
        target: target.to_owned(),
        decision: "allow".to_owned(),
        details,
    };
    if let Err(err) = db.audit().insert_audit_log(&entry).await {
        tracing::warn!(error = %err, kind, "failed to write audit log");
    }
}
