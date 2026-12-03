//! Mobile mTLS WebSocket peer client, pin persistence, World Graph aggregator, and RPC multiplexor (`T9.1`–`T9.4`).

use crate::mobile_identity::{BiometricAuthGate, MobileAdminIdentity, MobileError, Result};
use bs_federation::{
    client_complete_pairing_raw_at, client_connect_pairing_raw_tcp, connect_mtls_ws,
    connect_mtls_ws_tcp, FederatedWorldAggregator, PairedPeerRecord, PairedPeersRegistry,
    PairingTicket, PeerRpcMessage, WireGroupMessage, WsPeerConnection, WsPeerReceiver,
    WsPeerSender, FEDERATION_WIRE_VERSION,
};
use bs_proto::{
    BotId, ChangeReqId, HlcTimestamp, NodeId, ProjectId, RemoteCatalogWithItems, RemoteNodeStatus,
    RemotePendingApprovalsBundle, RemoteSessionControlAction, SessionId, VaultLockState,
    WorkflowRunId, WorldDelta, WorldSnapshot,
};
use std::collections::{HashMap, VecDeque};
use std::fs::{self, OpenOptions};
use std::future::Future;
use std::io::Write;
#[cfg(unix)]
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::{broadcast, oneshot, Mutex, RwLock};

const PAIRED_NODES_FILE: &str = "paired_nodes.json";
const RPC_TIMEOUT: Duration = Duration::from_secs(15);

type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

trait ErasedWsSender: Send {
    fn send_rpc<'a>(
        &'a mut self,
        msg: &'a PeerRpcMessage,
    ) -> BoxFuture<'a, bs_federation::Result<()>>;
    fn close_ws(&mut self) -> BoxFuture<'_, bs_federation::Result<()>>;
}

impl<S> ErasedWsSender for WsPeerSender<S>
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    fn send_rpc<'a>(
        &'a mut self,
        msg: &'a PeerRpcMessage,
    ) -> BoxFuture<'a, bs_federation::Result<()>> {
        Box::pin(WsPeerSender::send(self, msg))
    }

    fn close_ws(&mut self) -> BoxFuture<'_, bs_federation::Result<()>> {
        Box::pin(WsPeerSender::close(self))
    }
}

struct NodeWsSession {
    peer_id: NodeId,
    sender: Mutex<Box<dyn ErasedWsSender>>,
    rpc_call_lock: Mutex<()>,
    pending_rpc: Mutex<VecDeque<oneshot::Sender<PeerRpcMessage>>>,
}

impl NodeWsSession {
    async fn call(&self, req: &PeerRpcMessage) -> Result<PeerRpcMessage> {
        let _call_guard = self.rpc_call_lock.lock().await;
        let (tx, rx) = oneshot::channel();
        {
            let mut pending = self.pending_rpc.lock().await;
            pending.push_back(tx);
        }

        let send_res = {
            let mut sender = self.sender.lock().await;
            sender.send_rpc(req).await
        };
        if let Err(err) = send_res {
            let mut pending = self.pending_rpc.lock().await;
            pending.pop_back();
            return Err(err.into());
        }

        match tokio::time::timeout(RPC_TIMEOUT, rx).await {
            Ok(Ok(resp)) => Ok(resp),
            Ok(Err(_)) => Err(MobileError::NodeNotConnected(self.peer_id.to_string())),
            Err(_) => {
                let mut pending = self.pending_rpc.lock().await;
                pending.pop_front();
                Err(MobileError::Protocol(format!(
                    "RPC timeout waiting for response from `{}`",
                    self.peer_id
                )))
            }
        }
    }

    async fn close(&self) {
        let mut sender = self.sender.lock().await;
        let _ = sender.close_ws().await;
        let mut pending = self.pending_rpc.lock().await;
        pending.clear();
    }
}

/// Thin remote-only Mobile peer client (`T9.1`–`T9.4`).
///
/// Manages pinned node pairing persistence (`paired_nodes.json`), mTLS WebSocket connections,
/// multi-node [`FederatedWorldAggregator`] streaming, `SEC-S3` approval signing through a
/// [`BiometricAuthGate`] (the platform gate shows no native prompt yet),
/// and all remote control/chat/task/catalog RPCs.
pub struct MobilePeerClient {
    storage_dir: PathBuf,
    identity: Arc<MobileAdminIdentity>,
    biometric: Arc<dyn BiometricAuthGate>,
    registry: Arc<PairedPeersRegistry>,
    aggregator: Arc<FederatedWorldAggregator>,
    sessions: Arc<RwLock<HashMap<NodeId, Arc<NodeWsSession>>>>,
}

