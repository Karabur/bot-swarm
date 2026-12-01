//! Core runtime orchestration for the UI-less `bot-swarm-daemon` (`T8.2`, `T8.3`, `T8.6`).

use crate::admin::{bind_admin_uds_listener, handle_admin_stream};
use anyhow::{Context, Result};
use bs_core::{
    AllowAllV1PolicyGate, ApprovalGate, BoxFuture, CancellationToken, SessionExecutor,
    SessionScheduler, SessionTurnContext, SessionTurnResult, SystemClock, TriggerScheduler,
    WorldHub,
};
use bs_federation::{
    accept_mtls_tcp, CausalSyncEngine, DeviceIdentity, PairedPeersRegistry, PairedPeersStore,
    PairingTicket, PairingTicketStore, PeerConnection, PeerRole, PeerRpcMessage,
    SignedApprovalVerifier,
};
use bs_plugins::OverlayResolver;
use bs_proto::{NodeId, PolicyGate, SessionState};
use bs_sandbox::WorktreeManager;
use bs_storage::{AppPaths, StorageDb};
use bs_vault::{EncryptedFileVault, SecretStore, VaultLockState};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::TcpListener;
use tokio::sync::broadcast;
use tracing::{debug, info, warn};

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

struct HeadlessNoopExecutor;

impl SessionExecutor for HeadlessNoopExecutor {
    fn execute_turn(
        &self,
        ctx: SessionTurnContext,
        _cancel: CancellationToken,
    ) -> BoxFuture<'_, bs_core::Result<SessionTurnResult>> {
        Box::pin(async move {
            Ok(SessionTurnResult::completed(format!(
                "headless turn acknowledged for session {}",
                ctx.session_id
            )))
        })
    }
}

/// Complete in-process runtime for a headless Bot Swarm node.
pub struct HeadlessNodeRuntime {
    paths: AppPaths,
    db: StorageDb,
    identity: DeviceIdentity,
    vault: Arc<EncryptedFileVault>,
    world_hub: Arc<WorldHub>,
    approval_gate: Arc<ApprovalGate>,
    approval_verifier: Arc<SignedApprovalVerifier>,
    peers_store: PairedPeersStore,
    peers_registry: Arc<PairedPeersRegistry>,
    ticket_store: Arc<PairingTicketStore>,
    causal_sync: Arc<CausalSyncEngine>,
    session_scheduler: Arc<SessionScheduler>,
    trigger_scheduler: Arc<TriggerScheduler>,
    paused: Arc<AtomicBool>,
    shutdown: CancellationToken,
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
        let paths = AppPaths::new(home_dir);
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
        let session_scheduler = Arc::new(SessionScheduler::new(
            node_id.clone(),
            db.clone(),
            Arc::clone(&world_hub),
            Arc::clone(&policy_gate),
            Arc::new(HeadlessNoopExecutor),
            Arc::new(WorktreeManager::new()),
        ));

        let paused = Arc::new(AtomicBool::new(false));
        let trigger_scheduler = Arc::new(TriggerScheduler::new(
            node_id.clone(),
            db.clone(),
            Arc::clone(&session_scheduler),
            Arc::clone(&policy_gate),
            Arc::new(SystemClock::new()),
            Arc::clone(&paused),
        ));

        let overlay = OverlayResolver::from_app_paths(&paths);
        let approval_gate = Arc::new(ApprovalGate::new(
            db.clone(),
            Arc::clone(&world_hub),
            overlay,
        ));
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
        let causal_sync = Arc::new(CausalSyncEngine::new(node_id, db.clone()));

        Ok(Self {
            paths,
            db,
            identity,
            vault,
            world_hub,
            approval_gate,
            approval_verifier,
            peers_store,
            peers_registry,
            ticket_store,
            causal_sync,
            session_scheduler,
            trigger_scheduler,
            paused,
            shutdown: CancellationToken::new(),
        })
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

    /// Returns the encrypted disk vault handle.
    pub fn vault(&self) -> &Arc<EncryptedFileVault> {
        &self.vault
    }

