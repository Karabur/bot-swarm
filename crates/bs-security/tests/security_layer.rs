//! Kernel and built-in extension tests. Filesystem work stays inside `tempfile` directories.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::Result;
use bs_proto::{BotId, SessionId, SessionKind};
use bs_security::{
    Applicability, BaseGrants, Ceiling, Contribution, ExtensionError, ExtensionHost,
    ExtensionManifest, FsRule, PathScope, SandboxExtension, SecurityError, SecurityKernel,
    SessionSecurityContext, GIT_EXTENSION_ID,
};
use tempfile::TempDir;

/// A host with a fixed developer directory and environment.
struct FakeHost {
    developer_dir: Option<PathBuf>,
    env: BTreeMap<String, String>,
}

impl ExtensionHost for FakeHost {
    fn find_host_binary(&self, _name: &str) -> Option<PathBuf> {
        None
    }
    fn developer_dir(&self) -> Option<PathBuf> {
        self.developer_dir.clone()
    }
    fn is_dir(&self, path: &Path) -> bool {
        path.is_dir()
    }
    fn is_file(&self, path: &Path) -> bool {
        path.is_file()
    }
    fn host_env(&self, name: &str) -> Option<String> {
        self.env.get(name).cloned()
    }
    fn git_common_dir(&self, workspace: &Path) -> Option<PathBuf> {
        bs_security::SystemExtensionHost::default().git_common_dir(workspace)
    }
}

struct Fixture {
    _tmp: TempDir,
    workspace: PathBuf,
    session_tmp: PathBuf,
    developer_dir: PathBuf,
    home: PathBuf,
}

fn fixture() -> Result<Fixture> {
    let tmp = TempDir::new()?;
    let root = std::fs::canonicalize(tmp.path())?;
    let workspace = root.join("workspace");
    let session_tmp = root.join("session");
    let developer_dir = root.join("Developer");
    let home = root.join("home");
    std::fs::create_dir_all(workspace.join(".git/hooks"))?;
    std::fs::write(workspace.join(".git/config"), "[core]\n")?;
    std::fs::create_dir_all(&session_tmp)?;
    std::fs::create_dir_all(developer_dir.join("usr/bin"))?;
    std::fs::write(developer_dir.join("usr/bin/git"), "#!/bin/sh\n")?;
    std::fs::create_dir_all(home.join(".ssh"))?;
    Ok(Fixture {
        _tmp: tmp,
        workspace,
        session_tmp,
        developer_dir,
        home,
    })
}

fn context(fx: &Fixture, bot_name: &str) -> SessionSecurityContext {
    SessionSecurityContext {
        session_id: SessionId::new("sess_test"),
        session_kind: SessionKind::Chat,
        bot_id: Some(BotId::new("bot_main")),
        bot_name: Some(bot_name.to_owned()),
        project_id: None,
        workspace_root: fx.workspace.clone(),
        trusted_git_common_dir: None,
        session_dir: SecurityKernel::session_dir(&fx.session_tmp.with_file_name("sockets")),
        session_tmp: fx.session_tmp.clone(),
        socket_dir: fx.session_tmp.with_file_name("sockets"),
        network: Default::default(),
        gateway: None,
        enabled_extensions: Default::default(),
        extension_grants: Default::default(),
    }
}

fn base(fx: &Fixture) -> BaseGrants {
    let mut env = BTreeMap::new();
    env.insert("PATH".to_owned(), "/usr/bin:/bin".to_owned());
    BaseGrants {
        readable: Vec::new(),
        writable: vec![fx.session_tmp.clone()],
        denied: vec![fx.home.join(".ssh")],
        env,
        session_tmp: fx.session_tmp.clone(),
        core_sockets: vec![fx.home.join("mcp.sock")],
        ..BaseGrants::default()
    }
}

