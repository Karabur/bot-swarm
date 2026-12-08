//! `bot-swarm-daemon selfdev ...`: tools for the self-update system.
//!
//! `selfdev check` runs the same sandboxed build that a Bot's `self_update.request` starts,
//! for a commit of your choice, and installs nothing. Use it to see whether a commit builds
//! in the self-update sandbox, and (with `--promote`) to prepare the build area, so that the
//! first self-update builds only what changed.

use anyhow::{bail, Context, Result};
use bs_runtime::self_update::{self, BuildEnv, BuildProfile};
use bs_sandbox::{KernelSandboxRunner, SandboxRunner};
use clap::{Args, Subcommand};
use std::path::{Path, PathBuf};
use std::sync::Arc;

#[derive(Debug, Args)]
pub struct SelfdevArgs {
    /// Override Bot Swarm home directory (defaults to `$BOT_SWARM_HOME` or `~/.bot-swarm`).
    #[arg(long, global = true)]
    pub home: Option<PathBuf>,
    #[command(subcommand)]
    pub command: SelfdevCommand,
}

/// Self-update commands.
#[derive(Debug, Subcommand)]
pub enum SelfdevCommand {
    /// Build a commit in the self-update sandbox. Nothing is installed.
    Check {
        /// The Bot Swarm repository checkout.
        #[arg(long, default_value = ".")]
        repo: PathBuf,
        /// The commit to build (a committed revision; uncommitted changes are not built).
        #[arg(long, default_value = "HEAD")]
        commit: String,
        /// Build the release profile (default: debug, as self-updates do).
        #[arg(long)]
        release: bool,
        /// Keep the result as the trusted build area. Only for a commit that you trust: later
        /// self-updates reuse its build caches.
        #[arg(long)]
        promote: bool,
    },
}

/// Runs one `selfdev` subcommand against the Bot Swarm home `home`.
pub async fn run(home: &Path, command: SelfdevCommand) -> Result<()> {
    match command {
        SelfdevCommand::Check {
            repo,
            commit,
            release,
            promote,
        } => check(home, &repo, &commit, release, promote).await,
    }
}

async fn check(home: &Path, repo: &Path, commit: &str, release: bool, promote: bool) -> Result<()> {
    let repo = repo
        .canonicalize()
        .with_context(|| format!("cannot open the repository {}", repo.display()))?;
    let user_home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .context("HOME is not set")?;
    let sandbox: Arc<dyn SandboxRunner> = Arc::new(
        KernelSandboxRunner::auto_detect()
            .context("the kernel sandbox is not available; the build cannot run safely")?,
    );
    let env = BuildEnv {
        bot_swarm_home: home.to_path_buf(),
        search_path: bs_runtime::default_search_path(Some(&user_home)),
        user_home,
        sandbox,
    };
    let profile = if release {
        BuildProfile::Release
    } else {
        BuildProfile::Debug
    };
    println!(
        "Building {commit} of {} in the self-update sandbox. The build step has no \
         network. This takes some minutes the first time.",
        repo.display()
    );
    match self_update::check_commit(&env, &repo, commit, profile, promote).await {
        Ok(outcome) => {
            println!(
                "The build passed in {} s (build ID {}).",
                outcome.seconds, outcome.build_id
            );
            if promote {
                println!("The build area is now the trusted area for later self-updates.");
            }
            Ok(())
        }
        Err((err, log)) => {
            if let Ok(text) = std::fs::read_to_string(&log) {
                let lines: Vec<&str> = text.lines().collect();
                let from = lines.len().saturating_sub(60);
                eprintln!("--- end of {} ---", log.display());
                for line in &lines[from..] {
                    eprintln!("{line}");
                }
            }
            bail!("{err}")
        }
    }
}
