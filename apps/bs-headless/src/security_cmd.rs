//! `bot-swarm-daemon security ...`: show and change the settings of the security layer on a
//! headless node (sandbox extensions, network mode, allowed hosts).
//!
//! Writes go straight to `state.db`. The running daemon reads the settings again for every CLI
//! turn, so no restart is needed. Every change records an `audit_logs` row with actor
//! `headless_cli`.

use crate::access_cmd::clean_host_pattern;
use crate::sandbox_cmd::HEADLESS_CLI_ACTOR;
use anyhow::{bail, Context, Result};
use bs_runtime::access::{load_settings, save_settings};
use bs_security::{ExtensionManifest, NetworkMode, ScopeSettings, SecuritySettings};
use bs_storage::{AppPaths, StorageDb};
use clap::{Args, Subcommand, ValueEnum};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

#[derive(Debug, Args)]
pub struct SecurityArgs {
    /// Override Bot Swarm home directory (defaults to `$BOT_SWARM_HOME` or `~/.bot-swarm`).
    #[arg(long, global = true)]
    pub home: Option<PathBuf>,
    #[command(subcommand)]
    pub command: SecurityCommand,
}

/// State of a sandbox extension switch.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum SwitchArg {
    On,
    Off,
    /// Remove the switch. The extension then follows the wider scope, or its own default.
    Default,
}

/// Network mode argument.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum NetworkArg {
    /// A Bot connects to any host directly.
    Open,
    /// A Bot reaches only allowed hosts, through the gateway. A new host asks the user first.
    Proxy,
    /// With `--bot` or `--project` only: remove the setting, so the wider scope decides.
    Default,
}

/// The Bot or project a setting is for. Without one, the setting is for the whole node.
#[derive(Debug, Clone, Default, PartialEq, Eq, Args)]
pub struct ScopeTarget {
    /// Change the setting of this Bot only.
    #[arg(long, conflicts_with = "project")]
    pub bot: Option<String>,
    /// Change the setting of this project only.
    #[arg(long)]
    pub project: Option<String>,
}

impl ScopeTarget {
    fn describe(&self) -> String {
        match (&self.bot, &self.project) {
            (Some(bot), _) => format!("for Bot {bot}"),
            (None, Some(project)) => format!("for project {project}"),
            (None, None) => "on this node".to_owned(),
        }
    }

    /// The stored overrides of the target, or `None` for the node.
    fn overrides<'a>(&self, settings: &'a mut SecuritySettings) -> Option<&'a mut ScopeSettings> {
        match (&self.bot, &self.project) {
            (Some(bot), _) => Some(settings.bots.entry(bot.clone()).or_default()),
            (None, Some(project)) => Some(settings.projects.entry(project.clone()).or_default()),
            (None, None) => None,
        }
    }
}

/// Security layer commands.
#[derive(Debug, Subcommand)]
pub enum SecurityCommand {
    /// Show the settings and the sandbox extensions with their state on this node.
    Show {
        /// Print as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Switch a sandbox extension: `extension <id> <on|off|default> [--bot <id> | --project <id>]`.
    Extension {
        /// Extension id, for example `bundled.sandbox.gh`.
        id: String,
        #[arg(value_enum)]
        state: SwitchArg,
        #[command(flatten)]
        target: ScopeTarget,
    },
    /// Set the network mode: `network <open|proxy> [--bot <id> | --project <id>]`.
    Network {
        #[arg(value_enum)]
        mode: NetworkArg,
        #[command(flatten)]
        target: ScopeTarget,
    },
    /// Add a host to the list that Bots reach in proxy mode without a question.
    AllowHost { host: String },
    /// Remove a host from that list.
    DisallowHost { host: String },
    /// Ask the user before a Bot uses an SSH key on a new host: `ssh-host-approval <on|off>`.
    SshHostApproval {
        #[arg(value_enum)]
        state: OnOffArg,
    },
    /// List the keys of your own SSH agent and the keys that are linked to Bots.
    SshKeys,
    /// Let Bots use a key of your own SSH agent: `link-ssh-key <fingerprint> [--bot | --project]`.
    /// The key stays in your agent. On every host that you then allow, the Bot acts as you.
    LinkSshKey {
        /// Fingerprint of the key (`SHA256:…`), as `ssh-keys` prints it.
        fingerprint: String,
        #[command(flatten)]
        target: ScopeTarget,
    },
    /// Remove such a link: `unlink-ssh-key <fingerprint> [--bot | --project]`.
    UnlinkSshKey {
        fingerprint: String,
        #[command(flatten)]
        target: ScopeTarget,
    },
}

/// A plain on or off argument.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum OnOffArg {
    On,
    Off,
}

