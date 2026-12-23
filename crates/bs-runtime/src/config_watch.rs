//! Keeps the trust status of Bots and Projects in step with their pinned config files on disk
//! (`SEC-S2`, `T1.5`).
//!
//! `bot.toml` and `project.toml` are hash-pinned in `trusted_config_hashes`. When one of them
//! changes outside Bot Swarm (an editor, `git pull`, a script), [`ConfigTrustMonitor`] sees the
//! debounced [`ConfigWatcher`] event, checks the file again with
//! [`ConfigTrustVerifier::verify_file`], and, if it is no longer trusted:
//! - sets the stored trust status to `PendingConfigTrust`,
//! - removes the Bot or Project from the [`SessionScheduler`],
//! - writes a `config_trust.pending` audit row,
//! - sends the usual World Graph upsert (Bot state `PendingConfigTrust`, Project
//!   `pending_config_trust`), so the approval panel lists it.
//!
//! If the file goes back to the trusted hash, the Bot or Project is trusted and registered again.
//!
//! `SOUL.md` and `AGENTS.md` are not pinned: Bots may edit their own workspaces. Events for them
//! never change trust.
//!
//! `project.settings.toml` (a Project's name, icon and Bots) is not pinned either: a valid
//! change applies at once ([`crate::project_settings`]); an invalid one is ignored with an
//! audit row, and the last good settings stay.
//!
//! A missing or unreadable config file does not change the stored status (the approval panel
//! can only show a file it can read), but the executor still refuses to run the Bot
//! ([`check_config_file`] is not `Trusted`).

use crate::project_settings::{
    apply_project_settings, project_settings_path, validate_project_settings, world_project,
};
use bs_core::{BoxFuture, RegisteredProject, SessionScheduler, WorldHub};
use bs_proto::{
    ActivityKind, BotId, BotManifest, BotState, ProjectConfig, ProjectId, ProjectManifest,
    WorldBot, WorldDelta, WorldEntity,
};
use bs_storage::{
    read_project_settings_file, BotRecord, ConfigChangedEvent, ConfigFileKind, ConfigTrustVerifier,
    ConfigWatcher, NewAuditLog, ProjectRecord, StorageDb, StorageError, StoredTrustStatus,
    TrustStatus,
};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use tokio::sync::{broadcast, mpsc};
use tokio::task::JoinHandle;
use tracing::{debug, info, warn};

/// Audit actor for trust changes made because a config file changed on disk.
pub const CONFIG_WATCH_ACTOR: &str = "core:config_watch";

/// How many times one reconcile re-checks the file after it changed the stored status (the
/// file can change again, or a trusted save can pin it, while the status is written).
const MAX_RECONCILE_ROUNDS: usize = 3;

/// Trust of one pinned config file, read from disk now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConfigFileTrust {
    /// The file matches its pinned hash.
    Trusted { sha256: String },
    /// The file was never approved.
    New { sha256: String },
    /// The file changed after it was approved.
    Modified {
        prev_sha256: String,
        new_sha256: String,
    },
    /// The file does not exist.
    Missing,
    /// The file could not be read or checked.
    Unreadable { error: String },
}

impl ConfigFileTrust {
    /// `true` only when the file matches its pinned hash.
    pub fn is_trusted(&self) -> bool {
        matches!(self, Self::Trusted { .. })
    }

    /// `true` when the file can be shown for review (it exists and was read).
    fn is_reviewable(&self) -> bool {
        matches!(
            self,
            Self::Trusted { .. } | Self::New { .. } | Self::Modified { .. }
        )
    }

    /// Short reason for user-visible messages, for example `changed on disk`.
    pub fn describe(&self) -> String {
        match self {
            Self::Trusted { .. } => "is approved".to_owned(),
            Self::New { .. } => "was never approved".to_owned(),
            Self::Modified { .. } => "changed on disk after it was approved".to_owned(),
            Self::Missing => "is missing".to_owned(),
            Self::Unreadable { error } => format!("could not be checked: {error}"),
        }
    }

    fn audit_details(&self) -> serde_json::Value {
        match self {
            Self::Trusted { sha256 } => serde_json::json!({ "sha256": sha256 }),
            Self::New { sha256 } => serde_json::json!({ "sha256": sha256, "reason": "new" }),
            Self::Modified {
                prev_sha256,
                new_sha256,
            } => serde_json::json!({
                "sha256": new_sha256,
                "prev_sha256": prev_sha256,
                "reason": "changed_on_disk",
            }),
            Self::Missing => serde_json::json!({ "reason": "missing" }),
            Self::Unreadable { error } => {
                serde_json::json!({ "reason": "unreadable", "error": error })
            }
        }
    }
}

