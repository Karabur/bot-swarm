//! Ephemeral `0600` Unix-socket `SUDO_ASKPASS` broker and client helper (`SEC-U3`, `SEC-S1`).

use crate::leases::SecretLeaseManager;
use crate::store::{SinkTarget, VaultError};
use bs_proto::SessionId;
use rand::rngs::OsRng;
use rand::RngCore;
use std::future::Future;
use std::io::{Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixStream as StdUnixStream;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixListener;
use tokio::task::JoinHandle;
use zeroize::Zeroizing;

/// Environment variable carrying the `0600` Unix domain socket path for askpass.
pub const ENV_ASKPASS_SOCK: &str = "BS_ASKPASS_SOCK";

/// Environment variable carrying the 1-time authentication nonce for askpass.
pub const ENV_ASKPASS_NONCE: &str = "BS_ASKPASS_NONCE";

const MAX_AUTH_LINE_BYTES: usize = 256;
const MAX_RESPONSE_BYTES: usize = 4096;
const SOCKET_IO_TIMEOUT: Duration = Duration::from_secs(5);

/// Object-safe boxed future returned by [`AskpassApprover::approve`].
pub type AskpassBoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Asynchronous approval callback invoked before releasing a `SUDO_ASKPASS` secret.
pub trait AskpassApprover: Send + Sync {
    /// Requests user/policy approval to supply `secret_name` for `session_id`.
    fn approve<'a>(
        &'a self,
        session_id: &'a SessionId,
        secret_name: &'a str,
        prompt_reason: &'a str,
    ) -> AskpassBoxFuture<'a, Result<bool, VaultError>>;
}

/// Core-owned broker serving a single-use `SUDO_ASKPASS` secret over a `0600` Unix socket.
pub struct AskpassBroker {
    socket_path: PathBuf,
    nonce: Zeroizing<String>,
    task: Option<JoinHandle<()>>,
}

impl AskpassBroker {
    /// Binds `/tmp/bs-askpass-<random>.sock` with `0600` permissions and spawns the broker task.
    ///
    /// Must be called from within an active Tokio runtime.
    pub fn start(
        leases: Arc<SecretLeaseManager>,
        approver: Arc<dyn AskpassApprover>,
        session_id: SessionId,
        lease_placeholder: impl Into<String>,
        prompt_reason: impl Into<String>,
    ) -> Result<Self, VaultError> {
        let mut sock_bytes = [0u8; 8];
        OsRng.fill_bytes(&mut sock_bytes);
        let socket_path =
            PathBuf::from(format!("/tmp/bs-askpass-{}.sock", hex::encode(sock_bytes)));

        let mut nonce_bytes = [0u8; 16];
        OsRng.fill_bytes(&mut nonce_bytes);
        let nonce = Zeroizing::new(hex::encode(nonce_bytes));

        if socket_path.exists() {
            let _ = std::fs::remove_file(&socket_path);
        }

        let listener = UnixListener::bind(&socket_path)
            .map_err(|err| VaultError::Askpass(format!("failed to bind askpass socket: {err}")))?;

        if let Err(err) =
            std::fs::set_permissions(&socket_path, std::fs::Permissions::from_mode(0o600))
        {
            let _ = std::fs::remove_file(&socket_path);
            return Err(VaultError::Askpass(format!(
                "failed to set 0600 permissions on askpass socket: {err}"
            )));
        }

        let lease_placeholder = lease_placeholder.into();
        let prompt_reason = prompt_reason.into();
        let task_nonce = nonce.clone();
        let nonce_consumed = Arc::new(AtomicBool::new(false));

        let task = tokio::spawn(async move {
            loop {
                match listener.accept().await {
                    Ok((stream, _addr)) => {
                        let leases = Arc::clone(&leases);
                        let approver = Arc::clone(&approver);
                        let session_id = session_id.clone();
                        let lease_placeholder = lease_placeholder.clone();
                        let prompt_reason = prompt_reason.clone();
                        let expected_nonce = task_nonce.clone();
                        let consumed = Arc::clone(&nonce_consumed);

                        tokio::spawn(async move {
                            handle_client(
                                stream,
                                leases,
                                approver,
                                session_id,
                                lease_placeholder,
                                prompt_reason,
                                expected_nonce,
                                consumed,
                            )
                            .await;
                        });
                    }
                    Err(err) => {
                        tracing::debug!(error = %err, "askpass UnixListener accept loop exiting");
                        break;
                    }
                }
            }
        });

        tracing::debug!(socket = %socket_path.display(), "started askpass broker");

        Ok(Self {
            socket_path,
            nonce,
            task: Some(task),
        })
    }

