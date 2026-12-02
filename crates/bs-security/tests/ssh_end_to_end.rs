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
use bs_vault::{InMemorySecretStore, SecretStore, SshAgentBroker, SshKeyScope, SshKeyStore};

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

#[tokio::test]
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
        session_dir: SecurityKernel::session_dir(&session_tmp),
        session_tmp: session_tmp.clone(),
        socket_dir: root.join("s"),
        network: Default::default(),
        gateway: None,
        enabled_extensions: Default::default(),
    };
    let mut env = BTreeMap::new();
    env.insert("PATH".to_owned(), "/usr/bin:/bin".to_owned());
    env.insert("HOME".to_owned(), home.to_string_lossy().into_owned());
    env.insert(
        "TMPDIR".to_owned(),
        session_tmp.to_string_lossy().into_owned(),
    );
    let plan = kernel.plan_session(
        &ctx,
        BaseGrants {
            readable: Vec::new(),
            writable: vec![session_tmp.clone()],
            denied: vec![server_dir.clone()],
            env,
            session_tmp: session_tmp.clone(),
            core_sockets: Vec::new(),
            ..BaseGrants::default()
        },
        &|_| true,
    )?;
    assert!(plan
        .active_extensions
        .contains(&SSH_EXTENSION_ID.to_owned()));
    assert_eq!(plan.notices.len(), 1);

    // Core starts the broker outside the sandbox; the key goes from the vault to the agent.
    let mut brokers = Vec::new();
    for broker in &plan.brokers {
        let BrokerSpec::SshAgent { socket, keys: refs } = broker else {
            continue;
        };
        let mut private = Vec::new();
        for key in refs {
            private.push(keys.private_key(&key.name)?);
        }
        brokers.push(SshAgentBroker::start(socket, &private)?);
    }
    assert_eq!(brokers.len(), 1);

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

    // Without the broker the same command fails: the key is nowhere in the sandbox.
    drop(brokers);
    let after = sh(format!("ssh -p {port} 127.0.0.1 'echo ssh-ok'")).await?;
    assert!(!after.stdout.contains("ssh-ok"));
    Ok(())
}
