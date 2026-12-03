//! 1-time TLS exporter pairing ceremony (`bspair://...`) and `paired_peers` SQLite store (`T8.4`).

use crate::error::{FederationError, Result};
#[cfg(feature = "server")]
use crate::identity::cert_fingerprint_sha256;
use crate::identity::{
    ensure_rustls_crypto_provider, verify_ed25519_signature_hex, DeviceIdentity, PeerRole,
};
use base64::engine::general_purpose::{STANDARD as BASE64_STANDARD, URL_SAFE_NO_PAD};
use base64::Engine;
use bs_proto::NodeId;
#[cfg(feature = "server")]
use bs_storage::StorageDb;
use chrono::Utc;
use hmac::{Hmac, Mac};
use rand::rngs::OsRng;
use rand::{RngCore, TryRngCore};
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
#[cfg(feature = "server")]
use rustls::pki_types::{PrivateKeyDer, PrivatePkcs8KeyDer};
use rustls::{DigitallySignedStruct, SignatureScheme};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
#[cfg(feature = "server")]
use std::net::SocketAddr;
#[cfg(feature = "server")]
use std::str::FromStr;
use std::sync::Arc;
#[cfg(feature = "server")]
use std::sync::Mutex;
use subtle::ConstantTimeEq;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
#[cfg(feature = "server")]
use tokio::net::TcpListener;
use tokio::net::TcpStream;
#[cfg(feature = "server")]
use tokio_rustls::TlsAcceptor;
use tokio_rustls::TlsConnector;
use url::Url;
use zeroize::Zeroizing;

type HmacSha256 = Hmac<Sha256>;

/// Default time-to-live for a 1-time `bspair://` ticket (5 minutes).
pub const PAIRING_TTL_MS: i64 = 5 * 60 * 1_000;

/// RFC 9266 / TLS 1.3 exporter label binding pairing secret possession to the TLS session.
pub const PAIRING_EXPORTER_LABEL: &[u8] = b"EXPORTER-botswarm-pair-v1";

const MAX_PAIRING_FRAME_BYTES: usize = 256 * 1024;

/// Most tickets a [`PairingTicketStore`] holds at once (each pairing attempt checks the HMAC
/// against every held ticket).
pub const MAX_ISSUED_TICKETS: usize = 64;

/// Persisted row in the `paired_peers` SQLite table.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairedPeerRecord {
    pub peer_id: NodeId,
    pub role: PeerRole,
    pub ed25519_pubkey_hex: String,
    pub cert_sha256_hex: String,
    pub last_endpoint: Option<String>,
    pub paired_at_ms: i64,
}

/// Async SQLite repository managing the `paired_peers` table via [`StorageDb`].
#[cfg(feature = "server")]
#[derive(Debug, Clone)]
pub struct PairedPeersStore {
    db: StorageDb,
}

#[cfg(feature = "server")]
impl PairedPeersStore {
    /// Creates a new [`PairedPeersStore`] backed by `db`.
    pub fn new(db: StorageDb) -> Self {
        Self { db }
    }

    /// Ensures the `paired_peers` table and fingerprint index exist.
    ///
    /// The schema is owned by the versioned `bs-storage` migration
    /// `002_federation.sql`; this only applies pending migrations when the handle was
    /// opened without them, so it is cheap and idempotent.
    pub async fn ensure_table(&self) -> Result<()> {
        self.db.ensure_migrated().await?;
        Ok(())
    }

