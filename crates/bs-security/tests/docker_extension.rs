//! Tests for the `docker` extension. The plan test needs no Docker. The end-to-end test talks
//! to the local Docker daemon through the filter and is ignored by default.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::Result;
use bs_proto::{BotId, SessionId, SessionKind};
use bs_security::{
    BaseGrants, BrokerSpec, DockerExtension, ExtensionHost, NetworkMode, SandboxExtension,
    SecurityKernel, SessionSecurityContext, SocketFilterPolicy, SystemExtensionHost,
    DOCKER_EXTENSION_ID,
};

/// The system host, with a fixed answer for "where is `docker`".
struct DockerHost {
    system: SystemExtensionHost,
    docker_binary: Option<PathBuf>,
}

impl ExtensionHost for DockerHost {
    fn find_host_binary(&self, name: &str) -> Option<PathBuf> {
        if name == "docker" {
            self.docker_binary.clone()
        } else {
            self.system.find_host_binary(name)
        }
    }
    fn developer_dir(&self) -> Option<PathBuf> {
        self.system.developer_dir()
    }
    fn is_dir(&self, path: &Path) -> bool {
        path.is_dir()
    }
    fn is_file(&self, path: &Path) -> bool {
        path.is_file()
    }
    fn path_exists(&self, path: &Path) -> bool {
        path.exists()
    }
    fn resolve_path(&self, path: &Path) -> PathBuf {
        self.system.resolve_path(path)
    }
    fn host_env(&self, _name: &str) -> Option<String> {
        None
    }
    fn git_common_dir(&self, workspace: &Path) -> Option<PathBuf> {
        self.system.git_common_dir(workspace)
    }
}

struct Fixture {
    _tmp: tempfile::TempDir,
    root: PathBuf,
    workspace: PathBuf,
    session_tmp: PathBuf,
    home: PathBuf,
}

fn fixture() -> Result<Fixture> {
    // `/private/tmp`: short socket paths, and a folder that Docker Desktop shares by default.
    let tmp = tempfile::Builder::new()
        .prefix("bsdk")
        .tempdir_in("/private/tmp")?;
    let root = std::fs::canonicalize(tmp.path())?;
    let (workspace, session_tmp, home) = (root.join("ws"), root.join("tmp"), root.join("home"));
    for dir in [&workspace, &session_tmp, &home, &root.join("s")] {
        std::fs::create_dir_all(dir)?;
    }
    Ok(Fixture {
        _tmp: tmp,
        root,
        workspace,
        session_tmp,
        home,
    })
}

fn context(fx: &Fixture) -> SessionSecurityContext {
    SessionSecurityContext {
        session_id: SessionId::new("sess_docker"),
        session_kind: SessionKind::Task,
        bot_id: Some(BotId::new("bot_main")),
        bot_name: Some("Builder".to_owned()),
        project_id: None,
        workspace_root: fx.workspace.clone(),
        trusted_git_common_dir: None,
        session_dir: SecurityKernel::session_dir(&fx.root.join("s")),
        session_tmp: fx.session_tmp.clone(),
        socket_dir: fx.root.join("s"),
        network: NetworkMode::Open,
        gateway: None,
        enabled_extensions: Default::default(),
        extension_grants: Default::default(),
    }
}

fn base(fx: &Fixture) -> BaseGrants {
    let mut env = BTreeMap::new();
    env.insert(
        "PATH".to_owned(),
        "/usr/local/bin:/opt/homebrew/bin:/usr/bin:/bin".to_owned(),
    );
    env.insert("HOME".to_owned(), fx.home.to_string_lossy().into_owned());
    env.insert(
        "TMPDIR".to_owned(),
        fx.session_tmp.to_string_lossy().into_owned(),
    );
    BaseGrants {
        writable: vec![fx.session_tmp.clone()],
        env,
        session_tmp: fx.session_tmp.clone(),
        ..BaseGrants::default()
    }
}

