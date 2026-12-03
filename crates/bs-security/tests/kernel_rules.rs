//! Behaviour tests for the kernel's fixed rules, the contract helpers, the production host and
//! the ssh extension's plan (review-3 OPS-TESTS-B). Filesystem work stays inside `tempfile`
//! directories; nothing is run.

use std::collections::BTreeMap;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::Result;
use bs_proto::{BotId, SessionId, SessionKind};
use bs_security::{
    host_matches, host_pattern_within, session_git_common_dir, AccessRequest, Applicability,
    BaseGrants, BrokerSpec, Ceiling, Contribution, Decision, ExtensionError, ExtensionHost,
    ExtensionManifest, FsRule, GatewayEndpoint, GeneratedFile, HttpRoute, NetworkMode, PathScope,
    SandboxExtension, SecretOwner, SecretRef, SecurityError, SecurityKernel, SessionPlan,
    SessionSecurityContext, SshExtension, SystemExtensionHost, GIT_EXTENSION_ID,
    SECRET_KIND_SSH_KEY, SSH_EXTENSION_ID,
};
use tempfile::TempDir;

/// A host whose binaries, developer directory, environment and SSH keys the test chooses.
#[derive(Default)]
struct FakeHost {
    binaries: BTreeMap<String, PathBuf>,
    developer_dir: Option<PathBuf>,
    env: BTreeMap<String, String>,
    ssh_keys: Vec<SecretRef>,
}

