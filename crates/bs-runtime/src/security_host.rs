//! The runtime's [`ExtensionHost`]: host lookups plus references to the secrets a session may
//! use. It hands out names and public labels only, never secret values.

use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

use bs_security::{
    ExtensionHost, SecretOwner, SecretRef, SessionSecurityContext, SystemExtensionHost,
    GH_EXTENSION_ID, SECRET_KIND_GITHUB_TOKEN, SECRET_KIND_GIT_HTTPS, SECRET_KIND_SSH_KEY,
};
use bs_vault::{GithubTokenStore, SshKeyScope, SshKeyStore, USER_GH_LOGIN_SECRET};

/// Git host that a GitHub token serves over HTTPS.
const GITHUB_GIT_HOST: &str = "github.com";

/// Production extension host of one node.
pub struct RuntimeExtensionHost {
    system: SystemExtensionHost,
    ssh_keys: Option<Arc<SshKeyStore>>,
    github_tokens: Option<Arc<GithubTokenStore>>,
    /// The user's own `gh` config directory (for the account name of the user's login).
    user_gh_config_dir: Option<PathBuf>,
    /// The user's own SSH keys that Bots may use. The executor refreshes it before each turn.
    linked_ssh_keys: Arc<RwLock<Vec<bs_security::LinkedSshKey>>>,
    /// The secret store, for the secrets of package sandbox extensions.
    secret_store: Option<Arc<dyn bs_vault::SecretStore>>,
}

/// Prefix of a secret kind that names one extension secret, for example `vault:linear`.
pub const EXTENSION_SECRET_KIND_PREFIX: &str = "vault:";
/// Prefix of the vault names of extension secrets. A package extension can refer only to
/// secrets under this prefix, never to a provider credential or a key.
pub const EXTENSION_SECRET_NAME_PREFIX: &str = "ext.";

/// Vault name of the extension secret `name` (`None` when the name is not a plain word).
pub fn extension_secret_name(name: &str) -> Option<String> {
    let plain = !name.is_empty()
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'));
    plain.then(|| format!("{EXTENSION_SECRET_NAME_PREFIX}{name}"))
}

impl RuntimeExtensionHost {
    /// Creates the host. Without `ssh_keys` no session has an SSH key. Without
    /// `github_tokens` no session has a stored GitHub token.
    pub fn new(
        search_path: Vec<PathBuf>,
        ssh_keys: Option<Arc<SshKeyStore>>,
        github_tokens: Option<Arc<GithubTokenStore>>,
        user_home: Option<&Path>,
        linked_ssh_keys: Arc<RwLock<Vec<bs_security::LinkedSshKey>>>,
        secret_store: Option<Arc<dyn bs_vault::SecretStore>>,
    ) -> Self {
        Self {
            linked_ssh_keys,
            secret_store,
            system: SystemExtensionHost::new(search_path),
            ssh_keys,
            github_tokens,
            user_gh_config_dir: user_home.map(|home| home.join(".config").join("gh")),
        }
    }

    fn scope_owner(scope: &SshKeyScope) -> SecretOwner {
        match scope {
            SshKeyScope::Global => SecretOwner::Global,
            SshKeyScope::Project { .. } => SecretOwner::Project,
            SshKeyScope::Bot { .. } => SecretOwner::Bot,
        }
    }

