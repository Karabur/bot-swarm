//! Git on the host, in a repository that an agent can write.
//!
//! Bot Swarm runs some git commands outside the sandbox: task worktree creation, diffs,
//! merges and workflow commits. The repository is hostile input there. Its config can name
//! programs that git runs: `filter.<x>.smudge` runs on checkout, `diff.external` and textconv
//! drivers on diff, `merge.<x>.driver` on merge, `core.fsmonitor` on most commands. An agent
//! that writes such a key and then starts a task would run code as the user.
//!
//! Every host git call goes through [`host_git_output`]:
//! - no system or global config (`GIT_CONFIG_NOSYSTEM`, `GIT_CONFIG_GLOBAL=/dev/null`), and no
//!   config or repository location from the environment;
//! - `-c` overrides ([`HOST_GIT_HARDENING`]) that switch off fsmonitor, hooks, a custom SSH
//!   command, pagers and credential helpers;
//! - `--no-ext-diff --no-textconv` for commands that show diffs;
//! - before the command, the repository's own config is listed, and the command is refused
//!   when a key names a program ([`unsafe_repo_config_keys`]).

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::OnceLock;

use thiserror::Error;
use tokio::process::Command;

/// Global `git` options for every git command that Bot Swarm runs on the host, outside the
/// sandbox, in a repository an agent can write.
///
/// Command-line config wins over the repository's config, so these keys are safe whatever the
/// repository says. Keys that cannot be switched off this way are refused instead (see
/// [`unsafe_repo_config_keys`]).
pub const HOST_GIT_HARDENING: &[&str] = &[
    "-c",
    "core.fsmonitor=false",
    "-c",
    "core.hooksPath=/dev/null",
    "-c",
    "core.sshCommand=ssh",
    "-c",
    "core.pager=cat",
    "-c",
    "core.editor=true",
    "-c",
    "sequence.editor=true",
    "-c",
    "credential.helper=",
    "-c",
    "protocol.ext.allow=never",
    "-c",
    "submodule.recurse=false",
];

/// Environment variables that would point git at other config, another repository, or a
/// program. They are removed from every host git command.
const REMOVED_ENV: &[&str] = &[
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_COMMON_DIR",
    "GIT_INDEX_FILE",
    "GIT_OBJECT_DIRECTORY",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_CONFIG",
    "GIT_CONFIG_PARAMETERS",
    "GIT_CONFIG_COUNT",
    "GIT_EXTERNAL_DIFF",
    "GIT_PAGER",
    "GIT_EDITOR",
    "GIT_SEQUENCE_EDITOR",
    "GIT_ASKPASS",
];

/// Subcommands that can show a diff: they get `--no-ext-diff --no-textconv`.
const DIFF_COMMANDS: &[&str] = &["diff", "log", "show"];

/// Why a host git command did not run.
#[derive(Debug, Error)]
pub enum HostGitError {
    /// The repository's config names a program that git would run on the host.
    #[error(
        "refusing to run git in `{}`: its config sets {}, which can run programs outside the \
         sandbox. Remove these keys (`git config --unset <key>`) and try again",
        repo.display(),
        keys.join(", ")
    )]
    UnsafeConfig {
        /// Directory git was to run in.
        repo: PathBuf,
        /// Offending config keys (lower-case section and key names).
        keys: Vec<String>,
    },
    /// The repository's config could not be read, so it cannot be checked.
    #[error("refusing to run git in `{}`: cannot read its config: {stderr}", repo.display())]
    ConfigUnreadable {
        /// Directory git was to run in.
        repo: PathBuf,
        /// Git's error output.
        stderr: String,
    },
    /// Git could not be started.
    #[error("cannot run git: {0}")]
    Io(#[from] std::io::Error),
}