    /// Inserts or updates a paired peer record.
    pub async fn upsert_peer(&self, record: &PairedPeerRecord) -> Result<()> {
        self.ensure_table().await?;
        let peer_id = record.peer_id.as_str().to_owned();
        let role = record.role.as_str().to_owned();
        let pubkey = record.ed25519_pubkey_hex.to_ascii_lowercase();
        let cert_fp = record.cert_sha256_hex.to_ascii_lowercase();
        let last_endpoint = record.last_endpoint.clone();
        let paired_at_ms = record.paired_at_ms;

        self.db
            .write(move |conn| {
                conn.execute(
                    "INSERT INTO paired_peers (
                        peer_id, role, ed25519_pubkey_hex, cert_sha256_hex, last_endpoint, paired_at_ms
                     ) VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                     ON CONFLICT(peer_id) DO UPDATE SET
                        role = excluded.role,
                        ed25519_pubkey_hex = excluded.ed25519_pubkey_hex,
                        cert_sha256_hex = excluded.cert_sha256_hex,
                        last_endpoint = COALESCE(excluded.last_endpoint, paired_peers.last_endpoint),
                        paired_at_ms = excluded.paired_at_ms",
                    (peer_id, role, pubkey, cert_fp, last_endpoint, paired_at_ms),
                )?;
                Ok(())
            })
            .await?;
        Ok(())
    }

    /// Persists a newly paired peer without ever replacing a different trusted peer.
    ///
    /// Fails with [`FederationError::PeerConflict`] if `record.peer_id` is already paired with a
    /// different key, certificate or role, or if another peer already uses its certificate.
    /// Re-pairing the identical device only refreshes `last_endpoint` and `paired_at_ms`. Check and
    /// insert run in one write transaction, so concurrent pairings cannot race past the check.
    pub async fn insert_new_peer(&self, record: &PairedPeerRecord) -> Result<()> {
        self.ensure_table().await?;
        let peer_id = record.peer_id.as_str().to_owned();
        let role = record.role.as_str().to_owned();
        let pubkey = record.ed25519_pubkey_hex.to_ascii_lowercase();
        let cert_fp = record.cert_sha256_hex.to_ascii_lowercase();
        let last_endpoint = record.last_endpoint.clone();
        let paired_at_ms = record.paired_at_ms;

        let conflict = self
            .db
            .write(move |conn| {
                let tx = conn.transaction()?;
                let existing: Vec<(String, String, String, String)> = {
                    let mut stmt = tx.prepare(
                        "SELECT peer_id, role, ed25519_pubkey_hex, cert_sha256_hex
                         FROM paired_peers
                         WHERE peer_id = ?1 OR cert_sha256_hex = ?2",
                    )?;
                    let rows = stmt.query_map((&peer_id, &cert_fp), |row| {
                        Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
                    })?;
                    rows.collect::<std::result::Result<_, _>>()?
                };
                for (ex_id, ex_role, ex_key, ex_fp) in &existing {
                    if ex_id != &peer_id {
                        return Ok(Some(format!(
                            "certificate {cert_fp} is already pinned for peer `{ex_id}`"
                        )));
                    }
                    if ex_role != &role
                        || !ex_key.eq_ignore_ascii_case(&pubkey)
                        || !ex_fp.eq_ignore_ascii_case(&cert_fp)
                    {
                        return Ok(Some(format!(
                            "peer `{peer_id}` is already paired with a different key or role; \
                             unpair it first"
                        )));
                    }
                }
                if existing.is_empty() {
                    tx.execute(
                        "INSERT INTO paired_peers (
                            peer_id, role, ed25519_pubkey_hex, cert_sha256_hex, last_endpoint, paired_at_ms
                         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                        (&peer_id, &role, &pubkey, &cert_fp, &last_endpoint, paired_at_ms),
                    )?;
                } else {
                    tx.execute(
                        "UPDATE paired_peers
                         SET last_endpoint = COALESCE(?2, last_endpoint), paired_at_ms = ?3
                         WHERE peer_id = ?1",
                        (&peer_id, &last_endpoint, paired_at_ms),
                    )?;
                }
                tx.commit()?;
                Ok(None)
            })
            .await?;
        match conflict {
            Some(reason) => Err(FederationError::PeerConflict(reason)),
            None => Ok(()),
        }
    }

    /// Fetches a paired peer by `peer_id`.
    pub async fn get_peer(&self, peer_id: &NodeId) -> Result<Option<PairedPeerRecord>> {
        self.ensure_table().await?;
        let id = peer_id.as_str().to_owned();
        self.db
            .read(move |conn| {
                let mut stmt = conn.prepare(
                    "SELECT peer_id, role, ed25519_pubkey_hex, cert_sha256_hex, last_endpoint, paired_at_ms
                     FROM paired_peers
                     WHERE peer_id = ?1",
                )?;
                let mut rows = stmt.query_map((id,), |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, String>(3)?,
                        row.get::<_, Option<String>>(4)?,
                        row.get::<_, i64>(5)?,
                    ))
                })?;
                if let Some(row) = rows.next() {
                    let (peer_id_s, role_s, pubkey, cert_fp, last_endpoint, paired_at_ms) = row?;
                    return Ok(Some((
                        peer_id_s,
                        role_s,
                        pubkey,
                        cert_fp,
                        last_endpoint,
                        paired_at_ms,
                    )));
                }
                Ok(None)
            })
            .await?
            .map(row_tuple_to_record)
            .transpose()
    }

    /// Fetches a paired peer by its X.509 certificate SHA-256 fingerprint (lowercase hex).
    pub async fn get_peer_by_cert_sha256(
        &self,
        cert_sha256_hex: &str,
    ) -> Result<Option<PairedPeerRecord>> {
        self.ensure_table().await?;
        let fp = cert_sha256_hex.to_ascii_lowercase();
        self.db
            .read(move |conn| {
                let mut stmt = conn.prepare(
                    "SELECT peer_id, role, ed25519_pubkey_hex, cert_sha256_hex, last_endpoint, paired_at_ms
                     FROM paired_peers
                     WHERE cert_sha256_hex = ?1",
                )?;
                let mut rows = stmt.query_map((fp,), |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, String>(3)?,
                        row.get::<_, Option<String>>(4)?,
                        row.get::<_, i64>(5)?,
                    ))
                })?;
                if let Some(row) = rows.next() {
                    return Ok(Some(row?));
                }
                Ok(None)
            })
            .await?
            .map(row_tuple_to_record)
            .transpose()
    }

    /// Lists all paired peers ordered by `peer_id ASC`.
    pub async fn list_peers(&self) -> Result<Vec<PairedPeerRecord>> {
        self.ensure_table().await?;
        let raw_rows = self
            .db
            .read(|conn| {
                let mut stmt = conn.prepare(
                    "SELECT peer_id, role, ed25519_pubkey_hex, cert_sha256_hex, last_endpoint, paired_at_ms
                     FROM paired_peers
                     ORDER BY peer_id ASC",
                )?;
                let rows = stmt.query_map((), |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, String>(3)?,
                        row.get::<_, Option<String>>(4)?,
                        row.get::<_, i64>(5)?,
                    ))
                })?;
                let mut out = Vec::new();
                for row in rows {
                    out.push(row?);
                }
                Ok(out)
            })
            .await?;

        let mut records = Vec::with_capacity(raw_rows.len());
        for raw in raw_rows {
            records.push(row_tuple_to_record(raw)?);
        }
        Ok(records)
    }

    /// Updates `last_endpoint` for an already paired peer.
    pub async fn update_last_endpoint(&self, peer_id: &NodeId, endpoint: &str) -> Result<()> {
        self.ensure_table().await?;
        let id = peer_id.as_str().to_owned();
        let ep = endpoint.to_owned();
        self.db
            .write(move |conn| {
                conn.execute(
                    "UPDATE paired_peers SET last_endpoint = ?2 WHERE peer_id = ?1",
                    (id, ep),
                )?;
                Ok(())
            })
            .await?;
        Ok(())
    }

    /// Removes a peer from `paired_peers`, returning `true` if a row was deleted.
    pub async fn remove_peer(&self, peer_id: &NodeId) -> Result<bool> {
        self.ensure_table().await?;
        let id = peer_id.as_str().to_owned();
        let deleted = self
            .db
            .write(move |conn| {
                let count = conn.execute("DELETE FROM paired_peers WHERE peer_id = ?1", (id,))?;
                Ok(count > 0)
            })
            .await?;
        Ok(deleted)
    }
}

#[cfg(feature = "server")]
fn row_tuple_to_record(
    raw: (String, String, String, String, Option<String>, i64),
) -> Result<PairedPeerRecord> {
    let (peer_id_s, role_s, ed25519_pubkey_hex, cert_sha256_hex, last_endpoint, paired_at_ms) = raw;
    Ok(PairedPeerRecord {
        peer_id: NodeId::from_str(&peer_id_s)?,
        role: PeerRole::from_str(&role_s)?,
        ed25519_pubkey_hex,
        cert_sha256_hex,
        last_endpoint,
        paired_at_ms,
    })
}

/// Short-lived, single-use pairing ticket
/// (`bspair://<host>:<port>?fp=...&secret=...&exp=...&role=...`).
///
/// `role` is the role the issuing node grants the device that redeems the ticket. The node
/// records that role, never the one the device claims for itself.
#[derive(Clone)]
pub struct PairingTicket {
    pub host: String,
    pub port: u16,
    pub cert_sha256: String,
    pub role: PeerRole,
    pub secret: Zeroizing<[u8; 32]>,
    pub expires_at_ms: i64,
}

impl std::fmt::Debug for PairingTicket {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PairingTicket")
            .field("host", &self.host)
            .field("port", &self.port)
            .field("cert_sha256", &self.cert_sha256)
            .field("role", &self.role)
            .field("expires_at_ms", &self.expires_at_ms)
            .field("secret", &"[REDACTED]")
            .finish()
    }
}

impl PairingTicket {
    /// Generates a fresh single-use pairing ticket for a device of `role`, with the default
    /// 5-minute TTL.
    pub fn generate(
        host: impl Into<String>,
        port: u16,
        role: PeerRole,
        identity: &DeviceIdentity,
        now_ms: i64,
    ) -> Self {
        Self::with_ttl(host, port, role, identity, now_ms, PAIRING_TTL_MS)
    }

