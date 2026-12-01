//! `clap` CLI definition and subcommand execution for `bot-swarm-daemon` (`T8.2`).

use crate::admin::{admin_socket_path, query_admin_uds, send_admin_request, AdminRequest, AdminResponse};
use crate::daemon::{read_offline_status, HeadlessNodeRuntime};
use crate::logging::init_headless_logging;
use crate::systemd::{default_systemd_unit_path, write_systemd_unit_file};
use anyhow::{bail, Context, Result};
use bs_federation::{DeviceIdentity, PeerRole};
use bs_proto::NodeId;
use bs_storage::AppPaths;
use bs_vault::EncryptedFileVault;
use clap::{Args, Parser, Subcommand, ValueEnum};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

/// Role selection for `bot-swarm-daemon pair`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum CliPeerRole {
    PeerNode,
    AdminClient,
}

impl From<CliPeerRole> for PeerRole {
    fn from(value: CliPeerRole) -> Self {
        match value {
            CliPeerRole::PeerNode => PeerRole::PeerNode,
            CliPeerRole::AdminClient => PeerRole::AdminClient,
        }
    }
}

/// UI-less Bot Swarm daemon and administration CLI (`bot-swarm-daemon`).
#[derive(Debug, Parser)]
#[command(name = "bot-swarm-daemon", version, about = "UI-less Bot Swarm headless daemon")]
pub struct HeadlessCli {
    #[command(subcommand)]
    pub command: HeadlessCommand,
}

/// Supported CLI subcommands.
#[derive(Debug, Subcommand)]
pub enum HeadlessCommand {
    /// Run the headless daemon loop until SIGTERM/SIGINT.
    Run(RunArgs),
    /// Query node health, vault lock state, paired peer count, and active sessions.
    Status(StatusArgs),
    /// Mint a 1-time 5-minute pairing URI and terminal ASCII banner.
    Pair(PairArgs),
    /// Initialize a new Argon2id + XChaCha20Poly1305 encrypted disk vault.
    InitVault(VaultPassphraseArgs),
    /// Remotely/locally unseal a running daemon's encrypted vault via admin.sock.
    Unseal(VaultPassphraseArgs),
    /// Pause all bots and autonomous triggers on the running daemon.
    Pause(HomeArgs),
    /// Resume bots and autonomous triggers on the running daemon.
    Resume(HomeArgs),
    /// Generate and install a hardened systemd unit file (`bot-swarm.service`).
    InstallService(InstallServiceArgs),
    /// Internal stdio-to-UDS MCP bridge spawned by CLI agent harnesses.
    InternalMcpStdio,
    /// Internal SUDO_ASKPASS client helper querying the ephemeral Core askpass socket.
    InternalAskpass,
}

#[derive(Debug, Args)]
pub struct HomeArgs {
    /// Override Bot Swarm home directory (defaults to `$BOT_SWARM_HOME` or `~/.bot-swarm`).
    #[arg(long)]
    pub home: Option<PathBuf>,
}

#[derive(Debug, Args)]
pub struct RunArgs {
    /// Override Bot Swarm home directory (defaults to `$BOT_SWARM_HOME` or `~/.bot-swarm`).
    #[arg(long)]
    pub home: Option<PathBuf>,
    /// Optional TCP address (`host:port`) to accept mTLS federation peer connections.
    #[arg(long)]
    pub listen: Option<String>,
    /// Emit structured JSON logs to stderr when journald is unavailable or bypassed.
    #[arg(long)]
    pub json_logs: bool,
}

#[derive(Debug, Args)]
pub struct StatusArgs {
    /// Override Bot Swarm home directory.
    #[arg(long)]
    pub home: Option<PathBuf>,
    /// Print status as compact JSON.
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Args)]
pub struct PairArgs {
    /// Override Bot Swarm home directory.
    #[arg(long)]
    pub home: Option<PathBuf>,
    /// Advertised `host:port` endpoint embedded in the `bspair://` ticket.
    #[arg(long, default_value = "127.0.0.1:9443")]
    pub endpoint: String,
    /// Intended role of the peer being paired (`peer-node` or `admin-client`).
    #[arg(long, value_enum, default_value = "peer-node")]
    pub role: CliPeerRole,
}

#[derive(Debug, Args)]
pub struct VaultPassphraseArgs {
    /// Override Bot Swarm home directory.
    #[arg(long)]
    pub home: Option<PathBuf>,
    /// Vault passphrase (if omitted, reads one line from stdin).
    #[arg(long)]
    pub passphrase: Option<String>,
}

#[derive(Debug, Args)]
pub struct InstallServiceArgs {
    /// Override Bot Swarm home directory.
    #[arg(long)]
    pub home: Option<PathBuf>,
    /// Generate a user-level service unit (`WantedBy=default.target`).
    #[arg(long)]
    pub user: bool,
    /// Enable `LoadCredentialEncrypted=bs_vault_key:...` for unattended `systemd-creds` unseal.
    #[arg(long)]
    pub systemd_creds: bool,
    /// Explicit destination path for the generated `bot-swarm.service` file.
    #[arg(long)]
    pub output: Option<PathBuf>,
    /// Override binary path placed in `ExecStart=`.
    #[arg(long)]
    pub bin_path: Option<PathBuf>,
}

