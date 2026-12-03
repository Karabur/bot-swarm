//! Mutually authenticated `rustls` transport (framed TCP and mTLS WebSocket) pinned
//! strictly against `paired_peers`, with bidirectional JSON-RPC [`PeerRpcMessage`] (`T8.4`, `T9.1`, `SEC-S4`).

use crate::causal_sync::{ContextSnippetHandoff, OriginFrontier, WireGroupMessage};
use crate::discovery::FEDERATION_WIRE_VERSION;
use crate::error::{FederationError, Result};
use crate::identity::{
    cert_fingerprint_sha256, ensure_rustls_crypto_provider, DeviceIdentity, PeerRole,
};
use crate::pairing::PairedPeerRecord;
#[cfg(feature = "server")]
use crate::pairing::PairedPeersStore;
use crate::signed_approvals::SignedApprovalEnvelope;
use bs_proto::{
    BotId, ChangeReqId, HlcTimestamp, NodeId, ProjectId, RemoteCatalogWithItems, RemoteNodeStatus,
    RemotePendingApprovalsBundle, RemoteSessionControlAction, SessionId, VaultLockState,
    WorkflowRunId, WorldDelta, WorldSnapshot,
};
use futures_util::stream::{SplitSink, SplitStream};
use futures_util::{SinkExt, StreamExt};
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName, UnixTime};
use rustls::server::danger::{ClientCertVerified, ClientCertVerifier};
use rustls::{DigitallySignedStruct, DistinguishedName, SignatureScheme};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::{Arc, RwLock};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio_rustls::{TlsAcceptor, TlsConnector};
use tokio_tungstenite::tungstenite::Message as WsMessage;
use tokio_tungstenite::{accept_async, client_async, WebSocketStream};

/// Maximum framed RPC payload size (16 MiB).
pub const MAX_RPC_FRAME_BYTES: usize = 16 * 1024 * 1024;

/// TLS ALPN protocol id for the 1-time `bspair://` pairing ceremony (server cert only).
pub const ALPN_PAIRING: &[u8] = b"bs-pair/1";
/// TLS ALPN protocol id for length-prefixed JSON-RPC over mTLS (node-to-node peers).
pub const ALPN_PEER_FRAMED: &[u8] = b"bs-peer/1";
/// TLS ALPN protocol id for JSON-RPC over an mTLS WebSocket (mobile and other admin clients).
pub const ALPN_PEER_WS: &[u8] = b"bs-ws/1";

/// In-memory synchronized lookup cache of `paired_peers` keyed by lowercase certificate SHA-256 hex,
/// enabling lock-free synchronous certificate verification inside `rustls` handshake callbacks.
#[derive(Debug, Default)]
pub struct PairedPeersRegistry {
    #[cfg(feature = "server")]
    store: Option<PairedPeersStore>,
    by_cert_fp: RwLock<HashMap<String, PairedPeerRecord>>,
}

impl PairedPeersRegistry {
    /// Creates an empty in-memory [`PairedPeersRegistry`] (usable in client-only mode).
    pub fn new() -> Self {
        Self::default()
    }

    /// Creates an in-memory [`PairedPeersRegistry`] pre-populated with `records`.
    pub fn from_records(records: impl IntoIterator<Item = PairedPeerRecord>) -> Self {
        let mut map = HashMap::new();
        for rec in records {
            map.insert(rec.cert_sha256_hex.to_ascii_lowercase(), rec);
        }
        Self {
            #[cfg(feature = "server")]
            store: None,
            by_cert_fp: RwLock::new(map),
        }
    }

    /// Inserts or updates `record` in the in-memory certificate pin cache.
    pub fn insert_in_memory(&self, record: PairedPeerRecord) {
        let mut guard = self
            .by_cert_fp
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.insert(record.cert_sha256_hex.to_ascii_lowercase(), record);
    }

    /// Removes all pinned entries matching `peer_id` from the in-memory cache.
    pub fn remove_in_memory(&self, peer_id: &NodeId) -> bool {
        let mut guard = self
            .by_cert_fp
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let before = guard.len();
        guard.retain(|_, rec| &rec.peer_id != peer_id);
        guard.len() < before
    }

    /// Returns a snapshot of all currently cached [`PairedPeerRecord`]s sorted by `peer_id`.
    pub fn list_cached(&self) -> Vec<PairedPeerRecord> {
        let guard = self
            .by_cert_fp
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut out: Vec<PairedPeerRecord> = guard.values().cloned().collect();
        out.sort_by(|a, b| a.peer_id.cmp(&b.peer_id));
        out
    }

    /// Loads all `paired_peers` rows from SQLite into an in-memory pinned registry.
    #[cfg(feature = "server")]
    pub async fn load_from_store(store: PairedPeersStore) -> Result<Self> {
        let registry = Self {
            store: Some(store),
            by_cert_fp: RwLock::new(HashMap::new()),
        };
        registry.refresh().await?;
        Ok(registry)
    }

    /// Reloads the in-memory certificate pin cache from SQLite `paired_peers`.
    #[cfg(feature = "server")]
    pub async fn refresh(&self) -> Result<()> {
        let Some(ref store) = self.store else {
            return Ok(());
        };
        let peers = store.list_peers().await?;
        let mut guard = self
            .by_cert_fp
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.clear();
        for peer in peers {
            guard.insert(peer.cert_sha256_hex.to_ascii_lowercase(), peer);
        }
        Ok(())
    }

    /// Persists `record` into SQLite (if store-backed) and updates the in-memory pin cache atomically.
    #[cfg(feature = "server")]
    pub async fn upsert_and_cache(&self, record: &PairedPeerRecord) -> Result<()> {
        if let Some(ref store) = self.store {
            store.upsert_peer(record).await?;
        }
        self.insert_in_memory(record.clone());
        Ok(())
    }

    /// Removes `peer_id` from SQLite (if store-backed) and the in-memory pin cache.
    #[cfg(feature = "server")]
    pub async fn remove_and_uncache(&self, peer_id: &NodeId) -> Result<bool> {
        let removed_store = if let Some(ref store) = self.store {
            store.remove_peer(peer_id).await?
        } else {
            false
        };
        let removed_mem = self.remove_in_memory(peer_id);
        Ok(removed_store || removed_mem)
    }

    /// Looks up a paired peer synchronously by X.509 certificate SHA-256 hex fingerprint.
    pub fn lookup_by_cert_sha256(&self, cert_sha256_hex: &str) -> Option<PairedPeerRecord> {
        let fp = cert_sha256_hex.to_ascii_lowercase();
        let guard = self
            .by_cert_fp
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.get(&fp).cloned()
    }

    /// Looks up a paired peer synchronously by [`NodeId`].
    pub fn lookup_by_peer_id(&self, peer_id: &NodeId) -> Option<PairedPeerRecord> {
        let guard = self
            .by_cert_fp
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.values().find(|rec| &rec.peer_id == peer_id).cloned()
    }
}

/// Negotiated `Hello` handshake metadata exchanged immediately after mTLS completes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeerHello {
    pub wire_version: u16,
    pub node_id: NodeId,
    pub role: PeerRole,
}

