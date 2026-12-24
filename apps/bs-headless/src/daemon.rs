//! Core runtime orchestration for the UI-less `bot-swarm-daemon` (`T8.2`, `T8.3`, `T8.6`).

use crate::admin::{bind_admin_uds_listener, handle_admin_stream};
use crate::conn_limits::ConnectionLimits;
use anyhow::{Context, Result};
use bs_core::{
    slug_from_bot_id, AllowAllV1PolicyGate, ApprovalGate, BackgroundSessionRequest, BoxFuture,
    CancellationToken, CoreError, GroupChatPost, GroupChatRouter, PostOptions, RegisteredProject,
    SenderKind, SessionExecutor, SessionScheduler, SystemClock, TriggerScheduler, WorldHub,
};
use bs_federation::mdns::MdnsSdLanDiscoveryBackend;
use bs_federation::{
    accept_federation_stream, authorize_peer_rpc, compute_change_request_payload_sha256,
    BotMentionWakeup, CausalSyncEngine, DeviceIdentity, FederationGossip, FederationIncoming,
    GossipChannel, GossipChannelSource, GossipConfig, GossipRoundReport, LanDiscoveryBackend,
    MdnsServiceAnnouncement, PairedPeerRecord, PairedPeersRegistry, PairedPeersStore,
    PairingTicket, PairingTicketStore, PeerConnection, PeerHello, PeerRole, PeerRpcMessage,
    SignedApprovalVerifier, TailscaleLocalApiTransport, UnixSocketTailscaleTransport,
    WsPeerConnection, DEFAULT_TAILSCALE_SOCKET_PATH,
};
use bs_plugins::{
    register_workflows_catalog, CatalogPrincipal, ExtensionRegistry, OverlayResolver,
};
use bs_proto::{
    BotId, FlowEdge, FlowKind, NodeId, PolicyCheckContext, PolicyGate, ProjectId,
    RemoteCatalogDescriptor, RemoteCatalogItem, RemoteCatalogWithItems, RemoteNodeStatus,
    RemotePendingApprovalsBundle, RemotePendingChangeRequest, RemoteSessionControlAction,
    SessionId, SessionKind, SessionState, TriggerProvenance, VaultLockState,
};
use bs_runtime::{
    AgentRuntime, ApiHarnessDeps, ConfigTrustMonitor, ProjectContext, ProjectRegistrar,
    ProviderAuth, ProviderAuthConfig, RuntimeConfig, RuntimeDeps, SandboxChoice, ScrubberProvider,
};
use bs_sandbox::{MergeOutcome, WorktreeError, WorktreeManager};
use bs_storage::{
    AppPaths, ChangeRequestStatus, HomeLock, ProjectRecord, StorageDb, StoredTrustStatus,
};
use bs_vault::{
    EncryptedFileVault, ReqwestTransport, ScrubberSource, SecretLeaseManager, SecretStore,
    TrackedSecretStore, VaultHttpClient,
};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{broadcast, watch};
use tracing::{debug, info, warn};
use ulid::Ulid;
use zeroize::Zeroizing;

/// Summary status returned by `bot-swarm-daemon status` and local admin IPC.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct NodeStatusReport {
    pub node_id: NodeId,
    pub vault_state: VaultLockState,
    pub paired_peer_count: usize,
    pub active_session_count: usize,
    pub paused: bool,
    pub daemon_running: bool,
}

/// Maximum time a new federation connection may take to finish its TLS (and WebSocket or
/// pairing) handshake before the daemon drops it.
const FEDERATION_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(15);
/// How long running turns get to stop when the daemon shuts down, before their agent process
/// groups are killed.
const SHUTDOWN_DRAIN_TIMEOUT: Duration = Duration::from_secs(10);

/// LAN discovery used next to the federation listener (`T8.4`).
#[derive(Clone, Default)]
pub enum LanDiscoveryMode {
    /// No LAN advertisement or browsing.
    #[default]
    Off,
    /// Real mDNS (`_botswarm._tcp.local.`) on UDP 5353.
    Mdns,
    /// A caller-supplied backend (tests share an in-memory one between nodes).
    Custom(Arc<dyn LanDiscoveryBackend>),
}

impl std::fmt::Debug for LanDiscoveryMode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Off => "Off",
            Self::Mdns => "Mdns",
            Self::Custom(_) => "Custom",
        })
    }
}

/// Peer discovery and group chat gossip around the federation listener (`T8.4`, `T8.5`).
///
/// Discovery only finds addresses. The daemon dials only nodes that are already in
/// `paired_peers` with role `PeerNode`, and every dial pins that peer's certificate.
#[derive(Debug, Clone)]
pub struct FederationServices {
    /// LAN discovery. The library default is off so embedded nodes and tests stay quiet on the
    /// network; `bot-swarm-daemon run` turns mDNS on unless `--no-mdns` is given.
    pub lan: LanDiscoveryMode,
    /// Tailscale LocalAPI socket, used as a discovery source when the socket exists.
    pub tailscale_socket: Option<PathBuf>,
    /// Gossip timing and backoff.
    pub gossip: GossipConfig,
    /// Run gossip rounds every `gossip.interval` while the listener is up. When `false`,
    /// rounds run only through [`HeadlessNodeRuntime::run_gossip_round`].
    pub gossip_loop: bool,
}

impl Default for FederationServices {
    fn default() -> Self {
        Self {
            lan: LanDiscoveryMode::Off,
            tailscale_socket: Some(PathBuf::from(DEFAULT_TAILSCALE_SOCKET_PATH)),
            gossip: GossipConfig::default(),
            gossip_loop: true,
        }
    }
}

/// Optional overrides for [`HeadlessNodeRuntime::boot_with_options`].
#[derive(Default)]
pub struct HeadlessBootOptions {
    /// Explicit `systemd-creds` credentials directory (`None` disables unattended unseal).
    pub systemd_cred_dir: Option<PathBuf>,
    /// Replaces the node's default [`SessionExecutor`] (for embedding hosts and integration tests).
    pub session_executor: Option<Arc<dyn SessionExecutor>>,
}

impl std::fmt::Debug for HeadlessBootOptions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HeadlessBootOptions")
            .field("systemd_cred_dir", &self.systemd_cred_dir)
            .field("session_executor", &self.session_executor.is_some())
            .finish()
    }
}

/// Builds the production agent runtime for a headless node: CLI harnesses in the kernel
/// sandbox (Landlock / nono, fail closed if absent), API harnesses with vault-backed key leases,
/// and the Core MCP server at `~/.bot-swarm/run/mcp.sock`.
fn build_headless_agent_runtime(
    config: RuntimeConfig,
    node_id: &NodeId,
    db: &StorageDb,
    world_hub: &Arc<WorldHub>,
    policy_gate: &Arc<dyn PolicyGate>,
    store: &Arc<TrackedSecretStore>,
    providers: Arc<ProviderAuth>,
) -> AgentRuntime {
    // Rebuilt after a change or an unseal; empty while the vault is sealed.
    let scrub_store = Arc::clone(store);
    let scrubber: ScrubberProvider = Arc::new(move || scrub_store.scrubber());
    let api = ReqwestTransport::new().ok().map(|transport| {
        let leases = Arc::new(SecretLeaseManager::new(
            Arc::clone(store) as Arc<dyn SecretStore>
        ));
        ApiHarnessDeps {
            http_client: Arc::new(VaultHttpClient::new(
                Arc::clone(&leases),
                Arc::clone(store) as Arc<dyn ScrubberSource>,
                Arc::new(transport),
            )),
            leases,
        }
    });
    AgentRuntime::new(
        config,
        RuntimeDeps {
            node_id: node_id.clone(),
            db: db.clone(),
            world_hub: Arc::clone(world_hub),
            policy_gate: Arc::clone(policy_gate),
            scrubber,
            sandbox: SandboxChoice::AutoDetect,
            api,
            runner_override: None,
            providers: Some(providers),
        },
    )
}

/// Provider credentials for CLI harnesses live in the encrypted vault (unseal it first).
fn build_headless_providers(
    config: &RuntimeConfig,
    db: &StorageDb,
    store: &Arc<TrackedSecretStore>,
) -> Arc<ProviderAuth> {
    let providers = ProviderAuth::new(
        ProviderAuthConfig::new(&config.bot_swarm_home, config.search_path.clone()),
        Arc::clone(store) as Arc<dyn SecretStore>,
    )
    .with_audit(db.clone());
    if let Err(err) = providers.ensure_dirs() {
        warn!(error = %err, "could not create provider directories");
    }
    Arc::new(providers)
}

/// Complete in-process runtime for a headless Bot Swarm node.
pub struct HeadlessNodeRuntime {
    /// Exclusive lock on the home, held for the runtime's whole life (review-3 R8).
    _home_lock: HomeLock,
    paths: AppPaths,
    db: StorageDb,
    identity: DeviceIdentity,
    vault: Arc<EncryptedFileVault>,
    world_hub: Arc<WorldHub>,
    browser: Option<Arc<bs_browser::BrowserManager>>,
    browser_secret_providers: Option<Arc<bs_vault::BrowserSecretProviderRegistry>>,
    mcp_servers: Arc<bs_runtime::McpServerManager>,
    approval_gate: Arc<ApprovalGate>,
    approval_verifier: Arc<SignedApprovalVerifier>,
    peers_store: PairedPeersStore,
    peers_registry: Arc<PairedPeersRegistry>,
    ticket_store: Arc<PairingTicketStore>,
    causal_sync: Arc<CausalSyncEngine>,
    session_scheduler: Arc<SessionScheduler>,
    group_chat: Arc<GroupChatRouter>,
    trigger_scheduler: Arc<TriggerScheduler>,
    extension_registry: Arc<ExtensionRegistry>,
    /// Logic plugins of the installed packages (`T5.1`).
    logic_plugins: Arc<bs_runtime::LogicPluginHost>,
    paused: Arc<AtomicBool>,
    shutdown: CancellationToken,
    worktree_manager: Arc<WorktreeManager>,
    federation_addr: watch::Sender<Option<SocketAddr>>,
    providers: Arc<ProviderAuth>,
    /// Watches pinned `bot.toml` / `project.toml` files (`SEC-S2`). `None` if the file watcher
    /// could not start (the executor still checks `bot.toml` before every turn).
    config_monitor: Option<Arc<ConfigTrustMonitor>>,
    /// Trigger engines of every trusted Bot (`T4.1`–`T4.3`).
    triggers: Arc<bs_runtime::trigger_host::TriggerHost>,
    /// Signed webhooks and Slack Socket Mode (`T4.3`).
    integrations: Arc<bs_runtime::integrations::IntegrationService>,
    /// `[[context]]` mounts of trusted Projects, for the paired-device context search.
    project_context: ProjectContext,
    /// Discovery and gossip settings (`T8.4`, `T8.5`).
    federation_services: Mutex<FederationServices>,
    /// LAN backend in use, created on first need.
    lan_backend: Mutex<Option<Arc<dyn LanDiscoveryBackend>>>,
    /// Gossip driver, created on first need.
    gossip: Mutex<Option<Arc<FederationGossip>>>,
    /// Announces unpaired peers so their live connections close (`review-3 F13`).
    peer_revocations: broadcast::Sender<NodeId>,
    /// Caps and per-IP throttle for the federation listener (`review-3 F16`).
    connection_limits: Arc<ConnectionLimits>,
}