impl std::fmt::Debug for MobilePeerClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MobilePeerClient")
            .field("storage_dir", &self.storage_dir)
            .field("client_id", self.identity.client_id())
            .finish_non_exhaustive()
    }
}

impl MobilePeerClient {
    /// Creates or reloads a [`MobilePeerClient`] rooted at `storage_dir`.
    pub fn new(
        storage_dir: impl Into<PathBuf>,
        identity: Arc<MobileAdminIdentity>,
        biometric: Arc<dyn BiometricAuthGate>,
    ) -> Result<Self> {
        let storage_dir = storage_dir.into();
        fs::create_dir_all(&storage_dir)?;
        let records = load_paired_nodes_file(&storage_dir.join(PAIRED_NODES_FILE))?;
        let registry = Arc::new(PairedPeersRegistry::from_records(records));
        Ok(Self {
            storage_dir,
            identity,
            biometric,
            registry,
            aggregator: Arc::new(FederatedWorldAggregator::new()),
            sessions: Arc::new(RwLock::new(HashMap::new())),
        })
    }

    /// Returns the mobile device's `AdminClient` identity.
    pub fn identity(&self) -> &Arc<MobileAdminIdentity> {
        &self.identity
    }

    /// Returns the in-memory pinned [`PairedPeersRegistry`].
    pub fn registry(&self) -> &Arc<PairedPeersRegistry> {
        &self.registry
    }

    /// Returns the multi-node [`FederatedWorldAggregator`].
    pub fn aggregator(&self) -> &Arc<FederatedWorldAggregator> {
        &self.aggregator
    }

    /// Returns the current merged [`WorldSnapshot`] across all connected/cached nodes.
    pub fn world_snapshot(&self) -> WorldSnapshot {
        self.aggregator.merged_snapshot()
    }

    /// Subscribes to live [`WorldDelta`] events emitted by all connected nodes.
    pub fn subscribe_world_deltas(&self) -> broadcast::Receiver<WorldDelta> {
        self.aggregator.subscribe()
    }

    /// Lists all persisted paired peer records.
    pub fn paired_peers(&self) -> Vec<PairedPeerRecord> {
        self.registry.list_cached()
    }

    /// Pairs with a remote node over an arbitrary stream (e.g. `tokio::io::duplex` in tests)
    /// and persists the pinned certificate to `paired_nodes.json`.
    pub async fn pair_over_stream<S>(
        &self,
        stream: S,
        uri: &str,
        now_ms: i64,
    ) -> Result<PairedPeerRecord>
    where
        S: AsyncRead + AsyncWrite + Unpin,
    {
        let ticket = PairingTicket::from_uri(uri)?;
        let hint = Some(format!("{}:{}", ticket.host, ticket.port));
        let record = client_complete_pairing_raw_at(
            stream,
            self.identity.device_identity(),
            &ticket,
            hint,
            now_ms,
        )
        .await?;
        self.registry.insert_in_memory(record.clone());
        self.persist_paired_nodes()?;
        Ok(record)
    }

    /// Pairs with a remote node over TCP using a `bspair://...` URI and persists `paired_nodes.json`.
    pub async fn pair_with_uri(&self, uri: &str) -> Result<PairedPeerRecord> {
        let ticket = PairingTicket::from_uri(uri)?;
        let now_ms = current_unix_ms();
        let record =
            client_connect_pairing_raw_tcp(self.identity.device_identity(), &ticket, now_ms)
                .await?;
        self.registry.insert_in_memory(record.clone());
        self.persist_paired_nodes()?;
        Ok(record)
    }

    /// Connects (or reconnects) to `expected_peer` over an mTLS WebSocket stream (`S`),
    /// negotiates `Hello`, subscribes to `WorldSnapshot` + live `WorldDelta`s, and spawns the
    /// background reader loop.
    pub async fn connect_ws_over_stream<S>(
        &self,
        stream: S,
        expected_peer: Option<&NodeId>,
    ) -> Result<PairedPeerRecord>
    where
        S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
    {
        let conn = connect_mtls_ws(
            stream,
            self.identity.device_identity(),
            Arc::clone(&self.registry),
            expected_peer,
        )
        .await?;
        self.attach_ws_connection(conn).await
    }

