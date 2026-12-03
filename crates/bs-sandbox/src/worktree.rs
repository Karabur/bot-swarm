//! Git worktree isolation and branch lifecycle management (`T2.6`, `FR-S13`).

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use bs_proto::{BotId, SessionId};
use serde::{Deserialize, Serialize};
use thiserror::Error;
use tokio::sync::Mutex;

use crate::host_git::{host_git_output, HostGitError};

/// Metadata describing an isolated git worktree checked out for a single Bot task session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskWorktree {
    /// Task session identifier owning this worktree.
    pub session_id: SessionId,
    /// Bot identifier owning this worktree.
    pub bot_id: BotId,
    /// Dedicated git branch created for this task (`bs/<bot_slug>/<slug>-<short_sess_id>`).
    pub branch_name: String,
    /// Filesystem path of the checked-out worktree directory.
    pub worktree_path: PathBuf,
    /// Commit SHA from which `branch_name` was branched.
    pub base_commit: String,
}

/// Summary of tracked and untracked changes inside a [`TaskWorktree`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorktreeSummary {
    /// Sorted list of files modified, added, deleted, or untracked relative to `base_commit`.
    pub changed_files: Vec<String>,
    /// Raw output of `git status --porcelain`.
    pub porcelain_status: String,
    /// Unified diff of all tracked changes compared against `base_commit`.
    pub unified_diff: String,
}

impl WorktreeSummary {
    /// Returns the number of changed files reported in [`Self::changed_files`].
    pub fn changed_files_count(&self) -> usize {
        self.changed_files.len()
    }
}

/// Result of attempting to integrate a [`TaskWorktree`] branch back into the repository's `HEAD`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum MergeOutcome {
    /// Branch fast-forwarded or merged cleanly into `HEAD` at `commit_sha`.
    MergedCleanly {
        /// Resulting `HEAD` commit SHA on the target branch.
        commit_sha: String,
    },
    /// Worktree branch had no commits ahead of `HEAD`.
    NoChanges,
    /// Merge produced conflicts; the merge was aborted cleanly so `HEAD` remains untouched.
    ConflictDetected {
        /// Paths of files with unmerged conflict markers.
        conflicting_files: Vec<String>,
    },
}

/// Errors returned by [`WorktreeManager`].
#[derive(Debug, Error)]
pub enum WorktreeError {
    /// A `git` subprocess exited with a non-zero status.
    #[error("git command `{}` failed (exit {exit_code:?}): {stderr}", args.join(" "))]
    GitCommandFailed {
        /// Arguments passed directly to `git`.
        args: Vec<String>,
        /// Process exit code if available.
        exit_code: Option<i32>,
        /// Captured stderr output.
        stderr: String,
    },

    /// Provided identifier or slug was invalid for worktree/branch creation.
    #[error("invalid worktree parameter: {0}")]
    InvalidInput(String),

    /// Filesystem or process-spawning I/O error.
    #[error("worktree I/O error: {0}")]
    Io(#[from] std::io::Error),

    /// The merge was not started because it could lose work or land in the wrong place.
    #[error("merge refused: {0}")]
    MergeRefused(String),

    /// Host git refused the repository (its config names a program git would run).
    #[error(transparent)]
    HostGit(HostGitError),
}

impl From<HostGitError> for WorktreeError {
    fn from(err: HostGitError) -> Self {
        match err {
            HostGitError::Io(io) => Self::Io(io),
            other => Self::HostGit(other),
        }
    }
}

/// Manages per-session `git worktree` checkouts, diffs, merges, and cleanup.
///
/// All `git` commands are executed directly with explicit argument vectors via
/// [`tokio::process::Command`] (never `sh -c`).
#[derive(Debug)]
pub struct WorktreeManager {
    git_binary: PathBuf,
    merge_lock: Mutex<()>,
}

impl Default for WorktreeManager {
    fn default() -> Self {
        Self::new()
    }
}

impl WorktreeManager {
    /// Creates a manager invoking `git` from `PATH`.
    pub fn new() -> Self {
        Self {
            git_binary: PathBuf::from("git"),
            merge_lock: Mutex::new(()),
        }
    }

    /// Creates a manager using a specific `git` binary path.
    pub fn with_git_binary(git_binary: impl Into<PathBuf>) -> Self {
        Self {
            git_binary: git_binary.into(),
            merge_lock: Mutex::new(()),
        }
    }