/// Framed bidirectional JSON-RPC message sent over an mTLS [`PeerConnection`] or [`WsPeerConnection`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "method", content = "params", rename_all = "snake_case")]
pub enum PeerRpcMessage {
    Hello {
        wire_version: u16,
        node_id: NodeId,
        role: PeerRole,
    },
    SyncGroupMessagesReq {
        channel_id: String,
        #[serde(default)]
        project_id: Option<ProjectId>,
        /// Legacy scalar watermark, used only when `frontier` is absent.
        #[serde(default)]
        since_hlc: Option<HlcTimestamp>,
        #[serde(default)]
        limit: Option<usize>,
        /// Per-origin frontier of the requester (review-3 F2). When present, the response
        /// holds every message above its origin's entry, so a message that reached the peer
        /// late (with a lower HLC than others already pulled) is still delivered.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        frontier: Option<Vec<OriginFrontier>>,
    },
    SyncGroupMessagesResp {
        channel_id: String,
        messages: Vec<WireGroupMessage>,
    },
    ShareContextSnippet(ContextSnippetHandoff),
    ShareContextSnippetAck {
        snippet_id: String,
        accepted: bool,
    },
    WorldSubscribe {
        #[serde(default)]
        since_ms: Option<u64>,
    },
    WorldSnapshot {
        node_id: NodeId,
        snapshot: WorldSnapshot,
    },
    WorldDelta {
        node_id: NodeId,
        delta: WorldDelta,
    },
    VaultUnsealReq {
        passphrase: String,
    },
    VaultUnsealResp {
        ok: bool,
        lock_state: VaultLockState,
        #[serde(default)]
        error: Option<String>,
    },
    SignedApprovalSubmit(SignedApprovalEnvelope),
    SignedApprovalResp {
        req_id: ChangeReqId,
        accepted: bool,
        #[serde(default)]
        error: Option<String>,
    },
    NodeStatusReq,
    NodeStatusResp(RemoteNodeStatus),
    NodeSetPausedReq {
        paused: bool,
    },
    NodeSetPausedResp {
        paused: bool,
    },
    PendingApprovalsReq,
    PendingApprovalsResp(RemotePendingApprovalsBundle),
    SendChatReq {
        channel_id: String,
        #[serde(default)]
        project_id: Option<ProjectId>,
        #[serde(default)]
        bot_id: Option<BotId>,
        body: String,
        #[serde(default)]
        mentions: Vec<String>,
    },
    SendChatResp {
        msg_id: String,
        hlc: HlcTimestamp,
    },
    SpinOffTaskReq {
        #[serde(default)]
        project_id: Option<ProjectId>,
        bot_id: BotId,
        #[serde(default)]
        origin_session_id: Option<SessionId>,
        title: String,
        prompt: String,
        #[serde(default)]
        use_worktree: bool,
    },
    SpinOffTaskResp {
        session_id: SessionId,
    },
    SessionControlReq {
        session_id: SessionId,
        action: RemoteSessionControlAction,
    },
    SessionControlResp {
        session_id: SessionId,
        ok: bool,
        #[serde(default)]
        detail: Option<String>,
    },
    CatalogListReq {
        #[serde(default)]
        project_id: Option<ProjectId>,
    },
    CatalogListResp {
        node_id: NodeId,
        catalogs: Vec<RemoteCatalogWithItems>,
    },
    CatalogLaunchReq {
        catalog_id: String,
        item_id: String,
        #[serde(default)]
        project_id: Option<ProjectId>,
        #[serde(default)]
        bot_id: Option<BotId>,
        #[serde(default)]
        params: serde_json::Value,
    },
    CatalogLaunchResp {
        session_id: SessionId,
        #[serde(default)]
        workflow_run_id: Option<WorkflowRunId>,
    },
    ContextSearchReq {
        project_id: ProjectId,
        query: String,
        #[serde(default)]
        limit: Option<usize>,
    },
    ContextSearchResp {
        items: Vec<String>,
    },
    /// Sent in place of the normal response when the node failed to handle a request, so the
    /// caller gets an explicit error instead of a dropped connection.
    RpcError {
        message: String,
    },
}

impl PeerRpcMessage {
    /// Returns the wire method name (the serde `method` tag) of this message.
    pub fn method_name(&self) -> &'static str {
        match self {
            Self::Hello { .. } => "hello",
            Self::SyncGroupMessagesReq { .. } => "sync_group_messages_req",
            Self::SyncGroupMessagesResp { .. } => "sync_group_messages_resp",
            Self::ShareContextSnippet(_) => "share_context_snippet",
            Self::ShareContextSnippetAck { .. } => "share_context_snippet_ack",
            Self::WorldSubscribe { .. } => "world_subscribe",
            Self::WorldSnapshot { .. } => "world_snapshot",
            Self::WorldDelta { .. } => "world_delta",
            Self::VaultUnsealReq { .. } => "vault_unseal_req",
            Self::VaultUnsealResp { .. } => "vault_unseal_resp",
            Self::SignedApprovalSubmit(_) => "signed_approval_submit",
            Self::SignedApprovalResp { .. } => "signed_approval_resp",
            Self::NodeStatusReq => "node_status_req",
            Self::NodeStatusResp(_) => "node_status_resp",
            Self::NodeSetPausedReq { .. } => "node_set_paused_req",
            Self::NodeSetPausedResp { .. } => "node_set_paused_resp",
            Self::PendingApprovalsReq => "pending_approvals_req",
            Self::PendingApprovalsResp(_) => "pending_approvals_resp",
            Self::SendChatReq { .. } => "send_chat_req",
            Self::SendChatResp { .. } => "send_chat_resp",
            Self::SpinOffTaskReq { .. } => "spin_off_task_req",
            Self::SpinOffTaskResp { .. } => "spin_off_task_resp",
            Self::SessionControlReq { .. } => "session_control_req",
            Self::SessionControlResp { .. } => "session_control_resp",
            Self::CatalogListReq { .. } => "catalog_list_req",
            Self::CatalogListResp { .. } => "catalog_list_resp",
            Self::CatalogLaunchReq { .. } => "catalog_launch_req",
            Self::CatalogLaunchResp { .. } => "catalog_launch_resp",
            Self::ContextSearchReq { .. } => "context_search_req",
            Self::ContextSearchResp { .. } => "context_search_resp",
            Self::RpcError { .. } => "rpc_error",
        }
    }

    /// Returns `true` if a peer pinned with `role` may send this message to a node.
    ///
    /// The allowlist is explicit per method, so a new RPC is denied to everyone until it is
    /// added here:
    ///
    /// - [`PeerRole::PeerNode`] (another node of the swarm) may only sync the causal log, hand
    ///   over context snippets, and read status and the world graph.
    /// - [`PeerRole::AdminClient`] (the user's desktop or phone) may also unseal the vault, pause
    ///   the node, submit approvals, post chat, and start or control sessions.
    ///
    /// Response frames are inert (the node ignores them), so any role may send them.
    pub fn is_allowed_for(&self, role: PeerRole) -> bool {
        match self {
            // Handshake and inert responses.
            Self::Hello { .. }
            | Self::SyncGroupMessagesResp { .. }
            | Self::ShareContextSnippetAck { .. }
            | Self::WorldSnapshot { .. }
            | Self::WorldDelta { .. }
            | Self::VaultUnsealResp { .. }
            | Self::SignedApprovalResp { .. }
            | Self::NodeStatusResp(_)
            | Self::NodeSetPausedResp { .. }
            | Self::PendingApprovalsResp(_)
            | Self::SendChatResp { .. }
            | Self::SpinOffTaskResp { .. }
            | Self::SessionControlResp { .. }
            | Self::CatalogListResp { .. }
            | Self::CatalogLaunchResp { .. }
            | Self::ContextSearchResp { .. }
            | Self::RpcError { .. } => true,
            // Node-to-node federation.
            Self::SyncGroupMessagesReq { .. }
            | Self::ShareContextSnippet(_)
            | Self::NodeStatusReq
            | Self::WorldSubscribe { .. } => true,
            // Administrative control: admin clients only.
            Self::VaultUnsealReq { .. }
            | Self::SignedApprovalSubmit(_)
            | Self::NodeSetPausedReq { .. }
            | Self::PendingApprovalsReq
            | Self::SendChatReq { .. }
            | Self::SpinOffTaskReq { .. }
            | Self::SessionControlReq { .. }
            | Self::CatalogListReq { .. }
            | Self::CatalogLaunchReq { .. }
            | Self::ContextSearchReq { .. } => role == PeerRole::AdminClient,
        }
    }
}