/// A `bot.toml` or `project.toml` that waits for the user's trust.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UntrustedConfigFile {
    pub path: PathBuf,
    /// `bot.toml` or `project.toml`.
    pub kind: &'static str,
    /// Hash of the file on disk now (what the user would trust).
    pub sha256: String,
}

/// Every Bot and Project config that is not trusted and can be reviewed (it exists and can be
/// read). A missing file is left out: there is nothing to approve.
pub async fn list_untrusted_config_files(
    db: &StorageDb,
) -> bs_storage::Result<Vec<UntrustedConfigFile>> {
    let mut files = Vec::new();
    let mut candidates: Vec<(PathBuf, &'static str)> = Vec::new();
    for bot in db.bots().list_all_bots().await? {
        if bot.trust_status != StoredTrustStatus::Trusted {
            candidates.push((bot_toml_path(&bot), "bot.toml"));
        }
    }
    for project in db.projects().list_projects().await? {
        if project.trust_status != StoredTrustStatus::Trusted {
            candidates.push((project_toml_path(&project), "project.toml"));
        }
    }
    for (path, kind) in candidates {
        let sha256 = match check_config_file(db, &path).await {
            ConfigFileTrust::New { sha256 } => sha256,
            ConfigFileTrust::Modified { new_sha256, .. } => new_sha256,
            // Trusted on disk again (the monitor restores it shortly), missing, or unreadable.
            _ => continue,
        };
        files.push(UntrustedConfigFile { path, kind, sha256 });
    }
    Ok(files)
}

/// Checks `path` against `trusted_config_hashes` with [`ConfigTrustVerifier::verify_file`].
pub async fn check_config_file(db: &StorageDb, path: &Path) -> ConfigFileTrust {
    match ConfigTrustVerifier::verify_file(db, path).await {
        Ok(TrustStatus::Trusted { sha256 }) => ConfigFileTrust::Trusted { sha256 },
        Ok(TrustStatus::UntrustedNew { sha256 }) => ConfigFileTrust::New { sha256 },
        Ok(TrustStatus::UntrustedModified {
            prev_sha256,
            new_sha256,
        }) => ConfigFileTrust::Modified {
            prev_sha256,
            new_sha256,
        },
        Err(StorageError::Io(err)) if err.kind() == std::io::ErrorKind::NotFound => {
            ConfigFileTrust::Missing
        }
        Err(err) => ConfigFileTrust::Unreadable {
            error: err.to_string(),
        },
    }
}

/// Path of a Bot's pinned `bot.toml`.
pub fn bot_toml_path(bot: &BotRecord) -> PathBuf {
    Path::new(&bot.workspace_path).join("bot.toml")
}

/// Path of a Project's pinned `project.toml`.
pub fn project_toml_path(project: &ProjectRecord) -> PathBuf {
    Path::new(&project.anchor_path).join("project.toml")
}

/// What one reconcile did to a Bot or Project.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConfigTrustChange {
    /// The stored status already matched the file.
    Unchanged,
    /// The file is no longer trusted: the Bot or Project now waits for approval.
    MarkedPending,
    /// The file is back at its trusted hash: the Bot or Project runs again.
    Restored,
    /// A changed `project.settings.toml` was applied (no trust involved).
    SettingsApplied,
}

/// Builds the scheduler registration of a trusted Project (the apps keep task worktrees in
/// different places).
pub type ProjectRegistrar =
    Arc<dyn Fn(ProjectRecord) -> BoxFuture<'static, RegisteredProject> + Send + Sync>;

fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

async fn audit(
    db: &StorageDb,
    action_kind: &str,
    target: &Path,
    decision: &str,
    details: serde_json::Value,
) {
    let entry = NewAuditLog {
        timestamp_ms: now_ms(),
        actor: CONFIG_WATCH_ACTOR.to_owned(),
        action_kind: action_kind.to_owned(),
        target: target.to_string_lossy().into_owned(),
        decision: decision.to_owned(),
        details,
    };
    if let Err(err) = db.audit().insert_audit_log(&entry).await {
        warn!(error = %err, action_kind, "failed to write config trust audit row");
    }
}