    /// Generates a fresh single-use pairing ticket with a custom TTL in milliseconds.
    pub fn with_ttl(
        host: impl Into<String>,
        port: u16,
        role: PeerRole,
        identity: &DeviceIdentity,
        now_ms: i64,
        ttl_ms: i64,
    ) -> Self {
        let mut secret = Zeroizing::new([0u8; 32]);
        OsRng.unwrap_err().fill_bytes(secret.as_mut());
        Self {
            host: host.into(),
            port,
            cert_sha256: identity.cert_sha256_hex().to_owned(),
            role,
            secret,
            expires_at_ms: now_ms.saturating_add(ttl_ms),
        }
    }

    /// Returns `true` if `now_ms` is past `expires_at_ms`.
    pub fn is_expired(&self, now_ms: i64) -> bool {
        now_ms > self.expires_at_ms
    }

    /// Encodes the ticket as a
    /// `bspair://<host>:<port>?fp=<cert_sha256>&secret=<base64url>&exp=<unix_ms>&role=<role>` URI.
    pub fn to_uri(&self) -> String {
        let secret_b64 = URL_SAFE_NO_PAD.encode(self.secret.as_ref());
        let formatted_host = if self.host.contains(':') && !self.host.starts_with('[') {
            format!("[{}]", self.host)
        } else {
            self.host.clone()
        };
        format!(
            "bspair://{formatted_host}:{}?fp={}&secret={secret_b64}&exp={}&role={}",
            self.port, self.cert_sha256, self.expires_at_ms, self.role
        )
    }

    /// Parses and validates a `bspair://...` URI.
    pub fn from_uri(uri: &str) -> Result<Self> {
        let parsed = Url::parse(uri)?;
        if parsed.scheme() != "bspair" {
            return Err(FederationError::InvalidPairingTicket(format!(
                "expected bspair:// scheme, got `{}`",
                parsed.scheme()
            )));
        }

        let host = parsed
            .host_str()
            .filter(|h| !h.is_empty())
            .ok_or_else(|| FederationError::InvalidPairingTicket("missing host".to_owned()))?
            .trim_matches(['[', ']'])
            .to_owned();

        let port = parsed
            .port()
            .ok_or_else(|| FederationError::InvalidPairingTicket("missing port".to_owned()))?;

        let mut fp: Option<String> = None;
        let mut secret_b64: Option<String> = None;
        let mut exp: Option<i64> = None;
        let mut role: Option<PeerRole> = None;

        for (k, v) in parsed.query_pairs() {
            match k.as_ref() {
                "fp" => fp = Some(v.into_owned().to_ascii_lowercase()),
                "secret" => secret_b64 = Some(v.into_owned()),
                "exp" => {
                    let ts = v.parse::<i64>().map_err(|_| {
                        FederationError::InvalidPairingTicket("invalid exp timestamp".to_owned())
                    })?;
                    exp = Some(ts);
                }
                "role" => {
                    role = Some(v.parse::<PeerRole>().map_err(|_| {
                        FederationError::InvalidPairingTicket(format!("invalid role `{v}`"))
                    })?);
                }
                _ => {}
            }
        }

        let cert_sha256 =
            fp.ok_or_else(|| FederationError::InvalidPairingTicket("missing fp".to_owned()))?;
        let fp_bytes = hex::decode(&cert_sha256)?;
        if fp_bytes.len() != 32 {
            return Err(FederationError::InvalidPairingTicket(
                "fp must be 32-byte SHA-256 hex".to_owned(),
            ));
        }

        let secret_str = secret_b64
            .ok_or_else(|| FederationError::InvalidPairingTicket("missing secret".to_owned()))?;
        let secret_vec = URL_SAFE_NO_PAD.decode(&secret_str)?;
        let secret_arr: [u8; 32] = secret_vec.try_into().map_err(|_| {
            FederationError::InvalidPairingTicket("secret must decode to 32 bytes".to_owned())
        })?;

        let expires_at_ms =
            exp.ok_or_else(|| FederationError::InvalidPairingTicket("missing exp".to_owned()))?;
        let role =
            role.ok_or_else(|| FederationError::InvalidPairingTicket("missing role".to_owned()))?;

        Ok(Self {
            host,
            port,
            cert_sha256,
            role,
            secret: Zeroizing::new(secret_arr),
            expires_at_ms,
        })
    }

    /// Renders the terminal banner for `bot-swarm-daemon pair`: a scannable QR code of the
    /// `bspair://` URI (Unicode half blocks) followed by the plain URI for pasting.
    pub fn render_pairing_banner(&self) -> String {
        let uri = self.to_uri();

        let mut lines = Vec::new();
        lines.push("+----------------------------------------------------------+".to_owned());
        lines.push("| Bot Swarm 1-Time Pairing Ticket (5 min TTL, single-use)  |".to_owned());
        lines.push("+----------------------------------------------------------+".to_owned());
        match crate::qr::render_terminal_qr(&uri) {
            Ok(qr) => lines.push(qr),
            Err(err) => lines.push(format!("(QR code unavailable: {err})")),
        }
        lines.push("Scan the code, or paste this URI into the pairing screen:".to_owned());
        lines.push(format!("URI: {uri}"));
        lines.push(format!("FP : {}", self.cert_sha256));
        lines.push(format!("FOR: {}", self.role));
        lines.push(format!("EXP: {}", self.expires_at_ms));
        lines.join("\n")
    }
}

#[cfg(feature = "server")]
#[derive(Clone)]
struct IssuedTicket {
    ticket: PairingTicket,
    consumed: bool,
}

/// Thread-safe registry enforcing single-use consumption and TTL on issued [`PairingTicket`]s.
#[cfg(feature = "server")]
#[derive(Default)]
pub struct PairingTicketStore {
    tickets: Mutex<Vec<IssuedTicket>>,
}

#[cfg(feature = "server")]
impl std::fmt::Debug for PairingTicketStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PairingTicketStore").finish_non_exhaustive()
    }
}

#[cfg(feature = "server")]
impl PairingTicketStore {
    /// Creates an empty [`PairingTicketStore`].
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers an existing [`PairingTicket`] for single-use server acceptance.
    ///
    /// The store keeps at most [`MAX_ISSUED_TICKETS`] entries: stale ones go first, then the
    /// oldest, so an attempt never scans an unbounded list.
    pub fn register(&self, ticket: PairingTicket) {
        let mut guard = self
            .tickets
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        prune_stale_tickets(&mut guard, Utc::now().timestamp_millis());
        while guard.len() >= MAX_ISSUED_TICKETS {
            guard.remove(0);
        }
        guard.push(IssuedTicket {
            ticket,
            consumed: false,
        });
    }