    /// Returns the path to the bound `0600` Unix domain socket.
    pub fn socket_path(&self) -> &Path {
        &self.socket_path
    }

    /// Returns the 1-time random authentication nonce expected by this broker.
    pub fn nonce(&self) -> &str {
        self.nonce.as_str()
    }

    /// Returns the environment variable pairs needed by `bot-swarm internal-askpass`.
    pub fn env_vars(&self) -> [(&'static str, String); 2] {
        [
            (ENV_ASKPASS_SOCK, self.socket_path.display().to_string()),
            (ENV_ASKPASS_NONCE, self.nonce.as_str().to_owned()),
        ]
    }

    /// Stops the broker listener and removes the socket file.
    pub fn shutdown(mut self) {
        self.cleanup();
    }

    fn cleanup(&mut self) {
        if let Some(handle) = self.task.take() {
            handle.abort();
        }
        let _ = std::fs::remove_file(&self.socket_path);
    }
}

impl Drop for AskpassBroker {
    fn drop(&mut self) {
        self.cleanup();
    }
}

#[allow(clippy::too_many_arguments)]
async fn handle_client<S>(
    stream: S,
    leases: Arc<SecretLeaseManager>,
    approver: Arc<dyn AskpassApprover>,
    session_id: SessionId,
    lease_placeholder: String,
    prompt_reason: String,
    expected_nonce: Zeroizing<String>,
    nonce_consumed: Arc<AtomicBool>,
) where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    let (read_half, mut write_half) = tokio::io::split(stream);
    let mut reader = BufReader::new(read_half);
    let mut auth_line = Zeroizing::new(String::new());

    let read_res = tokio::time::timeout(
        SOCKET_IO_TIMEOUT,
        (&mut reader)
            .take(MAX_AUTH_LINE_BYTES as u64)
            .read_line(&mut auth_line),
    )
    .await;

    let Ok(Ok(n)) = read_res else {
        let _ = write_err(&mut write_half, "auth read failed").await;
        return;
    };
    if n == 0 {
        let _ = write_err(&mut write_half, "missing nonce").await;
        return;
    }

    let submitted = auth_line.trim_end_matches(['\r', '\n']);
    if !constant_time_eq(submitted.as_bytes(), expected_nonce.as_bytes()) {
        tracing::warn!(session_id = %session_id, "rejected askpass connection with invalid nonce");
        let _ = write_err(&mut write_half, "invalid nonce").await;
        return;
    }

    if nonce_consumed.swap(true, Ordering::SeqCst) {
        tracing::warn!(session_id = %session_id, "rejected askpass connection attempting nonce replay");
        let _ = write_err(&mut write_half, "nonce already used").await;
        return;
    }

    let secret_name = match parse_secret_name_from_placeholder(&lease_placeholder) {
        Ok(name) => name,
        Err(_) => {
            let _ = write_err(&mut write_half, "invalid lease").await;
            return;
        }
    };

    let secret =
        match leases.resolve_for_sink(&lease_placeholder, &session_id, &SinkTarget::SudoAskpass) {
            Ok(secret) => secret,
            Err(err) => {
                tracing::warn!(
                    session_id = %session_id,
                    secret_name = %secret_name,
                    error = %err,
                    "askpass lease resolution denied"
                );
                let _ = write_err(&mut write_half, "policy denied").await;
                return;
            }
        };

