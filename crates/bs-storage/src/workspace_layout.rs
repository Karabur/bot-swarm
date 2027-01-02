//! Hybrid disk workspace layout for global `~/.bot-swarm`, repo-backed `.bot-swarm/`,
//! cloud-anchored projects, and Bot workspace files (`T1.4`).

use crate::bot_memory::{load_recent_memory_entries_sync, MemoryEntry};
use crate::error::{Result, StorageError};
use crate::repos::ProjectRecord;
use bs_proto::{
    BotManifest, ContextMountSpec, ProjectConfig, ProjectId, ProjectManifest, ProjectSettings,
    SessionId, PROJECT_SETTINGS_TOML, PROJECT_TOML,
};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use ulid::Ulid;

/// Application-wide directory layout rooted at `home_dir` (e.g., `~/.bot-swarm` or a `TempDir`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppPaths {
    home_dir: PathBuf,
}

impl AppPaths {
    /// Creates an [`AppPaths`] rooted at `home_dir`.
    pub fn new(home_dir: impl Into<PathBuf>) -> Self {
        Self {
            home_dir: home_dir.into(),
        }
    }

    /// Resolves the default production root (`$HOME/.bot-swarm`).
    pub fn default_home() -> Result<Self> {
        let home = os_user_home().ok_or(StorageError::MissingHomeDir)?;
        Ok(Self::new(home.join(".bot-swarm")))
    }

    /// Returns the root home directory (`~/.bot-swarm`).
    pub fn home_dir(&self) -> &Path {
        &self.home_dir
    }

    /// Path to the central SQLite database (`<home>/state.db`).
    pub fn state_db_path(&self) -> PathBuf {
        self.home_dir.join("state.db")
    }

    /// Path to the local node identity file (`<home>/node.json`).
    pub fn node_json_path(&self) -> PathBuf {
        self.home_dir.join("node.json")
    }

    /// Path to the encrypted Vault / keystore metadata directory (`<home>/vault/`).
    pub fn vault_dir(&self) -> PathBuf {
        self.home_dir.join("vault")
    }

    /// Root directory for Core-managed sandboxed browser runtimes, sealed profiles, and active
    /// browser run dirs (`<home>/browsers/`). Always denied to every Bot sandbox.
    pub fn browsers_dir(&self) -> PathBuf {
        self.home_dir.join("browsers")
    }

    /// Managed Chromium runtimes (`<home>/browsers/runtimes/`).
    pub fn browser_runtimes_dir(&self) -> PathBuf {
        self.browsers_dir().join("runtimes")
    }

    /// Sealed persistent browser profiles (`<home>/browsers/profiles/`).
    pub fn browser_profiles_dir(&self) -> PathBuf {
        self.browsers_dir().join("profiles")
    }

    /// Directory of one persistent browser profile (`<home>/browsers/profiles/<profile_id>/`).
    pub fn browser_profile_dir(&self, profile_id: &str) -> Result<PathBuf> {
        validate_slug(profile_id)?;
        Ok(self.browser_profiles_dir().join(profile_id))
    }

    /// Unsealed runtime directories for running browsers (`<home>/browsers/active/`).
    pub fn browser_active_dir(&self) -> PathBuf {
        self.browsers_dir().join("active")
    }

    /// Path to global Bot workspaces (`<home>/bots/`).
    pub fn bots_dir(&self) -> PathBuf {
        self.home_dir.join("bots")
    }

    /// Path to a specific global Bot workspace (`<home>/bots/<slug>/`).
    pub fn bot_dir(&self, bot_slug: &str) -> Result<PathBuf> {
        validate_slug(bot_slug)?;
        Ok(self.bots_dir().join(bot_slug))
    }

    /// Path to a specific global Bot workspace wrapper (`<home>/bots/<slug>/`).
    pub fn bot_workspace(&self, bot_slug: &str) -> Result<BotWorkspacePaths> {
        Ok(BotWorkspacePaths::new(self.bot_dir(bot_slug)?))
    }

    /// Path to cloud-anchored project workspaces (`<home>/projects/`).
    pub fn projects_dir(&self) -> PathBuf {
        self.home_dir.join("projects")
    }

    /// Path to a specific cloud-anchored project workspace (`<home>/projects/<project_id>/`).
    pub fn project_dir(&self, project_id: &ProjectId) -> Result<PathBuf> {
        validate_slug(project_id.as_str())?;
        Ok(self.projects_dir().join(project_id.as_str()))
    }