/// Checks that the authenticated `peer` (its role as pinned at pairing time, never the role it
/// claims in `Hello`) may send `msg`. Returns [`FederationError::UnauthorizedRpc`] otherwise.
pub fn authorize_peer_rpc(peer: &PairedPeerRecord, msg: &PeerRpcMessage) -> Result<()> {
    if msg.is_allowed_for(peer.role) {
        Ok(())
    } else {
        Err(FederationError::UnauthorizedRpc {
            peer_id: peer.peer_id.to_string(),
            role: peer.role.as_str().to_owned(),
            method: msg.method_name().to_owned(),
        })
    }
}

/// Mutually authenticated TLS peer connection with length-prefixed JSON-RPC framing.
pub struct PeerConnection<S> {
    stream: S,
    peer: PairedPeerRecord,
}

impl<S> std::fmt::Debug for PeerConnection<S> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PeerConnection")
            .field("peer", &self.peer)
            .finish_non_exhaustive()
    }
}

impl<S> PeerConnection<S>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    /// Returns the authenticated [`PairedPeerRecord`] bound to this TLS session.
    pub fn peer(&self) -> &PairedPeerRecord {
        &self.peer
    }

    /// Sends a length-prefixed JSON [`PeerRpcMessage`] frame and flushes the stream.
    pub async fn send(&mut self, msg: &PeerRpcMessage) -> Result<()> {
        let payload = serde_json::to_vec(msg)?;
        if payload.len() > MAX_RPC_FRAME_BYTES {
            return Err(FederationError::Protocol(format!(
                "outgoing RPC frame ({} bytes) exceeds max ({MAX_RPC_FRAME_BYTES})",
                payload.len()
            )));
        }
        let len = (payload.len() as u32).to_be_bytes();
        self.stream.write_all(&len).await?;
        self.stream.write_all(&payload).await?;
        self.stream.flush().await?;
        Ok(())
    }

    /// Reads the next length-prefixed JSON [`PeerRpcMessage`] frame, returning `Ok(None)` on clean EOF.
    pub async fn recv(&mut self) -> Result<Option<PeerRpcMessage>> {
        let mut len_buf = [0u8; 4];
        match self.stream.read_exact(&mut len_buf).await {
            Ok(_) => {}
            Err(err) if err.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(None),
            Err(err) => return Err(err.into()),
        }
        let len = u32::from_be_bytes(len_buf) as usize;
        if len == 0 || len > MAX_RPC_FRAME_BYTES {
            return Err(FederationError::Protocol(format!(
                "invalid incoming RPC frame length {len}"
            )));
        }
        let mut buf = vec![0u8; len];
        self.stream.read_exact(&mut buf).await?;
        Ok(Some(serde_json::from_slice(&buf)?))
    }

    /// Exchanges `Hello` frames, verifying `wire_version == FEDERATION_WIRE_VERSION` and
    /// confirming the peer's `Hello.node_id` and `Hello.role` match its mTLS-pinned record.
    pub async fn negotiate_hello(
        &mut self,
        local_id: &NodeId,
        local_role: PeerRole,
    ) -> Result<PeerHello> {
        self.send(&PeerRpcMessage::Hello {
            wire_version: FEDERATION_WIRE_VERSION,
            node_id: local_id.clone(),
            role: local_role,
        })
        .await?;

        let msg = self.recv().await?;
        verify_hello_msg(msg, &self.peer)
    }

    /// Gracefully shuts down the underlying TLS stream.
    pub async fn shutdown(mut self) -> Result<()> {
        self.stream.shutdown().await?;
        Ok(())
    }
}

/// Mutually authenticated TLS WebSocket peer connection carrying JSON [`PeerRpcMessage`] frames.
pub struct WsPeerConnection<S> {
    ws: WebSocketStream<S>,
    peer: PairedPeerRecord,
}

impl<S> std::fmt::Debug for WsPeerConnection<S> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WsPeerConnection")
            .field("peer", &self.peer)
            .finish_non_exhaustive()
    }
}

/// Write half of a split [`WsPeerConnection`].
pub struct WsPeerSender<S> {
    sink: SplitSink<WebSocketStream<S>, WsMessage>,
}

/// Read half of a split [`WsPeerConnection`].
pub struct WsPeerReceiver<S> {
    stream: SplitStream<WebSocketStream<S>>,
}

impl<S> std::fmt::Debug for WsPeerSender<S> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WsPeerSender").finish_non_exhaustive()
    }
}

impl<S> std::fmt::Debug for WsPeerReceiver<S> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WsPeerReceiver").finish_non_exhaustive()
    }
}

impl<S> WsPeerConnection<S>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    /// Returns the authenticated [`PairedPeerRecord`] bound to this mTLS WebSocket session.
    pub fn peer(&self) -> &PairedPeerRecord {
        &self.peer
    }

    /// Serializes `msg` as a JSON text WebSocket frame and flushes it.
    pub async fn send(&mut self, msg: &PeerRpcMessage) -> Result<()> {
        let payload = encode_ws_rpc_text(msg)?;
        self.ws.send(WsMessage::Text(payload.into())).await?;
        Ok(())
    }

    /// Receives the next JSON [`PeerRpcMessage`] from WebSocket frames, returning `Ok(None)` on close/EOF.
    pub async fn recv(&mut self) -> Result<Option<PeerRpcMessage>> {
        while let Some(frame_res) = self.ws.next().await {
            match frame_res {
                Ok(WsMessage::Text(txt)) => return decode_ws_rpc_bytes(txt.as_bytes()).map(Some),
                Ok(WsMessage::Binary(bin)) => return decode_ws_rpc_bytes(&bin).map(Some),
                Ok(WsMessage::Ping(payload)) => {
                    let _ = self.ws.send(WsMessage::Pong(payload)).await;
                }
                Ok(WsMessage::Pong(_)) | Ok(WsMessage::Frame(_)) => {}
                Ok(WsMessage::Close(_)) => return Ok(None),
                Err(err) if is_ws_clean_close(&err) => return Ok(None),
                Err(err) => return Err(err.into()),
            }
        }
        Ok(None)
    }

    /// Exchanges `Hello` frames over the WebSocket session, verifying `wire_version == 1`
    /// and that `peer_id` and `role` match the pinned record.
    pub async fn negotiate_hello(
        &mut self,
        local_id: &NodeId,
        local_role: PeerRole,
    ) -> Result<PeerHello> {
        self.send(&PeerRpcMessage::Hello {
            wire_version: FEDERATION_WIRE_VERSION,
            node_id: local_id.clone(),
            role: local_role,
        })
        .await?;

        let msg = self.recv().await?;
        verify_hello_msg(msg, &self.peer)
    }

    /// Gracefully closes the WebSocket connection.
    pub async fn close(&mut self) -> Result<()> {
        match self.ws.close(None).await {
            Ok(()) => Ok(()),
            Err(err) if is_ws_clean_close(&err) => Ok(()),
            Err(err) => Err(err.into()),
        }
    }

    /// Splits the WebSocket connection into independent [`WsPeerSender`] and [`WsPeerReceiver`] halves.
    pub fn into_split(self) -> (WsPeerSender<S>, WsPeerReceiver<S>, PairedPeerRecord) {
        let (sink, stream) = self.ws.split();
        (WsPeerSender { sink }, WsPeerReceiver { stream }, self.peer)
    }
}

impl<S> WsPeerSender<S>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    /// Serializes and sends a [`PeerRpcMessage`] over the WebSocket sink.
    pub async fn send(&mut self, msg: &PeerRpcMessage) -> Result<()> {
        let payload = encode_ws_rpc_text(msg)?;
        self.sink.send(WsMessage::Text(payload.into())).await?;
        Ok(())
    }

    /// Closes the WebSocket write half.
    pub async fn close(&mut self) -> Result<()> {
        match self.sink.close().await {
            Ok(()) => Ok(()),
            Err(err) if is_ws_clean_close(&err) => Ok(()),
            Err(err) => Err(err.into()),
        }
    }
}

