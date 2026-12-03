//! End to end on macOS: a key from the vault, the ssh extension, the agent broker, real
//! Seatbelt, and a throwaway `sshd` on 127.0.0.1 as the remote host.
#![cfg(target_os = "macos")]

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use bs_proto::{BotId, SessionId, SessionKind};
use bs_sandbox::{
    is_nested_seatbelt_eperm, KernelSandboxRunner, NoopScrubber, SandboxRunner, SandboxSpec,
    TextScrubber,
};
use bs_security::{
    BaseGrants, BrokerSpec, ExtensionHost, SecretRef, SecurityKernel, SessionSecurityContext,
    SystemExtensionHost, SECRET_KIND_SSH_KEY, SSH_EXTENSION_ID,
};
use bs_vault::{
    InMemorySecretStore, SecretStore, SshAgentBroker, SshAgentProxy, SshAgentProxyConfig,
    SshKeyScope, SshKeyStore, SshSignAttempt, SshSignAuthorizer, SshSignFuture,
};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

/// Records every use of a key and answers with the current value of `allow`.
struct RecordingAuthorizer {
    allow: AtomicBool,
    attempts: Mutex<Vec<SshSignAttempt>>,
}

impl SshSignAuthorizer for RecordingAuthorizer {
    fn authorize<'a>(&'a self, attempt: &'a SshSignAttempt) -> SshSignFuture<'a> {
        Box::pin(async move {
            self.attempts.lock().expect("lock").push(attempt.clone());
            self.allow.load(Ordering::SeqCst)
        })
    }
}

/// The system host plus a fixed list of key references.
struct KeyHost {
    system: SystemExtensionHost,
    refs: Vec<SecretRef>,
}

