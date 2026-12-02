//! GitHub tokens for Bots, kept in the vault in three scopes: global, per project, per Bot.
//!
//! A session uses the most specific token that exists: its Bot's, else its project's, else the
//! global one. If none exists, Core can fall back to the user's own `gh` login
//! ([`read_user_gh_token`]); the Bot then acts as the user.
//!
//! A token leaves the vault only for the session gateway, outside the sandbox.

use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::Arc;

use bs_proto::{BotId, ProjectId};
use zeroize::Zeroizing;

use crate::ssh_keys::SshKeyScope;
use crate::store::{SecretStore, VaultError};

/// Name that stands for the user's own `gh` login. It is not a vault name: Core resolves it
/// with [`read_user_gh_token`].
pub const USER_GH_LOGIN_SECRET: &str = "host.gh-auth-token";

/// Stores and finds GitHub tokens in a [`SecretStore`]. Scopes are the same as for SSH keys.
#[derive(Clone)]
pub struct GithubTokenStore {
    store: Arc<dyn SecretStore>,
}

fn backend(message: String) -> VaultError {
    VaultError::Backend(message)
}

impl GithubTokenStore {
    /// Creates a token store on top of `store`.
    pub fn new(store: Arc<dyn SecretStore>) -> Self {
        Self { store }
    }

    /// Vault name of the token of `scope`.
    pub fn secret_name(scope: &SshKeyScope) -> String {
        format!("github.token.{}", scope.suffix())
    }

    /// Stores `token` for `scope` and replaces any existing one.
    pub fn set(&self, scope: &SshKeyScope, token: Zeroizing<String>) -> Result<(), VaultError> {
        let trimmed = Zeroizing::new(token.trim().to_owned());
        if trimmed.is_empty() || trimmed.chars().any(char::is_whitespace) {
            return Err(backend(
                "a GitHub token is one word without spaces".to_owned(),
            ));
        }
        self.store.put_secret(&Self::secret_name(scope), trimmed)
    }

    /// Deletes the token of `scope`. Returns whether one existed.
    pub fn delete(&self, scope: &SshKeyScope) -> Result<bool, VaultError> {
        if !self.has(scope)? {
            return Ok(false);
        }
        self.store.delete_secret(&Self::secret_name(scope))?;
        Ok(true)
    }

    /// Whether `scope` has a token.
    pub fn has(&self, scope: &SshKeyScope) -> Result<bool, VaultError> {
        let name = Self::secret_name(scope);
        Ok(self.store.list_secret_names()?.contains(&name))
    }

    /// The scope whose token a session uses: the most specific scope that has one.
    pub fn scope_for_session(
        &self,
        project_id: Option<&ProjectId>,
        bot_id: Option<&BotId>,
    ) -> Result<Option<SshKeyScope>, VaultError> {
        let names = self.store.list_secret_names()?;
        Ok(SshKeyScope::for_session(project_id, bot_id)
            .into_iter()
            .find(|scope| names.contains(&Self::secret_name(scope))))
    }

    /// Reads the token stored under vault name `name`. Only the session gateway calls this.
    pub fn token(&self, name: &str) -> Result<Zeroizing<String>, VaultError> {
        if !name.starts_with("github.token.") {
            return Err(backend(format!("`{name}` is not a GitHub token")));
        }
        self.store.get_secret(name)
    }
}

/// The account name of the user's `gh` login for github.com, read from `gh`'s own `hosts.yml`.
///
/// This reads a name, not a token. With the default Keychain storage the file holds no token.
pub fn user_gh_login(gh_config_dir: &Path) -> Option<String> {
    let text = std::fs::read_to_string(gh_config_dir.join("hosts.yml")).ok()?;
    let mut in_github = false;
    for line in text.lines() {
        if !line.starts_with([' ', '\t']) {
            in_github = line.trim_end() == "github.com:";
            continue;
        }
        if !in_github {
            continue;
        }
        // The active account: `    user: name`. Entries below `users:` are indented deeper and
        // have other keys.
        if let Some(user) = line.trim().strip_prefix("user:") {
            let user = user.trim().trim_matches('"').trim_matches('\'');
            if !user.is_empty() {
                return Some(user.to_owned());
            }
        }
    }
    None
}

/// Reads the token of the user's own `gh` login by running `gh auth token`, outside the sandbox.
///
/// `gh` reads its own storage (on macOS the Keychain). The token is kept in memory only.
pub fn read_user_gh_token(gh_binary: &Path) -> Result<Zeroizing<String>, VaultError> {
    let output = Command::new(gh_binary)
        .args(["auth", "token", "--hostname", "github.com"])
        .stdin(Stdio::null())
        // The user's own login, not a token from this app's environment.
        .env_remove("GH_TOKEN")
        .env_remove("GITHUB_TOKEN")
        .output()
        .map_err(|e| backend(format!("could not run `gh auth token`: {e}")))?;
    let token = Zeroizing::new(String::from_utf8_lossy(&output.stdout).trim().to_owned());
    if !output.status.success() || token.is_empty() {
        return Err(backend(
            "`gh auth token` returned no token. Sign in with `gh auth login`.".to_owned(),
        ));
    }
    Ok(token)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::InMemorySecretStore;
    use anyhow::Result;

    #[test]
    fn the_most_specific_token_wins() -> Result<()> {
        let tokens = GithubTokenStore::new(Arc::new(InMemorySecretStore::new()));
        let project = ProjectId::new("proj_app");
        let bot = BotId::new("bot_main");
        assert_eq!(tokens.scope_for_session(Some(&project), Some(&bot))?, None);

        tokens.set(
            &SshKeyScope::Global,
            Zeroizing::new(" ghp_global\n".to_owned()),
        )?;
        assert_eq!(
            tokens.scope_for_session(Some(&project), Some(&bot))?,
            Some(SshKeyScope::Global)
        );
        let bot_scope = SshKeyScope::Bot {
            project_id: Some(project.clone()),
            bot_id: bot.clone(),
        };
        tokens.set(&bot_scope, Zeroizing::new("ghp_bot".to_owned()))?;
        assert_eq!(
            tokens.scope_for_session(Some(&project), Some(&bot))?,
            Some(bot_scope.clone())
        );
        // Another Bot of the project still gets the global token.
        let other = BotId::new("bot_other");
        assert_eq!(
            tokens.scope_for_session(Some(&project), Some(&other))?,
            Some(SshKeyScope::Global)
        );
        assert_eq!(
            tokens
                .token(&GithubTokenStore::secret_name(&SshKeyScope::Global))?
                .as_str(),
            "ghp_global"
        );
        assert!(tokens.token("ssh.key.global").is_err());
        assert!(tokens
            .set(&bot_scope, Zeroizing::new("two words".to_owned()))
            .is_err());
        assert!(tokens.delete(&bot_scope)?);
        assert!(!tokens.delete(&bot_scope)?);
        Ok(())
    }

    #[test]
    fn reads_the_account_name_from_hosts_yml() -> Result<()> {
        let dir = tempfile::tempdir()?;
        assert_eq!(user_gh_login(dir.path()), None);
        std::fs::write(
            dir.path().join("hosts.yml"),
            "example.ghe.com:\n    user: other\ngithub.com:\n    git_protocol: https\n    users:\n        octocat:\n    user: octocat\n",
        )?;
        assert_eq!(user_gh_login(dir.path()).as_deref(), Some("octocat"));
        Ok(())
    }
}
