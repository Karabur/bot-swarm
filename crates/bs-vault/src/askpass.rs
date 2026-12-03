//! Ephemeral Unix-socket `SUDO_ASKPASS` broker and client helper (`SEC-U3`, `SEC-S1`).
//!
//! # Who gets the password (review-3 S-M4)
//!
//! The socket path and the one-time nonce are in the turn's environment, so the agent can read
//! both. They cannot be what decides who receives the password. The broker checks the process
//! on the other end of the socket instead, with data the kernel gives and the agent cannot
//! change:
//!
//! 1. the peer's user (`getpeereid` / `SO_PEERCRED`) is the user that owns the broker;
//! 2. the peer's executable (by its pid from `LOCAL_PEEREPID` / `SO_PEERCRED`) is the askpass
//!    helper binary;
//! 3. the peer's parent is `/usr/bin/sudo` (by executable path, so a script named `sudo` does
//!    not pass);
//! 4. that `sudo` descends from the turn's root process ([`AskpassBroker::set_turn_root`]),
//!    so a `sudo` of another session or of the user does not pass.
//!
//! An agent that connects by itself fails 2 or 3. An agent that runs the helper itself fails
//! 3. What remains allowed is the purpose of the broker: `sudo -A` started by the turn gets the
//! password after the user approves, and the password goes to `sudo`, not to the agent. The
//! nonce stays as a second check that the client talks to this broker.
//!
//! The socket lives in a new private directory (`0700`, created exclusively) in the user's
//! temp directory, not directly in world-writable `/tmp`, so no other user can replace or
//! reach it.
//!
//! Limits: a pid read at connect time could in theory be reused before the check; the check
//! runs while the helper is blocked on the socket, so its process is alive. Platforms other
//! than macOS and Linux cannot read the process data, and the broker then refuses every client.

use crate::leases::SecretLeaseManager;
use crate::store::{SinkTarget, VaultError};
use bs_proto::SessionId;
use rand::rngs::OsRng;
use rand::{RngCore, TryRngCore};
use std::future::Future;
use std::io::{Read, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
use std::os::unix::net::UnixStream as StdUnixStream;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};
use tokio::task::JoinHandle;
use zeroize::Zeroizing;

/// Path of the `sudo` binary whose askpass helper may receive the password.
pub const SUDO_EXECUTABLE: &str = "/usr/bin/sudo";
/// How many ancestors of `sudo` are searched for the turn's root process.
const MAX_ANCESTRY_DEPTH: usize = 64;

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

/// Which process may receive the password: the askpass helper that `sudo` started.
#[derive(Debug, Clone)]
pub struct AskpassClientRule {
    /// Executable of the askpass helper (the connecting process), e.g. the `bot-swarm` binary
    /// run as `internal-askpass`.
    pub helper_exe: PathBuf,
    /// Executable of the helper's parent: [`SUDO_EXECUTABLE`] in production.
    pub parent_exe: PathBuf,
}

impl AskpassClientRule {
    /// The helper `helper_exe`, started by `/usr/bin/sudo`.
    pub fn sudo_helper(helper_exe: impl Into<PathBuf>) -> Self {
        Self {
            helper_exe: helper_exe.into(),
            parent_exe: PathBuf::from(SUDO_EXECUTABLE),
        }
    }
}

/// How a connecting client is checked.
#[derive(Debug, Clone)]
enum PeerCheck {
    /// The process rules of [`AskpassClientRule`] and the turn root.
    Process(AskpassClientRule),
    /// Protocol tests only: any process of the same user.
    #[cfg(test)]
    SameUserOnly,
}

/// Core-owned broker serving a single-use `SUDO_ASKPASS` secret over a private Unix socket.
pub struct AskpassBroker {
    socket_dir: PathBuf,
    socket_path: PathBuf,
    nonce: Zeroizing<String>,
    turn_root: Arc<AtomicU32>,
    task: Option<JoinHandle<()>>,
}