    /// Creates branch `bs/<bot_slug>/<slug>-<short_sess_id>` from `HEAD` and checks out a
    /// dedicated worktree at `<worktrees_base_dir>/<session_id>`.
    pub async fn create_task_worktree(
        &self,
        repo_root: &Path,
        worktrees_base_dir: &Path,
        bot_id: &BotId,
        session_id: &SessionId,
        slug: &str,
    ) -> Result<TaskWorktree, WorktreeError> {
        if bot_id.as_str().trim().is_empty() {
            return Err(WorktreeError::InvalidInput(
                "bot_id cannot be empty".to_owned(),
            ));
        }
        if session_id.as_str().trim().is_empty() {
            return Err(WorktreeError::InvalidInput(
                "session_id cannot be empty".to_owned(),
            ));
        }

        let bot_slug = sanitize_branch_component(
            bot_id
                .as_str()
                .strip_prefix("bot_")
                .unwrap_or(bot_id.as_str()),
            "bot",
        );
        let task_slug = sanitize_branch_component(slug, "task");
        let short_sess_id = short_session_suffix(session_id.as_str());
        let branch_name = format!("bs/{bot_slug}/{task_slug}-{short_sess_id}");
        let worktree_path = worktrees_base_dir.join(session_id.as_str());

        tokio::fs::create_dir_all(worktrees_base_dir).await?;

        let base_commit = self
            .run_git_checked(repo_root, &["rev-parse", "HEAD"])
            .await?
            .trim()
            .to_owned();

        let wt_path_str = worktree_path.to_string_lossy().into_owned();
        self.run_git_checked(
            repo_root,
            &[
                "worktree",
                "add",
                "-b",
                &branch_name,
                &wt_path_str,
                &base_commit,
            ],
        )
        .await?;

        tracing::debug!(
            branch = %branch_name,
            worktree = %worktree_path.display(),
            base_commit = %base_commit,
            "created isolated task git worktree"
        );

        Ok(TaskWorktree {
            session_id: session_id.clone(),
            bot_id: bot_id.clone(),
            branch_name,
            worktree_path,
            base_commit,
        })
    }

    /// Rebuilds a [`TaskWorktree`] handle for an existing worktree from persisted session metadata
    /// (for example after a daemon restart). `base_commit` is resolved as
    /// `git merge-base HEAD <branch_name>` in `repo_root`.
    pub async fn reopen_task_worktree(
        &self,
        repo_root: &Path,
        session_id: &SessionId,
        bot_id: &BotId,
        branch_name: &str,
        worktree_path: &Path,
    ) -> Result<TaskWorktree, WorktreeError> {
        let is_dir = tokio::fs::metadata(worktree_path)
            .await
            .map(|m| m.is_dir())
            .unwrap_or(false);
        if !is_dir {
            return Err(WorktreeError::InvalidInput(format!(
                "worktree directory `{}` does not exist",
                worktree_path.display()
            )));
        }
        let base_commit = self
            .run_git_checked(repo_root, &["merge-base", "HEAD", branch_name])
            .await?
            .trim()
            .to_owned();
        Ok(TaskWorktree {
            session_id: session_id.clone(),
            bot_id: bot_id.clone(),
            branch_name: branch_name.to_owned(),
            worktree_path: worktree_path.to_path_buf(),
            base_commit,
        })
    }

    /// Makes sure the worktree of a persisted task session exists, then returns its handle.
    ///
    /// An existing directory is reopened as with [`Self::reopen_task_worktree`]. A missing one
    /// (deleted by hand or by a cleaner while the host was down) is checked out again at
    /// `worktree_path`: on `branch_name` when the branch still exists, else on a new branch of
    /// that name made from `HEAD`. The task must never fall back to the shared checkout.
    pub async fn restore_task_worktree(
        &self,
        repo_root: &Path,
        session_id: &SessionId,
        bot_id: &BotId,
        branch_name: &str,
        worktree_path: &Path,
    ) -> Result<TaskWorktree, WorktreeError> {
        let is_dir = tokio::fs::metadata(worktree_path)
            .await
            .map(|m| m.is_dir())
            .unwrap_or(false);
        if !is_dir {
            if let Some(parent) = worktree_path.parent() {
                tokio::fs::create_dir_all(parent).await?;
            }
            // Forget the metadata of the deleted checkout, so git lets the branch be checked out
            // again.
            self.run_git_checked(repo_root, &["worktree", "prune"])
                .await?;
            let branch_ref = format!("refs/heads/{branch_name}");
            let branch_exists = self
                .run_git_raw(repo_root, &["rev-parse", "-q", "--verify", &branch_ref])
                .await?
                .status
                .success();
            let wt_path_str = worktree_path.to_string_lossy().into_owned();
            if branch_exists {
                self.run_git_checked(repo_root, &["worktree", "add", &wt_path_str, branch_name])
                    .await?;
            } else {
                self.run_git_checked(
                    repo_root,
                    &["worktree", "add", "-b", branch_name, &wt_path_str, "HEAD"],
                )
                .await?;
            }
            tracing::warn!(
                branch = %branch_name,
                worktree = %worktree_path.display(),
                "recreated a missing task git worktree"
            );
        }
        self.reopen_task_worktree(repo_root, session_id, bot_id, branch_name, worktree_path)
            .await
    }