impl std::fmt::Debug for HeadlessNodeRuntime {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HeadlessNodeRuntime")
            .field("home_dir", &self.paths.home_dir())
            .field("node_id", self.identity.peer_id())
            .field("paused", &self.paused.load(Ordering::Relaxed))
            .finish_non_exhaustive()
    }
}

impl HeadlessNodeRuntime {
    /// Boots the headless runtime at `home_dir`, consulting `CREDENTIALS_DIRECTORY` if set.
    pub async fn boot(home_dir: impl Into<PathBuf>) -> Result<Self> {
        let env_cred_dir = std::env::var_os("CREDENTIALS_DIRECTORY").map(PathBuf::from);
        Self::boot_with_systemd_cred_dir(home_dir, env_cred_dir.as_deref()).await
    }

    /// Boots the headless runtime at `home_dir` with an explicit optional `systemd-creds` directory.
    pub async fn boot_with_systemd_cred_dir(
        home_dir: impl Into<PathBuf>,
        systemd_cred_dir: Option<&Path>,
    ) -> Result<Self> {
        Self::boot_with_options(
            home_dir,
            HeadlessBootOptions {
                systemd_cred_dir: systemd_cred_dir.map(Path::to_path_buf),
                session_executor: None,
            },
        )
        .await
    }

    /// Boots the headless runtime at `home_dir` with explicit [`HeadlessBootOptions`].
    pub async fn boot_with_options(
        home_dir: impl Into<PathBuf>,
        options: HeadlessBootOptions,
    ) -> Result<Self> {
        let systemd_cred_dir = options.systemd_cred_dir.as_deref();
        let paths = AppPaths::new(home_dir);
        // One owner per home: a second daemon (or the desktop app) on the same home would
        // steal the sockets, recover live sessions and fire timers twice (review-3 R8).
        let home_lock = HomeLock::acquire(paths.home_dir())?;
        paths
            .ensure_base_dirs()
            .await
            .context("failed to initialize bot-swarm directories")?;

        let db = StorageDb::open_and_migrate(paths.state_db_path())
            .await
            .context("failed to open and migrate state.db")?;

        let node_json = paths.node_json_path();
        let identity = if node_json.exists() {
            DeviceIdentity::load_from_file(&node_json)
                .with_context(|| format!("failed to load {}", node_json.display()))?
        } else {
            let generated = DeviceIdentity::generate(NodeId::new_ulid(), PeerRole::PeerNode)
                .context("failed to generate node DeviceIdentity")?;
            generated
                .save_to_0600_file(&node_json)
                .with_context(|| format!("failed to persist {}", node_json.display()))?;
            generated
        };

        let node_id = identity.peer_id().clone();
        let vault = Arc::new(
            EncryptedFileVault::open_with_systemd_cred_dir(paths.vault_dir(), systemd_cred_dir)
                .context("failed to open EncryptedFileVault")?,
        );

        let world_hub = Arc::new(WorldHub::with_local_node_id(node_id.clone()));
        world_hub
            .hydrate_from_storage(&db)
            .await
            .context("failed to hydrate WorldHub from storage")?;

        let policy_gate: Arc<dyn PolicyGate> = Arc::new(AllowAllV1PolicyGate::new(db.clone()));
        let runtime_config = RuntimeConfig::for_app_paths(&paths);
        // Every writer uses this one store, so the scrubber hears about every change.
        let secret_store = Arc::new(TrackedSecretStore::new(
            Arc::clone(&vault) as Arc<dyn SecretStore>
        ));
        let providers = build_headless_providers(&runtime_config, &db, &secret_store);
        let agent_runtime = build_headless_agent_runtime(
            runtime_config,
            &node_id,
            &db,
            &world_hub,
            &policy_gate,
            &secret_store,
            Arc::clone(&providers),
        );
        // Embedding hosts and integration tests may replace the production executor.
        let executor = options
            .session_executor
            .unwrap_or_else(|| agent_runtime.executor());
        let session_scheduler = Arc::new(SessionScheduler::new(
            node_id.clone(),
            db.clone(),
            Arc::clone(&world_hub),
            Arc::clone(&policy_gate),
            executor,
            Arc::new(WorktreeManager::new()),
        ));
        register_trusted_projects_and_bots(&db, &paths, &session_scheduler)
            .await
            .context("failed to register projects and bots with the session scheduler")?;
        // Checks every pinned config now (it can change while the daemon is stopped), then
        // follows edits made outside Bot Swarm (`SEC-S2`, `T1.5`).
        let registrar_paths = paths.clone();
        let register_project: ProjectRegistrar = Arc::new(move |project| {
            let paths = registrar_paths.clone();
            Box::pin(async move {
                let repo_root = project_repo_root(&project).await;
                registered_project(&paths, project, repo_root)
            })
        });
        let config_monitor = match ConfigTrustMonitor::start(
            db.clone(),
            Arc::clone(&world_hub),
            Arc::clone(&session_scheduler),
            register_project,
        )
        .await
        {
            Ok(monitor) => Some(Arc::new(monitor)),
            Err(err) => {
                warn!(error = %err, "config file watcher did not start");
                None
            }
        };
        // After registration, so requeued sessions find their bots: binds the Core MCP socket
        // and requeues/fails sessions interrupted by the last stop.
        // One router for the MCP tools and peer `SendChatReq`, so both use the same anti-loop
        // state (`T3.3`). `start` attaches it to the scheduler.
        let group_chat = Arc::new(GroupChatRouter::new(
            node_id.clone(),
            db.clone(),
            Arc::clone(&world_hub),
            Arc::clone(&policy_gate),
        ));
        agent_runtime
            .start(&session_scheduler, Some(Arc::clone(&group_chat)), None)
            .await
            .context("failed to start agent runtime")?;

        // Pause All Bots & Triggers: the scheduler's flag, shared with the trigger engines, so
        // one switch stops triggers, new turns and group chat wakes (review-3 R22).
        let paused = session_scheduler.pause_flag();
        let trigger_scheduler = Arc::new(TriggerScheduler::new(
            node_id.clone(),
            db.clone(),
            Arc::clone(&session_scheduler),
            Arc::clone(&policy_gate),
            Arc::new(SystemClock::new()),
            Arc::clone(&paused),
        ));
        // The daemon loop ticks the timers itself; the host loads every trusted Bot's triggers,
        // follows Bot changes, and runs the OS-event engine.
        let triggers = bs_runtime::trigger_host::TriggerHost::with_timer_scheduler(
            node_id.clone(),
            db.clone(),
            Arc::clone(&world_hub),
            Arc::clone(&session_scheduler),
            Arc::clone(&policy_gate),
            Arc::clone(&paused),
            Arc::new(SystemClock::new()),
            Arc::clone(&trigger_scheduler),
        );
        triggers
            .start(bs_runtime::trigger_host::TriggerHostOptions {
                run_timer_loop: false,
                watch_os_events: true,
            })
            .await;
        let integrations = bs_runtime::integrations::IntegrationService::new(
            db.clone(),
            Arc::clone(providers.store()),
            Arc::clone(triggers.integrations()),
            agent_runtime.vault_http(),
        );
        integrations.apply().await;

        let overlay = OverlayResolver::from_app_paths(&paths);
        let approval_gate = Arc::new(ApprovalGate::new(
            db.clone(),
            Arc::clone(&world_hub),
            overlay,
        ));
        // Before anything loads packages: an installed package runs only with a passing review.
        approval_gate.package_reviews().load().await?;
        agent_runtime.attach_approval_gate(Arc::clone(&approval_gate));
        let project_context = agent_runtime.project_context();
        let approval_verifier = Arc::new(SignedApprovalVerifier::new(node_id.clone(), db.clone()));
        approval_verifier
            .ensure_table()
            .await
            .context("failed to initialize consumed_signed_approvals table")?;

        let peers_store = PairedPeersStore::new(db.clone());
        peers_store
            .ensure_table()
            .await
            .context("failed to initialize paired_peers table")?;
        let peers_registry = Arc::new(
            PairedPeersRegistry::load_from_store(peers_store.clone())
                .await
                .context("failed to load paired_peers registry")?,
        );
        let ticket_store = Arc::new(PairingTicketStore::new());
        // One persisted HLC per node: sync observes every ingested message on the clock that
        // stamps local posts (review-3 F4).
        // It signs the messages this node originates, so peers can relay them (review-3 F5).
        let causal_sync = Arc::new(
            CausalSyncEngine::with_clock(node_id, db.clone(), group_chat.node_clock())
                .with_signing_identity(&identity),
        );
        wire_remote_mentions(&causal_sync, &group_chat, &db);

        let workflows_dir = paths.home_dir().join("workflows");
        tokio::fs::create_dir_all(&workflows_dir)
            .await
            .context("failed to initialize workflows directory")?;
        // The runtime's registry also holds the tools and catalogs of logic plugins.
        let extension_registry = Arc::new(agent_runtime.extension_registry());
        let logic_plugins = agent_runtime.logic_plugins();
        let browser = agent_runtime.browser();
        let browser_secret_providers = agent_runtime.browser_secret_providers();
        let mcp_servers = agent_runtime.mcp_servers();
        register_workflows_catalog(&extension_registry, vec![workflows_dir])
            .context("failed to register built-in workflows catalog")?;

        Ok(Self {
            _home_lock: home_lock,
            paths,
            db,
            identity,
            vault,
            world_hub,
            browser,
            browser_secret_providers,
            mcp_servers,
            approval_gate,
            approval_verifier,
            peers_store,
            peers_registry,
            ticket_store,
            causal_sync,
            session_scheduler,
            group_chat,
            trigger_scheduler,
            extension_registry,
            logic_plugins,
            paused,
            shutdown: CancellationToken::new(),
            worktree_manager: Arc::new(WorktreeManager::new()),
            federation_addr: watch::channel(None).0,
            providers,
            config_monitor,
            triggers,
            integrations,
            project_context,
            federation_services: Mutex::new(FederationServices::default()),
            lan_backend: Mutex::new(None),
            gossip: Mutex::new(None),
            peer_revocations: broadcast::channel(64).0,
            connection_limits: Arc::new(ConnectionLimits::default()),
        })
    }

