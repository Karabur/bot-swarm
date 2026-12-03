//! Node-to-node federation: Ed25519/X.509 device identity, `bspair://` TLS-exporter pairing,
//! LAN mDNS & Tailscale LocalAPI discovery, mTLS RPC & WebSocket transport, leaderless HLC causal
//! log sync, remote Semantic World Graph aggregation, and Ed25519-signed remote approvals (`T8.4`–`T8.6`, `T9.1`).

pub mod causal_sync;
pub mod discovery;
pub mod error;
#[cfg(feature = "server")]
pub mod gossip;
pub mod identity;
#[cfg(feature = "mdns")]
pub mod mdns;
pub mod pairing;
pub mod qr;
pub mod remote_world;
pub mod signed_approvals;
pub mod transport;

pub use causal_sync::{
    group_message_signing_bytes, sign_group_message, verify_group_message, ContextSnippetHandoff,
    OriginFrontier, WireGroupMessage, GROUP_MESSAGE_SIG_DOMAIN,
};
#[cfg(feature = "server")]
pub use causal_sync::{BotMentionWakeup, CausalSyncEngine, ParticipantSource, SyncIngestResult};
pub use discovery::{
    parse_tailscale_status_json, DiscoveryBoxFuture, InMemoryLanDiscoveryBackend,
    LanDiscoveryBackend, MdnsServiceAnnouncement, MockTailscaleTransport,
    TailscaleLocalApiTransport, TailscalePeer, TailscalePeerDiscovery,
    UnixSocketTailscaleTransport, DEFAULT_TAILSCALE_SOCKET_PATH, FEDERATION_WIRE_VERSION,
    MDNS_SERVICE_TYPE,
};
pub use error::{FederationError, Result};
#[cfg(feature = "server")]
pub use gossip::{
    select_dial_candidates, DialCandidate, EndpointSource, FederationGossip, GossipChannel,
    GossipChannelSource, GossipConfig, GossipRoundReport, PeerPullOutcome,
};
pub use identity::{
    cert_fingerprint_sha256, ensure_rustls_crypto_provider, parse_ed25519_pubkey_hex,
    verify_ed25519_signature_hex, DeviceIdentity, PeerRole,
};
#[cfg(feature = "server")]
pub use pairing::{
    client_complete_pairing, client_complete_pairing_at, client_connect_pairing_tcp,
    server_accept_pairing, server_accept_pairing_at, server_accept_pairing_tcp, PairedPeersStore,
    PairingTicketStore,
};
pub use pairing::{
    client_complete_pairing_raw, client_complete_pairing_raw_at, client_connect_pairing_raw_tcp,
    PairedPeerRecord, PairingTicket, PAIRING_EXPORTER_LABEL, PAIRING_TTL_MS,
};
pub use qr::render_terminal_qr;
pub use remote_world::FederatedWorldAggregator;
pub use signed_approvals::{
    canonical_approval_signing_bytes, compute_canonical_payload_sha256, SignedApprovalEnvelope,
    MAX_APPROVAL_SKEW_MS,
};
#[cfg(feature = "server")]
pub use signed_approvals::{compute_change_request_payload_sha256, SignedApprovalVerifier};
#[cfg(feature = "server")]
pub use transport::{accept_federation_stream, FederationIncoming};
pub use transport::{
    accept_mtls, accept_mtls_tcp, accept_mtls_ws, accept_mtls_ws_tcp, authorize_peer_rpc,
    connect_mtls, connect_mtls_tcp, connect_mtls_ws, connect_mtls_ws_tcp, PairedPeersRegistry,
    PeerConnection, PeerHello, PeerRpcMessage, WsPeerConnection, WsPeerReceiver, WsPeerSender,
    ALPN_PAIRING, ALPN_PEER_FRAMED, ALPN_PEER_WS, MAX_RPC_FRAME_BYTES,
};
