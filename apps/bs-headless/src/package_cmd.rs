//! `bot-swarm-daemon package ...`: export packages, import them from Git, and show the
//! logic plugins.

use crate::admin::{AdminRequest, AdminResponse};
use crate::provider_cli::admin;
use anyhow::{bail, Context, Result};
use bs_plugins::{export_zip, OverlayResolver, PackageLayer};
use bs_storage::AppPaths;
use clap::{Args, Subcommand};
use std::path::{Path, PathBuf};

#[derive(Debug, Args)]
pub struct PackageArgs {
    /// Override Bot Swarm home directory (defaults to `$BOT_SWARM_HOME` or `~/.bot-swarm`).
    #[arg(long, global = true)]
    pub home: Option<PathBuf>,
    #[command(subcommand)]
    pub command: PackageCommand,
}

/// Package commands.
#[derive(Debug, Subcommand)]
pub enum PackageCommand {
    /// Write the active copy of a package (local, installed or bundled) to a `.zip` file
    /// that `package_import_zip` accepts. Works without the daemon.
    Export {
        package_id: String,
        /// Output file (must end in `.zip`).
        out: PathBuf,
    },
    /// Fetch a package from a Git repository at a tag, branch or commit, run the Core
    /// security review, and install it when the review passes. A failed review installs
    /// nothing and prints the findings.
    ImportGit {
        /// Repository: https://, ssh://, git://, file://, user@host:path, or an absolute path
        /// (plain http:// is refused).
        url: String,
        /// Tag, branch or commit to fetch.
        #[arg(long = "ref", default_value = "main")]
        git_ref: String,
    },
    /// Run the security review of an installed package again. A pass lets it run; a fail
    /// stops it.
    Review { package_id: String },
    /// Show the logic plugins of the running daemon and their tools.
    Plugins {
        /// Print as JSON.
        #[arg(long)]
        json: bool,
    },
}

/// Runs one `package` subcommand for the node at `home`.
pub async fn run_package_command(home: &Path, command: PackageCommand) -> Result<()> {
    match command {
        PackageCommand::Export { package_id, out } => {
            let written = export_package(home, &package_id, &out)?;
            println!("{written}");
            Ok(())
        }
        PackageCommand::ImportGit { url, git_ref } => {
            match admin(home, &AdminRequest::PackageImportGit { url, git_ref }).await? {
                AdminResponse::PackageImport { outcome } => match outcome {
                    bs_core::PackageImportOutcome::Installed {
                        package_id,
                        version,
                        permission_delta,
                        review,
                        ..
                    } => {
                        println!(
                            "Installed `{package_id}` v{version}. Security review passed: {}",
                            review.summary
                        );
                        if permission_delta.has_additions() {
                            println!(
                                "It asks for new permissions: {}",
                                serde_json::to_string(&permission_delta)?
                            );
                        }
                        Ok(())
                    }
                    bs_core::PackageImportOutcome::ReviewFailed { package_id, review } => {
                        bail!(
                            "`{package_id}` was not installed: the security review failed.\n{}",
                            review_text(&review)
                        )
                    }
                    bs_core::PackageImportOutcome::ValidationFailed { errors } => {
                        bail!("the package was not installed:\n{}", errors.join("\n"))
                    }
                },
                AdminResponse::Error { message } => bail!("{message}"),
                other => bail!("unexpected admin response: {other:?}"),
            }
        }
        PackageCommand::Review { package_id } => {
            match admin(home, &AdminRequest::PackageReview { package_id }).await? {
                AdminResponse::PackageReview { review } => {
                    println!("{}", review_text(&review));
                    if review.passed() {
                        Ok(())
                    } else {
                        bail!("the security review failed; the package does not run")
                    }
                }
                AdminResponse::Error { message } => bail!("{message}"),
                other => bail!("unexpected admin response: {other:?}"),
            }
        }
        PackageCommand::Plugins { json } => {
            let (plugins, package_errors) = match admin(home, &AdminRequest::LogicPlugins).await? {
                AdminResponse::LogicPlugins {
                    plugins,
                    package_errors,
                } => (plugins, package_errors),
                AdminResponse::Error { message } => bail!("{message}"),
                other => bail!("unexpected admin response: {other:?}"),
            };
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "plugins": plugins,
                        "package_errors": package_errors,
                    }))?
                );
                return Ok(());
            }
            for err in &package_errors {
                println!("skipped package {}: {}", err.path.display(), err.error);
            }
            if plugins.is_empty() {
                println!("No logic plugins.");
            } else {
                for plugin in plugins {
                    let state = match &plugin.state {
                        bs_runtime::LogicPluginState::Loaded => "loaded".to_owned(),
                        bs_runtime::LogicPluginState::Failed { error } => {
                            format!("failed: {error}")
                        }
                        bs_runtime::LogicPluginState::Stopped { reason } => {
                            format!("stopped: {reason}")
                        }
                    };
                    println!(
                        "{} {} ({}) {state}; tools: {}; agents: {}",
                        plugin.id,
                        plugin.version,
                        plugin.layer,
                        if plugin.tools.is_empty() {
                            "none".to_owned()
                        } else {
                            plugin.tools.join(", ")
                        },
                        if plugin.agents.is_empty() {
                            "none".to_owned()
                        } else {
                            plugin.agents.join(", ")
                        }
                    );
                }
            }
            Ok(())
        }
    }
}

