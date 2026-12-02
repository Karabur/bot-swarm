//! Bot Swarm-owned SSH keys, kept in the vault in three scopes: global, per project, per Bot.
//!
//! A Bot can use the key of its own scope, the key of its project and the global key. It never
//! reads any of them: the private key leaves the vault only to be loaded into a per-session
//! [`crate::ssh_agent::SshAgentBroker`], outside the sandbox.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;

use bs_proto::{BotId, ProjectId};
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use crate::store::{SecretStore, VaultError};

/// Who owns an SSH key.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "scope", rename_all = "snake_case")]
pub enum SshKeyScope {
    /// One key for every Bot on this node.
    Global,
    /// One key for every Bot of a project.
    Project {
        /// The project.
        project_id: ProjectId,
    },
    /// The key of one Bot.
    Bot {
        /// The Bot's project, if it has one.
        project_id: Option<ProjectId>,
        /// The Bot.
        bot_id: BotId,
    },
}

impl SshKeyScope {
    /// Vault name of the private key.
    pub fn private_secret_name(&self) -> String {
        format!("ssh.key.{}", self.suffix())
    }

    /// Vault name of the public record (public key line and fingerprint).
    pub fn public_secret_name(&self) -> String {
        format!("ssh.pub.{}", self.suffix())
    }

    /// Short label for notices and Settings, for example `project proj_app`.
    pub fn label(&self) -> String {
        match self {
            Self::Global => "global".to_owned(),
            Self::Project { project_id } => format!("project {}", project_id.as_str()),
            Self::Bot { bot_id, .. } => format!("Bot {}", bot_id.as_str()),
        }
    }

    pub(crate) fn suffix(&self) -> String {
        match self {
            Self::Global => "global".to_owned(),
            Self::Project { project_id } => format!("project.{}", clean(project_id.as_str())),
            Self::Bot { project_id, bot_id } => format!(
                "bot.{}.{}",
                project_id
                    .as_ref()
                    .map(|p| clean(p.as_str()))
                    .unwrap_or_else(|| "_".to_owned()),
                clean(bot_id.as_str())
            ),
        }
    }

    /// The scopes a session may use, most specific first: its Bot, its project, global.
    pub fn for_session(project_id: Option<&ProjectId>, bot_id: Option<&BotId>) -> Vec<Self> {
        let mut scopes = Vec::new();
        if let Some(bot_id) = bot_id {
            scopes.push(Self::Bot {
                project_id: project_id.cloned(),
                bot_id: bot_id.clone(),
            });
        }
        if let Some(project_id) = project_id {
            scopes.push(Self::Project {
                project_id: project_id.clone(),
            });
        }
        scopes.push(Self::Global);
        scopes
    }
}

/// Keeps only characters that are safe in a vault secret name.
fn clean(raw: &str) -> String {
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

/// The public side of a stored key. Safe to show and to copy.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SshKeyInfo {
    /// Owner of the key.
    pub scope: SshKeyScope,
    /// OpenSSH public key line (`ssh-ed25519 AAAA… comment`).
    pub public_key: String,
    /// Fingerprint (`SHA256:…`).
    pub fingerprint: String,
}

/// Creates, lists and deletes Bot Swarm-owned SSH keys in a [`SecretStore`].
#[derive(Clone)]
pub struct SshKeyStore {
    store: Arc<dyn SecretStore>,
    ssh_keygen: PathBuf,
}

impl SshKeyStore {
    /// Creates a key store on top of `store`, using the system `ssh-keygen`.
    pub fn new(store: Arc<dyn SecretStore>) -> Self {
        Self {
            store,
            ssh_keygen: system_binary("ssh-keygen"),
        }
    }

