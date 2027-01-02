//! Runtime configuration: filesystem locations, CLI binary discovery, and sandbox path policy.

use bs_proto::{PROJECT_SETTINGS_TOML, PROJECT_TOML};
use bs_sandbox::{canonicalize_best_effort, SandboxSpec};
use bs_storage::{AppPaths, ProjectRecord};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

/// Harness used for standalone (bot-less) contractor sessions.
pub const DEFAULT_STANDALONE_HARNESS: &str = "cli:claude";

/// Static configuration of the agent runtime on one node.
#[derive(Debug, Clone)]
pub struct RuntimeConfig {
    /// Bot Swarm home (`~/.bot-swarm`).
    pub bot_swarm_home: PathBuf,
    /// The OS user's home directory (used for default sandbox denials and CLI state dirs).
    pub user_home: Option<PathBuf>,
    /// Unix socket for the embedded Core MCP server. `None` disables the MCP server.
    pub mcp_socket_path: Option<PathBuf>,
    /// Executable that implements `internal-mcp-stdio` (the running app binary).
    pub bot_swarm_bin: PathBuf,
    /// Directories searched (in order) for `claude` / `codex` / `agy`.
    ///
    /// GUI apps on macOS start with a minimal `PATH`, so this list also includes the usual
    /// per-user install locations. It is also exported as `PATH` to the sandboxed CLI.
    pub search_path: Vec<PathBuf>,
    /// Harness for sessions without a Bot.
    pub default_harness: String,
    /// Directory for ephemeral per-turn `mcp.json` files.
    pub mcp_config_dir: PathBuf,
    /// Parent directory for per-session `TMPDIR`s (must be writable inside the sandbox).
    pub session_tmp_root: PathBuf,
}

impl RuntimeConfig {
    /// Production defaults for a node whose Bot Swarm home is `paths`.
    pub fn for_app_paths(paths: &AppPaths) -> Self {
        let user_home = bs_storage::os_user_home();
        let bot_swarm_bin = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("bot-swarm"));
        Self {
            bot_swarm_home: paths.home_dir().to_path_buf(),
            mcp_socket_path: Some(paths.home_dir().join("run").join("mcp.sock")),
            search_path: default_search_path(user_home.as_deref()),
            user_home,
            bot_swarm_bin,
            default_harness: DEFAULT_STANDALONE_HARNESS.to_owned(),
            mcp_config_dir: shared_tmp_root().join("mcp"),
            session_tmp_root: shared_tmp_root().join("sessions"),
        }
    }
}

/// `/private/tmp/bot-swarm-<uid>` on macOS (writable inside the Seatbelt profile), the system
/// temp dir elsewhere.
fn shared_tmp_root() -> PathBuf {
    let user = std::env::var("USER").unwrap_or_else(|_| "user".to_owned());
    let base = if cfg!(target_os = "macos") {
        PathBuf::from("/private/tmp")
    } else {
        std::env::temp_dir()
    };
    base.join(format!("bot-swarm-{}", sanitize_component(&user)))
}

fn sanitize_component(raw: &str) -> String {
    raw.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

/// `PATH` entries from the environment followed by common per-user CLI install locations.
pub fn default_search_path(user_home: Option<&Path>) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = Vec::new();
    if let Some(path) = std::env::var_os("PATH") {
        out.extend(std::env::split_paths(&path));
    }
    if let Some(home) = user_home {
        for rel in [
            ".local/bin",
            ".claude/local",
            ".grok/bin",
            ".npm-global/bin",
            ".bun/bin",
            ".volta/bin",
            // The Node.js that `fnm` gives a new shell. An app that starts from the Finder
            // has no shell `PATH`, and a version manager goes before a system package.
            ".local/share/fnm/aliases/default/bin",
            ".cargo/bin",
            "bin",
        ] {
            out.push(home.join(rel));
        }
    }
    for abs in ["/opt/homebrew/bin", "/usr/local/bin", "/usr/bin", "/bin"] {
        out.push(PathBuf::from(abs));
    }
    dedup_paths(out)
}