fn world_bot(
    world_hub: &WorldHub,
    bot: &BotRecord,
    manifest: &BotManifest,
    state: BotState,
) -> WorldBot {
    let existing = world_hub.bot(bot.scope_project_id.as_ref(), &bot.bot_id);
    match existing {
        Some(mut b) => {
            b.name = manifest.name.clone();
            b.role = manifest.role.clone();
            b.coordinator = manifest.coordinator;
            b.state = state;
            b.paused = bot.paused;
            b
        }
        None => WorldBot {
            id: bot.bot_id.clone(),
            node_id: world_hub.local_node_id().clone(),
            project_id: bot.scope_project_id.clone(),
            name: manifest.name.clone(),
            role: manifest.role.clone(),
            state,
            activity: ActivityKind::Idle,
            paused: bot.paused,
            project_ids: Vec::new(),
            coordinator: manifest.coordinator,
        },
    }
}

/// Moves a Bot to `PendingConfigTrust` because its `bot.toml` on disk is `trust`: stores the
/// status, removes the Bot from `scheduler`, writes an audit row, and tells the UI.
pub async fn mark_bot_pending(
    db: &StorageDb,
    world_hub: &WorldHub,
    scheduler: Option<&SessionScheduler>,
    bot: &BotRecord,
    trust: &ConfigFileTrust,
) -> bs_storage::Result<()> {
    db.bots()
        .update_trust_status(
            bot.scope_project_id.as_ref(),
            &bot.bot_id,
            StoredTrustStatus::PendingConfigTrust,
            now_ms(),
        )
        .await?;
    if let Some(scheduler) = scheduler {
        scheduler.unregister_bot(bot.scope_project_id.as_ref(), &bot.bot_id);
    }
    let path = bot_toml_path(bot);
    let mut details = trust.audit_details();
    details["bot_id"] = serde_json::json!(bot.bot_id.as_str());
    details["project_id"] = serde_json::json!(bot.scope_project_id.as_ref().map(ProjectId::as_str));
    audit(db, "config_trust.pending", &path, "pending", details).await;
    world_hub.upsert_bot(world_bot(
        world_hub,
        bot,
        &bot.manifest,
        BotState::PendingConfigTrust,
    ));
    info!(bot_id = %bot.bot_id, path = %path.display(), reason = %trust.describe(), "bot.toml is not trusted any more; Bot waits for approval");
    Ok(())
}

/// Moves a Project to `PendingConfigTrust` (see [`mark_bot_pending`]).
pub async fn mark_project_pending(
    db: &StorageDb,
    world_hub: &WorldHub,
    scheduler: Option<&SessionScheduler>,
    project: &ProjectRecord,
    trust: &ConfigFileTrust,
) -> bs_storage::Result<()> {
    db.projects()
        .update_trust_status(
            &project.project_id,
            StoredTrustStatus::PendingConfigTrust,
            now_ms(),
        )
        .await?;
    if let Some(scheduler) = scheduler {
        scheduler.unregister_project(&project.project_id);
    }
    let path = project_toml_path(project);
    let mut details = trust.audit_details();
    details["project_id"] = serde_json::json!(project.project_id.as_str());
    audit(db, "config_trust.pending", &path, "pending", details).await;
    let pending = ProjectRecord {
        trust_status: StoredTrustStatus::PendingConfigTrust,
        ..project.clone()
    };
    world_hub.upsert_project(world_project(world_hub, &pending));
    info!(project_id = %project.project_id, path = %path.display(), reason = %trust.describe(), "project.toml is not trusted any more; Project waits for approval");
    Ok(())
}

/// Reads `path` and returns its text if its canonical hash is still `sha256`.
async fn read_if_hash(path: &Path, sha256: &str) -> Option<String> {
    let bytes = match tokio::fs::read(path).await {
        Ok(bytes) => bytes,
        Err(err) => {
            warn!(path = %path.display(), error = %err, "could not read trusted config");
            return None;
        }
    };
    if ConfigTrustVerifier::sha256_canonical_hex(&bytes) != sha256 {
        // Changed again since the check; the next event or reconcile round handles it.
        return None;
    }
    match String::from_utf8(bytes) {
        Ok(text) => Some(text),
        Err(_) => {
            warn!(path = %path.display(), "trusted config is not UTF-8");
            None
        }
    }
}

struct Inner {
    db: StorageDb,
    world_hub: Arc<WorldHub>,
    scheduler: Arc<SessionScheduler>,
    register_project: ProjectRegistrar,
    watch: Mutex<WatchState>,
}