    /// Root of all task git worktrees (`<home>/worktrees/`), outside any user repository.
    pub fn worktrees_dir(&self) -> PathBuf {
        self.home_dir.join("worktrees")
    }

    /// Directory of a project's task git worktrees (`<home>/worktrees/<project_id>/`). The
    /// desktop app and the headless daemon both use it, so either finds the other's worktrees.
    pub fn project_worktrees_dir(&self, project_id: &ProjectId) -> PathBuf {
        self.worktrees_dir().join(project_id.as_str())
    }

    /// The default working folder (`<home>/workdir/`): a chat or task without a Project runs
    /// here. Every Bot shares it.
    pub fn default_workdir(&self) -> PathBuf {
        self.home_dir.join("workdir")
    }

    /// Directory of the app's own log files (`<home>/logs/`).
    pub fn logs_dir(&self) -> PathBuf {
        self.home_dir.join("logs")
    }

    /// Files attached to chat messages (`<home>/attachments/`), one folder per session.
    pub fn attachments_dir(&self) -> PathBuf {
        self.home_dir.join("attachments")
    }

    /// Files downloaded from Telegram messages (`<home>/attachments/telegram/`).
    pub fn telegram_attachments_dir(&self) -> PathBuf {
        self.attachments_dir().join("telegram")
    }

    /// The attachment folder of one session (`<home>/attachments/<session_id>/`). Only an id of
    /// the form `sess_<letters and digits>` becomes a path.
    pub fn session_attachments_dir(&self, session_id: &SessionId) -> Result<PathBuf> {
        if !is_plain_session_id(session_id.as_str()) {
            return Err(StorageError::InvalidArgument(format!(
                "invalid session id `{session_id}`"
            )));
        }
        Ok(self.attachments_dir().join(session_id.as_str()))
    }

    /// Root directory for extension packages (`<home>/packages/`).
    pub fn packages_dir(&self) -> PathBuf {
        self.home_dir.join("packages")
    }

    /// User/agent-authored local package overrides (`<home>/packages/local/`).
    pub fn packages_local_dir(&self) -> PathBuf {
        self.packages_dir().join("local")
    }

    /// Installed third-party/registry packages (`<home>/packages/installed/`).
    pub fn packages_installed_dir(&self) -> PathBuf {
        self.packages_dir().join("installed")
    }

    /// Official bundled packages (`<home>/packages/bundled/`).
    pub fn packages_bundled_dir(&self) -> PathBuf {
        self.packages_dir().join("bundled")
    }

    /// Ensures the base application directory hierarchy exists on disk, owner-only.
    pub async fn ensure_base_dirs(&self) -> Result<()> {
        let dirs = [
            self.home_dir.clone(),
            self.bots_dir(),
            self.projects_dir(),
            self.vault_dir(),
            self.packages_local_dir(),
            self.packages_installed_dir(),
            self.packages_bundled_dir(),
            self.default_workdir(),
        ];

        // Owner-only (`0700`): the home holds state.db, the vault and Bot workspaces.
        // An existing home made with the default umask is tightened here (review-3 F10).
        tokio::task::spawn_blocking(move || -> Result<()> {
            for dir in dirs {
                crate::fs_perms::create_private_dir_all(&dir)?;
            }
            Ok(())
        })
        .await?
    }
}

/// Directory paths inside a single Bot workspace (`bot.toml`, `SOUL.md`, `AGENTS.md`, `memory/`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BotWorkspacePaths {
    pub root: PathBuf,
}

impl BotWorkspacePaths {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    pub fn bot_toml(&self) -> PathBuf {
        self.root.join("bot.toml")
    }

    pub fn soul_md(&self) -> PathBuf {
        self.root.join("SOUL.md")
    }

    pub fn agents_md(&self) -> PathBuf {
        self.root.join("AGENTS.md")
    }

    pub fn memory_dir(&self) -> PathBuf {
        self.root.join("memory")
    }

    pub fn memory_entries_dir(&self) -> PathBuf {
        self.memory_dir().join("entries")
    }
}

/// Backing mode for a Project's configuration and workspace files (`FR-U9`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProjectBacking {
    /// Stored inside a local repository's `.bot-swarm/` folder.
    RepoBacked { repo_root: PathBuf },
    /// Stored under `~/.bot-swarm/projects/<project_id>/` when no local repo exists.
    CloudAnchored,
}

