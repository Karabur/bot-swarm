//! `clap` CLI definition and subcommand execution for `bot-swarm-daemon` (`T8.2`).

use crate::admin::{
    admin_socket_path, query_admin_uds, send_admin_request, AdminRequest, AdminResponse,
    AdminSecret,
};
use crate::daemon::{
    read_offline_status, FederationServices, HeadlessNodeRuntime, LanDiscoveryMode,
};
use crate::logging::init_headless_logging;
use crate::provider_cli;
use crate::systemd::{
    default_systemd_unit_path, resolve_service_home, write_systemd_unit_file, ServiceUnitOptions,
};
use anyhow::{bail, Context, Result};
use bs_federation::{PairedPeersStore, PeerRole};
use bs_proto::NodeId;
use bs_storage::{AppPaths, StorageDb};
use bs_vault::EncryptedFileVault;
use clap::{Args, Parser, Subcommand, ValueEnum};
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;
use zeroize::Zeroizing;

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
#[command(
    name = "bot-swarm-daemon",
    version,
    about = "UI-less Bot Swarm headless daemon"
)]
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
    /// List the paired devices and nodes this node trusts.
    Peers(StatusArgs),
    /// Unpair a device or node: it can no longer connect, and its open connections close.
    Unpair(UnpairArgs),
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
    /// Sign agent CLIs (claude, codex, agy) and API harnesses in or out. Credentials are kept
    /// in the encrypted vault (unseal it first) and given only to sandboxed agents.
    #[command(subcommand)]
    Provider(ProviderCommand),
    /// Review or edit the sandbox deny list: `sandbox list | deny <path> | allow <path>`.
    Sandbox(crate::sandbox_cmd::SandboxArgs),
    /// Answer access requests and manage grants: `access list | approve <id> --scope <scope> |
    /// deny <id> | grant --folder <path> | grant --host <host> | revoke <id>`.
    Access(crate::access_cmd::AccessArgs),
    /// Show or change the security layer: `security show | extension <id> <on|off|default> |
    /// network <open|proxy> | allow-host <host> | disallow-host <host>`.
    Security(crate::security_cmd::SecurityArgs),
    /// Manage the sandboxed Chromium runtime, browser profiles, and browser secret providers
    /// (Bot Swarm native vault + 1Password): `browser runtime | settings | profile | provider | secret`.
    Browser(crate::browser_cmd::BrowserArgs),
    /// Manage external MCP servers (`global`, `project`, `bot`), inspect actions, run commands,
    /// and approve Bot requests: `mcp list | add | remove | enable | disable | actions | call | requests | approve | deny`.
    Mcp(crate::mcp_cmd::McpArgs),
    /// Manage Bot secrets (API tokens a Bot may use without seeing them): `secret list | set
    /// <name> --host <host> | delete <name>`. Needs the running daemon with an unsealed vault.
    Secret(crate::secret_cmd::SecretArgs),
    /// Signed webhooks and Slack Socket Mode that start Bot automations: `integration show |
    /// webhooks <on|off> [--port N] | hook add <connector> <id> | hook remove <connector> <id> |
    /// slack <on|off> | slack-token`. Needs the running daemon with an unsealed vault.
    Integration(crate::integration_cmd::IntegrationArgs),
    /// Answer workflow steps that wait for approval: `workflow approvals | approve <session>
    /// <step> | deny <session> <step>`.
    Workflow(crate::workflow_cmd::WorkflowArgs),
    /// Packages: `package export <id> <out.zip> | import-git <url> --ref <tag> | plugins`.
    Package(crate::package_cmd::PackageArgs),
    /// Let Bots work on the Bot Swarm repository: `selfhost install [--repo <path>] [--force]`
    /// writes the Builder Bot and its workflows into `<repo>/.bot-swarm/`.
    Selfhost(crate::selfhost_cmd::SelfhostArgs),
    /// Self-update tools: `selfdev check [--repo <path>] [--commit <rev>] [--promote]` builds
    /// a commit in the self-update sandbox and installs nothing.
    Selfdev(crate::selfdev_cmd::SelfdevArgs),
    /// Save a consistent snapshot of `state.db` (safe while the daemon runs). `--list` shows
    /// the snapshots in `<home>/backups/`.
    Backup(crate::storage_cmd::BackupArgs),
    /// Replace `state.db` with a snapshot. Stop the daemon and the desktop app first; the
    /// replaced database is kept in `<home>/backups/`.
    Restore(crate::storage_cmd::RestoreArgs),
    /// Internal stdio-to-UDS MCP bridge spawned by CLI agent harnesses.
    InternalMcpStdio,
    /// Internal SUDO_ASKPASS client helper querying the ephemeral Core askpass socket.
    InternalAskpass,
    /// Internal in-namespace loopback-to-UDS proxy bridge run inside Linux `bwrap --unshare-all`.
    InternalBrowserBridge {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
}