    /// Drops tickets that expired more than a TTL ago (used or not). Recently used or expired
    /// tickets stay for that grace period so a replay still gets a precise error.
    pub fn prune(&self, now_ms: i64) {
        let mut guard = self
            .tickets
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        prune_stale_tickets(&mut guard, now_ms);
    }

    /// Number of entries held, including used and recently expired ones.
    pub fn len(&self) -> usize {
        self.tickets
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .len()
    }

    /// `true` if the store holds no entries.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Generates and registers a new 5-minute single-use [`PairingTicket`] for a device of `role`.
    pub fn issue(
        &self,
        host: impl Into<String>,
        port: u16,
        role: PeerRole,
        identity: &DeviceIdentity,
        now_ms: i64,
    ) -> PairingTicket {
        let ticket = PairingTicket::generate(host, port, role, identity, now_ms);
        self.register(ticket.clone());
        ticket
    }

    /// Returns the number of unexpired, unconsumed tickets currently registered.
    pub fn active_count(&self, now_ms: i64) -> usize {
        let guard = self
            .tickets
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard
            .iter()
            .filter(|entry| !entry.consumed && !entry.ticket.is_expired(now_ms))
            .count()
    }

    fn consume_matching(
        &self,
        now_ms: i64,
        matcher: impl Fn(&PairingTicket) -> bool,
    ) -> Result<PairingTicket> {
        let mut guard = self
            .tickets
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        prune_stale_tickets(&mut guard, now_ms);

        let mut saw_expired = false;
        let mut saw_consumed = false;

        for entry in guard.iter_mut() {
            if matcher(&entry.ticket) {
                if entry.consumed {
                    saw_consumed = true;
                    continue;
                }
                if entry.ticket.is_expired(now_ms) {
                    saw_expired = true;
                    continue;
                }
                entry.consumed = true;
                return Ok(entry.ticket.clone());
            }
        }

        if saw_expired {
            return Err(FederationError::PairingTicketExpired);
        }
        if saw_consumed {
            return Err(FederationError::PairingTicketUnavailable);
        }
        Err(FederationError::PairingVerificationFailed(
            "no matching active pairing ticket".to_owned(),
        ))
    }
}

#[cfg(feature = "server")]
fn prune_stale_tickets(tickets: &mut Vec<IssuedTicket>, now_ms: i64) {
    tickets.retain(|entry| now_ms <= entry.ticket.expires_at_ms.saturating_add(PAIRING_TTL_MS));
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PairingClientHello {
    peer_id: NodeId,
    role: PeerRole,
    ed25519_pubkey_hex: String,
    cert_sha256_hex: String,
    cert_der_b64: String,
    client_hmac_hex: String,
    ed25519_sig_hex: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PairingServerAccept {
    peer_id: NodeId,
    role: PeerRole,
    ed25519_pubkey_hex: String,
    cert_sha256_hex: String,
    server_hmac_hex: String,
    ed25519_sig_hex: String,
}

/// Server-side `rustls` pairing ceremony over an arbitrary `AsyncRead + AsyncWrite` stream.
///
/// Validates the client's certificate fingerprint, Ed25519 key ownership, and constant-time
/// HMAC proof over the RFC 9266 TLS exporter material (`EXPORTER-botswarm-pair-v1`), consumes
/// the ticket single-use, and persists the peer in `paired_peers`.
#[cfg(feature = "server")]
pub async fn server_accept_pairing<S>(
    stream: S,
    identity: &DeviceIdentity,
    ticket_store: &PairingTicketStore,
    peers: &PairedPeersStore,
    remote_endpoint: Option<String>,
) -> Result<PairedPeerRecord>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    server_accept_pairing_at(
        stream,
        identity,
        ticket_store,
        peers,
        remote_endpoint,
        Utc::now().timestamp_millis(),
    )
    .await
}

/// Same as [`server_accept_pairing`], with an explicit `now_ms` timestamp for deterministic TTL tests.
#[cfg(feature = "server")]
pub async fn server_accept_pairing_at<S>(
    stream: S,
    identity: &DeviceIdentity,
    ticket_store: &PairingTicketStore,
    peers: &PairedPeersStore,
    remote_endpoint: Option<String>,
    now_ms: i64,
) -> Result<PairedPeerRecord>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let server_config = pairing_server_config(identity, None)?;
    let acceptor = TlsAcceptor::from(Arc::new(server_config));
    let mut tls_stream = acceptor.accept(stream).await?;
    complete_server_pairing_over_tls(
        &mut tls_stream,
        identity,
        ticket_store,
        peers,
        remote_endpoint,
        now_ms,
    )
    .await
}

/// Builds the server-side TLS config used for the pairing ceremony (server cert only, no client
/// auth: the joining device proves possession of the ticket secret inside the TLS session).
///
/// `alpn` optionally pins the negotiated ALPN protocol (used by the single-port federation listener).
#[cfg(feature = "server")]
pub(crate) fn pairing_server_config(
    identity: &DeviceIdentity,
    alpn: Option<&[u8]>,
) -> Result<rustls::ServerConfig> {
    ensure_rustls_crypto_provider();

    let cert_chain = vec![CertificateDer::from(identity.cert_der().to_vec())];
    let key_der = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(identity.private_key_pkcs8_der()?));
    let mut server_config = rustls::ServerConfig::builder()
        .with_no_client_auth()
        .with_single_cert(cert_chain, key_der)?;
    if let Some(proto) = alpn {
        server_config.alpn_protocols = vec![proto.to_vec()];
    }
    Ok(server_config)
}