#[test]
fn docker_is_off_by_default_and_the_session_gets_only_the_filter() -> Result<()> {
    let fx = fixture()?;
    // A fake install: a `docker` binary in an "application bundle", and a daemon socket.
    let bundle = fx.root.join("Docker.app").join("bin");
    std::fs::create_dir_all(&bundle)?;
    std::fs::write(bundle.join("docker"), "#!/bin/sh\n")?;
    let daemon_socket = fx.home.join(".docker/run/docker.sock");
    std::fs::create_dir_all(daemon_socket.parent().expect("parent"))?;
    std::fs::write(&daemon_socket, "")?;

    let extension = DockerExtension::new(Some(&fx.home));
    assert!(
        !extension.manifest().default_enabled,
        "Docker reaches the whole machine: the user must switch it on"
    );
    let kernel = SecurityKernel::new(Arc::new(DockerHost {
        system: SystemExtensionHost::default(),
        docker_binary: Some(bundle.join("docker")),
    }));
    kernel.register(Arc::new(extension));
    let ctx = context(&fx);

    // Switched off: nothing of Docker is in the plan.
    let off = kernel.plan_session(&ctx, base(&fx), &|_| false)?;
    assert!(off.brokers.is_empty());
    assert!(!off.env.contains_key("DOCKER_HOST"));

    let plan = kernel.plan_session(&ctx, base(&fx), &|id| id == DOCKER_EXTENSION_ID)?;
    let filter_socket = fx.root.join("s").join("docker.sock");
    assert_eq!(
        plan.env.get("DOCKER_HOST").cloned(),
        Some(format!("unix://{}", filter_socket.display()))
    );
    assert_eq!(
        plan.env.get("DOCKER_BUILDKIT").map(String::as_str),
        Some("0")
    );
    // The agent may connect to the filter, never to the daemon.
    assert!(plan.unix_socket_connect.contains(&filter_socket));
    assert!(!plan.unix_socket_connect.contains(&daemon_socket));
    // The CLI binary's real folder is readable.
    assert!(plan.readable.contains(&bundle));
    // An empty CLI config: none of the user's registry credentials.
    let config = PathBuf::from(plan.env.get("DOCKER_CONFIG").cloned().unwrap_or_default());
    assert_eq!(
        std::fs::read_to_string(config.join("config.json"))?.trim(),
        "{}"
    );

    let [BrokerSpec::SocketFilter {
        socket,
        upstream,
        policy:
            SocketFilterPolicy::Docker {
                session_label,
                writable_mounts,
                readable_mounts,
                denied_paths,
                write_denied_paths,
            },
    }] = plan.brokers.as_slice()
    else {
        anyhow::bail!("expected one socket filter, got {:?}", plan.brokers);
    };
    assert_eq!(socket, &filter_socket);
    assert_eq!(upstream, &daemon_socket);
    assert_eq!(session_label, "sess_docker");
    assert_eq!(
        writable_mounts,
        &vec![fx.workspace.clone(), fx.session_tmp.clone()]
    );
    assert!(readable_mounts.is_empty());
    // The kernel hands the filter the final deny lists: a container may not write where the
    // agent may not (the kernel session directory, `.git/hooks`).
    assert_eq!(denied_paths, &plan.denied);
    assert_eq!(write_denied_paths, &plan.write_denied);
    assert!(write_denied_paths.contains(&ctx.session_dir));
    assert!(plan.notices.iter().any(|n| n.text.contains("Docker")));

    // Without a daemon socket the extension steps aside. (A machine with a system-wide Docker
    // socket still has one, so the check runs only where that socket is absent.)
    std::fs::remove_file(&daemon_socket)?;
    if !Path::new("/var/run/docker.sock").exists() {
        let gone = kernel.plan_session(&ctx, base(&fx), &|_| true)?;
        assert!(gone.brokers.is_empty());
        assert!(gone.skipped_extensions[0].reason.contains("Docker daemon"));
    }
    Ok(())
}