#[derive(Default)]
struct WatchState {
    watcher: Option<ConfigWatcher>,
    dirs: HashSet<PathBuf>,
    bot_files: HashMap<PathBuf, (Option<ProjectId>, BotId)>,
    project_files: HashMap<PathBuf, ProjectId>,
    known_bots: HashSet<(Option<ProjectId>, BotId)>,
    known_projects: HashSet<ProjectId>,
}

/// Watches the pinned config files of every Bot and Project in `state.db` and keeps their trust
/// status in step with the files (see the module docs).
///
/// Dropping the monitor stops the watcher.
pub struct ConfigTrustMonitor {
    inner: Arc<Inner>,
    task: Mutex<Option<JoinHandle<()>>>,
}

impl std::fmt::Debug for ConfigTrustMonitor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ConfigTrustMonitor")
            .field("watched_dirs", &self.watched_dirs().len())
            .finish_non_exhaustive()
    }
}

impl Drop for ConfigTrustMonitor {
    fn drop(&mut self) {
        if let Some(task) = self.task.lock().unwrap_or_else(|p| p.into_inner()).take() {
            task.abort();
        }
    }
}

impl ConfigTrustMonitor {
    /// Creates a monitor that does not watch anything yet (call [`Self::reconcile_all`] or
    /// [`Self::handle_event`] directly, or use [`Self::start`]).
    pub fn new(
        db: StorageDb,
        world_hub: Arc<WorldHub>,
        scheduler: Arc<SessionScheduler>,
        register_project: ProjectRegistrar,
    ) -> Self {
        Self {
            inner: Arc::new(Inner {
                db,
                world_hub,
                scheduler,
                register_project,
                watch: Mutex::new(WatchState::default()),
            }),
            task: Mutex::new(None),
        }
    }

    /// Checks every Bot and Project now (files can change while the app is not running), then
    /// watches their config directories. New Bots and Projects are watched when they appear in
    /// the World Graph.
    pub async fn start(
        db: StorageDb,
        world_hub: Arc<WorldHub>,
        scheduler: Arc<SessionScheduler>,
        register_project: ProjectRegistrar,
    ) -> bs_storage::Result<Self> {
        let monitor = Self::new(db, Arc::clone(&world_hub), scheduler, register_project);
        let (watcher, events) = ConfigWatcher::spawn_default()?;
        monitor
            .inner
            .watch
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .watcher = Some(watcher);
        // Subscribe before the first sync so that no new Bot is missed in between.
        let world_rx = world_hub.subscribe();
        monitor.inner.sync_watches().await?;
        monitor.inner.reconcile_all().await;
        let inner = Arc::clone(&monitor.inner);
        *monitor.task.lock().unwrap_or_else(|p| p.into_inner()) =
            Some(tokio::spawn(run_loop(inner, events, world_rx)));
        Ok(monitor)
    }

    /// Reconciles every Bot and Project with its config file. Returns the changes made.
    pub async fn reconcile_all(&self) -> Vec<ConfigTrustChange> {
        self.inner.reconcile_all().await
    }

    /// Reconciles one Bot with its `bot.toml`.
    pub async fn reconcile_bot(
        &self,
        scope_project_id: Option<&ProjectId>,
        bot_id: &BotId,
    ) -> bs_storage::Result<ConfigTrustChange> {
        self.inner.reconcile_bot(scope_project_id, bot_id).await
    }

    /// Reconciles one Project with its `project.toml`.
    pub async fn reconcile_project(
        &self,
        project_id: &ProjectId,
    ) -> bs_storage::Result<ConfigTrustChange> {
        self.inner.reconcile_project(project_id).await
    }

    /// Handles one watcher event. `SOUL.md` and `AGENTS.md` are not pinned and never change
    /// trust.
    pub async fn handle_event(&self, event: &ConfigChangedEvent) -> ConfigTrustChange {
        self.inner.handle_event(event).await
    }

    /// Watches the config directories of Bots and Projects added since the last call.
    pub async fn sync_watches(&self) -> bs_storage::Result<()> {
        self.inner.sync_watches().await
    }

    /// Directories watched now.
    pub fn watched_dirs(&self) -> Vec<PathBuf> {
        let mut dirs: Vec<PathBuf> = self
            .inner
            .watch
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .dirs
            .iter()
            .cloned()
            .collect();
        dirs.sort();
        dirs
    }
}