/// Directory paths for either a repo-backed or cloud-anchored Project.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectPaths {
    backing: ProjectBacking,
    config_root: PathBuf,
}

impl ProjectPaths {
    /// Constructs [`ProjectPaths`] for a local repo-backed project (`<repo>/.bot-swarm/`).
    pub fn for_repo(repo_root: impl Into<PathBuf>) -> Self {
        let repo_root = repo_root.into();
        let config_root = repo_root.join(".bot-swarm");
        Self {
            backing: ProjectBacking::RepoBacked { repo_root },
            config_root,
        }
    }

    /// Constructs [`ProjectPaths`] for a cloud-anchored project (`<home>/projects/<id>/`).
    pub fn for_cloud(app_paths: &AppPaths, project_id: &ProjectId) -> Result<Self> {
        let config_root = app_paths.project_dir(project_id)?;
        Ok(Self {
            backing: ProjectBacking::CloudAnchored,
            config_root,
        })
    }

    /// Returns whether this project is repo-backed or cloud-anchored.
    pub fn backing(&self) -> &ProjectBacking {
        &self.backing
    }

    /// Returns `true` if backed by a local `<repo>/.bot-swarm/` directory.
    pub fn is_repo_backed(&self) -> bool {
        matches!(self.backing, ProjectBacking::RepoBacked { .. })
    }

    /// Returns the configuration root (`<repo>/.bot-swarm` or `<home>/projects/<id>`).
    pub fn config_root(&self) -> &Path {
        &self.config_root
    }

    /// Returns the repository root if repo-backed.
    pub fn repo_root(&self) -> Option<&Path> {
        match &self.backing {
            ProjectBacking::RepoBacked { repo_root } => Some(repo_root.as_path()),
            ProjectBacking::CloudAnchored => None,
        }
    }

    /// The protected `project.toml` (`project_id`, `[[context]]`; hash-pinned).
    pub fn project_toml(&self) -> PathBuf {
        self.config_root.join(PROJECT_TOML)
    }

    /// The unprotected `project.settings.toml` (`name`, `icon`, `bots`; not pinned).
    pub fn project_settings_toml(&self) -> PathBuf {
        self.config_root.join(PROJECT_SETTINGS_TOML)
    }

    pub fn context_dir(&self) -> PathBuf {
        self.config_root.join("context")
    }

    pub fn context_cache_dir(&self) -> PathBuf {
        self.config_root.join("context-cache")
    }

    pub fn workflows_dir(&self) -> PathBuf {
        self.config_root.join("workflows")
    }

    pub fn worktrees_dir(&self) -> PathBuf {
        self.config_root.join("worktrees")
    }

    pub fn bots_dir(&self) -> PathBuf {
        self.config_root.join("bots")
    }

    pub fn bot_workspace(&self, bot_slug: &str) -> Result<BotWorkspacePaths> {
        validate_slug(bot_slug)?;
        Ok(BotWorkspacePaths::new(self.bots_dir().join(bot_slug)))
    }

    /// Creates the project workspace directories (no config files).
    pub async fn init_project_dirs(&self) -> Result<()> {
        let paths = self.clone();
        tokio::task::spawn_blocking(move || paths.init_project_dirs_sync()).await?
    }

    fn init_project_dirs_sync(&self) -> Result<()> {
        fs::create_dir_all(&self.config_root)?;
        fs::create_dir_all(self.context_dir())?;
        if self.is_repo_backed() {
            fs::create_dir_all(self.workflows_dir())?;
            fs::create_dir_all(self.bots_dir())?;
        } else {
            fs::create_dir_all(self.context_cache_dir())?;
            fs::create_dir_all(self.worktrees_dir())?;
        }
        Ok(())
    }

    /// Creates the project workspace directories and writes both config files.
    pub async fn init_project_workspace(&self, manifest: &ProjectManifest) -> Result<()> {
        let paths = self.clone();
        let config_toml = toml::to_string_pretty(&manifest.config())?;
        let settings_toml = toml::to_string_pretty(&manifest.settings())?;
        tokio::task::spawn_blocking(move || -> Result<()> {
            paths.init_project_dirs_sync()?;
            atomic_write_file_sync(&paths.project_settings_toml(), settings_toml.as_bytes())?;
            atomic_write_file_sync(&paths.project_toml(), config_toml.as_bytes())?;
            Ok(())
        })
        .await?
    }

