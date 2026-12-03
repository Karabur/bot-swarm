//! Error and result types for `bs-federation`.

use thiserror::Error;

/// Unified error type returned by federation identity, pairing, discovery,
/// mTLS transport, causal log sync, remote world aggregation, and signed approvals.
#[derive(Debug, Error)]
pub enum FederationError {
    /// Underlying storage / SQLite error.
    #[cfg(feature = "server")]
    #[error("storage error: {0}")]
    Storage(#[from] bs_storage::StorageError),

    /// Core orchestrator error (e.g. `ApprovalGate`).
    #[cfg(feature = "server")]
    #[error("core error: {0}")]
    Core(#[from] bs_core::CoreError),

    /// Canonical identifier parsing error.
    #[error("identifier parse error: {0}")]
    IdParse(#[from] bs_proto::IdParseError),

    /// HLC timestamp parse error.
    #[error("hlc parse error: {0}")]
    HlcParse(#[from] bs_proto::HlcParseError),

    /// Remote HLC forward clock drift exceeded tolerance.
    #[error("clock drift error: {0}")]
    ClockDrift(#[from] bs_proto::ClockDriftError),

    /// Filesystem or network IO error.
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),

    /// JSON serialization or deserialization error.
    #[error("json error: {0}")]
    Json(#[from] serde_json::Error),

    /// URL parsing error.
    #[error("url parse error: {0}")]
    Url(#[from] url::ParseError),

    /// Hex decoding error.
    #[error("hex decode error: {0}")]
    Hex(#[from] hex::FromHexError),

    /// Base64 decoding error.
    #[error("base64 decode error: {0}")]
    Base64(#[from] base64::DecodeError),

    /// Ed25519 signature or key error.
    #[error("ed25519 error: {0}")]
    Ed25519(#[from] ed25519_dalek::SignatureError),

    /// PKCS#8 key encoding/decoding error.
    #[error("pkcs8 key error: {0}")]
    Pkcs8(String),

    /// X.509 certificate generation error.
    #[error("certificate generation error: {0}")]
    CertGen(#[from] rcgen::Error),

    /// TLS protocol or verification error.
    #[error("tls error: {0}")]
    Tls(#[from] rustls::Error),

    /// WebSocket transport or framing error.
    #[error("websocket error: {0}")]
    WebSocket(String),

    /// Invalid TLS DNS/server name.
    #[error("invalid tls server name: {0}")]
    InvalidServerName(String),

    /// Pairing ticket is invalid or malformed.
    #[error("invalid pairing ticket: {0}")]
    InvalidPairingTicket(String),

    /// Pairing ticket has expired.
    #[error("pairing ticket expired")]
    PairingTicketExpired,

    /// Pairing ticket was already consumed or not registered.
    #[error("pairing ticket already used or unknown")]
    PairingTicketUnavailable,

    /// Pairing HMAC or certificate fingerprint verification failed.
    #[error("pairing verification failed: {0}")]
    PairingVerificationFailed(String),

    /// Peer is not present in `paired_peers`.
    #[error("unknown or unpaired peer `{0}`")]
    UnknownPeer(String),

    /// Peer presented an unexpected or mismatched identity.
    #[error("peer identity mismatch: {0}")]
    IdentityMismatch(String),

    /// Pairing would replace or shadow an already trusted peer (same id or same certificate).
    #[error("pairing conflict: {0}")]
    PeerConflict(String),

    /// A paired peer called an RPC that its pinned role does not allow.
    #[error("peer `{peer_id}` with role `{role}` may not call `{method}`")]
    UnauthorizedRpc {
        peer_id: String,
        role: String,
        method: String,
    },

    /// Wire protocol version mismatch or malformed RPC frame.
    #[error("protocol error: {0}")]
    Protocol(String),

    /// Remote signed approval failed cryptographic, freshness, role, or replay validation.
    #[error("signed approval rejected: {0}")]
    ApprovalRejected(String),

    /// Signed approval envelope was already consumed (replay detected).
    #[error("signed approval replay detected for ({target_node_id}, {req_id})")]
    ApprovalReplay {
        target_node_id: String,
        req_id: String,
    },

    /// Signer does not possess the required `admin_client` role.
    #[error("signer `{0}` lacks required admin_client role")]
    UnauthorizedSignerRole(String),

    /// Tailscale or LAN discovery backend failure.
    #[error("discovery error: {0}")]
    Discovery(String),
}

impl From<tokio_tungstenite::tungstenite::Error> for FederationError {
    fn from(err: tokio_tungstenite::tungstenite::Error) -> Self {
        Self::WebSocket(err.to_string())
    }
}

/// Convenience result alias for `bs-federation`.
pub type Result<T> = std::result::Result<T, FederationError>;