/// Runs the server half of the pairing ceremony over an already-established TLS session.
///
/// The ticket is matched and consumed single-use from `ticket_store`; without a valid, unexpired,
/// unconsumed ticket the ceremony fails and nothing is persisted.
#[cfg(feature = "server")]
pub(crate) async fn complete_server_pairing_over_tls<S>(
    tls_stream: &mut tokio_rustls::server::TlsStream<S>,
    identity: &DeviceIdentity,
    ticket_store: &PairingTicketStore,
    peers: &PairedPeersStore,
    remote_endpoint: Option<String>,
    now_ms: i64,
) -> Result<PairedPeerRecord>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let exporter =
        tls_stream
            .get_ref()
            .1
            .export_keying_material([0u8; 32], PAIRING_EXPORTER_LABEL, None)?;

    let hello: PairingClientHello = read_pairing_frame(tls_stream).await?;

    // Verify client's self-signed X.509 DER matches the claimed fingerprint.
    let client_cert_der = BASE64_STANDARD.decode(&hello.cert_der_b64)?;
    let actual_fp = cert_fingerprint_sha256(&client_cert_der);
    if !ct_eq_hex(&actual_fp, &hello.cert_sha256_hex) {
        return Err(FederationError::PairingVerificationFailed(
            "client certificate SHA-256 mismatch".to_owned(),
        ));
    }

    // Verify client possesses the claimed Ed25519 private key.
    let sig_msg = build_ed25519_binding_bytes(&exporter, &hello.cert_sha256_hex);
    verify_ed25519_signature_hex(&hello.ed25519_pubkey_hex, &sig_msg, &hello.ed25519_sig_hex)?;

    let client_hmac_bytes = hex::decode(&hello.client_hmac_hex)?;
    let client_mac_input = build_pairing_mac_input(
        &exporter,
        b"client-pair",
        &hello.peer_id,
        hello.role,
        &hello.ed25519_pubkey_hex,
        &hello.cert_sha256_hex,
    );

    // Match against an unexpired, unconsumed ticket in constant time and consume single-use.
    let consumed_ticket = ticket_store.consume_matching(now_ms, |ticket| {
        verify_hmac_sha256(
            ticket.secret.as_ref(),
            &client_mac_input,
            &client_hmac_bytes,
        )
    })?;

    // The ticket, not the device, decides the role; a device of another role cannot redeem it.
    if hello.role != consumed_ticket.role {
        return Err(FederationError::PairingVerificationFailed(format!(
            "ticket is for a `{}` device, but the device is `{}`",
            consumed_ticket.role, hello.role
        )));
    }
    if &hello.peer_id == identity.peer_id() {
        return Err(FederationError::PeerConflict(format!(
            "device claims this node's own id `{}`",
            hello.peer_id
        )));
    }
    let record = PairedPeerRecord {
        peer_id: hello.peer_id,
        role: consumed_ticket.role,
        ed25519_pubkey_hex: hello.ed25519_pubkey_hex.to_ascii_lowercase(),
        cert_sha256_hex: actual_fp,
        last_endpoint: remote_endpoint,
        paired_at_ms: now_ms,
    };
    // Persist before confirming, so the device never believes it paired when the node refused
    // (an id or certificate collision with an existing peer).
    peers.insert_new_peer(&record).await?;

    let server_mac_input = build_pairing_mac_input(
        &exporter,
        b"server-pair",
        identity.peer_id(),
        identity.role(),
        &identity.ed25519_pubkey_hex(),
        identity.cert_sha256_hex(),
    );
    let server_mac = compute_hmac_sha256(consumed_ticket.secret.as_ref(), &server_mac_input)?;
    let server_sig_msg = build_ed25519_binding_bytes(&exporter, identity.cert_sha256_hex());
    let server_sig = identity.sign(&server_sig_msg);

    let accept = PairingServerAccept {
        peer_id: identity.peer_id().clone(),
        role: identity.role(),
        ed25519_pubkey_hex: identity.ed25519_pubkey_hex(),
        cert_sha256_hex: identity.cert_sha256_hex().to_owned(),
        server_hmac_hex: hex::encode(server_mac),
        ed25519_sig_hex: hex::encode(server_sig.to_bytes()),
    };
    write_pairing_frame(tls_stream, &accept).await?;
    tls_stream.shutdown().await?;
    Ok(record)
}

/// Client-side `rustls` pairing ceremony over an arbitrary `AsyncRead + AsyncWrite` stream
/// without requiring a SQLite [`PairedPeersStore`] (usable by thin mobile/client targets).
///
/// Verifies the server certificate SHA-256 matches `ticket.cert_sha256` during the TLS handshake,
/// exchanges mutual HMAC proofs over the RFC 9266 TLS exporter key material, verifies the server's
/// Ed25519 signature, and returns the verified [`PairedPeerRecord`].
pub async fn client_complete_pairing_raw<S>(
    stream: S,
    client_identity: &DeviceIdentity,
    ticket: &PairingTicket,
    server_endpoint_hint: Option<String>,
) -> Result<PairedPeerRecord>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    client_complete_pairing_raw_at(
        stream,
        client_identity,
        ticket,
        server_endpoint_hint,
        Utc::now().timestamp_millis(),
    )
    .await
}

/// Same as [`client_complete_pairing_raw`], with an explicit `now_ms` timestamp for deterministic TTL tests.
pub async fn client_complete_pairing_raw_at<S>(
    stream: S,
    client_identity: &DeviceIdentity,
    ticket: &PairingTicket,
    server_endpoint_hint: Option<String>,
    now_ms: i64,
) -> Result<PairedPeerRecord>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    if ticket.is_expired(now_ms) {
        return Err(FederationError::PairingTicketExpired);
    }
    if ticket.role != client_identity.role() {
        return Err(FederationError::InvalidPairingTicket(format!(
            "ticket is for a `{}` device, but this device is `{}`",
            ticket.role,
            client_identity.role()
        )));
    }

    ensure_rustls_crypto_provider();

    let verifier = Arc::new(PairingServerCertVerifier::new(&ticket.cert_sha256)?);
    let mut client_config = rustls::ClientConfig::builder()
        .dangerous()
        .with_custom_certificate_verifier(verifier)
        .with_no_client_auth();
    // Lets a single-port federation listener route this connection to the pairing ceremony.
    client_config.alpn_protocols = vec![crate::transport::ALPN_PAIRING.to_vec()];
    let connector = TlsConnector::from(Arc::new(client_config));
    let server_name = ServerName::try_from("localhost".to_owned())
        .map_err(|_| FederationError::InvalidServerName("localhost".to_owned()))?;
    let mut tls_stream = connector.connect(server_name, stream).await?;

    let exporter =
        tls_stream
            .get_ref()
            .1
            .export_keying_material([0u8; 32], PAIRING_EXPORTER_LABEL, None)?;

    let client_mac_input = build_pairing_mac_input(
        &exporter,
        b"client-pair",
        client_identity.peer_id(),
        client_identity.role(),
        &client_identity.ed25519_pubkey_hex(),
        client_identity.cert_sha256_hex(),
    );
    let client_mac = compute_hmac_sha256(ticket.secret.as_ref(), &client_mac_input)?;
    let client_sig_msg = build_ed25519_binding_bytes(&exporter, client_identity.cert_sha256_hex());
    let client_sig = client_identity.sign(&client_sig_msg);

    let hello = PairingClientHello {
        peer_id: client_identity.peer_id().clone(),
        role: client_identity.role(),
        ed25519_pubkey_hex: client_identity.ed25519_pubkey_hex(),
        cert_sha256_hex: client_identity.cert_sha256_hex().to_owned(),
        cert_der_b64: BASE64_STANDARD.encode(client_identity.cert_der()),
        client_hmac_hex: hex::encode(client_mac),
        ed25519_sig_hex: hex::encode(client_sig.to_bytes()),
    };
    write_pairing_frame(&mut tls_stream, &hello).await?;

    let accept: PairingServerAccept = read_pairing_frame(&mut tls_stream).await?;
    if !ct_eq_hex(&accept.cert_sha256_hex, &ticket.cert_sha256) {
        return Err(FederationError::PairingVerificationFailed(
            "server certificate SHA-256 mismatch".to_owned(),
        ));
    }

    let server_hmac_bytes = hex::decode(&accept.server_hmac_hex)?;
    let server_mac_input = build_pairing_mac_input(
        &exporter,
        b"server-pair",
        &accept.peer_id,
        accept.role,
        &accept.ed25519_pubkey_hex,
        &accept.cert_sha256_hex,
    );
    if !verify_hmac_sha256(
        ticket.secret.as_ref(),
        &server_mac_input,
        &server_hmac_bytes,
    ) {
        return Err(FederationError::PairingVerificationFailed(
            "server pairing HMAC proof invalid".to_owned(),
        ));
    }

    let server_sig_msg = build_ed25519_binding_bytes(&exporter, &accept.cert_sha256_hex);
    verify_ed25519_signature_hex(
        &accept.ed25519_pubkey_hex,
        &server_sig_msg,
        &accept.ed25519_sig_hex,
    )?;

    let _ = tls_stream.shutdown().await;

    let endpoint =
        server_endpoint_hint.or_else(|| Some(format!("{}:{}", ticket.host, ticket.port)));
    Ok(PairedPeerRecord {
        peer_id: accept.peer_id,
        role: accept.role,
        ed25519_pubkey_hex: accept.ed25519_pubkey_hex.to_ascii_lowercase(),
        cert_sha256_hex: ticket.cert_sha256.clone(),
        last_endpoint: endpoint,
        paired_at_ms: now_ms,
    })
}