    /// Generates a new ed25519 key for `scope` and replaces any existing one.
    ///
    /// The private key exists as a file only for the moment `ssh-keygen` needs, inside a
    /// private (`0700`) temp directory that is removed afterwards.
    pub fn generate(&self, scope: &SshKeyScope) -> Result<SshKeyInfo, VaultError> {
        let dir = PrivateTempDir::create()?;
        let key_path = dir.path().join("key");
        let comment = format!("bot-swarm:{}", scope.suffix());
        let output = Command::new(&self.ssh_keygen)
            .args(["-q", "-t", "ed25519", "-N", "", "-C", &comment, "-f"])
            .arg(&key_path)
            .stdin(Stdio::null())
            .output()
            .map_err(|e| backend(format!("could not run ssh-keygen: {e}")))?;
        if !output.status.success() {
            return Err(backend(format!(
                "ssh-keygen failed: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            )));
        }
        let private_key = Zeroizing::new(
            std::fs::read_to_string(&key_path)
                .map_err(|e| backend(format!("could not read the generated key: {e}")))?,
        );
        let public_key = std::fs::read_to_string(key_path.with_extension("pub"))
            .map_err(|e| backend(format!("could not read the generated public key: {e}")))?
            .trim()
            .to_owned();
        let fingerprint = self.fingerprint(&key_path.with_extension("pub"))?;

        self.store
            .put_secret(&scope.private_secret_name(), private_key)?;
        self.store.put_secret(
            &scope.public_secret_name(),
            Zeroizing::new(format!("{public_key}\n{fingerprint}")),
        )?;
        Ok(SshKeyInfo {
            scope: scope.clone(),
            public_key,
            fingerprint,
        })
    }

    /// The public side of the key of `scope`, or `None` when the scope has no key.
    pub fn info(&self, scope: &SshKeyScope) -> Result<Option<SshKeyInfo>, VaultError> {
        let record = match self.store.get_secret(&scope.public_secret_name()) {
            Ok(record) => record,
            Err(VaultError::SecretNotFound(_)) => return Ok(None),
            Err(err) => return Err(err),
        };
        let mut lines = record.lines();
        let public_key = lines.next().unwrap_or_default().trim().to_owned();
        let fingerprint = lines.next().unwrap_or_default().trim().to_owned();
        if public_key.is_empty() {
            return Ok(None);
        }
        Ok(Some(SshKeyInfo {
            scope: scope.clone(),
            public_key,
            fingerprint,
        }))
    }

    /// The keys a session of this project and Bot may use: its Bot's, its project's, the global.
    pub fn keys_for_session(
        &self,
        project_id: Option<&ProjectId>,
        bot_id: Option<&BotId>,
    ) -> Result<Vec<SshKeyInfo>, VaultError> {
        let mut keys = Vec::new();
        for scope in SshKeyScope::for_session(project_id, bot_id) {
            if let Some(info) = self.info(&scope)? {
                keys.push(info);
            }
        }
        Ok(keys)
    }

    /// The private key stored under vault name `private_secret_name`.
    ///
    /// Only for loading into an [`crate::ssh_agent::SshAgentBroker`]. Never pass the value to a
    /// sandboxed process, a log or an argument list.
    pub fn private_key(&self, private_secret_name: &str) -> Result<Zeroizing<String>, VaultError> {
        if !private_secret_name.starts_with("ssh.key.") {
            return Err(VaultError::InvalidSecretName(
                private_secret_name.to_owned(),
            ));
        }
        self.store.get_secret(private_secret_name)
    }

    /// Deletes the key of `scope`. Deleting a scope without a key is not an error.
    pub fn delete(&self, scope: &SshKeyScope) -> Result<(), VaultError> {
        for name in [scope.private_secret_name(), scope.public_secret_name()] {
            match self.store.delete_secret(&name) {
                Ok(()) | Err(VaultError::SecretNotFound(_)) => {}
                Err(err) => return Err(err),
            }
        }
        Ok(())
    }

    fn fingerprint(&self, public_key_path: &Path) -> Result<String, VaultError> {
        let output = Command::new(&self.ssh_keygen)
            .arg("-lf")
            .arg(public_key_path)
            .stdin(Stdio::null())
            .output()
            .map_err(|e| backend(format!("could not run ssh-keygen: {e}")))?;
        // Output: `256 SHA256:<hash> <comment> (ED25519)`.
        String::from_utf8_lossy(&output.stdout)
            .split_whitespace()
            .find(|part| part.starts_with("SHA256:"))
            .map(ToOwned::to_owned)
            .ok_or_else(|| backend("ssh-keygen printed no fingerprint".to_owned()))
    }
}

fn backend(message: String) -> VaultError {
    VaultError::Backend(message)
}

/// `/usr/bin/<name>` when it exists (the OpenSSH that ships with the system), else `<name>`
/// from `PATH`.
pub(crate) fn system_binary(name: &str) -> PathBuf {
    let system = Path::new("/usr/bin").join(name);
    if system.is_file() {
        system
    } else {
        PathBuf::from(name)
    }
}

/// A `0700` directory under the system temp directory, removed on drop.
struct PrivateTempDir(PathBuf);

impl PrivateTempDir {
    fn create() -> Result<Self, VaultError> {
        use std::os::unix::fs::DirBuilderExt;
        let path = std::env::temp_dir().join(format!(
            "bs-sshkey-{}",
            ulid::Ulid::new().to_string().to_lowercase()
        ));
        std::fs::DirBuilder::new()
            .mode(0o700)
            .create(&path)
            .map_err(|e| backend(format!("could not create a private temp directory: {e}")))?;
        Ok(Self(path))
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for PrivateTempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::InMemorySecretStore;
    use anyhow::Result;

    #[test]
    fn session_sees_its_bot_project_and_global_keys_only() -> Result<()> {
        let store: Arc<dyn SecretStore> = Arc::new(InMemorySecretStore::new());
        let keys = SshKeyStore::new(Arc::clone(&store));
        let project = ProjectId::new("proj_app");
        let other_project = ProjectId::new("proj_other");
        let bot = BotId::new("bot_main");
        let other_bot = BotId::new("bot_reviewer");
        let bot_scope = SshKeyScope::Bot {
            project_id: Some(project.clone()),
            bot_id: bot.clone(),
        };

        assert!(keys
            .keys_for_session(Some(&project), Some(&bot))?
            .is_empty());

        let global = keys.generate(&SshKeyScope::Global)?;
        let project_key = keys.generate(&SshKeyScope::Project {
            project_id: project.clone(),
        })?;
        let bot_key = keys.generate(&bot_scope)?;
        keys.generate(&SshKeyScope::Project {
            project_id: other_project,
        })?;
        keys.generate(&SshKeyScope::Bot {
            project_id: Some(project.clone()),
            bot_id: other_bot,
        })?;

        assert!(global.public_key.starts_with("ssh-ed25519 "));
        assert!(global.fingerprint.starts_with("SHA256:"));
        let visible = keys.keys_for_session(Some(&project), Some(&bot))?;
        assert_eq!(
            visible
                .iter()
                .map(|k| k.fingerprint.clone())
                .collect::<Vec<_>>(),
            vec![
                bot_key.fingerprint.clone(),
                project_key.fingerprint.clone(),
                global.fingerprint.clone()
            ],
            "most specific first, and nothing from another Bot or project"
        );

        let private = keys.private_key(&bot_scope.private_secret_name())?;
        assert!(private.contains("OPENSSH PRIVATE KEY"));
        assert!(keys.private_key("cli.claude.oauth_token").is_err());

        keys.delete(&bot_scope)?;
        assert!(keys.info(&bot_scope)?.is_none());
        keys.delete(&bot_scope)?;
        assert_eq!(keys.keys_for_session(Some(&project), Some(&bot))?.len(), 2);
        Ok(())
    }
}