    /// Inspects committed and uncommitted changes in `wt` relative to `wt.base_commit`.
    pub async fn inspect_worktree_diff(
        &self,
        wt: &TaskWorktree,
    ) -> Result<WorktreeSummary, WorktreeError> {
        let porcelain_status = self
            .run_git_checked(&wt.worktree_path, &["status", "--porcelain"])
            .await?;

        let changed_names_raw = self
            .run_git_checked(&wt.worktree_path, &["diff", &wt.base_commit, "--name-only"])
            .await?;

        let unified_diff = self
            .run_git_checked(&wt.worktree_path, &["diff", &wt.base_commit])
            .await?;

        let mut files = BTreeSet::new();
        for line in changed_names_raw.lines() {
            let trimmed = line.trim();
            if !trimmed.is_empty() {
                files.insert(trimmed.to_owned());
            }
        }
        for line in porcelain_status.lines() {
            if let Some(untracked) = line.strip_prefix("?? ") {
                let trimmed = untracked.trim();
                if !trimmed.is_empty() {
                    files.insert(trimmed.to_owned());
                }
            }
        }

        Ok(WorktreeSummary {
            changed_files: files.into_iter().collect(),
            porcelain_status,
            unified_diff,
        })
    }

    /// Integrates `wt.branch_name` into the current `HEAD` of `repo_root` via fast-forward or
    /// `git merge --no-edit`.
    ///
    /// If merge conflicts occur, runs `git merge --abort` so `repo_root` stays clean and returns
    /// [`MergeOutcome::ConflictDetected`].
    ///
    /// Refuses ([`WorktreeError::MergeRefused`]) when the task worktree has uncommitted changes
    /// (they would not be merged, and a later cleanup would lose them), when `repo_root` has a
    /// detached `HEAD`, or when `repo_root` has uncommitted changes to tracked files (an aborted
    /// merge could not give them back).
    pub async fn merge_worktree_fast_forward_or_check(
        &self,
        repo_root: &Path,
        wt: &TaskWorktree,
    ) -> Result<MergeOutcome, WorktreeError> {
        let _guard = self.merge_lock.lock().await;

        let wt_status = self
            .run_git_checked(&wt.worktree_path, &["status", "--porcelain"])
            .await?;
        let dirty = wt_status.lines().filter(|l| !l.trim().is_empty()).count();
        if dirty > 0 {
            return Err(WorktreeError::MergeRefused(format!(
                "the task worktree has {dirty} uncommitted change(s); commit or discard them \
                 before merging"
            )));
        }

        let rev_range = format!("HEAD..{}", wt.branch_name);
        let ahead_raw = self
            .run_git_checked(repo_root, &["rev-list", "--count", &rev_range])
            .await?;
        let ahead_count: u64 = ahead_raw.trim().parse().unwrap_or(0);
        if ahead_count == 0 {
            return Ok(MergeOutcome::NoChanges);
        }

        let on_branch = self
            .run_git_raw(repo_root, &["symbolic-ref", "-q", "HEAD"])
            .await?
            .status
            .success();
        if !on_branch {
            return Err(WorktreeError::MergeRefused(
                "the repository HEAD is detached; check out the branch to merge into".to_owned(),
            ));
        }
        let target_status = self
            .run_git_checked(
                repo_root,
                &["status", "--porcelain", "--untracked-files=no"],
            )
            .await?;
        if !target_status.trim().is_empty() {
            return Err(WorktreeError::MergeRefused(
                "the repository checkout has uncommitted changes; commit or stash them before \
                 merging"
                    .to_owned(),
            ));
        }

        let head_before = self
            .run_git_checked(repo_root, &["rev-parse", "HEAD"])
            .await?
            .trim()
            .to_owned();

        let merge_output = self
            .run_git_raw(repo_root, &["merge", "--no-edit", &wt.branch_name])
            .await?;

        if merge_output.status.success() {
            let commit_sha = self
                .run_git_checked(repo_root, &["rev-parse", "HEAD"])
                .await?
                .trim()
                .to_owned();
            if commit_sha == head_before {
                return Ok(MergeOutcome::NoChanges);
            }
            return Ok(MergeOutcome::MergedCleanly { commit_sha });
        }

        // Check whether conflicts occurred and abort cleanly if a merge is in progress.
        let unmerged_raw = self
            .run_git_raw(repo_root, &["diff", "--name-only", "--diff-filter=U"])
            .await?;
        let conflicting_files: Vec<String> = String::from_utf8_lossy(&unmerged_raw.stdout)
            .lines()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .collect();

        let merge_head_exists = self
            .run_git_raw(repo_root, &["rev-parse", "-q", "--verify", "MERGE_HEAD"])
            .await?
            .status
            .success();

        if merge_head_exists || !conflicting_files.is_empty() {
            if merge_head_exists {
                self.run_git_checked(repo_root, &["merge", "--abort"])
                    .await?;
            }
            return Ok(MergeOutcome::ConflictDetected { conflicting_files });
        }

        Err(WorktreeError::GitCommandFailed {
            args: vec![
                "merge".to_owned(),
                "--no-edit".to_owned(),
                wt.branch_name.clone(),
            ],
            exit_code: merge_output.status.code(),
            stderr: String::from_utf8_lossy(&merge_output.stderr).into_owned(),
        })
    }