impl ExtensionHost for KeyHost {
    fn find_host_binary(&self, name: &str) -> Option<PathBuf> {
        self.system.find_host_binary(name)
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
    fn host_env(&self, name: &str) -> Option<String> {
        self.system.host_env(name)
    }
    fn git_common_dir(&self, workspace: &Path) -> Option<PathBuf> {
        self.system.git_common_dir(workspace)
    }
    fn secret_refs(&self, kind: &str, _ctx: &SessionSecurityContext) -> Vec<SecretRef> {
        if kind == SECRET_KIND_SSH_KEY {
            self.refs.clone()
        } else {
            Vec::new()
        }
    }
}

/// Stops the throwaway `sshd` when the test ends.
struct Server(Child);

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn run(program: &str, args: &[&str], cwd: &Path) -> Result<String> {
    let output = Command::new(program)
        .args(args)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .output()
        .with_context(|| format!("could not run {program}"))?;
    anyhow::ensure!(
        output.status.success(),
        "{program} {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

#[tokio::test(flavor = "multi_thread")]
async fn bot_pushes_over_ssh_with_a_vault_key_it_cannot_read() -> Result<()> {
    let system = SystemExtensionHost::new(vec![PathBuf::from("/usr/bin"), PathBuf::from("/bin")]);
    if system.developer_dir().is_none() || !Path::new("/usr/sbin/sshd").is_file() {
        eprintln!("skipping: needs the developer toolchain and /usr/sbin/sshd");
        return Ok(());
    }

    // Short root: Unix socket paths are limited to about 100 bytes.
    let tmp = tempfile::Builder::new().prefix("bss").tempdir_in("/tmp")?;
    let root = std::fs::canonicalize(tmp.path())?;
    let workspace = root.join("ws");
    let session_tmp = root.join("tmp");
    let server_dir = root.join("server");
    let home = root.join("home");
    for dir in [&workspace, &session_tmp, &server_dir, &home] {
        std::fs::create_dir_all(dir)?;
    }

    // The Bot's key lives in the vault only.
    let store: Arc<dyn SecretStore> = Arc::new(InMemorySecretStore::new());
    let keys = SshKeyStore::new(Arc::clone(&store));
    let scope = SshKeyScope::Bot {
        project_id: None,
        bot_id: BotId::new("bot_main"),
    };
    let info = keys.generate(&scope)?;

    // The "remote host": sshd on 127.0.0.1 that accepts the Bot's public key.
    let host_key = server_dir.join("host_key");
    run(
        "/usr/bin/ssh-keygen",
        &[
            "-q",
            "-t",
            "ed25519",
            "-N",
            "",
            "-f",
            &host_key.to_string_lossy(),
        ],
        &server_dir,
    )?;
    let authorized = server_dir.join("authorized_keys");
    std::fs::write(&authorized, format!("{}\n", info.public_key))?;
    let port = {
        let probe = std::net::TcpListener::bind("127.0.0.1:0")?;
        probe.local_addr()?.port()
    };
    let server = Command::new("/usr/sbin/sshd")
        .args(["-D", "-e", "-f", "/dev/null", "-p", &port.to_string()])
        .args(["-h", &host_key.to_string_lossy()])
        .args(["-o", "ListenAddress=127.0.0.1"])
        .args([
            "-o",
            &format!("AuthorizedKeysFile={}", authorized.display()),
        ])
        .args([
            "-o",
            "StrictModes=no",
            "-o",
            "UsePAM=no",
            "-o",
            "PidFile=none",
        ])
        .args([
            "-o",
            "PasswordAuthentication=no",
            "-o",
            "KbdInteractiveAuthentication=no",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    let _server = Server(server);
    let deadline = Instant::now() + Duration::from_secs(5);
    while std::net::TcpStream::connect(("127.0.0.1", port)).is_err() {
        anyhow::ensure!(Instant::now() < deadline, "sshd did not start");
        std::thread::sleep(Duration::from_millis(50));
    }
    run("git", &["init", "-q", "--bare", "remote.git"], &server_dir)?;
    run("git", &["init", "-q"], &workspace)?;

    // Kernel plan with the built-in extensions.
    let host = Arc::new(KeyHost {
        system,
        refs: vec![SecretRef::new(
            scope.private_secret_name(),
            format!("{} ({})", scope.label(), info.fingerprint),
        )],
    });
    let kernel = SecurityKernel::with_builtin_extensions(host);
    let ctx = SessionSecurityContext {
        session_id: SessionId::new("sess_ssh"),
        session_kind: SessionKind::Task,
        bot_id: Some(BotId::new("bot_main")),
        bot_name: Some("Deploy Bot".to_owned()),
        project_id: None,
        workspace_root: workspace.clone(),
        trusted_git_common_dir: None,
        session_dir: SecurityKernel::session_dir(&root.join("s")),
        session_tmp: session_tmp.clone(),
        socket_dir: root.join("s"),
        network: Default::default(),
        gateway: None,
        enabled_extensions: Default::default(),
        extension_grants: Default::default(),
    };
    let mut env = BTreeMap::new();
    env.insert("PATH".to_owned(), "/usr/bin:/bin".to_owned());
    env.insert("HOME".to_owned(), home.to_string_lossy().into_owned());
    env.insert(
        "TMPDIR".to_owned(),
        session_tmp.to_string_lossy().into_owned(),
    );
    let base = BaseGrants {
        readable: Vec::new(),
        writable: vec![session_tmp.clone()],
        denied: vec![server_dir.clone()],
        env,
        session_tmp: session_tmp.clone(),
        core_sockets: Vec::new(),
        ..BaseGrants::default()
    };
    let plan = kernel.plan_session(&ctx, base.clone(), &|_| true)?;
    assert!(plan
        .active_extensions
        .contains(&SSH_EXTENSION_ID.to_owned()));
    assert_eq!(plan.notices.len(), 1);

    // Core starts the brokers outside the sandbox, the way the runtime does: a private stock
    // agent that holds the key, and in front of it the proxy that the session talks to.
    let authorizer = Arc::new(RecordingAuthorizer {
        allow: AtomicBool::new(true),
        attempts: Mutex::new(Vec::new()),
    });
    let mut brokers = Vec::new();
    for broker in &plan.brokers {
        let BrokerSpec::SshAgent { socket, keys: refs } = broker else {
            continue;
        };
        let mut private = Vec::new();
        for key in refs {
            private.push(keys.private_key(&key.name)?);
        }
        let vault_socket = socket.with_file_name("ssh-up.sock");
        let vault_agent = SshAgentBroker::start(&vault_socket, &private)?;
        let proxy = SshAgentProxy::start(
            &tokio::runtime::Handle::current(),
            SshAgentProxyConfig {
                socket: socket.clone(),
                vault_agent: vault_socket,
                user_agent: None,
                authorizer: Arc::clone(&authorizer) as Arc<dyn SshSignAuthorizer>,
            },
        )?;
        brokers.push((proxy, vault_agent));
    }
    assert_eq!(brokers.len(), 1);
    // The fingerprint of the server's host key, as OpenSSH prints it.
    let host_fingerprint = run(
        "ssh-keygen",
        &["-lf", &format!("{}.pub", host_key.display())],
        &server_dir,
    )?
    .split_whitespace()
    .nth(1)
    .unwrap_or_default()
    .to_owned();

    let mut spec = SandboxSpec::new(&workspace);
    spec.writable_paths.push(workspace.clone());
    spec.allow_network = true;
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

    let ssh = sh(format!("ssh -p {port} 127.0.0.1 'echo ssh-ok'")).await?;
    assert!(
        ssh.stdout.contains("ssh-ok"),
        "ssh must work: {}",
        ssh.stderr
    );

    let push = sh(format!(
        "git commit -q --allow-empty -m from-bot && \
         git push -q 'ssh://127.0.0.1:{port}{}/remote.git' HEAD:refs/heads/main",
        server_dir.display()
    ))
    .await?;
    assert_eq!(
        push.exit_code,
        Some(0),
        "git push over SSH must work: {}",
        push.stderr
    );
    let log = run(
        "git",
        &[
            "--git-dir",
            "remote.git",
            "log",
            "-1",
            "--format=%an: %s",
            "main",
        ],
        &server_dir,
    )?;
    assert_eq!(log.trim(), "Deploy Bot: from-bot");

    // The agent gives out the public key only, and no key file exists for the Bot to read.
    let listed = sh("ssh-add -L".to_owned()).await?;
    assert!(
        listed.stdout.starts_with("ssh-ed25519 "),
        "{}",
        listed.stderr
    );
    assert!(!listed.stdout.contains("PRIVATE KEY"));
    let server_key = sh(format!("cat '{}'", host_key.display())).await?;
    assert_ne!(
        server_key.exit_code,
        Some(0),
        "denied paths stay unreadable"
    );

    // The agent knew the host of every signature: the host key that sshd proved, not a name
    // that the Bot supplied.
    {
        let attempts = authorizer.attempts.lock().expect("lock").clone();
        assert!(attempts.len() >= 2, "one use per connection: {attempts:?}");
        for attempt in &attempts {
            assert_eq!(attempt.host_key_fingerprint, host_fingerprint);
            assert_eq!(attempt.key_fingerprint, info.fingerprint);
            assert!(!attempt.user_key);
            assert!(!attempt.user.is_empty());
        }
    }

    // The agent signs SSH logins only. It refuses to sign other data with the key.
    let pubkey = session_tmp.join("bot.pub");
    std::fs::write(&pubkey, format!("{}\n", info.public_key))?;
    let signed = sh(format!(
        "echo data > \"$TMPDIR/file\" && ssh-keygen -Y sign -f '{}' -n file \"$TMPDIR/file\" 2>&1",
        pubkey.display()
    ))
    .await?;
    assert_ne!(
        signed.exit_code,
        Some(0),
        "signing a file through the agent must fail: {}",
        signed.stdout
    );

    // When the user refuses the host, the login fails, and the refusal was asked for this host.
    authorizer.allow.store(false, Ordering::SeqCst);
    let before = authorizer.attempts.lock().expect("lock").len();
    let refused = sh(format!("ssh -p {port} 127.0.0.1 'echo ssh-ok' 2>&1")).await?;
    assert!(
        !refused.stdout.contains("ssh-ok"),
        "a refused host must not be reachable: {}",
        refused.stdout
    );
    assert!(authorizer.attempts.lock().expect("lock").len() > before);
    authorizer.allow.store(true, Ordering::SeqCst);

    // Proxy network mode: the sandbox reaches only the loopback interface, and `ssh` cannot
    // use an HTTP proxy. The extension gives it a helper that tunnels through the session
    // gateway's socket, and the gateway applies the network rules to the target.
    {
        use bs_security::{GatewayEndpoint, NetworkMode};
        use bs_vault::{EgressAuthorizer, EgressFuture, SessionGateway, SessionGatewayConfig};

        struct RecordingEgress {
            allow: AtomicBool,
            asked: Mutex<Vec<(String, u16)>>,
        }
        impl EgressAuthorizer for RecordingEgress {
            fn authorize<'a>(&'a self, host: &'a str, port: u16) -> EgressFuture<'a> {
                Box::pin(async move {
                    self.asked
                        .lock()
                        .expect("lock")
                        .push((host.to_owned(), port));
                    self.allow.load(Ordering::SeqCst)
                })
            }
        }

        let tcp = std::net::TcpListener::bind("127.0.0.1:0")?;
        let endpoint = GatewayEndpoint {
            socket: root.join("s").join("gw.sock"),
            port: tcp.local_addr()?.port(),
            token: "sessiontoken".to_owned(),
        };
        let mut proxy_ctx = ctx.clone();
        proxy_ctx.network = NetworkMode::Proxy;
        proxy_ctx.gateway = Some(endpoint.clone());
        // Planning again rewrites the generated ssh config, now with the tunnel helper.
        let proxy_plan = kernel.plan_session(&proxy_ctx, base.clone(), &|_| true)?;
        let egress = Arc::new(RecordingEgress {
            allow: AtomicBool::new(true),
            asked: Mutex::new(Vec::new()),
        });
        let _gateway = SessionGateway::start(
            &tokio::runtime::Handle::current(),
            SessionGatewayConfig {
                unix_socket: endpoint.socket.clone(),
                tcp_listener: Some(tcp),
                token: endpoint.token.clone(),
                routes: Vec::new(),
                egress: Some(Arc::clone(&egress) as Arc<dyn EgressAuthorizer>),
                secret_leases: None,
            },
        )?;
        let mut proxy_spec = SandboxSpec::new(&workspace);
        proxy_spec.writable_paths.push(workspace.clone());
        proxy_spec.allow_network = true;
        proxy_plan.apply_to_spec(&mut proxy_spec);
        assert!(proxy_spec.local_network_only);
        let proxied = |script: String| {
            let (runner, spec, scrubber) =
                (runner.clone(), proxy_spec.clone(), Arc::clone(&scrubber));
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

        let step =
            |name: &'static str| move |_| anyhow::anyhow!("the step `{name}` did not finish");
        let tunnelled = tokio::time::timeout(
            Duration::from_secs(30),
            proxied(format!("ssh -p {port} 127.0.0.1 'echo ssh-ok' 2>&1")),
        )
        .await
        .map_err(step("ssh through the tunnel"))??;
        assert!(
            tunnelled.stdout.contains("ssh-ok"),
            "ssh must work through the gateway in proxy mode: {}",
            tunnelled.stdout
        );
        assert!(
            egress
                .asked
                .lock()
                .expect("lock")
                .contains(&("127.0.0.1".to_owned(), port)),
            "the connection went through the gateway's rules"
        );
        let pushed = tokio::time::timeout(
            Duration::from_secs(30),
            proxied(format!(
                "git commit -q --allow-empty -m via-proxy && \
                 git push -q 'ssh://127.0.0.1:{port}{}/remote.git' HEAD:refs/heads/proxied 2>&1",
                server_dir.display()
            )),
        )
        .await
        .map_err(step("git push through the tunnel"))??;
        assert_eq!(
            pushed.exit_code,
            Some(0),
            "git push over SSH must work in proxy mode: {}",
            pushed.stdout
        );

        // A host that the network rules refuse: the helper says so, and ssh fails.
        egress.allow.store(false, Ordering::SeqCst);
        let refused = tokio::time::timeout(
            Duration::from_secs(30),
            proxied(format!("ssh -p {port} 127.0.0.1 'echo ssh-ok' 2>&1")),
        )
        .await
        .map_err(step("ssh to a refused host"))??;
        assert!(!refused.stdout.contains("ssh-ok"), "{}", refused.stdout);
        assert!(
            refused.stdout.contains("Bot Swarm gateway refused"),
            "{}",
            refused.stdout
        );
    }

    // Without the broker the same command fails: the key is nowhere in the sandbox.
    drop(brokers);
    let after = sh(format!("ssh -p {port} 127.0.0.1 'echo ssh-ok'")).await?;
    assert!(!after.stdout.contains("ssh-ok"));
    Ok(())
}
