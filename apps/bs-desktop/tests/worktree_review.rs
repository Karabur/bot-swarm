//! Task worktree diff and merge from the desktop host (`T2.6`, `FR-S13`).
//!
//! The desktop rebuilds a task worktree handle from the persisted session row. These tests make
//! sure the diff and the merge use the commit the task branch was made from, whether the task
//! made zero commits or several.

use anyhow::Result;
use bs_desktop::ipc_commands::{
    worktree_discard_impl, worktree_get_diff_impl, worktree_merge_impl, WorktreeActionOutcome,
};
use bs_desktop::state::{AckTestExecutor, DesktopHostState};
use bs_desktop::trusted_ui::touchid_macos::MockBiometricVerifier;
use bs_proto::{BotId, ProjectId, ProjectManifest, SessionId, SessionKind, SessionState};
use bs_sandbox::TaskWorktree;
use bs_storage::{AppPaths, ProjectRecord, SessionRecord, StoredTrustStatus};
use std::path::Path;
use std::process::Command;
use std::sync::Arc;
use tempfile::TempDir;

const PROJECT: &str = "proj_wt";

fn git(dir: &Path, args: &[&str]) -> Result<String> {
    let out = Command::new("git").arg("-C").arg(dir).args(args).output()?;
    if !out.status.success() {
        anyhow::bail!(
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
}

fn commit_file(dir: &Path, name: &str, body: &str) -> Result<()> {
    std::fs::write(dir.join(name), body)?;
    git(dir, &["add", name])?;
    git(dir, &["commit", "-q", "-m", &format!("add {name}")])?;
    Ok(())
}

/// A repository with two commits, so a wrong `HEAD~1` base would still resolve.
fn init_repo(root: &Path) -> Result<()> {
    std::fs::create_dir_all(root)?;
    git(root, &["init", "-q", "-b", "main"])?;
    git(root, &["config", "user.name", "Bot Swarm Test"])?;
    git(root, &["config", "user.email", "test@botswarm.local"])?;
    commit_file(root, "README.md", "# repo\n")?;
    commit_file(root, "base.txt", "base\n")?;
    Ok(())
}

async fn host_with_project(tmp: &TempDir, repo: &Path) -> Result<DesktopHostState> {
    let paths = AppPaths::new(tmp.path().join("home"));
    let sdk_dir = tmp.path().join("sdk-dist");
    std::fs::create_dir_all(&sdk_dir)?;
    let state = DesktopHostState::init_with_deps(
        paths,
        sdk_dir,
        Arc::new(AckTestExecutor),
        Arc::new(MockBiometricVerifier::allow()),
    )
    .await?;
    state
        .db
        .projects()
        .upsert_project(&ProjectRecord {
            project_id: ProjectId::new(PROJECT),
            name: "Worktree Project".to_owned(),
            anchor_path: repo.to_string_lossy().into_owned(),
            repo_path: Some(repo.to_string_lossy().into_owned()),
            manifest: ProjectManifest {
                icon: None,
                project_id: ProjectId::new(PROJECT),
                name: "Worktree Project".to_owned(),
                bots: Vec::new(),
                context: Vec::new(),
            },
            trust_status: StoredTrustStatus::Trusted,
            updated_at_ms: 1,
        })
        .await?;
    Ok(state)
}

/// Creates a task worktree and records it on a completed task session, the way the scheduler
/// leaves it: only the path and the branch are persisted.
async fn task_session(
    state: &DesktopHostState,
    repo: &Path,
    wt_base: &Path,
    slug: &str,
) -> Result<TaskWorktree> {
    let sid = SessionId::new_ulid();
    let bot = BotId::new("bot_main");
    let wt = state
        .worktree_manager
        .create_task_worktree(repo, wt_base, &bot, &sid, slug)
        .await?;
    git(
        &wt.worktree_path,
        &["config", "user.name", "Bot Swarm Test"],
    )?;
    git(
        &wt.worktree_path,
        &["config", "user.email", "test@botswarm.local"],
    )?;
    state
        .db
        .sessions()
        .upsert_session(&SessionRecord {
            session_id: sid,
            project_id: Some(ProjectId::new(PROJECT)),
            bot_id: Some(bot),
            kind: SessionKind::Task,
            channel_key: None,
            origin_session_id: None,
            title: slug.to_owned(),
            state: SessionState::Completed,
            worktree_path: Some(wt.worktree_path.to_string_lossy().into_owned()),
            worktree_branch: Some(wt.branch_name.clone()),
            trigger_provenance: None,
            created_at_ms: 1,
            updated_at_ms: 1,
        })
        .await?;
    Ok(wt)
}

#[tokio::test]
async fn task_with_zero_commits_diffs_and_merges_against_its_true_base() -> Result<()> {
    let tmp = TempDir::new()?;
    let repo = tmp.path().join("repo");
    init_repo(&repo)?;
    let state = host_with_project(&tmp, &repo).await?;
    let wt = task_session(&state, &repo, &tmp.path().join("wts"), "idle").await?;
    let head_before = git(&repo, &["rev-parse", "HEAD"])?;

    let summary = worktree_get_diff_impl(&state, wt.session_id.to_string()).await?;
    assert!(
        summary.changed_files.is_empty(),
        "a task with no commits must show no changes, got {:?}",
        summary.changed_files
    );
    assert!(summary.unified_diff.is_empty());

    let view = worktree_merge_impl(&state, wt.session_id.to_string(), Some(false)).await?;
    assert_eq!(view.outcome, WorktreeActionOutcome::NoChanges);
    assert!(view.commit_sha.is_none());
    assert!(!view.worktree_removed);
    assert_eq!(git(&repo, &["rev-parse", "HEAD"])?, head_before);
    Ok(())
}

#[tokio::test]
async fn task_with_two_commits_diffs_and_merges_against_its_true_base() -> Result<()> {
    let tmp = TempDir::new()?;
    let repo = tmp.path().join("repo");
    init_repo(&repo)?;
    let state = host_with_project(&tmp, &repo).await?;
    let wt = task_session(&state, &repo, &tmp.path().join("wts"), "busy").await?;
    commit_file(&wt.worktree_path, "first.txt", "one\n")?;
    commit_file(&wt.worktree_path, "second.txt", "two\n")?;

    // The main branch moves on after the task starts; the base must stay where the task forked.
    commit_file(&repo, "unrelated.txt", "main moved\n")?;

    let summary = worktree_get_diff_impl(&state, wt.session_id.to_string()).await?;
    assert_eq!(summary.changed_files, vec!["first.txt", "second.txt"]);
    assert!(summary.unified_diff.contains("+one"));
    assert!(summary.unified_diff.contains("+two"));
    assert!(!summary.unified_diff.contains("base.txt"));

    let view = worktree_merge_impl(&state, wt.session_id.to_string(), Some(true)).await?;
    assert_eq!(
        view.outcome,
        WorktreeActionOutcome::Merged,
        "expected a clean merge, got {view:?}"
    );
    assert_eq!(view.commit_sha, Some(git(&repo, &["rev-parse", "HEAD"])?));
    assert!(view.worktree_removed);
    for name in ["first.txt", "second.txt", "unrelated.txt", "base.txt"] {
        assert!(repo.join(name).is_file(), "{name} missing after merge");
    }
    assert!(
        !wt.worktree_path.exists(),
        "cleanup after a clean merge removes the worktree"
    );
    let rec = state
        .db
        .sessions()
        .get_session(&wt.session_id)
        .await?
        .ok_or_else(|| anyhow::anyhow!("session row missing"))?;
    assert!(
        rec.worktree_branch.is_none(),
        "a merged task no longer offers worktree actions"
    );
    Ok(())
}

#[tokio::test]
async fn session_without_persisted_branch_is_refused() -> Result<()> {
    let tmp = TempDir::new()?;
    let repo = tmp.path().join("repo");
    init_repo(&repo)?;
    let state = host_with_project(&tmp, &repo).await?;
    let wt = task_session(&state, &repo, &tmp.path().join("wts"), "nobranch").await?;
    let mut rec = state
        .db
        .sessions()
        .get_session(&wt.session_id)
        .await?
        .ok_or_else(|| anyhow::anyhow!("session row missing"))?;
    rec.worktree_branch = None;
    state.db.sessions().upsert_session(&rec).await?;

    let err = worktree_get_diff_impl(&state, wt.session_id.to_string())
        .await
        .expect_err("no branch means no worktree to diff");
    assert!(matches!(err, bs_desktop::DesktopError::InvalidArgument(_)));
    Ok(())
}

/// Discard deletes the worktree and the branch and merges nothing (review-3 U3).
#[tokio::test]
async fn discard_removes_worktree_and_branch_without_merging() -> Result<()> {
    let tmp = TempDir::new()?;
    let repo = tmp.path().join("repo");
    init_repo(&repo)?;
    let state = host_with_project(&tmp, &repo).await?;
    let wt = task_session(&state, &repo, &tmp.path().join("wts"), "throwaway").await?;
    commit_file(&wt.worktree_path, "unwanted.txt", "no\n")?;
    std::fs::write(wt.worktree_path.join("scratch.txt"), "uncommitted\n")?;
    let head_before = git(&repo, &["rev-parse", "HEAD"])?;

    let view = worktree_discard_impl(&state, wt.session_id.to_string()).await?;
    assert_eq!(view.outcome, WorktreeActionOutcome::Discarded);
    assert!(view.worktree_removed);
    assert!(
        view.message.contains("nothing was merged"),
        "{}",
        view.message
    );

    assert_eq!(git(&repo, &["rev-parse", "HEAD"])?, head_before);
    assert!(
        !repo.join("unwanted.txt").exists(),
        "discard must not merge"
    );
    assert!(!wt.worktree_path.exists(), "worktree directory removed");
    assert!(
        git(&repo, &["branch", "--list", &wt.branch_name])?.is_empty(),
        "task branch deleted"
    );
    let rec = state
        .db
        .sessions()
        .get_session(&wt.session_id)
        .await?
        .ok_or_else(|| anyhow::anyhow!("session row missing"))?;
    assert!(rec.worktree_branch.is_none() && rec.worktree_path.is_none());

    // A second discard has nothing left to act on.
    assert!(worktree_discard_impl(&state, wt.session_id.to_string())
        .await
        .is_err());
    Ok(())
}

/// A running task keeps its worktree: discard asks to cancel first.
#[tokio::test]
async fn discard_refuses_a_running_task() -> Result<()> {
    let tmp = TempDir::new()?;
    let repo = tmp.path().join("repo");
    init_repo(&repo)?;
    let state = host_with_project(&tmp, &repo).await?;
    let wt = task_session(&state, &repo, &tmp.path().join("wts"), "running").await?;
    let mut rec = state
        .db
        .sessions()
        .get_session(&wt.session_id)
        .await?
        .ok_or_else(|| anyhow::anyhow!("session row missing"))?;
    rec.state = SessionState::Acting;
    state.db.sessions().upsert_session(&rec).await?;

    let err = worktree_discard_impl(&state, wt.session_id.to_string())
        .await
        .expect_err("a running task must not lose its worktree");
    assert!(err.to_string().contains("cancel it"), "{err}");
    assert!(wt.worktree_path.exists());
    Ok(())
}

/// Merge applies the headless guards (review-3 R4): it refuses a task that can still run, a
/// worktree with uncommitted work and a dirty target checkout, and never deletes the work.
#[tokio::test]
async fn merge_refuses_running_tasks_and_dirty_trees() -> Result<()> {
    let tmp = TempDir::new()?;
    let repo = tmp.path().join("repo");
    init_repo(&repo)?;
    let state = host_with_project(&tmp, &repo).await?;
    let wt = task_session(&state, &repo, &tmp.path().join("wts"), "guarded").await?;
    commit_file(&wt.worktree_path, "done.txt", "done\n")?;
    let sid = wt.session_id.to_string();
    let head_before = git(&repo, &["rev-parse", "HEAD"])?;

    let set_state = |s: SessionState| {
        let state = &state;
        let id = wt.session_id.clone();
        async move {
            let mut rec = state
                .db
                .sessions()
                .get_session(&id)
                .await?
                .ok_or_else(|| anyhow::anyhow!("session row missing"))?;
            rec.state = s;
            state.db.sessions().upsert_session(&rec).await?;
            Ok::<_, anyhow::Error>(())
        }
    };

    for running in [SessionState::Acting, SessionState::WaitingInput] {
        set_state(running).await?;
        let err = worktree_merge_impl(&state, sid.clone(), Some(true))
            .await
            .expect_err("a task that can still run must not be merged");
        assert!(err.to_string().contains("cancel it"), "{err}");
    }
    set_state(SessionState::Completed).await?;

    std::fs::write(wt.worktree_path.join("wip.txt"), "uncommitted\n")?;
    let err = worktree_merge_impl(&state, sid.clone(), Some(true))
        .await
        .expect_err("uncommitted work must not be merged away");
    assert!(err.to_string().contains("uncommitted"), "{err}");
    assert!(wt.worktree_path.join("wip.txt").is_file());
    std::fs::remove_file(wt.worktree_path.join("wip.txt"))?;

    std::fs::write(repo.join("README.md"), "# local edit\n")?;
    let err = worktree_merge_impl(&state, sid.clone(), Some(true))
        .await
        .expect_err("a dirty target checkout must not be merged into");
    assert!(err.to_string().contains("repository checkout"), "{err}");
    git(&repo, &["checkout", "--", "README.md"])?;
    assert_eq!(git(&repo, &["rev-parse", "HEAD"])?, head_before);

    let view = worktree_merge_impl(&state, sid, Some(true)).await?;
    assert_eq!(view.outcome, WorktreeActionOutcome::Merged);
    assert!(view.worktree_removed);
    assert!(
        git(&repo, &["branch", "--list", &wt.branch_name])?.is_empty(),
        "the merged branch is deleted"
    );
    let rec = state
        .db
        .sessions()
        .get_session(&wt.session_id)
        .await?
        .ok_or_else(|| anyhow::anyhow!("session row missing"))?;
    assert!(rec.worktree_branch.is_none() && rec.worktree_path.is_none());
    Ok(())
}