/// Writes the active copy of `package_id` to `out` and returns a one-line summary.
pub fn export_package(home: &Path, package_id: &str, out: &Path) -> Result<String> {
    bs_plugins::validate_package_id(package_id)?;
    if out.extension().and_then(|e| e.to_str()) != Some("zip") {
        bail!("the export file name must end in `.zip`");
    }
    let overlay = OverlayResolver::from_app_paths(&AppPaths::new(home.to_path_buf()));
    let pkg = overlay
        .resolve(package_id)?
        .with_context(|| format!("package `{package_id}` is not installed"))?;
    export_zip(&pkg.path, out).with_context(|| format!("failed to write {}", out.display()))?;
    let layer = match pkg.layer {
        PackageLayer::Local => "local",
        PackageLayer::Installed => "installed",
        PackageLayer::Bundled => "bundled",
    };
    Ok(format!(
        "Exported `{}` v{} ({layer}) to {}",
        pkg.id,
        pkg.manifest.version,
        out.display()
    ))
}

/// A review as lines for the terminal: verdict, summary, findings.
fn review_text(review: &bs_core::PackageReview) -> String {
    let mut out = format!(
        "Verdict: {} ({})\n{}",
        review.verdict.as_str(),
        review.model,
        review.summary
    );
    for finding in &review.findings {
        out.push_str(&format!(
            "\n- [{}] {}: {}",
            finding.severity, finding.file, finding.issue
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn export_writes_the_active_copy_and_round_trips() -> Result<()> {
        let tmp = tempfile::TempDir::new()?;
        let home = tmp.path().join("home");
        let paths = AppPaths::new(home.clone());
        let pkg = paths.packages_installed_dir().join("acme.tool");
        std::fs::create_dir_all(&pkg)?;
        std::fs::write(
            pkg.join("manifest.toml"),
            "id = \"acme.tool\"\nkind = \"plugin\"\nversion = \"0.2.0\"\napi_version = 1\n",
        )?;
        std::fs::write(pkg.join("plugin.js"), "bs.kv.set('x', 1);\n")?;

        let out = tmp.path().join("export/acme.tool.zip");
        let summary = export_package(&home, "acme.tool", &out)?;
        assert!(summary.contains("v0.2.0 (installed)"), "{summary}");

        // The archive imports back to the same files.
        let back = tmp.path().join("back");
        let manifest = bs_plugins::import_zip(&out, &back)?;
        assert_eq!(manifest.id, "acme.tool");
        assert_eq!(
            std::fs::read_to_string(back.join("acme.tool/plugin.js"))?,
            "bs.kv.set('x', 1);\n"
        );

        assert!(export_package(&home, "acme.tool", &tmp.path().join("x.tar")).is_err());
        assert!(export_package(&home, "missing", &out).is_err());
        assert!(export_package(&home, "../etc", &out).is_err());
        Ok(())
    }
}