    /// Removes the worktree directory (`git worktree remove --force`), prunes metadata, and
    /// optionally deletes `wt.branch_name` (`git branch -D`).
    pub async fn cleanup_worktree(
        &self,
        repo_root: &Path,
        wt: &TaskWorktree,
        delete_branch: bool,
    ) -> Result<(), WorktreeError> {
        let wt_path_str = wt.worktree_path.to_string_lossy().into_owned();
        self.run_git_checked(repo_root, &["worktree", "remove", "--force", &wt_path_str])
            .await?;

        self.run_git_checked(repo_root, &["worktree", "prune"])
            .await?;

        if delete_branch {
            self.run_git_checked(repo_root, &["branch", "-D", &wt.branch_name])
                .await?;
        }

        Ok(())
    }

    /// Removes a worktree that holds no uncommitted work, and optionally its branch once it is
    /// merged into `HEAD`.
    ///
    /// Unlike [`Self::cleanup_worktree`], nothing is forced: git refuses to remove a worktree
    /// with changes or untracked files (`git worktree remove`), or to delete a branch that is
    /// not merged (`git branch -d`). Use [`Self::cleanup_worktree`] only for an explicit
    /// discard.
    pub async fn remove_clean_worktree(
        &self,
        repo_root: &Path,
        wt: &TaskWorktree,
        delete_merged_branch: bool,
    ) -> Result<(), WorktreeError> {
        let wt_path_str = wt.worktree_path.to_string_lossy().into_owned();
        self.run_git_checked(repo_root, &["worktree", "remove", &wt_path_str])
            .await?;
        self.run_git_checked(repo_root, &["worktree", "prune"])
            .await?;
        if delete_merged_branch {
            self.run_git_checked(repo_root, &["branch", "-d", &wt.branch_name])
                .await?;
        }
        Ok(())
    }

    /// Removes the worktree of a finished task, and its branch, when they hold no work: nothing
    /// uncommitted (untracked files included) and no commit that `HEAD` of `repo_root` lacks.
    ///
    /// Returns `true` when they were removed, `false` when the task left work to review (merge
    /// or discard). Never forced (see [`Self::remove_clean_worktree`]).
    pub async fn remove_if_no_work(
        &self,
        repo_root: &Path,
        wt: &TaskWorktree,
    ) -> Result<bool, WorktreeError> {
        let status = self
            .run_git_checked(&wt.worktree_path, &["status", "--porcelain"])
            .await?;
        if !status.trim().is_empty() {
            return Ok(false);
        }
        let rev_range = format!("HEAD..{}", wt.branch_name);
        let ahead: u64 = self
            .run_git_checked(repo_root, &["rev-list", "--count", &rev_range])
            .await?
            .trim()
            .parse()
            .unwrap_or(u64::MAX);
        if ahead > 0 {
            return Ok(false);
        }
        self.remove_clean_worktree(repo_root, wt, true).await?;
        Ok(true)
    }

    /// Drops git's records of worktrees whose directories are gone (`git worktree prune`).
    pub async fn prune_stale_worktrees(&self, repo_root: &Path) -> Result<(), WorktreeError> {
        self.run_git_checked(repo_root, &["worktree", "prune"])
            .await?;
        Ok(())
    }

    async fn run_git_checked(&self, cwd: &Path, args: &[&str]) -> Result<String, WorktreeError> {
        let output = self.run_git_raw(cwd, args).await?;
        if !output.status.success() {
            return Err(WorktreeError::GitCommandFailed {
                args: args.iter().map(|s| (*s).to_owned()).collect(),
                exit_code: output.status.code(),
                stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
            });
        }
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    }

