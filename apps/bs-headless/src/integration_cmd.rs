//! `bot-swarm-daemon integration ...`: signed webhooks and Slack Socket Mode on a headless node.
//!
//! Secrets go to the running daemon over the `0600` admin socket and into the encrypted vault,
//! so the vault must be unsealed.

use crate::admin::{AdminRequest, AdminResponse, AdminSecret};
use crate::provider_cli::{admin, read_input};
use anyhow::{bail, Result};
use bs_runtime::integrations::IntegrationsView;
use clap::{Args, Subcommand, ValueEnum};
use std::path::{Path, PathBuf};

#[derive(Debug, Args)]
pub struct IntegrationArgs {
    /// Override Bot Swarm home directory (defaults to `$BOT_SWARM_HOME` or `~/.bot-swarm`).
    #[arg(long, global = true)]
    pub home: Option<PathBuf>,
    #[command(subcommand)]
    pub command: IntegrationCommand,
}

/// On or off.
#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum Switch {
    On,
    Off,
}

impl Switch {
    fn enabled(self) -> bool {
        matches!(self, Self::On)
    }
}

/// Integration commands.
#[derive(Debug, Subcommand)]
pub enum IntegrationCommand {
    /// Show the webhook listener, hooks, Slack and their status (never a secret).
    Show {
        /// Print as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Turn the webhook listener on or off, or change its address.
    Webhooks {
        switch: Switch,
        /// Port to listen on (default 8787).
        #[arg(long)]
        port: Option<u16>,
        /// IP address to listen on (default 127.0.0.1, this computer only).
        #[arg(long)]
        bind: Option<String>,
    },
    /// Add or remove a webhook hook.
    #[command(subcommand)]
    Hook(HookCommand),
    /// Turn Slack Socket Mode on or off.
    Slack { switch: Switch },
    /// Store the Slack app-level token (`xapp-...`). Asks for it with echo off.
    SlackToken {
        /// Delete the stored token instead.
        #[arg(long)]
        delete: bool,
    },
}

/// Webhook hook commands.
#[derive(Debug, Subcommand)]
pub enum HookCommand {
    /// Add a hook served at `/webhooks/<connector>/<hook_id>`. Asks for the signing secret.
    Add {
        /// `github`, `slack` or `linear`.
        connector: String,
        /// Letters, digits, `-` and `_`.
        hook_id: String,
    },
    /// Remove a hook and its signing secret.
    Remove { connector: String, hook_id: String },
}

/// Runs one `integration` subcommand against the daemon at `home`.
pub async fn run_integration_command(home: &Path, command: IntegrationCommand) -> Result<()> {
    let request = match command {
        IntegrationCommand::Show { json } => {
            let view = expect_view(admin(home, &AdminRequest::IntegrationView).await?)?;
            if json {
                println!("{}", serde_json::to_string_pretty(&view)?);
            } else {
                print!("{}", format_view(&view));
            }
            return Ok(());
        }
        IntegrationCommand::Webhooks { switch, port, bind } => {
            AdminRequest::IntegrationSetWebhooks {
                enabled: Some(switch.enabled()),
                bind,
                port,
            }
        }
        IntegrationCommand::Hook(HookCommand::Add { connector, hook_id }) => {
            let secret = read_input(&format!("Signing secret of {connector}/{hook_id}"), true)?;
            if secret.trim().is_empty() {
                bail!("the signing secret is empty");
            }
            AdminRequest::IntegrationHookAdd {
                connector,
                hook_id,
                secret: AdminSecret(secret.to_string()),
            }
        }
        IntegrationCommand::Hook(HookCommand::Remove { connector, hook_id }) => {
            AdminRequest::IntegrationHookRemove { connector, hook_id }
        }
        IntegrationCommand::Slack { switch } => AdminRequest::IntegrationSetSlack {
            enabled: switch.enabled(),
        },
        IntegrationCommand::SlackToken { delete } => {
            let token = if delete {
                None
            } else {
                Some(AdminSecret(
                    read_input("Slack app-level token (xapp-...)", true)?.to_string(),
                ))
            };
            AdminRequest::IntegrationSlackToken { token }
        }
    };
    let view = expect_view(admin(home, &request).await?)?;
    print!("Saved.\n{}", format_view(&view));
    Ok(())
}

fn expect_view(response: AdminResponse) -> Result<IntegrationsView> {
    match response {
        AdminResponse::Integrations { view } => Ok(view),
        AdminResponse::Error { message } => bail!("{message}"),
        other => bail!("unexpected admin response: {other:?}"),
    }
}

/// Plain-text summary of the integrations.
pub fn format_view(view: &IntegrationsView) -> String {
    let webhooks = &view.settings.webhooks;
    let mut out = String::new();
    let state = match (&view.status.webhook_listening, &view.status.webhook_error) {
        (Some(addr), _) => format!("listening on {addr}"),
        (None, Some(err)) => format!("not listening: {err}"),
        (None, None) if webhooks.enabled => "starting".to_owned(),
        (None, None) => "off".to_owned(),
    };
    out.push_str(&format!(
        "Webhooks: {state} (configured {}:{})\n",
        webhooks.bind, webhooks.port
    ));
    for hook in &webhooks.hooks {
        let path = format!("/webhooks/{}/{}", hook.connector, hook.hook_id);
        let missing = if view.hooks_without_secret.contains(&path) {
            "  (no signing secret: add the hook again)"
        } else {
            ""
        };
        out.push_str(&format!("  {path}{missing}\n"));
    }
    out.push_str(&format!(
        "Slack Socket Mode: {} ({}), status: {}\n",
        if view.settings.slack.enabled {
            "on"
        } else {
            "off"
        },
        if view.slack_token_stored {
            "token stored"
        } else {
            "no token"
        },
        view.status.slack
    ));
    out
}