/// `(scope, scope id)` of a linked key for a command target.
fn link_scope(target: &ScopeTarget) -> (String, String) {
    match (&target.bot, &target.project) {
        (Some(bot), _) => ("bot".to_owned(), bot.clone()),
        (None, Some(project)) => ("project".to_owned(), project.clone()),
        (None, None) => ("global".to_owned(), String::new()),
    }
}

/// The manifests of the built-in sandbox extensions, in the order they run.
pub fn builtin_manifests() -> Vec<ExtensionManifest> {
    bs_security::extensions::builtin()
        .iter()
        .map(|extension| extension.manifest().clone())
        .collect()
}

fn on_off(enabled: bool) -> &'static str {
    if enabled {
        "on"
    } else {
        "off"
    }
}

fn describe_overrides(scope: &ScopeSettings) -> String {
    let mut parts = Vec::new();
    if let Some(mode) = scope.network_mode {
        parts.push(format!("network {}", mode.as_str()));
    }
    for (id, enabled) in &scope.extensions {
        parts.push(format!("{id} {}", on_off(*enabled)));
    }
    parts.join(", ")
}

fn show_text(settings: &SecuritySettings, manifests: &[ExtensionManifest]) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "Network mode: {}", settings.network_mode.as_str());
    let _ = writeln!(
        out,
        "Ask before a Bot uses an SSH key on a new host: {}",
        if settings.ssh_host_approval {
            "yes"
        } else {
            "no"
        }
    );

    out.push_str("\nHosts allowed in proxy mode:\n");
    if settings.egress_allowlist.is_empty() {
        out.push_str("  (none)\n");
    }
    for host in &settings.egress_allowlist {
        let _ = writeln!(out, "  {host}");
    }

    out.push_str("\nSandbox extensions on this node:\n");
    for manifest in manifests {
        let state = match settings.extensions.get(&manifest.id) {
            Some(enabled) => format!("{} (set)", on_off(*enabled)),
            None => format!("{} (default)", on_off(manifest.default_enabled)),
        };
        let _ = writeln!(out, "  {}  {state}", manifest.id);
        let _ = writeln!(out, "      {}", manifest.description);
    }
    for (id, enabled) in &settings.extensions {
        if !manifests.iter().any(|manifest| &manifest.id == id) {
            let _ = writeln!(out, "  {id}  {} (set, not installed)", on_off(*enabled));
        }
    }

    out.push_str("\nSettings for one Bot or one project:\n");
    if settings.bots.is_empty() && settings.projects.is_empty() {
        out.push_str("  (none)\n");
    }
    for (project, scope) in &settings.projects {
        let _ = writeln!(out, "  Project {project}: {}", describe_overrides(scope));
    }
    for (bot, scope) in &settings.bots {
        let _ = writeln!(out, "  Bot {bot}: {}", describe_overrides(scope));
    }
    out.trim_end().to_owned()
}

fn show_json(settings: &SecuritySettings, manifests: &[ExtensionManifest]) -> serde_json::Value {
    let extensions: Vec<serde_json::Value> = manifests
        .iter()
        .map(|manifest| {
            serde_json::json!({
                "id": manifest.id,
                "description": manifest.description,
                "default_enabled": manifest.default_enabled,
                "enabled": settings.extension_enabled(
                    &manifest.id,
                    manifest.default_enabled,
                    None,
                    None,
                ),
            })
        })
        .collect();
    serde_json::json!({ "settings": settings, "extensions": extensions })
}

