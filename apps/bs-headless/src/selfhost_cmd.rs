//! `bot-swarm-daemon selfhost install`: writes the self-host template (a Project and the
//! Builder Bot) into `<repo>/.bot-swarm/` of a Bot Swarm checkout.
//!
//! The templates are the files in `examples/self-host/`, embedded at build time. The command
//! only writes files. The app still asks the user to trust `project.toml` and `bot.toml`
//! before the Builder can run, so nothing here bypasses the approval panel.
//! (`project.settings.toml`, the Project's name and Bots, needs no approval.)

use anyhow::{bail, Context, Result};
use bs_proto::{BotManifest, ProjectConfig, ProjectManifest, ProjectSettings};
use bs_storage::{init_bot_workspace, ProjectPaths};
use clap::{Args, Subcommand};
use std::path::{Path, PathBuf};

const PROJECT_TOML: &str = include_str!("../../../examples/self-host/project.toml");
const PROJECT_SETTINGS_TOML: &str =
    include_str!("../../../examples/self-host/project.settings.toml");
const BUILDER_BOT_TOML: &str = include_str!("../../../examples/self-host/bots/builder/bot.toml");
const BUILDER_SOUL_MD: &str = include_str!("../../../examples/self-host/bots/builder/SOUL.md");
const BUILDER_AGENTS_MD: &str = include_str!("../../../examples/self-host/bots/builder/AGENTS.md");

/// Bots of the template: (folder name, `bot.toml`, `SOUL.md`, `AGENTS.md`).
const BOTS: &[(&str, &str, &str, &str)] = &[(
    "builder",
    BUILDER_BOT_TOML,
    BUILDER_SOUL_MD,
    BUILDER_AGENTS_MD,
)];

#[derive(Debug, Args)]
pub struct SelfhostArgs {
    #[command(subcommand)]
    pub command: SelfhostCommand,
}

/// Self-host commands.
#[derive(Debug, Subcommand)]
pub enum SelfhostCommand {
    /// Write the self-host template (Project, Builder Bot) into `<repo>/.bot-swarm/`. Works
    /// without the daemon.
    Install {
        /// The Bot Swarm repository checkout.
        #[arg(long, default_value = ".")]
        repo: PathBuf,
        /// Overwrite template files that already exist.
        #[arg(long)]
        force: bool,
    },
}

/// Runs one `selfhost` subcommand.
pub async fn run(args: SelfhostArgs) -> Result<()> {
    match args.command {
        SelfhostCommand::Install { repo, force } => {
            let repo = install(&repo, force).await?;
            println!(
                "Installed the self-host template in {}. Next: open the repository in Bot \
                 Swarm, trust project.toml and bot.toml in the approval panel of the chat, enable \
                 bundled.sandbox.toolchain and bundled.sandbox.self-dev for Builder, and start \
                 a chat.",
                repo.join(".bot-swarm").display()
            );
            Ok(())
        }
    }
}

/// Writes the template into `<repo>/.bot-swarm/`. Returns the repository path it used.
pub async fn install(repo: &Path, force: bool) -> Result<PathBuf> {
    if !repo.join("Cargo.toml").is_file() || !repo.join(".git").exists() {
        bail!(
            "{} is not a Bot Swarm repository checkout (Cargo.toml and .git are required)",
            repo.display()
        );
    }
    let repo = std::fs::canonicalize(repo)
        .with_context(|| format!("could not resolve {}", repo.display()))?;
    let paths = ProjectPaths::for_repo(&repo);
    if paths.project_toml().exists() && !force {
        bail!(
            "{} already exists; pass --force to overwrite",
            paths.project_toml().display()
        );
    }

    let config: ProjectConfig =
        toml::from_str(PROJECT_TOML).context("the embedded project.toml does not parse")?;
    let settings: ProjectSettings = toml::from_str(PROJECT_SETTINGS_TOML)
        .context("the embedded project.settings.toml does not parse")?;
    paths
        .init_project_workspace(&ProjectManifest::from_parts(config, settings))
        .await
        .context("could not write project.toml")?;

    for (slug, bot_toml, soul, agents) in BOTS {
        let dir = paths.bots_dir().join(slug);
        if dir.exists() && !force {
            continue;
        }
        let manifest: BotManifest = toml::from_str(bot_toml)
            .with_context(|| format!("the embedded {slug}/bot.toml does not parse"))?;
        init_bot_workspace(&dir, &manifest, soul, agents)
            .await
            .with_context(|| format!("could not write the {slug} Bot"))?;
    }
    Ok(repo)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn checkout() -> TempDir {
        let dir = TempDir::new().expect("temp dir");
        std::fs::write(dir.path().join("Cargo.toml"), "[workspace]\n").expect("Cargo.toml");
        std::fs::create_dir(dir.path().join(".git")).expect(".git");
        dir
    }

    #[tokio::test]
    async fn install_writes_parseable_templates() {
        let repo = checkout();
        install(repo.path(), false).await.expect("install");
        let root = repo.path().join(".bot-swarm");

        let project: ProjectConfig =
            toml::from_str(&std::fs::read_to_string(root.join("project.toml")).expect("read"))
                .expect("project.toml");
        assert_eq!(project.project_id.as_str(), "proj_bot_swarm");
        let settings: ProjectSettings = toml::from_str(
            &std::fs::read_to_string(root.join("project.settings.toml")).expect("read"),
        )
        .expect("project.settings.toml");
        assert_eq!(settings.name, "Bot Swarm");

        let builder = root.join("bots/builder");
        let bot: BotManifest =
            toml::from_str(&std::fs::read_to_string(builder.join("bot.toml")).expect("read"))
                .expect("bot.toml");
        assert_eq!(bot.name, "Builder");
        assert_eq!(
            std::fs::read_to_string(builder.join("SOUL.md")).expect("SOUL.md"),
            BUILDER_SOUL_MD
        );
        assert_eq!(
            std::fs::read_to_string(builder.join("AGENTS.md")).expect("AGENTS.md"),
            BUILDER_AGENTS_MD
        );
        // The template has no workflows: a self-update ships a change.
        assert!(!root.join("workflows/swarm-implement.yaml").exists());
    }

    #[tokio::test]
    async fn install_refuses_to_overwrite_without_force() {
        let repo = checkout();
        install(repo.path(), false).await.expect("first install");
        let err = install(repo.path(), false)
            .await
            .expect_err("second install without --force");
        assert!(err.to_string().contains("--force"), "{err}");

        let agents = repo.path().join(".bot-swarm/bots/builder/AGENTS.md");
        std::fs::write(&agents, "changed").expect("write");
        install(repo.path(), true)
            .await
            .expect("install with --force");
        assert_eq!(
            std::fs::read_to_string(&agents).expect("read"),
            BUILDER_AGENTS_MD
        );
    }

    #[tokio::test]
    async fn install_rejects_a_directory_that_is_not_a_repository() {
        let dir = TempDir::new().expect("temp dir");
        let err = install(dir.path(), false)
            .await
            .expect_err("not a checkout");
        let text = err.to_string();
        assert!(
            text.contains("Cargo.toml") && text.contains(".git"),
            "{text}"
        );
        assert!(!dir.path().join(".bot-swarm").exists());
    }
}
