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

    fn host_env(&self, name: &str) -> Option<String> {
        std::env::var(name).ok()
    }
}
