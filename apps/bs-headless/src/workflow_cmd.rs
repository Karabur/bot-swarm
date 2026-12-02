//! `bot-swarm-daemon workflow ...`: answer workflow steps that wait for approval.

use crate::admin::{AdminRequest, AdminResponse};
use crate::provider_cli::admin;
use anyhow::{bail, Result};
use clap::{Args, Subcommand};
use std::path::{Path, PathBuf};

#[derive(Debug, Args)]
pub struct WorkflowArgs {
    /// Override Bot Swarm home directory (defaults to `$BOT_SWARM_HOME` or `~/.bot-swarm`).
    #[arg(long, global = true)]
    pub home: Option<PathBuf>,
    #[command(subcommand)]
    pub command: WorkflowCommand,
}

/// Workflow commands.
#[derive(Debug, Subcommand)]
pub enum WorkflowCommand {
    /// List the workflow steps that wait for your approval.
    Approvals {
        /// Print as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Approve a paused step; the workflow continues.
    Approve { session_id: String, step_id: String },
    /// Deny a paused step; the workflow stops as failed.
    Deny { session_id: String, step_id: String },
}

/// Runs one `workflow` subcommand against the daemon at `home`.
pub async fn run_workflow_command(home: &Path, command: WorkflowCommand) -> Result<()> {
    let (session_id, step_id, approved) = match command {
        WorkflowCommand::Approvals { json } => {
            let items = match admin(home, &AdminRequest::WorkflowApprovals).await? {
                AdminResponse::WorkflowApprovals { items } => items,
                AdminResponse::Error { message } => bail!("{message}"),
                other => bail!("unexpected admin response: {other:?}"),
            };
            if json {
                println!("{}", serde_json::to_string_pretty(&items)?);
            } else if items.is_empty() {
                println!("No workflow waits for approval.");
            } else {
                for item in items {
                    println!(
                        "{} {}  workflow `{}`, step `{}`: {}",
                        item.session_id,
                        item.session_title.as_deref().unwrap_or(""),
                        item.workflow_id,
                        item.step_id,
                        item.prompt
                    );
                }
            }
            return Ok(());
        }
        WorkflowCommand::Approve {
            session_id,
            step_id,
        } => (session_id, step_id, true),
        WorkflowCommand::Deny {
            session_id,
            step_id,
        } => (session_id, step_id, false),
    };
    let request = AdminRequest::WorkflowApprovalResolve {
        session_id,
        step_id,
        approved,
    };
    match admin(home, &request).await? {
        AdminResponse::WorkflowApprovalResolved => {
            println!(
                "{}",
                if approved {
                    "Approved; the workflow continues."
                } else {
                    "Denied; the workflow stops."
                }
            );
            Ok(())
        }
        AdminResponse::Error { message } => bail!("{message}"),
        other => bail!("unexpected admin response: {other:?}"),
    }
}
