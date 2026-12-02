//! Broker primitive: a private `ssh-agent` for one session, outside the sandbox.
//!
//! The sandboxed agent gets the agent's socket and nothing else. The ssh-agent protocol can
//! list public keys and sign, but it has no operation that returns a private key, so the key
//! bytes never enter the sandbox. The broker loads the keys from memory through `ssh-add -`
//! (standard input): no key file is written.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use zeroize::Zeroizing;

use crate::ssh_keys::system_binary;
use crate::store::VaultError;

/// How long to wait for `ssh-agent` to create its socket.
const AGENT_START_TIMEOUT: Duration = Duration::from_secs(5);

/// A running per-session `ssh-agent`. Dropping it stops the agent and removes the socket.
#[derive(Debug)]
pub struct SshAgentBroker {
    child: Child,
    socket: PathBuf,
}

impl SshAgentBroker {
    /// Starts an agent that listens on `socket` and holds `private_keys`.
    ///
    /// `socket` must be in a directory that only this user can write, and its path must be
    /// shorter than the `AF_UNIX` limit (104 bytes on macOS). Blocking: call it off the async
    /// runtime.
    pub fn start(socket: &Path, private_keys: &[Zeroizing<String>]) -> Result<Self, VaultError> {
        if socket.as_os_str().len() >= 100 {
            return Err(broker_error(format!(
                "socket path `{}` is too long for a Unix socket",
                socket.display()
            )));
        }
        if let Some(dir) = socket.parent() {
            use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
            std::fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(dir)
                .map_err(|e| broker_error(format!("could not create `{}`: {e}", dir.display())))?;
            std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
                .map_err(|e| broker_error(format!("could not protect `{}`: {e}", dir.display())))?;
        }
        // A socket left by a crashed run would make ssh-agent refuse to start.
        let _ = std::fs::remove_file(socket);

        let child = Command::new(system_binary("ssh-agent"))
            .arg("-D") // stay in the foreground, so dropping the child stops the agent
            .arg("-a")
            .arg(socket)
            .env_remove("SSH_AUTH_SOCK")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| broker_error(format!("could not start ssh-agent: {e}")))?;
        let mut broker = Self {
            child,
            socket: socket.to_path_buf(),
        };

        let deadline = Instant::now() + AGENT_START_TIMEOUT;
        while !socket.exists() {
            if let Ok(Some(status)) = broker.child.try_wait() {
                return Err(broker_error(format!("ssh-agent exited at start: {status}")));
            }
            if Instant::now() > deadline {
                return Err(broker_error(
                    "ssh-agent did not create its socket".to_owned(),
                ));
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        for key in private_keys {
            broker.add_key(key)?;
        }
        Ok(broker)
    }

    /// Path of the agent socket (the value for `SSH_AUTH_SOCK`).
    pub fn socket(&self) -> &Path {
        &self.socket
    }

    fn add_key(&mut self, private_key: &Zeroizing<String>) -> Result<(), VaultError> {
        let mut add = Command::new(system_binary("ssh-add"))
            .args(["-q", "-"])
            .env("SSH_AUTH_SOCK", &self.socket)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| broker_error(format!("could not start ssh-add: {e}")))?;
        if let Some(mut stdin) = add.stdin.take() {
            stdin
                .write_all(private_key.as_bytes())
                .map_err(|e| broker_error(format!("could not pass the key to ssh-add: {e}")))?;
        }
        let output = add
            .wait_with_output()
            .map_err(|e| broker_error(format!("ssh-add did not finish: {e}")))?;
        if !output.status.success() {
            // ssh-add reports problems on stderr; it never prints key material.
            return Err(broker_error(format!(
                "ssh-add refused the key: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            )));
        }
        Ok(())
    }
}

impl Drop for SshAgentBroker {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = std::fs::remove_file(&self.socket);
    }
}

fn broker_error(message: String) -> VaultError {
    VaultError::Backend(format!("ssh agent broker: {message}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ssh_keys::{SshKeyScope, SshKeyStore};
    use crate::store::{InMemorySecretStore, SecretStore};
    use anyhow::Result;
    use std::sync::Arc;

    #[test]
    fn agent_holds_the_keys_and_stops_on_drop() -> Result<()> {
        let store: Arc<dyn SecretStore> = Arc::new(InMemorySecretStore::new());
        let keys = SshKeyStore::new(store);
        let info = keys.generate(&SshKeyScope::Global)?;
        let private = keys.private_key(&SshKeyScope::Global.private_secret_name())?;

        // A short path: the default temp directory on macOS is too long for a Unix socket.
        let dir = tempfile::Builder::new().prefix("bsa").tempdir_in("/tmp")?;
        let socket = dir.path().join("a.sock");
        let broker = SshAgentBroker::start(&socket, &[private])?;

        let listed = Command::new(system_binary("ssh-add"))
            .arg("-l")
            .env("SSH_AUTH_SOCK", broker.socket())
            .output()?;
        let listing = String::from_utf8_lossy(&listed.stdout).into_owned();
        assert!(listed.status.success(), "ssh-add -l failed: {listing}");
        assert!(listing.contains(&info.fingerprint), "listing: {listing}");

        // The agent gives out public keys only.
        let public = Command::new(system_binary("ssh-add"))
            .arg("-L")
            .env("SSH_AUTH_SOCK", broker.socket())
            .output()?;
        let public = String::from_utf8_lossy(&public.stdout).into_owned();
        assert!(public.starts_with("ssh-ed25519 "));
        assert!(!public.contains("PRIVATE KEY"));

        drop(broker);
        assert!(!socket.exists(), "the socket is removed with the broker");
        Ok(())
    }
}