async fn run_loop(
    inner: Arc<Inner>,
    mut events: mpsc::UnboundedReceiver<ConfigChangedEvent>,
    mut world_rx: broadcast::Receiver<WorldDelta>,
) {
    let mut world_open = true;
    loop {
        tokio::select! {
            event = events.recv() => match event {
                Some(event) => {
                    inner.handle_event(&event).await;
                }
                None => break,
            },
            delta = world_rx.recv(), if world_open => match delta {
                Ok(WorldDelta::EntityUpserted { entity: WorldEntity::Bot(bot) }) => {
                    if !inner.knows_bot(bot.project_id.as_ref(), &bot.id) {
                        inner.sync_watches_logged().await;
                    }
                }
                Ok(WorldDelta::EntityUpserted { entity: WorldEntity::Project(project) }) => {
                    if !inner.knows_project(&project.id) {
                        inner.sync_watches_logged().await;
                    }
                }
                Ok(WorldDelta::EntityRemoved {
                    entity_kind: bs_proto::WorldEntityKind::Project,
                    id,
                }) => {
                    if let Ok(project_id) = id.parse::<ProjectId>() {
                        inner.forget_project(&project_id);
                    }
                }
                Ok(_) => {}
                Err(broadcast::error::RecvError::Lagged(_)) => inner.sync_watches_logged().await,
                Err(broadcast::error::RecvError::Closed) => world_open = false,
            },
        }
    }
}

/// Canonical form of a config file path that may no longer exist (canonical parent + name).
async fn canonical_file_path(path: &Path) -> PathBuf {
    if let Ok(p) = tokio::fs::canonicalize(path).await {
        return p;
    }
    match (path.parent(), path.file_name()) {
        (Some(parent), Some(name)) => match tokio::fs::canonicalize(parent).await {
            Ok(parent) => parent.join(name),
            Err(_) => path.to_path_buf(),
        },
        _ => path.to_path_buf(),
    }
}

async fn canonical_dir(dir: &Path) -> PathBuf {
    tokio::fs::canonicalize(dir)
        .await
        .unwrap_or_else(|_| dir.to_path_buf())
}

impl WatchState {
    /// Watches `dir` once. A directory that cannot be watched yet (it does not exist) is
    /// tried again on the next sync.
    fn watch(&mut self, dir: &Path) {
        if self.dirs.contains(dir) {
            return;
        }
        let Some(watcher) = self.watcher.as_mut() else {
            return;
        };
        match watcher.watch_dir_non_recursive(dir) {
            Ok(()) => {
                self.dirs.insert(dir.to_path_buf());
            }
            Err(err) => {
                debug!(path = %dir.display(), error = %err, "cannot watch config directory yet");
            }
        }
    }
}

impl Inner {
    fn knows_bot(&self, scope: Option<&ProjectId>, bot_id: &BotId) -> bool {
        self.watch
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .known_bots
            .contains(&(scope.cloned(), bot_id.clone()))
    }

    fn knows_project(&self, project_id: &ProjectId) -> bool {
        self.watch
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .known_projects
            .contains(project_id)
    }

    fn forget_project(&self, project_id: &ProjectId) {
        let mut guard = self.watch.lock().unwrap_or_else(|p| p.into_inner());
        guard.known_projects.remove(project_id);
        guard.project_files.retain(|_, pid| pid != project_id);
        guard
            .known_bots
            .retain(|(scope, _)| scope.as_ref() != Some(project_id));
        guard
            .bot_files
            .retain(|_, (scope, _)| scope.as_ref() != Some(project_id));
    }

    async fn sync_watches_logged(&self) {
        if let Err(err) = self.sync_watches().await {
            warn!(error = %err, "could not update the config file watcher");
        }
    }

    async fn sync_watches(&self) -> bs_storage::Result<()> {
        let bots = self.db.bots().list_all_bots().await?;
        let projects = self.db.projects().list_projects().await?;

        let mut bot_entries = Vec::with_capacity(bots.len());
        for bot in bots {
            let dir = canonical_dir(Path::new(&bot.workspace_path)).await;
            bot_entries.push((dir, (bot.scope_project_id, bot.bot_id)));
        }
        let mut project_entries = Vec::with_capacity(projects.len());
        for project in projects {
            let dir = canonical_dir(Path::new(&project.anchor_path)).await;
            project_entries.push((dir, project.project_id));
        }

        let mut guard = self.watch.lock().unwrap_or_else(|p| p.into_inner());
        let state = &mut *guard;
        for (dir, key) in bot_entries {
            state.watch(&dir);
            state.bot_files.insert(dir.join("bot.toml"), key.clone());
            state.known_bots.insert(key);
        }
        for (dir, project_id) in project_entries {
            state.watch(&dir);
            state
                .project_files
                .insert(dir.join(bs_proto::PROJECT_TOML), project_id.clone());
            state.project_files.insert(
                dir.join(bs_proto::PROJECT_SETTINGS_TOML),
                project_id.clone(),
            );
            state.known_projects.insert(project_id);
        }
        Ok(())
    }

