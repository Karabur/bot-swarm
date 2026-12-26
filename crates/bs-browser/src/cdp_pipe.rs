//! Chrome DevTools Protocol client over `--remote-debugging-pipe` (inherited FDs 3 & 4).
//!
//! Zero TCP port and zero Unix socket are opened for CDP, so neither a Bot process nor a
//! DNS-rebinding web page can ever reach DevTools. Uses non-blocking `AsyncFd` over POSIX pipes
//! with bounded frame buffers, write timeouts, RAII pending-call cleanup, and safe PGID
//! tracking so shutdown cancels immediately without leaking FDs or killing reused PGIDs.

use std::collections::HashMap;
use std::io::{Read, Write};
use std::os::unix::io::{FromRawFd, IntoRawFd, OwnedFd};
use std::process::Stdio;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use serde_json::{json, Value};
use tokio::io::unix::AsyncFd;
use tokio::process::{Child, Command};
use tokio::sync::{broadcast, oneshot, Mutex};
use tokio::task::JoinHandle;

use crate::error::{BrowserError, Result};
use crate::sandbox::BrowserSandboxCommand;

const CDP_CALL_TIMEOUT: Duration = Duration::from_secs(10);
/// Hard cap on any single incoming CDP JSON frame (64 MiB) to prevent OOM DoS by a compromised browser.
const MAX_CDP_FRAME_BYTES: usize = 64 * 1024 * 1024;

/// Serializes FD 3 & 4 reservation around `Command::spawn()` so Rust's internal `O_CLOEXEC`
/// exec-error pipe never lands on FD 3 or FD 4 (which `--remote-debugging-pipe` claims).
static SPAWN_FD_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

struct ReservedLowFds(Vec<libc::c_int>);

impl ReservedLowFds {
    /// Temporarily occupies any free FD in `3..=4` with `/dev/null` (`FD_CLOEXEC`) until dropped.
    fn reserve_3_and_4() -> Result<Self> {
        let mut guard = Self(Vec::new());
        for target in [3 as libc::c_int, 4 as libc::c_int] {
            let is_open = unsafe { libc::fcntl(target, libc::F_GETFD) } >= 0;
            if !is_open {
                let null_path = c"/dev/null";
                let fd =
                    unsafe { libc::open(null_path.as_ptr(), libc::O_RDONLY | libc::O_CLOEXEC) };
                if fd < 0 {
                    return Err(BrowserError::Io(std::io::Error::last_os_error()));
                }
                if fd == target {
                    guard.0.push(fd);
                } else {
                    if unsafe { libc::dup2(fd, target) } < 0 {
                        let err = std::io::Error::last_os_error();
                        unsafe {
                            let _ = libc::close(fd);
                        }
                        return Err(BrowserError::Io(err));
                    }
                    unsafe {
                        let _ = libc::fcntl(target, libc::F_SETFD, libc::FD_CLOEXEC);
                        let _ = libc::close(fd);
                    }
                    guard.0.push(target);
                }
            }
        }
        Ok(guard)
    }
}

impl Drop for ReservedLowFds {
    fn drop(&mut self) {
        for &fd in &self.0 {
            unsafe {
                let _ = libc::close(fd);
            }
        }
    }
}

/// Incoming CDP event emitted by Chromium.
#[derive(Debug, Clone)]
pub struct CdpEvent {
    pub method: String,
    pub params: Value,
    pub session_id: Option<String>,
}

type PendingMap = Arc<Mutex<HashMap<u64, oneshot::Sender<Result<Value>>>>>;
type PipeWriter = Arc<Mutex<AsyncFd<std::fs::File>>>;

/// Active Chromium process controlled strictly over `--remote-debugging-pipe`.
pub struct CdpPipeClient {
    next_id: AtomicU64,
    writer: PipeWriter,
    pending: PendingMap,
    events_tx: broadcast::Sender<CdpEvent>,
    reader_task: JoinHandle<()>,
    child: Mutex<Child>,
    /// Live process group ID, or `0` once reaped and unregistered.
    pgid: AtomicU32,
}