    /// Replaces the discovery and gossip settings. Call before [`Self::run_until_shutdown`];
    /// a LAN backend or gossip driver already created is dropped and built again.
    pub fn configure_federation(&self, services: FederationServices) {
        *lock(&self.federation_services) = services;
        *lock(&self.lan_backend) = None;
        *lock(&self.gossip) = None;
    }

    pub fn browser(&self) -> Option<&Arc<bs_browser::BrowserManager>> {
        self.browser.as_ref()
    }

    pub fn browser_secret_providers(
        &self,
    ) -> Option<&Arc<bs_vault::BrowserSecretProviderRegistry>> {
        self.browser_secret_providers.as_ref()
    }

    pub fn mcp_servers(&self) -> &Arc<bs_runtime::McpServerManager> {
        &self.mcp_servers
    }

    /// Returns the LAN discovery backend, starting it on first use (`None` when off or when
    /// mDNS cannot start).
    fn lan_backend(&self) -> Option<Arc<dyn LanDiscoveryBackend>> {
        let mut guard = lock(&self.lan_backend);
        if let Some(existing) = guard.as_ref() {
            return Some(Arc::clone(existing));
        }
        let mode = lock(&self.federation_services).lan.clone();
        let backend: Arc<dyn LanDiscoveryBackend> = match mode {
            LanDiscoveryMode::Off => return None,
            LanDiscoveryMode::Custom(backend) => backend,
            LanDiscoveryMode::Mdns => match MdnsSdLanDiscoveryBackend::new() {
                Ok(backend) => Arc::new(backend),
                Err(err) => {
                    warn!(error = %err, "LAN mDNS discovery did not start");
                    return None;
                }
            },
        };
        *guard = Some(Arc::clone(&backend));
        Some(backend)
    }

    /// Returns the gossip driver, building it on first use.
    fn gossip(&self) -> Arc<FederationGossip> {
        if let Some(existing) = lock(&self.gossip).as_ref() {
            return Arc::clone(existing);
        }
        let services = lock(&self.federation_services).clone();
        let mut gossip = FederationGossip::new(
            self.identity.clone(),
            Arc::clone(&self.peers_registry),
            Arc::clone(&self.causal_sync),
            gossip_channel_source(self.db.clone()),
            services.gossip,
        );
        if let Some(lan) = self.lan_backend() {
            gossip = gossip.with_lan(lan);
        }
        if let Some(socket) = services.tailscale_socket.filter(|p| p.exists()) {
            info!(socket = %socket.display(), "Tailscale LocalAPI discovery enabled");
            let transport: Arc<dyn TailscaleLocalApiTransport> =
                Arc::new(UnixSocketTailscaleTransport::new(socket));
            gossip = gossip.with_tailscale(transport);
        }
        let gossip = Arc::new(gossip);
        let mut guard = lock(&self.gossip);
        Arc::clone(guard.get_or_insert(gossip))
    }

    /// Runs one gossip round now: discovers paired peer nodes and pulls their group chat
    /// messages (`T8.5`). The daemon loop calls this every `gossip.interval`.
    pub async fn run_gossip_round(&self) -> GossipRoundReport {
        self.gossip().run_round().await
    }

    /// Announces the federation listener on the LAN and starts the gossip loop.
    async fn start_federation_services(
        &self,
        listen: SocketAddr,
    ) -> (
        Option<Arc<dyn LanDiscoveryBackend>>,
        Option<tokio::task::JoinHandle<()>>,
    ) {
        let lan = self.lan_backend();
        if let Some(lan) = &lan {
            // A wildcard bind advertises every host address (followed as they change).
            let addresses = if listen.ip().is_unspecified() {
                Vec::new()
            } else {
                vec![listen.ip().to_string()]
            };
            let announcement = MdnsServiceAnnouncement::new(
                self.identity.peer_id().clone(),
                listen.port(),
                addresses,
            );
            match lan.announce(announcement).await {
                Ok(()) => info!(
                    port = listen.port(),
                    "federation listener announced on the LAN"
                ),
                Err(err) => warn!(error = %err, "LAN announcement failed"),
            }
        }
        let gossip_loop = lock(&self.federation_services).gossip_loop;
        let handle = gossip_loop.then(|| {
            let gossip = self.gossip();
            let shutdown = self.shutdown.child_token();
            tokio::spawn(gossip.run(shutdown))
        });
        (lan, handle)
    }

    /// Returns the bound address of the federation listener once [`Self::run_until_shutdown`] has
    /// bound it (`None` if the daemon runs without `--listen` or has not bound yet).
    pub fn federation_listen_addr(&self) -> Option<SocketAddr> {
        *self.federation_addr.borrow()
    }

    /// Waits until the federation listener is bound and returns its address (useful with port `0`).
    pub async fn wait_for_federation_listen_addr(&self) -> Result<SocketAddr> {
        let mut rx = self.federation_addr.subscribe();
        let addr = rx
            .wait_for(Option::is_some)
            .await
            .context("federation listener address channel closed")?;
        (*addr).context("federation listener address missing")
    }

    /// Returns the resolved [`AppPaths`] for this runtime.
    pub fn paths(&self) -> &AppPaths {
        &self.paths
    }

    /// Returns the central [`StorageDb`] handle.
    pub fn db(&self) -> &StorageDb {
        &self.db
    }

    /// Returns the node's cryptographic [`DeviceIdentity`].
    pub fn identity(&self) -> &DeviceIdentity {
        &self.identity
    }

    /// Provider sign-in manager (credentials in the encrypted vault).
    pub fn providers(&self) -> &Arc<ProviderAuth> {
        &self.providers
    }

    /// Signed webhooks and Slack Socket Mode of this node.
    pub fn integrations(&self) -> &Arc<bs_runtime::integrations::IntegrationService> {
        &self.integrations
    }

    /// The trigger engines of this node.
    pub fn triggers(&self) -> &Arc<bs_runtime::trigger_host::TriggerHost> {
        &self.triggers
    }

    /// Returns the pinned config file monitor, if its file watcher started.
    pub fn config_monitor(&self) -> Option<&Arc<ConfigTrustMonitor>> {
        self.config_monitor.as_ref()
    }

    /// Returns the encrypted disk vault handle.
    pub fn vault(&self) -> &Arc<EncryptedFileVault> {
        &self.vault
    }

    /// Returns the live [`WorldHub`].
    pub fn world_hub(&self) -> &Arc<WorldHub> {
        &self.world_hub
    }

    /// Returns the logic plugins of this node.
    pub fn logic_plugins(&self) -> &Arc<bs_runtime::LogicPluginHost> {
        &self.logic_plugins
    }

    /// Returns the deterministic [`ApprovalGate`].
    pub fn approval_gate(&self) -> &Arc<ApprovalGate> {
        &self.approval_gate
    }

    /// Returns the [`SignedApprovalVerifier`].
    pub fn approval_verifier(&self) -> &Arc<SignedApprovalVerifier> {
        &self.approval_verifier
    }

    /// Returns the [`PairedPeersStore`].
    pub fn peers_store(&self) -> &PairedPeersStore {
        &self.peers_store
    }

    /// Returns the cached [`PairedPeersRegistry`].
    pub fn peers_registry(&self) -> &Arc<PairedPeersRegistry> {
        &self.peers_registry
    }

    /// Returns the single-use [`PairingTicketStore`].
    pub fn ticket_store(&self) -> &Arc<PairingTicketStore> {
        &self.ticket_store
    }

    /// Returns the group chat router shared by Core MCP, peer `SendChatReq`, and gossip.
    pub fn group_chat(&self) -> &Arc<GroupChatRouter> {
        &self.group_chat
    }

    /// Returns the [`CausalSyncEngine`].
    pub fn causal_sync(&self) -> &Arc<CausalSyncEngine> {
        &self.causal_sync
    }

    /// Returns the [`SessionScheduler`].
    pub fn session_scheduler(&self) -> &Arc<SessionScheduler> {
        &self.session_scheduler
    }

    /// Returns the [`TriggerScheduler`].
    pub fn trigger_scheduler(&self) -> &Arc<TriggerScheduler> {
        &self.trigger_scheduler
    }

    /// Returns the dynamic plugin/workflow [`ExtensionRegistry`].
    pub fn extension_registry(&self) -> &Arc<ExtensionRegistry> {
        &self.extension_registry
    }

    /// Returns the runtime [`CancellationToken`] controlling graceful shutdown.
    pub fn shutdown_token(&self) -> &CancellationToken {
        &self.shutdown
    }

    /// Toggles the global *Pause All Bots & Triggers* flag (`FR-U14`).
    pub fn set_paused(&self, paused: bool) {
        self.paused.store(paused, Ordering::SeqCst);
        self.trigger_scheduler.set_paused(paused);
    }

    /// Returns `true` if triggers and bots are globally paused.
    pub fn is_paused(&self) -> bool {
        self.paused.load(Ordering::SeqCst)
    }

    /// Issues and registers a 5-minute single-use [`PairingTicket`] that pairs a device as `role`.
    pub fn issue_pairing_ticket(&self, host: &str, port: u16, role: PeerRole) -> PairingTicket {
        self.ticket_store
            .issue(host, port, role, &self.identity, current_unix_ms())
    }