/// Runs a `security` subcommand on `db` and returns the text to print.
///
/// `manifests` lists the sandbox extensions that exist ([`builtin_manifests`] on a real node).
pub async fn security_command_output(
    db: &StorageDb,
    manifests: &[ExtensionManifest],
    command: SecurityCommand,
) -> Result<String> {
    let mut settings = load_settings(db).await;
    match command {
        SecurityCommand::Show { json } => {
            if json {
                return Ok(serde_json::to_string_pretty(&show_json(
                    &settings, manifests,
                ))?);
            }
            Ok(show_text(&settings, manifests))
        }
        SecurityCommand::Extension { id, state, target } => {
            let Some(manifest) = manifests.iter().find(|manifest| manifest.id == id) else {
                let known: Vec<&str> = manifests.iter().map(|m| m.id.as_str()).collect();
                bail!(
                    "no sandbox extension has the id `{id}` (known: {})",
                    known.join(", ")
                );
            };
            let switches = match target.overrides(&mut settings) {
                Some(scope) => &mut scope.extensions,
                None => &mut settings.extensions,
            };
            let message = match state {
                SwitchArg::On | SwitchArg::Off => {
                    let enabled = state == SwitchArg::On;
                    switches.insert(id.clone(), enabled);
                    format!("{id} is now {} {}", on_off(enabled), target.describe())
                }
                SwitchArg::Default => {
                    switches.remove(&id);
                    if target == ScopeTarget::default() {
                        format!(
                            "{id} follows its default ({}) on this node",
                            on_off(manifest.default_enabled)
                        )
                    } else {
                        format!("{id} follows the wider setting {}", target.describe())
                    }
                }
            };
            save_settings(db, HEADLESS_CLI_ACTOR, settings).await?;
            Ok(message)
        }
        SecurityCommand::Network { mode, target } => {
            let mode = match mode {
                NetworkArg::Open => Some(NetworkMode::Open),
                NetworkArg::Proxy => Some(NetworkMode::Proxy),
                NetworkArg::Default => None,
            };
            let message = match (target.overrides(&mut settings), mode) {
                (Some(scope), mode) => {
                    scope.network_mode = mode;
                    match mode {
                        Some(mode) => {
                            format!("Network mode {}: {}", target.describe(), mode.as_str())
                        }
                        None => format!(
                            "Network mode {}: follows the wider setting",
                            target.describe()
                        ),
                    }
                }
                (None, Some(mode)) => {
                    settings.network_mode = mode;
                    format!("Network mode on this node: {}", mode.as_str())
                }
                (None, None) => bail!(
                    "the node has no wider setting to follow; use `open` or `proxy`, or name a \
                     Bot or project with `--bot` or `--project`"
                ),
            };
            save_settings(db, HEADLESS_CLI_ACTOR, settings).await?;
            Ok(message)
        }
        SecurityCommand::AllowHost { host } => {
            let host = clean_host_pattern(&host)?;
            if settings.egress_allowlist.contains(&host) {
                return Ok(format!("{host} is already on the list"));
            }
            settings.egress_allowlist.push(host.clone());
            save_settings(db, HEADLESS_CLI_ACTOR, settings).await?;
            Ok(format!("Allowed {host} in proxy mode"))
        }
        SecurityCommand::SshHostApproval { state } => {
            settings.ssh_host_approval = state == OnOffArg::On;
            let message = if settings.ssh_host_approval {
                "Bot Swarm asks before a Bot uses an SSH key on a new host"
            } else {
                "A Bot can use its SSH keys on every host that accepts them (each use is logged)"
            };
            save_settings(db, HEADLESS_CLI_ACTOR, settings).await?;
            Ok(message.to_owned())
        }
        SecurityCommand::SshKeys => {
            let mut out = String::new();
            match tokio::task::spawn_blocking(bs_runtime::ssh_broker::user_agent_keys).await? {
                Ok(keys) if keys.is_empty() => out.push_str("Your SSH agent holds no key.\n"),
                Ok(keys) => {
                    out.push_str("Keys in your SSH agent:\n");
                    for key in keys {
                        let _ = writeln!(
                            out,
                            "  {}  {}  {}",
                            key.fingerprint, key.key_type, key.comment
                        );
                    }
                }
                Err(note) => {
                    let _ = writeln!(out, "{note}");
                }
            }
            if settings.linked_ssh_keys.is_empty() {
                out.push_str("No key is linked to Bots.");
            } else {
                out.push_str("Linked to Bots:\n");
                for link in &settings.linked_ssh_keys {
                    let owner = match link.scope.as_str() {
                        "global" => "every Bot".to_owned(),
                        scope => format!("{scope} {}", link.scope_id),
                    };
                    let _ = writeln!(out, "  {}  {}  for {owner}", link.fingerprint, link.label);
                }
            }
            Ok(out.trim_end().to_owned())
        }
        SecurityCommand::LinkSshKey {
            fingerprint,
            target,
        } => {
            let (scope, scope_id) = link_scope(&target);
            if !fingerprint.starts_with("SHA256:") {
                bail!("a fingerprint starts with `SHA256:` (see `security ssh-keys`)");
            }
            // The comment is for the user only. The link works without it.
            let label = tokio::task::spawn_blocking(bs_runtime::ssh_broker::user_agent_keys)
                .await?
                .unwrap_or_default()
                .into_iter()
                .find(|key| key.fingerprint == fingerprint)
                .map(|key| key.comment)
                .unwrap_or_default();
            if settings.linked_ssh_keys.iter().any(|link| {
                link.fingerprint == fingerprint && link.scope == scope && link.scope_id == scope_id
            }) {
                return Ok(format!(
                    "{fingerprint} is already linked {}",
                    target.describe()
                ));
            }
            settings.linked_ssh_keys.push(bs_security::LinkedSshKey {
                fingerprint: fingerprint.clone(),
                label,
                scope,
                scope_id,
            });
            save_settings(db, HEADLESS_CLI_ACTOR, settings).await?;
            Ok(format!(
                "Linked {fingerprint} {}. The key stays in your agent; on the hosts you allow, \
                 the Bot acts as you.",
                target.describe()
            ))
        }
        SecurityCommand::UnlinkSshKey {
            fingerprint,
            target,
        } => {
            let (scope, scope_id) = link_scope(&target);
            let before = settings.linked_ssh_keys.len();
            settings.linked_ssh_keys.retain(|link| {
                !(link.fingerprint == fingerprint
                    && link.scope == scope
                    && link.scope_id == scope_id)
            });
            if settings.linked_ssh_keys.len() == before {
                bail!("`{fingerprint}` is not linked {}", target.describe());
            }
            save_settings(db, HEADLESS_CLI_ACTOR, settings).await?;
            Ok(format!(
                "Removed the link of {fingerprint} {}",
                target.describe()
            ))
        }
        SecurityCommand::DisallowHost { host } => {
            let host = clean_host_pattern(&host)?;
            let before = settings.egress_allowlist.len();
            settings.egress_allowlist.retain(|entry| entry != &host);
            if settings.egress_allowlist.len() == before {
                bail!("`{host}` is not on the list");
            }
            save_settings(db, HEADLESS_CLI_ACTOR, settings).await?;
            Ok(format!("Removed {host} from the list"))
        }
    }
}

