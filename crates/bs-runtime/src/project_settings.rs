//! The unprotected `project.settings.toml` of a Project: its name, icon and Bots.
//!
//! Unlike `project.toml` (`project_id`, `[[context]]`), this file is not hash-pinned: a change
//! applies at once, without approval, whether the app or a Bot of the Project made it. What
//! it can do is bounded: every Bot it lists must be a Bot of this node that may join the
//! Project, and a Project whose `project.toml` waits for approval still runs no session.
//!
//! The app saves it with [`save_project_settings`]. An edit on disk reaches
//! [`apply_project_settings`] through the config watcher; a file that does not parse or does
//! not pass the checks is ignored, and the last good settings stay.

use bs_core::{SessionScheduler, WorldHub};
use bs_proto::{ProjectId, ProjectSettings, WorldProject};
use bs_storage::{
    write_project_settings_file, ProjectRecord, StorageDb, StorageError, StoredTrustStatus,
};
use std::path::{Path, PathBuf};

/// Why a Project's settings were not saved or applied.
#[derive(Debug, thiserror::Error)]
pub enum ProjectSettingsError {
    /// The settings do not pass the checks (name, icon, an unknown Bot).
    #[error("{0}")]
    Invalid(String),
    /// There is no such Project.
    #[error("project `{0}` not found")]
    NotFound(ProjectId),
    /// Storage or file error.
    #[error(transparent)]
    Storage(#[from] StorageError),
}

/// Path of a Project's `project.settings.toml`.
pub fn project_settings_path(project: &ProjectRecord) -> PathBuf {
    Path::new(&project.anchor_path).join(bs_proto::PROJECT_SETTINGS_TOML)
}

/// Normalizes `settings` ([`ProjectSettings::normalized`]) and checks that every Bot it lists
/// is a global Bot of this node or a Bot of this Project (a Bot of another Project joins no
/// other Project).
pub async fn validate_project_settings(
    db: &StorageDb,
    project_id: &ProjectId,
    settings: ProjectSettings,
) -> Result<ProjectSettings, ProjectSettingsError> {
    let settings = settings
        .normalized()
        .map_err(ProjectSettingsError::Invalid)?;
    let bots = db.bots();
    for bot in &settings.bots {
        let known = bots.get_bot(None, bot).await?.is_some()
            || bots.get_bot(Some(project_id), bot).await?.is_some();
        if !known {
            return Err(ProjectSettingsError::Invalid(format!(
                "Bot `{bot}` is not a global Bot of this node or a Bot of project \
                 `{project_id}`"
            )));
        }
    }
    Ok(settings)
}

/// Checks `settings`, writes them to the Project's `project.settings.toml` and applies them
/// ([`apply_project_settings`]). Never changes the trust of `project.toml`.
pub async fn save_project_settings(
    db: &StorageDb,
    world_hub: &WorldHub,
    scheduler: &SessionScheduler,
    project_id: &ProjectId,
    settings: ProjectSettings,
) -> Result<ProjectRecord, ProjectSettingsError> {
    let record = db
        .projects()
        .get_project(project_id)
        .await?
        .ok_or_else(|| ProjectSettingsError::NotFound(project_id.clone()))?;
    let settings = validate_project_settings(db, project_id, settings).await?;
    write_project_settings_file(&project_settings_path(&record), &settings).await?;
    apply_project_settings(db, world_hub, scheduler, project_id, &settings).await
}

/// Stores checked `settings` of a Project and tells the scheduler (the Bots that may work in
/// it) and the World Graph. The context and the trust status stay as they are.
pub async fn apply_project_settings(
    db: &StorageDb,
    world_hub: &WorldHub,
    scheduler: &SessionScheduler,
    project_id: &ProjectId,
    settings: &ProjectSettings,
) -> Result<ProjectRecord, ProjectSettingsError> {
    let record = db
        .projects()
        .update_settings(project_id, settings, chrono::Utc::now().timestamp_millis())
        .await?
        .ok_or_else(|| ProjectSettingsError::NotFound(project_id.clone()))?;
    // A Project that waits for approval is not registered; it is registered with these
    // settings once its `project.toml` is trusted.
    scheduler.update_project_settings(project_id, settings);
    world_hub.upsert_project(world_project(world_hub, &record));
    Ok(record)
}

/// The World Graph view of a stored Project.
pub(crate) fn world_project(world_hub: &WorldHub, project: &ProjectRecord) -> WorldProject {
    WorldProject {
        id: project.project_id.clone(),
        name: project.name.clone(),
        node_id: world_hub.local_node_id().clone(),
        anchor_path: Some(project.anchor_path.clone()),
        pending_config_trust: project.trust_status != StoredTrustStatus::Trusted,
        icon: project.manifest.icon.clone(),
    }
}
