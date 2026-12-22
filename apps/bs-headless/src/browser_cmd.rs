//! `bot-swarm-daemon browser ...`: manage the OS-sandboxed headless Chromium runtime,
//! persistent profiles, browser defaults, and browser secret providers (`Plan 13`).

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use bs_browser::BrowserRuntime;
use bs_proto::{BrowserNetworkPolicy, BrowserProfileScope};
use bs_storage::{
    AppPaths, BrowserSecretProviderRecord, BrowserSettingsOverride, StorageDb, BROWSER_SCOPE_NODE,
};
use bs_vault::{
    onepassword_token_vault_key, validate_onepassword_vault_name, EncryptedFileVault,
    OnePasswordConfig, SecretStore, BUILTIN_BROWSER_PROVIDER_ID, DEFAULT_ONEPASSWORD_VAULT,
    ONEPASSWORD_PROVIDER_KIND,
};
use clap::{Args, Subcommand, ValueEnum};
use zeroize::Zeroizing;

use crate::provider_cli::read_input;
use crate::sandbox_cmd::HEADLESS_CLI_ACTOR;

#[derive(Debug, Args)]
pub struct BrowserArgs {
    /// Override Bot Swarm home directory (defaults to `$BOT_SWARM_HOME` or `~/.bot-swarm`).
    #[arg(long, global = true)]
    pub home: Option<PathBuf>,
    #[command(subcommand)]
    pub command: BrowserCommand,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum ProfileScopeArg {
    Bot,
    Project,
    #[value(name = "bot_project")]
    BotProject,
    Ephemeral,
}

impl From<ProfileScopeArg> for BrowserProfileScope {
    fn from(v: ProfileScopeArg) -> Self {
        match v {
            ProfileScopeArg::Bot => Self::Bot,
            ProfileScopeArg::Project => Self::Project,
            ProfileScopeArg::BotProject => Self::BotProject,
            ProfileScopeArg::Ephemeral => Self::Ephemeral,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum BrowserNetworkArg {
    #[value(name = "open_public")]
    OpenPublic,
    #[value(name = "proxy_allowlist")]
    ProxyAllowlist,
}

impl From<BrowserNetworkArg> for BrowserNetworkPolicy {
    fn from(v: BrowserNetworkArg) -> Self {
        match v {
            BrowserNetworkArg::OpenPublic => Self::OpenPublic,
            BrowserNetworkArg::ProxyAllowlist => Self::ProxyAllowlist,
        }
    }
}

#[derive(Debug, Subcommand)]
pub enum BrowserCommand {
    /// Inspect or install the Bot Swarm managed `chrome-headless-shell` binary.
    #[command(subcommand)]
    Runtime(RuntimeCommand),
    /// Show or update sandboxed browser defaults (node, Bot, or Project scope).
    #[command(subcommand)]
    Settings(SettingsCommand),
    /// List or delete persistent encrypted browser profiles.
    #[command(subcommand)]
    Profile(ProfileCommand),
    /// List, connect, or disconnect browser secret providers (Bot Swarm Vault, 1Password).
    #[command(subcommand)]
    Provider(BrowserProviderCommand),
    /// List or delete browser login & native session metadata records.
    #[command(subcommand)]
    Secret(BrowserSecretCommand),
}

#[derive(Debug, Subcommand)]
pub enum RuntimeCommand {
    /// Check whether the managed `chrome-headless-shell` runtime is installed.
    Status {
        #[arg(long)]
        json: bool,
    },
    /// Download and install the official managed `chrome-headless-shell` binary.
    Install,
}

#[derive(Debug, Subcommand)]
pub enum SettingsCommand {
    /// Show effective browser settings for the node, a Bot, or a Project.
    Show {
        #[arg(long, conflicts_with = "project")]
        bot: Option<String>,
        #[arg(long)]
        project: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Update browser defaults for the node, a Bot, or a Project.
    Set {
        #[arg(long)]
        enabled: Option<bool>,
        #[arg(long, value_enum)]
        profile_scope: Option<ProfileScopeArg>,
        #[arg(long, value_enum)]
        network: Option<BrowserNetworkArg>,
        #[arg(long, conflicts_with = "project")]
        bot: Option<String>,
        #[arg(long)]
        project: Option<String>,
    },
}

#[derive(Debug, Subcommand)]
pub enum ProfileCommand {
    /// List persistent browser profiles.
    List {
        #[arg(long)]
        json: bool,
    },
    /// Delete a persistent browser profile and its encrypted envelope on disk.
    Delete { profile_id: String },
}

#[derive(Debug, Subcommand)]
pub enum BrowserProviderCommand {
    /// List configured browser secret providers.
    List {
        #[arg(long)]
        json: bool,
    },
    /// Connect a vault-scoped 1Password Service Account (user-facing logins only; cookies stay in native vault).
    #[command(name = "connect-1password")]
    Connect1password {
        /// Dedicated custom 1Password vault name (never Personal/Private).
        #[arg(long, default_value = DEFAULT_ONEPASSWORD_VAULT)]
        vault: String,
        /// Restrict Bots to reading/filling logins only (never create new items in 1Password).
        #[arg(long)]
        read_only: bool,
    },
    /// Disconnect a secret provider (Bot Swarm's built-in vault cannot be disconnected).
    Disconnect { provider_id: String },
}

#[derive(Debug, Subcommand)]
pub enum BrowserSecretCommand {
    /// List browser login & session policies (never prints plaintext secrets).
    List {
        #[arg(long)]
        json: bool,
    },
    /// Delete a browser secret policy by id.
    Delete { secret_id: String },
}

fn scope_key_for(bot: Option<&str>, project: Option<&str>) -> String {
    match (bot, project) {
        (Some(b), _) => format!("bot:{b}"),
        (None, Some(p)) => format!("project:{p}"),
        (None, None) => BROWSER_SCOPE_NODE.to_owned(),
    }
}

/// Runs a `browser` subcommand against the Bot Swarm home `home` and returns formatted output.
pub async fn browser_command_output(
    paths: &AppPaths,
    db: &StorageDb,
    command: BrowserCommand,
) -> Result<String> {
    match command {
        BrowserCommand::Runtime(RuntimeCommand::Status { json }) => {
            let runtimes_dir = paths.browser_runtimes_dir();
            let discovered = BrowserRuntime::discover(Some(&runtimes_dir)).ok();
            if json {
                return Ok(serde_json::to_string_pretty(&serde_json::json!({
                    "installed": discovered.is_some(),
                    "version": discovered.as_ref().and_then(|r| r.version.clone()),
                    "source": discovered.as_ref().map(|r| r.source.clone()),
                    "executable": discovered.as_ref().map(|r| r.executable.to_string_lossy().into_owned()),
                }))?);
            }
            match discovered {
                Some(rt) => Ok(format!(
                    "Managed browser runtime: installed ({})\n  source: {}\n  binary: {}",
                    rt.version.as_deref().unwrap_or("unknown"),
                    rt.source,
                    rt.executable.display()
                )),
                None => Ok(
                    "Managed browser runtime: not installed\n  Run `bot-swarm-daemon browser runtime install`."
                        .to_owned(),
                ),
            }
        }
        BrowserCommand::Runtime(RuntimeCommand::Install) => {
            let runtimes_dir = paths.browser_runtimes_dir();
            let rt = BrowserRuntime::install_managed_headless_shell(&runtimes_dir)
                .await
                .map_err(|e| anyhow::anyhow!("failed to install chrome-headless-shell: {e}"))?;
            Ok(format!(
                "Installed chrome-headless-shell {} at {}",
                rt.version.as_deref().unwrap_or("stable"),
                rt.executable.display()
            ))
        }
        BrowserCommand::Settings(SettingsCommand::Show { bot, project, json }) => {
            let cfg = db
                .browser()
                .resolve_config(bot.as_deref(), project.as_deref())
                .await?;
            if json {
                return Ok(serde_json::to_string_pretty(&cfg)?);
            }
            Ok(format!(
                "Browser enabled: {}\nProfile scope: {}\nNetwork policy: {}",
                cfg.enabled,
                cfg.profile_scope.as_str(),
                cfg.network_policy.as_str()
            ))
        }
        BrowserCommand::Settings(SettingsCommand::Set {
            enabled,
            profile_scope,
            network,
            bot,
            project,
        }) => {
            if enabled.is_none() && profile_scope.is_none() && network.is_none() {
                bail!("pass at least one of --enabled, --profile-scope, or --network");
            }
            let scope_key = scope_key_for(bot.as_deref(), project.as_deref());
            db.browser()
                .upsert_settings(
                    BrowserSettingsOverride {
                        scope_key: scope_key.clone(),
                        enabled,
                        profile_scope: profile_scope.map(Into::into),
                        network_policy: network.map(Into::into),
                        secret_scopes: None,
                        updated_at_ms: 0,
                    },
                    HEADLESS_CLI_ACTOR,
                )
                .await?;
            let effective = db
                .browser()
                .resolve_config(bot.as_deref(), project.as_deref())
                .await?;
            Ok(format!(
                "Updated browser settings for `{scope_key}`: enabled={} profile_scope={} network_policy={}",
                effective.enabled,
                effective.profile_scope.as_str(),
                effective.network_policy.as_str()
            ))
        }
        BrowserCommand::Profile(ProfileCommand::List { json }) => {
            let profiles = db.browser().list_profiles().await?;
            if json {
                return Ok(serde_json::to_string_pretty(&profiles)?);
            }
            if profiles.is_empty() {
                return Ok("No persistent browser profiles.".to_owned());
            }
            let mut out = String::new();
            for p in profiles {
                let _ = writeln!(out, "{}  scope={}", p.profile_id, p.scope.as_str());
            }
            Ok(out.trim_end().to_owned())
        }
        BrowserCommand::Profile(ProfileCommand::Delete { profile_id }) => {
            if let Ok(pdir) = paths.browser_profile_dir(&profile_id) {
                let _ = std::fs::remove_dir_all(&pdir);
            }
            let deleted = db
                .browser()
                .delete_profile(&profile_id, HEADLESS_CLI_ACTOR)
                .await?;
            if !deleted {
                bail!("browser profile `{profile_id}` not found");
            }
            Ok(format!("Deleted browser profile `{profile_id}`."))
        }
        BrowserCommand::Provider(BrowserProviderCommand::List { json }) => {
            let providers = db.browser().list_providers().await?;
            if json {
                return Ok(serde_json::to_string_pretty(&providers)?);
            }
            let mut out = String::from(
                "builtin  kind=builtin  display=\"Bot Swarm Vault\"  sessions=yes  logins=yes\n",
            );
            for p in providers {
                let _ = writeln!(
                    out,
                    "{}  kind={}  display=\"{}\"  enabled={}  read_only={}",
                    p.provider_id, p.kind, p.display_name, p.enabled, p.read_only
                );
            }
            Ok(out.trim_end().to_owned())
        }
        BrowserCommand::Provider(BrowserProviderCommand::Connect1password { vault, read_only }) => {
            let vault = validate_onepassword_vault_name(&vault).map_err(|e| anyhow::anyhow!("{e}"))?;

            let token = read_input("1Password Service Account token (ops_...)", true)?;
            if token.trim().is_empty() {
                bail!("empty Service Account token");
            }
            let vault_store = EncryptedFileVault::open(paths.vault_dir())?;
            let key = onepassword_token_vault_key(ONEPASSWORD_PROVIDER_KIND);
            vault_store
                .put_secret(&key, Zeroizing::new(token.trim().to_owned()))
                .context("failed to store 1Password Service Account token (is the vault initialized and unsealed?)")?;

            let cfg = OnePasswordConfig {
                provider_id: ONEPASSWORD_PROVIDER_KIND.to_owned(),
                display_name: format!("1Password ({vault})"),
                vault_name: vault.clone(),
                read_only,
                op_binary: None,
            };
            db.browser()
                .upsert_provider(
                    BrowserSecretProviderRecord {
                        provider_id: cfg.provider_id.clone(),
                        kind: ONEPASSWORD_PROVIDER_KIND.to_owned(),
                        display_name: cfg.display_name.clone(),
                        config_json: serde_json::to_string(&cfg)?,
                        enabled: true,
                        read_only,
                        created_at_ms: 0,
                        updated_at_ms: 0,
                    },
                    HEADLESS_CLI_ACTOR,
                )
                .await?;
            Ok(format!(
                "Connected 1Password provider for dedicated vault `{vault}` (read_only={read_only})."
            ))
        }
        BrowserCommand::Provider(BrowserProviderCommand::Disconnect { provider_id }) => {
            if provider_id == BUILTIN_BROWSER_PROVIDER_ID {
                bail!("Bot Swarm Vault cannot be disconnected");
            }
            let removed = db
                .browser()
                .delete_provider(&provider_id, HEADLESS_CLI_ACTOR)
                .await?;
            if let Ok(vault_store) = EncryptedFileVault::open(paths.vault_dir()) {
                let _ = vault_store.delete_secret(&onepassword_token_vault_key(&provider_id));
            }
            if !removed {
                bail!("browser secret provider `{provider_id}` not found");
            }
            Ok(format!("Disconnected browser secret provider `{provider_id}`."))
        }
        BrowserCommand::Secret(BrowserSecretCommand::List { json }) => {
            let secrets = db.browser().list_secret_policies().await?;
            if json {
                return Ok(serde_json::to_string_pretty(&secrets)?);
            }
            if secrets.is_empty() {
                return Ok("No browser secrets stored.".to_owned());
            }
            let mut out = String::new();
            for s in secrets {
                let _ = writeln!(
                    out,
                    "{}  kind={}  provider={}  scope={}  label=\"{}\"  origins={}",
                    s.secret_id,
                    s.kind,
                    s.provider_id,
                    s.scope,
                    s.label,
                    s.allowed_origins.join(",")
                );
            }
            Ok(out.trim_end().to_owned())
        }
        BrowserCommand::Secret(BrowserSecretCommand::Delete { secret_id }) => {
            let deleted = db
                .browser()
                .delete_secret_policy(&secret_id, HEADLESS_CLI_ACTOR)
                .await?;
            if !deleted {
                bail!("browser secret `{secret_id}` not found");
            }
            Ok(format!("Deleted browser secret `{secret_id}`."))
        }
    }
}

/// Runs a `browser` subcommand against the Bot Swarm home `home` and prints the result.
pub async fn run_browser_command(home: &Path, command: BrowserCommand) -> Result<()> {
    let paths = AppPaths::new(home);
    paths.ensure_base_dirs().await?;
    let db = StorageDb::open_and_migrate(paths.state_db_path())
        .await
        .with_context(|| format!("cannot open {}", paths.state_db_path().display()))?;
    println!("{}", browser_command_output(&paths, &db, command).await?);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::{HeadlessCli, HeadlessCommand};
    use clap::Parser;
    use tempfile::TempDir;

    fn parse(args: &[&str]) -> std::result::Result<BrowserCommand, clap::Error> {
        let mut argv = vec!["bot-swarm-daemon", "browser"];
        argv.extend_from_slice(args);
        match HeadlessCli::try_parse_from(argv)?.command {
            HeadlessCommand::Browser(b) => Ok(b.command),
            other => panic!("expected browser command, got {other:?}"),
        }
    }

    #[test]
    fn browser_cli_arguments_parse() -> Result<()> {
        assert!(matches!(
            parse(&["runtime", "status"])?,
            BrowserCommand::Runtime(RuntimeCommand::Status { json: false })
        ));
        assert!(matches!(
            parse(&[
                "settings",
                "set",
                "--enabled",
                "true",
                "--profile-scope",
                "bot",
                "--network",
                "proxy_allowlist"
            ])?,
            BrowserCommand::Settings(SettingsCommand::Set {
                enabled: Some(true),
                profile_scope: Some(ProfileScopeArg::Bot),
                network: Some(BrowserNetworkArg::ProxyAllowlist),
                ..
            })
        ));
        assert!(matches!(
            parse(&["provider", "connect-1password", "--vault", "Bot Swarm", "--read-only"])?,
            BrowserCommand::Provider(BrowserProviderCommand::Connect1password {
                read_only: true,
                ..
            })
        ));
        Ok(())
    }

    #[tokio::test]
    async fn browser_settings_and_profiles_roundtrip() -> Result<()> {
        let tmp = TempDir::new()?;
        let paths = AppPaths::new(tmp.path());
        paths.ensure_base_dirs().await?;
        let db = StorageDb::open_in_memory().await?;

        let shown = browser_command_output(
            &paths,
            &db,
            BrowserCommand::Settings(SettingsCommand::Show {
                bot: None,
                project: None,
                json: false,
            }),
        )
        .await?;
        assert!(shown.contains("Profile scope: bot"));
        assert!(shown.contains("Network policy: open_public"));

        browser_command_output(
            &paths,
            &db,
            BrowserCommand::Settings(SettingsCommand::Set {
                enabled: Some(true),
                profile_scope: Some(ProfileScopeArg::BotProject),
                network: Some(BrowserNetworkArg::ProxyAllowlist),
                bot: Some("bot_main".to_owned()),
                project: None,
            }),
        )
        .await?;

        let bot_shown = browser_command_output(
            &paths,
            &db,
            BrowserCommand::Settings(SettingsCommand::Show {
                bot: Some("bot_main".to_owned()),
                project: None,
                json: false,
            }),
        )
        .await?;
        assert!(bot_shown.contains("Profile scope: bot_project"));
        assert!(bot_shown.contains("Network policy: proxy_allowlist"));

        let providers = browser_command_output(
            &paths,
            &db,
            BrowserCommand::Provider(BrowserProviderCommand::List { json: false }),
        )
        .await?;
        assert!(providers.contains("Bot Swarm Vault"));

        assert!(browser_command_output(
            &paths,
            &db,
            BrowserCommand::Provider(BrowserProviderCommand::Disconnect {
                provider_id: BUILTIN_BROWSER_PROVIDER_ID.to_owned()
            })
        )
        .await
        .is_err());

        Ok(())
    }
}