    /// Writes the protected `project.toml` (the caller settles its trust).
    pub async fn write_project_config(&self, config: &ProjectConfig) -> Result<()> {
        let path = self.project_toml();
        let raw = toml::to_string_pretty(config)?;
        tokio::task::spawn_blocking(move || atomic_write_file_sync(&path, raw.as_bytes())).await?
    }

    /// Writes the unprotected `project.settings.toml`.
    pub async fn write_project_settings(&self, settings: &ProjectSettings) -> Result<()> {
        write_project_settings_file(&self.project_settings_toml(), settings).await
    }

    /// Reads both config files of this project workspace. Without a `project.settings.toml`
    /// the project ID is the name.
    pub async fn load_project_manifest(&self) -> Result<ProjectManifest> {
        let path = self.project_toml();
        let raw = tokio::fs::read_to_string(&path).await?;
        let config: ProjectConfig = toml::from_str(&raw)?;
        let settings = read_project_settings_file(&self.project_settings_toml())
            .await?
            .unwrap_or_else(|| ProjectSettings {
                name: config.project_id.as_str().to_owned(),
                ..ProjectSettings::default()
            });
        Ok(ProjectManifest::from_parts(config, settings))
    }
}

/// Reads and parses a `project.settings.toml` (not normalized; see
/// [`ProjectSettings::normalized`]). `None` when the file does not exist.
pub async fn read_project_settings_file(path: &Path) -> Result<Option<ProjectSettings>> {
    match tokio::fs::read_to_string(path).await {
        Ok(raw) => Ok(Some(toml::from_str(&raw)?)),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err.into()),
    }
}

/// Writes a `project.settings.toml` atomically (temp file and rename in the same folder).
pub async fn write_project_settings_file(path: &Path, settings: &ProjectSettings) -> Result<()> {
    let path = path.to_path_buf();
    let raw = toml::to_string_pretty(settings)?;
    tokio::task::spawn_blocking(move || atomic_write_file_sync(&path, raw.as_bytes())).await?
}

/// Loaded system context for a Bot workspace (`bot.toml` + `SOUL.md` + `AGENTS.md` + recent memory).
#[derive(Debug, Clone, PartialEq)]
pub struct BotContext {
    pub manifest: BotManifest,
    pub soul_md: String,
    pub agents_md: String,
    pub recent_memories: Vec<MemoryEntry>,
    pub combined_system_context: String,
}

/// Initializes a Bot workspace directory with `bot.toml`, `SOUL.md`, `AGENTS.md`, and `memory/entries/`.
pub async fn init_bot_workspace(
    bot_dir: &Path,
    manifest: &BotManifest,
    soul_md: &str,
    agents_md: &str,
) -> Result<BotWorkspacePaths> {
    let paths = BotWorkspacePaths::new(bot_dir);
    let manifest_toml = toml::to_string_pretty(manifest)?;
    let soul = soul_md.to_owned();
    let agents = agents_md.to_owned();

    tokio::task::spawn_blocking(move || -> Result<BotWorkspacePaths> {
        fs::create_dir_all(paths.memory_entries_dir())?;
        atomic_write_file_sync(&paths.bot_toml(), manifest_toml.as_bytes())?;
        atomic_write_file_sync(&paths.soul_md(), soul.as_bytes())?;
        atomic_write_file_sync(&paths.agents_md(), agents.as_bytes())?;
        Ok(paths)
    })
    .await?
}

/// Loads `bot.toml`, `SOUL.md`, `AGENTS.md`, and up to `recent_limit` recent memory entries
/// without holding file locks.
pub async fn load_bot_context(bot_dir: &Path, recent_limit: usize) -> Result<BotContext> {
    let paths = BotWorkspacePaths::new(bot_dir);

    tokio::task::spawn_blocking(move || -> Result<BotContext> {
        let bot_toml_raw = fs::read_to_string(paths.bot_toml())?;
        let manifest: BotManifest = toml::from_str(&bot_toml_raw)?;

        let soul_md = read_optional_string(&paths.soul_md())?;
        let agents_md = read_optional_string(&paths.agents_md())?;
        let recent_memories = load_recent_memory_entries_sync(&paths.root, recent_limit)?;

        let combined_system_context =
            compose_system_context(&soul_md, &agents_md, &recent_memories);

        Ok(BotContext {
            manifest,
            soul_md,
            agents_md,
            recent_memories,
            combined_system_context,
        })
    })
    .await?
}