impl CdpPipeClient {
    /// Spawns Chromium under `sandbox_cmd` with inherited FDs 3 (read) and 4 (write) bound to
    /// private OS pipes, and places the child in its own process group so dropping the handle
    /// terminates every Chromium helper process cleanly.
    pub async fn spawn(sandbox_cmd: &BrowserSandboxCommand) -> Result<Self> {
        let (mut child, p2c_w_owned, c2p_r_owned) = {
            // Keep FDs 3 and 4 occupied across `cmd.spawn()` so Rust's internal exec-error pipe
            // is allocated on FD >= 5 and never clobbered by `pre_exec`'s `dup2(..., 3/4)`.
            let _fd_lock = SPAWN_FD_LOCK
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let _reserved = ReservedLowFds::reserve_3_and_4()?;

            let (p2c_r, p2c_w) = create_os_pipe()?;
            let (c2p_r, c2p_w) = create_os_pipe()?;
            let p2c_r_raw = p2c_r.into_raw_fd();
            let p2c_w_raw = p2c_w.into_raw_fd();
            let c2p_r_raw = c2p_r.into_raw_fd();
            let c2p_w_raw = c2p_w.into_raw_fd();

            let mut cmd = Command::new(&sandbox_cmd.executable);
            cmd.env_clear();
            for (k, v) in &sandbox_cmd.env {
                cmd.env(k, v);
            }
            cmd.args(&sandbox_cmd.args)
                .current_dir(&sandbox_cmd.cwd)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .kill_on_drop(true);

            // Map p2c_r -> fd 3, c2p_w -> fd 4, clear FD_CLOEXEC on 3 & 4, close other pipe ends,
            // and put the child in its own process group for clean teardown.
            // SAFETY: only async-signal-safe POSIX syscalls (`setpgid`, `fcntl`, `dup2`, `close`).
            unsafe {
                cmd.pre_exec(move || {
                    let _ = libc::setpgid(0, 0);
                    let tmp_r = libc::fcntl(p2c_r_raw, libc::F_DUPFD, 10);
                    if tmp_r < 0 {
                        return Err(std::io::Error::last_os_error());
                    }
                    let tmp_w = libc::fcntl(c2p_w_raw, libc::F_DUPFD, 10);
                    if tmp_w < 0 {
                        return Err(std::io::Error::last_os_error());
                    }
                    if libc::dup2(tmp_r, 3) < 0 {
                        return Err(std::io::Error::last_os_error());
                    }
                    if libc::dup2(tmp_w, 4) < 0 {
                        return Err(std::io::Error::last_os_error());
                    }
                    let _ = libc::fcntl(3, libc::F_SETFD, 0);
                    let _ = libc::fcntl(4, libc::F_SETFD, 0);
                    for fd in [p2c_r_raw, p2c_w_raw, c2p_r_raw, c2p_w_raw, tmp_r, tmp_w] {
                        if fd != 3 && fd != 4 {
                            let _ = libc::close(fd);
                        }
                    }
                    Ok(())
                });
            }

            let spawn_res = cmd.spawn();
            // Always close child-side FDs in parent.
            unsafe {
                let _ = libc::close(p2c_r_raw);
                let _ = libc::close(c2p_w_raw);
            }
            // Wrap parent-side FDs in `OwnedFd` immediately so no subsequent error can leak them.
            let p2c_w_owned = unsafe { OwnedFd::from_raw_fd(p2c_w_raw) };
            let c2p_r_owned = unsafe { OwnedFd::from_raw_fd(c2p_r_raw) };

            let child = spawn_res.map_err(|err| {
                BrowserError::Cdp(format!(
                    "failed to spawn sandboxed browser `{}`: {err}",
                    sandbox_cmd.executable.display()
                ))
            })?;
            (child, p2c_w_owned, c2p_r_owned)
        };

        let pgid = child.id().unwrap_or(0);
        if pgid > 0 {
            bs_sandbox::register_group(pgid);
        }

        let setup_res = (|| -> Result<(PipeWriter, AsyncFd<std::fs::File>)> {
            use std::os::fd::AsRawFd;
            set_nonblocking(p2c_w_owned.as_raw_fd())?;
            set_nonblocking(c2p_r_owned.as_raw_fd())?;
            let write_std = std::fs::File::from(p2c_w_owned);
            let read_std = std::fs::File::from(c2p_r_owned);
            // SAFETY: `write_std` and `read_std` are valid, exclusively-owned non-blocking pipe FDs.
            let writer = Arc::new(Mutex::new(
                unsafe { AsyncFd::register(write_std) }
                    .map_err(|e| BrowserError::Cdp(e.to_string()))?,
            ));
            let reader = unsafe { AsyncFd::register(read_std) }
                .map_err(|e| BrowserError::Cdp(e.to_string()))?;
            Ok((writer, reader))
        })();

        let (writer, reader) = match setup_res {
            Ok(pair) => pair,
            Err(err) => {
                if pgid > 0 {
                    bs_sandbox::kill_process_group(pgid);
                    bs_sandbox::unregister_group(pgid);
                }
                let _ = child.kill().await;
                let _ = child.wait().await;
                return Err(err);
            }
        };

        let pending: Arc<Mutex<HashMap<u64, oneshot::Sender<Result<Value>>>>> =
            Arc::new(Mutex::new(HashMap::new()));
        let (events_tx, _) = broadcast::channel(256);

        let reader_pending = Arc::clone(&pending);
        let reader_events = events_tx.clone();
        let reader_task = tokio::spawn(async move {
            read_cdp_pipe_loop(reader, reader_pending, reader_events).await;
        });

        Ok(Self {
            next_id: AtomicU64::new(1),
            writer,
            pending,
            events_tx,
            reader_task,
            child: Mutex::new(child),
            pgid: AtomicU32::new(pgid),
        })
    }