fn host(fx: &Fixture) -> Arc<FakeHost> {
    let mut env = BTreeMap::new();
    env.insert("LANG".to_owned(), "en_US.UTF-8".to_owned());
    env.insert(
        "SSH_AUTH_SOCK".to_owned(),
        "/tmp/user-agent.sock".to_owned(),
    );
    env.insert("GH_TOKEN".to_owned(), "user-token".to_owned());
    Arc::new(FakeHost {
        developer_dir: Some(fx.developer_dir.clone()),
        env,
    })
}

/// An extension whose contribution the test chooses.
struct Scripted {
    manifest: ExtensionManifest,
    contribution: Contribution,
}

impl Scripted {
    fn new(id: &str, ceiling: Ceiling, contribution: Contribution) -> Arc<Self> {
        Arc::new(Self {
            manifest: ExtensionManifest {
                id: id.to_owned(),
                version: "0.0.1".to_owned(),
                description: "test".to_owned(),
                uses: Vec::new(),
                ceiling,
                default_enabled: true,
            },
            contribution,
        })
    }
}

impl SandboxExtension for Scripted {
    fn manifest(&self) -> &ExtensionManifest {
        &self.manifest
    }
    fn detect(&self, _: &SessionSecurityContext, _: &dyn ExtensionHost) -> Applicability {
        Applicability::Applies
    }
    fn prepare(
        &self,
        _: &SessionSecurityContext,
        _: &dyn ExtensionHost,
    ) -> Result<Contribution, ExtensionError> {
        Ok(self.contribution.clone())
    }
}

fn violation(result: Result<bs_security::SessionPlan, SecurityError>) -> Result<String> {
    match result {
        Err(SecurityError::ExtensionViolation { reason, .. }) => Ok(reason),
        Err(other) => anyhow::bail!("unexpected error: {other}"),
        Ok(_) => anyhow::bail!("the kernel accepted a contribution it must refuse"),
    }
}

#[test]
fn base_profile_is_closed_without_extensions() -> Result<()> {
    let fx = fixture()?;
    let kernel = SecurityKernel::with_builtin_extensions(host(&fx));
    let plan = kernel.plan_session(&context(&fx, "Main"), base(&fx), &|_| false)?;

    assert_eq!(
        plan.env.get("LANG").map(String::as_str),
        Some("en_US.UTF-8")
    );
    assert_eq!(
        plan.env.get("PATH").map(String::as_str),
        Some("/usr/bin:/bin")
    );
    assert!(
        !plan.env.contains_key("SSH_AUTH_SOCK"),
        "credentials are never inherited"
    );
    assert!(!plan.env.contains_key("GH_TOKEN"));
    assert_eq!(plan.unix_socket_connect, vec![fx.home.join("mcp.sock")]);
    assert!(!plan.host_services.clipboard && !plan.host_services.keychain);
    let session_dir = SecurityKernel::session_dir(&fx.session_tmp.with_file_name("sockets"));
    assert!(plan.write_denied.contains(&session_dir));
    assert!(plan.readable.contains(&session_dir));
    assert!(
        !session_dir.starts_with(&fx.session_tmp),
        "generated files never live where the agent can write"
    );
    assert!(plan.active_extensions.is_empty());
    assert_eq!(plan.skipped_extensions.len(), kernel.extension_ids().len());
    Ok(())
}