impl<S> WsPeerReceiver<S>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    /// Receives the next [`PeerRpcMessage`] from the WebSocket stream, returning `Ok(None)` on EOF/close.
    pub async fn recv(&mut self) -> Result<Option<PeerRpcMessage>> {
        while let Some(frame_res) = self.stream.next().await {
            match frame_res {
                Ok(WsMessage::Text(txt)) => return decode_ws_rpc_bytes(txt.as_bytes()).map(Some),
                Ok(WsMessage::Binary(bin)) => return decode_ws_rpc_bytes(&bin).map(Some),
                Ok(WsMessage::Ping(_)) | Ok(WsMessage::Pong(_)) | Ok(WsMessage::Frame(_)) => {}
                Ok(WsMessage::Close(_)) => return Ok(None),
                Err(err) if is_ws_clean_close(&err) => return Ok(None),
                Err(err) => return Err(err.into()),
            }
        }
        Ok(None)
    }
}

fn encode_ws_rpc_text(msg: &PeerRpcMessage) -> Result<String> {
    let payload = serde_json::to_string(msg)?;
    if payload.len() > MAX_RPC_FRAME_BYTES {
        return Err(FederationError::Protocol(format!(
            "outgoing RPC frame ({} bytes) exceeds max ({MAX_RPC_FRAME_BYTES})",
            payload.len()
        )));
    }
    Ok(payload)
}

fn decode_ws_rpc_bytes(bytes: &[u8]) -> Result<PeerRpcMessage> {
    if bytes.is_empty() || bytes.len() > MAX_RPC_FRAME_BYTES {
        return Err(FederationError::Protocol(format!(
            "invalid incoming RPC frame length {}",
            bytes.len()
        )));
    }
    Ok(serde_json::from_slice(bytes)?)
}

fn is_ws_clean_close(err: &tokio_tungstenite::tungstenite::Error) -> bool {
    matches!(
        err,
        tokio_tungstenite::tungstenite::Error::ConnectionClosed
            | tokio_tungstenite::tungstenite::Error::AlreadyClosed
    )
}

fn verify_hello_msg(msg: Option<PeerRpcMessage>, pinned: &PairedPeerRecord) -> Result<PeerHello> {
    let expected_peer_id = &pinned.peer_id;
    let Some(msg) = msg else {
        return Err(FederationError::Protocol(
            "peer disconnected before sending Hello".to_owned(),
        ));
    };

    match msg {
        PeerRpcMessage::Hello {
            wire_version,
            node_id,
            role,
        } => {
            if wire_version != FEDERATION_WIRE_VERSION {
                return Err(FederationError::Protocol(format!(
                    "unsupported federation wire_version {wire_version} (expected {FEDERATION_WIRE_VERSION})"
                )));
            }
            if &node_id != expected_peer_id {
                return Err(FederationError::IdentityMismatch(format!(
                    "peer Hello node_id `{node_id}` does not match mTLS cert peer_id `{expected_peer_id}`"
                )));
            }
            if role != pinned.role {
                return Err(FederationError::IdentityMismatch(format!(
                    "peer Hello role `{role}` does not match the pinned role `{}` of `{expected_peer_id}`",
                    pinned.role
                )));
            }
            Ok(PeerHello {
                wire_version,
                node_id,
                role,
            })
        }
        other => Err(FederationError::Protocol(format!(
            "expected Hello message, got {other:?}"
        ))),
    }
}

async fn accept_mtls_tls<S>(
    stream: S,
    identity: &DeviceIdentity,
    registry: Arc<PairedPeersRegistry>,
) -> Result<(tokio_rustls::server::TlsStream<S>, PairedPeerRecord)>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let server_config = mtls_server_config(identity, &registry, None)?;
    let acceptor = TlsAcceptor::from(Arc::new(server_config));
    let tls_stream = acceptor.accept(stream).await?;
    let peer = pinned_client_peer(&tls_stream, &registry)?;
    Ok((tls_stream, peer))
}

/// Builds the server-side mTLS config that rejects any client certificate not pinned in `registry`
/// during the handshake. `alpn` optionally pins the negotiated ALPN protocol.
fn mtls_server_config(
    identity: &DeviceIdentity,
    registry: &Arc<PairedPeersRegistry>,
    alpn: Option<&[u8]>,
) -> Result<rustls::ServerConfig> {
    ensure_rustls_crypto_provider();

    let verifier = Arc::new(PinnedClientCertVerifier::new(Arc::clone(registry)));
    let cert_chain = vec![CertificateDer::from(identity.cert_der().to_vec())];
    let key_der = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(identity.private_key_pkcs8_der()?));

    let mut server_config = rustls::ServerConfig::builder()
        .with_client_cert_verifier(verifier)
        .with_single_cert(cert_chain, key_der)?;
    if let Some(proto) = alpn {
        server_config.alpn_protocols = vec![proto.to_vec()];
    }
    Ok(server_config)
}

/// Resolves the pinned [`PairedPeerRecord`] for the client certificate of a completed mTLS session.
fn pinned_client_peer<S>(
    tls_stream: &tokio_rustls::server::TlsStream<S>,
    registry: &PairedPeersRegistry,
) -> Result<PairedPeerRecord> {
    let peer_certs = tls_stream
        .get_ref()
        .1
        .peer_certificates()
        .ok_or_else(|| FederationError::UnknownPeer("missing client certificate".to_owned()))?;
    let leaf = peer_certs
        .first()
        .ok_or_else(|| FederationError::UnknownPeer("empty client certificate chain".to_owned()))?;
    let fp = cert_fingerprint_sha256(leaf.as_ref());
    registry
        .lookup_by_cert_sha256(&fp)
        .ok_or(FederationError::UnknownPeer(fp))
}

async fn connect_mtls_tls<S>(
    stream: S,
    identity: &DeviceIdentity,
    registry: Arc<PairedPeersRegistry>,
    expected_peer: Option<&NodeId>,
    alpn: &[u8],
) -> Result<(tokio_rustls::client::TlsStream<S>, PairedPeerRecord)>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    ensure_rustls_crypto_provider();

    let verifier = Arc::new(PinnedServerCertVerifier::new(
        Arc::clone(&registry),
        expected_peer.cloned(),
    ));
    let cert_chain = vec![CertificateDer::from(identity.cert_der().to_vec())];
    let key_der = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(identity.private_key_pkcs8_der()?));

    let mut client_config = rustls::ClientConfig::builder()
        .dangerous()
        .with_custom_certificate_verifier(verifier)
        .with_client_auth_cert(cert_chain, key_der)?;
    client_config.alpn_protocols = vec![alpn.to_vec()];
    let connector = TlsConnector::from(Arc::new(client_config));
    let server_name = ServerName::try_from("localhost".to_owned())
        .map_err(|_| FederationError::InvalidServerName("localhost".to_owned()))?;
    let tls_stream = connector.connect(server_name, stream).await?;

    let peer_certs = tls_stream
        .get_ref()
        .1
        .peer_certificates()
        .ok_or_else(|| FederationError::UnknownPeer("missing server certificate".to_owned()))?;
    let leaf = peer_certs
        .first()
        .ok_or_else(|| FederationError::UnknownPeer("empty server certificate chain".to_owned()))?;
    let fp = cert_fingerprint_sha256(leaf.as_ref());
    let peer = registry
        .lookup_by_cert_sha256(&fp)
        .ok_or_else(|| FederationError::UnknownPeer(fp))?;

    Ok((tls_stream, peer))
}

/// Accepts an incoming mTLS peer connection over `stream`, rejecting any client whose X.509
/// certificate SHA-256 is not pinned in `registry` during the TLS handshake (`RequireAnyAuthenticatedClient`).
pub async fn accept_mtls<S>(
    stream: S,
    identity: &DeviceIdentity,
    registry: Arc<PairedPeersRegistry>,
) -> Result<PeerConnection<tokio_rustls::server::TlsStream<S>>>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let (tls_stream, peer) = accept_mtls_tls(stream, identity, registry).await?;
    Ok(PeerConnection {
        stream: tls_stream,
        peer,
    })
}