    /// Subscribes to CDP events (`Page.screencastFrame`, `Page.fileChooserOpened`, etc.).
    pub fn subscribe_events(&self) -> broadcast::Receiver<CdpEvent> {
        self.events_tx.subscribe()
    }

    /// Sends one CDP JSON-RPC method call and awaits its response.
    pub async fn send(
        &self,
        method: &str,
        params: Value,
        session_id: Option<&str>,
    ) -> Result<Value> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        {
            let mut guard = self.pending.lock().await;
            guard.insert(id, tx);
        }

        // RAII guard ensures cancelling this future removes `id` from `pending`.
        struct PendingCleanup<'a> {
            pending: &'a PendingMap,
            id: u64,
            armed: bool,
        }
        impl Drop for PendingCleanup<'_> {
            fn drop(&mut self) {
                if self.armed {
                    if let Ok(mut guard) = self.pending.try_lock() {
                        guard.remove(&self.id);
                    } else {
                        let map = Arc::clone(self.pending);
                        let id = self.id;
                        tokio::spawn(async move {
                            map.lock().await.remove(&id);
                        });
                    }
                }
            }
        }
        let mut cleanup = PendingCleanup {
            pending: &self.pending,
            id,
            armed: true,
        };

        let mut frame = json!({
            "id": id,
            "method": method,
            "params": params,
        });
        if let Some(sid) = session_id {
            if let Some(obj) = frame.as_object_mut() {
                obj.insert("sessionId".to_owned(), Value::String(sid.to_owned()));
            }
        }
        let mut bytes = serde_json::to_vec(&frame)
            .map_err(|e| BrowserError::Cdp(format!("failed encoding CDP frame: {e}")))?;
        bytes.push(0);

        {
            let mut w = self.writer.lock().await;
            match tokio::time::timeout(CDP_CALL_TIMEOUT, write_all_async_fd(&mut w, &bytes)).await {
                Ok(Ok(())) => {}
                Ok(Err(err)) => {
                    return Err(BrowserError::Cdp(format!(
                        "failed writing CDP `{method}` to pipe: {err}"
                    )));
                }
                Err(_) => {
                    return Err(BrowserError::Cdp(format!(
                        "CDP pipe write timed out for `{method}`"
                    )));
                }
            }
        }

        let res = match tokio::time::timeout(CDP_CALL_TIMEOUT, rx).await {
            Ok(Ok(res)) => res,
            Ok(Err(_)) => Err(BrowserError::Cdp(format!(
                "CDP pipe closed while waiting for `{method}`"
            ))),
            Err(_) => Err(BrowserError::Cdp(format!(
                "CDP call `{method}` timed out after {}s",
                CDP_CALL_TIMEOUT.as_secs()
            ))),
        };
        cleanup.armed = false;
        res
    }

    /// Gracefully closes Chromium, kills any stragglers in its process group, and unregisters
    /// the PGID so `Drop` never signals a reused PGID.
    pub async fn shutdown(&self) {
        let _ = tokio::time::timeout(
            Duration::from_secs(2),
            self.send("Browser.close", json!({}), None),
        )
        .await;
        self.reader_task.abort();
        let mut child = self.child.lock().await;
        let exited = tokio::time::timeout(Duration::from_secs(2), child.wait())
            .await
            .is_ok();
        let pgid = self.pgid.swap(0, Ordering::SeqCst);
        if !exited {
            if pgid > 0 {
                bs_sandbox::kill_process_group(pgid);
            }
            let _ = child.kill().await;
            let _ = child.wait().await;
        } else if pgid > 0 && bs_sandbox::process_group_alive(pgid) {
            // Reap any lingering helper process left in the exited leader's process group.
            bs_sandbox::kill_process_group(pgid);
        }
        if pgid > 0 {
            bs_sandbox::unregister_group(pgid);
        }
    }
}