    /// Picks the `host:port` a pairing ticket advertises.
    ///
    /// An explicit `host` (and `port`) is used as given. Otherwise the port defaults to the
    /// federation listener's, and the host is the listener's address, or this machine's outbound
    /// LAN address if the listener is bound to all interfaces. A loopback listener, a missing
    /// listener, or no usable address is an error that asks for `--endpoint`, so a ticket never
    /// silently points a phone at itself.
    pub fn resolve_pairing_endpoint(
        &self,
        host: Option<String>,
        port: Option<u16>,
    ) -> Result<(String, u16)> {
        let listener = self.federation_listen_addr();
        let port = match (port, listener) {
            (Some(port), _) => port,
            (None, Some(addr)) => addr.port(),
            (None, None) => anyhow::bail!(
                "the daemon has no federation listener, so devices cannot pair with it; restart \
                 it with `run --listen <host:port>`"
            ),
        };
        if let Some(host) = host {
            return Ok((host, port));
        }
        let Some(addr) = listener else {
            anyhow::bail!(
                "the daemon has no federation listener; restart it with `run --listen <host:port>`"
            );
        };
        let ip = addr.ip();
        if ip.is_loopback() {
            anyhow::bail!(
                "the federation listener is bound to {addr}, which other devices cannot reach; \
                 restart with `run --listen 0.0.0.0:{}` or pass `--endpoint <host:port>`",
                addr.port()
            );
        }
        if !ip.is_unspecified() {
            return Ok((ip.to_string(), port));
        }
        match outbound_lan_ip(ip.is_ipv6()) {
            Some(lan) => Ok((lan.to_string(), port)),
            None => anyhow::bail!(
                "cannot tell which address other devices can reach; pass \
                 `--endpoint <host:port>` (for example the Tailscale or LAN address)"
            ),
        }
    }

    /// Lists the paired peers (devices and nodes this node trusts), ordered by id.
    pub async fn list_paired_peers(&self) -> Result<Vec<PairedPeerRecord>> {
        self.peers_store
            .list_peers()
            .await
            .context("failed to list paired_peers")
    }

    /// Unpairs `peer_id`: removes it from `paired_peers` and the certificate pin cache, so new
    /// connections fail at the TLS handshake, and closes its live RPC connections. Returns `false`
    /// if the peer was not paired.
    pub async fn unpair_peer(&self, peer_id: &NodeId) -> Result<bool> {
        let removed = self
            .peers_registry
            .remove_and_uncache(peer_id)
            .await
            .with_context(|| format!("failed to unpair `{peer_id}`"))?;
        // No receivers just means no live connection.
        let _ = self.peer_revocations.send(peer_id.clone());
        if removed {
            info!(peer_id = %peer_id, "unpaired peer and closed its connections");
        }
        Ok(removed)
    }

    /// `true` while `peer` is still pinned with the same certificate.
    fn is_still_paired(&self, peer: &PairedPeerRecord) -> bool {
        self.peers_registry
            .lookup_by_cert_sha256(&peer.cert_sha256_hex)
            .is_some_and(|rec| rec.peer_id == peer.peer_id)
    }

    /// Decides whether a revocation notice ends `peer`'s connection.
    fn revocation_ends(
        &self,
        peer: &PairedPeerRecord,
        notice: std::result::Result<NodeId, broadcast::error::RecvError>,
    ) -> bool {
        match notice {
            Ok(revoked) => revoked == peer.peer_id,
            Err(broadcast::error::RecvError::Lagged(_)) => !self.is_still_paired(peer),
            Err(broadcast::error::RecvError::Closed) => true,
        }
    }

    /// Collects a point-in-time [`NodeStatusReport`] for CLI and admin IPC callers.
    pub async fn status_report(&self) -> Result<NodeStatusReport> {
        let vault_state = self
            .vault
            .lock_state()
            .context("failed to read vault lock state")?;
        let paired_peer_count = self
            .peers_store
            .list_peers()
            .await
            .context("failed to list paired_peers")?
            .len();
        let active_session_count = self
            .world_hub
            .snapshot()
            .sessions
            .iter()
            .filter(|s| {
                matches!(
                    s.state,
                    SessionState::Queued
                        | SessionState::Thinking
                        | SessionState::Acting
                        | SessionState::WaitingInput
                )
            })
            .count();
        Ok(NodeStatusReport {
            node_id: self.identity.peer_id().clone(),
            vault_state,
            paired_peer_count,
            active_session_count,
            paused: self.is_paused(),
            daemon_running: true,
        })
    }

    /// Dispatches a single [`PeerRpcMessage`] from the authenticated, paired `peer`.
    ///
    /// The request must be allowed for the role `peer` was pinned with at pairing time
    /// ([`authorize_peer_rpc`]); otherwise it fails without touching any state.
    pub async fn handle_peer_rpc_message(
        &self,
        peer: &PairedPeerRecord,
        msg: PeerRpcMessage,
        now_ms: i64,
    ) -> Result<Option<PeerRpcMessage>> {
        authorize_peer_rpc(peer, &msg)?;
        match msg {
            PeerRpcMessage::VaultUnsealReq { passphrase } => {
                let passphrase = Zeroizing::new(passphrase);
                let res = self.vault.unseal(&passphrase);
                let lock_state = self.vault.lock_state().unwrap_or(VaultLockState::Locked);
                match res {
                    Ok(()) => {
                        info!(node_id = %self.identity.peer_id(), "remote unseal succeeded");
                        Ok(Some(PeerRpcMessage::VaultUnsealResp {
                            ok: true,
                            lock_state,
                            error: None,
                        }))
                    }
                    Err(err) => {
                        warn!(node_id = %self.identity.peer_id(), error = %err, "remote unseal rejected");
                        Ok(Some(PeerRpcMessage::VaultUnsealResp {
                            ok: false,
                            lock_state,
                            error: Some(err.to_string()),
                        }))
                    }
                }
            }
            PeerRpcMessage::SignedApprovalSubmit(envelope) => {
                let req_id = envelope.req_id.clone();
                match self
                    .approval_verifier
                    .verify_and_apply_change_request(&envelope, &self.approval_gate, now_ms)
                    .await
                {
                    Ok(resolution) => {
                        info!(
                            req_id = %resolution.req_id,
                            approved = resolution.approved,
                            "applied remote signed approval"
                        );
                        Ok(Some(PeerRpcMessage::SignedApprovalResp {
                            req_id: resolution.req_id,
                            accepted: true,
                            error: None,
                        }))
                    }
                    Err(err) => {
                        warn!(req_id = %req_id, error = %err, "rejected remote signed approval");
                        Ok(Some(PeerRpcMessage::SignedApprovalResp {
                            req_id,
                            accepted: false,
                            error: Some(err.to_string()),
                        }))
                    }
                }
            }
            PeerRpcMessage::WorldSubscribe { .. } => {
                let snapshot = self.world_hub.snapshot();
                Ok(Some(PeerRpcMessage::WorldSnapshot {
                    node_id: self.identity.peer_id().clone(),
                    snapshot,
                }))
            }
            PeerRpcMessage::SyncGroupMessagesReq {
                channel_id,
                since_hlc,
                limit,
                frontier,
                ..
            } => {
                let resp = self
                    .causal_sync
                    .handle_sync_request(
                        &channel_id,
                        since_hlc.as_ref(),
                        frontier.as_deref(),
                        limit,
                    )
                    .await?;
                Ok(Some(resp))
            }
            PeerRpcMessage::ShareContextSnippet(handoff) => {
                let ack = self
                    .causal_sync
                    .handle_share_context_snippet(handoff, now_ms.max(0) as u64)
                    .await?;
                Ok(Some(ack))
            }
            PeerRpcMessage::NodeStatusReq => {
                let report = self.status_report().await?;
                let pending_approval_count = self
                    .db
                    .packages()
                    .list_change_requests(Some(ChangeRequestStatus::Pending))
                    .await?
                    .len();
                Ok(Some(PeerRpcMessage::NodeStatusResp(RemoteNodeStatus {
                    node_id: report.node_id,
                    vault_state: report.vault_state,
                    active_session_count: report.active_session_count,
                    paused: report.paused,
                    pending_approval_count,
                })))
            }
            PeerRpcMessage::NodeSetPausedReq { paused } => {
                self.set_paused(paused);
                Ok(Some(PeerRpcMessage::NodeSetPausedResp { paused }))
            }
            PeerRpcMessage::PendingApprovalsReq => {
                let pending_reqs = self
                    .db
                    .packages()
                    .list_change_requests(Some(ChangeRequestStatus::Pending))
                    .await?;
                let mut change_requests = Vec::with_capacity(pending_reqs.len());
                for req in pending_reqs {
                    let payload_sha256 = compute_change_request_payload_sha256(&req)?;
                    change_requests.push(RemotePendingChangeRequest {
                        req_id: req.req_id,
                        target_package_id: req.target_package_id,
                        rationale: req.rationale,
                        diff_text: req.diff_text,
                        permission_delta: req.permission_delta,
                        payload_sha256,
                        created_at_ms: req.created_at_ms,
                    });
                }
                // Configs waiting for trust are shown on the paired device; trusting them stays
                // on this node (the trusted window or a signed approval of the exact hash).
                let untrusted_configs = bs_runtime::list_untrusted_config_files(&self.db)
                    .await?
                    .into_iter()
                    .map(|file| bs_proto::RemoteUntrustedConfig {
                        config_path: file.path.to_string_lossy().into_owned(),
                        sha256_hex: file.sha256,
                        kind: file.kind.to_owned(),
                    })
                    .collect();
                Ok(Some(PeerRpcMessage::PendingApprovalsResp(
                    RemotePendingApprovalsBundle {
                        node_id: self.identity.peer_id().clone(),
                        change_requests,
                        untrusted_configs,
                        // `sudo` cannot run inside the kernel sandbox, so no askpass prompt
                        // is ever raised (see docs/plan/02, T2.4).
                        askpass_prompts: Vec::new(),
                    },
                )))
            }
            PeerRpcMessage::SendChatReq {
                channel_id,
                project_id,
                bot_id,
                body,
                mentions,
            } => {
                // The shared router stamps the HLC, persists, emits the FlowEdge, applies the
                // anti-loop guard, and wakes the addressed Bots (`T3.3`).
                let mut extra_mentions = mentions;
                if let Some(bot) = &bot_id {
                    extra_mentions.push(slug_from_bot_id(bot));
                }
                let outcome = self
                    .group_chat
                    .post_message_with(
                        GroupChatPost {
                            channel_id,
                            project_id,
                            sender_kind: SenderKind::User,
                            sender_id: "mobile_admin".to_owned(),
                            body,
                            reply_to_msg_id: None,
                        },
                        PostOptions {
                            extra_mentions,
                            from_session: None,
                        },
                    )
                    .await?;
                Ok(Some(PeerRpcMessage::SendChatResp {
                    msg_id: outcome.message.msg_id,
                    hlc: outcome.message.hlc,
                }))
            }
            PeerRpcMessage::SpinOffTaskReq {
                project_id,
                bot_id,
                origin_session_id,
                title,
                prompt,
                use_worktree,
            } => {
                let session_id = self
                    .spin_off_remote_task(
                        project_id,
                        bot_id,
                        origin_session_id,
                        title,
                        prompt,
                        use_worktree,
                    )
                    .await?;
                Ok(Some(PeerRpcMessage::SpinOffTaskResp { session_id }))
            }
            PeerRpcMessage::SessionControlReq { session_id, action } => {
                let (ok, detail) = match action {
                    RemoteSessionControlAction::Cancel => {
                        match self.session_scheduler.cancel_session(&session_id).await {
                            Ok(()) => (true, "Session cancelled".to_owned()),
                            Err(CoreError::SessionNotFound(_)) => {
                                (false, "session not found".to_owned())
                            }
                            Err(err) => (false, format!("cancel failed: {err}")),
                        }
                    }
                    RemoteSessionControlAction::Steer { message } => {
                        match self
                            .session_scheduler
                            .steer_session(&session_id, message.clone())
                            .await
                        {
                            Ok(()) => (true, format!("Steered: {message}")),
                            Err(CoreError::SessionNotFound(_)) => (
                                false,
                                "session is not running (unknown or already finished)".to_owned(),
                            ),
                            Err(err) => (false, format!("steer failed: {err}")),
                        }
                    }
                    RemoteSessionControlAction::MergeWorktree => {
                        self.merge_session_worktree(&session_id, now_ms).await
                    }
                };

                Ok(Some(PeerRpcMessage::SessionControlResp {
                    session_id,
                    ok,
                    detail: Some(detail),
                }))
            }
            PeerRpcMessage::CatalogListReq { .. } => {
                // Only admin clients (the user's paired devices) may list catalogs
                // (`authorize_peer_rpc`); a launch is checked against the target Bot/Project.
                let principal = CatalogPrincipal::User;
                let descriptors = self
                    .extension_registry
                    .list_catalogs(&principal)
                    .map_err(|err| anyhow::anyhow!("failed to list catalogs: {err}"))?;
                let mut catalogs = Vec::with_capacity(descriptors.len());
                for desc in descriptors {
                    let items = self
                        .extension_registry
                        .list_catalog_items(&desc.catalog_id, &principal)
                        .await
                        .map_err(|err| {
                            anyhow::anyhow!(
                                "failed to list items for catalog `{}`: {err}",
                                desc.catalog_id
                            )
                        })?;
                    let remote_desc: RemoteCatalogDescriptor =
                        serde_json::from_value(serde_json::to_value(&desc)?)?;
                    let remote_items: Vec<RemoteCatalogItem> =
                        serde_json::from_value(serde_json::to_value(&items)?)?;
                    catalogs.push(RemoteCatalogWithItems {
                        descriptor: remote_desc,
                        items: remote_items,
                    });
                }
                Ok(Some(PeerRpcMessage::CatalogListResp {
                    node_id: self.identity.peer_id().clone(),
                    catalogs,
                }))
            }
            PeerRpcMessage::CatalogLaunchReq {
                catalog_id,
                item_id,
                project_id,
                bot_id,
                params,
            } => {
                // The session runs for this Bot and Project: the plugin's
                // `permissions.agents` must allow them (review-3 P8).
                self.extension_registry
                    .check_catalog_access(
                        &catalog_id,
                        &CatalogPrincipal::Agent {
                            bot_id: bot_id.as_ref().map(|b| b.as_str().to_owned()),
                            project_id: project_id.as_ref().map(|p| p.as_str().to_owned()),
                        },
                    )
                    .map_err(|err| anyhow::anyhow!("catalog `{catalog_id}`: {err}"))?;
                if catalog_id == bs_runtime::workflows::WORKFLOWS_CATALOG_ID {
                    let started = self
                        .launch_workflow(item_id, project_id, bot_id, params)
                        .await?;
                    return Ok(Some(PeerRpcMessage::CatalogLaunchResp {
                        session_id: started.session_id,
                        workflow_run_id: Some(started.run_id),
                    }));
                }
                let session_id = self
                    .launch_catalog_task(catalog_id, item_id, project_id, bot_id, params)
                    .await?;
                Ok(Some(PeerRpcMessage::CatalogLaunchResp {
                    session_id,
                    workflow_run_id: None,
                }))
            }
            PeerRpcMessage::ContextSearchReq {
                project_id,
                query,
                limit,
            } => {
                // The paired device of the user searches the Project's context mounts like a
                // user of this node: same trust check, policy check and scrubbing as the
                // `context.search` tool.
                let caller = PolicyCheckContext {
                    node_id: self.identity.peer_id().clone(),
                    project_id: Some(project_id),
                    bot_id: None,
                    session_id: None,
                    session_kind: None,
                    trigger_provenance: Some(TriggerProvenance::UserInteractive),
                };
                let cap = limit.unwrap_or(20).clamp(1, 100);
                let outcome = self
                    .project_context
                    .search(&caller, &query, None, Some(cap))
                    .await
                    .map_err(|err| anyhow::anyhow!(err))?;
                for err in &outcome.errors {
                    debug!(error = %err, "a context mount could not be searched");
                }
                let items = outcome.hits.into_iter().map(|hit| hit.uri).collect();
                Ok(Some(PeerRpcMessage::ContextSearchResp { items }))
            }
            PeerRpcMessage::Hello { .. } => Ok(None),
            other => {
                debug!(msg = ?other, "ignoring non-request peer RPC message");
                Ok(None)
            }
        }
    }