/// Initiates an outbound mTLS connection over `stream`, authenticating with `identity` and
/// verifying the server's X.509 certificate SHA-256 against `registry` (and optional `expected_peer`).
pub async fn connect_mtls<S>(
    stream: S,
    identity: &DeviceIdentity,
    registry: Arc<PairedPeersRegistry>,
    expected_peer: Option<&NodeId>,
) -> Result<PeerConnection<tokio_rustls::client::TlsStream<S>>>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let (tls_stream, peer) =
        connect_mtls_tls(stream, identity, registry, expected_peer, ALPN_PEER_FRAMED).await?;
    Ok(PeerConnection {
        stream: tls_stream,
        peer,
    })
}

/// Production TCP convenience wrapper accepting an mTLS peer connection on `listener`.
pub async fn accept_mtls_tcp(
    listener: &TcpListener,
    identity: &DeviceIdentity,
    registry: Arc<PairedPeersRegistry>,
) -> Result<(
    PeerConnection<tokio_rustls::server::TlsStream<TcpStream>>,
    SocketAddr,
)> {
    let (stream, addr) = listener.accept().await?;
    let conn = accept_mtls(stream, identity, registry).await?;
    Ok((conn, addr))
}

/// Production TCP convenience wrapper dialing `endpoint` (`host:port`) over mTLS.
pub async fn connect_mtls_tcp(
    endpoint: &str,
    identity: &DeviceIdentity,
    registry: Arc<PairedPeersRegistry>,
    expected_peer: Option<&NodeId>,
) -> Result<PeerConnection<tokio_rustls::client::TlsStream<TcpStream>>> {
    let stream = TcpStream::connect(endpoint).await?;
    connect_mtls(stream, identity, registry, expected_peer).await
}

/// Accepts an incoming mTLS WebSocket peer connection over `stream`.
pub async fn accept_mtls_ws<S>(
    stream: S,
    identity: &DeviceIdentity,
    registry: Arc<PairedPeersRegistry>,
) -> Result<WsPeerConnection<tokio_rustls::server::TlsStream<S>>>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let (tls_stream, peer) = accept_mtls_tls(stream, identity, registry).await?;
    let ws = accept_async(tls_stream).await?;
    Ok(WsPeerConnection { ws, peer })
}

/// Initiates an outbound mTLS WebSocket connection over `stream`.
pub async fn connect_mtls_ws<S>(
    stream: S,
    identity: &DeviceIdentity,
    registry: Arc<PairedPeersRegistry>,
    expected_peer: Option<&NodeId>,
) -> Result<WsPeerConnection<tokio_rustls::client::TlsStream<S>>>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let (tls_stream, peer) =
        connect_mtls_tls(stream, identity, registry, expected_peer, ALPN_PEER_WS).await?;
    let (ws, _resp) = client_async("wss://localhost/ws", tls_stream).await?;
    Ok(WsPeerConnection { ws, peer })
}

/// Production TCP convenience wrapper accepting an incoming mTLS WebSocket peer on `listener`.
pub async fn accept_mtls_ws_tcp(
    listener: &TcpListener,
    identity: &DeviceIdentity,
    registry: Arc<PairedPeersRegistry>,
) -> Result<(
    WsPeerConnection<tokio_rustls::server::TlsStream<TcpStream>>,
    SocketAddr,
)> {
    let (stream, addr) = listener.accept().await?;
    let conn = accept_mtls_ws(stream, identity, registry).await?;
    Ok((conn, addr))
}

/// Production TCP convenience wrapper dialing `endpoint` (`host:port`) over mTLS WebSocket.
pub async fn connect_mtls_ws_tcp(
    endpoint: &str,
    identity: &DeviceIdentity,
    registry: Arc<PairedPeersRegistry>,
    expected_peer: Option<&NodeId>,
) -> Result<WsPeerConnection<tokio_rustls::client::TlsStream<TcpStream>>> {
    let stream = TcpStream::connect(endpoint).await?;
    connect_mtls_ws(stream, identity, registry, expected_peer).await
}

/// Which protocol a client asked for on the single-port federation listener.
#[cfg(feature = "server")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FederationProtocol {
    Pairing,
    PeerFramed,
    PeerWs,
}

#[cfg(feature = "server")]
impl FederationProtocol {
    /// Selects the protocol from the client's offered ALPN list. A client that offers no known
    /// ALPN id gets the framed mTLS peer protocol (the pre-ALPN behavior of the peer listener).
    fn from_client_alpn<'a>(offered: Option<impl Iterator<Item = &'a [u8]>>) -> Self {
        let Some(offered) = offered else {
            return Self::PeerFramed;
        };
        let mut fallback = Self::PeerFramed;
        for proto in offered {
            if proto == ALPN_PAIRING {
                return Self::Pairing;
            }
            if proto == ALPN_PEER_WS {
                return Self::PeerWs;
            }
            if proto == ALPN_PEER_FRAMED {
                fallback = Self::PeerFramed;
            }
        }
        fallback
    }
}

/// A connection accepted by [`accept_federation_stream`], already authenticated for its protocol.
#[cfg(feature = "server")]
pub enum FederationIncoming<S> {
    /// A device completed the 1-time pairing ceremony; it is now persisted in `paired_peers` and
    /// cached in the registry, and the connection is closed.
    Paired(PairedPeerRecord),
    /// A pinned peer opened a framed JSON-RPC mTLS connection.
    Peer(Box<PeerConnection<tokio_rustls::server::TlsStream<S>>>),
    /// A pinned peer or admin client (e.g. mobile) opened an mTLS WebSocket JSON-RPC connection.
    WebSocket(Box<WsPeerConnection<tokio_rustls::server::TlsStream<S>>>),
}

#[cfg(feature = "server")]
impl<S> std::fmt::Debug for FederationIncoming<S> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Paired(rec) => f.debug_tuple("Paired").field(&rec.peer_id).finish(),
            Self::Peer(conn) => f.debug_tuple("Peer").field(&conn.peer.peer_id).finish(),
            Self::WebSocket(conn) => f
                .debug_tuple("WebSocket")
                .field(&conn.peer.peer_id)
                .finish(),
        }
    }
}

/// Accepts one connection on the single-port federation listener and routes it by TLS ALPN:
///
/// - `bs-pair/1` ([`ALPN_PAIRING`]): server-cert-only TLS running the 1-time pairing ceremony. It
///   succeeds only with a valid, unexpired, unconsumed ticket from `ticket_store`.
/// - `bs-ws/1` ([`ALPN_PEER_WS`]): mTLS WebSocket JSON-RPC, for peers pinned as
///   [`PeerRole::AdminClient`] only (mobile and desktop admin clients).
/// - `bs-peer/1` ([`ALPN_PEER_FRAMED`]) or no ALPN: framed JSON-RPC over mTLS, for peers pinned as
///   [`PeerRole::PeerNode`] only.
///
/// Both RPC protocols require a client certificate pinned in `registry`; unpaired clients fail at
/// the TLS handshake, and a pinned peer that asks for the other role's protocol is rejected. A successful pairing is persisted to `peers` and added to `registry`, so the
/// device can reconnect over mTLS straight away.
#[cfg(feature = "server")]
pub async fn accept_federation_stream<S>(
    stream: S,
    identity: &DeviceIdentity,
    registry: &Arc<PairedPeersRegistry>,
    ticket_store: &crate::pairing::PairingTicketStore,
    peers: &PairedPeersStore,
    remote_endpoint: Option<String>,
) -> Result<FederationIncoming<S>>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    ensure_rustls_crypto_provider();

    let start =
        tokio_rustls::LazyConfigAcceptor::new(rustls::server::Acceptor::default(), stream).await?;
    let protocol = FederationProtocol::from_client_alpn(start.client_hello().alpn());

    match protocol {
        FederationProtocol::Pairing => {
            let config = crate::pairing::pairing_server_config(identity, Some(ALPN_PAIRING))?;
            let mut tls_stream = start.into_stream(Arc::new(config)).await?;
            let record = crate::pairing::complete_server_pairing_over_tls(
                &mut tls_stream,
                identity,
                ticket_store,
                peers,
                remote_endpoint,
                chrono::Utc::now().timestamp_millis(),
            )
            .await?;
            registry.insert_in_memory(record.clone());
            Ok(FederationIncoming::Paired(record))
        }
        FederationProtocol::PeerFramed | FederationProtocol::PeerWs => {
            let alpn = if protocol == FederationProtocol::PeerWs {
                ALPN_PEER_WS
            } else {
                ALPN_PEER_FRAMED
            };
            let config = mtls_server_config(identity, registry, Some(alpn))?;
            let tls_stream = start.into_stream(Arc::new(config)).await?;
            let peer = pinned_client_peer(&tls_stream, registry)?;
            // Each role has one protocol: peer nodes use framed RPC, admin clients the WebSocket.
            let expected_role = if protocol == FederationProtocol::PeerWs {
                PeerRole::AdminClient
            } else {
                PeerRole::PeerNode
            };
            if peer.role != expected_role {
                return Err(FederationError::UnauthorizedRpc {
                    peer_id: peer.peer_id.to_string(),
                    role: peer.role.as_str().to_owned(),
                    method: format!("ALPN {}", String::from_utf8_lossy(alpn)),
                });
            }
            if protocol == FederationProtocol::PeerWs {
                let ws = accept_async(tls_stream).await?;
                Ok(FederationIncoming::WebSocket(Box::new(WsPeerConnection {
                    ws,
                    peer,
                })))
            } else {
                Ok(FederationIncoming::Peer(Box::new(PeerConnection {
                    stream: tls_stream,
                    peer,
                })))
            }
        }
    }
}

