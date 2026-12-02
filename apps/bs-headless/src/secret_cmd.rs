//! `bot-swarm-daemon secret ...`: manage the Bot secrets of a headless node.
//!
//! A Bot secret is an API token or password that a Bot may use without seeing it. The value
//! goes to the running daemon over the `0600` admin socket and is stored in the encrypted
//! vault, so the vault must be unsealed. A Bot uses a secret only when its `bot.toml` lists the
//! name in `allowed_secrets`, and only for requests to the hosts stored with it.

use crate::admin::{AdminRequest, AdminResponse, AdminSecret};
use crate::provider_cli::{admin, read_input};
use anyhow::{bail, Result};
use bs_runtime::secret_admin::BotSecretView;
use clap::{Args, Subcommand};
use std::path::{Path, PathBuf};

#[derive(Debug, Args)]
pub struct SecretArgs {
    /// Override Bot Swarm home directory (defaults to `$BOT_SWARM_HOME` or `~/.bot-swarm`).
    #[arg(long, global = true)]
    pub home: Option<PathBuf>,
    #[command(subcommand)]
    pub command: SecretCommand,
}

/// Bot secret commands.
#[derive(Debug, Subcommand)]
pub enum SecretCommand {
    /// List the Bot secrets and the hosts each one may be sent to (never the values).
    List {
        /// Print as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Store a Bot secret, or change its hosts. Asks for the value with echo off.
    Set {
        /// Name that Bots list in `allowed_secrets` (letters, digits, `_`, `-`, `.`).
        name: String,
        /// A host that may receive the secret over HTTPS. Repeat for more hosts.
        #[arg(long = "host", required = true)]
        hosts: Vec<String>,
        /// Keep the stored value and change only the hosts and the note.
        #[arg(long)]
        keep_value: bool,
        /// Note shown in `list`.
        #[arg(long, default_value = "")]
        note: String,
    },
    /// Delete a Bot secret (its value and its hosts).
    Delete {
        /// Name of the secret.
        name: String,
    },
}

/// Runs one `secret` subcommand against the daemon at `home`.
pub async fn run_secret_command(home: &Path, command: SecretCommand) -> Result<()> {
    match command {
        SecretCommand::List { json } => {
            let secrets = expect_secrets(admin(home, &AdminRequest::BotSecretList).await?)?;
            if json {
                println!("{}", serde_json::to_string_pretty(&secrets)?);
            } else {
                print!("{}", format_secrets(&secrets));
            }
            Ok(())
        }
        SecretCommand::Set {
            name,
            hosts,
            keep_value,
            note,
        } => {
            let value = if keep_value {
                None
            } else {
                let value = read_input(&format!("Value of the secret `{name}`"), true)?;
                if value.trim().is_empty() {
                    bail!("the value is empty");
                }
                Some(AdminSecret(value.to_string()))
            };
            let request = AdminRequest::BotSecretSet {
                name,
                hosts,
                note,
                value,
            };
            let saved = expect_secrets(admin(home, &request).await?)?;
            print!("Saved.\n{}", format_secrets(&saved));
            Ok(())
        }
        SecretCommand::Delete { name } => {
            match admin(home, &AdminRequest::BotSecretDelete { name: name.clone() }).await? {
                AdminResponse::BotSecretDeleted { existed: true } => {
                    println!("Deleted the secret `{name}`.");
                    Ok(())
                }
                AdminResponse::BotSecretDeleted { existed: false } => {
                    bail!("there is no secret `{name}`")
                }
                AdminResponse::Error { message } => bail!("{message}"),
                other => bail!("unexpected admin response: {other:?}"),
            }
        }
    }
}

fn expect_secrets(response: AdminResponse) -> Result<Vec<BotSecretView>> {
    match response {
        AdminResponse::BotSecrets { secrets } => Ok(secrets),
        AdminResponse::Error { message } => bail!("{message}"),
        other => bail!("unexpected admin response: {other:?}"),
    }
}

/// One line per secret: name, hosts, and a warning when the value is missing.
pub fn format_secrets(secrets: &[BotSecretView]) -> String {
    if secrets.is_empty() {
        return "No Bot secrets.\n".to_owned();
    }
    let mut out = String::new();
    for secret in secrets {
        out.push_str(&format!(
            "{}  hosts: {}",
            secret.name,
            secret.allowed_domains.join(", ")
        ));
        if !secret.stored {
            out.push_str("  (no value stored: run `secret set` again)");
        }
        if !secret.note.is_empty() {
            out.push_str(&format!("  ({})", secret.note));
        }
        out.push('\n');
    }
    out
}