/// Review-3 S-M11: the kernel writes a generated file as a new file. A symbolic link planted
/// in its place is replaced, never written through, and a linked extension folder stops the
/// session.
#[test]
fn generated_files_never_follow_a_planted_symbolic_link() -> Result<()> {
    let fx = fixture()?;
    let kernel = SecurityKernel::with_builtin_extensions(host(&fx));
    let ctx = context(&fx, "Main");
    let victim = fx.home.join(".zshrc");
    std::fs::write(&victim, "user's own file\n")?;
    let plan = kernel.plan_session(&ctx, base(&fx), &|id| id == GIT_EXTENSION_ID)?;
    let config = PathBuf::from(
        plan.env
            .get("GIT_CONFIG_GLOBAL")
            .cloned()
            .unwrap_or_default(),
    );
    std::fs::remove_file(&config)?;
    std::os::unix::fs::symlink(&victim, &config)?;

    kernel.plan_session(&ctx, base(&fx), &|id| id == GIT_EXTENSION_ID)?;
    assert_eq!(std::fs::read_to_string(&victim)?, "user's own file\n");
    let meta = std::fs::symlink_metadata(&config)?;
    assert!(meta.is_file(), "the link is replaced by a regular file");
    assert!(std::fs::read_to_string(&config)?.contains("[user]"));

    // A linked extension folder: the session does not start, and nothing is written there.
    let dir = config.parent().expect("extension folder").to_path_buf();
    let elsewhere = fx.home.join("elsewhere");
    std::fs::create_dir_all(&elsewhere)?;
    std::fs::remove_dir_all(&dir)?;
    std::os::unix::fs::symlink(&elsewhere, &dir)?;
    assert!(kernel
        .plan_session(&ctx, base(&fx), &|id| id == GIT_EXTENSION_ID)
        .is_err());
    assert_eq!(std::fs::read_dir(&elsewhere)?.count(), 0);
    Ok(())
}

#[test]
fn git_extension_gives_git_an_identity_and_protects_the_repository() -> Result<()> {
    let fx = fixture()?;
    let kernel = SecurityKernel::with_builtin_extensions(host(&fx));
    let ctx = context(&fx, "Re\"viewer\n[core]\n\tfsmonitor = evil");
    let plan = kernel.plan_session(&ctx, base(&fx), &|id| id == GIT_EXTENSION_ID)?;

    assert_eq!(plan.active_extensions, vec![GIT_EXTENSION_ID.to_owned()]);
    let path = plan.env.get("PATH").cloned().unwrap_or_default();
    assert!(
        path.starts_with(&format!("{}/usr/bin:", fx.developer_dir.display())),
        "the real git comes first on PATH: {path}"
    );
    assert!(plan.readable.contains(&fx.developer_dir));
    assert!(plan.write_denied.contains(&fx.workspace.join(".git/hooks")));
    assert!(
        !plan
            .write_denied
            .contains(&fx.workspace.join(".git/config")),
        "normal git work writes `.git/config`"
    );
    assert_eq!(
        plan.env.get("GIT_TERMINAL_PROMPT").map(String::as_str),
        Some("0")
    );

    let config_path = PathBuf::from(
        plan.env
            .get("GIT_CONFIG_GLOBAL")
            .cloned()
            .unwrap_or_default(),
    );
    assert!(config_path.starts_with(&ctx.session_dir));
    let config = std::fs::read_to_string(&config_path)?;
    assert!(config.contains("email = \"bot_main@bots.bot-swarm.invalid\""));
    assert!(config.contains("helper =\n"));
    // A hostile Bot name cannot add a config line.
    assert!(
        !config
            .lines()
            .any(|line| line.trim_start().starts_with("[core]")
                || line.trim_start().starts_with("fsmonitor")),
        "config: {config}"
    );
    assert_eq!(
        config.lines().filter(|line| line.starts_with('[')).count(),
        3
    );

    assert!(plan.preamble.contains("add worktrees"));
    assert!(plan.provenance.iter().any(|p| p.source == GIT_EXTENSION_ID));
    Ok(())
}

