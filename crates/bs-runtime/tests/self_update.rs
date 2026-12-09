//! End-to-end tests of the self-update service: a Bot's request, the build, the user's
//! decision, the install and what the next start reports.
//!
//! The repository is a small fixture with the files the pipeline needs (a packaging script, a
//! cargo package and an npm package without dependencies). The real `git`, `cargo` and `npm`
//! run. The kernel sandbox is replaced by a runner that starts the steps directly: a kernel
//! sandbox cannot start inside the sandbox that CI and agents run tests in.

#![cfg(target_os = "macos")]

use anyhow::{anyhow, bail, Context, Result};
use bs_core::{AllowAllV1PolicyGate, WorldHub};
use bs_mcp::{
    dispatch_tool_call, list_tools_for_principal, CallToolParams, CallToolResult, McpContent,
    McpSessionPrincipal,
};
use bs_proto::{
    NodeId, PolicyGate, ProjectId, ProjectManifest, SessionId, SessionKind, SessionState,
    TriggerProvenance,
};
use bs_runtime::self_update::{
    install, pipeline, BuildArea, BuildEnv, BuildProfile, HostInstall, RequestInput,
    SelfUpdateService, UpdateRequest, UpdateStatus,
};
use bs_runtime::{AgentRuntime, RuntimeConfig, RuntimeDeps, SandboxChoice};
use bs_sandbox::{
    is_nested_seatbelt_eperm, BackendCapabilities, BoxFuture, DirectUnsandboxedTestRunner,
    KernelSandboxRunner, NoopScrubber, SandboxError, SandboxRunner, SandboxSpec, SandboxedChild,
    TextScrubber,
};
use bs_storage::{
    AppPaths, AuditLogQuery, ProjectRecord, SessionRecord, StorageDb, StoredTrustStatus,
};
use bs_vault::SecretScrubber;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;
use tempfile::TempDir;

const APP: &str = "Bot Swarm.app";
const WAIT: Duration = Duration::from_secs(120);

/// Starts build steps directly, and claims every sandbox rule so the pipeline accepts it.
struct DirectRunner(DirectUnsandboxedTestRunner);

impl SandboxRunner for DirectRunner {
    fn name(&self) -> &'static str {
        "direct_test"
    }
    fn capabilities(&self) -> BackendCapabilities {
        BackendCapabilities::FULL
    }
    fn spawn<'a>(
        &'a self,
        spec: &'a SandboxSpec,
        program: &'a Path,
        args: &'a [String],
        scrubber: Arc<dyn TextScrubber>,
    ) -> BoxFuture<'a, std::result::Result<SandboxedChild, SandboxError>> {
        self.0.spawn(spec, program, args, scrubber)
    }
}

/// A packaging script with the interface of the real one. It fails when the commit has a file
/// `FAIL_BUILD` (the commit is at fault), or when the build home has a file `FAIL_MACHINE` (the
/// machine is at fault; the build home is a copy of the trusted build area).
const PACKAGE_SCRIPT: &str = r#"#!/bin/bash
set -euo pipefail
OUT=""; BUILD=""
while [[ $# -gt 0 ]]; do
  case "$1" in
    --out) OUT="$2"; shift 2 ;;
    --build-id) BUILD="$2"; shift 2 ;;
    --profile) shift 2 ;;
    *) shift ;;
  esac
done
echo "fixture build ${BUILD}"
# A commit with a PROBE file (an outside folder and a local port) tries what a hostile build
# would try, and records what happened next to the bundle.
if [[ -f PROBE ]]; then
  read -r OUTSIDE PORT < PROBE
  mkdir -p "${OUT}"
  REPORT="${OUT}/../probe.txt"
  try() { if eval "$2" >/dev/null 2>&1; then echo "$1=allowed"; else echo "$1=denied"; fi >> "${REPORT}"; }
  : > "${REPORT}"
  try write_outside "echo x > '${OUTSIDE}/escaped'"
  try read_outside "cat '${OUTSIDE}/secret.txt'"
  try read_home "ls /Users/*/.ssh || ls /Users/*/Documents"
  try write_git "touch .git/planted"
  try network "/usr/bin/nc -z -w 2 127.0.0.1 ${PORT}"
  try write_work "echo x > '${OUT}/../scratch'"
  echo "home=${HOME}" >> "${REPORT}"
  echo "secret_env=${BS_TEST_SECRET:-unset}" >> "${REPORT}"
fi
if [[ -f FAIL_BUILD ]]; then
  echo "error[E0000]: the fixture build fails on purpose" >&2
  exit 1
fi
if [[ -f "${HOME}/FAIL_MACHINE" ]]; then
  echo "dyld: Library not loaded: the fixture machine is broken" >&2
  exit 134
fi
mkdir -p "${OUT}/Bot Swarm.app/Contents/MacOS"
printf '%s' "${BUILD}" > "${OUT}/Bot Swarm.app/Contents/MacOS/bot-swarm"
"#;