    async fn reconcile_all(&self) -> Vec<ConfigTrustChange> {
        let mut changes = Vec::new();
        match self.db.projects().list_projects().await {
            Ok(projects) => {
                for project in projects {
                    match self.reconcile_project(&project.project_id).await {
                        Ok(ConfigTrustChange::Unchanged) => {}
                        Ok(change) => changes.push(change),
                        Err(err) => {
                            warn!(project_id = %project.project_id, error = %err, "could not check project.toml trust")
                        }
                    }
                    // The settings file can change while the app is not running.
                    match self.apply_settings_file(&project.project_id).await {
                        ConfigTrustChange::Unchanged => {}
                        change => changes.push(change),
                    }
                }
            }
            Err(err) => warn!(error = %err, "could not list projects to check config trust"),
        }
        match self.db.bots().list_all_bots().await {
            Ok(bots) => {
                for bot in bots {
                    match self
                        .reconcile_bot(bot.scope_project_id.as_ref(), &bot.bot_id)
                        .await
                    {
                        Ok(ConfigTrustChange::Unchanged) => {}
                        Ok(change) => changes.push(change),
                        Err(err) => {
                            warn!(bot_id = %bot.bot_id, error = %err, "could not check bot.toml trust")
                        }
                    }
                }
            }
            Err(err) => warn!(error = %err, "could not list bots to check config trust"),
        }
        changes
    }

    async fn handle_event(&self, event: &ConfigChangedEvent) -> ConfigTrustChange {
        match event.kind {
            ConfigFileKind::SoulMd | ConfigFileKind::AgentsMd => {
                // Not pinned: Bots may edit their own persona and instructions.
                debug!(path = %event.path.display(), "persona file changed; not hash-pinned");
                ConfigTrustChange::Unchanged
            }
            ConfigFileKind::BotToml => {
                let path = canonical_file_path(&event.path).await;
                let mut target = self.lookup_bot(&path, &event.path);
                if target.is_none() {
                    self.sync_watches_logged().await;
                    target = self.lookup_bot(&path, &event.path);
                }
                let Some((scope, bot_id)) = target else {
                    debug!(path = %event.path.display(), "bot.toml of no registered Bot changed");
                    return ConfigTrustChange::Unchanged;
                };
                self.reconcile_bot(scope.as_ref(), &bot_id)
                    .await
                    .unwrap_or_else(|err| {
                        warn!(bot_id = %bot_id, error = %err, "could not check bot.toml trust");
                        ConfigTrustChange::Unchanged
                    })
            }
            ConfigFileKind::ProjectSettingsToml => {
                let path = canonical_file_path(&event.path).await;
                let mut target = self.lookup_project(&path, &event.path);
                if target.is_none() {
                    self.sync_watches_logged().await;
                    target = self.lookup_project(&path, &event.path);
                }
                let Some(project_id) = target else {
                    debug!(path = %event.path.display(), "project.settings.toml of no registered Project changed");
                    return ConfigTrustChange::Unchanged;
                };
                self.apply_settings_file(&project_id).await
            }
            ConfigFileKind::ProjectToml => {
                let path = canonical_file_path(&event.path).await;
                let mut target = self.lookup_project(&path, &event.path);
                if target.is_none() {
                    self.sync_watches_logged().await;
                    target = self.lookup_project(&path, &event.path);
                }
                let Some(project_id) = target else {
                    debug!(path = %event.path.display(), "project.toml of no registered Project changed");
                    return ConfigTrustChange::Unchanged;
                };
                self.reconcile_project(&project_id)
                    .await
                    .unwrap_or_else(|err| {
                        warn!(project_id = %project_id, error = %err, "could not check project.toml trust");
                        ConfigTrustChange::Unchanged
                    })
            }
        }
    }

    fn lookup_bot(&self, canonical: &Path, raw: &Path) -> Option<(Option<ProjectId>, BotId)> {
        let guard = self.watch.lock().unwrap_or_else(|p| p.into_inner());
        guard
            .bot_files
            .get(canonical)
            .or_else(|| guard.bot_files.get(raw))
            .cloned()
    }