    /// Connects to a paired node's `last_endpoint` over a production TCP mTLS WebSocket.
    pub async fn connect_ws_tcp(&self, node_id: &NodeId) -> Result<PairedPeerRecord> {
        let rec = self
            .registry
            .lookup_by_peer_id(node_id)
            .ok_or_else(|| MobileError::NodeNotConnected(node_id.to_string()))?;
        let endpoint = rec.last_endpoint.as_deref().ok_or_else(|| {
            MobileError::Protocol(format!("paired peer `{node_id}` has no recorded endpoint"))
        })?;
        let conn = connect_mtls_ws_tcp(
            endpoint,
            self.identity.device_identity(),
            Arc::clone(&self.registry),
            Some(node_id),
        )
        .await?;
        self.attach_ws_connection(conn).await
    }

    /// Ensures `node_id` has an active mTLS WebSocket session, reconnecting via TCP if needed.
    pub async fn ensure_connected(&self, node_id: &NodeId) -> Result<()> {
        if self.is_connected(node_id).await {
            return Ok(());
        }
        let _ = self.connect_ws_tcp(node_id).await?;
        Ok(())
    }

    /// Returns `true` if `node_id` currently has an active mTLS WebSocket session.
    pub async fn is_connected(&self, node_id: &NodeId) -> bool {
        self.sessions.read().await.contains_key(node_id)
    }

    /// Disconnects the active mTLS WebSocket session for `node_id` (if any) and marks it offline.
    pub async fn disconnect_node(&self, node_id: &NodeId) {
        let removed = self.sessions.write().await.remove(node_id);
        if let Some(session) = removed {
            session.close().await;
        }
        self.aggregator.mark_node_offline(node_id);
    }

    async fn attach_ws_connection<S>(
        &self,
        mut conn: WsPeerConnection<S>,
    ) -> Result<PairedPeerRecord>
    where
        S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
    {
        let hello = conn
            .negotiate_hello(
                self.identity.client_id(),
                self.identity.device_identity().role(),
            )
            .await?;
        if hello.wire_version != FEDERATION_WIRE_VERSION {
            return Err(MobileError::Protocol(format!(
                "unexpected wire version {}",
                hello.wire_version
            )));
        }

        let (mut sender, receiver, peer_record) = conn.into_split();
        let peer_id = peer_record.peer_id.clone();

        sender
            .send(&PeerRpcMessage::WorldSubscribe { since_ms: None })
            .await?;

        let session = Arc::new(NodeWsSession {
            peer_id: peer_id.clone(),
            sender: Mutex::new(Box::new(sender)),
            rpc_call_lock: Mutex::new(()),
            pending_rpc: Mutex::new(VecDeque::new()),
        });

        let previous = {
            let mut guard = self.sessions.write().await;
            guard.insert(peer_id.clone(), Arc::clone(&session))
        };
        if let Some(old) = previous {
            old.close().await;
        }

        let (init_tx, init_rx) = oneshot::channel();
        let aggregator = Arc::clone(&self.aggregator);
        let sessions_map = Arc::clone(&self.sessions);
        let session_ref = Arc::clone(&session);
        let reader_peer_id = peer_id.clone();

        tokio::spawn(async move {
            run_ws_reader_loop(
                reader_peer_id,
                receiver,
                session_ref,
                aggregator,
                sessions_map,
                Some(init_tx),
            )
            .await;
        });

        let _ = tokio::time::timeout(Duration::from_secs(5), init_rx).await;
        Ok(peer_record)
    }

    async fn rpc_call(&self, node_id: &NodeId, req: &PeerRpcMessage) -> Result<PeerRpcMessage> {
        let session = {
            let guard = self.sessions.read().await;
            guard.get(node_id).cloned()
        };
        let session = session.ok_or_else(|| MobileError::NodeNotConnected(node_id.to_string()))?;
        match session.call(req).await? {
            PeerRpcMessage::RpcError { message } => Err(MobileError::Remote(message)),
            resp => Ok(resp),
        }
    }