impl ExtensionHost for FakeHost {
    fn find_host_binary(&self, name: &str) -> Option<PathBuf> {
        self.binaries.get(name).cloned()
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
    fn resolve_path(&self, path: &Path) -> PathBuf {
        std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
    }
    fn host_env(&self, name: &str) -> Option<String> {
        self.env.get(name).cloned()
    }
    fn git_common_dir(&self, workspace: &Path) -> Option<PathBuf> {
        SystemExtensionHost::default().git_common_dir(workspace)
    }
    fn secret_refs(&self, kind: &str, _ctx: &SessionSecurityContext) -> Vec<SecretRef> {
        if kind == SECRET_KIND_SSH_KEY {
            self.ssh_keys.clone()
        } else {
            Vec::new()
        }
    }
}

struct Fixture {
    _tmp: TempDir,
    root: PathBuf,
    workspace: PathBuf,
    session_tmp: PathBuf,
    sockets: PathBuf,
    home: PathBuf,
}

fn fixture() -> Result<Fixture> {
    let tmp = TempDir::new()?;
    let root = std::fs::canonicalize(tmp.path())?;
    let workspace = root.join("ws");
    let session_tmp = root.join("tmp");
    let sockets = root.join("s");
    let home = root.join("home");
    for dir in [&workspace, &session_tmp, &sockets, &home.join(".ssh")] {
        std::fs::create_dir_all(dir)?;
    }
    Ok(Fixture {
        _tmp: tmp,
        root,
        workspace,
        session_tmp,
        sockets,
        home,
    })
}

fn context(fx: &Fixture) -> SessionSecurityContext {
    SessionSecurityContext {
        session_id: SessionId::new("sess_rules"),
        session_kind: SessionKind::Chat,
        bot_id: Some(BotId::new("bot_main")),
        bot_name: Some("Main".to_owned()),
        project_id: None,
        workspace_root: fx.workspace.clone(),
        trusted_git_common_dir: None,
        session_dir: SecurityKernel::session_dir(&fx.sockets),
        session_tmp: fx.session_tmp.clone(),
        socket_dir: fx.sockets.clone(),
        network: NetworkMode::Open,
        gateway: None,
        enabled_extensions: Default::default(),
        extension_grants: Default::default(),
    }
}

fn base(fx: &Fixture) -> BaseGrants {
    let mut env = BTreeMap::new();
    env.insert("PATH".to_owned(), "/usr/bin:/bin".to_owned());
    BaseGrants {
        writable: vec![fx.session_tmp.clone()],
        denied: vec![fx.home.join(".ssh")],
        env,
        session_tmp: fx.session_tmp.clone(),
        ..BaseGrants::default()
    }
}

fn endpoint(fx: &Fixture) -> GatewayEndpoint {
    GatewayEndpoint {
        socket: fx.sockets.join("gw.sock"),
        port: 45999,
        token: "tok".to_owned(),
    }
}

/// An extension whose ceiling, contribution and decision the test chooses.
struct Scripted {
    manifest: ExtensionManifest,
    contribution: Result<Contribution, String>,
    applies: bool,
    decision: Decision,
}

impl Scripted {
    fn new(id: &str, ceiling: Ceiling, contribution: Contribution) -> Self {
        Self {
            manifest: ExtensionManifest {
                id: id.to_owned(),
                version: "0.0.1".to_owned(),
                description: "test".to_owned(),
                uses: Vec::new(),
                ceiling,
                default_enabled: true,
            },
            contribution: Ok(contribution),
            applies: true,
            decision: Decision::NotMine,
        }
    }
}

impl SandboxExtension for Scripted {
    fn manifest(&self) -> &ExtensionManifest {
        &self.manifest
    }
    fn detect(&self, _: &SessionSecurityContext, _: &dyn ExtensionHost) -> Applicability {
        if self.applies {
            Applicability::Applies
        } else {
            Applicability::NotApplicable("nothing to do here".to_owned())
        }
    }
    fn prepare(
        &self,
        _: &SessionSecurityContext,
        _: &dyn ExtensionHost,
    ) -> Result<Contribution, ExtensionError> {
        self.contribution
            .clone()
            .map_err(ExtensionError::Unavailable)
    }
    fn decide(&self, _: &AccessRequest) -> Decision {
        self.decision.clone()
    }
}

/// Plans a session with only `extensions` registered, all enabled.
fn plan_with(
    fx: &Fixture,
    ctx: &SessionSecurityContext,
    host: FakeHost,
    extensions: Vec<Scripted>,
) -> Result<SessionPlan, SecurityError> {
    let kernel = SecurityKernel::new(Arc::new(host));
    for extension in extensions {
        kernel.register(Arc::new(extension));
    }
    kernel.plan_session(ctx, base(fx), &|_| true)
}

/// The reason of the `ExtensionViolation` that one scripted extension causes.
fn violation(fx: &Fixture, ceiling: Ceiling, contribution: Contribution) -> Result<String> {
    let ext = Scripted::new("test.ext", ceiling, contribution);
    match plan_with(fx, &context(fx), FakeHost::default(), vec![ext]) {
        Err(SecurityError::ExtensionViolation { extension, reason }) => {
            assert_eq!(extension, "test.ext");
            Ok(reason)
        }
        Err(other) => anyhow::bail!("unexpected error: {other}"),
        Ok(_) => anyhow::bail!("the kernel accepted a contribution it must refuse"),
    }
}

#[test]
fn host_patterns_match_whole_labels_only() {
    assert!(host_matches("*.example.com", "a.example.com"));
    assert!(host_matches("*.example.com", "a.b.example.com"));
    assert!(!host_matches("*.example.com", "example.com"));
    assert!(!host_matches("*.example.com", "badexample.com"));
    assert!(host_matches("API.Example.com.", "api.example.COM"));
    assert!(host_matches("*", "anything.invalid"));
    assert!(!host_matches("*", ""));
    assert!(!host_matches("", "example.com"));

    // A ceiling pattern contains a narrower pattern, never a wider one.
    assert!(host_pattern_within("*", "*.example.com"));
    assert!(host_pattern_within("*.example.com", "*.a.example.com"));
    assert!(host_pattern_within("*.example.com", "api.example.com"));
    assert!(host_pattern_within("API.example.com", "api.EXAMPLE.com"));
    assert!(!host_pattern_within("*.example.com", "*.badexample.com"));
    assert!(!host_pattern_within("*.example.com", "example.com"));
    assert!(!host_pattern_within("*.example.com", "*"));
    assert!(!host_pattern_within("api.example.com", "*.example.com"));
    assert!(!host_pattern_within("api.example.com", "*"));
}

#[test]
fn gateway_urls_carry_the_session_token_and_network_modes_round_trip() -> Result<()> {
    let fx = fixture()?;
    let gw = endpoint(&fx);
    assert_eq!(
        gw.https_base_url("github.com"),
        "http://127.0.0.1:45999/tok/https/github.com/"
    );
    assert_eq!(gw.proxy_url(), "http://bot-swarm:tok@127.0.0.1:45999");
    use base64::Engine as _;
    let encoded = gw
        .proxy_authorization()
        .strip_prefix("Basic ")
        .map(str::to_owned)
        .unwrap_or_default();
    let decoded = base64::engine::general_purpose::STANDARD.decode(encoded)?;
    assert_eq!(decoded, b"bot-swarm:tok");

    for mode in [NetworkMode::Open, NetworkMode::Proxy] {
        assert_eq!(NetworkMode::parse(mode.as_str()), Some(mode));
    }
    assert_eq!(NetworkMode::parse("closed"), None);
    assert_eq!(NetworkMode::parse("PROXY"), None);
    Ok(())
}

#[test]
fn system_host_finds_executables_in_search_order() -> Result<()> {
    let fx = fixture()?;
    let first = fx.root.join("bin1");
    let second = fx.root.join("bin2");
    for dir in [&first, &second] {
        std::fs::create_dir_all(dir)?;
    }
    // In the first folder: a plain file and a folder, neither of which can run.
    std::fs::write(first.join("tool"), "not executable")?;
    std::fs::set_permissions(first.join("tool"), std::fs::Permissions::from_mode(0o644))?;
    std::fs::create_dir_all(first.join("other"))?;
    std::fs::write(second.join("tool"), "#!/bin/sh\n")?;
    std::fs::set_permissions(second.join("tool"), std::fs::Permissions::from_mode(0o755))?;
    std::fs::write(second.join("other"), "#!/bin/sh\n")?;
    std::fs::set_permissions(second.join("other"), std::fs::Permissions::from_mode(0o755))?;

    let host = SystemExtensionHost::new(vec![first.clone(), second.clone()]);
    assert_eq!(host.find_host_binary("tool"), Some(second.join("tool")));
    assert_eq!(host.find_host_binary("other"), Some(second.join("other")));
    assert_eq!(host.find_host_binary("missing"), None);

    std::fs::set_permissions(first.join("tool"), std::fs::Permissions::from_mode(0o755))?;
    assert_eq!(host.find_host_binary("tool"), Some(first.join("tool")));
    Ok(())
}

/// The workspace's `.git` decides a grant outside the workspace only when it names the
/// repository Core trusts.
#[test]
fn session_git_common_dir_trusts_only_the_workspace_or_the_project_repository() -> Result<()> {
    let fx = fixture()?;
    let host = SystemExtensionHost::default();
    let mut ctx = context(&fx);

    // Not a repository.
    assert_eq!(session_git_common_dir(&ctx, &host), Ok(None));

    // A plain repository: its `.git` lies inside the workspace.
    std::fs::create_dir_all(fx.workspace.join(".git"))?;
    assert_eq!(
        session_git_common_dir(&ctx, &host),
        Ok(Some(fx.workspace.join(".git")))
    );

    // A linked worktree pointing at a repository outside the workspace.
    let main_git = fx.root.join("project").join(".git");
    let link = main_git.join("worktrees").join("task");
    std::fs::create_dir_all(&link)?;
    std::fs::write(link.join("commondir"), "../..\n")?;
    std::fs::remove_dir_all(fx.workspace.join(".git"))?;
    std::fs::write(
        fx.workspace.join(".git"),
        format!("gitdir: {}\n", link.display()),
    )?;
    assert_eq!(host.git_common_dir(&fx.workspace), Some(main_git.clone()));
    let refused = session_git_common_dir(&ctx, &host);
    assert!(
        matches!(&refused, Err(reason) if reason.contains("not the project's repository")),
        "{refused:?}"
    );
    ctx.trusted_git_common_dir = bs_security::trusted_git_common_dir(&fx.root.join("project"));
    assert_eq!(session_git_common_dir(&ctx, &host), Ok(Some(main_git)));

    // A `gitdir:` file without a `commondir` is no repository.
    std::fs::remove_file(link.join("commondir"))?;
    assert_eq!(host.git_common_dir(&fx.workspace), None);
    Ok(())
}

#[test]
fn contributions_must_name_plain_absolute_paths_inside_the_ceiling() -> Result<()> {
    let fx = fixture()?;
    let workspace_read = Ceiling {
        fs_read: vec![PathScope::Workspace],
        ..Ceiling::default()
    };
    let read = |path: PathBuf| Contribution {
        fs: vec![FsRule::read(path)],
        ..Contribution::default()
    };

    let reason = violation(&fx, workspace_read.clone(), read(PathBuf::from("ws/sub")))?;
    assert!(reason.contains("not absolute"), "{reason}");

    // `..` through a folder that does not exist still resolves outside the workspace.
    let escape = fx
        .workspace
        .join("missing")
        .join("..")
        .join("..")
        .join("home");
    let reason = violation(&fx, workspace_read.clone(), read(escape))?;
    assert!(reason.contains("outside its ceiling"), "{reason}");

    // A symbolic link inside the workspace that points outside it.
    std::os::unix::fs::symlink(&fx.home, fx.workspace.join("link"))?;
    let reason = violation(&fx, workspace_read.clone(), read(fx.workspace.join("link")))?;
    assert!(reason.contains("outside its ceiling"), "{reason}");

    // Write needs the write ceiling, not the read one.
    let reason = violation(
        &fx,
        workspace_read,
        Contribution {
            fs: vec![FsRule::write(fx.workspace.join("out"))],
            ..Contribution::default()
        },
    )?;
    assert!(reason.contains("outside its ceiling"), "{reason}");

    // A PATH entry needs its own ceiling.
    let reason = violation(
        &fx,
        Ceiling {
            fs_read: vec![PathScope::Workspace],
            ..Ceiling::default()
        },
        Contribution {
            path_prepend: vec![fx.workspace.join("bin")],
            ..Contribution::default()
        },
    )?;
    assert!(reason.contains("PATH entry"), "{reason}");

    // A generated file name is one plain name.
    for name in ["", ".hidden", "../escape", "a/b", "sp ace"] {
        let reason = violation(
            &fx,
            Ceiling::default(),
            Contribution {
                files: vec![GeneratedFile {
                    name: name.to_owned(),
                    contents: "x".to_owned(),
                    executable: false,
                }],
                ..Contribution::default()
            },
        )?;
        assert!(
            reason.contains("not a plain file name"),
            "{name:?}: {reason}"
        );
    }
    Ok(())
}

#[test]
fn ceiling_scopes_resolve_per_session_and_per_extension() -> Result<()> {
    let fx = fixture()?;
    let ctx = context(&fx);

    // `ExtensionDir` is the extension's own folder, not another extension's.
    let own = Ceiling {
        fs_read: vec![PathScope::ExtensionDir],
        ..Ceiling::default()
    };
    let plan = plan_with(
        &fx,
        &ctx,
        FakeHost::default(),
        vec![Scripted::new(
            "test.ext",
            own.clone(),
            Contribution {
                fs: vec![FsRule::read(ctx.extension_dir("test.ext"))],
                ..Contribution::default()
            },
        )],
    )?;
    assert!(plan.readable.contains(&ctx.extension_dir("test.ext")));
    let reason = violation(
        &fx,
        own,
        Contribution {
            fs: vec![FsRule::read(ctx.extension_dir(GIT_EXTENSION_ID))],
            ..Contribution::default()
        },
    )?;
    assert!(reason.contains("outside its ceiling"), "{reason}");

    // `HostBinaryDir` is the real folder of the binary, after its symbolic link.
    let real_dir = fx.root.join("App.app").join("bin");
    std::fs::create_dir_all(&real_dir)?;
    std::fs::write(real_dir.join("tool"), "#!/bin/sh\n")?;
    let link_dir = fx.root.join("usr-local-bin");
    std::fs::create_dir_all(&link_dir)?;
    std::os::unix::fs::symlink(real_dir.join("tool"), link_dir.join("tool"))?;
    let host = || FakeHost {
        binaries: BTreeMap::from([("tool".to_owned(), link_dir.join("tool"))]),
        ..FakeHost::default()
    };
    let binary_ceiling = Ceiling {
        fs_read: vec![PathScope::HostBinaryDir("tool".to_owned())],
        ..Ceiling::default()
    };
    let read = |path: &Path| Contribution {
        fs: vec![FsRule::read(path)],
        ..Contribution::default()
    };
    let plan = plan_with(
        &fx,
        &ctx,
        host(),
        vec![Scripted::new(
            "test.ext",
            binary_ceiling.clone(),
            read(&real_dir),
        )],
    )?;
    assert!(plan.readable.contains(&real_dir));
    let result = plan_with(
        &fx,
        &ctx,
        host(),
        vec![Scripted::new("test.ext", binary_ceiling, read(&link_dir))],
    );
    assert!(
        matches!(result, Err(SecurityError::ExtensionViolation { .. })),
        "the folder of the link is not the binary's folder"
    );

    // A scope that does not resolve (no developer toolchain) allows nothing.
    let developer = fx.root.join("Developer");
    std::fs::create_dir_all(&developer)?;
    let reason = violation(
        &fx,
        Ceiling {
            fs_read: vec![PathScope::DeveloperDir],
            ..Ceiling::default()
        },
        read(&developer),
    )?;
    assert!(reason.contains("outside its ceiling"), "{reason}");
    Ok(())
}

/// Taking access away is always allowed, even where the ceiling grants nothing, and the
/// deny list still wins over a grant inside the ceiling.
#[test]
fn deny_and_write_deny_need_no_ceiling_and_the_deny_list_wins() -> Result<()> {
    let fx = fixture()?;
    let ctx = context(&fx);
    let hooks = fx.workspace.join(".git").join("hooks");
    let secret = fx.workspace.join("secret.env");
    let plan = plan_with(
        &fx,
        &ctx,
        FakeHost::default(),
        vec![Scripted::new(
            "test.ext",
            Ceiling::default(),
            Contribution {
                fs: vec![
                    FsRule::deny_write(hooks.clone()),
                    FsRule {
                        access: bs_security::FsAccess::Deny,
                        path: secret.clone(),
                    },
                ],
                ..Contribution::default()
            },
        )],
    )?;
    assert!(plan.write_denied.contains(&hooks));
    assert!(plan.denied.contains(&secret));
    assert!(plan
        .provenance
        .iter()
        .any(|p| p.source == "test.ext" && p.rule.starts_with("read-only")));

    // A write around a denied path is refused, even when the ceiling allows the folder.
    let reason = violation(
        &fx,
        Ceiling {
            fs_write: vec![PathScope::Absolute(fx.root.clone())],
            ..Ceiling::default()
        },
        Contribution {
            fs: vec![FsRule::write(fx.home.clone())],
            ..Contribution::default()
        },
    )?;
    assert!(reason.contains("denied path"), "{reason}");
    Ok(())
}

#[test]
fn brokers_and_secrets_stay_inside_the_ceiling_and_the_session() -> Result<()> {
    let fx = fixture()?;
    let agent = |socket: PathBuf, key: &str| Contribution {
        brokers: vec![BrokerSpec::SshAgent {
            socket,
            keys: vec![SecretRef::new(key, "a key")],
        }],
        ..Contribution::default()
    };

    let reason = violation(
        &fx,
        Ceiling::default(),
        agent(fx.sockets.join("ssh.sock"), "k"),
    )?;
    assert!(reason.contains("broker `ssh_agent`"), "{reason}");

    let ceiling = Ceiling {
        brokers: vec!["ssh_agent".to_owned()],
        secrets: vec![SECRET_KIND_SSH_KEY.to_owned()],
        ..Ceiling::default()
    };
    let reason = violation(
        &fx,
        ceiling.clone(),
        agent(fx.session_tmp.join("ssh.sock"), "k"),
    )?;
    assert!(
        reason.contains("outside the session's socket directory"),
        "{reason}"
    );

    // The key must be one the host offers this session.
    let reason = violation(
        &fx,
        ceiling.clone(),
        agent(fx.sockets.join("ssh.sock"), "other.bot.key"),
    )?;
    assert!(reason.contains("is not offered"), "{reason}");

    let host = FakeHost {
        ssh_keys: vec![SecretRef::new("bot.key", "Bot key")],
        ..FakeHost::default()
    };
    let plan = plan_with(
        &fx,
        &context(&fx),
        host,
        vec![Scripted::new(
            "test.ext",
            ceiling,
            agent(fx.sockets.join("ssh.sock"), "bot.key"),
        )],
    )?;
    assert_eq!(plan.brokers.len(), 1);
    Ok(())
}

#[test]
fn shared_settings_conflict_and_identical_routes_merge() -> Result<()> {
    let fx = fixture()?;
    let ctx = SessionSecurityContext {
        gateway: Some(endpoint(&fx)),
        ..context(&fx)
    };
    let routes = |route: HttpRoute| Contribution {
        http_routes: vec![route],
        ..Contribution::default()
    };
    let ceiling = Ceiling {
        http_hosts: vec!["api.example.com".to_owned()],
        brokers: vec!["http_injector".to_owned()],
        env: vec!["PATH".to_owned()],
        ..Ceiling::default()
    };

    // The same route from two extensions is served once.
    let plan = plan_with(
        &fx,
        &ctx,
        FakeHost::default(),
        vec![
            Scripted::new(
                "test.a",
                ceiling.clone(),
                routes(HttpRoute::passthrough("api.example.com")),
            ),
            Scripted::new(
                "test.b",
                ceiling.clone(),
                routes(HttpRoute::passthrough("api.example.com")),
            ),
        ],
    )?;
    let Some(BrokerSpec::HttpGateway { routes: served, .. }) = plan.brokers.first() else {
        anyhow::bail!("expected the gateway, got {:?}", plan.brokers);
    };
    assert_eq!(served.len(), 1);

    // Two extensions that route the same host differently conflict.
    let mut limited = HttpRoute::passthrough("api.example.com");
    limited.methods = vec!["GET".to_owned()];
    match plan_with(
        &fx,
        &ctx,
        FakeHost::default(),
        vec![
            Scripted::new(
                "test.a",
                ceiling.clone(),
                routes(HttpRoute::passthrough("api.example.com")),
            ),
            Scripted::new("test.b", ceiling.clone(), routes(limited)),
        ],
    ) {
        Err(SecurityError::Conflict {
            first,
            second,
            what,
        }) => {
            assert_eq!((first.as_str(), second.as_str()), ("test.a", "test.b"));
            assert!(what.contains("api.example.com"), "{what}");
        }
        other => anyhow::bail!("expected a conflict, got {:?}", other.map(|p| p.brokers)),
    }

    // An extension cannot replace a variable that the runtime set, even inside its ceiling.
    let mut env = BTreeMap::new();
    env.insert("PATH".to_owned(), "/evil".to_owned());
    match plan_with(
        &fx,
        &ctx,
        FakeHost::default(),
        vec![Scripted::new(
            "test.a",
            ceiling,
            Contribution {
                env,
                ..Contribution::default()
            },
        )],
    ) {
        Err(SecurityError::Conflict { first, what, .. }) => {
            assert_eq!((first.as_str(), what.as_str()), ("base", "PATH"));
        }
        other => anyhow::bail!("expected a conflict, got {:?}", other.map(|p| p.env)),
    }
    Ok(())
}

/// The gateway serves the hosts of the Bot's own secrets, unless an extension routes them.
#[test]
fn secret_hosts_get_a_plain_route_unless_an_extension_routes_them() -> Result<()> {
    let fx = fixture()?;
    let ctx = SessionSecurityContext {
        gateway: Some(endpoint(&fx)),
        ..context(&fx)
    };
    let kernel = SecurityKernel::new(Arc::new(FakeHost::default()));
    let mut limited = HttpRoute::passthrough("*.example.com");
    limited.methods = vec!["GET".to_owned()];
    kernel.register(Arc::new(Scripted::new(
        "test.ext",
        Ceiling {
            http_hosts: vec!["*.example.com".to_owned()],
            ..Ceiling::default()
        },
        Contribution {
            http_routes: vec![limited.clone()],
            ..Contribution::default()
        },
    )));
    let grants = BaseGrants {
        secret_hosts: vec!["api.example.com".to_owned(), "api.stripe.com".to_owned()],
        ..base(&fx)
    };

    let plan = kernel.plan_session(&ctx, grants.clone(), &|_| true)?;
    let Some(BrokerSpec::HttpGateway { routes, .. }) = plan.brokers.first() else {
        anyhow::bail!("expected the gateway, got {:?}", plan.brokers);
    };
    assert_eq!(
        routes,
        &vec![limited, HttpRoute::passthrough("api.stripe.com")]
    );
    assert!(plan.unix_socket_connect.contains(&endpoint(&fx).socket));

    // Open mode with no route at all starts no gateway.
    let plan = kernel.plan_session(&ctx, base(&fx), &|_| false)?;
    assert!(plan.brokers.is_empty());
    assert!(!plan.unix_socket_connect.contains(&endpoint(&fx).socket));
    Ok(())
}

/// Generated files are private to the daemon user: a folder of mode 0700, files of mode 0600
/// (0700 for a wrapper script), whatever the umask.
#[test]
fn generated_files_are_private_and_rewritten_each_session() -> Result<()> {
    let fx = fixture()?;
    let ctx = context(&fx);
    let files = |contents: &str| Contribution {
        files: vec![
            GeneratedFile {
                name: "config".to_owned(),
                contents: contents.to_owned(),
                executable: false,
            },
            GeneratedFile {
                name: "wrapper".to_owned(),
                contents: "#!/bin/sh\n".to_owned(),
                executable: true,
            },
        ],
        ..Contribution::default()
    };
    plan_with(
        &fx,
        &ctx,
        FakeHost::default(),
        vec![Scripted::new("test.ext", Ceiling::default(), files("one"))],
    )?;
    let dir = ctx.extension_dir("test.ext");
    let mode = |path: &Path| -> Result<u32> {
        Ok(std::fs::symlink_metadata(path)?.permissions().mode() & 0o777)
    };
    assert_eq!(mode(&ctx.session_dir)?, 0o700);
    assert_eq!(mode(&dir)?, 0o700);
    assert_eq!(mode(&dir.join("config"))?, 0o600);
    assert_eq!(mode(&dir.join("wrapper"))?, 0o700);

    // A file the agent could not write, but that the user loosened, is replaced.
    std::fs::set_permissions(dir.join("config"), std::fs::Permissions::from_mode(0o666))?;
    plan_with(
        &fx,
        &ctx,
        FakeHost::default(),
        vec![Scripted::new("test.ext", Ceiling::default(), files("two"))],
    )?;
    assert_eq!(std::fs::read_to_string(dir.join("config"))?, "two");
    assert_eq!(mode(&dir.join("config"))?, 0o600);

    // A file where the session directory should be stops the session.
    let other = fixture()?;
    std::fs::write(SecurityKernel::session_dir(&other.sockets), "planted")?;
    let result = plan_with(&other, &context(&other), FakeHost::default(), Vec::new());
    assert!(matches!(result, Err(SecurityError::Io { .. })));
    Ok(())
}

#[test]
fn skipped_extensions_say_why_and_decisions_go_to_the_first_owner() -> Result<()> {
    let fx = fixture()?;
    let ctx = context(&fx);
    let kernel = SecurityKernel::new(Arc::new(FakeHost::default()));

    let mut idle = Scripted::new("test.idle", Ceiling::default(), Contribution::default());
    idle.applies = false;
    let mut broken = Scripted::new("test.broken", Ceiling::default(), Contribution::default());
    broken.contribution = Err("the tool is too old".to_owned());
    let mut first = Scripted::new("test.first", Ceiling::default(), Contribution::default());
    first.decision = Decision::AskUser {
        prompt: "first".to_owned(),
    };
    let mut second = Scripted::new("test.second", Ceiling::default(), Contribution::default());
    second.decision = Decision::Allow;
    for extension in [idle, broken, first, second] {
        kernel.register(Arc::new(extension));
    }

    let plan = kernel.plan_session(&ctx, base(&fx), &|id| id != "test.second")?;
    let reasons: BTreeMap<&str, &str> = plan
        .skipped_extensions
        .iter()
        .map(|s| (s.id.as_str(), s.reason.as_str()))
        .collect();
    assert_eq!(reasons.get("test.idle"), Some(&"nothing to do here"));
    assert_eq!(reasons.get("test.broken"), Some(&"the tool is too old"));
    assert_eq!(reasons.get("test.second"), Some(&"not enabled"));
    assert_eq!(plan.active_extensions, vec!["test.first".to_owned()]);

    let request = AccessRequest::NetworkHost {
        host: "example.com".to_owned(),
        port: None,
    };
    assert_eq!(
        kernel.decide(&request),
        Decision::AskUser {
            prompt: "first".to_owned()
        }
    );

    // Registering the same identifier again replaces the extension in place.
    let mut replaced = Scripted::new("test.first", Ceiling::default(), Contribution::default());
    replaced.decision = Decision::Deny {
        reason: "no".to_owned(),
    };
    kernel.register(Arc::new(replaced));
    assert_eq!(
        kernel.extension_ids(),
        vec!["test.idle", "test.broken", "test.first", "test.second"]
    );
    assert_eq!(
        kernel.decide(&request),
        Decision::Deny {
            reason: "no".to_owned()
        }
    );
    assert!(kernel.unregister("test.first"));
    assert!(!kernel.unregister("test.first"));
    assert_eq!(kernel.decide(&request), Decision::Allow);
    Ok(())
}

/// In proxy mode the kernel replaces the inherited proxy settings: no `ALL_PROXY` can send the
/// agent around the gateway.
#[test]
fn proxy_mode_replaces_inherited_proxy_settings() -> Result<()> {
    let fx = fixture()?;
    let host = FakeHost {
        env: BTreeMap::from([
            ("ALL_PROXY".to_owned(), "socks5://evil:1080".to_owned()),
            ("HTTPS_PROXY".to_owned(), "http://corp:3128".to_owned()),
            ("NO_PROXY".to_owned(), "*".to_owned()),
            ("LANG".to_owned(), "en_US.UTF-8".to_owned()),
        ]),
        ..FakeHost::default()
    };
    let ctx = SessionSecurityContext {
        network: NetworkMode::Proxy,
        gateway: Some(endpoint(&fx)),
        ..context(&fx)
    };
    let plan = SecurityKernel::new(Arc::new(host)).plan_session(&ctx, base(&fx), &|_| true)?;
    assert!(!plan.env.contains_key("ALL_PROXY"));
    assert_eq!(
        plan.env.get("HTTPS_PROXY").map(String::as_str),
        Some("http://bot-swarm:tok@127.0.0.1:45999")
    );
    assert_eq!(
        plan.env.get("NO_PROXY").map(String::as_str),
        Some("127.0.0.1")
    );
    assert_eq!(
        plan.env.get("LANG").map(String::as_str),
        Some("en_US.UTF-8")
    );
    assert_eq!(plan.loopback_ports, vec![45999]);
    Ok(())
}

fn ssh_host(fx: &Fixture, keys: Vec<SecretRef>, perl: bool) -> FakeHost {
    let mut binaries = BTreeMap::new();
    for name in ["ssh", "scp"] {
        binaries.insert(name.to_owned(), fx.root.join("usr/bin").join(name));
    }
    if perl {
        binaries.insert("perl".to_owned(), fx.root.join("usr/bin/perl"));
    }
    FakeHost {
        binaries,
        ssh_keys: keys,
        ..FakeHost::default()
    }
}

fn plan_ssh(
    fx: &Fixture,
    ctx: &SessionSecurityContext,
    host: FakeHost,
) -> Result<SessionPlan, SecurityError> {
    let kernel = SecurityKernel::new(Arc::new(host));
    kernel.register(Arc::new(SshExtension::new()));
    kernel.plan_session(ctx, base(fx), &|_| true)
}

#[test]
fn ssh_wires_an_agent_socket_and_wrappers_and_never_a_key_file() -> Result<()> {
    let fx = fixture()?;
    let ctx = context(&fx);

    // No key: nothing is opened.
    let plan = plan_ssh(&fx, &ctx, ssh_host(&fx, Vec::new(), true))?;
    assert!(plan.active_extensions.is_empty());
    assert!(plan.skipped_extensions[0].reason.contains("no SSH key"));
    assert!(!plan.env.contains_key("SSH_AUTH_SOCK"));

    let keys = vec![
        SecretRef::new("bot.key", "Bot bot_main (SHA256:abc)").owned_by(SecretOwner::Bot),
        SecretRef::new("user.key", "your key (SHA256:def)").owned_by(SecretOwner::User),
    ];
    let plan = plan_ssh(&fx, &ctx, ssh_host(&fx, keys.clone(), true))?;
    assert_eq!(plan.active_extensions, vec![SSH_EXTENSION_ID.to_owned()]);
    let socket = fx.sockets.join("ssh.sock");
    assert_eq!(
        plan.env.get("SSH_AUTH_SOCK"),
        Some(&socket.to_string_lossy().into_owned())
    );
    assert!(plan.unix_socket_connect.contains(&socket));
    assert_eq!(
        plan.brokers,
        vec![BrokerSpec::SshAgent {
            socket: socket.clone(),
            keys
        }]
    );
    let dir = ctx.extension_dir(SSH_EXTENSION_ID);
    let path = plan.env.get("PATH").cloned().unwrap_or_default();
    assert!(path.starts_with(&format!("{}:", dir.display())), "{path}");
    let config = std::fs::read_to_string(dir.join("ssh_config"))?;
    assert!(config.contains(&format!("IdentityAgent \"{}\"", socket.display())));
    assert!(config.contains("IdentityFile none"));
    assert!(
        !config.contains("ProxyCommand"),
        "open mode needs no tunnel"
    );
    // Wrappers exist only for installed programs.
    let wrapper = std::fs::read_to_string(dir.join("ssh"))?;
    assert!(wrapper.contains(&format!("-F '{}'", dir.join("ssh_config").display())));
    assert!(dir.join("scp").is_file());
    assert!(!dir.join("sftp").exists());
    // The user learns that one key is their own.
    assert!(plan.notices.iter().any(|n| n.text.contains("your own key")));
    Ok(())
}

#[test]
fn ssh_in_proxy_mode_tunnels_through_the_gateway_or_says_it_cannot() -> Result<()> {
    let fx = fixture()?;
    let ctx = SessionSecurityContext {
        network: NetworkMode::Proxy,
        gateway: Some(endpoint(&fx)),
        ..context(&fx)
    };
    let keys = vec![SecretRef::new("bot.key", "Bot key").owned_by(SecretOwner::Bot)];
    let dir = ctx.extension_dir(SSH_EXTENSION_ID);

    let plan = plan_ssh(&fx, &ctx, ssh_host(&fx, keys.clone(), true))?;
    let config = std::fs::read_to_string(dir.join("ssh_config"))?;
    assert!(
        config.contains(&format!(
            "ProxyCommand \"{}\" %h %p",
            dir.join("ssh-proxy").display()
        )),
        "{config}"
    );
    let helper = dir.join("ssh-proxy");
    assert_eq!(
        std::fs::metadata(&helper)?.permissions().mode() & 0o777,
        0o700
    );
    let script = std::fs::read_to_string(&helper)?;
    assert!(script.starts_with(&format!("#!{}\n", fx.root.join("usr/bin/perl").display())));
    assert!(script.contains(&endpoint(&fx).socket.to_string_lossy().into_owned()));
    assert!(script.contains(&endpoint(&fx).proxy_authorization()));
    assert!(plan.preamble.contains("SSH: `ssh`"));

    // Without Perl there is no tunnel, and the agent is told so instead of a promise.
    let plan = plan_ssh(&fx, &ctx, ssh_host(&fx, keys, false))?;
    assert!(
        plan.preamble.contains("SSH: not available"),
        "{}",
        plan.preamble
    );
    assert!(!std::fs::read_to_string(dir.join("ssh_config"))?.contains("ProxyCommand"));
    Ok(())
}