    /// Launches an item of a non-workflow catalog as a `task` session, the same way the desktop
    /// does: through [`SessionScheduler::start_background_session`], so the seed is persisted
    /// and a real turn runs on the Bot's lane.
    ///
    /// `params.prompt` is the task's prompt and the whole `params` its brief. With
    /// `params.isolate_worktree`, the task gets a worktree of its project's repository, or the
    /// launch fails.
    async fn launch_catalog_task(
        &self,
        catalog_id: String,
        item_id: String,
        project_id: Option<ProjectId>,
        bot_id: Option<BotId>,
        params: serde_json::Value,
    ) -> Result<SessionId> {
        let items = self
            .extension_registry
            .list_catalog_items(&catalog_id, &CatalogPrincipal::User)
            .await
            .map_err(|err| anyhow::anyhow!("catalog `{catalog_id}` error: {err}"))?;
        let item = items
            .into_iter()
            .find(|i| i.id == item_id)
            .with_context(|| format!("catalog item `{item_id}` not found in `{catalog_id}`"))?;

        let param_str = |key: &str| {
            params
                .get(key)
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned)
        };
        let project_id = project_id.or_else(|| param_str("project_id").map(ProjectId::new));
        let bot_id = bot_id.or_else(|| param_str("bot_id").map(BotId::new));
        let isolate_worktree = params
            .get("isolate_worktree")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        if isolate_worktree {
            let pid = project_id
                .as_ref()
                .context("isolate_worktree requires a project_id")?;
            self.register_project_for_worktrees(pid).await?;
        }
        let prompt = param_str("prompt")
            .unwrap_or_else(|| format!("Run catalog `{catalog_id}` item `{item_id}`"));
        let distilled_brief = (!params.is_null()).then(|| params.to_string());

        let session_id = self
            .session_scheduler
            .start_background_session(BackgroundSessionRequest {
                project_id,
                bot_id: bot_id.clone(),
                kind: SessionKind::Task,
                title: item.title.clone(),
                prompt,
                distilled_brief,
                context_refs: Vec::new(),
                workflow_id: None,
                isolate_worktree,
                trigger_provenance: Some(TriggerProvenance::UserInteractive),
            })
            .await?;