#[test]
fn kernel_refuses_contributions_outside_the_ceiling_or_against_fixed_rules() -> Result<()> {
    let fx = fixture()?;
    let ctx = context(&fx, "Main");
    let run = |ceiling: Ceiling, contribution: Contribution| {
        let kernel = SecurityKernel::new(host(&fx));
        kernel.register(Scripted::new("test.ext", ceiling, contribution));
        kernel.plan_session(&ctx, base(&fx), &|_| true)
    };

    // Read outside the ceiling.
    let reason = violation(run(
        Ceiling::default(),
        Contribution {
            fs: vec![FsRule::read("/etc")],
            ..Contribution::default()
        },
    ))?;
    assert!(reason.contains("outside its ceiling"), "{reason}");

    // Inside the ceiling, but on the deny list: the deny list wins.
    let reason = violation(run(
        Ceiling {
            fs_read: vec![PathScope::Absolute(fx.home.clone())],
            ..Ceiling::default()
        },
        Contribution {
            fs: vec![FsRule::read(fx.home.clone())],
            ..Contribution::default()
        },
    ))?;
    assert!(reason.contains("denied path"), "{reason}");

    // An environment variable that the ceiling does not list.
    let mut env = BTreeMap::new();
    env.insert("LD_PRELOAD".to_owned(), "/tmp/x.so".to_owned());
    let reason = violation(run(
        Ceiling::default(),
        Contribution {
            env,
            ..Contribution::default()
        },
    ))?;
    assert!(reason.contains("LD_PRELOAD"), "{reason}");

    // A host socket that the ceiling does not name (for example the Docker socket).
    let reason = violation(run(
        Ceiling::default(),
        Contribution {
            unix_sockets: vec![PathBuf::from("/var/run/docker.sock")],
            ..Contribution::default()
        },
    ))?;
    assert!(reason.contains("Unix socket"), "{reason}");

    // The same socket passes once the approved ceiling names it.
    let plan = run(
        Ceiling {
            external_unix_sockets: vec![PathBuf::from("/var/run/docker.sock")],
            ..Ceiling::default()
        },
        Contribution {
            unix_sockets: vec![PathBuf::from("/var/run/docker.sock")],
            ..Contribution::default()
        },
    )?;
    assert!(plan
        .unix_socket_connect
        .contains(&PathBuf::from("/var/run/docker.sock")));
    Ok(())
}

#[test]
fn two_extensions_cannot_set_the_same_variable_and_missing_dependencies_skip() -> Result<()> {
    let fx = fixture()?;
    let ctx = context(&fx, "Main");
    let ceiling = Ceiling {
        env: vec!["SHARED".to_owned()],
        ..Ceiling::default()
    };
    let mut env = BTreeMap::new();
    env.insert("SHARED".to_owned(), "1".to_owned());
    let contribution = Contribution {
        env,
        ..Contribution::default()
    };

    let kernel = SecurityKernel::new(host(&fx));
    kernel.register(Scripted::new(
        "test.a",
        ceiling.clone(),
        contribution.clone(),
    ));
    kernel.register(Scripted::new(
        "test.b",
        ceiling.clone(),
        contribution.clone(),
    ));
    match kernel.plan_session(&ctx, base(&fx), &|_| true) {
        Err(SecurityError::Conflict {
            first,
            second,
            what,
        }) => {
            assert_eq!(
                (first.as_str(), second.as_str(), what.as_str()),
                ("test.a", "test.b", "SHARED")
            );
        }
        other => anyhow::bail!(
            "expected a conflict, got {:?}",
            other.map(|p| p.active_extensions)
        ),
    }

    let dependent = Arc::new(Scripted {
        manifest: ExtensionManifest {
            id: "test.dependent".to_owned(),
            version: "0.0.1".to_owned(),
            description: "test".to_owned(),
            uses: vec!["test.missing".to_owned()],
            ceiling,
            default_enabled: true,
        },
        contribution,
    });
    let kernel = SecurityKernel::new(host(&fx));
    kernel.register(dependent);
    let plan = kernel.plan_session(&ctx, base(&fx), &|_| true)?;
    assert!(plan.active_extensions.is_empty());
    assert!(plan.skipped_extensions[0].reason.contains("test.missing"));
    assert!(!plan.env.contains_key("SHARED"));
    Ok(())
}