/// End to end on macOS with the real Docker CLI and daemon. The CLI runs under Seatbelt and
/// reaches the daemon only through the filter. Run it by hand:
/// `cargo test -p bs-security --test docker_extension -- --ignored --nocapture`
#[cfg(target_os = "macos")]
#[tokio::test(flavor = "multi_thread")]
#[ignore = "talks to the local Docker daemon"]
async fn real_docker_cli_works_through_the_filter_under_seatbelt() -> Result<()> {
    use bs_sandbox::{
        is_nested_seatbelt_eperm, KernelSandboxRunner, NoopScrubber, SandboxRunner, SandboxSpec,
        TextScrubber,
    };
    use bs_vault::{DockerFilterPolicy, SocketFilter};

    let home = std::env::var_os("HOME").map(PathBuf::from);
    let system = SystemExtensionHost::new(
        ["/usr/local/bin", "/opt/homebrew/bin", "/usr/bin", "/bin"]
            .into_iter()
            .map(PathBuf::from)
            .collect(),
    );
    let Some(docker) = system.find_host_binary("docker") else {
        eprintln!("skipping: docker is not installed");
        return Ok(());
    };
    let fx = fixture()?;
    let kernel = SecurityKernel::new(Arc::new(DockerHost {
        system,
        docker_binary: Some(docker),
    }));
    kernel.register(Arc::new(DockerExtension::new(home.as_deref())));
    let ctx = context(&fx);
    let plan = kernel.plan_session(&ctx, base(&fx), &|_| true)?;
    let Some(BrokerSpec::SocketFilter {
        socket,
        upstream,
        policy:
            SocketFilterPolicy::Docker {
                session_label,
                writable_mounts,
                readable_mounts,
                denied_paths,
                write_denied_paths,
            },
    }) = plan.brokers.first()
    else {
        eprintln!(
            "skipping: no Docker daemon socket ({:?})",
            plan.skipped_extensions
        );
        return Ok(());
    };
    let _filter = SocketFilter::start(
        &tokio::runtime::Handle::current(),
        socket,
        upstream,
        DockerFilterPolicy {
            session_label: session_label.clone(),
            writable_mounts: writable_mounts.clone(),
            readable_mounts: readable_mounts.clone(),
            denied_paths: denied_paths.clone(),
            write_denied_paths: write_denied_paths.clone(),
        },
    )?;

    let mut spec = SandboxSpec::new(&fx.workspace);
    spec.allow_network = true;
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

    let version = sh("docker version --format '{{.Server.Version}}' 2>&1").await?;
    if version.exit_code != Some(0) {
        eprintln!(
            "skipping: the Docker daemon does not answer: {}",
            version.stdout
        );
        return Ok(());
    }
    eprintln!(
        "Docker server version through the filter: {}",
        version.stdout.trim()
    );

    // The session sees none of the user's own containers.
    let listed = sh("docker ps -aq 2>&1").await?;
    assert_eq!(listed.exit_code, Some(0), "{}", listed.stdout);
    assert_eq!(listed.stdout.trim(), "", "a new session owns no container");

    // The real socket is not reachable from the sandbox.
    let direct = sh(&format!(
        "docker -H 'unix://{}' version --format '{{{{.Server.Version}}}}' 2>&1",
        upstream.display()
    ))
    .await?;
    assert_ne!(direct.exit_code, Some(0), "{}", direct.stdout);

    // Requests that would reach the host are refused by the filter, before the daemon.
    for (command, needle) in [
        ("docker run --rm --privileged alpine true", "Privileged"),
        (
            "docker run --rm -v /:/host alpine true",
            "outside the folders",
        ),
        ("docker run --rm --network host alpine true", "network mode"),
        ("docker run --rm --pid host alpine true", "PidMode"),
        ("docker run --rm --cap-add SYS_ADMIN alpine true", "CapAdd"),
        ("docker swarm init", "not allowed"),
    ] {
        let refused = sh(&format!("{command} 2>&1")).await?;
        assert_ne!(refused.exit_code, Some(0), "{command}: {}", refused.stdout);
        assert!(
            refused.stdout.contains("Bot Swarm sandbox") && refused.stdout.contains(needle),
            "{command}: {}",
            refused.stdout
        );
    }

    // A real container, when a small image is already on this machine (the test pulls none).
    let images = sh("docker images --format '{{.Repository}}:{{.Tag}}' 2>&1").await?;
    let image = images
        .stdout
        .lines()
        .find(|line| {
            ["alpine:", "busybox:"]
                .iter()
                .any(|small| line.starts_with(small) && !line.ends_with("<none>"))
        })
        .map(ToOwned::to_owned);
    let Some(image) = image else {
        eprintln!("no alpine or busybox image is present: the container run is not tested");
        return Ok(());
    };
    let run = sh(&format!(
        "docker run --rm -v \"$PWD\":/w {image} sh -c 'echo from-container > /w/out.txt && echo ran' 2>&1"
    ))
    .await?;
    assert_eq!(
        run.exit_code,
        Some(0),
        "docker run must work: {}",
        run.stdout
    );
    assert!(run.stdout.contains("ran"), "{}", run.stdout);
    assert_eq!(
        std::fs::read_to_string(fx.workspace.join("out.txt"))?.trim(),
        "from-container"
    );
    // The container carried the session label and is gone (`--rm`).
    let left = sh("docker ps -aq 2>&1").await?;
    assert_eq!(left.stdout.trim(), "");
    Ok(())
}