#[derive(Debug)]
struct PinnedClientCertVerifier {
    registry: Arc<PairedPeersRegistry>,
    supported: rustls::crypto::WebPkiSupportedAlgorithms,
}

impl PinnedClientCertVerifier {
    fn new(registry: Arc<PairedPeersRegistry>) -> Self {
        Self {
            registry,
            supported: rustls::crypto::ring::default_provider().signature_verification_algorithms,
        }
    }
}

impl ClientCertVerifier for PinnedClientCertVerifier {
    fn offer_client_auth(&self) -> bool {
        true
    }

    fn client_auth_mandatory(&self) -> bool {
        true
    }

    fn root_hint_subjects(&self) -> &[DistinguishedName] {
        &[]
    }

    fn verify_client_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _now: UnixTime,
    ) -> std::result::Result<ClientCertVerified, rustls::Error> {
        let fp = cert_fingerprint_sha256(end_entity.as_ref());
        if self.registry.lookup_by_cert_sha256(&fp).is_some() {
            Ok(ClientCertVerified::assertion())
        } else {
            Err(rustls::Error::InvalidCertificate(
                rustls::CertificateError::UnknownIssuer,
            ))
        }
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(message, cert, dss, &self.supported)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(message, cert, dss, &self.supported)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.supported.supported_schemes()
    }
}

#[derive(Debug)]
struct PinnedServerCertVerifier {
    registry: Arc<PairedPeersRegistry>,
    expected_peer: Option<NodeId>,
    supported: rustls::crypto::WebPkiSupportedAlgorithms,
}

impl PinnedServerCertVerifier {
    fn new(registry: Arc<PairedPeersRegistry>, expected_peer: Option<NodeId>) -> Self {
        Self {
            registry,
            expected_peer,
            supported: rustls::crypto::ring::default_provider().signature_verification_algorithms,
        }
    }
}

impl ServerCertVerifier for PinnedServerCertVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> std::result::Result<ServerCertVerified, rustls::Error> {
        let fp = cert_fingerprint_sha256(end_entity.as_ref());
        let Some(record) = self.registry.lookup_by_cert_sha256(&fp) else {
            return Err(rustls::Error::InvalidCertificate(
                rustls::CertificateError::UnknownIssuer,
            ));
        };
        if let Some(ref expected) = self.expected_peer {
            if &record.peer_id != expected {
                return Err(rustls::Error::InvalidCertificate(
                    rustls::CertificateError::NotValidForName,
                ));
            }
        }
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(message, cert, dss, &self.supported)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(message, cert, dss, &self.supported)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.supported.supported_schemes()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::Result;

    #[tokio::test]
    async fn mtls_ws_round_trip_and_split_in_client_mode() -> Result<()> {
        let node_id = NodeId::new("node_srv");
        let client_id = NodeId::new("client_mob");
        let srv_id = DeviceIdentity::generate(node_id.clone(), PeerRole::PeerNode)?;
        let cli_id = DeviceIdentity::generate(client_id.clone(), PeerRole::AdminClient)?;
        let now_ms = 1_764_470_000_000;

        let reg_srv = Arc::new(PairedPeersRegistry::from_records([PairedPeerRecord {
            peer_id: client_id.clone(),
            role: PeerRole::AdminClient,
            ed25519_pubkey_hex: cli_id.ed25519_pubkey_hex(),
            cert_sha256_hex: cli_id.cert_sha256_hex().to_owned(),
            last_endpoint: None,
            paired_at_ms: now_ms,
        }]));
        let reg_cli = Arc::new(PairedPeersRegistry::from_records([PairedPeerRecord {
            peer_id: node_id.clone(),
            role: PeerRole::PeerNode,
            ed25519_pubkey_hex: srv_id.ed25519_pubkey_hex(),
            cert_sha256_hex: srv_id.cert_sha256_hex().to_owned(),
            last_endpoint: None,
            paired_at_ms: now_ms,
        }]));

        let (s_ws, c_ws) = tokio::io::duplex(65536);
        let (srv_res, cli_res) = tokio::join!(
            accept_mtls_ws(s_ws, &srv_id, Arc::clone(&reg_srv)),
            connect_mtls_ws(c_ws, &cli_id, Arc::clone(&reg_cli), Some(&node_id))
        );
        let mut srv_ws = srv_res?;
        let mut cli_ws = cli_res?;

        let (h_cli, h_srv) = tokio::join!(
            cli_ws.negotiate_hello(&client_id, PeerRole::AdminClient),
            srv_ws.negotiate_hello(&node_id, PeerRole::PeerNode)
        );
        assert_eq!(h_cli?.wire_version, FEDERATION_WIRE_VERSION);
        assert_eq!(h_srv?.wire_version, FEDERATION_WIRE_VERSION);

        let (mut cli_tx, mut cli_rx, cli_peer) = cli_ws.into_split();
        assert_eq!(cli_peer.peer_id, node_id);

        cli_tx.send(&PeerRpcMessage::NodeStatusReq).await?;
        let req = srv_ws.recv().await?.expect("received NodeStatusReq");
        assert!(matches!(req, PeerRpcMessage::NodeStatusReq));

        srv_ws
            .send(&PeerRpcMessage::NodeStatusResp(RemoteNodeStatus {
                node_id: node_id.clone(),
                vault_state: VaultLockState::Locked,
                active_session_count: 1,
                paused: false,
                pending_approval_count: 2,
            }))
            .await?;

        let resp = cli_rx.recv().await?.expect("received NodeStatusResp");
        match resp {
            PeerRpcMessage::NodeStatusResp(status) => {
                assert_eq!(status.node_id, node_id);
                assert_eq!(status.vault_state, VaultLockState::Locked);
                assert_eq!(status.pending_approval_count, 2);
            }
            other => panic!("unexpected rpc frame: {other:?}"),
        }

        cli_tx.close().await?;
        let _ = srv_ws.recv().await?;
        Ok(())
    }