    /// The GitHub token of a session: a stored token of the Bot, its project or the node, else
    /// the user's own `gh` login.
    fn github_token(&self, ctx: &SessionSecurityContext) -> Option<SecretRef> {
        if let Some(tokens) = &self.github_tokens {
            match tokens.scope_for_session(ctx.project_id.as_ref(), ctx.bot_id.as_ref()) {
                Ok(Some(scope)) => {
                    return Some(
                        SecretRef::new(
                            GithubTokenStore::secret_name(&scope),
                            format!("token stored for {}", scope.label()),
                        )
                        .owned_by(Self::scope_owner(&scope)),
                    );
                }
                Ok(None) => {}
                Err(err) => {
                    tracing::warn!(error = %err, "could not look up the GitHub token of the session");
                }
            }
        }
        // The user's own login. Only the account name is read here, never the token.
        let login = self
            .user_gh_config_dir
            .as_deref()
            .and_then(bs_vault::user_gh_login)?;
        self.system.find_host_binary("gh")?;
        Some(
            SecretRef::new(USER_GH_LOGIN_SECRET, format!("your gh login {login}"))
                .owned_by(SecretOwner::User),
        )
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

    fn path_exists(&self, path: &Path) -> bool {
        self.system.path_exists(path)
    }

    fn resolve_path(&self, path: &Path) -> PathBuf {
        self.system.resolve_path(path)
    }

    fn host_env(&self, name: &str) -> Option<String> {
        self.system.host_env(name)
    }

    fn git_common_dir(&self, workspace: &Path) -> Option<PathBuf> {
        self.system.git_common_dir(workspace)
    }

    fn secret_refs(&self, kind: &str, ctx: &SessionSecurityContext) -> Vec<SecretRef> {
        match kind {
            SECRET_KIND_SSH_KEY => {
                let mut refs = Vec::new();
                // The Bot's own key, its project's key and the global key: nothing else.
                if let Some(keys) = &self.ssh_keys {
                    match keys.keys_for_session(ctx.project_id.as_ref(), ctx.bot_id.as_ref()) {
                        Ok(infos) => refs.extend(infos.into_iter().map(|info| {
                            SecretRef::new(
                                info.scope.private_secret_name(),
                                format!("{} ({})", info.scope.label(), info.fingerprint),
                            )
                            .owned_by(Self::scope_owner(&info.scope))
                        })),
                        Err(err) => {
                            tracing::warn!(error = %err, "could not list SSH keys for the session");
                        }
                    }
                }
                // Keys of the user's own agent that the user linked to this Bot, its project
                // or every Bot. The key stays in the user's agent.
                let bot = ctx.bot_id.as_ref().map(|b| b.as_str());
                let project = ctx.project_id.as_ref().map(|p| p.as_str());
                let linked = self
                    .linked_ssh_keys
                    .read()
                    .unwrap_or_else(|p| p.into_inner());
                refs.extend(
                    linked
                        .iter()
                        .filter(|key| match key.scope.as_str() {
                            "global" => true,
                            "bot" => bot == Some(key.scope_id.as_str()),
                            "project" => project == Some(key.scope_id.as_str()),
                            _ => false,
                        })
                        .map(|key| {
                            SecretRef::new(
                                format!(
                                    "{}{}",
                                    crate::ssh_broker::USER_SSH_KEY_PREFIX,
                                    key.fingerprint
                                ),
                                format!("your own key {} ({})", key.label, key.fingerprint),
                            )
                            .owned_by(SecretOwner::User)
                        }),
                );
                refs
            }
            SECRET_KIND_GITHUB_TOKEN => self.github_token(ctx).into_iter().collect(),
            // The GitHub token also serves git over HTTPS to github.com, but only while the
            // `gh` extension is on for the session: that extension tells the user whose login
            // the Bot uses.
            SECRET_KIND_GIT_HTTPS if ctx.enabled_extensions.contains(GH_EXTENSION_ID) => self
                .github_token(ctx)
                .map(|token| token.for_host(GITHUB_GIT_HOST))
                .into_iter()
                .collect(),
            // A secret that the user stored for package extensions (`vault:<name>`).
            other => {
                let Some(name) = other.strip_prefix(EXTENSION_SECRET_KIND_PREFIX) else {
                    return Vec::new();
                };
                let (Some(store), Some(vault_name)) =
                    (&self.secret_store, extension_secret_name(name))
                else {
                    return Vec::new();
                };
                match store.list_secret_names() {
                    Ok(names) if names.contains(&vault_name) => {
                        vec![SecretRef::new(
                            vault_name,
                            format!("extension secret {name}"),
                        )]
                    }
                    _ => Vec::new(),
                }
            }
        }
    }
}