pub(crate) fn dedup_paths(paths: Vec<PathBuf>) -> Vec<PathBuf> {
    let mut seen = BTreeSet::new();
    paths
        .into_iter()
        .filter(|p| !p.as_os_str().is_empty() && seen.insert(p.clone()))
        .collect()
}

/// Finds an executable named `name` in `search_path`.
pub fn find_executable(name: &str, search_path: &[PathBuf]) -> Option<PathBuf> {
    use std::os::unix::fs::PermissionsExt;
    search_path.iter().find_map(|dir| {
        let candidate = dir.join(name);
        let meta = std::fs::metadata(&candidate).ok()?;
        (meta.is_file() && meta.permissions().mode() & 0o111 != 0).then_some(candidate)
    })
}

/// Read-only paths a sandboxed CLI needs to execute `binary`: its directory, its symlink
/// target's directory, and — for npm installs (`<prefix>/lib/node_modules/...`) — the npm
/// prefix so `node` and the package are reachable.
pub(crate) fn binary_readable_paths(binary: &Path, user_home: Option<&Path>) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut push_safe = |p: PathBuf| {
        let is_root = p.parent().is_none();
        let is_home = user_home.is_some_and(|h| canonicalize_best_effort(h) == p);
        if !is_root && !is_home {
            out.push(p);
        }
    };
    // Only the binary's own directory: granting its parent (e.g. `~/.local`) would expose
    // unrelated state and overlaps sandbox state roots such as `~/.local/state/nono`.
    if let Some(dir) = binary.parent() {
        push_safe(canonicalize_best_effort(dir));
    }
    let real = canonicalize_best_effort(binary);
    if let Some(dir) = real.parent() {
        push_safe(dir.to_path_buf());
        // npm global installs resolve to `<prefix>/lib/node_modules/<pkg>/...`.
        let mut cursor = dir;
        while let Some(parent) = cursor.parent() {
            if parent.file_name().is_some_and(|n| n == "node_modules") {
                if let Some(lib) = parent.parent() {
                    if let Some(prefix) = lib.parent() {
                        push_safe(prefix.to_path_buf());
                    }
                }
                break;
            }
            cursor = parent;
        }
    }
    dedup_paths(out)
}

/// Paths inside `root` to deny so that every path in `keep` stays reachable.
///
/// Not every sandbox backend can deny a folder and still allow a path inside it (nono and
/// Landlock refuse that). So a deny entry that contains a path the session needs is listed
/// child by child: on the way from `root` down to each kept path, every other child is denied.
/// Symbolic links are skipped, because access through a link is checked at its target. A
/// folder that cannot be listed is denied whole (fail closed).
///
/// `root` and `keep` must be canonical. Children created after this call are not listed, so
/// the caller also passes `root` to the security kernel as a deny root
/// (`bs_security::BaseGrants::deny_roots`): no grant can then open a part of it.
pub(crate) fn carve_deny(root: &Path, keep: &[PathBuf]) -> Vec<PathBuf> {
    let inner: Vec<PathBuf> = keep
        .iter()
        .filter(|k| k.starts_with(root))
        .cloned()
        .collect();
    if inner.is_empty() {
        return vec![root.to_path_buf()];
    }
    if inner.iter().any(|k| k == root) {
        return Vec::new();
    }
    let entries = match std::fs::read_dir(root) {
        Ok(entries) => entries,
        // Nothing there yet, so nothing to deny.
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Vec::new(),
        Err(_) => return vec![root.to_path_buf()],
    };
    let mut out = Vec::new();
    for entry in entries {
        let Ok(entry) = entry else {
            return vec![root.to_path_buf()];
        };
        if entry.file_type().is_ok_and(|t| t.is_symlink()) {
            continue;
        }
        out.extend(carve_deny(&root.join(entry.file_name()), &inner));
    }
    out
}