/// Runs a `security` subcommand against the Bot Swarm home `home` and prints the result.
pub async fn run_security_command(home: &Path, command: SecurityCommand) -> Result<()> {
    let paths = AppPaths::new(home);
    let db = StorageDb::open_and_migrate(paths.state_db_path())
        .await
        .with_context(|| format!("cannot open {}", paths.state_db_path().display()))?;
    println!(
        "{}",
        security_command_output(&db, &builtin_manifests(), command).await?
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::{HeadlessCli, HeadlessCommand};
    use bs_runtime::access::AUDIT_SECURITY_SETTINGS;
    use bs_security::{GH_EXTENSION_ID, GIT_EXTENSION_ID, SSH_EXTENSION_ID};
    use clap::Parser;

    fn parse(args: &[&str]) -> std::result::Result<SecurityCommand, clap::Error> {
        let mut argv = vec!["bot-swarm-daemon", "security"];
        argv.extend_from_slice(args);
        match HeadlessCli::try_parse_from(argv)?.command {
            HeadlessCommand::Security(security) => Ok(security.command),
            other => panic!("expected the security command, got {other:?}"),
        }
    }

    fn bot(id: &str) -> ScopeTarget {
        ScopeTarget {
            bot: Some(id.to_owned()),
            project: None,
        }
    }

    fn project(id: &str) -> ScopeTarget {
        ScopeTarget {
            bot: None,
            project: Some(id.to_owned()),
        }
    }

    #[test]
    fn the_security_arguments_parse() -> Result<()> {
        assert!(matches!(
            parse(&["show"])?,
            SecurityCommand::Show { json: false }
        ));
        assert!(matches!(
            parse(&["show", "--json"])?,
            SecurityCommand::Show { json: true }
        ));

        for (text, state) in [
            ("on", SwitchArg::On),
            ("off", SwitchArg::Off),
            ("default", SwitchArg::Default),
        ] {
            match parse(&["extension", GH_EXTENSION_ID, text])? {
                SecurityCommand::Extension {
                    id,
                    state: parsed,
                    target,
                } => {
                    assert_eq!(id, GH_EXTENSION_ID);
                    assert_eq!(parsed, state);
                    assert_eq!(target, ScopeTarget::default());
                }
                other => panic!("{other:?}"),
            }
        }
        assert!(matches!(
            parse(&["extension", GH_EXTENSION_ID, "off", "--bot", "bot_main"])?,
            SecurityCommand::Extension { target, .. } if target == bot("bot_main")
        ));
        assert!(matches!(
            parse(&["extension", GH_EXTENSION_ID, "on", "--project", "proj_app"])?,
            SecurityCommand::Extension { target, .. } if target == project("proj_app")
        ));
        assert!(parse(&["extension", GH_EXTENSION_ID]).is_err());
        assert!(parse(&["extension", GH_EXTENSION_ID, "maybe"]).is_err());
        assert!(
            parse(&[
                "extension",
                GH_EXTENSION_ID,
                "on",
                "--bot",
                "a",
                "--project",
                "b"
            ])
            .is_err(),
            "a setting is for a Bot or for a project, not both"
        );

        assert!(matches!(
            parse(&["network", "proxy"])?,
            SecurityCommand::Network { mode: NetworkArg::Proxy, target } if target == ScopeTarget::default()
        ));
        assert!(matches!(
            parse(&["network", "open", "--project", "proj_app"])?,
            SecurityCommand::Network { mode: NetworkArg::Open, target } if target == project("proj_app")
        ));
        assert!(parse(&["network"]).is_err());
        assert!(parse(&["network", "sideways"]).is_err());
        assert!(parse(&["network", "open", "--bot", "a", "--project", "b"]).is_err());

        assert!(matches!(
            parse(&["allow-host", "example.com"])?,
            SecurityCommand::AllowHost { host } if host == "example.com"
        ));
        assert!(matches!(
            parse(&["disallow-host", "example.com"])?,
            SecurityCommand::DisallowHost { host } if host == "example.com"
        ));
        assert!(parse(&["allow-host"]).is_err());
        Ok(())
    }

    #[tokio::test]
    async fn ssh_keys_are_linked_and_unlinked_per_scope() -> Result<()> {
        let db = StorageDb::open_in_memory().await?;
        let manifests = builtin_manifests();
        let run = |command| security_command_output(&db, &manifests, command);
        let key = "SHA256:abcdefghijklmnopqrstuvwxyz0123456789ABCDEFG".to_owned();

        assert!(run(SecurityCommand::LinkSshKey {
            fingerprint: "not-a-fingerprint".to_owned(),
            target: ScopeTarget::default(),
        })
        .await
        .is_err());
        let bot = ScopeTarget {
            bot: Some("bot_main".to_owned()),
            project: None,
        };
        let linked = run(SecurityCommand::LinkSshKey {
            fingerprint: key.clone(),
            target: bot.clone(),
        })
        .await?;
        assert!(linked.contains("for Bot bot_main"), "{linked}");
        let again = run(SecurityCommand::LinkSshKey {
            fingerprint: key.clone(),
            target: bot.clone(),
        })
        .await?;
        assert!(again.contains("already linked"), "{again}");

        let settings = load_settings(&db).await;
        assert_eq!(settings.linked_ssh_keys.len(), 1);
        assert_eq!(
            settings.linked_ssh_keys_for(Some("bot_main"), None).len(),
            1
        );
        assert!(settings
            .linked_ssh_keys_for(Some("bot_other"), None)
            .is_empty());

        // The link of another scope is another link.
        assert!(run(SecurityCommand::UnlinkSshKey {
            fingerprint: key.clone(),
            target: ScopeTarget::default(),
        })
        .await
        .is_err());
        run(SecurityCommand::UnlinkSshKey {
            fingerprint: key,
            target: bot,
        })
        .await?;
        assert!(load_settings(&db).await.linked_ssh_keys.is_empty());

        run(SecurityCommand::SshHostApproval {
            state: OnOffArg::Off,
        })
        .await?;
        assert!(!load_settings(&db).await.ssh_host_approval);
        assert!(parse(&["ssh-host-approval", "on"]).is_ok());
        assert!(parse(&["link-ssh-key", "SHA256:x", "--project", "proj_app"]).is_ok());
        assert!(parse(&["ssh-keys"]).is_ok());
        Ok(())
    }

    #[tokio::test]
    async fn settings_change_in_the_database_with_an_audit_row() -> Result<()> {
        let db = StorageDb::open_in_memory().await?;
        let manifests = builtin_manifests();
        let ids: Vec<&str> = manifests.iter().map(|m| m.id.as_str()).collect();
        assert_eq!(
            ids,
            vec![
                GIT_EXTENSION_ID,
                SSH_EXTENSION_ID,
                GH_EXTENSION_ID,
                bs_security::DOCKER_EXTENSION_ID,
                bs_security::TOOLCHAIN_EXTENSION_ID,
                bs_security::SELF_DEV_EXTENSION_ID
            ]
        );
        let run = |command| security_command_output(&db, &manifests, command);

        let shown = run(SecurityCommand::Show { json: false }).await?;
        for expected in [
            "Network mode: open",
            "Ask before a Bot uses an SSH key on a new host: yes",
            "  github.com\n",
            &format!("  {GH_EXTENSION_ID}  on (default)"),
            "Settings for one Bot or one project:\n  (none)",
        ] {
            assert!(shown.contains(expected), "{expected}\n---\n{shown}");
        }

        // Extension switches: the node, then one Bot.
        let message = run(SecurityCommand::Extension {
            id: GH_EXTENSION_ID.to_owned(),
            state: SwitchArg::Off,
            target: ScopeTarget::default(),
        })
        .await?;
        assert_eq!(
            message,
            format!("{GH_EXTENSION_ID} is now off on this node")
        );
        run(SecurityCommand::Extension {
            id: GH_EXTENSION_ID.to_owned(),
            state: SwitchArg::On,
            target: bot("bot_main"),
        })
        .await?;
        run(SecurityCommand::Extension {
            id: SSH_EXTENSION_ID.to_owned(),
            state: SwitchArg::Off,
            target: project("proj_app"),
        })
        .await?;
        let settings = load_settings(&db).await;
        assert!(!settings.extension_enabled(GH_EXTENSION_ID, true, Some("bot_other"), None));
        assert!(settings.extension_enabled(GH_EXTENSION_ID, true, Some("bot_main"), None));
        assert!(!settings.extension_enabled(SSH_EXTENSION_ID, true, None, Some("proj_app")));
        assert!(run(SecurityCommand::Extension {
            id: "bundled.sandbox.nope".to_owned(),
            state: SwitchArg::On,
            target: ScopeTarget::default(),
        })
        .await
        .is_err());

        // `default` removes a switch. A scope with no setting left is dropped.
        run(SecurityCommand::Extension {
            id: SSH_EXTENSION_ID.to_owned(),
            state: SwitchArg::Default,
            target: project("proj_app"),
        })
        .await?;
        let message = run(SecurityCommand::Extension {
            id: GH_EXTENSION_ID.to_owned(),
            state: SwitchArg::Default,
            target: ScopeTarget::default(),
        })
        .await?;
        assert_eq!(
            message,
            format!("{GH_EXTENSION_ID} follows its default (on) on this node")
        );
        let settings = load_settings(&db).await;
        assert!(settings.extensions.is_empty());
        assert!(settings.projects.is_empty());
        assert_eq!(settings.bots.len(), 1);

        // Network mode: the node, then one project.
        run(SecurityCommand::Network {
            mode: NetworkArg::Proxy,
            target: ScopeTarget::default(),
        })
        .await?;
        run(SecurityCommand::Network {
            mode: NetworkArg::Open,
            target: project("proj_app"),
        })
        .await?;
        let settings = load_settings(&db).await;
        assert_eq!(settings.network_mode, NetworkMode::Proxy);
        assert_eq!(
            settings.network_mode_for(None, Some("proj_app")),
            NetworkMode::Open
        );
        run(SecurityCommand::Network {
            mode: NetworkArg::Default,
            target: project("proj_app"),
        })
        .await?;
        assert!(load_settings(&db).await.projects.is_empty());
        assert!(
            run(SecurityCommand::Network {
                mode: NetworkArg::Default,
                target: ScopeTarget::default(),
            })
            .await
            .is_err(),
            "the node has nothing wider to follow"
        );

        // Allowed hosts.
        let message = run(SecurityCommand::AllowHost {
            host: " Api.Example.com ".to_owned(),
        })
        .await?;
        assert_eq!(message, "Allowed api.example.com in proxy mode");
        assert_eq!(
            run(SecurityCommand::AllowHost {
                host: "api.example.com".to_owned(),
            })
            .await?,
            "api.example.com is already on the list"
        );
        for bad in ["https://example.com/x", "example.com:443", ""] {
            assert!(
                run(SecurityCommand::AllowHost {
                    host: bad.to_owned()
                })
                .await
                .is_err(),
                "{bad}"
            );
        }
        run(SecurityCommand::DisallowHost {
            host: "github.com".to_owned(),
        })
        .await?;
        assert!(run(SecurityCommand::DisallowHost {
            host: "github.com".to_owned(),
        })
        .await
        .is_err());
        let settings = load_settings(&db).await;
        assert!(settings
            .egress_allowlist
            .contains(&"api.example.com".to_owned()));
        assert!(!settings.egress_allowlist.contains(&"github.com".to_owned()));

        let shown = run(SecurityCommand::Show { json: false }).await?;
        for expected in [
            "Network mode: proxy",
            &format!("  Bot bot_main: {GH_EXTENSION_ID} on"),
        ] {
            assert!(shown.contains(expected), "{expected}\n---\n{shown}");
        }
        let json: serde_json::Value =
            serde_json::from_str(&run(SecurityCommand::Show { json: true }).await?)?;
        assert_eq!(json["settings"]["network_mode"], "proxy");
        assert_eq!(json["extensions"][2]["id"], GH_EXTENSION_ID);
        assert_eq!(json["extensions"][2]["enabled"], true);

        let rows = db
            .audit()
            .list_audit_logs(None, Some(AUDIT_SECURITY_SETTINGS))
            .await?;
        assert!(rows.len() >= 9, "one row for each stored change");
        assert!(rows.iter().all(|row| row.actor == HEADLESS_CLI_ACTOR));
        Ok(())
    }
}
