//! Production [`ExtensionHost`]: read-only lookups on the real machine.

use std::path::{Path, PathBuf};

use crate::contract::ExtensionHost;

/// Symlink that `xcode-select` maintains to the active developer directory on macOS.
const XCODE_SELECT_LINK: &str = "/var/db/xcode_select_link";
/// Developer directory of the standalone Command Line Tools on macOS.
const COMMAND_LINE_TOOLS_DIR: &str = "/Library/Developer/CommandLineTools";

/// Looks things up on the host with the search path the runtime uses for CLI binaries.
#[derive(Debug, Clone, Default)]
pub struct SystemExtensionHost {
    search_path: Vec<PathBuf>,
}

impl SystemExtensionHost {
    /// Creates a host that finds executables in `search_path` (in order).
    pub fn new(search_path: Vec<PathBuf>) -> Self {
        Self { search_path }
    }
}

impl ExtensionHost for SystemExtensionHost {
    fn find_host_binary(&self, name: &str) -> Option<PathBuf> {
        use std::os::unix::fs::PermissionsExt;
        self.search_path.iter().find_map(|dir| {
            let candidate = dir.join(name);
            let meta = std::fs::metadata(&candidate).ok()?;
            (meta.is_file() && meta.permissions().mode() & 0o111 != 0).then_some(candidate)
        })
    }

    fn developer_dir(&self) -> Option<PathBuf> {
        if !cfg!(target_os = "macos") {
            return None;
        }
        // Reading the link does not start a process (unlike `xcode-select -p`).
        if let Ok(target) = std::fs::canonicalize(XCODE_SELECT_LINK) {
            if target.is_dir() {
                return Some(target);
            }
        }
        let clt = PathBuf::from(COMMAND_LINE_TOOLS_DIR);
        clt.is_dir().then_some(clt)
    }

    fn is_dir(&self, path: &Path) -> bool {
        path.is_dir()
    }

    fn is_file(&self, path: &Path) -> bool {
        path.is_file()
    }

    fn path_exists(&self, path: &Path) -> bool {
        path.exists()
    }

    fn resolve_path(&self, path: &Path) -> PathBuf {
        std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
    }

    fn host_env(&self, name: &str) -> Option<String> {
        std::env::var(name).ok()
    }

    fn git_common_dir(&self, workspace: &Path) -> Option<PathBuf> {
        let dot_git = workspace.join(".git");
        if dot_git.is_dir() {
            return std::fs::canonicalize(&dot_git).ok();
        }
        // A linked worktree: `.git` is a file `gitdir: <main>/.git/worktrees/<name>`, and that
        // directory's `commondir` file points back to the main repository's `.git`.
        let pointer = std::fs::read_to_string(&dot_git).ok()?;
        let git_dir = pointer.lines().next()?.strip_prefix("gitdir:")?.trim();
        let git_dir = workspace.join(git_dir);
        let common = std::fs::read_to_string(git_dir.join("commondir")).ok()?;
        let common = std::fs::canonicalize(git_dir.join(common.trim())).ok()?;
        common.is_dir().then_some(common)
    }
}

/// The common git directory of the project repository at `repo`, for
/// [`crate::SessionSecurityContext::trusted_git_common_dir`].
///
/// `repo` comes from Core's project record (the user chose it), not from the agent. Only a real
/// `<repo>/.git` directory counts: a `.git` file or a symbolic link could have been written by
/// an agent in an earlier session that ran in the repository, so neither is followed.
pub fn trusted_git_common_dir(repo: &Path) -> Option<PathBuf> {
    let dot_git = repo.join(".git");
    let meta = std::fs::symlink_metadata(&dot_git).ok()?;
    if !meta.is_dir() {
        return None;
    }
    std::fs::canonicalize(&dot_git).ok()
}

/// The git common directory of the session's workspace, checked against what Core trusts.
///
/// - `Ok(None)`: the workspace is not a repository.
/// - `Ok(Some(dir))`: `dir` is inside the workspace (the agent can write it anyway), or it is
///   exactly [`crate::SessionSecurityContext::trusted_git_common_dir`].
/// - `Err(reason)`: the workspace's `.git` points somewhere else. The workspace is hostile,
///   and nothing outside it may be granted from that pointer.
pub fn session_git_common_dir(
    ctx: &crate::SessionSecurityContext,
    host: &dyn ExtensionHost,
) -> Result<Option<PathBuf>, String> {
    let Some(claimed) = host.git_common_dir(&ctx.workspace_root) else {
        return Ok(None);
    };
    let claimed = host.resolve_path(&claimed);
    let workspace = host.resolve_path(&ctx.workspace_root);
    if claimed.starts_with(&workspace) {
        return Ok(Some(claimed));
    }
    if let Some(trusted) = &ctx.trusted_git_common_dir {
        if host.resolve_path(trusted) == claimed {
            return Ok(Some(claimed));
        }
    }
    Err(format!(
        "the workspace's `.git` points to `{}`, which is not the project's repository; the \
         repository is not opened",
        claimed.display()
    ))
}