fn git(dir: &Path, args: &[&str]) -> Result<String> {
    let output = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args([
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.invalid",
        ])
        .args(args)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .output()
        .context("git")?;
    if !output.status.success() {
        bail!(
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

fn write(path: &Path, text: &str) -> Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(path, text)?;
    Ok(())
}

/// One machine: a repository with a task worktree, a versioned install and a Bot Swarm home.
struct Fixture {
    _tmp: TempDir,
    root: PathBuf,
    repo: PathBuf,
    worktree: PathBuf,
    install_root: PathBuf,
    home: PathBuf,
    db: StorageDb,
    /// Build ID of the "running" app, made from the first commit.
    running_build: String,
}

impl Fixture {
    async fn new() -> Result<Self> {
        let tmp = TempDir::new()?;
        let root = std::fs::canonicalize(tmp.path())?;
        let repo = root.join("repo");
        write(
            &repo.join("Cargo.toml"),
            "[package]\nname = \"fixture\"\nversion = \"0.9.0\"\nedition = \"2021\"\n\n\
             [workspace]\n\n[workspace.package]\nversion = \"0.9.0\"\n",
        )?;
        write(
            &repo.join("Cargo.lock"),
            "# This file is automatically @generated by Cargo.\n\
             # It is not intended for manual editing.\nversion = 3\n\n\
             [[package]]\nname = \"fixture\"\nversion = \"0.9.0\"\n",
        )?;
        write(&repo.join("src/lib.rs"), "")?;
        write(
            &repo.join("package.json"),
            "{\"name\":\"fixture\",\"version\":\"1.0.0\",\"private\":true}\n",
        )?;
        write(
            &repo.join("package-lock.json"),
            "{\"name\":\"fixture\",\"version\":\"1.0.0\",\"lockfileVersion\":3,\"requires\":true,\
             \"packages\":{\"\":{\"name\":\"fixture\",\"version\":\"1.0.0\"}}}\n",
        )?;
        write(
            &repo.join("apps/bs-desktop/scripts/package-macos.sh"),
            PACKAGE_SCRIPT,
        )?;
        write(&repo.join(".gitignore"), "target/\nnode_modules/\n")?;
        git(&repo, &["init", "--quiet", "--initial-branch=main"])?;
        git(&repo, &["add", "-A"])?;
        git(&repo, &["commit", "--quiet", "-m", "base"])?;
        let base = git(&repo, &["rev-parse", "--short=7", "HEAD"])?;
        let running_build = format!("0.9.0+{base}-20261201T100000Z");

        let worktree = root.join("worktrees").join("task");
        std::fs::create_dir_all(root.join("worktrees"))?;
        let worktree_arg = worktree.to_string_lossy().into_owned();
        git(
            &repo,
            &[
                "worktree",
                "add",
                "--quiet",
                "-b",
                "bs/main/task",
                &worktree_arg,
            ],
        )?;

        let install_root = root.join("install");
        std::fs::create_dir_all(
            install_root
                .join(install::VERSIONS_DIR)
                .join(&running_build)
                .join(APP)
                .join("Contents/MacOS"),
        )?;
        install::switch_current(&install_root, &running_build)?;

        let paths = AppPaths::new(root.join("bshome"));
        paths.ensure_base_dirs().await?;
        let db = StorageDb::open_and_migrate(paths.state_db_path()).await?;
        // The chat session and the task it started: both are told what happens.
        for (id, kind, origin) in [
            ("sess_chat", SessionKind::Chat, None),
            ("sess_task", SessionKind::Task, Some("sess_chat")),
        ] {
            db.sessions()
                .upsert_session(&SessionRecord {
                    session_id: SessionId::new(id),
                    project_id: None,
                    bot_id: None,
                    kind,
                    channel_key: None,
                    origin_session_id: origin.map(SessionId::new),
                    title: id.to_owned(),
                    state: SessionState::Acting,
                    worktree_path: None,
                    worktree_branch: None,
                    trigger_provenance: None,
                    created_at_ms: 1,
                    updated_at_ms: 1,
                })
                .await?;
        }
        Ok(Self {
            home: paths.home_dir().to_path_buf(),
            _tmp: tmp,
            root,
            repo,
            worktree,
            install_root,
            db,
            running_build,
        })
    }

    fn config(&self) -> Result<RuntimeConfig> {
        // The real home: the rustup toolchains live there.
        let user_home = PathBuf::from(std::env::var_os("HOME").ok_or_else(|| anyhow!("no HOME"))?);
        Ok(RuntimeConfig {
            bot_swarm_home: self.home.clone(),
            search_path: bs_runtime::default_search_path(Some(&user_home)),
            user_home: Some(user_home),
            mcp_socket_path: None,
            bot_swarm_bin: PathBuf::from("/bin/echo"),
            default_harness: "cli:claude".to_owned(),
            mcp_config_dir: self.root.join("mcpcfg"),
            session_tmp_root: self.root.join("sess"),
        })
    }

    fn host(&self, running_build: &str) -> HostInstall {
        HostInstall {
            install_root: self.install_root.clone(),
            running_build_id: running_build.to_owned(),
            app_bundle_name: APP.to_owned(),
        }
    }

    /// The service as an app that runs build `running_build` would create it.
    fn service(&self, running_build: Option<&str>) -> Result<Arc<SelfUpdateService>> {
        let sandbox: std::result::Result<Arc<dyn SandboxRunner>, String> = Ok(Arc::new(
            DirectRunner(DirectUnsandboxedTestRunner::new_for_tests()),
        ));
        let service = SelfUpdateService::new(
            &self.config()?,
            &sandbox,
            self.db.clone(),
            Arc::new(WorldHub::with_local_node_id(NodeId::new("node_test"))),
        );
        if let Some(build) = running_build {
            service.attach_host(self.host(build));
        }
        Ok(service)
    }

    fn input(&self, summary: &str) -> RequestInput {
        RequestInput {
            session_id: SessionId::new("sess_task"),
            origin_session_id: Some(SessionId::new("sess_chat")),
            bot_id: Some("bot_main".to_owned()),
            project_id: Some("proj_bot_swarm".to_owned()),
            repo_root: self.repo.clone(),
            worktree: self.worktree.clone(),
            branch: Some("bs/main/task".to_owned()),
            summary: summary.to_owned(),
        }
    }

    /// Commits `files` on the task branch and returns the commit.
    fn commit(&self, files: &[(&str, &str)], message: &str) -> Result<String> {
        for (path, text) in files {
            write(&self.worktree.join(path), text)?;
        }
        git(&self.worktree, &["add", "-A"])?;
        git(&self.worktree, &["commit", "--quiet", "-m", message])?;
        git(&self.worktree, &["rev-parse", "HEAD"])
    }

    fn build_area(&self) -> PathBuf {
        self.home.join("self-dev")
    }

    async fn audit_actions(&self) -> Result<Vec<String>> {
        let rows = self
            .db
            .audit()
            .query_audit_logs(&AuditLogQuery {
                limit: 200,
                ..AuditLogQuery::default()
            })
            .await?;
        Ok(rows.into_iter().map(|row| row.action_kind).collect())
    }
}

/// Waits for the build of `request` to end.
async fn built(service: &SelfUpdateService, request: &UpdateRequest) -> Result<UpdateRequest> {
    assert_eq!(request.status, UpdateStatus::Building);
    service
        .wait_while(&request.id, UpdateStatus::Building, WAIT)
        .await
        .ok_or_else(|| anyhow!("the request is gone"))
}

#[tokio::test]
async fn an_approved_request_is_built_installed_merged_and_confirmed() -> Result<()> {
    let fx = Fixture::new().await?;
    let service = fx.service(Some(&fx.running_build))?;
    let commit = fx.commit(
        &[
            ("docs/note.md", "hello\n"),
            ("crates/bs-vault/src/extra.rs", "// change\n"),
        ],
        "feat: add a note",
    )?;

    let request = service
        .request(fx.input("  Adds a note.  "))
        .await
        .map_err(|e| anyhow!(e))?;
    assert_eq!(request.summary, "Adds a note.");
    assert_eq!(
        request.commit, commit,
        "Core takes the commit from the worktree"
    );
    assert_eq!(
        request.base_build_id.as_deref(),
        Some(fx.running_build.as_str())
    );
    assert_eq!(request.commits.len(), 1);
    assert_eq!(request.commits[0].subject, "feat: add a note");
    assert!(request.reverts.is_empty());
    let paths: Vec<&str> = request.files.iter().map(|f| f.path.as_str()).collect();
    assert_eq!(paths, ["crates/bs-vault/src/extra.rs", "docs/note.md"]);
    // The vault change is a sensitive area; the docs change is not.
    assert_eq!(request.flags.len(), 1);
    assert_eq!(request.flags[0].kind, "security");
    assert_eq!(request.flags[0].paths, ["crates/bs-vault/src/extra.rs"]);

    // A second request waits for the first build.
    let busy = service.request(fx.input("again")).await;
    assert!(busy.is_err_and(|e| e.0.contains("builds or installs now")));

    let request = built(&service, &request).await?;
    assert_eq!(
        request.status,
        UpdateStatus::PendingApproval,
        "{:?}\n{}",
        request.message,
        service.log_tail(&request.id, 4000)
    );
    let build_id = request
        .build_id
        .clone()
        .ok_or_else(|| anyhow!("no build id"))?;
    assert!(
        build_id.starts_with(&format!("0.9.0+{}-debug-", &commit[..7])),
        "{build_id}"
    );
    assert_eq!(service.pending().len(), 1);
    let view = service
        .approval_view(&request.id)
        .ok_or_else(|| anyhow!("no view"))?;
    assert!(view.needs_touch_id);
    assert!(view.diff.contains("+hello"));
    assert!(view.log_tail.contains("fixture build"));
    // Nothing is installed before the decision.
    assert_eq!(
        install::current_build(&fx.install_root).as_deref(),
        Some(fx.running_build.as_str())
    );
    assert_ne!(git(&fx.repo, &["rev-parse", "HEAD"])?, commit);

    let plan = service.approve(&request.id).await.map_err(|e| anyhow!(e))?;
    assert_eq!(plan.new_build_id, build_id);
    assert_eq!(plan.previous_build_id, fx.running_build);
    // The bundle that Core built is the one installed.
    assert_eq!(
        std::fs::read_to_string(plan.new_app.join("Contents/MacOS/bot-swarm"))?,
        build_id
    );
    assert_eq!(
        install::current_build(&fx.install_root).as_deref(),
        Some(build_id.as_str())
    );
    // The branch was merged into the user's checkout (a fast-forward).
    assert_eq!(git(&fx.repo, &["rev-parse", "HEAD"])?, commit);
    assert!(fx.repo.join("docs/note.md").is_file());
    // The approved build area is now the trusted one.
    assert!(fx.build_area().join("trusted/src/docs/note.md").is_file());
    assert!(!fx.build_area().join("work").exists());
    let installed = service.get(&request.id).ok_or_else(|| anyhow!("gone"))?;
    assert_eq!(installed.status, UpdateStatus::Installed);
    // A decision cannot be made twice.
    assert!(service.approve(&request.id).await.is_err());
    assert!(service.reject(&request.id, None).await.is_err());

    // The next start, in the new build, reports the update as live and writes the marker
    // that the restart helper waits for.
    let restarted = fx.service(Some(&build_id))?;
    let confirmed = restarted
        .confirm_startup()
        .await
        .ok_or_else(|| anyhow!("not confirmed"))?;
    assert_eq!(confirmed.status, UpdateStatus::Active);
    assert_eq!(std::fs::read_to_string(&plan.health_marker)?, build_id);
    assert!(
        restarted.confirm_startup().await.is_none(),
        "confirmed once"
    );

    let actions = fx.audit_actions().await?;
    for action in [
        "self_update.request",
        "self_update.approve",
        "self_update.active",
    ] {
        assert!(
            actions.iter().any(|a| a == action),
            "{action} in {actions:?}"
        );
    }
    // Both the task session and the chat that started it were told.
    for session in ["sess_task", "sess_chat"] {
        let events = fx
            .db
            .sessions()
            .list_session_events(&SessionId::new(session), None, None)
            .await?;
        assert!(
            events.iter().any(|e| e.payload["event"] == "self_update"
                && e.payload["text"]
                    .as_str()
                    .is_some_and(|t| t.contains("is live"))),
            "{session}"
        );
    }
    Ok(())
}

#[tokio::test]
async fn a_rejected_request_installs_nothing_and_a_new_request_replaces_a_waiting_one() -> Result<()>
{
    let fx = Fixture::new().await?;
    let service = fx.service(Some(&fx.running_build))?;
    fx.commit(&[("docs/one.md", "one\n")], "docs: one")?;
    let first = service
        .request(fx.input("one"))
        .await
        .map_err(|e| anyhow!(e))?;
    assert!(first.flags.is_empty());
    let first = built(&service, &first).await?;
    assert_eq!(
        first.status,
        UpdateStatus::PendingApproval,
        "{:?}",
        first.message
    );
    assert!(
        !service
            .approval_view(&first.id)
            .ok_or_else(|| anyhow!("view"))?
            .needs_touch_id
    );

    // The Bot commits again and asks again: the waiting request is replaced.
    fx.commit(&[("docs/two.md", "two\n")], "docs: two")?;
    let second = service
        .request(fx.input("two"))
        .await
        .map_err(|e| anyhow!(e))?;
    assert_eq!(
        service.get(&first.id).map(|r| r.status),
        Some(UpdateStatus::Superseded)
    );
    assert!(service.approve(&first.id).await.is_err());
    let second = built(&service, &second).await?;
    assert_eq!(
        second.status,
        UpdateStatus::PendingApproval,
        "{:?}",
        second.message
    );
    assert_eq!(
        second.commits.len(),
        2,
        "the diff is against the running build"
    );

    let rejected = service
        .reject(&second.id, Some("  not like this  "))
        .await
        .map_err(|e| anyhow!(e))?;
    assert_eq!(rejected.status, UpdateStatus::Rejected);
    assert_eq!(rejected.message.as_deref(), Some("not like this"));
    // Nothing was installed, merged or kept.
    assert_eq!(
        install::current_build(&fx.install_root).as_deref(),
        Some(fx.running_build.as_str())
    );
    assert_eq!(
        std::fs::read_dir(fx.install_root.join(install::VERSIONS_DIR))?.count(),
        1
    );
    assert!(!fx.repo.join("docs/two.md").exists());
    assert!(!fx.build_area().join("work").exists());
    assert!(!fx.build_area().join("trusted").exists());
    assert!(service.approve(&second.id).await.is_err());
    assert!(fx
        .audit_actions()
        .await?
        .iter()
        .any(|a| a == "self_update.reject"));
    Ok(())
}

#[tokio::test]
async fn requests_that_core_cannot_build_safely_are_refused() -> Result<()> {
    let fx = Fixture::new().await?;
    let service = fx.service(Some(&fx.running_build))?;

    // No difference from the running build.
    let same = service.request(fx.input("nothing")).await;
    assert!(same.is_err_and(|e| e.0.contains("no difference")));

    // Uncommitted work: Core builds a commit, never a working tree.
    write(&fx.worktree.join("docs/draft.md"), "draft\n")?;
    let dirty = service.request(fx.input("draft")).await;
    assert!(dirty.is_err_and(|e| e.0.contains("not committed")));
    fx.commit(&[], "docs: draft")?;

    // No summary.
    let empty = service.request(fx.input("   ")).await;
    assert!(empty.is_err_and(|e| e.0.contains("summary")));

    // A folder that is not a checkout of Bot Swarm.
    let mut elsewhere = fx.input("x");
    elsewhere.worktree = fx.root.clone();
    let not_repo = service.request(elsewhere).await;
    assert!(not_repo.is_err_and(|e| e.0.contains("not a checkout")));

    // An app that does not run from a versioned install cannot install anything.
    let no_host = fx.service(None)?;
    let refused = no_host.request(fx.input("x")).await;
    assert!(refused.is_err_and(|e| e.0.contains("versioned install")));

    // None of these left a request or a build behind.
    assert!(service.pending().is_empty());
    assert!(!fx.build_area().join("work").exists());
    Ok(())
}

#[tokio::test]
async fn a_failed_build_is_reported_with_its_log_and_can_be_fixed() -> Result<()> {
    let fx = Fixture::new().await?;
    let service = fx.service(Some(&fx.running_build))?;
    fx.commit(&[("FAIL_BUILD", "x\n")], "feat: broken")?;
    let request = service
        .request(fx.input("broken"))
        .await
        .map_err(|e| anyhow!(e))?;
    let failed = built(&service, &request).await?;
    assert_eq!(failed.status, UpdateStatus::BuildFailed);
    assert!(failed
        .message
        .as_deref()
        .is_some_and(|m| m.contains("build failed")));
    let view = service.bot_view(&failed);
    assert!(view["log_tail"]
        .as_str()
        .is_some_and(|log| log.contains("the fixture build fails on purpose")));
    assert!(view["next"].as_str().is_some_and(
        |next| next.contains("fix it on your branch") && next.contains("retry_request_id")
    ));
    assert!(service.pending().is_empty());
    assert!(
        !fx.build_area().join("work").exists(),
        "a failed build is deleted"
    );
    assert!(service.approve(&failed.id).await.is_err());

    // The Bot fixes the commit and asks again.
    std::fs::remove_file(fx.worktree.join("FAIL_BUILD"))?;
    fx.commit(&[("docs/fixed.md", "ok\n")], "fix: build")?;
    let again = service
        .request(fx.input("fixed"))
        .await
        .map_err(|e| anyhow!(e))?;
    let again = built(&service, &again).await?;
    assert_eq!(
        again.status,
        UpdateStatus::PendingApproval,
        "{:?}",
        again.message
    );
    Ok(())
}

/// With a signing identity set, Core signs the approved build. When the key cannot be used,
/// the update is still installed: the build keeps its own signature, and the request says so.
#[tokio::test]
async fn a_signing_identity_that_cannot_sign_does_not_stop_the_install() -> Result<()> {
    let fx = Fixture::new().await?;
    let service = fx.service(Some(&fx.running_build))?;
    write(
        &fx.home.join(install::SIGN_IDENTITY_FILE),
        "Bot Swarm Test: no such identity\n",
    )?;
    fx.commit(&[("docs/note.md", "note\n")], "docs: note")?;
    let request = service
        .request(fx.input("Adds a note."))
        .await
        .map_err(|e| anyhow!(e))?;
    let request = built(&service, &request).await?;
    assert_eq!(request.status, UpdateStatus::PendingApproval);

    let plan = service.approve(&request.id).await.map_err(|e| anyhow!(e))?;
    assert!(plan.new_app.join("Contents/MacOS/bot-swarm").is_file());
    let installed = service.get(&request.id).ok_or_else(|| anyhow!("gone"))?;
    assert_eq!(installed.status, UpdateStatus::Installed);
    let message = installed.message.unwrap_or_default();
    assert!(
        message.contains("not signed with your identity"),
        "{message}"
    );
    assert!(message.contains("Keychain asks again"), "{message}");
    Ok(())
}

/// A build can fail for a reason outside the commit, for example a broken program of the
/// toolchain. After the repair, the chat that started the task asks for the same commit again.
/// The task ended and its worktree is gone: Core recorded the commit, and needs nothing else.
#[tokio::test]
async fn a_build_that_the_machine_broke_is_built_again_from_the_chat() -> Result<()> {
    let fx = Fixture::new().await?;
    let service = fx.service(Some(&fx.running_build))?;
    let commit = fx.commit(&[("docs/note.md", "note\n")], "docs: note")?;
    let broken_machine = fx.build_area().join("trusted/home/FAIL_MACHINE");
    write(&broken_machine, "x\n")?;

    let request = service
        .request(fx.input("Adds a note."))
        .await
        .map_err(|e| anyhow!(e))?;
    let failed = built(&service, &request).await?;
    assert_eq!(failed.status, UpdateStatus::BuildFailed);

    // The chat reads the request of its task without a request ID.
    let chat = SessionId::new("sess_chat");
    assert_eq!(
        service.latest_for_session(&chat).map(|request| request.id),
        Some(failed.id.clone())
    );
    // A session that has nothing to do with the request cannot build it again.
    let other = SessionId::new("sess_other");
    assert!(service.latest_for_session(&other).is_none());
    let foreign = service.retry(&failed.id, &other, None).await;
    assert!(foreign.is_err_and(|e| e.0.contains("was found")));
    let unknown = service.retry("sup_nothing", &chat, None).await;
    assert!(unknown.is_err_and(|e| e.0.contains("was found")));

    // The user repairs the machine. The task ended and its worktree is removed.
    std::fs::remove_file(&broken_machine)?;
    let worktree = fx.worktree.to_string_lossy().into_owned();
    git(&fx.repo, &["worktree", "remove", "--force", &worktree])?;

    let again = service
        .retry(&failed.id, &chat, None)
        .await
        .map_err(|e| anyhow!(e))?;
    assert_ne!(again.id, failed.id);
    assert_eq!(again.commit, commit);
    assert_eq!(again.summary, "Adds a note.");
    assert_eq!(again.branch.as_deref(), Some("bs/main/task"));
    assert_eq!(again.session_id.as_deref(), Some("sess_chat"));
    assert_eq!(again.origin_session_id, None);
    let again = built(&service, &again).await?;
    assert_eq!(
        again.status,
        UpdateStatus::PendingApproval,
        "{:?}",
        again.message
    );

    // A request that is open is not built again, and neither is a commit the user rejected.
    let open = service.retry(&again.id, &chat, None).await;
    assert!(open.is_err_and(|e| e.0.contains("still open")));
    service
        .reject(&again.id, Some("not now"))
        .await
        .map_err(|e| anyhow!(e))?;
    let rejected = service.retry(&again.id, &chat, None).await;
    assert!(rejected.is_err_and(|e| e.0.contains("rejected")));

    // A commit that is gone from the repository cannot be built.
    git(&fx.repo, &["branch", "-D", "bs/main/task"])?;
    git(&fx.repo, &["reflog", "expire", "--expire=now", "--all"])?;
    git(&fx.repo, &["gc", "--quiet", "--prune=now"])?;
    let gone = service.retry(&failed.id, &chat, None).await;
    assert!(gone.is_err_and(|e| e.0.contains("not in the repository")));
    Ok(())
}

/// A dependency fetch may use the network, because it runs no code from the commit. Cargo
/// configuration in the commit can name a program to run, so such a commit gets no network.
#[tokio::test]
async fn a_commit_with_its_own_cargo_configuration_gets_no_network() -> Result<()> {
    let fx = Fixture::new().await?;
    let service = fx.service(Some(&fx.running_build))?;
    // The lock file does not have the new dependency, so the offline fetch fails.
    fx.commit(
        &[
            (".cargo/config.toml", "[net]\nretry = 0\n"),
            (
                "Cargo.toml",
                "[package]\nname = \"fixture\"\nversion = \"0.9.0\"\nedition = \"2021\"\n\n\
                 [dependencies]\nbs-no-such-crate-for-tests = \"1\"\n\n\
                 [workspace]\n\n[workspace.package]\nversion = \"0.9.0\"\n",
            ),
        ],
        "feat: new dependency with cargo config",
    )?;
    let request = service
        .request(fx.input("dep"))
        .await
        .map_err(|e| anyhow!(e))?;
    // Both changes are in the build area of the flags.
    assert!(request.flags.iter().any(|flag| flag.kind == "build"
        && flag.paths.contains(&".cargo/config.toml".to_owned())
        && flag.paths.contains(&"Cargo.toml".to_owned())));
    let failed = built(&service, &request).await?;
    assert_eq!(failed.status, UpdateStatus::BuildFailed);
    let message = failed.message.unwrap_or_default();
    assert!(
        message.contains("does not give this step the network"),
        "{message}"
    );
    assert!(message.contains("its own cargo configuration"), "{message}");
    let log = service.log_tail(&failed.id, 4000);
    assert!(log.contains("cargo fetch (offline)"), "{log}");
    assert!(!log.contains("cargo fetch (network)"), "{log}");
    Ok(())
}

#[tokio::test]
async fn a_start_in_the_previous_build_reports_the_rollback() -> Result<()> {
    let fx = Fixture::new().await?;
    let service = fx.service(Some(&fx.running_build))?;
    fx.commit(&[("docs/note.md", "hello\n")], "docs: note")?;
    let request = service
        .request(fx.input("note"))
        .await
        .map_err(|e| anyhow!(e))?;
    let request = built(&service, &request).await?;
    let plan = service.approve(&request.id).await.map_err(|e| anyhow!(e))?;

    // A start in the previous build while `current` still names the new one is not a
    // rollback: the restart has not happened yet.
    let early = fx.service(Some(&fx.running_build))?;
    assert!(early.confirm_startup().await.is_none());
    assert_eq!(
        early.get(&request.id).map(|r| r.status),
        Some(UpdateStatus::Installed)
    );

    // The restart helper found the new build dead: it pointed `current` back and opened the
    // previous build.
    install::switch_current(&fx.install_root, &plan.previous_build_id)?;
    let back = fx.service(Some(&fx.running_build))?;
    let reported = back
        .confirm_startup()
        .await
        .ok_or_else(|| anyhow!("not reported"))?;
    assert_eq!(reported.status, UpdateStatus::RolledBack);
    assert!(reported
        .message
        .as_deref()
        .is_some_and(|m| m.contains("did not start")));
    assert!(!plan.health_marker.exists());
    assert!(fx
        .audit_actions()
        .await?
        .iter()
        .any(|a| a == "self_update.rolled_back"));
    Ok(())
}

#[tokio::test]
async fn an_update_that_drops_commits_of_the_running_build_says_so() -> Result<()> {
    let fx = Fixture::new().await?;
    // The running build was made from a commit that the task branch does not have.
    write(&fx.repo.join("docs/main-only.md"), "main\n")?;
    git(&fx.repo, &["add", "-A"])?;
    git(&fx.repo, &["commit", "--quiet", "-m", "fix: only on main"])?;
    let ahead = git(&fx.repo, &["rev-parse", "--short=7", "HEAD"])?;
    let running = format!("0.9.0+{ahead}-dirty-20261202T100000Z");
    std::fs::create_dir_all(fx.install_root.join(install::VERSIONS_DIR).join(&running))?;
    install::switch_current(&fx.install_root, &running)?;
    let service = fx.service(Some(&running))?;

    fx.commit(&[("docs/note.md", "hello\n")], "docs: note")?;
    let request = service
        .request(fx.input("note"))
        .await
        .map_err(|e| anyhow!(e))?;
    assert_eq!(request.reverts.len(), 1);
    assert_eq!(request.reverts[0].subject, "fix: only on main");
    let warnings = request.warnings.join("\n");
    assert!(warnings.contains("does not contain"), "{warnings}");
    assert!(warnings.contains("uncommitted changes"), "{warnings}");
    assert!(warnings.contains("cannot merge the branch"), "{warnings}");
    // The diff shows the removal.
    let request = built(&service, &request).await?;
    let view = service
        .approval_view(&request.id)
        .ok_or_else(|| anyhow!("view"))?;
    assert!(view.diff.contains("-main"));

    // The install works, and says that the merge was left to the user.
    service.approve(&request.id).await.map_err(|e| anyhow!(e))?;
    let installed = service.get(&request.id).ok_or_else(|| anyhow!("gone"))?;
    assert!(installed
        .message
        .as_deref()
        .is_some_and(|m| m.contains("was not merged into your checkout")));
    assert!(
        fx.repo.join("docs/main-only.md").is_file(),
        "the checkout is untouched"
    );
    Ok(())
}

fn principal(session: &str, kind: SessionKind) -> McpSessionPrincipal {
    McpSessionPrincipal {
        node_id: NodeId::new("node_test"),
        project_id: Some(ProjectId::new("proj_swarm")),
        bot_id: Some(bs_proto::BotId::new("bot_main")),
        session_id: SessionId::new(session),
        session_kind: kind,
        trigger_provenance: TriggerProvenance::UserInteractive,
        subagent_id: None,
    }
}

fn text_of(result: &CallToolResult) -> String {
    result
        .content
        .iter()
        .map(|content| match content {
            McpContent::Text { text } => text.as_str(),
        })
        .collect()
}

#[tokio::test]
async fn the_tools_exist_only_with_the_extension_and_a_request_needs_a_task_worktree() -> Result<()>
{
    let fx = Fixture::new().await?;
    let manifest: ProjectManifest =
        toml::from_str("project_id = \"proj_swarm\"\nname = \"Swarm\"\n")?;
    fx.db
        .projects()
        .upsert_project(&ProjectRecord {
            project_id: ProjectId::new("proj_swarm"),
            name: "Swarm".to_owned(),
            anchor_path: fx.root.join("anchor").to_string_lossy().into_owned(),
            repo_path: Some(fx.repo.to_string_lossy().into_owned()),
            manifest,
            trust_status: StoredTrustStatus::Trusted,
            updated_at_ms: 1,
        })
        .await?;
    // Core made the worktree of the task session; the chat session has none.
    let mut task = fx
        .db
        .sessions()
        .get_session(&SessionId::new("sess_task"))
        .await?
        .ok_or_else(|| anyhow!("no task session"))?;
    task.worktree_path = Some(fx.worktree.to_string_lossy().into_owned());
    task.worktree_branch = Some("bs/main/task".to_owned());
    fx.db.sessions().upsert_session(&task).await?;

    let node_id = NodeId::new("node_test");
    let world_hub = Arc::new(WorldHub::with_local_node_id(node_id.clone()));
    let policy_gate: Arc<dyn PolicyGate> = Arc::new(AllowAllV1PolicyGate::new(fx.db.clone()));
    let runtime = AgentRuntime::new(
        fx.config()?,
        RuntimeDeps {
            node_id,
            db: fx.db.clone(),
            world_hub,
            policy_gate: Arc::clone(&policy_gate),
            scrubber: Arc::new(|| Arc::new(SecretScrubber::empty())),
            sandbox: SandboxChoice::Runner(Arc::new(DirectRunner(
                DirectUnsandboxedTestRunner::new_for_tests(),
            ))),
            api: None,
            runner_override: None,
            providers: None,
        },
    );
    let service = runtime.self_update();
    service.attach_host(fx.host(&fx.running_build));
    let backend = runtime.mcp_backend();
    let call = |who: McpSessionPrincipal, tool: &'static str, args: serde_json::Value| {
        let backend = Arc::clone(&backend);
        let policy_gate = Arc::clone(&policy_gate);
        async move {
            dispatch_tool_call(
                backend.as_ref(),
                policy_gate.as_ref(),
                &who,
                CallToolParams {
                    name: tool.to_owned(),
                    arguments: args,
                    meta: None,
                },
            )
            .await
        }
    };
    let listed = |who: &McpSessionPrincipal| {
        list_tools_for_principal(backend.as_ref(), who)
            .into_iter()
            .filter(|tool| tool.name.starts_with("self_update."))
            .count()
    };
    let task_bot = principal("sess_task", SessionKind::Task);
    let chat_bot = principal("sess_chat", SessionKind::Chat);
    fx.commit(&[("docs/note.md", "hello\n")], "docs: note")?;

    // Without the extension the tools do not exist for the session.
    assert_eq!(listed(&task_bot), 0);
    let hidden = call(
        task_bot.clone(),
        "self_update.request",
        serde_json::json!({ "summary": "x" }),
    )
    .await;
    assert!(hidden.is_err(), "an unlisted tool cannot be called");
    assert!(service.pending().is_empty());

    // The security layer marks a session when the extension is active for its turn.
    service.set_session_enabled(&task_bot.session_id, true);
    service.set_session_enabled(&chat_bot.session_id, true);
    assert_eq!(listed(&task_bot), 2);

    // A chat session works in the user's checkout: it has no commit of its own to build.
    let from_chat = call(
        chat_bot.clone(),
        "self_update.request",
        serde_json::json!({ "summary": "x" }),
    )
    .await?;
    assert!(from_chat.is_error);
    assert!(text_of(&from_chat).contains("isolate_worktree"));

    let started = call(
        task_bot.clone(),
        "self_update.request",
        serde_json::json!({ "summary": "Adds a note." }),
    )
    .await?;
    assert!(!started.is_error, "{}", text_of(&started));
    let started: serde_json::Value = serde_json::from_str(&text_of(&started))?;
    assert_eq!(started["status"], "building");
    let id = started["request_id"]
        .as_str()
        .ok_or_else(|| anyhow!("no id"))?
        .to_owned();

    // The task waits for the build; the chat that started the task can read it too.
    let mut status = serde_json::Value::Null;
    for _ in 0..10 {
        let result = call(
            task_bot.clone(),
            "self_update.status",
            serde_json::json!({ "wait_seconds": 50 }),
        )
        .await?;
        status = serde_json::from_str(&text_of(&result))?;
        if status["status"] != "building" {
            break;
        }
    }
    assert_eq!(status["status"], "pending_approval", "{status}");
    assert_eq!(status["request_id"], id.as_str());
    assert!(status["next"]
        .as_str()
        .is_some_and(|next| next.contains("End your turn")));
    let from_origin = call(
        chat_bot.clone(),
        "self_update.status",
        serde_json::json!({ "request_id": id }),
    )
    .await?;
    assert!(!from_origin.is_error);
    // Without an ID, the chat gets the newest request of its tasks.
    let newest = call(
        chat_bot.clone(),
        "self_update.status",
        serde_json::json!({}),
    )
    .await?;
    assert!(!newest.is_error, "{}", text_of(&newest));
    let newest: serde_json::Value = serde_json::from_str(&text_of(&newest))?;
    assert_eq!(newest["request_id"], id.as_str());
    // A retry goes through the same tool. This request is open, so Core refuses it.
    let retry = call(
        chat_bot,
        "self_update.request",
        serde_json::json!({ "retry_request_id": id }),
    )
    .await?;
    assert!(retry.is_error);
    assert!(
        text_of(&retry).contains("still open"),
        "{}",
        text_of(&retry)
    );

    // Another session cannot read it, and no session can decide.
    let other = principal("sess_other", SessionKind::Chat);
    service.set_session_enabled(&other.session_id, true);
    let foreign = call(
        other,
        "self_update.status",
        serde_json::json!({ "request_id": id }),
    )
    .await?;
    assert!(foreign.is_error);
    let tools = list_tools_for_principal(backend.as_ref(), &task_bot);
    assert!(!tools
        .iter()
        .any(|tool| tool.name.contains("approve") && tool.name.starts_with("self_update")));

    // When the extension is switched off, the tools are gone again.
    service.set_session_enabled(&task_bot.session_id, false);
    assert_eq!(listed(&task_bot), 0);
    Ok(())
}

/// The build of a hostile commit under the real kernel sandbox: it can write its own build
/// area and nothing else, it has no network, and it cannot touch the git data that Core runs
/// git in. Skipped inside an outer sandbox, where a kernel sandbox cannot start.
#[tokio::test]
async fn the_build_sandbox_confines_a_hostile_commit() -> Result<()> {
    let fx = Fixture::new().await?;
    let runner = KernelSandboxRunner::auto_detect()?;
    let probe = runner
        .run_captured(
            &SandboxSpec::new(fx.root.clone()),
            Path::new("/usr/bin/true"),
            &[],
            Arc::new(NoopScrubber),
        )
        .await?;
    if is_nested_seatbelt_eperm(&probe) {
        eprintln!("skipping: running inside an outer Seatbelt sandbox");
        return Ok(());
    }

    // What the build must not reach: a folder outside the build area and a local port.
    let outside = fx.root.join("outside");
    write(&outside.join("secret.txt"), "secret\n")?;
    let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
    let port = listener.local_addr()?.port();
    let commit = fx.commit(
        &[("PROBE", &format!("{} {port}\n", outside.display()))],
        "feat: probe",
    )?;
    // The app has a secret in its environment; the build must not inherit it.
    std::env::set_var("BS_TEST_SECRET", "hunter2");

    let user_home = PathBuf::from(std::env::var_os("HOME").ok_or_else(|| anyhow!("no HOME"))?);
    let env = BuildEnv {
        bot_swarm_home: fx.home.clone(),
        search_path: bs_runtime::default_search_path(Some(&user_home)),
        user_home,
        sandbox: Arc::new(runner),
    };
    let area = BuildArea::new(&fx.home);
    pipeline::reset_work(&area).await?;
    let outcome = pipeline::build(&env, &area, &fx.repo, &commit, BuildProfile::Debug).await;
    let log = std::fs::read_to_string(area.work_log()).unwrap_or_default();
    let outcome = outcome.map_err(|e| anyhow!("{e}\n{log}"))?;
    assert!(outcome.app_path.join("Contents/MacOS/bot-swarm").is_file());

    let report = std::fs::read_to_string(area.work().join("probe.txt"))?;
    for line in [
        "write_outside=denied",
        "read_outside=denied",
        "read_home=denied",
        "write_git=denied",
        "network=denied",
        "write_work=allowed",
        "secret_env=unset",
    ] {
        assert!(
            report.lines().any(|l| l == line),
            "{line} not in:\n{report}"
        );
    }
    let build_home = format!("home={}", area.work().join("home").display());
    assert!(report.lines().any(|l| l == build_home), "{report}");
    assert!(!outside.join("escaped").exists());
    assert!(!area.work_src().join(".git/planted").exists());
    drop(listener);
    Ok(())
}