fn compose_system_context(
    soul_md: &str,
    agents_md: &str,
    recent_memories: &[MemoryEntry],
) -> String {
    let mut parts = Vec::new();
    if !soul_md.trim().is_empty() {
        parts.push(soul_md.trim().to_owned());
    }
    if !agents_md.trim().is_empty() {
        parts.push(agents_md.trim().to_owned());
    }
    if !recent_memories.is_empty() {
        let mut memory_block = String::from("## Recent Memory\n");
        for entry in recent_memories {
            memory_block.push_str("\n### ");
            memory_block.push_str(&entry.file_name);
            memory_block.push('\n');
            memory_block.push_str(entry.content.trim());
            memory_block.push('\n');
        }
        parts.push(memory_block);
    }
    parts.join("\n\n")
}

fn read_optional_string(path: &Path) -> Result<String> {
    match fs::read_to_string(path) {
        Ok(s) => Ok(s),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
        Err(err) => Err(err.into()),
    }
}

pub(crate) fn atomic_write_file_sync(path: &Path, bytes: &[u8]) -> Result<()> {
    let parent = path.parent().ok_or_else(|| {
        StorageError::InvalidArgument(format!("path `{}` has no parent directory", path.display()))
    })?;
    fs::create_dir_all(parent)?;

    let tmp_name = format!(".{}.tmp", Ulid::new().to_string().to_lowercase());
    let tmp_path = parent.join(tmp_name);

    let write_result = (|| -> Result<()> {
        let mut file = OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&tmp_path)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        Ok(())
    })();

    if let Err(err) = write_result {
        let _ = fs::remove_file(&tmp_path);
        return Err(err);
    }

    if let Err(err) = fs::rename(&tmp_path, path) {
        let _ = fs::remove_file(&tmp_path);
        return Err(err.into());
    }

    Ok(())
}

/// `sess_` followed by ASCII letters and digits only (the form `SessionId::new_ulid` makes).
pub fn is_plain_session_id(id: &str) -> bool {
    id.strip_prefix("sess_").is_some_and(|rest| {
        !rest.is_empty() && rest.len() <= 64 && rest.bytes().all(|b| b.is_ascii_alphanumeric())
    })
}

/// Returns the OS user's home directory from `HOME`, ignoring empty values.
pub fn os_user_home() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

/// Expands a leading `~` component (`~` or `~/...`) against `user_home`.
///
/// Absolute paths, plain relative paths, and paths like `~other/work` are returned unchanged.
/// Returns an error when `path` starts with `~` and `user_home` is unknown or empty.
pub fn expand_home_path(
    path: &Path,
    user_home: Option<&Path>,
) -> std::result::Result<PathBuf, String> {
    if let Ok(relative) = path.strip_prefix("~") {
        let home = user_home
            .filter(|h| !h.as_os_str().is_empty())
            .ok_or_else(|| {
                format!(
                    "cannot expand `{}`: the OS user's home directory is unknown",
                    path.display()
                )
            })?;
        return Ok(home.join(relative));
    }
    Ok(path.to_path_buf())
}

/// The base directory that relative `local_dir` paths of `record` start from.
pub fn local_mount_base(record: &ProjectRecord, user_home: Option<&Path>) -> PathBuf {
    let anchor = PathBuf::from(&record.anchor_path);
    if anchor.file_name().is_some_and(|name| name == ".bot-swarm") {
        if let Some(parent) = anchor.parent() {
            return parent.to_path_buf();
        }
    }
    record
        .repo_path
        .as_deref()
        .map(Path::new)
        .and_then(|p| expand_home_path(p, user_home).ok())
        .unwrap_or(anchor)
}

/// Resolves a `local_dir` mount path: absolute paths stay as-is, `~` / `~/...` expands against
/// `user_home`, and other relative paths resolve under `base`.
pub fn resolve_local_mount_root(
    path: &Path,
    base: &Path,
    user_home: Option<&Path>,
) -> std::result::Result<PathBuf, String> {
    if path.is_absolute() {
        return Ok(path.to_path_buf());
    }
    if path.strip_prefix("~").is_ok() {
        return expand_home_path(path, user_home);
    }
    Ok(base.join(path))
}