/// End to end on macOS: real git, real Seatbelt, plan built by the kernel.
#[cfg(target_os = "macos")]
#[tokio::test]
async fn git_runs_under_seatbelt_with_the_kernel_plan() -> Result<()> {
    use bs_sandbox::{
        is_nested_seatbelt_eperm, KernelSandboxRunner, NoopScrubber, SandboxRunner, SandboxSpec,
        TextScrubber,
    };
    use bs_security::SystemExtensionHost;

    let system_host = Arc::new(SystemExtensionHost::new(vec![
        PathBuf::from("/usr/bin"),
        PathBuf::from("/bin"),
    ]));
    if system_host.developer_dir().is_none() {
        eprintln!("skipping: no developer toolchain is installed");
        return Ok(());
    }
    let fx = fixture()?;
    // A real repository in place of the fixture's fake `.git`.
    std::fs::remove_dir_all(fx.workspace.join(".git"))?;
    let init = std::process::Command::new("git")
        .args(["init", "-q"])
        .current_dir(&fx.workspace)
        .status()?;
    anyhow::ensure!(init.success(), "git init failed on the host");

    let kernel = SecurityKernel::with_builtin_extensions(system_host);
    let ctx = context(&fx, "Release Bot");
    let mut grants = base(&fx);
    grants
        .env
        .insert("HOME".to_owned(), fx.home.to_string_lossy().into_owned());
    grants.env.insert(
        "TMPDIR".to_owned(),
        fx.session_tmp.to_string_lossy().into_owned(),
    );
    let plan = kernel.plan_session(&ctx, grants, &|_| true)?;

    let mut spec = SandboxSpec::new(&fx.workspace);
    spec.writable_paths.push(fx.workspace.clone());
    plan.apply_to_spec(&mut spec);

    let runner = KernelSandboxRunner::macos_seatbelt()?;
    let scrubber: Arc<dyn TextScrubber> = Arc::new(NoopScrubber);
    let sh = |script: &str| {
        let (runner, spec, scrubber) = (runner.clone(), spec.clone(), Arc::clone(&scrubber));
        let script = script.to_owned();
        async move {
            runner
                .run_captured(
                    &spec,
                    Path::new("/bin/sh"),
                    &["-c".to_owned(), script],
                    scrubber,
                )
                .await
        }
    };

    let probe = sh("echo ok").await?;
    if is_nested_seatbelt_eperm(&probe) {
        eprintln!("skipping: running inside an outer Seatbelt sandbox");
        return Ok(());
    }

    let commit = sh("git commit -q --allow-empty -m probe && git log -1 --format=%an").await?;
    assert_eq!(
        commit.exit_code,
        Some(0),
        "git must work: {}",
        commit.stderr
    );
    assert_eq!(commit.stdout.trim(), "Release Bot");

    // Normal branch and worktree work, which writes `.git/config` and `.git/worktrees`.
    let work = sh(
        "git checkout -q -b feature && git config --local branch.feature.remote origin \
         && git worktree add -q wt-probe -b side && git -C wt-probe commit -q --allow-empty \
         -m side && git merge -q side && git worktree list | wc -l",
    )
    .await?;
    assert_eq!(
        work.exit_code,
        Some(0),
        "branch, worktree and merge must work: {}",
        work.stderr
    );
    assert_eq!(work.stdout.trim(), "2");
    let hook = sh("echo '#!/bin/sh' > .git/hooks/pre-commit").await?;
    assert_ne!(hook.exit_code, Some(0), "`.git/hooks` must be read-only");
    let tamper = sh("echo x >> \"$GIT_CONFIG_GLOBAL\"").await?;
    assert_ne!(
        tamper.exit_code,
        Some(0),
        "generated files must be read-only"
    );
    Ok(())
}