    match approver
        .approve(&session_id, secret_name, &prompt_reason)
        .await
    {
        Ok(true) => {
            let mut frame = Zeroizing::new(Vec::with_capacity(4 + secret.len()));
            frame.extend_from_slice(b"OK ");
            frame.extend_from_slice(secret.as_bytes());
            frame.push(b'\n');
            let _ = tokio::time::timeout(SOCKET_IO_TIMEOUT, write_half.write_all(&frame)).await;
            let _ = write_half.flush().await;
            let _ = write_half.shutdown().await;
        }
        Ok(false) => {
            tracing::info!(
                session_id = %session_id,
                secret_name = %secret_name,
                "askpass request rejected by approver"
            );
            let _ = write_err(&mut write_half, "rejected").await;
        }
        Err(err) => {
            tracing::warn!(
                session_id = %session_id,
                secret_name = %secret_name,
                error = %err,
                "askpass approver returned error"
            );
            let _ = write_err(&mut write_half, "approver error").await;
        }
    }
}

async fn write_err<W>(write_half: &mut W, reason: &str) -> std::io::Result<()>
where
    W: tokio::io::AsyncWrite + Unpin,
{
    let msg = format!("ERR {reason}\n");
    write_half.write_all(msg.as_bytes()).await?;
    write_half.flush().await?;
    write_half.shutdown().await
}

