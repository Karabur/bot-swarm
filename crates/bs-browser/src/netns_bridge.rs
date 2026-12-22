//! In-namespace loopback-to-UDS proxy bridge for Linux `bwrap --unshare-all` (`Plan 13`).
//!
//! When Chromium runs inside `bwrap --unshare-all` (including `--unshare-net`), it has its own
//! completely isolated network namespace with zero routes, zero host interfaces, zero access to
//! host localhost/LAN/metadata, and zero host abstract Unix sockets.
//!
//! This lightweight pure-`std` bridge runs as PID 1/wrapper *inside* the `bwrap` namespace:
//! 1. On Linux, brings up the isolated namespace's `lo` interface (`SIOCSIFFLAGS` `IFF_UP` —
//!    permitted unprivileged inside `--unshare-user --unshare-net`).
//! 2. Binds `127.0.0.1:0` strictly inside the isolated network namespace.
//! 3. Relays every accepted TCP connection to Core's mounted `BrowserEgressProxy` Unix Domain
//!    Socket (`--uds <path>`), enforcing a concurrency bound.
//! 4. Substitutes [`NETNS_PROXY_URL_PLACEHOLDER`] in the wrapped browser arguments with
//!    `http://127.0.0.1:<local_port>`, spawns Chromium inheriting FDs 3 & 4 (`--remote-debugging-pipe`),
//!    and exits with Chromium's status code.

use std::io;
use std::net::{TcpListener, TcpStream};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

/// Placeholder replaced inside the isolated network namespace with the dynamically bound
/// `http://127.0.0.1:<port>` loopback bridge URL.
pub const NETNS_PROXY_URL_PLACEHOLDER: &str = "__BS_NETNS_PROXY_URL__";

const MAX_BRIDGE_CONNS: usize = 64;

/// CLI entrypoint for `internal-browser-bridge --uds <socket_path> -- <browser_exe> [args...]`.
pub fn run_browser_proxy_bridge_from_args<I>(args: I) -> io::Result<ExitCode>
where
    I: IntoIterator<Item = String>,
{
    let mut iter = args.into_iter();
    let mut uds_path: Option<PathBuf> = None;
    let mut child_cmd: Option<String> = None;
    let mut child_args: Vec<String> = Vec::new();

    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--uds" => {
                let p = iter.next().ok_or_else(|| {
                    io::Error::new(io::ErrorKind::InvalidInput, "--uds requires a socket path")
                })?;
                uds_path = Some(PathBuf::from(p));
            }
            "--" => {
                child_cmd = iter.next();
                child_args.extend(iter);
                break;
            }
            other => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("unexpected internal-browser-bridge argument `{other}`"),
                ));
            }
        }
    }

    let uds = uds_path.ok_or_else(|| {
        io::Error::new(io::ErrorKind::InvalidInput, "missing required --uds <path>")
    })?;
    let exe = child_cmd.ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "missing browser executable after `--`",
        )
    })?;

    run_bridge(&uds, Path::new(&exe), &child_args)
}

/// Brings up isolated `lo` (on Linux), starts the loopback-to-UDS relay, runs `browser_exe`
/// preserving inherited FDs 3 & 4, and returns its exit code.
pub fn run_bridge(
    uds_path: &Path,
    browser_exe: &Path,
    raw_args: &[String],
) -> io::Result<ExitCode> {
    #[cfg(target_os = "linux")]
    bring_up_loopback_interface()?;

    let relay = LoopbackToUdsRelay::start(uds_path)?;
    let proxy_url = format!("http://127.0.0.1:{}", relay.port());

    let substituted_args: Vec<String> = raw_args
        .iter()
        .map(|arg| arg.replace(NETNS_PROXY_URL_PLACEHOLDER, &proxy_url))
        .collect();

    // Inherit stdin/stdout/stderr and FDs 3 & 4 (`--remote-debugging-pipe` has FD_CLOEXEC cleared
    // by the parent `CdpPipeClient::spawn`, while our relay listener/sockets have FD_CLOEXEC set).
    let status = Command::new(browser_exe)
        .args(&substituted_args)
        .stdin(Stdio::inherit())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit())
        .status()?;

    relay.stop();

    let code = status.code().unwrap_or(1).clamp(0, 255) as u8;
    Ok(ExitCode::from(code))
}

/// Pure-`std` TCP loopback (`127.0.0.1:0`) -> Unix Domain Socket relay.
pub struct LoopbackToUdsRelay {
    port: u16,
    stop: Arc<AtomicBool>,
    handle: Option<thread::JoinHandle<()>>,
}

