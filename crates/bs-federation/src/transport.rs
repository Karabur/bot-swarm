//! Mutually authenticated `rustls` transport (framed TCP and mTLS WebSocket) pinned
//! strictly against `paired_peers`, with bidirectional JSON-RPC [`PeerRpcMessage`] (`T8.4`, `T9.1`, `SEC-S4`).

use crate::causal_sync::{ContextSnippetHandoff, WireGroupMessage};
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
        #[serde(default)]
        since_hlc: Option<HlcTimestamp>,
        #[serde(default)]
        limit: Option<usize>,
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
    /// confirming the peer's `Hello.node_id` matches its mTLS-pinned certificate identity.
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
        verify_hello_msg(msg, &self.peer.peer_id)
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
        self.ws.send(WsMessage::Text(payload)).await?;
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
    /// and matching `peer_id`.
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
        verify_hello_msg(msg, &self.peer.peer_id)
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
        self.sink.send(WsMessage::Text(payload)).await?;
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

fn verify_hello_msg(msg: Option<PeerRpcMessage>, expected_peer_id: &NodeId) -> Result<PeerHello> {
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
    ensure_rustls_crypto_provider();

    let verifier = Arc::new(PinnedClientCertVerifier::new(Arc::clone(&registry)));
    let cert_chain = vec![CertificateDer::from(identity.cert_der().to_vec())];
    let key_der = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(identity.private_key_pkcs8_der()?));

    let server_config = rustls::ServerConfig::builder()
        .with_client_cert_verifier(verifier)
        .with_single_cert(cert_chain, key_der)?;
    let acceptor = TlsAcceptor::from(Arc::new(server_config));
    let tls_stream = acceptor.accept(stream).await?;

    let peer_certs = tls_stream
        .get_ref()
        .1
        .peer_certificates()
        .ok_or_else(|| FederationError::UnknownPeer("missing client certificate".to_owned()))?;
    let leaf = peer_certs
        .first()
        .ok_or_else(|| FederationError::UnknownPeer("empty client certificate chain".to_owned()))?;
    let fp = cert_fingerprint_sha256(leaf.as_ref());
    let peer = registry
        .lookup_by_cert_sha256(&fp)
        .ok_or_else(|| FederationError::UnknownPeer(fp))?;

    Ok((tls_stream, peer))
}

async fn connect_mtls_tls<S>(
    stream: S,
    identity: &DeviceIdentity,
    registry: Arc<PairedPeersRegistry>,
    expected_peer: Option<&NodeId>,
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

    let client_config = rustls::ClientConfig::builder()
        .dangerous()
        .with_custom_certificate_verifier(verifier)
        .with_client_auth_cert(cert_chain, key_der)?;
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
    let (tls_stream, peer) = connect_mtls_tls(stream, identity, registry, expected_peer).await?;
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
    let (tls_stream, peer) = connect_mtls_tls(stream, identity, registry, expected_peer).await?;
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
        let ticket = ticket_store.issue("127.0.0.1", 9443, &id_b, now_ms);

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