        self.world_hub.emit_flow(FlowEdge {
            id: format!("flow_{}", Ulid::new().to_string().to_lowercase()),
            timestamp_ms: current_unix_ms().max(0) as u64,
            from_id: self.identity.peer_id().as_str().to_owned(),
            to_id: bot_id
                .map(|b| b.into_inner())
                .unwrap_or_else(|| session_id.as_str().to_owned()),
            kind: FlowKind::TaskSpawned,
            summary: item.title,
        });
        info!(session_id = %session_id, %catalog_id, %item_id, isolate_worktree, "launched catalog task session");
        Ok(session_id)
    }

    /// Starts a real workflow run (`T5.3`) for a remote catalog launch. The `workflows`
    /// catalog's launch fields (`project_id`, `bot_id`, `isolate_worktree`) are taken out of
    /// `params`; the rest are the workflow's inputs.
    async fn launch_workflow(
        &self,
        workflow_id: String,
        project_id: Option<ProjectId>,
        bot_id: Option<BotId>,
        params: serde_json::Value,
    ) -> Result<bs_runtime::StartedWorkflowRun> {
        let mut inputs = match params {
            serde_json::Value::Null => serde_json::Map::new(),
            serde_json::Value::Object(map) => map,
            other => anyhow::bail!("workflow params must be a JSON object, got `{other}`"),
        };
        let isolate_worktree = inputs
            .remove("isolate_worktree")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let mut take_id = |key: &str| {
            inputs
                .remove(key)
                .and_then(|v| v.as_str().map(ToOwned::to_owned))
                .filter(|s| !s.is_empty())
        };
        let param_project = take_id("project_id").map(ProjectId::new);
        let param_bot = take_id("bot_id").map(BotId::new);
        let project_id = project_id.or(param_project);
        let bot_id = bot_id.or(param_bot);
        if isolate_worktree {
            let pid = project_id
                .as_ref()
                .context("isolate_worktree requires a project_id")?;
            self.register_project_for_worktrees(pid).await?;
        }
        let mut req = bs_runtime::WorkflowRunRequest::new(workflow_id);
        req.project_id = project_id;
        req.bot_id = bot_id;
        req.inputs = serde_json::Value::Object(inputs);
        req.isolate_worktree = isolate_worktree;
        bs_runtime::start_workflow_run(
            &self.session_scheduler,
            &self.db,
            &self.world_hub,
            self.paths.home_dir(),
            req,
        )
        .await
        .map_err(|err| anyhow::anyhow!("workflow run did not start: {err}"))
    }

    /// Enqueues a remotely requested `task` session in the [`SessionScheduler`], so the node's
    /// [`SessionExecutor`] runs it like any local task.
    ///
    /// With `use_worktree`, the task gets an isolated git worktree of its project's repository. If
    /// that is impossible (no project, untrusted project, or no git repository) the request fails
    /// and nothing is enqueued.
    async fn spin_off_remote_task(
        &self,
        project_id: Option<ProjectId>,
        bot_id: BotId,
        origin_session_id: Option<SessionId>,
        title: String,
        prompt: String,
        use_worktree: bool,
    ) -> Result<SessionId> {
        let effective_project = match &origin_session_id {
            Some(origin_id) => {
                let origin = self
                    .db
                    .sessions()
                    .get_session(origin_id)
                    .await?
                    .with_context(|| format!("origin session `{origin_id}` not found"))?;
                if origin.bot_id.as_ref() != Some(&bot_id) {
                    anyhow::bail!("origin session `{origin_id}` does not belong to bot `{bot_id}`");
                }
                if project_id.is_some() && origin.project_id != project_id {
                    anyhow::bail!("origin session `{origin_id}` belongs to a different project");
                }
                origin.project_id
            }
            None => project_id,
        };

        if use_worktree {
            let pid = effective_project
                .as_ref()
                .context("use_worktree requires a project_id")?;
            self.register_project_for_worktrees(pid).await?;
        }

        let session_id = match origin_session_id {
            Some(origin_id) => {
                self.session_scheduler
                    .spawn_task_from_chat(&origin_id, title, prompt, Vec::new(), use_worktree, None)
                    .await?
            }
            None => {
                let session_id = self
                    .session_scheduler
                    .start_background_session(BackgroundSessionRequest {
                        project_id: effective_project,
                        bot_id: Some(bot_id.clone()),
                        kind: SessionKind::Task,
                        title: title.clone(),
                        prompt,
                        distilled_brief: None,
                        context_refs: Vec::new(),
                        workflow_id: None,
                        isolate_worktree: use_worktree,
                        trigger_provenance: Some(TriggerProvenance::UserInteractive),
                    })
                    .await?;
                self.world_hub.emit_flow(FlowEdge {
                    id: format!("flow_{}", Ulid::new().to_string().to_lowercase()),
                    timestamp_ms: current_unix_ms().max(0) as u64,
                    from_id: self.identity.peer_id().as_str().to_owned(),
                    to_id: bot_id.as_str().to_owned(),
                    kind: FlowKind::TaskSpawned,
                    summary: title,
                });
                session_id
            }
        };

        info!(session_id = %session_id, bot_id = %bot_id, use_worktree, "enqueued remote task session");
        Ok(session_id)
    }

    /// Registers `project_id` with the [`SessionScheduler`] for worktree isolation, after checking
    /// that it is a trusted project with a git repository on this node.
    async fn register_project_for_worktrees(&self, project_id: &ProjectId) -> Result<()> {
        let project = self
            .db
            .projects()
            .get_project(project_id)
            .await?
            .with_context(|| format!("project `{project_id}` is not registered on this node"))?;
        if project.trust_status != StoredTrustStatus::Trusted {
            anyhow::bail!("project `{project_id}` config is pending trust approval");
        }
        let repo_root = project_repo_root(&project).await.with_context(|| {
            format!("project `{project_id}` has no git repository for worktree isolation")
        })?;
        self.session_scheduler.register_project(registered_project(
            &self.paths,
            project,
            Some(repo_root),
        ));
        Ok(())
    }

    /// Merges a finished task's worktree branch into the current `HEAD` of its project repository.
    ///
    /// Returns `(ok, detail)`. On conflict or any failure, the merge is aborted, the worktree and
    /// branch stay intact, and `ok` is `false` with the reason in `detail`.
    async fn merge_session_worktree(&self, session_id: &SessionId, now_ms: i64) -> (bool, String) {
        match self.try_merge_session_worktree(session_id, now_ms).await {
            Ok(result) => result,
            Err(err) => {
                warn!(session_id = %session_id, error = %format!("{err:#}"), "worktree merge failed");
                self.emit_session_callback(session_id, format!("Merge failed: {err:#}"));
                (false, format!("merge failed: {err:#}"))
            }
        }
    }

    async fn try_merge_session_worktree(
        &self,
        session_id: &SessionId,
        now_ms: i64,
    ) -> Result<(bool, String)> {
        let Some(record) = self.db.sessions().get_session(session_id).await? else {
            return Ok((false, "session not found".to_owned()));
        };
        let (Some(branch), Some(wt_path)) =
            (record.worktree_branch.clone(), record.worktree_path.clone())
        else {
            return Ok((false, "session has no worktree to merge".to_owned()));
        };
        // A task waiting for input can still resume and write to its worktree.
        if !record.state.is_terminal() {
            return Ok((
                false,
                format!(
                    "session is still {}; wait for it to finish or cancel it before merging",
                    record.state
                ),
            ));
        }

        let project_id = record
            .project_id
            .clone()
            .context("worktree session has no project")?;
        let project = self
            .db
            .projects()
            .get_project(&project_id)
            .await?
            .with_context(|| format!("project `{project_id}` is not registered on this node"))?;
        let repo_root = project_repo_root(&project)
            .await
            .with_context(|| format!("project `{project_id}` has no git repository"))?;
        let bot_id = record
            .bot_id
            .clone()
            .unwrap_or_else(|| BotId::new("bot_contractor"));

        let wt = self
            .worktree_manager
            .reopen_task_worktree(
                &repo_root,
                session_id,
                &bot_id,
                &branch,
                Path::new(&wt_path),
            )
            .await?;
        // The manager refuses a dirty worktree, a dirty target checkout and a detached HEAD.
        let outcome = match self
            .worktree_manager
            .merge_worktree_fast_forward_or_check(&repo_root, &wt)
            .await
        {
            Ok(outcome) => outcome,
            Err(WorktreeError::MergeRefused(reason)) => {
                self.emit_session_callback(session_id, format!("Merge refused: {reason}"));
                return Ok((false, reason));
            }
            Err(err) => return Err(err.into()),
        };
        match outcome {
            MergeOutcome::MergedCleanly { commit_sha } => {
                // Never forced: the worktree was clean and the branch is merged.
                let cleanup = self
                    .worktree_manager
                    .remove_clean_worktree(&repo_root, &wt, true)
                    .await;
                let cleanup_note = match &cleanup {
                    Ok(()) => String::new(),
                    Err(err) => {
                        warn!(session_id = %session_id, error = %err, "merged, but worktree cleanup failed");
                        format!(" (worktree cleanup failed: {err})")
                    }
                };

                let mut updated = record;
                updated.updated_at_ms = now_ms;
                updated.worktree_branch = None;
                if cleanup.is_ok() {
                    updated.worktree_path = None;
                }
                self.db.sessions().upsert_session(&updated).await?;
                self.world_hub.modify_session(session_id, |sess| {
                    sess.worktree_branch = None;
                    sess.updated_at_ms = now_ms.max(0) as u64;
                    true
                });

                let detail = format!("Merged {branch} into HEAD at {commit_sha}{cleanup_note}");
                info!(session_id = %session_id, %branch, %commit_sha, "merged task worktree");
                self.emit_session_callback(session_id, detail.clone());
                Ok((true, detail))
            }
            MergeOutcome::NoChanges => {
                let detail = format!("nothing to merge: {branch} has no commits ahead of HEAD");
                self.emit_session_callback(session_id, detail.clone());
                Ok((false, detail))
            }
            MergeOutcome::ConflictDetected { conflicting_files } => {
                let detail = format!(
                    "merge conflict in {}; merge aborted, worktree left intact at {wt_path}",
                    conflicting_files.join(", ")
                );
                warn!(session_id = %session_id, %branch, "worktree merge conflict");
                self.emit_session_callback(session_id, format!("Merge conflict: {detail}"));
                Ok((false, detail))
            }
        }
    }

    fn emit_session_callback(&self, session_id: &SessionId, summary: String) {
        self.world_hub.emit_flow(FlowEdge {
            id: format!("flow_{}", Ulid::new().to_string().to_lowercase()),
            timestamp_ms: current_unix_ms().max(0) as u64,
            from_id: session_id.as_str().to_owned(),
            to_id: self.identity.peer_id().as_str().to_owned(),
            kind: FlowKind::TaskCallback,
            summary,
        });
    }

    /// Handles one request and always produces the response to send, turning handler failures
    /// into [`PeerRpcMessage::RpcError`] so the caller is not left waiting on a dropped connection.
    async fn rpc_response(
        &self,
        peer: &PairedPeerRecord,
        msg: PeerRpcMessage,
    ) -> Option<PeerRpcMessage> {
        match self
            .handle_peer_rpc_message(peer, msg, current_unix_ms())
            .await
        {
            Ok(resp) => resp,
            Err(err) => {
                let message = format!("{err:#}");
                warn!(peer_id = %peer.peer_id, error = %message, "peer RPC request failed");
                Some(PeerRpcMessage::RpcError { message })
            }
        }
    }

    /// Serves an authenticated [`PeerConnection`] until EOF or runtime shutdown.
    ///
    /// Exchanges `Hello` (`wire_version = 1`), handles incoming RPC requests,
    /// and streams live `WorldDelta`s once subscribed.
    pub async fn serve_peer_connection<S>(&self, conn: &mut PeerConnection<S>) -> Result<()>
    where
        S: AsyncRead + AsyncWrite + Unpin + Send,
    {
        self.serve_peer_transport(conn).await
    }

    /// Serves an authenticated mTLS WebSocket [`WsPeerConnection`] until EOF or runtime shutdown.
    ///
    /// Exchanges `Hello` (`wire_version = 1`), handles incoming RPC requests,
    /// and streams live `WorldDelta`s once subscribed.
    pub async fn serve_peer_ws_connection<S>(&self, conn: &mut WsPeerConnection<S>) -> Result<()>
    where
        S: AsyncRead + AsyncWrite + Unpin + Send,
    {
        self.serve_peer_transport(conn).await
    }

    async fn serve_peer_transport<T: PeerRpcTransport>(&self, conn: &mut T) -> Result<()> {
        // Hello must carry the node id and role pinned at pairing (checked by the transport).
        conn.negotiate_hello(self.identity.peer_id(), self.identity.role())
            .await?;
        let peer = conn.peer().clone();
        let mut revocations = self.peer_revocations.subscribe();

        let mut world_rx: Option<broadcast::Receiver<bs_proto::WorldDelta>> = None;

        loop {
            // Also covers an unpair that happened before this connection subscribed.
            if !self.is_still_paired(&peer) {
                info!(peer_id = %peer.peer_id, "peer was unpaired; closing its connection");
                break;
            }
            if let Some(ref mut rx) = world_rx {
                tokio::select! {
                    _ = self.shutdown.cancelled() => break,
                    notice = revocations.recv() => {
                        if self.revocation_ends(&peer, notice) {
                            info!(peer_id = %peer.peer_id, "peer was unpaired; closing its connection");
                            break;
                        }
                    }
                    incoming = conn.recv() => {
                        let Some(msg) = incoming? else {
                            break;
                        };
                        if let Err(err) = authorize_peer_rpc(&peer, &msg) {
                            warn!(peer_id = %peer.peer_id, error = %err, "peer RPC denied");
                            conn.send(&PeerRpcMessage::RpcError { message: err.to_string() }).await?;
                        } else if matches!(msg, PeerRpcMessage::WorldSubscribe { .. }) {
                            let (snapshot, sub_rx) = self.world_hub.snapshot_and_subscribe();
                            *rx = sub_rx;
                            conn.send(&PeerRpcMessage::WorldSnapshot {
                                node_id: self.identity.peer_id().clone(),
                                snapshot,
                            }).await?;
                        } else if let Some(resp) = self.rpc_response(&peer, msg).await {
                            conn.send(&resp).await?;
                        }
                    }
                    delta_res = rx.recv() => {
                        match delta_res {
                            Ok(delta) => {
                                conn.send(&PeerRpcMessage::WorldDelta {
                                    node_id: self.identity.peer_id().clone(),
                                    delta,
                                }).await?;
                            }
                            Err(broadcast::error::RecvError::Lagged(skipped)) => {
                                // Resubscribe with the snapshot, so the deltas still queued
                                // in the old receiver (older than the snapshot) are not sent
                                // after it (review-3 R21).
                                warn!(peer_id = %peer.peer_id, skipped, "world delta relay lagged; resyncing peer");
                                let (snapshot, sub_rx) = self.world_hub.snapshot_and_subscribe();
                                *rx = sub_rx;
                                conn.send(&PeerRpcMessage::WorldSnapshot {
                                    node_id: self.identity.peer_id().clone(),
                                    snapshot,
                                }).await?;
                            }
                            Err(broadcast::error::RecvError::Closed) => break,
                        }
                    }
                }
            } else {
                tokio::select! {
                    _ = self.shutdown.cancelled() => break,
                    notice = revocations.recv() => {
                        if self.revocation_ends(&peer, notice) {
                            info!(peer_id = %peer.peer_id, "peer was unpaired; closing its connection");
                            break;
                        }
                    }
                    incoming = conn.recv() => {
                        let Some(msg) = incoming? else {
                            break;
                        };
                        if let Err(err) = authorize_peer_rpc(&peer, &msg) {
                            warn!(peer_id = %peer.peer_id, error = %err, "peer RPC denied");
                            conn.send(&PeerRpcMessage::RpcError { message: err.to_string() }).await?;
                        } else if matches!(msg, PeerRpcMessage::WorldSubscribe { .. }) {
                            let (snapshot, sub_rx) = self.world_hub.snapshot_and_subscribe();
                            world_rx = Some(sub_rx);
                            conn.send(&PeerRpcMessage::WorldSnapshot {
                                node_id: self.identity.peer_id().clone(),
                                snapshot,
                            }).await?;
                        } else if let Some(resp) = self.rpc_response(&peer, msg).await {
                            conn.send(&resp).await?;
                        }
                    }
                }
            }
        }

        Ok(())
    }

    /// Runs the headless daemon loop (trigger scheduler ticks, optional `0600` admin UDS listener,
    /// and optional federation TCP listener) until `shutdown_token().cancel()` is triggered.
    ///
    /// The federation listener (`peer_listen_addr`, e.g. `0.0.0.0:9443`) is one port that serves,
    /// selected by TLS ALPN: the 1-time pairing ceremony for `bspair://` tickets, mTLS WebSocket
    /// JSON-RPC for mobile clients, and framed mTLS JSON-RPC for peer nodes. See
    /// [`accept_federation_stream`].
    pub async fn run_until_shutdown(
        self: &Arc<Self>,
        admin_socket_path: Option<&Path>,
        peer_listen_addr: Option<&str>,
    ) -> Result<()> {
        let admin_listener = match admin_socket_path {
            Some(path) => Some(bind_admin_uds_listener(path)?),
            None => None,
        };

        let peer_listener = match peer_listen_addr {
            Some(addr) => {
                let listener = TcpListener::bind(addr)
                    .await
                    .with_context(|| format!("failed to bind federation listener on {addr}"))?;
                let local = listener
                    .local_addr()
                    .context("failed to read federation listener address")?;
                info!(listen = %local, "federation listener bound (pairing, mTLS WebSocket, mTLS peer)");
                self.federation_addr.send_replace(Some(local));
                Some((listener, local))
            }
            None => None,
        };

        let (lan, gossip_task) = match &peer_listener {
            Some((_, local)) => self.start_federation_services(*local).await,
            None => (None, None),
        };

        info!(
            node_id = %self.identity.peer_id(),
            vault_locked = self.vault.is_locked(),
            "bot-swarm headless daemon started"
        );

        // Periodic snapshots of state.db (review-3 F3); settings in <home>/storage.toml.
        let maintenance_task = tokio::spawn(bs_storage::run_maintenance_loop(
            self.db.clone(),
            bs_storage::StoragePolicy::load_or_default(self.paths.home_dir()),
        ));

        let mut tick_interval = tokio::time::interval(Duration::from_secs(1));
        tick_interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

        loop {
            tokio::select! {
                _ = self.shutdown.cancelled() => {
                    info!(node_id = %self.identity.peer_id(), "shutdown signal received; stopping daemon");
                    break;
                }
                _ = tick_interval.tick() => {
                    self.ticket_store.prune(current_unix_ms());
                    if !self.vault.is_locked() {
                        if let Err(err) = self.trigger_scheduler.tick().await {
                            warn!(error = %err, "trigger scheduler tick failed");
                        }
                    }
                }
                accept_admin = async {
                    match &admin_listener {
                        Some(listener) => listener.accept().await,
                        None => std::future::pending().await,
                    }
                } => {
                    match accept_admin {
                        Ok((stream, _)) => {
                            let rt = Arc::clone(self);
                            tokio::spawn(async move {
                                if let Err(err) = handle_admin_stream(stream, &rt).await {
                                    warn!(error = %err, "admin IPC handler error");
                                }
                            });
                        }
                        Err(err) => {
                            warn!(error = %err, "admin UDS accept error");
                        }
                    }
                }
                accept_peer = async {
                    match &peer_listener {
                        Some((listener, _)) => listener.accept().await,
                        None => std::future::pending().await,
                    }
                } => {
                    match accept_peer {
                        Ok((stream, addr)) => match self.connection_limits.admit(addr.ip()) {
                            Ok(permit) => {
                                let rt = Arc::clone(self);
                                tokio::spawn(async move {
                                    let _permit = permit;
                                    rt.handle_federation_stream(stream, addr).await;
                                });
                            }
                            // Dropping the stream closes it before any TLS work.
                            Err(reason) => {
                                debug!(remote = %addr, %reason, "federation connection refused");
                            }
                        },
                        Err(err) => {
                            warn!(error = %err, "federation TCP accept failed");
                        }
                    }
                }
            }
        }

        // Shut down managed external MCP servers and sandboxed browser profiles before draining/killing agents.
        let _ = tokio::time::timeout(
            std::time::Duration::from_secs(4),
            self.mcp_servers.shutdown_all(),
        )
        .await;
        if let Some(browser) = &self.browser {
            let _ = tokio::time::timeout(
                std::time::Duration::from_secs(6),
                browser.shutdown_all(),
            )
            .await;
        }

        // Drain: running turns are cancelled and get a bounded time to stop; then every agent
        // process group still alive is killed, so no agent outlives the daemon.
        bs_runtime::shutdown_agents(&self.session_scheduler, SHUTDOWN_DRAIN_TIMEOUT).await;

        maintenance_task.abort();
        if let Some(task) = gossip_task {
            task.abort();
        }
        if let Some(lan) = lan {
            if let Err(err) = lan.withdraw(self.identity.peer_id()).await {
                debug!(error = %err, "LAN announcement withdraw failed");
            }
        }
        self.federation_addr.send_replace(None);
        if let Some(path) = admin_socket_path {
            let _ = std::fs::remove_file(path);
        }

        Ok(())
    }

    /// Handles one TCP connection on the federation port: pairing (`bs-pair/1`), mTLS WebSocket
    /// RPC (`bs-ws/1`), or framed mTLS peer RPC (`bs-peer/1` / no ALPN).
    async fn handle_federation_stream(&self, stream: TcpStream, addr: SocketAddr) {
        let accepted = tokio::time::timeout(
            FEDERATION_HANDSHAKE_TIMEOUT,
            accept_federation_stream(
                stream,
                &self.identity,
                &self.peers_registry,
                &self.ticket_store,
                &self.peers_store,
                Some(addr.to_string()),
            ),
        )
        .await;

        let incoming = match accepted {
            Ok(Ok(incoming)) => incoming,
            Ok(Err(err)) => {
                warn!(remote = %addr, error = %err, "federation connection rejected");
                return;
            }
            Err(_) => {
                warn!(remote = %addr, "federation handshake timed out");
                return;
            }
        };

        match incoming {
            FederationIncoming::Paired(record) => {
                info!(
                    peer_id = %record.peer_id,
                    role = %record.role,
                    remote = %addr,
                    "paired new device with 1-time ticket"
                );
            }
            FederationIncoming::Peer(mut conn) => {
                debug!(peer_id = %conn.peer().peer_id, remote = %addr, "accepted framed mTLS peer");
                if let Err(err) = self.serve_peer_connection(conn.as_mut()).await {
                    debug!(error = %err, "peer RPC session ended");
                }
            }
            FederationIncoming::WebSocket(mut conn) => {
                debug!(peer_id = %conn.peer().peer_id, remote = %addr, "accepted mTLS WebSocket peer");
                if let Err(err) = self.serve_peer_ws_connection(conn.as_mut()).await {
                    debug!(error = %err, "WebSocket peer RPC session ended");
                }
            }
        }
    }
}