    /// Queries real-time node & vault status from `node_id`.
    pub async fn node_status(&self, node_id: &NodeId) -> Result<RemoteNodeStatus> {
        match self
            .rpc_call(node_id, &PeerRpcMessage::NodeStatusReq)
            .await?
        {
            PeerRpcMessage::NodeStatusResp(status) => Ok(status),
            other => Err(MobileError::Protocol(format!(
                "expected NodeStatusResp, got {other:?}"
            ))),
        }
    }

    /// Collects status for all paired nodes (live RPC for connected nodes, offline fallback otherwise).
    pub async fn list_nodes_status(&self) -> Vec<RemoteNodeStatus> {
        let peers = self.paired_peers();
        let mut out = Vec::with_capacity(peers.len());
        for peer in peers {
            if self.is_connected(&peer.peer_id).await {
                if let Ok(status) = self.node_status(&peer.peer_id).await {
                    out.push(status);
                    continue;
                }
            }
            let active_session_count = self
                .aggregator
                .snapshot_for_node(&peer.peer_id)
                .map(|s| s.sessions.len())
                .unwrap_or(0);
            out.push(RemoteNodeStatus {
                node_id: peer.peer_id,
                vault_state: VaultLockState::Locked,
                active_session_count,
                paused: false,
                pending_approval_count: 0,
            });
        }
        out
    }

    /// Toggles the global *Pause All Bots & Triggers* emergency switch on `node_id`.
    pub async fn set_node_paused(&self, node_id: &NodeId, paused: bool) -> Result<bool> {
        match self
            .rpc_call(node_id, &PeerRpcMessage::NodeSetPausedReq { paused })
            .await?
        {
            PeerRpcMessage::NodeSetPausedResp { paused } => Ok(paused),
            other => Err(MobileError::Protocol(format!(
                "expected NodeSetPausedResp, got {other:?}"
            ))),
        }
    }

    /// Unseals a locked headless node's encrypted vault in RAM over mTLS (`T8.3`, `T9.2`).
    pub async fn unseal_vault(
        &self,
        node_id: &NodeId,
        passphrase: String,
    ) -> Result<(bool, VaultLockState, Option<String>)> {
        match self
            .rpc_call(node_id, &PeerRpcMessage::VaultUnsealReq { passphrase })
            .await?
        {
            PeerRpcMessage::VaultUnsealResp {
                ok,
                lock_state,
                error,
            } => Ok((ok, lock_state, error)),
            other => Err(MobileError::Protocol(format!(
                "expected VaultUnsealResp, got {other:?}"
            ))),
        }
    }

    /// Fetches pending change requests, untrusted configs, and askpass prompts from all connected nodes.
    pub async fn list_pending_approvals(&self) -> Result<Vec<RemotePendingApprovalsBundle>> {
        let connected_ids: Vec<NodeId> = {
            let guard = self.sessions.read().await;
            guard.keys().cloned().collect()
        };
        let mut bundles = Vec::new();
        for node_id in connected_ids {
            match self
                .rpc_call(&node_id, &PeerRpcMessage::PendingApprovalsReq)
                .await?
            {
                PeerRpcMessage::PendingApprovalsResp(bundle) => bundles.push(bundle),
                other => {
                    return Err(MobileError::Protocol(format!(
                        "expected PendingApprovalsResp, got {other:?}"
                    )));
                }
            }
        }
        bundles.sort_by(|a, b| a.node_id.cmp(&b.node_id));
        Ok(bundles)
    }

    /// Signs and submits a `SEC-S3` approval decision to `node_id` (`T9.2`), after the
    /// [`BiometricAuthGate`] check.
    #[allow(clippy::too_many_arguments)]
    pub async fn submit_signed_approval(
        &self,
        node_id: &NodeId,
        req_id: ChangeReqId,
        payload_sha256: String,
        approved: bool,
        note: Option<String>,
        now_ms: i64,
    ) -> Result<(bool, Option<String>)> {
        let envelope = self.identity.sign_approval(
            self.biometric.as_ref(),
            node_id.clone(),
            req_id,
            payload_sha256,
            approved,
            note,
            now_ms,
        )?;
        match self
            .rpc_call(node_id, &PeerRpcMessage::SignedApprovalSubmit(envelope))
            .await?
        {
            PeerRpcMessage::SignedApprovalResp {
                accepted, error, ..
            } => Ok((accepted, error)),
            other => Err(MobileError::Protocol(format!(
                "expected SignedApprovalResp, got {other:?}"
            ))),
        }
    }

