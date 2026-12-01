//! Local `0600` Unix-socket & generic-stream admin IPC (`status`, `pair`, `unseal`, `pause`/`resume`) (`T8.2`).

use crate::daemon::{HeadlessNodeRuntime, NodeStatusReport};
use anyhow::{Context, Result};
use bs_storage::AppPaths;
use bs_vault::VaultLockState;
use serde::{Deserialize, Serialize};
use std::fs;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};
#[cfg(unix)]
use tokio::net::{UnixListener, UnixStream};

/// Request sent over `~/.bot-swarm/run/admin.sock` to the running `bot-swarm-daemon`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case")]
pub enum AdminRequest {
    Status,
    Pair { host: String, port: u16 },
    Unseal { passphrase: String },
    Pause,
    Resume,
}

/// Response returned by [`handle_admin_stream`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum AdminResponse {
    Status(NodeStatusReport),
    Pair {
        uri: String,
        banner: String,
        expires_at_ms: i64,
    },
    Unseal {
        ok: bool,
        lock_state: VaultLockState,
        #[serde(default)]
        error: Option<String>,
    },
    Paused {
        paused: bool,
    },
    Error {
        message: String,
    },
}

/// Returns the default admin Unix socket path (`<home>/run/admin.sock`).
pub fn admin_socket_path(paths: &AppPaths) -> PathBuf {
    paths.home_dir().join("run").join("admin.sock")
}

/// Binds a `0600`-protected Unix domain socket listener at `socket_path`.
#[cfg(unix)]
pub fn bind_admin_uds_listener(socket_path: &Path) -> Result<UnixListener> {
    if let Some(parent) = socket_path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent).with_context(|| {
                format!("failed to create admin socket dir {}", parent.display())
            })?;
            let _ = fs::set_permissions(parent, fs::Permissions::from_mode(0o700));
        }
    }
    if socket_path.exists() {
        let _ = fs::remove_file(socket_path);
    }

    let listener = UnixListener::bind(socket_path)
        .with_context(|| format!("failed to bind admin socket {}", socket_path.display()))?;
    fs::set_permissions(socket_path, fs::Permissions::from_mode(0o600)).with_context(|| {
        format!(
            "failed to set 0600 permissions on {}",
            socket_path.display()
        )
    })?;
    Ok(listener)
}

/// Processes a single newline-delimited [`AdminRequest`] over any `AsyncRead + AsyncWrite + Unpin` stream.
pub async fn handle_admin_stream<S>(stream: S, runtime: &HeadlessNodeRuntime) -> Result<()>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let (read_half, mut write_half) = tokio::io::split(stream);
    let mut reader = BufReader::new(read_half);
    let mut line = String::new();
    let n = reader.read_line(&mut line).await?;
    if n == 0 {
        return Ok(());
    }

    let resp = match serde_json::from_str::<AdminRequest>(line.trim()) {
        Ok(req) => dispatch_admin_request(req, runtime).await,
        Err(err) => AdminResponse::Error {
            message: format!("invalid admin request JSON: {err}"),
        },
    };

    let mut out = serde_json::to_vec(&resp)?;
    out.push(b'\n');
    write_half.write_all(&out).await?;
    write_half.flush().await?;
    Ok(())
}

/// Dispatches an [`AdminRequest`] against `runtime`.
pub async fn dispatch_admin_request(
    req: AdminRequest,
    runtime: &HeadlessNodeRuntime,
) -> AdminResponse {
    match req {
        AdminRequest::Status => match runtime.status_report().await {
            Ok(report) => AdminResponse::Status(report),
            Err(err) => AdminResponse::Error {
                message: err.to_string(),
            },
        },
        AdminRequest::Pair { host, port } => {
            let ticket = runtime.issue_pairing_ticket(&host, port);
            AdminResponse::Pair {
                uri: ticket.to_uri(),
                banner: ticket.render_pairing_banner(),
                expires_at_ms: ticket.expires_at_ms,
            }
        }
        AdminRequest::Unseal { passphrase } => {
            let res = runtime.vault().unseal(&passphrase);
            let lock_state = runtime
                .vault()
                .lock_state()
                .unwrap_or(VaultLockState::Locked);
            match res {
                Ok(()) => AdminResponse::Unseal {
                    ok: true,
                    lock_state,
                    error: None,
                },
                Err(err) => AdminResponse::Unseal {
                    ok: false,
                    lock_state,
                    error: Some(err.to_string()),
                },
            }
        }
        AdminRequest::Pause => {
            runtime.set_paused(true);
            AdminResponse::Paused { paused: true }
        }
        AdminRequest::Resume => {
            runtime.set_paused(false);
            AdminResponse::Paused { paused: false }
        }
    }
}

/// Sends an [`AdminRequest`] over any `AsyncRead + AsyncWrite + Unpin` stream and reads [`AdminResponse`].
pub async fn send_admin_request<S>(stream: S, req: &AdminRequest) -> Result<AdminResponse>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let (read_half, mut write_half) = tokio::io::split(stream);
    let mut payload = serde_json::to_vec(req)?;
    payload.push(b'\n');
    write_half.write_all(&payload).await?;
    write_half.flush().await?;

    let mut reader = BufReader::new(read_half);
    let mut line = String::new();
    let n = reader.read_line(&mut line).await?;
    anyhow::ensure!(n > 0, "admin socket closed before sending response");
    Ok(serde_json::from_str(line.trim())?)
}

/// Connects to the local `admin.sock` and executes `req`.
#[cfg(unix)]
pub async fn query_admin_uds(socket_path: &Path, req: &AdminRequest) -> Result<AdminResponse> {
    let stream = UnixStream::connect(socket_path)
        .await
        .with_context(|| format!("failed to connect to {}", socket_path.display()))?;
    send_admin_request(stream, req).await
}