/// Returns the project's git repository root: `repo_path` if set and a git checkout, else its
/// first `local_dir` context mount (with `~` and relative paths resolved), else the project
/// anchor directory if it is one.
async fn project_repo_root(project: &ProjectRecord) -> Option<PathBuf> {
    let user_home = bs_storage::os_user_home();
    let mut candidates = Vec::new();
    if let Some(root) = bs_storage::resolve_project_repo_root(project, user_home.as_deref()) {
        candidates.push(root);
    }
    candidates.push(PathBuf::from(&project.anchor_path));
    for root in candidates {
        if tokio::fs::try_exists(root.join(".git"))
            .await
            .unwrap_or(false)
        {
            return Some(root);
        }
    }
    None
}

/// Builds the scheduler registration for `project`, keeping task worktrees under
/// `<home>/worktrees/<project_id>` so they never appear inside the user's repository.
fn registered_project(
    paths: &AppPaths,
    project: ProjectRecord,
    repo_root: Option<PathBuf>,
) -> RegisteredProject {
    let worktrees_base_dir = repo_root
        .as_ref()
        .map(|_| paths.project_worktrees_dir(&project.project_id));
    RegisteredProject {
        project_id: project.project_id,
        name: project.name,
        manifest: project.manifest,
        repo_root,
        worktrees_base_dir,
    }
}