    /// Returns the live [`WorldHub`].
    pub fn world_hub(&self) -> &Arc<WorldHub> {
        &self.world_hub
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

    /// Issues and registers a 5-minute single-use [`PairingTicket`].
    pub fn issue_pairing_ticket(&self, host: &str, port: u16) -> PairingTicket {
        self.ticket_store
            .issue(host, port, &self.identity, current_unix_ms())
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

    /// Dispatches a single authenticated [`PeerRpcMessage`] from a paired peer.
    pub async fn handle_peer_rpc_message(
        &self,
        msg: PeerRpcMessage,
        now_ms: i64,
    ) -> Result<Option<PeerRpcMessage>> {
        match msg {
            PeerRpcMessage::VaultUnsealReq { passphrase } => {
                let res = self.vault.unseal(&passphrase);
                let lock_state = self
                    .vault
                    .lock_state()
                    .unwrap_or(VaultLockState::Locked);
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
                ..
            } => {
                let resp = self
                    .causal_sync
                    .handle_sync_request(&channel_id, since_hlc.as_ref(), limit)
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
            PeerRpcMessage::Hello { .. } => Ok(None),
            other => {
                debug!(msg = ?other, "ignoring non-request peer RPC message");
                Ok(None)
            }
        }
    }

    /// Serves an authenticated [`PeerConnection`] until EOF or runtime shutdown.
    ///
    /// Exchanges `Hello` (`wire_version = 1`), handles incoming RPC requests (`VaultUnsealReq`,
    /// `SignedApprovalSubmit`, `WorldSubscribe`, `SyncGroupMessagesReq`, `ShareContextSnippet`),
    /// and streams live `WorldDelta`s once subscribed.
    pub async fn serve_peer_connection<S>(&self, conn: &mut PeerConnection<S>) -> Result<()>
    where
        S: AsyncRead + AsyncWrite + Unpin,
    {
        conn.negotiate_hello(self.identity.peer_id(), self.identity.role())
            .await?;

        let mut world_rx: Option<broadcast::Receiver<bs_proto::WorldDelta>> = None;

        loop {
            if let Some(ref mut rx) = world_rx {
                tokio::select! {
                    _ = self.shutdown.cancelled() => break,
                    incoming = conn.recv() => {
                        let Some(msg) = incoming? else {
                            break;
                        };
                        if matches!(msg, PeerRpcMessage::WorldSubscribe { .. }) {
                            let (snapshot, sub_rx) = self.world_hub.snapshot_and_subscribe();
                            *rx = sub_rx;
                            conn.send(&PeerRpcMessage::WorldSnapshot {
                                node_id: self.identity.peer_id().clone(),
                                snapshot,
                            }).await?;
                        } else if let Some(resp) = self.handle_peer_rpc_message(msg, current_unix_ms()).await? {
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
                            Err(broadcast::error::RecvError::Lagged(_)) => {
                                let snapshot = self.world_hub.snapshot();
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
                    incoming = conn.recv() => {
                        let Some(msg) = incoming? else {
                            break;
                        };
                        if matches!(msg, PeerRpcMessage::WorldSubscribe { .. }) {
                            let (snapshot, sub_rx) = self.world_hub.snapshot_and_subscribe();
                            world_rx = Some(sub_rx);
                            conn.send(&PeerRpcMessage::WorldSnapshot {
                                node_id: self.identity.peer_id().clone(),
                                snapshot,
                            }).await?;
                        } else if let Some(resp) = self.handle_peer_rpc_message(msg, current_unix_ms()).await? {
                            conn.send(&resp).await?;
                        }
                    }
                }
            }
        }

        Ok(())
    }

    /// Runs the headless daemon loop (trigger scheduler ticks, optional `0600` admin UDS listener,
    /// and optional mTLS TCP peer listener) until `shutdown_token().cancel()` is triggered.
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
            Some(addr) => Some(
                TcpListener::bind(addr)
                    .await
                    .with_context(|| format!("failed to bind peer mTLS listener on {addr}"))?,
            ),
            None => None,
        };

        info!(
            node_id = %self.identity.peer_id(),
            vault_locked = self.vault.is_locked(),
            "bot-swarm headless daemon started"
        );

        let mut tick_interval = tokio::time::interval(Duration::from_secs(1));
        tick_interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

        loop {
            tokio::select! {
                _ = self.shutdown.cancelled() => {
                    info!(node_id = %self.identity.peer_id(), "shutdown signal received; stopping daemon");
                    break;
                }
                _ = tick_interval.tick() => {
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
                        Some(listener) => accept_mtls_tcp(listener, &self.identity, Arc::clone(&self.peers_registry)).await,
                        None => std::future::pending().await,
                    }
                } => {
                    match accept_peer {
                        Ok((mut conn, addr)) => {
                            debug!(peer_id = %conn.peer().peer_id, remote = %addr, "accepted mTLS peer");
                            let rt = Arc::clone(self);
                            tokio::spawn(async move {
                                if let Err(err) = rt.serve_peer_connection(&mut conn).await {
                                    debug!(error = %err, "peer RPC session ended");
                                }
                            });
                        }
                        Err(err) => {
                            warn!(error = %err, "mTLS peer accept failed");
                        }
                    }
                }
            }
        }

        if let Some(path) = admin_socket_path {
            let _ = std::fs::remove_file(path);
        }

        Ok(())
    }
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

fn current_unix_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}