/// Production TCP convenience wrapper connecting to `ticket.host:ticket.port` and completing pairing
/// without SQLite storage.
pub async fn client_connect_pairing_raw_tcp(
    client_identity: &DeviceIdentity,
    ticket: &PairingTicket,
    now_ms: i64,
) -> Result<PairedPeerRecord> {
    if ticket.is_expired(now_ms) {
        return Err(FederationError::PairingTicketExpired);
    }
    let endpoint = format!("{}:{}", ticket.host, ticket.port);
    let stream = TcpStream::connect(&endpoint).await?;
    client_complete_pairing_raw_at(stream, client_identity, ticket, Some(endpoint), now_ms).await
}

/// Client-side `rustls` pairing ceremony over an arbitrary `AsyncRead + AsyncWrite` stream.
///
/// Verifies the server certificate SHA-256 matches `ticket.cert_sha256` during the TLS handshake,
/// exchanges mutual HMAC proofs over the RFC 9266 TLS exporter key material, verifies the server's
/// Ed25519 signature, and persists the server in `paired_peers`.
#[cfg(feature = "server")]
pub async fn client_complete_pairing<S>(
    stream: S,
    identity: &DeviceIdentity,
    ticket: &PairingTicket,
    peers: &PairedPeersStore,
    remote_endpoint: Option<String>,
) -> Result<PairedPeerRecord>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    client_complete_pairing_at(
        stream,
        identity,
        ticket,
        peers,
        remote_endpoint,
        Utc::now().timestamp_millis(),
    )
    .await
}

/// Same as [`client_complete_pairing`], with an explicit `now_ms` timestamp for deterministic TTL tests.
#[cfg(feature = "server")]
pub async fn client_complete_pairing_at<S>(
    stream: S,
    identity: &DeviceIdentity,
    ticket: &PairingTicket,
    peers: &PairedPeersStore,
    remote_endpoint: Option<String>,
    now_ms: i64,
) -> Result<PairedPeerRecord>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let record =
        client_complete_pairing_raw_at(stream, identity, ticket, remote_endpoint, now_ms).await?;
    peers.insert_new_peer(&record).await?;
    Ok(record)
}

/// Production TCP convenience wrapper accepting a single incoming pairing connection on `listener`.
#[cfg(feature = "server")]
pub async fn server_accept_pairing_tcp(
    listener: &TcpListener,
    identity: &DeviceIdentity,
    ticket_store: &PairingTicketStore,
    peers: &PairedPeersStore,
) -> Result<(PairedPeerRecord, SocketAddr)> {
    let (stream, addr) = listener.accept().await?;
    let record = server_accept_pairing(
        stream,
        identity,
        ticket_store,
        peers,
        Some(addr.to_string()),
    )
    .await?;
    Ok((record, addr))
}

/// Production TCP convenience wrapper connecting to `ticket.host:ticket.port` and completing pairing.
#[cfg(feature = "server")]
pub async fn client_connect_pairing_tcp(
    identity: &DeviceIdentity,
    ticket: &PairingTicket,
    peers: &PairedPeersStore,
) -> Result<PairedPeerRecord> {
    let endpoint = format!("{}:{}", ticket.host, ticket.port);
    let stream = TcpStream::connect(&endpoint).await?;
    client_complete_pairing(stream, identity, ticket, peers, Some(endpoint)).await
}

#[derive(Debug)]
struct PairingServerCertVerifier {
    expected_sha256: [u8; 32],
    supported: rustls::crypto::WebPkiSupportedAlgorithms,
}

impl PairingServerCertVerifier {
    fn new(expected_hex: &str) -> Result<Self> {
        let bytes = hex::decode(expected_hex)?;
        let expected_sha256: [u8; 32] = bytes.try_into().map_err(|_| {
            FederationError::InvalidPairingTicket("fp must be 32-byte SHA-256 hex".to_owned())
        })?;
        Ok(Self {
            expected_sha256,
            supported: rustls::crypto::ring::default_provider().signature_verification_algorithms,
        })
    }
}

