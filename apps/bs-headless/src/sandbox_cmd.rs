//! `bot-swarm-daemon sandbox ...`: review and edit the sandbox deny list on a headless node.
//!
//! Writes go straight to `state.db` (the running daemon reads the list again for every CLI
//! turn, so no restart is needed) and record an `audit_logs` row with actor `headless_cli`.

use anyhow::{bail, Context, Result};
use bs_proto::CliMode;
use bs_runtime::sandbox_policy::{self, SandboxPolicyPaths};
use bs_storage::{AppPaths, StorageDb};
use clap::{Args, Subcommand};
use std::path::{Path, PathBuf};

/// Audit actor for changes made with this CLI.
pub const HEADLESS_CLI_ACTOR: &str = "headless_cli";

#[derive(Debug, Args)]
pub struct SandboxArgs {
    /// Override Bot Swarm home directory (defaults to `$BOT_SWARM_HOME` or `~/.bot-swarm`).
    #[arg(long, global = true)]
    pub home: Option<PathBuf>,
    #[command(subcommand)]
    pub command: SandboxCommand,
}

/// Sandbox deny-list commands.
#[derive(Debug, Subcommand)]
pub enum SandboxCommand {
    /// Show built-in (core) denials, your deny list, and the default CLI run mode.
    List {
        /// Print as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Deny a path to every Bot (absolute or `~/...`). Re-running updates the note.
    Deny {
        path: String,
        /// Why the path is denied (shown in `list` and Settings).
        #[arg(long)]
        note: Option<String>,
    },
    /// Remove a path from your deny list (built-in denials cannot be removed).
    Allow { path: String },
    /// Check whether Bots can read a path under the current policy.
    Check { path: String },
    /// Show or set the default CLI run mode (`full_access` or `cli_default`).
    Mode { mode: Option<String> },
}

/// Runs a `sandbox` subcommand against the Bot Swarm home `home`.
pub async fn run_sandbox_command(home: &Path, command: SandboxCommand) -> Result<()> {
    let paths = AppPaths::new(home);
    let db = StorageDb::open_and_migrate(paths.state_db_path())
        .await
        .with_context(|| format!("cannot open {}", paths.state_db_path().display()))?;
    let policy_paths = SandboxPolicyPaths::for_app_paths(&paths);
    match command {
        SandboxCommand::List { json } => {
            let view = sandbox_policy::load_policy_view(&db, &policy_paths).await?;
            if json {
                println!("{}", serde_json::to_string_pretty(&view)?);
                return Ok(());
            }
            println!("CLI run mode (default): {}", view.cli_mode_default.as_str());
            println!("\nBuilt-in denials (always enforced):");
            for entry in &view.core {
                println!("  {}  — {}", entry.path, entry.reason);
            }
            println!("\nYour deny list:");
            if view.user.is_empty() {
                println!("  (empty)");
            }
            for entry in &view.user {
                let origin = if entry.origin == "seed" {
                    "default"
                } else {
                    "added"
                };
                let note = if entry.note.is_empty() {
                    String::new()
                } else {
                    format!("  — {}", entry.note)
                };
                println!("  {} [{origin}]{note}", entry.path);
            }
            Ok(())
        }
        SandboxCommand::Deny { path, note } => {
            let upsert = sandbox_policy::add_user_deny(
                &db,
                HEADLESS_CLI_ACTOR,
                &path,
                note.as_deref().unwrap_or_default(),
            )
            .await?;
            let verb = if upsert.created {
                "Denied"
            } else {
                "Updated note for"
            };
            println!("{verb} {}", upsert.record.path);
            Ok(())
        }
        SandboxCommand::Allow { path } => {
            match sandbox_policy::remove_user_deny(&db, HEADLESS_CLI_ACTOR, &path).await? {
                Some(removed) => {
                    println!("Removed {} from the deny list", removed.path);
                    Ok(())
                }
                None => {
                    let check = sandbox_policy::check_path(&db, &policy_paths, &path).await?;
                    if check.source == Some(sandbox_policy::DenySource::Core) {
                        bail!("`{path}` is a built-in denial and cannot be removed");
                    }
                    bail!("`{path}` is not on your deny list");
                }
            }
        }
        SandboxCommand::Check { path } => {
            let check = sandbox_policy::check_path(&db, &policy_paths, &path).await?;
            let verdict = if check.denied { "DENIED" } else { "not denied" };
            println!("{verdict}: {}", check.resolved);
            if let Some(entry) = &check.matched_entry {
                let reason = check.reason.as_deref().unwrap_or_default();
                println!("  entry: {entry}  {reason}");
            }
            println!("  {}", check.explanation);
            Ok(())
        }
        SandboxCommand::Mode { mode } => {
            let Some(raw) = mode else {
                let current = db.sandbox_policy().cli_mode_default().await?;
                println!("{}", current.as_str());
                return Ok(());
            };
            let Some(mode) = CliMode::parse(&raw) else {
                bail!("unknown CLI mode `{raw}` (expected full_access or cli_default)");
            };
            sandbox_policy::set_cli_mode_default(&db, HEADLESS_CLI_ACTOR, mode).await?;
            println!("CLI run mode (default): {}", mode.as_str());
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn deny_allow_and_mode_round_trip_through_state_db() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let home = tmp.path().join("bshome");
        run_sandbox_command(
            &home,
            SandboxCommand::Deny {
                path: "~/clients/acme".to_owned(),
                note: Some("NDA".to_owned()),
            },
        )
        .await?;
        run_sandbox_command(&home, SandboxCommand::List { json: false }).await?;
        run_sandbox_command(
            &home,
            SandboxCommand::Allow {
                path: "~/clients/acme".to_owned(),
            },
        )
        .await?;
        assert!(run_sandbox_command(
            &home,
            SandboxCommand::Allow {
                path: "~/.ssh".to_owned()
            }
        )
        .await
        .is_err());
        run_sandbox_command(
            &home,
            SandboxCommand::Mode {
                mode: Some("cli-default".to_owned()),
            },
        )
        .await?;

        let db = StorageDb::open_and_migrate(AppPaths::new(&home).state_db_path()).await?;
        assert_eq!(
            db.sandbox_policy().cli_mode_default().await?,
            CliMode::CliDefault
        );
        let kinds: Vec<(String, String)> = db
            .audit()
            .list_audit_logs(None, None)
            .await?
            .into_iter()
            .map(|r| (r.actor, r.action_kind))
            .collect();
        for kind in [
            sandbox_policy::AUDIT_DENY_ADD,
            sandbox_policy::AUDIT_DENY_REMOVE,
            sandbox_policy::AUDIT_CLI_MODE_SET,
        ] {
            assert!(kinds.contains(&(HEADLESS_CLI_ACTOR.to_owned(), kind.to_owned())));
        }
        Ok(())
    }
}