    /// Fetches HLC-ordered chat messages for `(channel_id, project_id)` from `node_id`.
    pub async fn sync_chat_messages(
        &self,
        node_id: &NodeId,
        channel_id: String,
        project_id: Option<ProjectId>,
    ) -> Result<Vec<WireGroupMessage>> {
        match self
            .rpc_call(
                node_id,
                &PeerRpcMessage::SyncGroupMessagesReq {
                    channel_id,
                    project_id,
                    since_hlc: None,
                    limit: Some(200),
                    frontier: None,
                },
            )
            .await?
        {
            PeerRpcMessage::SyncGroupMessagesResp { messages, .. } => Ok(messages),
            other => Err(MobileError::Protocol(format!(
                "expected SyncGroupMessagesResp, got {other:?}"
            ))),
        }
    }

    /// Sends a new chat message (and optional `@bot` mentions) to `node_id` (`T9.3`).
    pub async fn send_chat_message(
        &self,
        node_id: &NodeId,
        channel_id: String,
        project_id: Option<ProjectId>,
        bot_id: Option<BotId>,
        body: String,
        mentions: Vec<String>,
    ) -> Result<(String, HlcTimestamp)> {
        match self
            .rpc_call(
                node_id,
                &PeerRpcMessage::SendChatReq {
                    channel_id,
                    project_id,
                    bot_id,
                    body,
                    mentions,
                },
            )
            .await?
        {
            PeerRpcMessage::SendChatResp { msg_id, hlc } => Ok((msg_id, hlc)),
            other => Err(MobileError::Protocol(format!(
                "expected SendChatResp, got {other:?}"
            ))),
        }
    }

    /// Spins off a parallel `task` session on `node_id` (`T9.3`, `FR-U3`).
    #[allow(clippy::too_many_arguments)]
    pub async fn spin_off_task(
        &self,
        node_id: &NodeId,
        project_id: Option<ProjectId>,
        bot_id: BotId,
        origin_session_id: Option<SessionId>,
        title: String,
        prompt: String,
        use_worktree: bool,
    ) -> Result<SessionId> {
        match self
            .rpc_call(
                node_id,
                &PeerRpcMessage::SpinOffTaskReq {
                    project_id,
                    bot_id,
                    origin_session_id,
                    title,
                    prompt,
                    use_worktree,
                },
            )
            .await?
        {
            PeerRpcMessage::SpinOffTaskResp { session_id } => Ok(session_id),
            other => Err(MobileError::Protocol(format!(
                "expected SpinOffTaskResp, got {other:?}"
            ))),
        }
    }

    /// Sends a live steer, cancel, or merge-worktree control action to a session on `node_id` (`T9.3`).
    pub async fn control_session(
        &self,
        node_id: &NodeId,
        session_id: SessionId,
        action: RemoteSessionControlAction,
    ) -> Result<(bool, Option<String>)> {
        match self
            .rpc_call(
                node_id,
                &PeerRpcMessage::SessionControlReq { session_id, action },
            )
            .await?
        {
            PeerRpcMessage::SessionControlResp { ok, detail, .. } => Ok((ok, detail)),
            other => Err(MobileError::Protocol(format!(
                "expected SessionControlResp, got {other:?}"
            ))),
        }
    }

    /// Lists dynamic workflows & plugin catalogs registered on `node_id` (`T9.4`, `RES-3`).
    pub async fn list_catalogs(
        &self,
        node_id: &NodeId,
        project_id: Option<ProjectId>,
    ) -> Result<Vec<RemoteCatalogWithItems>> {
        match self
            .rpc_call(node_id, &PeerRpcMessage::CatalogListReq { project_id })
            .await?
        {
            PeerRpcMessage::CatalogListResp { catalogs, .. } => Ok(catalogs),
            other => Err(MobileError::Protocol(format!(
                "expected CatalogListResp, got {other:?}"
            ))),
        }
    }