/// Resolves the effective Bot Swarm home directory from `--home`, `BOT_SWARM_HOME`, or `~/.bot-swarm`.
pub fn resolve_home_dir(explicit: Option<&Path>) -> Result<PathBuf> {
    if let Some(dir) = explicit {
        return Ok(dir.to_path_buf());
    }
    if let Some(env_home) = std::env::var_os("BOT_SWARM_HOME").filter(|v| !v.is_empty()) {
        return Ok(PathBuf::from(env_home));
    }
    let paths = AppPaths::default_home().context("failed to resolve ~/.bot-swarm")?;
    Ok(paths.home_dir().to_path_buf())
}

/// Parses an endpoint string (`host:port` or `[ipv6]:port`) into `(host, port)`.
pub fn parse_endpoint_host_port(endpoint: &str) -> Result<(String, u16)> {
    let trimmed = endpoint.trim();
    if let Some(rest) = trimmed.strip_prefix('[') {
        let Some((host, port_part)) = rest.split_once("]:") else {
            bail!("invalid IPv6 endpoint `{endpoint}`; expected `[addr]:port`");
        };
        let port = port_part
            .parse::<u16>()
            .with_context(|| format!("invalid port in endpoint `{endpoint}`"))?;
        return Ok((host.to_owned(), port));
    }

    let Some((host, port_str)) = trimmed.rsplit_once(':') else {
        bail!("invalid endpoint `{endpoint}`; expected `<host>:<port>`");
    };
    if host.is_empty() {
        bail!("empty host in endpoint `{endpoint}`");
    }
    let port = port_str
        .parse::<u16>()
        .with_context(|| format!("invalid port in endpoint `{endpoint}`"))?;
    Ok((host.to_owned(), port))
}