/// Resolves a Project's primary local root: `repo_path` if set, else its first `local_dir`
/// context mount resolved against [`local_mount_base`] and `user_home`.
pub fn resolve_project_repo_root(
    record: &ProjectRecord,
    user_home: Option<&Path>,
) -> Option<PathBuf> {
    if let Some(repo) = record.repo_path.as_deref() {
        return expand_home_path(Path::new(repo), user_home).ok();
    }
    let base = local_mount_base(record, user_home);
    record.manifest.context.iter().find_map(|spec| match spec {
        ContextMountSpec::LocalDir { path, .. } => {
            resolve_local_mount_root(path, &base, user_home).ok()
        }
        _ => None,
    })
}

fn validate_slug(slug: &str) -> Result<()> {
    if slug.trim().is_empty()
        || slug == "."
        || slug == ".."
        || slug.contains('/')
        || slug.contains('\\')
        || slug.contains('\0')
    {
        return Err(StorageError::InvalidArgument(format!(
            "invalid workspace slug `{slug}`"
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::repos::StoredTrustStatus;

    fn sample_record(
        anchor_path: &str,
        repo_path: Option<&str>,
        context: Vec<ContextMountSpec>,
    ) -> ProjectRecord {
        ProjectRecord {
            project_id: ProjectId::new("proj_demo"),
            name: "Demo".to_owned(),
            anchor_path: anchor_path.to_owned(),
            repo_path: repo_path.map(str::to_owned),
            manifest: ProjectManifest {
                icon: None,
                project_id: ProjectId::new("proj_demo"),
                name: "Demo".to_owned(),
                bots: Vec::new(),
                context,
            },
            trust_status: StoredTrustStatus::Trusted,
            updated_at_ms: 1,
        }
    }

    #[test]
    fn expand_home_path_handles_tilde_absolute_relative_and_missing_home() {
        let home = Path::new("/home/u");
        assert_eq!(
            expand_home_path(Path::new("~/work/demo-app"), Some(home)),
            Ok(home.join("work/demo-app"))
        );
        assert_eq!(
            expand_home_path(Path::new("~"), Some(home)),
            Ok(home.to_path_buf())
        );
        assert_eq!(
            expand_home_path(Path::new("/srv/data"), Some(home)),
            Ok(PathBuf::from("/srv/data"))
        );
        assert_eq!(
            expand_home_path(Path::new("src"), Some(home)),
            Ok(PathBuf::from("src"))
        );
        assert_eq!(
            expand_home_path(Path::new("~other/work"), Some(home)),
            Ok(PathBuf::from("~other/work"))
        );
        assert!(expand_home_path(Path::new("~/work"), None).is_err());
        assert!(expand_home_path(Path::new("~/work"), Some(Path::new(""))).is_err());
    }

    #[test]
    fn resolve_project_repo_root_expands_cloud_local_dir_and_repo_paths() {
        let home = Path::new("/home/u");
        let cloud_home_mount = sample_record(
            "/home/u/.bot-swarm/projects/proj_demo",
            None,
            vec![ContextMountSpec::LocalDir {
                path: PathBuf::from("~/work/demo-app"),
                label: None,
            }],
        );
        assert_eq!(
            resolve_project_repo_root(&cloud_home_mount, Some(home)),
            Some(home.join("work/demo-app"))
        );
        assert_eq!(resolve_project_repo_root(&cloud_home_mount, None), None);

        let cloud_rel_mount = sample_record(
            "/home/u/.bot-swarm/projects/proj_demo",
            None,
            vec![ContextMountSpec::LocalDir {
                path: PathBuf::from("docs"),
                label: None,
            }],
        );
        assert_eq!(
            resolve_project_repo_root(&cloud_rel_mount, Some(home)),
            Some(PathBuf::from("/home/u/.bot-swarm/projects/proj_demo/docs"))
        );

        let home_repo_path = sample_record(
            "/home/u/work/demo-app/.bot-swarm",
            Some("~/work/demo-app"),
            Vec::new(),
        );
        assert_eq!(
            resolve_project_repo_root(&home_repo_path, Some(home)),
            Some(home.join("work/demo-app"))
        );
    }
}
