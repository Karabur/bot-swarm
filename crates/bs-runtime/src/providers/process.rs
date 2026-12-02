//! Login subprocesses: a pseudo-terminal (for TUI logins such as `claude setup-token`) or
//! plain pipes, both exposing output as a stream of byte chunks.
//!
//! Login subprocesses run **unsandboxed** (they must open a browser, bind an OAuth callback
//! port, and reach the provider), but always with app-owned `HOME` / config directories, a
//! scrubbed environment, a timeout, and `kill_on_drop`.

use std::collections::HashMap;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{ExitStatus, Stdio};
use std::sync::Arc;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::{Child, ChildStdin, Command};
use tokio::sync::mpsc;

/// What to run and in which environment.
#[derive(Debug, Clone)]
pub(crate) struct LoginCommand {
    pub program: PathBuf,
    pub args: Vec<String>,
    pub cwd: PathBuf,
    pub env: HashMap<String, String>,
    pub env_remove: Vec<String>,
}

enum Input {
    Pty(Arc<std::fs::File>),
    Pipe(Option<ChildStdin>),
}

/// A running login subprocess.
pub(crate) struct LoginProcess {
    child: Child,
    output: mpsc::Receiver<Vec<u8>>,
    input: Input,
}

impl LoginProcess {
    /// Spawns `cmd` attached to a new pseudo-terminal of `cols` x `rows`.
    pub fn spawn_pty(cmd: &LoginCommand, cols: u16, rows: u16) -> std::io::Result<Self> {
        let (master, slave) = open_pty(cols, rows)?;
        let mut command = base_command(cmd);
        command
            .stdin(Stdio::from(slave.try_clone()?))
            .stdout(Stdio::from(slave.try_clone()?))
            .stderr(Stdio::from(slave));
        // SAFETY: only async-signal-safe libc calls run between fork and exec: start a new
        // session and make the PTY (already on fd 0) the controlling terminal.
        unsafe {
            command.pre_exec(|| {
                if libc::setsid() < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                if libc::ioctl(0, libc::TIOCSCTTY as _, 0) < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let child = command.spawn()?;
        // `command` still holds the slave fds; drop it so EOF/EIO arrives when the child exits.
        drop(command);

        let reader = master.try_clone()?;
        let (tx, rx) = mpsc::channel::<Vec<u8>>(64);
        // A dedicated OS thread: reading a PTY master is blocking IO.
        std::thread::Builder::new()
            .name("bs-login-pty".to_owned())
            .spawn(move || pump_blocking(reader, tx))?;

        Ok(Self {
            child,
            output: rx,
            input: Input::Pty(Arc::new(master)),
        })
    }

    /// Spawns `cmd` with piped stdin/stdout/stderr (stderr merged into the output stream).
    pub fn spawn_piped(cmd: &LoginCommand) -> std::io::Result<Self> {
        let mut command = base_command(cmd);
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = command.spawn()?;
        let (tx, rx) = mpsc::channel::<Vec<u8>>(64);
        if let Some(stdout) = child.stdout.take() {
            tokio::spawn(pump_async(stdout, tx.clone()));
        }
        if let Some(stderr) = child.stderr.take() {
            tokio::spawn(pump_async(stderr, tx));
        }
        let stdin = child.stdin.take();
        Ok(Self {
            child,
            output: rx,
            input: Input::Pipe(stdin),
        })
    }

    /// Next chunk of output, or `None` once the process closed its output.
    pub async fn next_output(&mut self) -> Option<Vec<u8>> {
        self.output.recv().await
    }

    /// Writes `data` to the process input (PTY keystrokes or stdin).
    pub async fn write(&mut self, data: &[u8]) -> std::io::Result<()> {
        match &mut self.input {
            Input::Pty(master) => {
                let master = Arc::clone(master);
                let bytes = data.to_vec();
                tokio::task::spawn_blocking(move || {
                    let mut handle: &std::fs::File = &master;
                    handle.write_all(&bytes)?;
                    handle.flush()
                })
                .await
                .map_err(std::io::Error::other)?
            }
            Input::Pipe(Some(stdin)) => {
                stdin.write_all(data).await?;
                stdin.flush().await
            }
            Input::Pipe(None) => Err(std::io::Error::new(
                std::io::ErrorKind::BrokenPipe,
                "stdin is closed",
            )),
        }
    }

    /// Closes piped stdin (no-op for a PTY).
    pub fn close_stdin(&mut self) {
        if let Input::Pipe(stdin) = &mut self.input {
            stdin.take();
        }
    }

    /// Waits for the process to exit.
    pub async fn wait(&mut self) -> std::io::Result<ExitStatus> {
        self.child.wait().await
    }

    /// Kills the process (and, for a PTY session, it loses its terminal) and reaps it.
    pub async fn kill(&mut self) {
        let _ = self.child.kill().await;
    }
}

fn base_command(cmd: &LoginCommand) -> Command {
    let mut command = Command::new(&cmd.program);
    command.args(&cmd.args).current_dir(&cmd.cwd);
    for key in &cmd.env_remove {
        command.env_remove(key);
    }
    command.envs(&cmd.env).kill_on_drop(true);
    command
}

fn pump_blocking(mut reader: std::fs::File, tx: mpsc::Sender<Vec<u8>>) {
    let mut buf = [0u8; 4096];
    loop {
        match reader.read(&mut buf) {
            // EOF, or EIO once the slave side is closed (Linux/macOS PTY semantics).
            Ok(0) | Err(_) => break,
            Ok(n) => {
                if tx.blocking_send(buf[..n].to_vec()).is_err() {
                    break;
                }
            }
        }
    }
}

async fn pump_async<R>(mut reader: R, tx: mpsc::Sender<Vec<u8>>)
where
    R: tokio::io::AsyncRead + Unpin,
{
    let mut buf = [0u8; 4096];
    loop {
        match reader.read(&mut buf).await {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                if tx.send(buf[..n].to_vec()).await.is_err() {
                    break;
                }
            }
        }
    }
}

/// Opens a PTY pair with the given window size; both ends are close-on-exec.
fn open_pty(cols: u16, rows: u16) -> std::io::Result<(std::fs::File, std::fs::File)> {
    use std::os::fd::FromRawFd;
    let mut master: libc::c_int = -1;
    let mut slave: libc::c_int = -1;
    let mut size = libc::winsize {
        ws_row: rows,
        ws_col: cols,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };
    // SAFETY: `openpty` writes two valid fds on success; name and termios may be null.
    let rc = unsafe {
        libc::openpty(
            &mut master,
            &mut slave,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &mut size,
        )
    };
    if rc != 0 {
        return Err(std::io::Error::last_os_error());
    }
    for fd in [master, slave] {
        // SAFETY: `fd` was just returned by `openpty`.
        unsafe {
            let flags = libc::fcntl(fd, libc::F_GETFD);
            if flags >= 0 {
                libc::fcntl(fd, libc::F_SETFD, flags | libc::FD_CLOEXEC);
            }
        }
    }
    // SAFETY: each fd is owned exactly once by the returned `File`.
    Ok(unsafe {
        (
            std::fs::File::from_raw_fd(master),
            std::fs::File::from_raw_fd(slave),
        )
    })
}

/// Runs `program args` to completion (piped, no input) with a timeout and returns its exit
/// status and combined output. Used for `--version` and `codex login status`.
pub(crate) async fn run_quick(
    program: &Path,
    args: &[&str],
    env: &HashMap<String, String>,
    timeout: std::time::Duration,
) -> Option<(ExitStatus, String)> {
    let cwd = std::env::temp_dir();
    let cmd = LoginCommand {
        program: program.to_path_buf(),
        args: args.iter().map(|a| (*a).to_owned()).collect(),
        cwd,
        env: env.clone(),
        env_remove: Vec::new(),
    };
    let mut proc = LoginProcess::spawn_piped(&cmd).ok()?;
    proc.close_stdin();
    let run = async {
        let mut out = Vec::new();
        while let Some(chunk) = proc.next_output().await {
            out.extend_from_slice(&chunk);
            if out.len() > 64 * 1024 {
                break;
            }
        }
        let status = proc.wait().await.ok()?;
        Some((status, String::from_utf8_lossy(&out).into_owned()))
    };
    match tokio::time::timeout(timeout, run).await {
        Ok(result) => result,
        Err(_) => {
            proc.kill().await;
            None
        }
    }
}