    #[cfg(feature = "server")]
    #[tokio::test]
    async fn single_port_listener_routes_pairing_framed_and_ws_by_alpn() -> Result<()> {
        use crate::pairing::{client_complete_pairing_at, PairedPeersStore, PairingTicketStore};
        use bs_storage::StorageDb;
        use tempfile::TempDir;

        let dir_a = TempDir::new()?;
        let dir_b = TempDir::new()?;
        let store_a =
            PairedPeersStore::new(StorageDb::open_and_migrate(dir_a.path().join("a.db")).await?);
        let store_b =
            PairedPeersStore::new(StorageDb::open_and_migrate(dir_b.path().join("b.db")).await?);
        let node_a = NodeId::new("node_a");
        let node_b = NodeId::new("node_b");
        let id_a = DeviceIdentity::generate(node_a.clone(), PeerRole::PeerNode)?;
        let id_b = DeviceIdentity::generate(node_b.clone(), PeerRole::PeerNode)?;
        let reg_a = Arc::new(PairedPeersRegistry::load_from_store(store_a.clone()).await?);
        let reg_b = Arc::new(PairedPeersRegistry::load_from_store(store_b.clone()).await?);
        let tickets = PairingTicketStore::new();
        let now_ms = chrono::Utc::now().timestamp_millis();
        let ticket = tickets.issue("127.0.0.1", 9443, PeerRole::PeerNode, &id_b, now_ms);

        // Unpaired framed client is rejected on the shared port.
        let (s0, c0) = tokio::io::duplex(65536);
        let (srv0, cli0) = tokio::join!(
            accept_federation_stream(s0, &id_b, &reg_b, &tickets, &store_b, None),
            connect_mtls(c0, &id_a, Arc::clone(&reg_a), Some(&node_b))
        );
        assert!(srv0.is_err());
        assert!(cli0.is_err());

        // `bs-pair/1` runs the pairing ceremony and caches the new peer without a refresh.
        let (s1, c1) = tokio::io::duplex(65536);
        let (srv1, cli1) = tokio::join!(
            accept_federation_stream(
                s1,
                &id_b,
                &reg_b,
                &tickets,
                &store_b,
                Some("127.0.0.1:40001".to_owned())
            ),
            client_complete_pairing_at(c1, &id_a, &ticket, &store_a, None, now_ms)
        );
        cli1?;
        match srv1? {
            FederationIncoming::Paired(rec) => assert_eq!(rec.peer_id, node_a),
            other => anyhow::bail!("expected Paired, got {other:?}"),
        }
        assert!(reg_b.lookup_by_peer_id(&node_a).is_some());
        reg_a.refresh().await?;

        // The consumed ticket cannot be replayed.
        let (s2, c2) = tokio::io::duplex(65536);
        let (srv2, _cli2) = tokio::join!(
            accept_federation_stream(s2, &id_b, &reg_b, &tickets, &store_b, None),
            client_complete_pairing_at(c2, &id_a, &ticket, &store_a, None, now_ms)
        );
        assert!(srv2.is_err());

        // `bs-peer/1` gets framed JSON-RPC.
        let (s3, c3) = tokio::io::duplex(65536);
        let (srv3, cli3) = tokio::join!(
            accept_federation_stream(s3, &id_b, &reg_b, &tickets, &store_b, None),
            connect_mtls(c3, &id_a, Arc::clone(&reg_a), Some(&node_b))
        );
        let FederationIncoming::Peer(mut srv_conn) = srv3? else {
            anyhow::bail!("expected framed Peer connection");
        };
        let mut cli_conn = cli3?;
        let (h1, h2) = tokio::join!(
            cli_conn.negotiate_hello(&node_a, PeerRole::PeerNode),
            srv_conn.negotiate_hello(&node_b, PeerRole::PeerNode)
        );
        assert_eq!(h1?.wire_version, FEDERATION_WIRE_VERSION);
        assert_eq!(h2?.node_id, node_a);

        // A peer node may not use the admin WebSocket protocol.
        let (s4, c4) = tokio::io::duplex(65536);
        let (srv4, _cli4) = tokio::join!(
            accept_federation_stream(s4, &id_b, &reg_b, &tickets, &store_b, None),
            connect_mtls_ws(c4, &id_a, Arc::clone(&reg_a), Some(&node_b))
        );
        assert!(matches!(srv4, Err(FederationError::UnauthorizedRpc { .. })));

        // An admin client pairs, gets the mTLS WebSocket, and may not use framed peer RPC.
        let node_c = NodeId::new("client_c");
        let id_c = DeviceIdentity::generate(node_c.clone(), PeerRole::AdminClient)?;
        let dir_c = TempDir::new()?;
        let store_c =
            PairedPeersStore::new(StorageDb::open_and_migrate(dir_c.path().join("c.db")).await?);
        let reg_c = Arc::new(PairedPeersRegistry::load_from_store(store_c.clone()).await?);
        let admin_ticket = tickets.issue("127.0.0.1", 9443, PeerRole::AdminClient, &id_b, now_ms);
        let (s5, c5) = tokio::io::duplex(65536);
        let (srv5, cli5) = tokio::join!(
            accept_federation_stream(s5, &id_b, &reg_b, &tickets, &store_b, None),
            client_complete_pairing_at(c5, &id_c, &admin_ticket, &store_c, None, now_ms)
        );
        cli5?;
        assert!(matches!(srv5?, FederationIncoming::Paired(_)));
        reg_c.refresh().await?;

        let (s6, c6) = tokio::io::duplex(65536);
        let (srv6, cli6) = tokio::join!(
            accept_federation_stream(s6, &id_b, &reg_b, &tickets, &store_b, None),
            connect_mtls_ws(c6, &id_c, Arc::clone(&reg_c), Some(&node_b))
        );
        let FederationIncoming::WebSocket(mut srv_ws) = srv6? else {
            anyhow::bail!("expected WebSocket connection");
        };
        let mut cli_ws = cli6?;
        let (h3, h4) = tokio::join!(
            cli_ws.negotiate_hello(&node_c, PeerRole::AdminClient),
            srv_ws.negotiate_hello(&node_b, PeerRole::PeerNode)
        );
        assert_eq!(h3?.node_id, node_b);
        assert_eq!(h4?.node_id, node_c);

        let (s7, c7) = tokio::io::duplex(65536);
        let (srv7, _cli7) = tokio::join!(
            accept_federation_stream(s7, &id_b, &reg_b, &tickets, &store_b, None),
            connect_mtls(c7, &id_c, Arc::clone(&reg_c), Some(&node_b))
        );
        assert!(matches!(srv7, Err(FederationError::UnauthorizedRpc { .. })));
        Ok(())
    }

    #[tokio::test]
    async fn hello_must_carry_the_pinned_role() -> Result<()> {
        let node_id = NodeId::new("node_srv");
        let worker_id = NodeId::new("node_worker");
        let srv_id = DeviceIdentity::generate(node_id.clone(), PeerRole::PeerNode)?;
        let worker = DeviceIdentity::generate(worker_id.clone(), PeerRole::PeerNode)?;
        let now_ms = 1_764_470_000_000;
        let record = |id: &DeviceIdentity, role| PairedPeerRecord {
            peer_id: id.peer_id().clone(),
            role,
            ed25519_pubkey_hex: id.ed25519_pubkey_hex(),
            cert_sha256_hex: id.cert_sha256_hex().to_owned(),
            last_endpoint: None,
            paired_at_ms: now_ms,
        };
        let reg_srv = Arc::new(PairedPeersRegistry::from_records([record(
            &worker,
            PeerRole::PeerNode,
        )]));
        let reg_cli = Arc::new(PairedPeersRegistry::from_records([record(
            &srv_id,
            PeerRole::PeerNode,
        )]));

        let (s, c) = tokio::io::duplex(65536);
        let (srv, cli) = tokio::join!(
            accept_mtls(s, &srv_id, Arc::clone(&reg_srv)),
            connect_mtls(c, &worker, Arc::clone(&reg_cli), Some(&node_id))
        );
        let (mut srv, mut cli) = (srv?, cli?);
        // The worker claims to be an admin client in its Hello.
        let (_h_cli, h_srv) = tokio::join!(
            cli.negotiate_hello(&worker_id, PeerRole::AdminClient),
            srv.negotiate_hello(&node_id, PeerRole::PeerNode)
        );
        assert!(matches!(h_srv, Err(FederationError::IdentityMismatch(_))));
        Ok(())
    }