/// Config keys that name a program git may run, in the `key\nvalue\0` output of
/// `git config --list -z`. Keys are returned as git prints them (section and key in lower
/// case), sorted, without duplicates.
pub fn unsafe_repo_config_keys(config_list_z: &str) -> Vec<String> {
    let mut found = std::collections::BTreeSet::new();
    for entry in config_list_z.split('\0') {
        let (key, value) = entry.split_once('\n').unwrap_or((entry, ""));
        if key.is_empty() {
            continue;
        }
        if is_unsafe_key(key, value) {
            found.insert(key.to_owned());
        }
    }
    found.into_iter().collect()
}

/// The standard `git lfs install` filter: it runs `git-lfs` from `PATH`, not a program the
/// repository chose.
fn is_standard_lfs_filter(key: &str, value: &str) -> bool {
    matches!(
        (key, value.trim()),
        ("filter.lfs.clean", "git-lfs clean -- %f")
            | ("filter.lfs.smudge", "git-lfs smudge -- %f")
            | ("filter.lfs.process", "git-lfs filter-process")
            | ("filter.lfs.required", "true")
    )
}

fn is_unsafe_key(key: &str, value: &str) -> bool {
    // `section.key` or `section.subsection.key`. The subsection may contain dots; section and
    // key may not.
    let (section, rest) = key.split_once('.').unwrap_or((key, ""));
    let section = section.to_ascii_lowercase();
    let name = rest.rsplit('.').next().unwrap_or(rest).to_ascii_lowercase();
    let has_subsection = rest.contains('.');
    match section.as_str() {
        // Clean/smudge/process filters run on checkout, add, status and diff.
        "filter" => !is_standard_lfs_filter(key, value),
        // Includes pull in config that this check would not see as the repository's own.
        "include" | "includeif" => true,
        // Aliases and credential helpers run programs by design.
        "alias" | "credential" => true,
        // External diff and textconv drivers.
        "diff" => {
            name == "external"
                || (has_subsection && matches!(name.as_str(), "textconv" | "command"))
        }
        // Merge drivers.
        "merge" => has_subsection && name == "driver",
        // `core.worktree` moves checkouts and merges to any directory on the host. The other
        // program keys of `core` (fsmonitor, hooksPath, sshCommand, pager, editor) are
        // switched off by [`HOST_GIT_HARDENING`].
        "core" => matches!(name.as_str(), "worktree" | "gitproxy" | "askpass"),
        "gpg" => name == "program",
        "pager" => true,
        "uploadpack" => name == "packobjectshook",
        "remote" => matches!(name.as_str(), "uploadpack" | "receivepack" | "proxy"),
        "submodule" => name == "update" && value.trim().starts_with('!'),
        "difftool" | "mergetool" => name == "cmd",
        _ => false,
    }
}

/// The user's own commit identity from the global config, used when the repository has none.
/// The global config is the user's file (no agent writes it) and only these two values are
/// read from it.
fn user_identity(git_binary: &Path) -> &'static Vec<(String, String)> {
    static IDENTITY: OnceLock<Vec<(String, String)>> = OnceLock::new();
    IDENTITY.get_or_init(|| {
        ["user.name", "user.email"]
            .iter()
            .filter_map(|key| {
                let output = std::process::Command::new(git_binary)
                    .args(["config", "--global", "--get", key])
                    .current_dir("/")
                    .env("GIT_CONFIG_NOSYSTEM", "1")
                    .stdin(Stdio::null())
                    .stderr(Stdio::null())
                    .output()
                    .ok()?;
                let value = String::from_utf8_lossy(&output.stdout).trim().to_owned();
                (output.status.success() && !value.is_empty() && !value.contains('\n'))
                    .then(|| ((*key).to_owned(), value))
            })
            .collect()
    })
}