impl ServerCertVerifier for PairingServerCertVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> std::result::Result<ServerCertVerified, rustls::Error> {
        let actual = Sha256::digest(end_entity.as_ref());
        if actual.as_slice().ct_eq(&self.expected_sha256).into() {
            Ok(ServerCertVerified::assertion())
        } else {
            Err(rustls::Error::InvalidCertificate(
                rustls::CertificateError::BadSignature,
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

fn build_pairing_mac_input(
    exporter: &[u8; 32],
    side_label: &[u8],
    peer_id: &NodeId,
    role: PeerRole,
    ed25519_pubkey_hex: &str,
    cert_sha256_hex: &str,
) -> Vec<u8> {
    let mut out = Vec::with_capacity(192);
    out.extend_from_slice(exporter);
    out.extend_from_slice(side_label);
    out.push(0);
    out.extend_from_slice(peer_id.as_str().as_bytes());
    out.push(0);
    out.extend_from_slice(role.as_str().as_bytes());
    out.push(0);
    out.extend_from_slice(ed25519_pubkey_hex.to_ascii_lowercase().as_bytes());
    out.push(0);
    out.extend_from_slice(cert_sha256_hex.to_ascii_lowercase().as_bytes());
    out
}

fn build_ed25519_binding_bytes(exporter: &[u8; 32], cert_sha256_hex: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(112);
    out.extend_from_slice(b"botswarm-pair-ed25519-v1\0");
    out.extend_from_slice(exporter);
    out.extend_from_slice(cert_sha256_hex.to_ascii_lowercase().as_bytes());
    out
}

fn compute_hmac_sha256(secret: &[u8], input: &[u8]) -> Result<[u8; 32]> {
    let mut mac = HmacSha256::new_from_slice(secret)
        .map_err(|err| FederationError::PairingVerificationFailed(err.to_string()))?;
    mac.update(input);
    let result = mac.finalize().into_bytes();
    let mut out = [0u8; 32];
    out.copy_from_slice(&result);
    Ok(out)
}

fn verify_hmac_sha256(secret: &[u8], input: &[u8], expected_tag: &[u8]) -> bool {
    let Ok(mut mac) = HmacSha256::new_from_slice(secret) else {
        return false;
    };
    mac.update(input);
    mac.verify_slice(expected_tag).is_ok()
}

fn ct_eq_hex(a: &str, b: &str) -> bool {
    let a_low = a.to_ascii_lowercase();
    let b_low = b.to_ascii_lowercase();
    a_low.len() == b_low.len() && bool::from(a_low.as_bytes().ct_eq(b_low.as_bytes()))
}

async fn write_pairing_frame<S, T>(stream: &mut S, value: &T) -> Result<()>
where
    S: AsyncWrite + Unpin,
    T: Serialize,
{
    let payload = serde_json::to_vec(value)?;
    if payload.len() > MAX_PAIRING_FRAME_BYTES {
        return Err(FederationError::Protocol(
            "pairing frame exceeds max size".to_owned(),
        ));
    }
    let len = (payload.len() as u32).to_be_bytes();
    stream.write_all(&len).await?;
    stream.write_all(&payload).await?;
    stream.flush().await?;
    Ok(())
}

async fn read_pairing_frame<S, T>(stream: &mut S) -> Result<T>
where
    S: AsyncRead + Unpin,
    T: for<'de> Deserialize<'de>,
{
    let mut len_buf = [0u8; 4];
    stream.read_exact(&mut len_buf).await?;
    let len = u32::from_be_bytes(len_buf) as usize;
    if len == 0 || len > MAX_PAIRING_FRAME_BYTES {
        return Err(FederationError::Protocol(format!(
            "invalid pairing frame length {len}"
        )));
    }
    let mut buf = vec![0u8; len];
    stream.read_exact(&mut buf).await?;
    Ok(serde_json::from_slice(&buf)?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::Result;

    #[test]
    fn pairing_ticket_uri_round_trip_and_banner() -> Result<()> {
        let id = DeviceIdentity::generate(NodeId::new("node_alpha"), PeerRole::PeerNode)?;
        let now_ms = 1_764_470_000_000;
        let ticket =
            PairingTicket::generate("192.168.1.25", 9443, PeerRole::AdminClient, &id, now_ms);

        let uri = ticket.to_uri();
        assert!(uri.starts_with("bspair://192.168.1.25:9443?fp="));
        assert!(uri.contains("&secret="));
        assert!(uri.contains(&format!("&exp={}", now_ms + PAIRING_TTL_MS)));

        let parsed = PairingTicket::from_uri(&uri)?;
        assert_eq!(parsed.host, "192.168.1.25");
        assert_eq!(parsed.port, 9443);
        assert_eq!(parsed.cert_sha256, ticket.cert_sha256);
        assert_eq!(parsed.secret.as_ref(), ticket.secret.as_ref());
        assert_eq!(parsed.expires_at_ms, ticket.expires_at_ms);
        assert_eq!(parsed.role, PeerRole::AdminClient);
        assert!(uri.ends_with("&role=admin_client"));
        let no_role = uri.replace("&role=admin_client", "");
        assert!(PairingTicket::from_uri(&no_role).is_err());
        assert!(!parsed.is_expired(now_ms + PAIRING_TTL_MS));
        assert!(parsed.is_expired(now_ms + PAIRING_TTL_MS + 1));

        let banner = ticket.render_pairing_banner();
        assert!(banner.contains(&uri));
        assert!(banner.contains('█'), "banner holds a block QR code");
        assert!(!banner.contains("##"), "the old hash matrix is gone");
        Ok(())
    }

    #[cfg(feature = "server")]
    #[tokio::test]
    async fn pairing_ceremony_rejects_expired_wrong_secret_and_replay() -> Result<()> {
        let server_id = DeviceIdentity::generate(NodeId::new("node_server"), PeerRole::PeerNode)?;
        let client_id = DeviceIdentity::generate(NodeId::new("client_mac"), PeerRole::AdminClient)?;

        let server_db = StorageDb::open_in_memory().await?;
        let client_db = StorageDb::open_in_memory().await?;
        let server_peers = PairedPeersStore::new(server_db);
        let client_peers = PairedPeersStore::new(client_db);

        let now_ms = 1_764_470_000_000;
        let store = PairingTicketStore::new();
        let ticket = store.issue("127.0.0.1", 9443, PeerRole::AdminClient, &server_id, now_ms);
        assert_eq!(store.active_count(now_ms), 1);

        // 1. Expired ticket fails on client immediately.
        let err = client_complete_pairing_at(
            tokio::io::duplex(65536).0,
            &client_id,
            &ticket,
            &client_peers,
            None,
            now_ms + PAIRING_TTL_MS + 1,
        )
        .await
        .expect_err("expired ticket must be rejected");
        assert!(matches!(err, FederationError::PairingTicketExpired));

        // 2. Wrong secret fails HMAC check on server without consuming ticket.
        let mut wrong_ticket = ticket.clone();
        wrong_ticket.secret.as_mut()[0] ^= 0xff;
        let (s1, c1) = tokio::io::duplex(65536);
        let (srv_res, cli_res) = tokio::join!(
            server_accept_pairing_at(s1, &server_id, &store, &server_peers, None, now_ms),
            client_complete_pairing_at(c1, &client_id, &wrong_ticket, &client_peers, None, now_ms)
        );
        assert!(srv_res.is_err());
        assert!(cli_res.is_err());
        assert_eq!(store.active_count(now_ms), 1);

        // 3. Valid pairing succeeds and consumes ticket (single-use).
        let (s2, c2) = tokio::io::duplex(65536);
        let (srv_ok, cli_ok) = tokio::join!(
            server_accept_pairing_at(
                s2,
                &server_id,
                &store,
                &server_peers,
                Some("100.64.0.2:5555".to_owned()),
                now_ms
            ),
            client_complete_pairing_at(c2, &client_id, &ticket, &client_peers, None, now_ms)
        );
        let srv_rec = srv_ok?;
        let cli_rec = cli_ok?;
        assert_eq!(srv_rec.peer_id, NodeId::new("client_mac"));
        assert_eq!(srv_rec.role, PeerRole::AdminClient);
        assert_eq!(cli_rec.peer_id, NodeId::new("node_server"));
        assert_eq!(cli_rec.role, PeerRole::PeerNode);
        assert_eq!(store.active_count(now_ms), 0);

        // 4. Reusing the same ticket a second time fails (single-use enforced).
        let (s3, c3) = tokio::io::duplex(65536);
        let (srv_replay, cli_replay) = tokio::join!(
            server_accept_pairing_at(s3, &server_id, &store, &server_peers, None, now_ms),
            client_complete_pairing_at(c3, &client_id, &ticket, &client_peers, None, now_ms)
        );
        assert!(matches!(
            srv_replay,
            Err(FederationError::PairingTicketUnavailable)
        ));
        assert!(cli_replay.is_err());
        Ok(())
    }

    #[cfg(feature = "server")]
    async fn pair_once(
        server_id: &DeviceIdentity,
        store: &PairingTicketStore,
        server_peers: &PairedPeersStore,
        client_id: &DeviceIdentity,
        ticket: &PairingTicket,
        now_ms: i64,
    ) -> (
        crate::error::Result<PairedPeerRecord>,
        crate::error::Result<PairedPeerRecord>,
    ) {
        let client_peers = PairedPeersStore::new(
            StorageDb::open_in_memory()
                .await
                .expect("in-memory client db"),
        );
        let (s, c) = tokio::io::duplex(65536);
        let (srv, cli) = tokio::join!(
            server_accept_pairing_at(s, server_id, store, server_peers, None, now_ms),
            client_complete_pairing_at(c, client_id, ticket, &client_peers, None, now_ms)
        );
        (srv, cli)
    }

    #[cfg(feature = "server")]
    #[tokio::test]
    async fn ticket_role_decides_and_collisions_are_rejected() -> Result<()> {
        let server_id = DeviceIdentity::generate(NodeId::new("node_server"), PeerRole::PeerNode)?;
        let server_peers = PairedPeersStore::new(StorageDb::open_in_memory().await?);
        let store = PairingTicketStore::new();
        let now_ms = 1_764_470_000_000;

        // A worker node cannot redeem a ticket minted for an admin client (and claim admin).
        let worker = DeviceIdentity::generate(NodeId::new("node_worker"), PeerRole::PeerNode)?;
        let admin_ticket =
            store.issue("127.0.0.1", 9443, PeerRole::AdminClient, &server_id, now_ms);
        let (srv, cli) = pair_once(
            &server_id,
            &store,
            &server_peers,
            &worker,
            &admin_ticket,
            now_ms,
        )
        .await;
        assert!(matches!(cli, Err(FederationError::InvalidPairingTicket(_))));
        drop(srv);
        assert!(server_peers.list_peers().await?.is_empty());

        // A device that lies about its role in the ceremony is refused by the server too.
        let mut forged = admin_ticket.clone();
        forged.role = PeerRole::PeerNode;
        let (srv, _cli) =
            pair_once(&server_id, &store, &server_peers, &worker, &forged, now_ms).await;
        assert!(matches!(
            srv,
            Err(FederationError::PairingVerificationFailed(_))
        ));
        assert!(server_peers.list_peers().await?.is_empty());

        // The legitimate admin client pairs with the ticket's role.
        let admin = DeviceIdentity::generate(NodeId::new("client_admin"), PeerRole::AdminClient)?;
        let ticket = store.issue("127.0.0.1", 9443, PeerRole::AdminClient, &server_id, now_ms);
        let (srv, cli) =
            pair_once(&server_id, &store, &server_peers, &admin, &ticket, now_ms).await;
        assert_eq!(srv?.role, PeerRole::AdminClient);
        cli?;

        // Re-pairing the identical device is allowed (no key change).
        let ticket = store.issue("127.0.0.1", 9443, PeerRole::AdminClient, &server_id, now_ms);
        let (srv, _) = pair_once(&server_id, &store, &server_peers, &admin, &ticket, now_ms).await;
        srv?;

        // A new key claiming the same NodeId must not replace the trusted peer.
        let impostor =
            DeviceIdentity::generate(NodeId::new("client_admin"), PeerRole::AdminClient)?;
        let ticket = store.issue("127.0.0.1", 9443, PeerRole::AdminClient, &server_id, now_ms);
        let (srv, cli) = pair_once(
            &server_id,
            &store,
            &server_peers,
            &impostor,
            &ticket,
            now_ms,
        )
        .await;
        assert!(matches!(srv, Err(FederationError::PeerConflict(_))));
        assert!(cli.is_err(), "the device must not believe it paired");
        let kept = server_peers
            .get_peer(&NodeId::new("client_admin"))
            .await?
            .expect("original peer kept");
        assert_eq!(kept.cert_sha256_hex, admin.cert_sha256_hex());

        // A device cannot claim the server's own NodeId.
        let mirror = DeviceIdentity::generate(NodeId::new("node_server"), PeerRole::PeerNode)?;
        let ticket = store.issue("127.0.0.1", 9443, PeerRole::PeerNode, &server_id, now_ms);
        let (srv, _) = pair_once(&server_id, &store, &server_peers, &mirror, &ticket, now_ms).await;
        assert!(matches!(srv, Err(FederationError::PeerConflict(_))));

        // The store refuses a second NodeId for an already pinned certificate.
        let mut dup_cert = kept.clone();
        dup_cert.peer_id = NodeId::new("client_other");
        assert!(matches!(
            server_peers.insert_new_peer(&dup_cert).await,
            Err(FederationError::PeerConflict(_))
        ));
        assert_eq!(server_peers.list_peers().await?.len(), 1);
        Ok(())
    }

    #[cfg(feature = "server")]
    #[test]
    fn ticket_store_prunes_stale_tickets_and_stays_bounded() -> Result<()> {
        let id = DeviceIdentity::generate(NodeId::new("node_server"), PeerRole::PeerNode)?;
        let store = PairingTicketStore::new();
        let long_ago = Utc::now().timestamp_millis() - 3 * PAIRING_TTL_MS;
        for _ in 0..10 {
            store.register(PairingTicket::generate(
                "127.0.0.1",
                9443,
                PeerRole::AdminClient,
                &id,
                long_ago,
            ));
        }
        // Each register prunes what expired more than a TTL ago.
        assert_eq!(store.len(), 1);
        store.prune(Utc::now().timestamp_millis());
        assert!(store.is_empty());

        let now_ms = Utc::now().timestamp_millis();
        for _ in 0..(MAX_ISSUED_TICKETS + 20) {
            store.issue("127.0.0.1", 9443, PeerRole::AdminClient, &id, now_ms);
        }
        assert_eq!(store.len(), MAX_ISSUED_TICKETS);
        assert_eq!(store.active_count(now_ms), MAX_ISSUED_TICKETS);
        Ok(())
    }
}