/// Executes a parsed [`HeadlessCli`] command.
pub async fn run_cli(cli: HeadlessCli) -> Result<()> {
    match cli.command {
        HeadlessCommand::Run(args) => {
            let _backend = init_headless_logging(args.json_logs);
            let home = resolve_home_dir(args.home.as_deref())?;
            let runtime = Arc::new(HeadlessNodeRuntime::boot(&home).await?);
            let sock_path = admin_socket_path(runtime.paths());

            let shutdown = runtime.shutdown_token().clone();
            tokio::spawn(async move {
                wait_for_shutdown_signal().await;
                shutdown.cancel();
            });

            runtime
                .run_until_shutdown(Some(&sock_path), args.listen.as_deref())
                .await
        }
        HeadlessCommand::Status(args) => {
            let home = resolve_home_dir(args.home.as_deref())?;
            let sock_path = admin_socket_path(&AppPaths::new(&home));
            let report = match query_admin_uds(&sock_path, &AdminRequest::Status).await {
                Ok(AdminResponse::Status(report)) => report,
                Ok(AdminResponse::Error { message }) => bail!("admin error: {message}"),
                Ok(other) => bail!("unexpected admin response: {other:?}"),
                Err(_) => read_offline_status(&home).await?,
            };

            if args.json {
                println!("{}", serde_json::to_string_pretty(&report)?);
            } else {
                println!(
                    "node_id={} vault_state={:?} paired_peers={} active_sessions={} paused={} daemon_running={}",
                    report.node_id,
                    report.vault_state,
                    report.paired_peer_count,
                    report.active_session_count,
                    report.paused,
                    report.daemon_running
                );
            }
            Ok(())
        }
        HeadlessCommand::Pair(args) => {
            let home = resolve_home_dir(args.home.as_deref())?;
            let (host, port) = parse_endpoint_host_port(&args.endpoint)?;
            let sock_path = admin_socket_path(&AppPaths::new(&home));
            let intended_role: PeerRole = args.role.into();

            if let Ok(resp) =
                query_admin_uds(&sock_path, &AdminRequest::Pair { host: host.clone(), port }).await
            {
                match resp {
                    AdminResponse::Pair { banner, .. } => {
                        println!("Expected peer role: {intended_role}");
                        println!("{banner}");
                        return Ok(());
                    }
                    AdminResponse::Error { message } => bail!("admin pair error: {message}"),
                    other => bail!("unexpected admin pair response: {other:?}"),
                }
            }

            // Daemon not running: mint directly from on-disk node identity.
            let paths = AppPaths::new(&home);
            paths.ensure_base_dirs().await?;
            let identity = if paths.node_json_path().exists() {
                DeviceIdentity::load_from_file(&paths.node_json_path())?
            } else {
                let id = DeviceIdentity::generate(NodeId::new_ulid(), PeerRole::PeerNode)?;
                id.save_to_0600_file(&paths.node_json_path())?;
                id
            };
            let runtime = HeadlessNodeRuntime::boot(&home).await?;
            let _ = identity;
            let ticket = runtime.issue_pairing_ticket(&host, port);
            println!("Expected peer role: {intended_role}");
            println!("{}", ticket.render_pairing_banner());
            Ok(())
        }
        HeadlessCommand::InitVault(args) => {
            let home = resolve_home_dir(args.home.as_deref())?;
            let passphrase = read_passphrase(args.passphrase)?;
            let paths = AppPaths::new(&home);
            paths.ensure_base_dirs().await?;
            let vault = EncryptedFileVault::open_with_systemd_cred_dir(paths.vault_dir(), None)?;
            vault.initialize_with_passphrase(&passphrase)?;
            println!("Initialized encrypted vault at {}", vault.vault_file_path().display());
            Ok(())
        }
        HeadlessCommand::Unseal(args) => {
            let home = resolve_home_dir(args.home.as_deref())?;
            let passphrase = read_passphrase(args.passphrase)?;
            let sock_path = admin_socket_path(&AppPaths::new(&home));
            match query_admin_uds(&sock_path, &AdminRequest::Unseal { passphrase }).await? {
                AdminResponse::Unseal {
                    ok: true,
                    lock_state,
                    ..
                } => {
                    println!("Vault unsealed (state={lock_state:?})");
                    Ok(())
                }
                AdminResponse::Unseal {
                    ok: false, error, ..
                } => {
                    bail!("vault unseal failed: {}", error.unwrap_or_default())
                }
                AdminResponse::Error { message } => bail!("admin error: {message}"),
                other => bail!("unexpected response: {other:?}"),
            }
        }
        HeadlessCommand::Pause(args) => {
            let home = resolve_home_dir(args.home.as_deref())?;
            let sock_path = admin_socket_path(&AppPaths::new(&home));
            match query_admin_uds(&sock_path, &AdminRequest::Pause).await? {
                AdminResponse::Paused { paused } => {
                    println!("paused={paused}");
                    Ok(())
                }
                other => bail!("unexpected response: {other:?}"),
            }
        }
        HeadlessCommand::Resume(args) => {
            let home = resolve_home_dir(args.home.as_deref())?;
            let sock_path = admin_socket_path(&AppPaths::new(&home));
            match query_admin_uds(&sock_path, &AdminRequest::Resume).await? {
                AdminResponse::Paused { paused } => {
                    println!("paused={paused}");
                    Ok(())
                }
                other => bail!("unexpected response: {other:?}"),
            }
        }
        HeadlessCommand::InstallService(args) => {
            let home = resolve_home_dir(args.home.as_deref())?;
            let bin_path = match args.bin_path {
                Some(p) => p,
                None => std::env::current_exe().context("failed to determine current executable")?,
            };
            let output_path = args
                .output
                .unwrap_or_else(|| default_systemd_unit_path(&home, args.user));
            let written = write_systemd_unit_file(
                &output_path,
                &bin_path,
                &home,
                args.user,
                args.systemd_creds,
            )?;
            println!("Wrote systemd unit to {}:\n{written}", output_path.display());
            Ok(())
        }
        HeadlessCommand::InternalMcpStdio => {
            bs_mcp::run_stdio_to_uds_bridge_from_env()
                .await
                .map_err(|e| anyhow::anyhow!("internal-mcp-stdio failed: {e}"))?;
            Ok(())
        }
        HeadlessCommand::InternalAskpass => {
            let mut stdout = std::io::stdout();
            bs_vault::run_askpass_client_from_env(&mut stdout)
                .map_err(|e| anyhow::anyhow!("internal-askpass failed: {e}"))?;
            Ok(())
        }
    }
}

/// Helper used by tests to exercise admin IPC over an arbitrary stream.
pub async fn send_admin_command<S>(stream: S, req: &AdminRequest) -> Result<AdminResponse>
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    send_admin_request(stream, req).await
}

fn read_passphrase(explicit: Option<String>) -> Result<String> {
    if let Some(p) = explicit {
        return Ok(p);
    }
    let mut buf = String::new();
    std::io::stdin()
        .read_line(&mut buf)
        .context("failed to read passphrase from stdin")?;
    Ok(buf.trim_end_matches(['\r', '\n']).to_owned())
}

#[cfg(unix)]
static SIGNAL_SHUTDOWN_FLAG: AtomicBool = AtomicBool::new(false);

#[cfg(unix)]
extern "C" fn on_posix_shutdown_signal(_sig: std::ffi::c_int) {
    SIGNAL_SHUTDOWN_FLAG.store(true, Ordering::SeqCst);
}

async fn wait_for_shutdown_signal() {
    #[cfg(unix)]
    {
        const SIGINT_NUM: std::ffi::c_int = 2;
        const SIGTERM_NUM: std::ffi::c_int = 15;
        extern "C" {
            fn signal(sig: std::ffi::c_int, handler: extern "C" fn(std::ffi::c_int)) -> usize;
        }
        // SAFETY: `on_posix_shutdown_signal` only performs an async-signal-safe atomic store.
        unsafe {
            signal(SIGINT_NUM, on_posix_shutdown_signal);
            signal(SIGTERM_NUM, on_posix_shutdown_signal);
        }
        while !SIGNAL_SHUTDOWN_FLAG.load(Ordering::Relaxed) {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }
    #[cfg(not(unix))]
    {
        std::future::pending::<()>().await;
    }
}