impl Drop for CdpPipeClient {
    fn drop(&mut self) {
        self.reader_task.abort();
        let pgid = self.pgid.swap(0, Ordering::SeqCst);
        if pgid > 0 {
            bs_sandbox::kill_process_group(pgid);
            bs_sandbox::unregister_group(pgid);
        }
    }
}

fn create_os_pipe() -> Result<(OwnedFd, OwnedFd)> {
    let mut fds = [0 as libc::c_int; 2];
    if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
        return Err(BrowserError::Io(std::io::Error::last_os_error()));
    }
    unsafe {
        let _ = libc::fcntl(fds[0], libc::F_SETFD, libc::FD_CLOEXEC);
        let _ = libc::fcntl(fds[1], libc::F_SETFD, libc::FD_CLOEXEC);
        Ok((OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])))
    }
}

fn set_nonblocking(fd: libc::c_int) -> Result<()> {
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    if flags < 0 {
        return Err(BrowserError::Io(std::io::Error::last_os_error()));
    }
    if unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0 {
        return Err(BrowserError::Io(std::io::Error::last_os_error()));
    }
    Ok(())
}

async fn write_all_async_fd(
    fd: &mut AsyncFd<std::fs::File>,
    mut data: &[u8],
) -> std::io::Result<()> {
    while !data.is_empty() {
        let mut guard = fd.writable_mut().await?;
        match guard.try_io(|inner| inner.get_mut().write(data)) {
            Ok(Ok(0)) => {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::WriteZero,
                    "CDP pipe closed during write",
                ));
            }
            Ok(Ok(n)) => data = &data[n..],
            Ok(Err(err)) => return Err(err),
            Err(_would_block) => continue,
        }
    }
    Ok(())
}

async fn read_cdp_pipe_loop(
    mut reader: AsyncFd<std::fs::File>,
    pending: Arc<Mutex<HashMap<u64, oneshot::Sender<Result<Value>>>>>,
    events_tx: broadcast::Sender<CdpEvent>,
) {
    let mut buf = Vec::with_capacity(64 * 1024);
    let mut chunk = [0u8; 16 * 1024];
    loop {
        let Ok(mut guard) = reader.readable_mut().await else {
            break;
        };
        let n = match guard.try_io(|inner| inner.get_mut().read(&mut chunk)) {
            Ok(Ok(n)) => n,
            Ok(Err(_)) => break,
            Err(_would_block) => continue,
        };
        if n == 0 {
            break;
        }
        if buf.len().saturating_add(n) > MAX_CDP_FRAME_BYTES {
            tracing::warn!(
                max_bytes = MAX_CDP_FRAME_BYTES,
                "CDP pipe frame exceeded maximum allowed size; closing pipe"
            );
            break;
        }
        buf.extend_from_slice(&chunk[..n]);
        while let Some(pos) = buf.iter().position(|&b| b == 0) {
            let frame: Vec<u8> = buf.drain(..=pos).collect();
            let json_bytes = &frame[..frame.len().saturating_sub(1)];
            if json_bytes.is_empty() {
                continue;
            }
            let Ok(val) = serde_json::from_slice::<Value>(json_bytes) else {
                continue;
            };
            if let Some(id) = val.get("id").and_then(Value::as_u64) {
                let tx = pending.lock().await.remove(&id);
                if let Some(tx) = tx {
                    if let Some(err) = val.get("error") {
                        let code = err.get("code").and_then(Value::as_i64).unwrap_or(-1);
                        let message = err
                            .get("message")
                            .and_then(Value::as_str)
                            .unwrap_or("unknown CDP error")
                            .to_owned();
                        let _ = tx.send(Err(BrowserError::CdpProtocol {
                            method: format!("id:{id}"),
                            code,
                            message,
                        }));
                    } else {
                        let result = val.get("result").cloned().unwrap_or(Value::Null);
                        let _ = tx.send(Ok(result));
                    }
                }
            } else if let Some(method) = val.get("method").and_then(Value::as_str) {
                let params = val.get("params").cloned().unwrap_or(Value::Null);
                let session_id = val
                    .get("sessionId")
                    .and_then(Value::as_str)
                    .map(ToOwned::to_owned);
                let _ = events_tx.send(CdpEvent {
                    method: method.to_owned(),
                    params,
                    session_id,
                });
            }
        }
    }
    let mut guard = pending.lock().await;
    for (_, tx) in guard.drain() {
        let _ = tx.send(Err(BrowserError::Cdp("CDP pipe closed".to_owned())));
    }
}