    /// Launches a workflow or plugin catalog item as a `SessionKind::Task` on `node_id` (`T9.4`).
    pub async fn launch_catalog_item(
        &self,
        node_id: &NodeId,
        catalog_id: String,
        item_id: String,
        project_id: Option<ProjectId>,
        bot_id: Option<BotId>,
        params: serde_json::Value,
    ) -> Result<(SessionId, Option<WorkflowRunId>)> {
        match self
            .rpc_call(
                node_id,
                &PeerRpcMessage::CatalogLaunchReq {
                    catalog_id,
                    item_id,
                    project_id,
                    bot_id,
                    params,
                },
            )
            .await?
        {
            PeerRpcMessage::CatalogLaunchResp {
                session_id,
                workflow_run_id,
            } => Ok((session_id, workflow_run_id)),
            other => Err(MobileError::Protocol(format!(
                "expected CatalogLaunchResp, got {other:?}"
            ))),
        }
    }

    /// Searches project files/context items on `node_id` for typed launcher pickers (`T9.4`).
    pub async fn search_project_context(
        &self,
        node_id: &NodeId,
        project_id: ProjectId,
        query: String,
        limit: Option<usize>,
    ) -> Result<Vec<String>> {
        match self
            .rpc_call(
                node_id,
                &PeerRpcMessage::ContextSearchReq {
                    project_id,
                    query,
                    limit,
                },
            )
            .await?
        {
            PeerRpcMessage::ContextSearchResp { items } => Ok(items),
            other => Err(MobileError::Protocol(format!(
                "expected ContextSearchResp, got {other:?}"
            ))),
        }
    }

    fn persist_paired_nodes(&self) -> Result<()> {
        let path = self.storage_dir.join(PAIRED_NODES_FILE);
        let tmp_path = self.storage_dir.join("paired_nodes.json.tmp");
        let records = self.registry.list_cached();
        let bytes = serde_json::to_vec_pretty(&records)?;

        let mut opts = OpenOptions::new();
        opts.write(true).create(true).truncate(true);
        #[cfg(unix)]
        opts.mode(0o600);

        let mut file = opts.open(&tmp_path)?;
        file.write_all(&bytes)?;
        file.sync_all()?;
        drop(file);
        #[cfg(unix)]
        fs::set_permissions(&tmp_path, fs::Permissions::from_mode(0o600))?;
        fs::rename(&tmp_path, &path)?;
        Ok(())
    }
}

async fn run_ws_reader_loop<S>(
    peer_id: NodeId,
    mut receiver: WsPeerReceiver<S>,
    session: Arc<NodeWsSession>,
    aggregator: Arc<FederatedWorldAggregator>,
    sessions_map: Arc<RwLock<HashMap<NodeId, Arc<NodeWsSession>>>>,
    mut init_tx: Option<oneshot::Sender<()>>,
) where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    while let Ok(Some(msg)) = receiver.recv().await {
        match msg {
            PeerRpcMessage::WorldSnapshot { node_id, snapshot } => {
                aggregator.upsert_snapshot(&node_id, snapshot);
                if let Some(tx) = init_tx.take() {
                    let _ = tx.send(());
                }
            }
            PeerRpcMessage::WorldDelta { node_id, delta } => {
                aggregator.apply_delta(&node_id, delta);
            }
            PeerRpcMessage::Hello { .. } => {}
            other => {
                let waiter = {
                    let mut pending = session.pending_rpc.lock().await;
                    pending.pop_front()
                };
                if let Some(tx) = waiter {
                    let _ = tx.send(other);
                }
            }
        }
    }

    if let Some(tx) = init_tx.take() {
        let _ = tx.send(());
    }

    {
        let mut guard = sessions_map.write().await;
        if let Some(current) = guard.get(&peer_id) {
            if Arc::ptr_eq(current, &session) {
                guard.remove(&peer_id);
                aggregator.mark_node_offline(&peer_id);
            }
        }
    }
    let mut pending = session.pending_rpc.lock().await;
    pending.clear();
}

fn load_paired_nodes_file(path: &Path) -> Result<Vec<PairedPeerRecord>> {
    if !path.exists() {
        return Ok(Vec::new());
    }
    let raw = fs::read_to_string(path)?;
    if raw.trim().is_empty() {
        return Ok(Vec::new());
    }
    Ok(serde_json::from_str(&raw)?)
}

fn current_unix_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}