    #[test]
    fn rpc_allowlist_keeps_admin_methods_from_peer_nodes() {
        let admin_only = [
            PeerRpcMessage::VaultUnsealReq {
                passphrase: "x".to_owned(),
            },
            PeerRpcMessage::NodeSetPausedReq { paused: true },
            PeerRpcMessage::PendingApprovalsReq,
            PeerRpcMessage::SendChatReq {
                channel_id: "c".to_owned(),
                project_id: None,
                bot_id: None,
                body: "hi".to_owned(),
                mentions: Vec::new(),
            },
            PeerRpcMessage::SessionControlReq {
                session_id: SessionId::new_ulid(),
                action: RemoteSessionControlAction::Cancel,
            },
            PeerRpcMessage::CatalogLaunchReq {
                catalog_id: "workflows".to_owned(),
                item_id: "x".to_owned(),
                project_id: None,
                bot_id: None,
                params: serde_json::Value::Null,
            },
        ];
        for msg in &admin_only {
            assert!(!msg.is_allowed_for(PeerRole::PeerNode), "{msg:?}");
            assert!(msg.is_allowed_for(PeerRole::AdminClient), "{msg:?}");
        }
        let shared = [
            PeerRpcMessage::NodeStatusReq,
            PeerRpcMessage::WorldSubscribe { since_ms: None },
            PeerRpcMessage::SyncGroupMessagesReq {
                channel_id: "c".to_owned(),
                project_id: None,
                since_hlc: None,
                limit: None,
                frontier: None,
            },
        ];
        for msg in &shared {
            assert!(msg.is_allowed_for(PeerRole::PeerNode), "{msg:?}");
        }

        let worker = PairedPeerRecord {
            peer_id: NodeId::new("node_worker"),
            role: PeerRole::PeerNode,
            ed25519_pubkey_hex: String::new(),
            cert_sha256_hex: String::new(),
            last_endpoint: None,
            paired_at_ms: 0,
        };
        let err = authorize_peer_rpc(&worker, &admin_only[0]).expect_err("must deny");
        assert!(err.to_string().contains("vault_unseal_req"), "{err}");
    }

    #[cfg(feature = "server")]
    #[tokio::test]
    async fn unpaired_fails_pairing_succeeds_mtls_negotiates_v1_and_rogue_cert_rejected(
    ) -> Result<()> {
        use crate::pairing::{
            client_complete_pairing_at, server_accept_pairing_at, PairedPeersStore,
            PairingTicketStore,
        };
        use bs_storage::StorageDb;
        use tempfile::TempDir;

        let dir_a = TempDir::new()?;
        let dir_b = TempDir::new()?;
        let db_a = StorageDb::open_and_migrate(dir_a.path().join("a.db")).await?;
        let db_b = StorageDb::open_and_migrate(dir_b.path().join("b.db")).await?;

        let node_a_id = NodeId::new("node_a");
        let node_b_id = NodeId::new("node_b");
        let rogue_id = NodeId::new("node_rogue");

        let id_a = DeviceIdentity::generate(node_a_id.clone(), PeerRole::PeerNode)?;
        let id_b = DeviceIdentity::generate(node_b_id.clone(), PeerRole::PeerNode)?;
        let id_rogue = DeviceIdentity::generate(rogue_id.clone(), PeerRole::PeerNode)?;

        let store_a = PairedPeersStore::new(db_a);
        let store_b = PairedPeersStore::new(db_b);
        let reg_a = Arc::new(PairedPeersRegistry::load_from_store(store_a.clone()).await?);
        let reg_b = Arc::new(PairedPeersRegistry::load_from_store(store_b.clone()).await?);

        // 1. Before pairing, mTLS connection between Node A and Node B MUST fail at TLS handshake.
        let (s_unpaired, c_unpaired) = tokio::io::duplex(65536);
        let (srv_unpaired, cli_unpaired) = tokio::join!(
            accept_mtls(s_unpaired, &id_b, Arc::clone(&reg_b)),
            connect_mtls(c_unpaired, &id_a, Arc::clone(&reg_a), Some(&node_b_id))
        );
        assert!(srv_unpaired.is_err());
        assert!(cli_unpaired.is_err());

        // 2. Run bspair:// pairing ceremony over TLS (RFC 9266 exporter HMAC proof).
        let now_ms = 1_764_470_000_000;
        let ticket_store = PairingTicketStore::new();
        let ticket = ticket_store.issue("127.0.0.1", 9443, PeerRole::PeerNode, &id_b, now_ms);

        let (s_pair, c_pair) = tokio::io::duplex(65536);
        let (srv_pair, cli_pair) = tokio::join!(
            server_accept_pairing_at(
                s_pair,
                &id_b,
                &ticket_store,
                &store_b,
                Some("127.0.0.1:40001".to_owned()),
                now_ms
            ),
            client_complete_pairing_at(
                c_pair,
                &id_a,
                &ticket,
                &store_a,
                Some("127.0.0.1:9443".to_owned()),
                now_ms
            )
        );
        srv_pair?;
        cli_pair?;

        // Refresh registries from SQLite paired_peers.
        reg_a.refresh().await?;
        reg_b.refresh().await?;

        // 3. Mutual mTLS connection now succeeds & negotiates wire_version = 1.
        let (s_ok, c_ok) = tokio::io::duplex(65536);
        let (srv_ok, cli_ok) = tokio::join!(
            accept_mtls(s_ok, &id_b, Arc::clone(&reg_b)),
            connect_mtls(c_ok, &id_a, Arc::clone(&reg_a), Some(&node_b_id))
        );
        let mut conn_b = srv_ok?;
        let mut conn_a = cli_ok?;
        assert_eq!(conn_a.peer().peer_id, node_b_id);
        assert_eq!(conn_b.peer().peer_id, node_a_id);

        let (hello_from_b, hello_from_a) = tokio::join!(
            conn_a.negotiate_hello(&node_a_id, PeerRole::PeerNode),
            conn_b.negotiate_hello(&node_b_id, PeerRole::PeerNode)
        );
        assert_eq!(hello_from_b?.wire_version, FEDERATION_WIRE_VERSION);
        assert_eq!(hello_from_a?.wire_version, FEDERATION_WIRE_VERSION);

        // 4. A rogue 3rd DeviceIdentity connecting to Node B is rejected at TLS handshake.
        let db_rogue = StorageDb::open_in_memory().await?;
        let store_rogue = PairedPeersStore::new(db_rogue);
        // Even if rogue trusts Node B's cert, Node B must reject rogue at TLS handshake!
        store_rogue
            .upsert_peer(&PairedPeerRecord {
                peer_id: node_b_id.clone(),
                role: PeerRole::PeerNode,
                ed25519_pubkey_hex: id_b.ed25519_pubkey_hex(),
                cert_sha256_hex: id_b.cert_sha256_hex().to_owned(),
                last_endpoint: None,
                paired_at_ms: now_ms,
            })
            .await?;
        let reg_rogue = Arc::new(PairedPeersRegistry::load_from_store(store_rogue).await?);

        let (s_rogue, c_rogue) = tokio::io::duplex(65536);
        let (srv_rogue, cli_rogue) = tokio::join!(
            accept_mtls(s_rogue, &id_b, Arc::clone(&reg_b)),
            connect_mtls(c_rogue, &id_rogue, reg_rogue, Some(&node_b_id))
        );
        assert!(srv_rogue.is_err());
        // Note: In TLS 1.3, client finishes its handshake before server reads client Finished + sends alert,
        // so server rejects during accept OR on first read/write; verify server rejected AND any read fails!
        if let Ok(mut conn_r) = cli_rogue {
            let _ = conn_r
                .send(&PeerRpcMessage::Hello {
                    wire_version: 1,
                    node_id: rogue_id,
                    role: PeerRole::PeerNode,
                })
                .await;
            assert!(conn_r.recv().await.is_err() || matches!(conn_r.recv().await, Ok(None)));
        }
        Ok(())
    }
}