/// The Bot Swarm home (`~/.bot-swarm`), denied as a whole except the paths in `keep` and the
/// Core MCP socket file.
///
/// `keep` is what the runtime itself grants the session: its workspace, its readable and
/// writable paths, its broker socket directory. The run directory (`run/`: the admin socket,
/// other sessions' gateways and SSH agents) and every other part stay denied.
pub(crate) fn bot_swarm_home_denies(config: &RuntimeConfig, keep: &[PathBuf]) -> Vec<PathBuf> {
    let root = canonicalize_best_effort(&config.bot_swarm_home);
    let keep: Vec<PathBuf> = keep
        .iter()
        .chain(config.mcp_socket_path.as_ref())
        .map(|p| canonicalize_best_effort(p))
        .collect();
    carve_deny(&root, &keep)
}

/// The parts of a Project's own folder in the Bot Swarm home (`<home>/projects/<id>/`) that a
/// session running in that Project may use.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct ProjectHomeGrants {
    /// `context/`: shared Project knowledge, read and written by the Project's Bots.
    /// `project.settings.toml`: the Project's name, icon and Bots, which its Bots may change.
    pub writable: Vec<PathBuf>,
    /// `workflows/` and `project.toml`: config. Changes go through Core (`workflow_define`, the
    /// config trust flow), so the session may only read them.
    pub readable: Vec<PathBuf>,
    /// A repository-backed Project's protected `project.toml`: the session may write in the
    /// repository, but never this file.
    pub write_denied: Vec<PathBuf>,
}

/// What a session in `project` gets of `<home>/projects/<project_id>/`, the folder of a
/// cloud-anchored Project. Everything else there (`context-cache/`, `worktrees/`, `bots/`) and
/// every other Project stays denied with the rest of the home ([`bot_swarm_home_denies`]).
///
/// The caller decides that the session may work in the Project (for a global Bot: the Project
/// attaches it). Nothing is granted for a repository-backed Project: its config lives in the
/// repository, which the session reaches as its workspace. Its protected `project.toml` is
/// write-denied there; its `project.settings.toml` stays writable.
///
/// A missing `project.settings.toml` is written from the stored settings first, so the single
/// file grant has a file to grant.
pub(crate) fn project_home_grants(
    config: &RuntimeConfig,
    project: &ProjectRecord,
) -> ProjectHomeGrants {
    if project.repo_path.is_some() {
        let project_toml = Path::new(&project.anchor_path).join(PROJECT_TOML);
        return ProjectHomeGrants {
            write_denied: vec![project_toml],
            ..ProjectHomeGrants::default()
        };
    }
    let Ok(dir) = AppPaths::new(&config.bot_swarm_home).project_dir(&project.project_id) else {
        return ProjectHomeGrants::default();
    };
    if !dir.is_dir() {
        return ProjectHomeGrants::default();
    }
    let context = dir.join("context");
    if let Err(err) = std::fs::create_dir_all(&context) {
        tracing::warn!(path = %context.display(), error = %err, "could not create the project context folder");
    }
    let mut grants = ProjectHomeGrants::default();
    if context.is_dir() {
        grants.writable.push(context);
    }
    let workflows = dir.join("workflows");
    if workflows.is_dir() {
        grants.readable.push(workflows);
    }
    let project_toml = dir.join(PROJECT_TOML);
    if project_toml.is_file() {
        grants.readable.push(project_toml);
    }
    let settings = dir.join(PROJECT_SETTINGS_TOML);
    if !settings.exists() {
        let written = toml::to_string_pretty(&project.manifest.settings())
            .map_err(|err| err.to_string())
            .and_then(|raw| std::fs::write(&settings, raw).map_err(|err| err.to_string()));
        if let Err(err) = written {
            tracing::warn!(path = %settings.display(), error = %err, "could not write the project settings file");
        }
    }
    if settings.is_file() {
        grants.writable.push(settings);
    }
    grants
}