/// An agent can write the workspace's `.git`. A forged `gitdir:` + `commondir` that names a
/// directory outside the workspace (here a stand-in for `~/Library/LaunchAgents`) must not
/// become a write grant, neither from the git extension nor through the `$GIT_DIR` ceiling.
#[test]
fn forged_git_pointer_gets_no_grant() -> Result<()> {
    let fx = fixture()?;
    let root = fx
        .workspace
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_default();
    let launch_agents = root.join("Library/LaunchAgents");
    std::fs::create_dir_all(&launch_agents)?;
    let real_repo = root.join("project");
    std::fs::create_dir_all(real_repo.join(".git/hooks"))?;

    // The agent replaces the workspace's `.git` with a pointer to a fake git dir.
    std::fs::remove_dir_all(fx.workspace.join(".git"))?;
    std::fs::create_dir_all(fx.workspace.join("fake"))?;
    std::fs::write(fx.workspace.join(".git"), "gitdir: fake\n")?;
    std::fs::write(
        fx.workspace.join("fake/commondir"),
        format!("{}\n", launch_agents.display()),
    )?;

    let not_launch_agents =
        |paths: &[PathBuf]| !paths.iter().any(|p| p.starts_with(&launch_agents));
    for trusted in [None, bs_security::trusted_git_common_dir(&real_repo)] {
        let mut ctx = context(&fx, "Bot");
        ctx.trusted_git_common_dir = trusted.clone();
        let kernel = SecurityKernel::with_builtin_extensions(host(&fx));
        let plan = kernel.plan_session(&ctx, base(&fx), &|id| id == GIT_EXTENSION_ID)?;
        assert!(
            not_launch_agents(&plan.writable),
            "trusted {trusted:?}: forged pointer granted {:?}",
            plan.writable
        );
        assert!(
            plan.active_extensions.is_empty(),
            "the git extension fails on a hostile workspace"
        );
        assert!(plan
            .skipped_extensions
            .iter()
            .any(|s| s.id == GIT_EXTENSION_ID && s.reason.contains("not the project")));

        // A package extension that asks for write under `$GIT_DIR` gets no ceiling either.
        let ext = Scripted::new(
            "pkg.gitdir",
            Ceiling {
                fs_write: vec![PathScope::GitCommonDir],
                ..Ceiling::default()
            },
            Contribution {
                fs: vec![FsRule::write(launch_agents.clone())],
                ..Contribution::default()
            },
        );
        let kernel = SecurityKernel::new(host(&fx));
        kernel.register(ext);
        let result = kernel.plan_session(&ctx, base(&fx), &|_| true);
        assert!(
            matches!(result, Err(SecurityError::ExtensionViolation { .. })),
            "trusted {trusted:?}: $GIT_DIR ceiling followed the forged pointer"
        );
    }

    // The same workspace pointing at the trusted repository is accepted.
    std::fs::write(
        fx.workspace.join("fake/commondir"),
        format!("{}\n", real_repo.join(".git").display()),
    )?;
    let mut ctx = context(&fx, "Bot");
    ctx.trusted_git_common_dir = bs_security::trusted_git_common_dir(&real_repo);
    let kernel = SecurityKernel::with_builtin_extensions(host(&fx));
    let plan = kernel.plan_session(&ctx, base(&fx), &|id| id == GIT_EXTENSION_ID)?;
    assert!(plan.writable.contains(&real_repo.join(".git")));
    assert!(plan.write_denied.contains(&real_repo.join(".git/hooks")));
    Ok(())
}

/// A symbolic link in place of the project's `.git` is not trusted.
#[test]
fn trusted_git_common_dir_needs_a_real_directory() -> Result<()> {
    let tmp = TempDir::new()?;
    let root = std::fs::canonicalize(tmp.path())?;
    let elsewhere = root.join("elsewhere");
    std::fs::create_dir_all(&elsewhere)?;
    let repo = root.join("repo");
    std::fs::create_dir_all(&repo)?;
    std::os::unix::fs::symlink(&elsewhere, repo.join(".git"))?;
    assert_eq!(bs_security::trusted_git_common_dir(&repo), None);
    std::fs::remove_file(repo.join(".git"))?;
    std::fs::write(repo.join(".git"), "gitdir: /elsewhere\n")?;
    assert_eq!(bs_security::trusted_git_common_dir(&repo), None);
    std::fs::remove_file(repo.join(".git"))?;
    std::fs::create_dir(repo.join(".git"))?;
    assert_eq!(
        bs_security::trusted_git_common_dir(&repo),
        Some(repo.join(".git"))
    );
    Ok(())
}