    fn lookup_project(&self, canonical: &Path, raw: &Path) -> Option<ProjectId> {
        let guard = self.watch.lock().unwrap_or_else(|p| p.into_inner());
        guard
            .project_files
            .get(canonical)
            .or_else(|| guard.project_files.get(raw))
            .cloned()
    }

    async fn reconcile_bot(
        &self,
        scope: Option<&ProjectId>,
        bot_id: &BotId,
    ) -> bs_storage::Result<ConfigTrustChange> {
        let mut outcome = ConfigTrustChange::Unchanged;
        for _ in 0..MAX_RECONCILE_ROUNDS {
            let Some(bot) = self.db.bots().get_bot(scope, bot_id).await? else {
                return Ok(outcome);
            };
            let trust = check_config_file(&self.db, &bot_toml_path(&bot)).await;
            let stored_trusted = bot.trust_status == StoredTrustStatus::Trusted;
            let step = match (&trust, stored_trusted) {
                (ConfigFileTrust::Trusted { sha256 }, false) => {
                    self.restore_bot(&bot, sha256).await?
                }
                (t, true) if t.is_reviewable() && !t.is_trusted() => {
                    mark_bot_pending(
                        &self.db,
                        &self.world_hub,
                        Some(&self.scheduler),
                        &bot,
                        &trust,
                    )
                    .await?;
                    ConfigTrustChange::MarkedPending
                }
                _ => ConfigTrustChange::Unchanged,
            };
            if step == ConfigTrustChange::Unchanged {
                break;
            }
            outcome = step;
        }
        Ok(outcome)
    }

    async fn restore_bot(
        &self,
        bot: &BotRecord,
        sha256: &str,
    ) -> bs_storage::Result<ConfigTrustChange> {
        let path = bot_toml_path(bot);
        let Some(text) = read_if_hash(&path, sha256).await else {
            return Ok(ConfigTrustChange::Unchanged);
        };
        let manifest: BotManifest = match toml::from_str(&text) {
            Ok(m) => m,
            Err(err) => {
                warn!(path = %path.display(), error = %err, "trusted bot.toml does not parse; Bot stays pending");
                return Ok(ConfigTrustChange::Unchanged);
            }
        };
        if manifest.id.as_ref().is_some_and(|id| id != &bot.bot_id) {
            warn!(path = %path.display(), bot_id = %bot.bot_id, "bot.toml id does not match the Bot; Bot stays pending");
            return Ok(ConfigTrustChange::Unchanged);
        }
        let restored = BotRecord {
            manifest: manifest.clone(),
            trust_status: StoredTrustStatus::Trusted,
            updated_at_ms: now_ms(),
            ..bot.clone()
        };
        self.db.bots().upsert_bot(&restored).await?;
        self.scheduler.register_bot(
            bot.scope_project_id.clone(),
            bot.bot_id.clone(),
            manifest.clone(),
            Some(PathBuf::from(&bot.workspace_path)),
        );
        audit(
            &self.db,
            "config_trust.restored",
            &path,
            "allow",
            serde_json::json!({
                "sha256": sha256,
                "bot_id": bot.bot_id.as_str(),
                "project_id": bot.scope_project_id.as_ref().map(ProjectId::as_str),
            }),
        )
        .await;
        let state = if bot.paused {
            BotState::Paused
        } else {
            BotState::Idle
        };
        self.world_hub
            .upsert_bot(world_bot(&self.world_hub, &restored, &manifest, state));
        info!(bot_id = %bot.bot_id, "bot.toml is back at its approved content; Bot runs again");
        Ok(ConfigTrustChange::Restored)
    }

    async fn reconcile_project(
        &self,
        project_id: &ProjectId,
    ) -> bs_storage::Result<ConfigTrustChange> {
        let mut outcome = ConfigTrustChange::Unchanged;
        for _ in 0..MAX_RECONCILE_ROUNDS {
            let Some(project) = self.db.projects().get_project(project_id).await? else {
                return Ok(outcome);
            };
            let trust = check_config_file(&self.db, &project_toml_path(&project)).await;
            let stored_trusted = project.trust_status == StoredTrustStatus::Trusted;
            let step = match (&trust, stored_trusted) {
                (ConfigFileTrust::Trusted { sha256 }, false) => {
                    self.restore_project(&project, sha256).await?
                }
                (t, true) if t.is_reviewable() && !t.is_trusted() => {
                    mark_project_pending(
                        &self.db,
                        &self.world_hub,
                        Some(&self.scheduler),
                        &project,
                        &trust,
                    )
                    .await?;
                    ConfigTrustChange::MarkedPending
                }
                _ => ConfigTrustChange::Unchanged,
            };
            if step == ConfigTrustChange::Unchanged {
                break;
            }
            outcome = step;
        }
        Ok(outcome)
    }

