//! Runtime configuration: filesystem locations, CLI binary discovery, and sandbox path policy.

use bs_sandbox::{canonicalize_best_effort, SandboxSpec};
use bs_storage::AppPaths;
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
        let user_home = std::env::var_os("HOME").map(PathBuf::from);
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
            ".npm-global/bin",
            ".bun/bin",
            ".volta/bin",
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

/// Per-harness CLI state that must stay writable inside the sandbox (login, settings, sessions).
pub(crate) fn harness_state_paths(cli_name: &str, user_home: Option<&Path>) -> Vec<PathBuf> {
    let Some(home) = user_home else {
        return Vec::new();
    };
    match cli_name {
        "claude" => vec![home.join(".claude"), home.join(".claude.json")],
        "codex" => vec![home.join(".codex")],
        "agy" => vec![home.join(".gemini"), home.join(".antigravity")],
        _ => Vec::new(),
    }
}

/// Builds the denied-path list for a CLI sandbox.
///
/// Starts from [`SandboxSpec::default_denied_paths`] (`~/.ssh`, `~/.aws`, `~/.gnupg`,
/// `~/.config/gh`, `~/.bot-swarm/{packages,vault,state.db,bots}`) plus `state.db` WAL files and
/// `node.json` (node identity key). The blanket `~/.bot-swarm/bots` denial is replaced by one
/// denial per *sibling* Bot workspace so the running Bot can still read its own workspace.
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