/// `bot-swarm-daemon provider …` subcommands.
#[derive(Debug, Subcommand)]
pub enum ProviderCommand {
    /// Show sign-in status of every provider.
    Status {
        /// Override Bot Swarm home directory.
        #[arg(long)]
        home: Option<PathBuf>,
        /// Print status as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Sign in to a provider (claude, codex, agy, grok, anthropic, openai, gemini, xai).
    Login {
        /// Provider to sign in to.
        provider: String,
        /// Sign-in method: claude `setup-token` (default) | `paste-token` | `api-key`; codex
        /// `browser` (default) | `device-code` | `api-key`; agy `google-oauth` (default) |
        /// `api-key`; grok `browser` (default) | `device-code` | `api-key`;
        /// anthropic/openai/gemini/xai `api-key`.
        #[arg(long)]
        method: Option<String>,
        /// Override Bot Swarm home directory.
        #[arg(long)]
        home: Option<PathBuf>,
    },
    /// Remove a provider's credential.
    Logout {
        /// Provider to sign out of.
        provider: String,
        /// Override Bot Swarm home directory.
        #[arg(long)]
        home: Option<PathBuf>,
    },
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
    /// TCP address (`host:port`, e.g. `0.0.0.0:9443`) for the federation listener. This single
    /// port serves, chosen per connection by TLS ALPN: `bs-pair/1` 1-time pairing with a ticket
    /// from `bot-swarm-daemon pair`, `bs-ws/1` mTLS WebSocket JSON-RPC (mobile app), and
    /// `bs-peer/1` (or no ALPN) framed mTLS JSON-RPC (peer nodes). RPC needs a paired, pinned
    /// client certificate. Without this flag the node accepts no remote connections.
    #[arg(long, verbatim_doc_comment)]
    pub listen: Option<String>,
    /// Do not announce the federation listener with LAN mDNS (`_botswarm._tcp.local.`) or
    /// browse for paired peers on the LAN. Discovery never pairs: only nodes already paired
    /// with `pair` are dialed for group chat sync.
    #[arg(long)]
    pub no_mdns: bool,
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
    /// Advertised `host:port` embedded in the `bspair://` ticket. Must reach the running daemon's
    /// `run --listen` port (the same port then carries the mTLS RPC connection). Without it, the
    /// daemon advertises its listener address, or this machine's LAN address if the listener is
    /// bound to all interfaces. Pass it for Tailscale or NAT addresses.
    #[arg(long)]
    pub endpoint: Option<String>,
    /// Role the node grants the paired device: `admin-client` (phone, desktop) or `peer-node`
    /// (another node). It goes into the ticket; the device cannot choose another role.
    #[arg(long, value_enum)]
    pub role: CliPeerRole,
}

#[derive(Debug, Args)]
pub struct UnpairArgs {
    /// Override Bot Swarm home directory.
    #[arg(long)]
    pub home: Option<PathBuf>,
    /// Node id of the peer to unpair (see `bot-swarm-daemon peers`).
    pub peer_id: String,
}

#[derive(Debug, Args)]
pub struct VaultPassphraseArgs {
    /// Override Bot Swarm home directory.
    #[arg(long)]
    pub home: Option<PathBuf>,
    /// Read the passphrase from the first line of this file (for automation). Without it, the
    /// passphrase is typed at a hidden prompt, or read as one line from stdin when stdin is not
    /// a terminal. It is never taken from the command line (review-3 S-L1).
    #[arg(long, value_name = "PATH")]
    pub passphrase_file: Option<PathBuf>,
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
    /// Federation listener address passed to `run --listen` (pairing, mobile mTLS WebSocket,
    /// and peer mTLS share this port).
    #[arg(long, default_value = "0.0.0.0:9443", conflicts_with = "no_listen")]
    pub listen: String,
    /// Run the service without a federation listener (no pairing, no remote clients or peers).
    #[arg(long)]
    pub no_listen: bool,
    /// Run the daemon (and every agent it starts) as this dedicated system user (`User=`).
    /// Create the user first and give it the Bot Swarm home. System units only.
    #[arg(long, conflicts_with = "user")]
    pub run_as: Option<String>,
    /// `HOME` for the daemon and its agents (agent CLI config lives there). Defaults to `$HOME`
    /// for `--user`, else the home of the `--run-as` user (or root). It must not be the Bot Swarm
    /// home or inside it.
    #[arg(long, value_name = "PATH")]
    pub service_home: Option<PathBuf>,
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

/// `true` for `localhost` and loopback IP literals.
fn is_loopback_host(host: &str) -> bool {
    host.eq_ignore_ascii_case("localhost")
        || host
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.is_loopback())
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
            runtime.configure_federation(FederationServices {
                lan: if args.no_mdns {
                    LanDiscoveryMode::Off
                } else {
                    LanDiscoveryMode::Mdns
                },
                ..FederationServices::default()
            });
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
            let (host, port) = match args.endpoint.as_deref() {
                Some(endpoint) => {
                    let (host, port) = parse_endpoint_host_port(endpoint)?;
                    if is_loopback_host(&host) {
                        eprintln!(
                            "warning: {host} is a loopback address; only this machine can use the ticket"
                        );
                    }
                    (Some(host), Some(port))
                }
                None => (None, None),
            };
            let sock_path = admin_socket_path(&AppPaths::new(&home));
            let intended_role: PeerRole = args.role.into();