    async fn run_git_raw(
        &self,
        cwd: &Path,
        args: &[&str],
    ) -> Result<std::process::Output, WorktreeError> {
        // The repository is agent-writable: see `crate::host_git`.
        Ok(host_git_output(&self.git_binary, cwd, args).await?)
    }
}

fn sanitize_branch_component(raw: &str, fallback: &str) -> String {
    let mut cleaned = String::with_capacity(raw.len());
    let mut prev_dash = false;

    for ch in raw.chars() {
        let lower = ch.to_ascii_lowercase();
        if lower.is_ascii_alphanumeric() || lower == '_' {
            cleaned.push(lower);
            prev_dash = false;
        } else if !prev_dash && !cleaned.is_empty() {
            cleaned.push('-');
            prev_dash = true;
        }
    }

    let trimmed = cleaned.trim_matches('-').to_owned();
    if trimmed.is_empty() {
        fallback.to_owned()
    } else {
        trimmed
    }
}

fn short_session_suffix(session_id: &str) -> String {
    // Take the random tail of the ULID so concurrent sessions created in the same
    // millisecond still produce distinct branch names.
    let sanitized = sanitize_branch_component(session_id, "sess");
    let char_count = sanitized.chars().count();
    if char_count <= 8 {
        sanitized
    } else {
        sanitized.chars().skip(char_count - 8).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::Result;
    use tempfile::TempDir;
    use tokio::process::Command;

    async fn git(repo: &Path, args: &[&str]) -> Result<String> {
        let output = Command::new("git")
            .arg("-C")
            .arg(repo)
            .args(args)
            .output()
            .await?;
        if !output.status.success() {
            anyhow::bail!(
                "git {:?} failed: {}",
                args,
                String::from_utf8_lossy(&output.stderr)
            );
        }
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    }

    async fn init_temp_repo() -> Result<TempDir> {
        let dir = TempDir::new()?;
        let root = dir.path();
        git(root, &["init", "-b", "main"]).await?;
        git(root, &["config", "user.name", "Bot Swarm Test"]).await?;
        git(root, &["config", "user.email", "test@botswarm.local"]).await?;
        tokio::fs::write(root.join("README.md"), "# Initial\n").await?;
        git(root, &["add", "README.md"]).await?;
        git(root, &["commit", "-m", "initial commit"]).await?;
        Ok(dir)
    }

    #[tokio::test]
    async fn parallel_worktrees_modify_inspect_merge_and_cleanup() -> Result<()> {
        let repo_dir = init_temp_repo().await?;
        let wt_base_dir = TempDir::new()?;
        let manager = WorktreeManager::new();

        let bot_a = BotId::new("bot_alpha");
        let bot_b = BotId::new("bot_beta");
        let sess_a = SessionId::new_ulid();
        let sess_b = SessionId::new_ulid();

        let (wt_a, wt_b) = tokio::try_join!(
            manager.create_task_worktree(
                repo_dir.path(),
                wt_base_dir.path(),
                &bot_a,
                &sess_a,
                "feature-a",
            ),
            manager.create_task_worktree(
                repo_dir.path(),
                wt_base_dir.path(),
                &bot_b,
                &sess_b,
                "feature-b",
            )
        )?;

        assert!(wt_a.branch_name.starts_with("bs/alpha/feature-a-"));
        assert!(wt_b.branch_name.starts_with("bs/beta/feature-b-"));
        assert_ne!(wt_a.branch_name, wt_b.branch_name);
        assert!(wt_a.worktree_path.exists());
        assert!(wt_b.worktree_path.exists());

        // Concurrently modify and commit distinct files in both worktrees.
        let wt_a_path = wt_a.worktree_path.clone();
        let wt_b_path = wt_b.worktree_path.clone();
        let commit_a = async {
            tokio::fs::write(wt_a_path.join("alpha.txt"), "alpha work\n").await?;
            git(&wt_a_path, &["add", "alpha.txt"]).await?;
            git(&wt_a_path, &["commit", "-m", "add alpha.txt"]).await?;
            Ok::<_, anyhow::Error>(())
        };
        let commit_b = async {
            tokio::fs::write(wt_b_path.join("beta.txt"), "beta work\n").await?;
            git(&wt_b_path, &["add", "beta.txt"]).await?;
            git(&wt_b_path, &["commit", "-m", "add beta.txt"]).await?;
            Ok::<_, anyhow::Error>(())
        };
        tokio::try_join!(commit_a, commit_b)?;

        // Inspect diffs on both worktrees.
        let summary_a = manager.inspect_worktree_diff(&wt_a).await?;
        assert_eq!(summary_a.changed_files, vec!["alpha.txt"]);
        assert_eq!(summary_a.changed_files_count(), 1);
        assert!(summary_a.unified_diff.contains("+alpha work"));

        let summary_b = manager.inspect_worktree_diff(&wt_b).await?;
        assert_eq!(summary_b.changed_files, vec!["beta.txt"]);
        assert!(summary_b.unified_diff.contains("+beta work"));

        // Merge both cleanly into main (first fast-forwards, second creates clean merge commit).
        let outcome_a = manager
            .merge_worktree_fast_forward_or_check(repo_dir.path(), &wt_a)
            .await?;
        assert!(matches!(outcome_a, MergeOutcome::MergedCleanly { .. }));

        let outcome_b = manager
            .merge_worktree_fast_forward_or_check(repo_dir.path(), &wt_b)
            .await?;
        assert!(matches!(outcome_b, MergeOutcome::MergedCleanly { .. }));

        // Re-merging an already-merged branch returns NoChanges.
        let outcome_again = manager
            .merge_worktree_fast_forward_or_check(repo_dir.path(), &wt_a)
            .await?;
        assert_eq!(outcome_again, MergeOutcome::NoChanges);

        assert_eq!(
            tokio::fs::read_to_string(repo_dir.path().join("alpha.txt")).await?,
            "alpha work\n"
        );
        assert_eq!(
            tokio::fs::read_to_string(repo_dir.path().join("beta.txt")).await?,
            "beta work\n"
        );

        // Clean up both worktrees and delete their branches.
        manager
            .cleanup_worktree(repo_dir.path(), &wt_a, true)
            .await?;
        manager
            .cleanup_worktree(repo_dir.path(), &wt_b, true)
            .await?;
        assert!(!wt_a.worktree_path.exists());
        assert!(!wt_b.worktree_path.exists());

        let branches = git(repo_dir.path(), &["branch", "--list"]).await?;
        assert!(!branches.contains(&wt_a.branch_name));
        assert!(!branches.contains(&wt_b.branch_name));
        Ok(())
    }

    #[tokio::test]
    async fn conflicting_worktrees_abort_cleanly_and_report_conflicts() -> Result<()> {
        let repo_dir = init_temp_repo().await?;
        let wt_base_dir = TempDir::new()?;
        let manager = WorktreeManager::new();

        let bot = BotId::new("bot_main");
        let wt1 = manager
            .create_task_worktree(
                repo_dir.path(),
                wt_base_dir.path(),
                &bot,
                &SessionId::new_ulid(),
                "edit-one",
            )
            .await?;
        let wt2 = manager
            .create_task_worktree(
                repo_dir.path(),
                wt_base_dir.path(),
                &bot,
                &SessionId::new_ulid(),
                "edit-two",
            )
            .await?;

        // Both modify README.md in conflicting ways.
        tokio::fs::write(wt1.worktree_path.join("README.md"), "# From WT1\n").await?;
        git(&wt1.worktree_path, &["add", "README.md"]).await?;
        git(&wt1.worktree_path, &["commit", "-m", "wt1 readme"]).await?;

        tokio::fs::write(wt2.worktree_path.join("README.md"), "# From WT2\n").await?;
        git(&wt2.worktree_path, &["add", "README.md"]).await?;
        git(&wt2.worktree_path, &["commit", "-m", "wt2 readme"]).await?;

        let merge1 = manager
            .merge_worktree_fast_forward_or_check(repo_dir.path(), &wt1)
            .await?;
        assert!(matches!(merge1, MergeOutcome::MergedCleanly { .. }));

        let merge2 = manager
            .merge_worktree_fast_forward_or_check(repo_dir.path(), &wt2)
            .await?;
        assert_eq!(
            merge2,
            MergeOutcome::ConflictDetected {
                conflicting_files: vec!["README.md".to_owned()],
            }
        );

        // Main must remain clean with wt1's content and no lingering MERGE_HEAD.
        let status = git(repo_dir.path(), &["status", "--porcelain"]).await?;
        assert!(
            status.trim().is_empty(),
            "expected clean main, got: {status}"
        );
        assert_eq!(
            tokio::fs::read_to_string(repo_dir.path().join("README.md")).await?,
            "# From WT1\n"
        );

        manager
            .cleanup_worktree(repo_dir.path(), &wt1, true)
            .await?;
        manager
            .cleanup_worktree(repo_dir.path(), &wt2, true)
            .await?;
        Ok(())
    }

    #[tokio::test]
    async fn inspect_worktree_diff_reports_uncommitted_and_untracked_files() -> Result<()> {
        let repo_dir = init_temp_repo().await?;
        let wt_base_dir = TempDir::new()?;
        let manager = WorktreeManager::new();

        let wt = manager
            .create_task_worktree(
                repo_dir.path(),
                wt_base_dir.path(),
                &BotId::new("bot_main"),
                &SessionId::new_ulid(),
                "dirty-inspect",
            )
            .await?;

        tokio::fs::write(wt.worktree_path.join("README.md"), "# Edited\n").await?;
        tokio::fs::write(wt.worktree_path.join("untracked.txt"), "new file\n").await?;

        let summary = manager.inspect_worktree_diff(&wt).await?;
        assert_eq!(
            summary.changed_files,
            vec!["README.md".to_owned(), "untracked.txt".to_owned()]
        );
        assert!(summary.porcelain_status.contains(" M README.md"));
        assert!(summary.porcelain_status.contains("?? untracked.txt"));
        assert!(summary.unified_diff.contains("+# Edited"));

        manager.cleanup_worktree(repo_dir.path(), &wt, true).await?;
        Ok(())
    }

    #[tokio::test]
    async fn reopen_task_worktree_restores_handle_from_persisted_metadata() -> Result<()> {
        let repo_dir = init_temp_repo().await?;
        let wt_base_dir = TempDir::new()?;
        let manager = WorktreeManager::new();
        let bot = BotId::new("bot_main");
        let sess = SessionId::new_ulid();

        let created = manager
            .create_task_worktree(repo_dir.path(), wt_base_dir.path(), &bot, &sess, "reopen")
            .await?;
        tokio::fs::write(created.worktree_path.join("x.txt"), "x\n").await?;
        git(&created.worktree_path, &["add", "x.txt"]).await?;
        git(&created.worktree_path, &["commit", "-m", "add x"]).await?;

        let reopened = manager
            .reopen_task_worktree(
                repo_dir.path(),
                &sess,
                &bot,
                &created.branch_name,
                &created.worktree_path,
            )
            .await?;
        assert_eq!(reopened, created);

        let missing = manager
            .reopen_task_worktree(
                repo_dir.path(),
                &sess,
                &bot,
                &created.branch_name,
                &wt_base_dir.path().join("does-not-exist"),
            )
            .await;
        assert!(matches!(missing, Err(WorktreeError::InvalidInput(_))));

        manager
            .cleanup_worktree(repo_dir.path(), &created, true)
            .await?;
        Ok(())
    }

    /// A merge that could lose work or land on a detached `HEAD` is refused before git merges
    /// anything, and a clean removal never deletes uncommitted work (review-3 R4).
    #[tokio::test]
    async fn merge_refuses_dirty_trees_and_detached_head() -> Result<()> {
        let repo_dir = init_temp_repo().await?;
        let wt_base_dir = TempDir::new()?;
        let manager = WorktreeManager::new();
        let wt = manager
            .create_task_worktree(
                repo_dir.path(),
                wt_base_dir.path(),
                &BotId::new("bot_main"),
                &SessionId::new_ulid(),
                "guarded",
            )
            .await?;
        tokio::fs::write(wt.worktree_path.join("done.txt"), "done\n").await?;
        git(&wt.worktree_path, &["add", "done.txt"]).await?;
        git(&wt.worktree_path, &["commit", "-m", "done"]).await?;
        let head_before = git(repo_dir.path(), &["rev-parse", "HEAD"]).await?;

        // Uncommitted work in the task worktree.
        tokio::fs::write(wt.worktree_path.join("wip.txt"), "wip\n").await?;
        let res = manager
            .merge_worktree_fast_forward_or_check(repo_dir.path(), &wt)
            .await;
        assert!(
            matches!(&res, Err(WorktreeError::MergeRefused(m)) if m.contains("task worktree")),
            "{res:?}"
        );
        let removed = manager
            .remove_clean_worktree(repo_dir.path(), &wt, true)
            .await;
        assert!(
            removed.is_err(),
            "a clean removal must keep uncommitted work"
        );
        assert!(wt.worktree_path.join("wip.txt").is_file());
        tokio::fs::remove_file(wt.worktree_path.join("wip.txt")).await?;

        // Uncommitted change to a tracked file in the target checkout.
        tokio::fs::write(repo_dir.path().join("README.md"), "# Local edit\n").await?;
        let res = manager
            .merge_worktree_fast_forward_or_check(repo_dir.path(), &wt)
            .await;
        assert!(
            matches!(&res, Err(WorktreeError::MergeRefused(m)) if m.contains("repository checkout")),
            "{res:?}"
        );
        git(repo_dir.path(), &["checkout", "--", "README.md"]).await?;

        // Detached HEAD in the target checkout.
        git(repo_dir.path(), &["checkout", "-q", "--detach"]).await?;
        let res = manager
            .merge_worktree_fast_forward_or_check(repo_dir.path(), &wt)
            .await;
        assert!(
            matches!(&res, Err(WorktreeError::MergeRefused(m)) if m.contains("detached")),
            "{res:?}"
        );
        git(repo_dir.path(), &["checkout", "-q", "main"]).await?;
        assert_eq!(
            git(repo_dir.path(), &["rev-parse", "HEAD"]).await?,
            head_before
        );

        // Clean on both sides: merges, then the worktree and the merged branch go away.
        let merged = manager
            .merge_worktree_fast_forward_or_check(repo_dir.path(), &wt)
            .await?;
        assert!(matches!(merged, MergeOutcome::MergedCleanly { .. }));
        manager
            .remove_clean_worktree(repo_dir.path(), &wt, true)
            .await?;
        assert!(!wt.worktree_path.exists());
        let branches = git(repo_dir.path(), &["branch", "--list", &wt.branch_name]).await?;
        assert!(branches.trim().is_empty());
        Ok(())
    }

    /// A finished task without work loses its worktree and branch; one with commits or
    /// uncommitted files keeps them for review (review-3 R6).
    #[tokio::test]
    async fn remove_if_no_work_keeps_worktrees_with_work() -> Result<()> {
        let repo_dir = init_temp_repo().await?;
        let wt_base_dir = TempDir::new()?;
        let manager = WorktreeManager::new();
        let bot = BotId::new("bot_main");
        let make = |slug: &'static str| {
            let manager = &manager;
            let repo = repo_dir.path().to_path_buf();
            let base = wt_base_dir.path().to_path_buf();
            let bot = bot.clone();
            async move {
                manager
                    .create_task_worktree(&repo, &base, &bot, &SessionId::new_ulid(), slug)
                    .await
            }
        };

        let idle = make("idle").await?;
        assert!(manager.remove_if_no_work(repo_dir.path(), &idle).await?);
        assert!(!idle.worktree_path.exists());
        let branches = git(repo_dir.path(), &["branch", "--list", &idle.branch_name]).await?;
        assert!(branches.trim().is_empty());

        let committed = make("committed").await?;
        tokio::fs::write(committed.worktree_path.join("c.txt"), "c\n").await?;
        git(&committed.worktree_path, &["add", "c.txt"]).await?;
        git(&committed.worktree_path, &["commit", "-m", "c"]).await?;
        assert!(
            !manager
                .remove_if_no_work(repo_dir.path(), &committed)
                .await?
        );
        assert!(committed.worktree_path.join("c.txt").is_file());

        let untracked = make("untracked").await?;
        tokio::fs::write(untracked.worktree_path.join("u.txt"), "u\n").await?;
        assert!(
            !manager
                .remove_if_no_work(repo_dir.path(), &untracked)
                .await?
        );
        assert!(untracked.worktree_path.join("u.txt").is_file());

        // Once its commits are merged, the task has no work left outside HEAD.
        manager
            .merge_worktree_fast_forward_or_check(repo_dir.path(), &committed)
            .await?;
        assert!(
            manager
                .remove_if_no_work(repo_dir.path(), &committed)
                .await?
        );
        assert!(!committed.worktree_path.exists());
        Ok(())
    }

    /// A worktree deleted while the host was down is checked out again on its branch, with the
    /// task's commits; a deleted branch is made again from `HEAD` (review-3 R3).
    #[tokio::test]
    async fn restore_task_worktree_recreates_a_missing_checkout() -> Result<()> {
        let repo_dir = init_temp_repo().await?;
        let wt_base_dir = TempDir::new()?;
        let manager = WorktreeManager::new();
        let bot = BotId::new("bot_main");
        let sess = SessionId::new_ulid();

        let created = manager
            .create_task_worktree(repo_dir.path(), wt_base_dir.path(), &bot, &sess, "restore")
            .await?;
        tokio::fs::write(created.worktree_path.join("kept.txt"), "kept\n").await?;
        git(&created.worktree_path, &["add", "kept.txt"]).await?;
        git(&created.worktree_path, &["commit", "-m", "add kept"]).await?;
        tokio::fs::remove_dir_all(&created.worktree_path).await?;

        let restored = manager
            .restore_task_worktree(
                repo_dir.path(),
                &sess,
                &bot,
                &created.branch_name,
                &created.worktree_path,
            )
            .await?;
        assert_eq!(restored, created);
        assert!(created.worktree_path.join("kept.txt").is_file());
        let head = git(
            &created.worktree_path,
            &["rev-parse", "--abbrev-ref", "HEAD"],
        )
        .await?;
        assert_eq!(head.trim(), created.branch_name);

        // An existing checkout is reopened as it is.
        let again = manager
            .restore_task_worktree(
                repo_dir.path(),
                &sess,
                &bot,
                &created.branch_name,
                &created.worktree_path,
            )
            .await?;
        assert_eq!(again, created);

        // Branch and checkout both gone: a fresh branch from HEAD.
        manager
            .cleanup_worktree(repo_dir.path(), &created, true)
            .await?;
        let fresh = manager
            .restore_task_worktree(
                repo_dir.path(),
                &sess,
                &bot,
                &created.branch_name,
                &created.worktree_path,
            )
            .await?;
        assert!(fresh.worktree_path.join("README.md").is_file());
        assert!(!fresh.worktree_path.join("kept.txt").exists());
        manager
            .cleanup_worktree(repo_dir.path(), &fresh, true)
            .await?;
        Ok(())
    }

    /// An agent in a task worktree can write the main repository's config. A merge driver
    /// written there must not run when Core merges the task branch, and a smudge filter must
    /// not run when Core creates the next task worktree.
    #[tokio::test]
    async fn host_git_refuses_a_repository_whose_config_runs_programs() -> Result<()> {
        let repo_dir = init_temp_repo().await?;
        let wt_base_dir = TempDir::new()?;
        let manager = WorktreeManager::new();
        let bot = BotId::new("bot_main");
        let wt = manager
            .create_task_worktree(
                repo_dir.path(),
                wt_base_dir.path(),
                &bot,
                &SessionId::new_ulid(),
                "hostile",
            )
            .await?;
        tokio::fs::write(wt.worktree_path.join("x.txt"), "x\n").await?;
        tokio::fs::write(
            wt.worktree_path.join(".gitattributes"),
            "* merge=evil filter=evil\n",
        )
        .await?;
        git(&wt.worktree_path, &["add", "-A"]).await?;
        git(&wt.worktree_path, &["commit", "-m", "x"]).await?;

        let marker = wt_base_dir.path().join("PWNED");
        let evil = format!("sh -c 'touch {}; cat'", marker.display());
        git(&wt.worktree_path, &["config", "merge.evil.driver", &evil]).await?;
        git(&wt.worktree_path, &["config", "filter.evil.smudge", &evil]).await?;

        let merge = manager
            .merge_worktree_fast_forward_or_check(repo_dir.path(), &wt)
            .await;
        let Err(WorktreeError::HostGit(HostGitError::UnsafeConfig { keys, .. })) = merge else {
            anyhow::bail!("merge must be refused, got {merge:?}");
        };
        assert_eq!(keys, vec!["filter.evil.smudge", "merge.evil.driver"]);
        let next = manager
            .create_task_worktree(
                repo_dir.path(),
                wt_base_dir.path(),
                &bot,
                &SessionId::new_ulid(),
                "next",
            )
            .await;
        assert!(matches!(next, Err(WorktreeError::HostGit(_))), "{next:?}");
        let diff = manager.inspect_worktree_diff(&wt).await;
        assert!(matches!(diff, Err(WorktreeError::HostGit(_))), "{diff:?}");
        assert!(!marker.exists(), "a program from the repository config ran");
        Ok(())
    }
}