/// Builds the denied-path list for a CLI sandbox.
///
/// Starts from [`SandboxSpec::default_denied_paths`] (`~/.ssh`, `~/.aws`, `~/.gnupg`,
/// `~/.config/gh`, `~/.bot-swarm/{packages,vault,state.db,bots}`) plus `state.db` WAL files,
/// `node.json` (node identity key) and the admin socket. The blanket `~/.bot-swarm/bots` denial
/// is replaced by one denial per *sibling* Bot workspace so the running Bot can still read its
/// own workspace.
///
/// These are always listed, even before they exist. The rest of the Bot Swarm home is added
/// by [`bot_swarm_home_denies`] once the session's own paths are known.
pub(crate) fn denied_paths_for_bot(
    config: &RuntimeConfig,
    own_bot_workspace: Option<&Path>,
    workspace_root: &Path,
    all_bot_workspaces: &[PathBuf],
) -> Vec<PathBuf> {
    let home = config
        .user_home
        .clone()
        .unwrap_or_else(|| PathBuf::from("/nonexistent-home"));
    let bs_home = &config.bot_swarm_home;
    let bots_dir = bs_home.join("bots");
    let own = own_bot_workspace.map(canonicalize_best_effort);
    let root = canonicalize_best_effort(workspace_root);

    let mut denied: Vec<PathBuf> = SandboxSpec::default_denied_paths(&home, bs_home)
        .into_iter()
        .filter(|p| p != &bots_dir)
        .collect();
    denied.push(bs_home.join("state.db-wal"));
    denied.push(bs_home.join("state.db-shm"));
    denied.push(bs_home.join("node.json"));
    denied.push(bs_home.join("run").join("admin.sock"));

    let mut siblings: Vec<PathBuf> = all_bot_workspaces.to_vec();
    if let Ok(entries) = std::fs::read_dir(&bots_dir) {
        for entry in entries.flatten() {
            if entry.file_type().is_ok_and(|t| t.is_dir()) {
                siblings.push(entry.path());
            }
        }
    }
    for sib in siblings {
        let sib = canonicalize_best_effort(&sib);
        let is_own = own.as_ref().is_some_and(|o| o == &sib);
        // Never deny an ancestor of (or the) workspace root: the sandbox would refuse it.
        if is_own || root.starts_with(&sib) {
            continue;
        }
        denied.push(sib);
    }
    dedup_paths(denied)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn denied_paths_keep_own_bot_and_deny_siblings() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let home = tmp.path().join("home");
        let bs_home = home.join(".bot-swarm");
        let own = bs_home.join("bots").join("main");
        let sibling = bs_home.join("bots").join("reviewer");
        std::fs::create_dir_all(&own).expect("own");
        std::fs::create_dir_all(&sibling).expect("sibling");
        let config = RuntimeConfig {
            bot_swarm_home: bs_home.clone(),
            user_home: Some(home.clone()),
            mcp_socket_path: None,
            bot_swarm_bin: PathBuf::from("/bin/echo"),
            search_path: Vec::new(),
            default_harness: DEFAULT_STANDALONE_HARNESS.to_owned(),
            mcp_config_dir: tmp.path().join("mcp"),
            session_tmp_root: tmp.path().join("sess"),
        };
        let denied = denied_paths_for_bot(&config, Some(&own), &own, &[]);
        let own_c = canonicalize_best_effort(&own);
        let sib_c = canonicalize_best_effort(&sibling);
        assert!(
            denied.contains(&sib_c),
            "sibling bot must be denied: {denied:?}"
        );
        assert!(
            !denied.iter().any(|d| own_c.starts_with(d)),
            "own workspace must stay reachable"
        );
        assert!(denied.contains(&home.join(".ssh")));
        assert!(denied.contains(&home.join(".aws")));
        assert!(denied.contains(&home.join(".gnupg")));
        assert!(denied.contains(&bs_home.join("packages")));
    }

    /// Review-3 S-H4: the Bot Swarm home is denied as a whole; only the session's own paths
    /// stay reachable, never `run/` with the admin socket and other sessions' brokers.
    #[test]
    fn bot_swarm_home_is_denied_except_the_sessions_own_paths() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let home = tmp.path().join("home");
        let bs = home.join(".bot-swarm");
        let own_bot = bs.join("bots").join("main");
        let own_socks = bs.join("run").join("s").join("mine");
        let provider = bs.join("providers").join("claude").join("config");
        for dir in [
            &own_bot,
            &own_socks,
            &bs.join("run").join("s").join("other"),
            &bs.join("bots").join("reviewer"),
            &bs.join("providers").join("codex"),
            &provider,
            &bs.join("logs"),
            &bs.join("vault"),
        ] {
            std::fs::create_dir_all(dir).expect("dir");
        }
        for file in ["run/admin.sock", "run/mcp.sock", "state.db"] {
            std::fs::write(bs.join(file), "").expect("file");
        }
        std::os::unix::fs::symlink(&own_bot, bs.join("link-to-own")).expect("symlink");
        let config = RuntimeConfig {
            bot_swarm_home: bs.clone(),
            user_home: Some(home.clone()),
            mcp_socket_path: Some(bs.join("run").join("mcp.sock")),
            bot_swarm_bin: PathBuf::from("/bin/echo"),
            search_path: Vec::new(),
            default_harness: DEFAULT_STANDALONE_HARNESS.to_owned(),
            mcp_config_dir: tmp.path().join("mcp"),
            session_tmp_root: tmp.path().join("sess"),
        };
        let keep = vec![own_bot.clone(), own_socks.clone(), provider.clone()];
        let denied = bot_swarm_home_denies(&config, &keep);
        let c = |p: &Path| canonicalize_best_effort(p);
        for path in [
            "run/admin.sock",
            "run/s/other",
            "bots/reviewer",
            "providers/codex",
            "logs",
            "vault",
            "state.db",
        ] {
            assert!(
                denied.contains(&c(&bs.join(path))),
                "{path} must be denied: {denied:?}"
            );
        }
        for reachable in [&own_bot, &own_socks, &provider, &bs.join("run/mcp.sock")] {
            let reachable = c(reachable);
            assert!(
                !denied
                    .iter()
                    .any(|d| reachable.starts_with(d) || d.starts_with(&reachable)),
                "{} must stay reachable: {denied:?}",
                reachable.display()
            );
        }

        // Nothing of the session inside it: the whole home is denied.
        assert_eq!(carve_deny(&c(&bs), &[c(&home.join("work"))]), vec![c(&bs)]);
        // Kept as a whole: nothing to deny.
        assert!(carve_deny(&c(&bs), &[c(&bs)]).is_empty());
    }

    fn project_record(id: &str, repo_path: Option<&str>) -> ProjectRecord {
        ProjectRecord {
            project_id: bs_proto::ProjectId::new(id),
            name: "Mine".to_owned(),
            anchor_path: String::new(),
            repo_path: repo_path.map(str::to_owned),
            manifest: bs_proto::ProjectManifest {
                project_id: bs_proto::ProjectId::new(id),
                name: "Mine".to_owned(),
                icon: None,
                bots: vec![bs_proto::BotId::new("bot_main")],
                context: Vec::new(),
            },
            trust_status: bs_storage::StoredTrustStatus::Trusted,
            updated_at_ms: 0,
        }
    }

    /// A session in a Project reaches that Project's `context/` and `project.settings.toml`
    /// (read-write), `workflows/` and `project.toml` (read-only) inside the denied Bot Swarm
    /// home, and nothing else there: not other Projects, not its own `context-cache/`,
    /// `worktrees/` or old Bot folders.
    #[test]
    fn a_session_reaches_only_its_own_projects_context_and_workflows() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let home = tmp.path().join("home");
        let bs = home.join(".bot-swarm");
        let own_bot = bs.join("bots").join("main");
        let mine = bs.join("projects").join("proj_mine");
        let other = bs.join("projects").join("proj_other");
        for dir in [
            &own_bot,
            &bs.join("bots").join("reviewer"),
            &mine.join("workflows"),
            &mine.join("context-cache"),
            &mine.join("worktrees"),
            &mine.join("bots").join("legacy"),
            &other.join("context"),
            &other.join("workflows"),
        ] {
            std::fs::create_dir_all(dir).expect("dir");
        }
        std::fs::write(mine.join("project.toml"), "project_id = \"proj_mine\"\n").expect("toml");
        std::fs::write(other.join("project.toml"), "").expect("toml");
        let config = RuntimeConfig {
            bot_swarm_home: bs.clone(),
            user_home: Some(home.clone()),
            mcp_socket_path: None,
            bot_swarm_bin: PathBuf::from("/bin/echo"),
            search_path: Vec::new(),
            default_harness: DEFAULT_STANDALONE_HARNESS.to_owned(),
            mcp_config_dir: tmp.path().join("mcp"),
            session_tmp_root: tmp.path().join("sess"),
        };

        let grants = project_home_grants(&config, &project_record("proj_mine", None));
        assert_eq!(
            grants.writable,
            vec![mine.join("context"), mine.join("project.settings.toml")],
            "context and the settings file are made and writable"
        );
        let settings: bs_proto::ProjectSettings = toml::from_str(
            &std::fs::read_to_string(mine.join("project.settings.toml")).expect("settings"),
        )
        .expect("parse");
        assert_eq!(settings.name, "Mine", "the stored settings are written");
        assert_eq!(settings.bots, vec![bs_proto::BotId::new("bot_main")]);
        assert_eq!(
            grants.readable,
            vec![mine.join("workflows"), mine.join("project.toml")],
            "workflows and project.toml are read-only"
        );

        let keep: Vec<PathBuf> = std::iter::once(own_bot.clone())
            .chain(grants.writable.iter().cloned())
            .chain(grants.readable.iter().cloned())
            .collect();
        let denied = bot_swarm_home_denies(&config, &keep);
        let c = |p: &Path| canonicalize_best_effort(p);
        let is_denied = |p: &Path| denied.iter().any(|d| c(p).starts_with(d));
        for reachable in [
            mine.join("context"),
            mine.join("project.settings.toml"),
            mine.join("workflows"),
            mine.join("project.toml"),
            own_bot.clone(),
        ] {
            assert!(
                !is_denied(&reachable),
                "{} must stay reachable: {denied:?}",
                reachable.display()
            );
        }
        for blocked in [
            other.clone(),
            other.join("context"),
            mine.join("context-cache"),
            mine.join("worktrees"),
            mine.join("bots").join("legacy"),
            bs.join("bots").join("reviewer"),
        ] {
            assert!(
                is_denied(&blocked),
                "{} must be denied: {denied:?}",
                blocked.display()
            );
        }

        // No grant at all for an unknown, a repository-backed or an invalid Project.
        for project in [
            project_record("proj_missing", None),
            project_record("..", None),
        ] {
            assert_eq!(
                project_home_grants(&config, &project),
                ProjectHomeGrants::default()
            );
        }
        // A repository-backed Project: nothing in the home, and its protected `project.toml`
        // (in the writable repository) is write-denied. The settings file next to it is not.
        let repo_project = ProjectRecord {
            anchor_path: "/repo/.bot-swarm".to_owned(),
            ..project_record("proj_repo", Some("/repo"))
        };
        assert_eq!(
            project_home_grants(&config, &repo_project),
            ProjectHomeGrants {
                write_denied: vec![PathBuf::from("/repo/.bot-swarm/project.toml")],
                ..ProjectHomeGrants::default()
            }
        );
        // The denial of other Projects holds with nothing of a Project kept.
        let none = bot_swarm_home_denies(&config, std::slice::from_ref(&own_bot));
        assert!(none.iter().any(|d| c(&mine).starts_with(d)), "{none:?}");
    }

    #[test]
    fn find_executable_respects_search_order() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().expect("tempdir");
        let a = tmp.path().join("a");
        let b = tmp.path().join("b");
        std::fs::create_dir_all(&a).expect("a");
        std::fs::create_dir_all(&b).expect("b");
        let not_exec = a.join("claude");
        std::fs::write(&not_exec, "x").expect("write");
        let exec = b.join("claude");
        std::fs::write(&exec, "#!/bin/sh\n").expect("write");
        std::fs::set_permissions(&exec, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        assert_eq!(find_executable("claude", &[a, b]), Some(exec));
        assert_eq!(find_executable("codex", &[tmp.path().to_path_buf()]), None);
    }
}