impl LoopbackToUdsRelay {
    /// Binds `127.0.0.1:0` and spawns a background relay thread forwarding to `uds_path`.
    pub fn start(uds_path: &Path) -> io::Result<Self> {
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let port = listener.local_addr()?.port();
        listener.set_nonblocking(true)?;

        let stop = Arc::new(AtomicBool::new(false));
        let stop_flag = Arc::clone(&stop);
        let uds = uds_path.to_path_buf();
        let active_conns = Arc::new(AtomicUsize::new(0));

        let handle = thread::spawn(move || {
            while !stop_flag.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((tcp, _)) => {
                        if active_conns.load(Ordering::Relaxed) >= MAX_BRIDGE_CONNS {
                            drop(tcp);
                            continue;
                        }
                        let uds_clone = uds.clone();
                        let counter = Arc::clone(&active_conns);
                        counter.fetch_add(1, Ordering::Relaxed);
                        thread::spawn(move || {
                            let _ = relay_one_connection(tcp, &uds_clone);
                            counter.fetch_sub(1, Ordering::Relaxed);
                        });
                    }
                    Err(err) if err.kind() == io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(10));
                    }
                    Err(_) => break,
                }
            }
        });

        Ok(Self {
            port,
            stop,
            handle: Some(handle),
        })
    }

    pub fn port(&self) -> u16 {
        self.port
    }

    pub fn stop(mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

impl Drop for LoopbackToUdsRelay {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

fn relay_one_connection(tcp: TcpStream, uds_path: &Path) -> io::Result<()> {
    let _ = tcp.set_nonblocking(false);
    let _ = tcp.set_nodelay(true);
    let uds = UnixStream::connect(uds_path)?;

    let mut tcp_r = tcp.try_clone()?;
    let mut tcp_w = tcp;
    let mut uds_r = uds.try_clone()?;
    let mut uds_w = uds;

    let t1 = thread::spawn(move || {
        let _ = io::copy(&mut tcp_r, &mut uds_w);
        let _ = uds_w.shutdown(std::net::Shutdown::Write);
    });
    let _ = io::copy(&mut uds_r, &mut tcp_w);
    let _ = tcp_w.shutdown(std::net::Shutdown::Write);
    let _ = t1.join();
    Ok(())
}

/// Brings up the `lo` loopback interface inside an isolated Linux `--unshare-user --unshare-net`
/// namespace so `127.0.0.1` is routable strictly within the namespace.
#[cfg(target_os = "linux")]
fn bring_up_loopback_interface() -> io::Result<()> {
    // SAFETY: standard Linux `SIOCGIFFLAGS`/`SIOCSIFFLAGS` ioctl on an AF_INET SOCK_DGRAM socket.
    unsafe {
        let fd = libc::socket(libc::AF_INET, libc::SOCK_DGRAM | libc::SOCK_CLOEXEC, 0);
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        let mut ifr: libc::ifreq = std::mem::zeroed();
        ifr.ifr_name[0] = b'l' as libc::c_char;
        ifr.ifr_name[1] = b'o' as libc::c_char;

        let rc_get = libc::ioctl(fd, libc::SIOCGIFFLAGS as _, &mut ifr);
        if rc_get != 0 {
            let err = io::Error::last_os_error();
            let _ = libc::close(fd);
            return Err(err);
        }
        ifr.ifr_ifru.ifru_flags |= (libc::IFF_UP | libc::IFF_RUNNING) as libc::c_short;
        let rc_set = libc::ioctl(fd, libc::SIOCSIFFLAGS as _, &mut ifr);
        let err = if rc_set != 0 {
            Some(io::Error::last_os_error())
        } else {
            None
        };
        let _ = libc::close(fd);
        if let Some(e) = err {
            return Err(e);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::os::unix::net::UnixListener;
    use tempfile::TempDir;

    #[test]
    fn loopback_to_uds_relay_forwards_bytes_bidirectionally() -> anyhow::Result<()> {
        let tmp = TempDir::new()?;
        let uds_path = tmp.path().join("proxy.sock");
        let uds_listener = UnixListener::bind(&uds_path)?;

        let srv = thread::spawn(move || -> io::Result<()> {
            let (mut conn, _) = uds_listener.accept()?;
            let mut buf = [0u8; 64];
            let n = conn.read(&mut buf)?;
            conn.write_all(b"ECHO:")?;
            conn.write_all(&buf[..n])?;
            Ok(())
        });

        let relay = LoopbackToUdsRelay::start(&uds_path)?;
        let mut client = TcpStream::connect(("127.0.0.1", relay.port()))?;
        client.write_all(b"hello-netns")?;
        client.shutdown(std::net::Shutdown::Write)?;
        let mut resp = String::new();
        client.read_to_string(&mut resp)?;
        assert_eq!(resp, "ECHO:hello-netns");

        relay.stop();
        srv.join().expect("server thread")?;
        Ok(())
    }
}