impl AskpassBroker {
    /// Creates a private `0700` directory in the user's temp directory, binds a `0600` socket in
    /// it, and spawns the broker task. Only a client that passes `rule` (and descends from the
    /// turn root set with [`Self::set_turn_root`]) receives the password.
    ///
    /// Must be called from within an active Tokio runtime.
    pub fn start(
        leases: Arc<SecretLeaseManager>,
        approver: Arc<dyn AskpassApprover>,
        session_id: SessionId,
        lease_placeholder: impl Into<String>,
        prompt_reason: impl Into<String>,
        rule: AskpassClientRule,
    ) -> Result<Self, VaultError> {
        Self::start_with_check(
            leases,
            approver,
            session_id,
            lease_placeholder.into(),
            prompt_reason.into(),
            PeerCheck::Process(rule),
        )
    }

    fn start_with_check(
        leases: Arc<SecretLeaseManager>,
        approver: Arc<dyn AskpassApprover>,
        session_id: SessionId,
        lease_placeholder: String,
        prompt_reason: String,
        check: PeerCheck,
    ) -> Result<Self, VaultError> {
        let mut dir_bytes = [0u8; 8];
        OsRng.unwrap_err().fill_bytes(&mut dir_bytes);
        let socket_dir =
            std::env::temp_dir().join(format!("bs-askpass-{}", hex::encode(dir_bytes)));
        // Created exclusively and private: no other user can have prepared or can enter it.
        std::fs::DirBuilder::new()
            .mode(0o700)
            .create(&socket_dir)
            .map_err(|err| {
                VaultError::Askpass(format!("failed to create the askpass directory: {err}"))
            })?;
        let owner_uid = std::fs::metadata(&socket_dir)
            .map_err(|err| VaultError::Askpass(format!("askpass directory: {err}")))?
            .uid();
        let socket_path = socket_dir.join("s.sock");
        let fail = |message: String| {
            let _ = std::fs::remove_dir_all(&socket_dir);
            VaultError::Askpass(message)
        };

        let mut nonce_bytes = [0u8; 16];
        OsRng.unwrap_err().fill_bytes(&mut nonce_bytes);
        let nonce = Zeroizing::new(hex::encode(nonce_bytes));

        let listener = UnixListener::bind(&socket_path)
            .map_err(|err| fail(format!("failed to bind askpass socket: {err}")))?;
        std::fs::set_permissions(&socket_path, std::fs::Permissions::from_mode(0o600)).map_err(
            |err| {
                fail(format!(
                    "failed to set 0600 permissions on askpass socket: {err}"
                ))
            },
        )?;

        let check = match check {
            PeerCheck::Process(rule) => PeerCheck::Process(AskpassClientRule {
                helper_exe: canonical(&rule.helper_exe),
                parent_exe: canonical(&rule.parent_exe),
            }),
            #[cfg(test)]
            other => other,
        };
        let turn_root = Arc::new(AtomicU32::new(0));
        let task_turn_root = Arc::clone(&turn_root);
        let task_nonce = nonce.clone();
        let nonce_consumed = Arc::new(AtomicBool::new(false));

        let task = tokio::spawn(async move {
            loop {
                match listener.accept().await {
                    Ok((mut stream, _addr)) => {
                        let root = task_turn_root.load(Ordering::SeqCst);
                        if let Err(reason) = verify_peer(&stream, owner_uid, &check, root) {
                            tracing::warn!(
                                session_id = %session_id,
                                reason = %reason,
                                "rejected askpass connection from an unexpected process"
                            );
                            let _ = write_err(&mut stream, "client not allowed").await;
                            continue;
                        }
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
            socket_dir,
            socket_path,
            nonce,
            turn_root,
            task: Some(task),
        })
    }

    /// Sets the turn's root process (the agent CLI the turn started). Only a `sudo` that
    /// descends from it may get the password. Until it is set, every client is refused.
    pub fn set_turn_root(&self, pid: u32) {
        self.turn_root.store(pid, Ordering::SeqCst);
    }

    /// Returns the path to the bound `0600` Unix domain socket (in a private `0700` directory).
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

    /// Stops the broker listener and removes the socket and its directory.
    pub fn shutdown(mut self) {
        self.cleanup();
    }

    fn cleanup(&mut self) {
        if let Some(handle) = self.task.take() {
            handle.abort();
        }
        let _ = std::fs::remove_file(&self.socket_path);
        let _ = std::fs::remove_dir(&self.socket_dir);
    }
}

fn canonical(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

/// Checks the process on the other end of `stream` (see the module documentation).
fn verify_peer(
    stream: &UnixStream,
    owner_uid: u32,
    check: &PeerCheck,
    turn_root: u32,
) -> Result<(), String> {
    let cred = stream
        .peer_cred()
        .map_err(|err| format!("no peer credentials: {err}"))?;
    if cred.uid() != owner_uid {
        return Err(format!("peer user {} is not the broker's user", cred.uid()));
    }
    // Outside tests the enum has one variant.
    #[allow(clippy::infallible_destructuring_match)]
    let rule = match check {
        PeerCheck::Process(rule) => rule,
        #[cfg(test)]
        PeerCheck::SameUserOnly => return Ok(()),
    };
    let pid = cred
        .pid()
        .and_then(|pid| u32::try_from(pid).ok())
        .ok_or("no peer pid")?;
    let helper = process_info::executable(pid).ok_or("peer executable unknown")?;
    if canonical(&helper) != rule.helper_exe {
        return Err(format!(
            "peer {} is not the askpass helper",
            helper.display()
        ));
    }
    let parent = process_info::parent_pid(pid).ok_or("peer parent unknown")?;
    let parent_exe = process_info::executable(parent).ok_or("parent executable unknown")?;
    if canonical(&parent_exe) != rule.parent_exe {
        return Err(format!(
            "the helper was started by {}, not {}",
            parent_exe.display(),
            rule.parent_exe.display()
        ));
    }
    if turn_root == 0 {
        return Err("the turn's root process is not set".to_owned());
    }
    let mut current = parent;
    for _ in 0..MAX_ANCESTRY_DEPTH {
        if current == turn_root {
            return Ok(());
        }
        match process_info::parent_pid(current) {
            Some(next) if next > 1 && next != current => current = next,
            _ => break,
        }
    }
    Err("the helper's parent does not descend from this turn".to_owned())
}

/// Parent pid and executable path of a process, from the kernel.
mod process_info {
    use std::path::PathBuf;

    /// The parent pid of `pid`, or `None` if the process is gone or the platform cannot tell.
    pub(super) fn parent_pid(pid: u32) -> Option<u32> {
        #[cfg(target_os = "macos")]
        {
            let pid = libc::c_int::try_from(pid).ok()?;
            // SAFETY: `proc_bsdinfo` is plain data; all-zero is a valid value.
            let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
            let size = libc::c_int::try_from(std::mem::size_of::<libc::proc_bsdinfo>()).ok()?;
            // SAFETY: the buffer is a valid, writable `proc_bsdinfo` of `size` bytes.
            let written = unsafe {
                libc::proc_pidinfo(
                    pid,
                    libc::PROC_PIDTBSDINFO,
                    0,
                    std::ptr::addr_of_mut!(info).cast(),
                    size,
                )
            };
            (written == size).then_some(info.pbi_ppid)
        }
        #[cfg(target_os = "linux")]
        {
            // Field 4 of /proc/<pid>/stat; the command name (field 2) may hold spaces.
            let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
            let rest = &stat[stat.rfind(')')? + 1..];
            rest.split_whitespace().nth(1)?.parse().ok()
        }
        #[cfg(not(any(target_os = "macos", target_os = "linux")))]
        {
            let _ = pid;
            None
        }
    }

    /// The executable path of `pid`.
    pub(super) fn executable(pid: u32) -> Option<PathBuf> {
        #[cfg(target_os = "macos")]
        {
            const PROC_PIDPATHINFO_MAXSIZE: usize = 4096;
            let pid = libc::c_int::try_from(pid).ok()?;
            let mut buf = vec![0u8; PROC_PIDPATHINFO_MAXSIZE];
            let len = u32::try_from(buf.len()).ok()?;
            // SAFETY: `buf` is a valid, writable buffer of `len` bytes.
            let written = unsafe { libc::proc_pidpath(pid, buf.as_mut_ptr().cast(), len) };
            let written = usize::try_from(written).ok().filter(|n| *n > 0)?;
            buf.truncate(written);
            use std::os::unix::ffi::OsStringExt;
            Some(PathBuf::from(std::ffi::OsString::from_vec(buf)))
        }
        #[cfg(target_os = "linux")]
        {
            std::fs::read_link(format!("/proc/{pid}/exe")).ok()
        }
        #[cfg(not(any(target_os = "macos", target_os = "linux")))]
        {
            let _ = pid;
            None
        }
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

    /// A broker that checks only the peer's user, for the wire-protocol tests that connect
    /// from the test process itself.
    fn start_same_user(
        leases: Arc<SecretLeaseManager>,
        approver: Arc<dyn AskpassApprover>,
        session_id: SessionId,
        lease_placeholder: &str,
        prompt_reason: &str,
    ) -> Result<AskpassBroker, VaultError> {
        AskpassBroker::start_with_check(
            leases,
            approver,
            session_id,
            lease_placeholder.to_owned(),
            prompt_reason.to_owned(),
            PeerCheck::SameUserOnly,
        )
    }

    fn sudo_lease(
        secret: &str,
    ) -> Result<(Arc<SecretLeaseManager>, SessionId, bs_proto::SecretLeaseId)> {
        let store = Arc::new(InMemorySecretStore::new());
        store.put_secret("sudo_default", Zeroizing::new(secret.to_owned()))?;
        let leases = Arc::new(SecretLeaseManager::new(store));
        let session_id = SessionId::new_ulid();
        let policy = SecretSinkPolicy {
            allow_sudo_askpass: true,
            ..SecretSinkPolicy::default()
        };
        let lease =
            leases.mint_lease(&session_id, "sudo_default", policy, Duration::from_secs(60))?;
        Ok((leases, session_id, lease))
    }

    /// Connects with `/usr/bin/nc -U`, started directly by this test process, sends the nonce,
    /// and returns what the broker answered.
    fn nc_exchange(socket: &Path, nonce: &str) -> Result<String> {
        use std::process::{Command, Stdio};
        let mut child = Command::new("/usr/bin/nc")
            .arg("-U")
            .arg(socket)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?;
        if let Some(mut stdin) = child.stdin.take() {
            stdin.write_all(format!("{nonce}\n").as_bytes())?;
        }
        let output = child.wait_with_output()?;
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    }

    /// Review-3 S-M4: the nonce alone is not enough. Only the helper executable, started by the
    /// expected parent, below the turn root, gets the password; the agent connecting itself
    /// (with the right nonce) gets nothing.
    #[tokio::test]
    async fn only_the_helper_started_by_the_expected_parent_below_the_turn_gets_the_password(
    ) -> Result<()> {
        let nc = Path::new("/usr/bin/nc");
        if !nc.exists() || cfg!(not(any(target_os = "macos", target_os = "linux"))) {
            eprintln!("skipping: /usr/bin/nc or process data not available");
            return Ok(());
        }
        let raw_pw = "sudo_pw_peer_checked_42";
        let (leases, session_id, lease) = sudo_lease(raw_pw)?;
        let approver: Arc<dyn AskpassApprover> = Arc::new(StaticApprover { allow: true });
        // Here the test process plays `sudo` and `nc` plays the askpass helper.
        let start = |rule: AskpassClientRule| {
            AskpassBroker::start(
                Arc::clone(&leases),
                Arc::clone(&approver),
                session_id.clone(),
                lease.as_str(),
                "sudo -A true",
                rule,
            )
        };
        let rule = AskpassClientRule {
            helper_exe: nc.to_path_buf(),
            parent_exe: std::env::current_exe()?,
        };

        // The agent itself connects with the right nonce: refused (wrong executable).
        let broker = start(rule.clone())?;
        broker.set_turn_root(std::process::id());
        let mut direct = UnixStream::connect(broker.socket_path()).await;
        if let Err(err) = &direct {
            if err.kind() == std::io::ErrorKind::PermissionDenied {
                eprintln!("skipping: an outer sandbox blocks Unix socket connects");
                return Ok(());
            }
        }
        let stream = direct.as_mut().map_err(|e| anyhow::anyhow!("{e}"))?;
        stream
            .write_all(format!("{}\n", broker.nonce()).as_bytes())
            .await?;
        let mut answer = String::new();
        stream.read_to_string(&mut answer).await?;
        assert_eq!(answer, "ERR client not allowed\n");

        // The turn root is not set yet on a new broker: refused.
        let unset = start(rule.clone())?;
        let (path, nonce) = (unset.socket_path().to_path_buf(), unset.nonce().to_owned());
        let answer = tokio::task::spawn_blocking(move || nc_exchange(&path, &nonce)).await??;
        assert_eq!(answer, "ERR client not allowed\n");

        // The right helper, but its parent is not the expected one: refused.
        let wrong_parent = start(AskpassClientRule::sudo_helper(nc))?;
        wrong_parent.set_turn_root(std::process::id());
        let (path, nonce) = (
            wrong_parent.socket_path().to_path_buf(),
            wrong_parent.nonce().to_owned(),
        );
        let answer = tokio::task::spawn_blocking(move || nc_exchange(&path, &nonce)).await??;
        assert_eq!(answer, "ERR client not allowed\n");

        // Another turn's root: refused.
        let mut other = std::process::Command::new("/bin/sleep").arg("30").spawn()?;
        let other_turn = start(rule.clone())?;
        other_turn.set_turn_root(other.id());
        let (path, nonce) = (
            other_turn.socket_path().to_path_buf(),
            other_turn.nonce().to_owned(),
        );
        let answer = tokio::task::spawn_blocking(move || nc_exchange(&path, &nonce)).await??;
        let _ = other.kill();
        let _ = other.wait();
        assert_eq!(answer, "ERR client not allowed\n");

        // The helper, started by the expected parent, below this turn: gets the password.
        let (path, nonce) = (
            broker.socket_path().to_path_buf(),
            broker.nonce().to_owned(),
        );
        let answer = tokio::task::spawn_blocking(move || nc_exchange(&path, &nonce)).await??;
        assert_eq!(answer, format!("OK {raw_pw}\n"));
        Ok(())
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
        let broker = start_same_user(
            Arc::clone(&leases),
            Arc::clone(&approver),
            session_id.clone(),
            lease.as_str(),
            "sudo -A apt-get update",
        )?;

        let sock_str = broker.socket_path().display().to_string();
        assert!(
            sock_str.len() < 104,
            "socket path exceeded SUN_LEN: {sock_str}"
        );
        // Review-3 S-M4: the socket is in a new private directory, not directly in /tmp.
        let dir = broker.socket_path().parent().expect("socket dir");
        assert_ne!(dir, Path::new("/tmp"));
        assert!(dir.starts_with(std::env::temp_dir()));
        assert_eq!(std::fs::metadata(dir)?.permissions().mode() & 0o777, 0o700);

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
        let broker = start_same_user(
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
        let broker = start_same_user(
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
