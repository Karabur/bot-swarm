//! The runtime's [`ExtensionHost`]: host lookups plus references to the vault secrets a session
//! may use. It hands out names and public labels only, never secret values.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use bs_security::{
    ExtensionHost, SecretRef, SessionSecurityContext, SystemExtensionHost, SECRET_KIND_SSH_KEY,
};
use bs_vault::SshKeyStore;

/// Production extension host of one node.
pub struct RuntimeExtensionHost {
    system: SystemExtensionHost,
    ssh_keys: Option<Arc<SshKeyStore>>,
}

impl RuntimeExtensionHost {
    /// Creates the host. Without `ssh_keys` no session has an SSH key.
    pub fn new(search_path: Vec<PathBuf>, ssh_keys: Option<Arc<SshKeyStore>>) -> Self {
        Self {
            system: SystemExtensionHost::new(search_path),
            ssh_keys,
        }
    }
}

impl ExtensionHost for RuntimeExtensionHost {
    fn find_host_binary(&self, name: &str) -> Option<PathBuf> {
        self.system.find_host_binary(name)
    }

    fn developer_dir(&self) -> Option<PathBuf> {
        self.system.developer_dir()
    }

    fn is_dir(&self, path: &Path) -> bool {
        self.system.is_dir(path)
    }

    fn is_file(&self, path: &Path) -> bool {
        self.system.is_file(path)
    }

    fn host_env(&self, name: &str) -> Option<String> {
        self.system.host_env(name)
    }

    fn git_common_dir(&self, workspace: &Path) -> Option<PathBuf> {
        self.system.git_common_dir(workspace)
    }

    fn secret_refs(&self, kind: &str, ctx: &SessionSecurityContext) -> Vec<SecretRef> {
        if kind != SECRET_KIND_SSH_KEY {
            return Vec::new();
        }
        let Some(keys) = &self.ssh_keys else {
            return Vec::new();
        };
        // The Bot's own key, its project's key and the global key: nothing else.
        match keys.keys_for_session(ctx.project_id.as_ref(), ctx.bot_id.as_ref()) {
            Ok(infos) => infos
                .into_iter()
                .map(|info| SecretRef {
                    name: info.scope.private_secret_name(),
                    label: format!("{} ({})", info.scope.label(), info.fingerprint),
                })
                .collect(),
            Err(err) => {
                tracing::warn!(error = %err, "could not list SSH keys for the session");
                Vec::new()
            }
        }
    }
}