            // Tickets live in the running daemon's memory (single-use, 5 min TTL), so only the
            // running daemon can mint one that its federation listener will accept.
            let resp = query_admin_uds(
                &sock_path,
                &AdminRequest::Pair {
                    host,
                    port,
                    role: intended_role,
                },
            )
                .await
                .with_context(|| {
                    format!(
                        "cannot reach the running daemon at {}; start `bot-swarm-daemon run --listen <host:port>` first",
                        sock_path.display()
                    )
                })?;
            match resp {
                AdminResponse::Pair {
                    banner, endpoint, ..
                } => {
                    println!("This ticket pairs a device as: {intended_role}");
                    println!("Devices connect to: {endpoint}");
                    println!("{banner}");
                    Ok(())
                }
                AdminResponse::Error { message } => bail!("admin pair error: {message}"),
                other => bail!("unexpected admin pair response: {other:?}"),
            }
        }
        HeadlessCommand::Peers(args) => {
            let home = resolve_home_dir(args.home.as_deref())?;
            let sock_path = admin_socket_path(&AppPaths::new(&home));
            let peers = match query_admin_uds(&sock_path, &AdminRequest::ListPeers).await {
                Ok(AdminResponse::Peers { peers }) => peers,
                Ok(AdminResponse::Error { message }) => bail!("admin error: {message}"),
                Ok(other) => bail!("unexpected admin response: {other:?}"),
                Err(_) => offline_peers_store(&home).await?.list_peers().await?,
            };
            if args.json {
                println!("{}", serde_json::to_string_pretty(&peers)?);
            } else if peers.is_empty() {
                println!("No paired peers.");
            } else {
                for peer in peers {
                    println!(
                        "{}  role={}  cert={}  last_endpoint={}",
                        peer.peer_id,
                        peer.role,
                        peer.cert_sha256_hex,
                        peer.last_endpoint.as_deref().unwrap_or("-")
                    );
                }
            }
            Ok(())
        }
        HeadlessCommand::Unpair(args) => {
            let home = resolve_home_dir(args.home.as_deref())?;
            let sock_path = admin_socket_path(&AppPaths::new(&home));
            let request = AdminRequest::Unpair {
                peer_id: args.peer_id.clone(),
            };
            let removed = match query_admin_uds(&sock_path, &request).await {
                Ok(AdminResponse::Unpaired { removed, .. }) => removed,
                Ok(AdminResponse::Error { message }) => bail!("admin unpair error: {message}"),
                Ok(other) => bail!("unexpected admin response: {other:?}"),
                // The daemon is not running: no live connections, so edit state.db directly.
                Err(_) => {
                    let peer_id = NodeId::from_str(&args.peer_id)
                        .with_context(|| format!("invalid peer id `{}`", args.peer_id))?;
                    offline_peers_store(&home)
                        .await?
                        .remove_peer(&peer_id)
                        .await?
                }
            };
            if removed {
                println!("Unpaired {}.", args.peer_id);
                Ok(())
            } else {
                bail!("`{}` is not a paired peer", args.peer_id)
            }
        }
        HeadlessCommand::InitVault(args) => {
            let home = resolve_home_dir(args.home.as_deref())?;
            let passphrase = read_passphrase(args.passphrase_file.as_deref(), true)?;
            let paths = AppPaths::new(&home);
            paths.ensure_base_dirs().await?;
            let vault = EncryptedFileVault::open_with_systemd_cred_dir(paths.vault_dir(), None)?;
            vault.initialize_with_passphrase(&passphrase)?;
            println!(
                "Initialized encrypted vault at {}",
                vault.vault_file_path().display()
            );
            Ok(())
        }
        HeadlessCommand::Unseal(args) => {
            let home = resolve_home_dir(args.home.as_deref())?;
            let passphrase = read_passphrase(args.passphrase_file.as_deref(), false)?;
            let sock_path = admin_socket_path(&AppPaths::new(&home));
            let request = AdminRequest::Unseal {
                passphrase: AdminSecret(passphrase.as_str().to_owned()),
            };
            match query_admin_uds(&sock_path, &request).await? {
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
                None => {
                    std::env::current_exe().context("failed to determine current executable")?
                }
            };
            let output_path = args
                .output
                .unwrap_or_else(|| default_systemd_unit_path(&home, args.user));
            let service_home = resolve_service_home(
                args.service_home.as_deref(),
                args.user,
                args.run_as.as_deref(),
            )?;
            let written = write_systemd_unit_file(
                &output_path,
                &ServiceUnitOptions {
                    bin_path: &bin_path,
                    home_dir: &home,
                    user_mode: args.user,
                    enable_systemd_creds: args.systemd_creds,
                    listen_addr: (!args.no_listen).then_some(args.listen.as_str()),
                    run_as: args.run_as.as_deref(),
                    service_home: Some(&service_home),
                },
            )?;
            println!(
                "Wrote systemd unit to {}:\n{written}",
                output_path.display()
            );
            Ok(())
        }
        HeadlessCommand::Provider(cmd) => match cmd {
            ProviderCommand::Status { home, json } => {
                let home = resolve_home_dir(home.as_deref())?;
                provider_cli::provider_status(&home, json).await
            }
            ProviderCommand::Login {
                provider,
                method,
                home,
            } => {
                let home = resolve_home_dir(home.as_deref())?;
                provider_cli::provider_login(&home, &provider, method.as_deref()).await
            }
            ProviderCommand::Logout { provider, home } => {
                let home = resolve_home_dir(home.as_deref())?;
                provider_cli::provider_logout(&home, &provider).await
            }
        },
        HeadlessCommand::Backup(args) => {
            let home = resolve_home_dir(args.home.as_deref())?;
            println!("{}", crate::storage_cmd::run_backup(&home, &args).await?);
            Ok(())
        }
        HeadlessCommand::Restore(args) => {
            let home = resolve_home_dir(args.home.as_deref())?;
            println!("{}", crate::storage_cmd::run_restore(&home, &args).await?);
            Ok(())
        }
        HeadlessCommand::Sandbox(args) => {
            let home = resolve_home_dir(args.home.as_deref())?;
            crate::sandbox_cmd::run_sandbox_command(&home, args.command).await
        }
        HeadlessCommand::Workflow(args) => {
            let home = resolve_home_dir(args.home.as_deref())?;
            crate::workflow_cmd::run_workflow_command(&home, args.command).await
        }
        HeadlessCommand::Package(args) => {
            let home = resolve_home_dir(args.home.as_deref())?;
            crate::package_cmd::run_package_command(&home, args.command).await
        }
        HeadlessCommand::Selfhost(args) => crate::selfhost_cmd::run(args).await,
        HeadlessCommand::Selfdev(args) => {
            let home = resolve_home_dir(args.home.as_deref())?;
            crate::selfdev_cmd::run(&home, args.command).await
        }
        HeadlessCommand::Integration(args) => {
            let home = resolve_home_dir(args.home.as_deref())?;
            crate::integration_cmd::run_integration_command(&home, args.command).await
        }
        HeadlessCommand::Secret(args) => {
            let home = resolve_home_dir(args.home.as_deref())?;
            crate::secret_cmd::run_secret_command(&home, args.command).await
        }
        HeadlessCommand::Access(args) => {
            let home = resolve_home_dir(args.home.as_deref())?;
            crate::access_cmd::run_access_command(&home, args.command).await
        }
        HeadlessCommand::Security(args) => {
            let home = resolve_home_dir(args.home.as_deref())?;
            crate::security_cmd::run_security_command(&home, args.command).await
        }
        HeadlessCommand::Browser(args) => {
            let home = resolve_home_dir(args.home.as_deref())?;
            crate::browser_cmd::run_browser_command(&home, args.command).await
        }
        HeadlessCommand::Mcp(args) => {
            let home = resolve_home_dir(args.home.as_deref())?;
            crate::mcp_cmd::run_mcp_command(&home, args.command).await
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
        HeadlessCommand::InternalBrowserBridge { args } => {
            let code = bs_browser::run_browser_proxy_bridge_from_args(args)
                .map_err(|e| anyhow::anyhow!("internal-browser-bridge failed: {e}"))?;
            if code != std::process::ExitCode::SUCCESS {
                std::process::exit(1);
            }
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

/// Opens `paired_peers` in `state.db` directly, for when the daemon is not running.
async fn offline_peers_store(home: &Path) -> Result<PairedPeersStore> {
    let paths = AppPaths::new(home);
    let db_path = paths.state_db_path();
    if !db_path.exists() {
        bail!(
            "no node state at {} (the daemon has never run here)",
            db_path.display()
        );
    }
    let db = StorageDb::open_and_migrate(&db_path)
        .await
        .with_context(|| format!("failed to open {}", db_path.display()))?;
    Ok(PairedPeersStore::new(db))
}

/// Reads the vault passphrase without it ever appearing on argv or on screen (review-3 S-L1).
///
/// - `--passphrase-file`: the first line of that file.
/// - stdin is a terminal: a prompt with echo off; `confirm` asks a second time.
/// - otherwise (a pipe, for automation): one line from stdin.
fn read_passphrase(file: Option<&Path>, confirm: bool) -> Result<Zeroizing<String>> {
    if let Some(path) = file {
        return read_passphrase_file(path);
    }
    if std::io::IsTerminal::is_terminal(&std::io::stdin()) {
        let first = prompt_hidden("Vault passphrase: ")?;
        if confirm {
            let second = prompt_hidden("Repeat passphrase: ")?;
            if *first != *second {
                bail!("the passphrases do not match");
            }
        }
        return Ok(first);
    }
    let mut buf = Zeroizing::new(String::with_capacity(PASSPHRASE_BUF_CAPACITY));
    std::io::stdin()
        .read_line(&mut buf)
        .context("failed to read passphrase from stdin")?;
    trim_line_end(&mut buf);
    Ok(buf)
}

/// Large enough that reading a normal passphrase never reallocates (a reallocation would leave
/// an unwiped copy behind).
const PASSPHRASE_BUF_CAPACITY: usize = 1024;

fn trim_line_end(buf: &mut String) {
    let keep = buf.trim_end_matches(['\r', '\n']).len();
    buf.truncate(keep);
}

fn read_passphrase_file(path: &Path) -> Result<Zeroizing<String>> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let meta = std::fs::metadata(path)
            .with_context(|| format!("failed to read {}", path.display()))?;
        if meta.mode() & 0o077 != 0 {
            eprintln!(
                "warning: {} can be read by other users; run `chmod 600` on it",
                path.display()
            );
        }
    }
    let bytes = Zeroizing::new(
        std::fs::read(path).with_context(|| format!("failed to read {}", path.display()))?,
    );
    let text = std::str::from_utf8(&bytes)
        .with_context(|| format!("{} is not UTF-8 text", path.display()))?;
    let line = text.split(['\r', '\n']).next().unwrap_or_default();
    if line.is_empty() {
        bail!("{} has no passphrase on its first line", path.display());
    }
    Ok(Zeroizing::new(line.to_owned()))
}

/// Prints `prompt` to stderr and reads one line from the terminal on stdin with echo off.
#[cfg(unix)]
fn prompt_hidden(prompt: &str) -> Result<Zeroizing<String>> {
    use std::io::Write;
    use std::os::fd::AsRawFd;

    /// Restores the saved terminal mode on drop, also on an error or a panic.
    struct EchoGuard {
        fd: std::ffi::c_int,
        saved: libc::termios,
    }
    impl Drop for EchoGuard {
        fn drop(&mut self) {
            // SAFETY: `fd` is stdin and `saved` came from `tcgetattr` on it.
            unsafe {
                libc::tcsetattr(self.fd, libc::TCSANOW, &self.saved);
            }
        }
    }

    let fd = std::io::stdin().as_raw_fd();
    // SAFETY: an all-zero `termios` is a valid value; `tcgetattr` fills it in.
    let mut saved: libc::termios = unsafe { std::mem::zeroed() };
    // SAFETY: `fd` is an open descriptor and `saved` is a valid out pointer.
    if unsafe { libc::tcgetattr(fd, &mut saved) } != 0 {
        return Err(std::io::Error::last_os_error()).context("failed to read the terminal mode");
    }
    let mut hidden = saved;
    hidden.c_lflag &= !(libc::ECHO | libc::ECHONL);
    hidden.c_lflag |= libc::ICANON;
    eprint!("{prompt}");
    std::io::stderr().flush().ok();
    // SAFETY: `fd` is an open terminal and `hidden` is a valid termios value.
    if unsafe { libc::tcsetattr(fd, libc::TCSAFLUSH, &hidden) } != 0 {
        return Err(std::io::Error::last_os_error()).context("failed to turn off echo");
    }
    let guard = EchoGuard { fd, saved };
    let mut buf = Zeroizing::new(String::with_capacity(PASSPHRASE_BUF_CAPACITY));
    let read = std::io::stdin().read_line(&mut buf);
    drop(guard);
    eprintln!();
    read.context("failed to read passphrase from the terminal")?;
    trim_line_end(&mut buf);
    Ok(buf)
}

#[cfg(not(unix))]
fn prompt_hidden(_prompt: &str) -> Result<Zeroizing<String>> {
    bail!(
        "no hidden prompt on this platform; use --passphrase-file or pipe the passphrase to stdin"
    )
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

#[cfg(test)]
mod passphrase_tests {
    use super::{read_passphrase_file, trim_line_end, HeadlessCli, HeadlessCommand};
    use anyhow::Result;
    use clap::Parser;

    #[test]
    fn the_passphrase_is_never_accepted_on_argv() {
        for cmd in ["init-vault", "unseal"] {
            assert!(
                HeadlessCli::try_parse_from(["bot-swarm-daemon", cmd, "--passphrase", "hunter2"])
                    .is_err(),
                "{cmd} must refuse --passphrase"
            );
        }
    }

    #[test]
    fn passphrase_file_is_parsed_and_read_up_to_the_first_line_end() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("pass");
        std::fs::write(&path, "correct horse battery\r\nsecond line\n")?;
        let cli = HeadlessCli::try_parse_from([
            "bot-swarm-daemon",
            "unseal",
            "--passphrase-file",
            path.to_str().unwrap_or_default(),
        ])?;
        let HeadlessCommand::Unseal(args) = cli.command else {
            panic!("expected unseal");
        };
        assert_eq!(args.passphrase_file.as_deref(), Some(path.as_path()));
        assert_eq!(
            read_passphrase_file(&path)?.as_str(),
            "correct horse battery"
        );

        std::fs::write(&path, "\nlater")?;
        assert!(read_passphrase_file(&path).is_err());
        assert!(read_passphrase_file(&dir.path().join("missing")).is_err());
        Ok(())
    }

    #[test]
    fn line_ends_are_trimmed_in_place() {
        let mut s = String::from("pass phrase\r\n");
        trim_line_end(&mut s);
        assert_eq!(s, "pass phrase");
    }
}
