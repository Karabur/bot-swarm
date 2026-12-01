//! Node-to-node federation: Ed25519/X.509 device identity, `bspair://` TLS-exporter pairing,
//! LAN mDNS & Tailscale LocalAPI discovery, mTLS RPC transport, leaderless HLC causal log sync,
//! remote Semantic World Graph aggregation, and Ed25519-signed remote approvals (`T8.4`–`T8.6`).

pub mod causal_sync;
pub mod discovery;
pub mod error;
pub mod identity;
pub mod pairing;
pub mod remote_world;
pub mod signed_approvals;
pub mod transport;

pub use causal_sync::{
    BotMentionWakeup, CausalSyncEngine, ContextSnippetHandoff, SyncIngestResult, WireGroupMessage,
};
pub use discovery::{
    parse_tailscale_status_json, DiscoveryBoxFuture, InMemoryLanDiscoveryBackend,
    LanDiscoveryBackend, MdnsServiceAnnouncement, MockTailscaleTransport,
    TailscaleLocalApiTransport, TailscalePeer, TailscalePeerDiscovery,
    UnixSocketTailscaleTransport, DEFAULT_TAILSCALE_SOCKET_PATH, FEDERATION_WIRE_VERSION,
    MDNS_SERVICE_TYPE,
};
pub use error::{FederationError, Result};
pub use identity::{
    cert_fingerprint_sha256, ensure_rustls_crypto_provider, parse_ed25519_pubkey_hex,
    verify_ed25519_signature_hex, DeviceIdentity, PeerRole,
};
pub use pairing::{
    client_complete_pairing, client_complete_pairing_at, client_connect_pairing_tcp,
    server_accept_pairing, server_accept_pairing_at, server_accept_pairing_tcp, PairedPeerRecord,
    PairedPeersStore, PairingTicket, PairingTicketStore, PAIRING_EXPORTER_LABEL, PAIRING_TTL_MS,
};
pub use remote_world::FederatedWorldAggregator;
pub use signed_approvals::{
    canonical_approval_signing_bytes, compute_canonical_payload_sha256,
    compute_change_request_payload_sha256, SignedApprovalEnvelope, SignedApprovalVerifier,
    MAX_APPROVAL_SKEW_MS,
};
pub use transport::{
    accept_mtls, accept_mtls_tcp, connect_mtls, connect_mtls_tcp, PairedPeersRegistry,
    PeerConnection, PeerHello, PeerRpcMessage, MAX_RPC_FRAME_BYTES,
};