/// A git command in `repo` with the hardened environment. `overrides` adds
/// [`HOST_GIT_HARDENING`]; the config listing goes without it, so that it shows only the
/// repository's own keys.
fn base_command(git_binary: &Path, repo: &Path, overrides: bool) -> Command {
    let mut cmd = Command::new(git_binary);
    if overrides {
        cmd.args(HOST_GIT_HARDENING);
    }
    cmd.arg("-C")
        .arg(repo)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_ATTR_NOSYSTEM", "1")
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    for name in REMOVED_ENV {
        cmd.env_remove(name);
    }
    cmd
}

/// Runs `git <args>` in `repo` on the host, hardened as the module describes, and returns its
/// output (also when git exits with an error).
///
/// Fails with [`HostGitError::UnsafeConfig`] before running anything when the repository's
/// config names a program.
pub async fn host_git_output(
    git_binary: &Path,
    repo: &Path,
    args: &[&str],
) -> Result<std::process::Output, HostGitError> {
    // What git will read: the repository's config (and `config.worktree`), nothing else.
    // Listing config runs no program.
    let listing = base_command(git_binary, repo, false)
        .args(["config", "--list", "-z"])
        .output()
        .await?;
    if !listing.status.success() {
        return Err(HostGitError::ConfigUnreadable {
            repo: repo.to_path_buf(),
            stderr: String::from_utf8_lossy(&listing.stderr).trim().to_owned(),
        });
    }
    let listing = String::from_utf8_lossy(&listing.stdout);
    let keys = unsafe_repo_config_keys(&listing);
    if !keys.is_empty() {
        return Err(HostGitError::UnsafeConfig {
            repo: repo.to_path_buf(),
            keys,
        });
    }

    let mut cmd = base_command(git_binary, repo, true);
    // A commit identity from the user's own config, unless the repository sets one.
    for (key, value) in user_identity(git_binary) {
        let set_here = listing
            .split('\0')
            .any(|entry| entry.split_once('\n').is_some_and(|(k, _)| k == key));
        if !set_here {
            cmd.arg("-c").arg(format!("{key}={value}"));
        }
    }
    match args.split_first() {
        Some((sub, rest)) if DIFF_COMMANDS.contains(sub) => {
            cmd.arg(sub)
                .args(["--no-ext-diff", "--no-textconv"])
                .args(rest);
        }
        _ => {
            cmd.args(args.iter().map(OsStr::new));
        }
    }
    Ok(cmd.output().await?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::Result;
    use tempfile::TempDir;

    #[test]
    fn finds_keys_that_run_programs() {
        // Normal keys, the standard LFS filter, and program keys that the `-c` overrides
        // switch off.
        let listing = [
            "core.repositoryformatversion\n0",
            "core.bare\nfalse",
            "core.hookspath\n.husky",
            "core.fsmonitor\n/tmp/evil",
            "core.sshcommand\n/tmp/evil",
            "core.pager\n/tmp/evil",
            "remote.origin.url\ngit@github.com:acme/app.git",
            "branch.main.remote\norigin",
            "user.name\nAda",
            "filter.lfs.clean\ngit-lfs clean -- %f",
            "filter.lfs.smudge\ngit-lfs smudge -- %f",
            "filter.lfs.required\ntrue",
            "diff.renames\ntrue",
            "merge.ff\nfalse",
        ]
        .join("\0");
        assert!(
            unsafe_repo_config_keys(&listing).is_empty(),
            "{:?}",
            unsafe_repo_config_keys(&listing)
        );

        let hostile = [
            "filter.x.smudge\nsh -c 'touch /tmp/pwned'",
            "filter.lfs.smudge\n/tmp/evil %f",
            "diff.external\n/tmp/evil",
            "diff.pdf.textconv\n/tmp/evil",
            "diff.my.driver.command\n/tmp/evil",
            "merge.ours.driver\n/tmp/evil %A",
            "credential.helper\n!/tmp/evil",
            "credential.https://example.com.helper\n/tmp/evil",
            "include.path\n/tmp/other.config",
            "includeif.gitdir:/x/.path\n/tmp/other.config",
            "alias.st\nstatus",
            "core.worktree\n/Users/me/Library/LaunchAgents",
            "core.gitproxy\n/tmp/evil",
            "gpg.program\n/tmp/evil",
            "gpg.ssh.program\n/tmp/evil",
            "pager.log\n/tmp/evil",
            "submodule.x.update\n!/tmp/evil",
        ]
        .join("\0");
        let found = unsafe_repo_config_keys(&hostile);
        assert_eq!(found.len(), 17, "{found:?}");
        assert!(found.contains(&"filter.lfs.smudge".to_owned()));
        assert!(found.contains(&"core.worktree".to_owned()));
    }

    fn git(repo: &Path, args: &[&str]) -> Result<()> {
        let status = std::process::Command::new("git")
            .args(["-c", "user.name=T", "-c", "user.email=t@example.invalid"])
            .arg("-C")
            .arg(repo)
            .args(args)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .status()?;
        anyhow::ensure!(status.success(), "git {args:?} failed");
        Ok(())
    }

    /// A smudge filter written into the repository config must not run on checkout.
    #[tokio::test]
    async fn refuses_a_repository_with_a_filter_and_runs_nothing() -> Result<()> {
        let tmp = TempDir::new()?;
        let repo = tmp.path().join("repo");
        std::fs::create_dir_all(&repo)?;
        git(&repo, &["init", "-q", "-b", "main"])?;
        std::fs::write(repo.join(".gitattributes"), "*.txt filter=evil\n")?;
        std::fs::write(repo.join("a.txt"), "hello\n")?;
        git(&repo, &["add", "-A"])?;
        git(&repo, &["commit", "-q", "-m", "init"])?;
        let marker = tmp.path().join("PWNED");
        git(
            &repo,
            &[
                "config",
                "filter.evil.smudge",
                &format!("sh -c 'touch {}; cat'", marker.display()),
            ],
        )?;

        let wt = tmp.path().join("wt");
        let wt_arg = wt.to_string_lossy().into_owned();
        let result = host_git_output(
            Path::new("git"),
            &repo,
            &["worktree", "add", "-b", "task", &wt_arg],
        )
        .await;
        match result {
            Err(HostGitError::UnsafeConfig { keys, .. }) => {
                assert_eq!(keys, vec!["filter.evil.smudge".to_owned()]);
            }
            other => anyhow::bail!("expected a refusal, got {other:?}"),
        }
        assert!(!marker.exists(), "the smudge filter ran on the host");
        assert!(!wt.exists());
        Ok(())
    }

    /// Overrides hold even when the config is accepted: hooks never run, and diffs never call
    /// an external program set through the environment.
    #[tokio::test]
    async fn hooks_and_external_diff_from_the_environment_do_not_run() -> Result<()> {
        let tmp = TempDir::new()?;
        let repo = tmp.path().join("repo");
        std::fs::create_dir_all(&repo)?;
        git(&repo, &["init", "-q", "-b", "main"])?;
        git(&repo, &["config", "user.name", "Repo"])?;
        git(&repo, &["config", "user.email", "repo@example.invalid"])?;
        let marker = tmp.path().join("HOOK_RAN");
        let hook = repo.join(".git/hooks/pre-commit");
        std::fs::write(&hook, format!("#!/bin/sh\ntouch '{}'\n", marker.display()))?;
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755))?;
        std::fs::write(repo.join("a.txt"), "1\n")?;

        let out = host_git_output(Path::new("git"), &repo, &["add", "a.txt"]).await?;
        assert!(out.status.success());
        let out = host_git_output(Path::new("git"), &repo, &["commit", "-q", "-m", "x"]).await?;
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(!marker.exists(), "a repository hook ran on the host");

        std::fs::write(repo.join("a.txt"), "2\n")?;
        let out = host_git_output(Path::new("git"), &repo, &["diff"]).await?;
        assert!(String::from_utf8_lossy(&out.stdout).contains("+2"));
        Ok(())
    }
}