/// Registers trusted projects and bots from `state.db` with the [`SessionScheduler`] (bot
/// concurrency lanes, system context, and project repositories for worktree isolation).
/// Untrusted configs stay unregistered until approved (`SEC-S2`).
async fn register_trusted_projects_and_bots(
    db: &StorageDb,
    paths: &AppPaths,
    scheduler: &SessionScheduler,
) -> Result<()> {
    for project in db.projects().list_projects().await? {
        if project.trust_status != StoredTrustStatus::Trusted {
            continue;
        }
        let repo_root = project_repo_root(&project).await;
        scheduler.register_project(registered_project(paths, project, repo_root));
    }
    for bot in db.bots().list_all_bots().await? {
        if bot.trust_status != StoredTrustStatus::Trusted {
            continue;
        }
        scheduler.register_bot(
            bot.scope_project_id,
            bot.bot_id,
            bot.manifest,
            Some(PathBuf::from(bot.workspace_path)),
        );
    }
    Ok(())
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Routes `@mentions` in group messages pulled from paired nodes to the local router (`T8.5`):
/// the sync engine resolves mentions against the router's live Bots, and each hit wakes the
/// Bot through [`GroupChatRouter::route_synced_message`] (the message is already stored).
fn wire_remote_mentions(sync: &CausalSyncEngine, router: &Arc<GroupChatRouter>, db: &StorageDb) {
    let source_router = Arc::downgrade(router);
    sync.set_participant_source(Arc::new(move |project_id| {
        source_router
            .upgrade()
            .map(|r| r.participants(project_id))
            .unwrap_or_default()
    }));

    let wake_router = Arc::downgrade(router);
    let db = db.clone();
    sync.set_mention_callback(Arc::new(move |wakeup: BotMentionWakeup| {
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            warn!(msg_id = %wakeup.msg_id, "no async runtime to route a remote mention");
            return;
        };
        let router = wake_router.clone();
        let db = db.clone();
        handle.spawn(async move {
            let Some(router) = router.upgrade() else {
                return;
            };
            let record = match db.group_chat().get_group_message(&wakeup.msg_id).await {
                Ok(Some(record)) => record,
                Ok(None) => {
                    warn!(msg_id = %wakeup.msg_id, "synced message missing for mention routing");
                    return;
                }
                Err(err) => {
                    warn!(msg_id = %wakeup.msg_id, error = %err, "cannot read synced message");
                    return;
                }
            };
            match router.route_synced_message(&record).await {
                Ok(outcome) => info!(
                    msg_id = %wakeup.msg_id,
                    origin = %wakeup.origin_node_id,
                    woken = ?outcome.woken_bots,
                    "remote @mention routed to local bots"
                ),
                Err(err) => {
                    warn!(msg_id = %wakeup.msg_id, error = %err, "remote @mention routing failed")
                }
            }
        });
    }));
}

/// Channels the gossip loop pulls: the `workspace` and `general` channels of every trusted Project,
/// `global:general`, and every channel that already has messages here.
fn gossip_channel_source(db: StorageDb) -> GossipChannelSource {
    Arc::new(move || {
        let db = db.clone();
        Box::pin(async move {
            let mut channels: Vec<GossipChannel> = Vec::new();
            let mut push = |channel_id: String, project_id: Option<ProjectId>| {
                if !channels.iter().any(|c| c.channel_id == channel_id) {
                    channels.push(GossipChannel {
                        channel_id,
                        project_id,
                    });
                }
            };
            match db.projects().list_projects().await {
                Ok(projects) => {
                    for project in projects
                        .into_iter()
                        .filter(|p| p.trust_status == StoredTrustStatus::Trusted)
                    {
                        // The Project's group chat (review-3 U24), and `general` that
                        // earlier nodes used.
                        push(
                            bs_core::project_workspace_channel_id(&project.project_id),
                            Some(project.project_id.clone()),
                        );
                        push(
                            bs_core::project_channel_id(&project.project_id, "general"),
                            Some(project.project_id),
                        );
                    }
                }
                Err(err) => warn!(error = %err, "cannot list projects for gossip"),
            }
            push(bs_core::global_channel_id("general"), None);
            match db.group_chat().list_channels().await {
                Ok(existing) => {
                    for (channel_id, project_id) in existing {
                        push(channel_id, project_id);
                    }
                }
                Err(err) => warn!(error = %err, "cannot list group chat channels for gossip"),
            }
            channels
        })
    })
}

/// Inspects on-disk status when the daemon process is not currently running.
pub async fn read_offline_status(home_dir: &Path) -> Result<NodeStatusReport> {
    let paths = AppPaths::new(home_dir);
    let node_id = if paths.node_json_path().exists() {
        DeviceIdentity::load_from_file(&paths.node_json_path())?
            .peer_id()
            .clone()
    } else {
        NodeId::new("node_uninitialized")
    };
    let vault = EncryptedFileVault::open_with_systemd_cred_dir(paths.vault_dir(), None)?;
    let vault_state = vault.lock_state()?;
    let paired_peer_count = if paths.state_db_path().exists() {
        let db = StorageDb::open_and_migrate(paths.state_db_path()).await?;
        let store = PairedPeersStore::new(db);
        store.list_peers().await?.len()
    } else {
        0
    };

    Ok(NodeStatusReport {
        node_id,
        vault_state,
        paired_peer_count,
        active_session_count: 0,
        paused: false,
        daemon_running: false,
    })
}

trait PeerRpcTransport {
    fn peer(&self) -> &PairedPeerRecord;
    fn negotiate_hello<'a>(
        &'a mut self,
        local_id: &'a NodeId,
        local_role: PeerRole,
    ) -> BoxFuture<'a, bs_federation::Result<PeerHello>>;
    fn recv(&mut self) -> BoxFuture<'_, bs_federation::Result<Option<PeerRpcMessage>>>;
    fn send<'a>(&'a mut self, msg: &'a PeerRpcMessage) -> BoxFuture<'a, bs_federation::Result<()>>;
}

impl<S> PeerRpcTransport for PeerConnection<S>
where
    S: AsyncRead + AsyncWrite + Unpin + Send,
{
    fn peer(&self) -> &PairedPeerRecord {
        PeerConnection::peer(self)
    }

    fn negotiate_hello<'a>(
        &'a mut self,
        local_id: &'a NodeId,
        local_role: PeerRole,
    ) -> BoxFuture<'a, bs_federation::Result<PeerHello>> {
        Box::pin(PeerConnection::negotiate_hello(self, local_id, local_role))
    }

    fn recv(&mut self) -> BoxFuture<'_, bs_federation::Result<Option<PeerRpcMessage>>> {
        Box::pin(PeerConnection::recv(self))
    }

    fn send<'a>(&'a mut self, msg: &'a PeerRpcMessage) -> BoxFuture<'a, bs_federation::Result<()>> {
        Box::pin(PeerConnection::send(self, msg))
    }
}

impl<S> PeerRpcTransport for WsPeerConnection<S>
where
    S: AsyncRead + AsyncWrite + Unpin + Send,
{
    fn peer(&self) -> &PairedPeerRecord {
        WsPeerConnection::peer(self)
    }

    fn negotiate_hello<'a>(
        &'a mut self,
        local_id: &'a NodeId,
        local_role: PeerRole,
    ) -> BoxFuture<'a, bs_federation::Result<PeerHello>> {
        Box::pin(WsPeerConnection::negotiate_hello(
            self, local_id, local_role,
        ))
    }

    fn recv(&mut self) -> BoxFuture<'_, bs_federation::Result<Option<PeerRpcMessage>>> {
        Box::pin(WsPeerConnection::recv(self))
    }

    fn send<'a>(&'a mut self, msg: &'a PeerRpcMessage) -> BoxFuture<'a, bs_federation::Result<()>> {
        Box::pin(WsPeerConnection::send(self, msg))
    }
}

/// Returns the local address the OS would use to reach other hosts (the default route), or `None`
/// if there is no such route or it is a loopback address. Connecting a UDP socket only selects a
/// route; no packet is sent.
fn outbound_lan_ip(ipv6: bool) -> Option<std::net::IpAddr> {
    let (bind, probe) = if ipv6 {
        ("[::]:0", "[2001:db8::1]:9")
    } else {
        ("0.0.0.0:0", "192.0.2.1:9")
    };
    let socket = std::net::UdpSocket::bind(bind).ok()?;
    socket.connect(probe).ok()?;
    let ip = socket.local_addr().ok()?.ip();
    (!ip.is_loopback() && !ip.is_unspecified()).then_some(ip)
}

fn current_unix_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}