/// A task session runs in a linked worktree: objects, refs and config live in the main
/// repository's `.git`, outside the workspace. The git extension must open exactly that.
#[cfg(target_os = "macos")]
#[tokio::test]
async fn session_in_a_linked_worktree_can_commit() -> Result<()> {
    use bs_sandbox::{
        is_nested_seatbelt_eperm, KernelSandboxRunner, NoopScrubber, SandboxRunner, SandboxSpec,
        TextScrubber,
    };
    use bs_security::SystemExtensionHost;

    let system_host = Arc::new(SystemExtensionHost::new(vec![
        PathBuf::from("/usr/bin"),
        PathBuf::from("/bin"),
    ]));
    if system_host.developer_dir().is_none() {
        eprintln!("skipping: no developer toolchain is installed");
        return Ok(());
    }
    let mut fx = fixture()?;
    let main_repo = fx.workspace.clone();
    std::fs::remove_dir_all(main_repo.join(".git"))?;
    let worktree = main_repo.with_file_name("task-worktree");
    let host_git = |args: &[&str]| -> Result<()> {
        let status = std::process::Command::new("git")
            .args([
                "-c",
                "user.name=Host",
                "-c",
                "user.email=host@example.invalid",
            ])
            .args(args)
            .current_dir(&main_repo)
            .status()?;
        anyhow::ensure!(status.success(), "host git {args:?} failed");
        Ok(())
    };
    host_git(&["init", "-q"])?;
    host_git(&["commit", "-q", "--allow-empty", "-m", "root"])?;
    let worktree_arg = worktree.to_string_lossy().into_owned();
    host_git(&["worktree", "add", "-q", &worktree_arg, "-b", "task"])?;
    fx.workspace = worktree.clone();

    let kernel = SecurityKernel::with_builtin_extensions(system_host);
    let mut ctx = context(&fx, "Task Bot");
    ctx.trusted_git_common_dir = bs_security::trusted_git_common_dir(&main_repo);
    let mut grants = base(&fx);
    grants
        .env
        .insert("HOME".to_owned(), fx.home.to_string_lossy().into_owned());
    let plan = kernel.plan_session(&ctx, grants, &|_| true)?;
    assert!(
        plan.writable.contains(&main_repo.join(".git")),
        "the main repository's git directory must be writable: {:?}",
        plan.writable
    );
    assert!(plan.write_denied.contains(&main_repo.join(".git/hooks")));

    let mut spec = SandboxSpec::new(&worktree);
    spec.writable_paths.push(worktree.clone());
    plan.apply_to_spec(&mut spec);
    let runner = KernelSandboxRunner::macos_seatbelt()?;
    let scrubber: Arc<dyn TextScrubber> = Arc::new(NoopScrubber);
    let sh = |script: String| {
        let (runner, spec, scrubber) = (runner.clone(), spec.clone(), Arc::clone(&scrubber));
        async move {
            runner
                .run_captured(
                    &spec,
                    Path::new("/bin/sh"),
                    &["-c".to_owned(), script],
                    scrubber,
                )
                .await
        }
    };
    let probe = sh("echo ok".to_owned()).await?;
    if is_nested_seatbelt_eperm(&probe) {
        eprintln!("skipping: running inside an outer Seatbelt sandbox");
        return Ok(());
    }
    let commit =
        sh("git commit -q --allow-empty -m task && git log -1 --format=%an".to_owned()).await?;
    assert_eq!(
        commit.exit_code,
        Some(0),
        "commit in a worktree: {}",
        commit.stderr
    );
    assert_eq!(commit.stdout.trim(), "Task Bot");
    let hook = sh(format!(
        "echo x > '{}/.git/hooks/pre-commit'",
        main_repo.display()
    ))
    .await?;
    assert_ne!(
        hook.exit_code,
        Some(0),
        "the main repository's hooks stay read-only"
    );
    let source = sh(format!("echo x > '{}/file.txt'", main_repo.display())).await?;
    assert_ne!(
        source.exit_code,
        Some(0),
        "the main repository's working files stay out of reach"
    );
    Ok(())
}