    async fn restore_project(
        &self,
        project: &ProjectRecord,
        sha256: &str,
    ) -> bs_storage::Result<ConfigTrustChange> {
        let path = project_toml_path(project);
        let Some(text) = read_if_hash(&path, sha256).await else {
            return Ok(ConfigTrustChange::Unchanged);
        };
        let config: ProjectConfig = match toml::from_str(&text) {
            Ok(m) => m,
            Err(err) => {
                warn!(path = %path.display(), error = %err, "trusted project.toml does not parse; Project stays pending");
                return Ok(ConfigTrustChange::Unchanged);
            }
        };
        // Name, icon and Bots come from `project.settings.toml` and are kept as stored.
        let manifest = ProjectManifest::from_parts(config, project.manifest.settings());
        if manifest.project_id != project.project_id {
            warn!(path = %path.display(), project_id = %project.project_id, "project.toml project_id does not match; Project stays pending");
            return Ok(ConfigTrustChange::Unchanged);
        }
        let restored = ProjectRecord {
            name: manifest.name.clone(),
            manifest,
            trust_status: StoredTrustStatus::Trusted,
            updated_at_ms: now_ms(),
            ..project.clone()
        };
        self.db.projects().upsert_project(&restored).await?;
        let registration = (self.register_project)(restored.clone()).await;
        self.scheduler.register_project(registration);
        audit(
            &self.db,
            "config_trust.restored",
            &path,
            "allow",
            serde_json::json!({
                "sha256": sha256,
                "project_id": project.project_id.as_str(),
            }),
        )
        .await;
        self.world_hub
            .upsert_project(world_project(&self.world_hub, &restored));
        info!(project_id = %project.project_id, "project.toml is back at its approved content; Project runs again");
        Ok(ConfigTrustChange::Restored)
    }

    /// Applies the Project's `project.settings.toml` when it differs from the stored settings.
    /// A missing file changes nothing. A file that does not parse or pass the checks is
    /// ignored with a log line and an audit row; the last good settings stay.
    async fn apply_settings_file(&self, project_id: &ProjectId) -> ConfigTrustChange {
        let project = match self.db.projects().get_project(project_id).await {
            Ok(Some(project)) => project,
            Ok(None) => return ConfigTrustChange::Unchanged,
            Err(err) => {
                warn!(project_id = %project_id, error = %err, "could not read the project to apply its settings");
                return ConfigTrustChange::Unchanged;
            }
        };
        let path = project_settings_path(&project);
        let parsed = match read_project_settings_file(&path).await {
            Ok(Some(settings)) => validate_project_settings(&self.db, project_id, settings)
                .await
                .map_err(|err| err.to_string()),
            Ok(None) => return ConfigTrustChange::Unchanged,
            Err(err) => Err(err.to_string()),
        };
        let settings = match parsed {
            Ok(settings) => settings,
            Err(error) => {
                warn!(project_id = %project_id, path = %path.display(), %error, "project.settings.toml is not valid; the last good settings stay");
                audit(
                    &self.db,
                    "project.settings_invalid",
                    &path,
                    "deny",
                    serde_json::json!({ "project_id": project_id.as_str(), "error": error }),
                )
                .await;
                return ConfigTrustChange::Unchanged;
            }
        };
        if settings == project.manifest.settings() {
            return ConfigTrustChange::Unchanged;
        }
        match apply_project_settings(
            &self.db,
            &self.world_hub,
            &self.scheduler,
            project_id,
            &settings,
        )
        .await
        {
            Ok(_) => {
                audit(
                    &self.db,
                    "project.settings_changed",
                    &path,
                    "allow",
                    serde_json::json!({
                        "project_id": project_id.as_str(),
                        "name": settings.name,
                        "icon": settings.icon,
                        "bots": settings.bots,
                    }),
                )
                .await;
                info!(project_id = %project_id, "project.settings.toml changed on disk; applied");
                ConfigTrustChange::SettingsApplied
            }
            Err(err) => {
                warn!(project_id = %project_id, error = %err, "could not apply project.settings.toml");
                ConfigTrustChange::Unchanged
            }
        }
    }
}