fn parse_secret_name_from_placeholder(placeholder: &str) -> Result<&str, VaultError> {
    let inner = placeholder
        .strip_prefix("{{BS_SECRET:")
        .and_then(|s| s.strip_suffix("}}"))
        .ok_or(VaultError::LeaseNotFound)?;
    let (name, token) = inner.split_once(':').ok_or(VaultError::LeaseNotFound)?;
    if name.is_empty() || token.is_empty() {
        return Err(VaultError::LeaseNotFound);
    }
    Ok(name)
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

/// Synchronous `SUDO_ASKPASS` helper reading `BS_ASKPASS_SOCK` and `BS_ASKPASS_NONCE`
/// from the environment, writing the secret line to `out`, and zeroizing buffers immediately.
pub fn run_askpass_client_from_env(out: &mut impl Write) -> Result<(), VaultError> {
    let sock_path = std::env::var(ENV_ASKPASS_SOCK).map_err(|_| {
        VaultError::Askpass(format!("missing {ENV_ASKPASS_SOCK} environment variable"))
    })?;
    let nonce = Zeroizing::new(std::env::var(ENV_ASKPASS_NONCE).map_err(|_| {
        VaultError::Askpass(format!("missing {ENV_ASKPASS_NONCE} environment variable"))
    })?);
    run_askpass_client_with_params(Path::new(&sock_path), nonce.as_str(), out)
}

/// Connects to `socket_path`, authenticates with `nonce`, streams the secret line to `out`,
/// and zeroizes all secret buffers immediately.
pub fn run_askpass_client_with_params(
    socket_path: &Path,
    nonce: &str,
    out: &mut impl Write,
) -> Result<(), VaultError> {
    let mut stream = StdUnixStream::connect(socket_path).map_err(|err| {
        VaultError::Askpass(format!("failed to connect to askpass socket: {err}"))
    })?;
    let _ = stream.set_read_timeout(Some(SOCKET_IO_TIMEOUT));
    let _ = stream.set_write_timeout(Some(SOCKET_IO_TIMEOUT));
    exchange_askpass_blocking(&mut stream, nonce, out)
}

fn exchange_askpass_blocking(
    stream: &mut (impl Read + Write),
    nonce: &str,
    out: &mut impl Write,
) -> Result<(), VaultError> {
    let auth = Zeroizing::new(format!("{nonce}\n"));
    stream
        .write_all(auth.as_bytes())
        .map_err(|err| VaultError::Askpass(format!("failed to write askpass nonce: {err}")))?;
    stream
        .flush()
        .map_err(|err| VaultError::Askpass(format!("failed to flush askpass nonce: {err}")))?;

    let mut response = Zeroizing::new(Vec::new());
    stream
        .take(MAX_RESPONSE_BYTES as u64)
        .read_to_end(&mut response)
        .map_err(|err| VaultError::Askpass(format!("failed to read askpass response: {err}")))?;
    parse_askpass_response(&response, out)
}

fn parse_askpass_response(response: &[u8], out: &mut impl Write) -> Result<(), VaultError> {
    if let Some(secret_line) = response.strip_prefix(b"OK ") {
        if secret_line.is_empty() {
            return Err(VaultError::Askpass("empty secret payload".to_owned()));
        }
        out.write_all(secret_line)
            .map_err(|err| VaultError::Askpass(format!("failed to write secret output: {err}")))?;
        out.flush()
            .map_err(|err| VaultError::Askpass(format!("failed to flush secret output: {err}")))?;
        return Ok(());
    }

    if let Some(err_payload) = response.strip_prefix(b"ERR ") {
        let reason = String::from_utf8_lossy(err_payload).trim().to_owned();
        if reason == "rejected" {
            return Err(VaultError::AskpassRejected);
        }
        return Err(VaultError::Askpass(reason));
    }

    Err(VaultError::Askpass(
        "malformed or empty response from askpass broker".to_owned(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::{InMemorySecretStore, SecretSinkPolicy, SecretStore};
    use anyhow::Result;

    struct StaticApprover {
        allow: bool,
    }

    impl AskpassApprover for StaticApprover {
        fn approve<'a>(
            &'a self,
            _session_id: &'a SessionId,
            _secret_name: &'a str,
            _prompt_reason: &'a str,
        ) -> AskpassBoxFuture<'a, Result<bool, VaultError>> {
            let allow = self.allow;
            Box::pin(async move { Ok(allow) })
        }
    }

    fn is_sandbox_connect_blocked(res: &Result<(), VaultError>) -> bool {
        matches!(res, Err(VaultError::Askpass(msg)) if msg.contains("Operation not permitted"))
    }

    #[allow(clippy::too_many_arguments)]
    async fn exchange_over_duplex(
        leases: Arc<SecretLeaseManager>,
        approver: Arc<dyn AskpassApprover>,
        session_id: SessionId,
        lease_placeholder: String,
        prompt_reason: &str,
        expected_nonce: &str,
        nonce_consumed: Arc<AtomicBool>,
        submitted_nonce: &str,
    ) -> (Result<(), VaultError>, Vec<u8>) {
        let (mut client_io, server_io) = tokio::io::duplex(4096);
        let reason_owned = prompt_reason.to_owned();
        let expected = Zeroizing::new(expected_nonce.to_owned());
        let server_task = tokio::spawn(async move {
            handle_client(
                server_io,
                leases,
                approver,
                session_id,
                lease_placeholder,
                reason_owned,
                expected,
                nonce_consumed,
            )
            .await;
        });

        let auth = Zeroizing::new(format!("{submitted_nonce}\n"));
        let _ = client_io.write_all(auth.as_bytes()).await;
        let _ = client_io.flush().await;

        let mut response = Zeroizing::new(Vec::new());
        let _ = client_io.read_to_end(&mut response).await;
        let _ = server_task.await;

        let mut out = Vec::new();
        let res = parse_askpass_response(&response, &mut out);
        (res, out)
    }

    #[tokio::test]
    async fn approved_askpass_delivers_secret_over_0600_socket_without_secret_in_env() -> Result<()>
    {
        let store = Arc::new(InMemorySecretStore::new());
        let raw_pw = "sudo_secret_hunter2!";
        store.put_secret("sudo_default", Zeroizing::new(raw_pw.to_owned()))?;
        let leases = Arc::new(SecretLeaseManager::new(store));
        let session_id = SessionId::new_ulid();
        let policy = SecretSinkPolicy {
            allowed_domains: vec![],
            allow_sudo_askpass: true,
            allow_ssh_key: false,
            require_per_use_approval: true,
        };
        let lease = leases.mint_lease_approved(
            &session_id,
            "sudo_default",
            policy,
            Duration::from_secs(60),
            crate::PerUseApproval::granted(&session_id, "sudo_default", "test"),
        )?;

        let approver: Arc<dyn AskpassApprover> = Arc::new(StaticApprover { allow: true });
        let broker = AskpassBroker::start(
            Arc::clone(&leases),
            Arc::clone(&approver),
            session_id.clone(),
            lease.as_str(),
            "sudo -A apt-get update",
        )?;

        let sock_str = broker.socket_path().display().to_string();
        assert!(sock_str.starts_with("/tmp/bs-askpass-"));
        assert!(
            sock_str.len() < 104,
            "socket path exceeded SUN_LEN: {sock_str}"
        );

        let mode = std::fs::metadata(broker.socket_path())?
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600);

        let envs = broker.env_vars();
        for (k, v) in &envs {
            assert!(!v.contains(raw_pw), "env {k} must never contain raw secret");
        }

        for (k, v) in &envs {
            std::env::set_var(k, v);
        }
        let client_res = tokio::task::spawn_blocking(|| {
            let mut out = Vec::new();
            let res = run_askpass_client_from_env(&mut out);
            (res, out)
        })
        .await?;
        std::env::remove_var(ENV_ASKPASS_SOCK);
        std::env::remove_var(ENV_ASKPASS_NONCE);

        let (res, out) = if is_sandbox_connect_blocked(&client_res.0) {
            // Outer macOS Seatbelt sandbox blocks UnixStream::connect; verify identical wire protocol via duplex.
            let consumed = Arc::new(AtomicBool::new(false));
            let first = exchange_over_duplex(
                Arc::clone(&leases),
                Arc::clone(&approver),
                session_id.clone(),
                lease.as_str().to_owned(),
                "sudo -A apt-get update",
                broker.nonce(),
                Arc::clone(&consumed),
                broker.nonce(),
            )
            .await;
            let replay = exchange_over_duplex(
                Arc::clone(&leases),
                Arc::clone(&approver),
                session_id,
                lease.as_str().to_owned(),
                "sudo -A apt-get update",
                broker.nonce(),
                consumed,
                broker.nonce(),
            )
            .await;
            assert!(
                matches!(replay.0, Err(VaultError::Askpass(ref m)) if m == "nonce already used")
            );
            assert!(replay.1.is_empty());
            first
        } else {
            let sock_path = broker.socket_path().to_path_buf();
            let nonce = broker.nonce().to_owned();
            let replay = tokio::task::spawn_blocking(move || {
                let mut out = Vec::new();
                let res = run_askpass_client_with_params(&sock_path, &nonce, &mut out);
                (res, out)
            })
            .await?;
            assert!(matches!(replay.0, Err(VaultError::Askpass(_))));
            assert!(replay.1.is_empty());
            client_res
        };

        res?;
        assert_eq!(String::from_utf8(out)?, format!("{raw_pw}\n"));

        let sock_copy = broker.socket_path().to_path_buf();
        broker.shutdown();
        assert!(!sock_copy.exists());
        Ok(())
    }

    #[tokio::test]
    async fn rejected_approval_returns_error_and_writes_nothing() -> Result<()> {
        let store = Arc::new(InMemorySecretStore::new());
        store.put_secret("sudo_default", Zeroizing::new("sudo_pw_denied".to_owned()))?;
        let leases = Arc::new(SecretLeaseManager::new(store));
        let session_id = SessionId::new_ulid();
        let policy = SecretSinkPolicy {
            allowed_domains: vec![],
            allow_sudo_askpass: true,
            allow_ssh_key: false,
            require_per_use_approval: true,
        };
        let lease = leases.mint_lease_approved(
            &session_id,
            "sudo_default",
            policy,
            Duration::from_secs(60),
            crate::PerUseApproval::granted(&session_id, "sudo_default", "test"),
        )?;

        let approver: Arc<dyn AskpassApprover> = Arc::new(StaticApprover { allow: false });
        let broker = AskpassBroker::start(
            Arc::clone(&leases),
            Arc::clone(&approver),
            session_id.clone(),
            lease.as_str(),
            "sudo -A whoami",
        )?;

        let sock_path = broker.socket_path().to_path_buf();
        let nonce = broker.nonce().to_owned();
        let first_try = tokio::task::spawn_blocking(move || {
            let mut out = Vec::new();
            let res = run_askpass_client_with_params(&sock_path, &nonce, &mut out);
            (res, out)
        })
        .await?;

        let (res, out) = if is_sandbox_connect_blocked(&first_try.0) {
            exchange_over_duplex(
                leases,
                approver,
                session_id,
                lease.as_str().to_owned(),
                "sudo -A whoami",
                broker.nonce(),
                Arc::new(AtomicBool::new(false)),
                broker.nonce(),
            )
            .await
        } else {
            first_try
        };

        assert!(matches!(res, Err(VaultError::AskpassRejected)));
        assert!(out.is_empty(), "rejected request must write zero bytes");
        Ok(())
    }

    #[tokio::test]
    async fn wrong_nonce_and_disallowed_sudo_sink_are_rejected() -> Result<()> {
        let store = Arc::new(InMemorySecretStore::new());
        store.put_secret("api_only", Zeroizing::new("api_secret_value".to_owned()))?;
        let leases = Arc::new(SecretLeaseManager::new(store));
        let session_id = SessionId::new_ulid();

        let policy = SecretSinkPolicy {
            allowed_domains: vec!["api.example.com".to_owned()],
            allow_sudo_askpass: false,
            allow_ssh_key: false,
            require_per_use_approval: false,
        };
        let lease = leases.mint_lease(&session_id, "api_only", policy, Duration::from_secs(60))?;

        let approver: Arc<dyn AskpassApprover> = Arc::new(StaticApprover { allow: true });
        let broker = AskpassBroker::start(
            Arc::clone(&leases),
            Arc::clone(&approver),
            session_id.clone(),
            lease.as_str(),
            "sudo -A id",
        )?;

        let sock_path = broker.socket_path().to_path_buf();
        let first_wrong = tokio::task::spawn_blocking(move || {
            let mut out = Vec::new();
            let res = run_askpass_client_with_params(&sock_path, "deadbeef00000000", &mut out);
            (res, out)
        })
        .await?;

        if is_sandbox_connect_blocked(&first_wrong.0) {
            let consumed = Arc::new(AtomicBool::new(false));
            let (wrong_res, wrong_out) = exchange_over_duplex(
                Arc::clone(&leases),
                Arc::clone(&approver),
                session_id.clone(),
                lease.as_str().to_owned(),
                "sudo -A id",
                broker.nonce(),
                Arc::clone(&consumed),
                "deadbeef00000000",
            )
            .await;
            assert!(matches!(&wrong_res, Err(VaultError::Askpass(msg)) if msg == "invalid nonce"));
            assert!(wrong_out.is_empty());

            let (policy_res, policy_out) = exchange_over_duplex(
                leases,
                approver,
                session_id,
                lease.as_str().to_owned(),
                "sudo -A id",
                broker.nonce(),
                consumed,
                broker.nonce(),
            )
            .await;
            assert!(matches!(&policy_res, Err(VaultError::Askpass(msg)) if msg == "policy denied"));
            assert!(policy_out.is_empty());
        } else {
            assert!(
                matches!(&first_wrong.0, Err(VaultError::Askpass(msg)) if msg == "invalid nonce"),
                "expected invalid nonce error, got {:?}",
                first_wrong.0
            );
            assert!(first_wrong.1.is_empty());

            let sock_path = broker.socket_path().to_path_buf();
            let valid_nonce = broker.nonce().to_owned();
            let (policy_res, policy_out) = tokio::task::spawn_blocking(move || {
                let mut out = Vec::new();
                let res = run_askpass_client_with_params(&sock_path, &valid_nonce, &mut out);
                (res, out)
            })
            .await?;
            assert!(
                matches!(&policy_res, Err(VaultError::Askpass(msg)) if msg == "policy denied"),
                "expected policy denied error, got {policy_res:?}"
            );
            assert!(policy_out.is_empty());
        }

        Ok(())
    }
}
