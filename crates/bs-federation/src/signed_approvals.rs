//! Ed25519-signed remote approval envelopes and deterministic verifier (`T8.6`, `SEC-S3`).

#[cfg(feature = "server")]
use crate::error::{FederationError, Result};
use crate::identity::DeviceIdentity;
#[cfg(feature = "server")]
use crate::identity::{parse_ed25519_pubkey_hex, PeerRole};
#[cfg(feature = "server")]
use crate::pairing::{PairedPeerRecord, PairedPeersStore};
#[cfg(feature = "server")]
use bs_core::{ApprovalGate, ApprovalResolution, UserApprovalDecision};
use bs_proto::{ChangeReqId, NodeId};
#[cfg(feature = "server")]
use bs_storage::{ChangeRequestRecord, StorageDb};
#[cfg(feature = "server")]
use ed25519_dalek::Signature;
use ed25519_dalek::{Signer, SigningKey};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
#[cfg(feature = "server")]
use std::collections::HashSet;
#[cfg(feature = "server")]
use std::sync::Mutex;
#[cfg(feature = "server")]
use subtle::ConstantTimeEq;

/// Maximum permitted clock skew between signing time and verification time (120 seconds).
pub const MAX_APPROVAL_SKEW_MS: i64 = 120_000;

/// Computes a canonical SHA-256 hex digest over arbitrary payload bytes.
pub fn compute_canonical_payload_sha256(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

/// Computes the canonical `payload_sha256` hex digest for a [`ChangeRequestRecord`].
///
/// Any tampering with `req_id`, `target_package_id`, `rationale`, `diff_text`, or
/// `permission_delta` produces a different digest and causes verification to fail.
#[cfg(feature = "server")]
pub fn compute_change_request_payload_sha256(req: &ChangeRequestRecord) -> Result<String> {
    let mut hasher = Sha256::new();
    hasher.update(b"botswarm-change-req-v1\0");
    push_len_prefixed_hash(&mut hasher, req.req_id.as_str().as_bytes());
    push_len_prefixed_hash(&mut hasher, req.target_package_id.as_bytes());
    push_len_prefixed_hash(&mut hasher, req.rationale.as_bytes());
    push_len_prefixed_hash(&mut hasher, req.diff_text.as_bytes());
    let perm_bytes = serde_json::to_vec(&req.permission_delta)?;
    push_len_prefixed_hash(&mut hasher, &perm_bytes);
    Ok(hex::encode(hasher.finalize()))
}

/// Signed remote approval envelope sent from an `AdminClient` to a target node (`SEC-S3`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SignedApprovalEnvelope {
    pub signer_id: NodeId,
    pub target_node_id: NodeId,
    pub req_id: ChangeReqId,
    pub payload_sha256: String,
    pub approved: bool,
    #[serde(default)]
    pub note: Option<String>,
    pub timestamp_ms: i64,
    pub signature_hex: String,
}

impl SignedApprovalEnvelope {
    /// Constructs and signs a [`SignedApprovalEnvelope`] using an `AdminClient` [`DeviceIdentity`].
    pub fn sign_with_identity(
        identity: &DeviceIdentity,
        target_node_id: NodeId,
        req_id: ChangeReqId,
        payload_sha256: String,
        approved: bool,
        note: Option<String>,
        timestamp_ms: i64,
    ) -> Self {
        Self::sign_with_key(
            identity.peer_id().clone(),
            identity.signing_key(),
            target_node_id,
            req_id,
            payload_sha256,
            approved,
            note,
            timestamp_ms,
        )
    }

    /// Constructs and signs a [`SignedApprovalEnvelope`] with an explicit Ed25519 [`SigningKey`].
    #[allow(clippy::too_many_arguments)]
    pub fn sign_with_key(
        signer_id: NodeId,
        signing_key: &SigningKey,
        target_node_id: NodeId,
        req_id: ChangeReqId,
        payload_sha256: String,
        approved: bool,
        note: Option<String>,
        timestamp_ms: i64,
    ) -> Self {
        let normalized_sha = payload_sha256.to_ascii_lowercase();
        let canonical = canonical_approval_signing_bytes(
            &target_node_id,
            &req_id,
            &normalized_sha,
            approved,
            note.as_deref(),
            timestamp_ms,
        );
        let sig = signing_key.sign(&canonical);
        Self {
            signer_id,
            target_node_id,
            req_id,
            payload_sha256: normalized_sha,
            approved,
            note,
            timestamp_ms,
            signature_hex: hex::encode(sig.to_bytes()),
        }
    }
}

/// Builds the domain-separated canonical byte representation signed by Ed25519.
pub fn canonical_approval_signing_bytes(
    target_node_id: &NodeId,
    req_id: &ChangeReqId,
    payload_sha256: &str,
    approved: bool,
    note: Option<&str>,
    timestamp_ms: i64,
) -> Vec<u8> {
    let mut out = Vec::with_capacity(192);
    out.extend_from_slice(b"botswarm-signed-approval-v1\0");
    push_len_prefixed(&mut out, target_node_id.as_str().as_bytes());
    push_len_prefixed(&mut out, req_id.as_str().as_bytes());
    push_len_prefixed(&mut out, payload_sha256.to_ascii_lowercase().as_bytes());
    out.push(if approved { 1 } else { 0 });
    match note {
        Some(n) => {
            out.push(1);
            push_len_prefixed(&mut out, n.as_bytes());
        }
        None => out.push(0),
    }
    out.extend_from_slice(&timestamp_ms.to_be_bytes());
    out
}

/// Deterministic Rust-Core verifier for remote Ed25519-signed approvals (`SEC-S3`).
///
/// Enforces:
/// 1. Target node ID matches local node.
/// 2. Freshness (`|now_ms - timestamp_ms| <= 120_000`).
/// 3. Exact constant-time `payload_sha256` match.
/// 4. Signer is present in `paired_peers` with **`PeerRole::AdminClient`** (`PeerNode` rejected!).
/// 5. Strict Ed25519 signature verification over canonical bytes.
/// 6. Single-use replay protection persisted in SQLite (`consumed_signed_approvals`) + RAM.
#[cfg(feature = "server")]
pub struct SignedApprovalVerifier {
    local_node_id: NodeId,
    db: StorageDb,
    peers: PairedPeersStore,
    max_skew_ms: i64,
    replay_cache: Mutex<HashSet<(NodeId, ChangeReqId)>>,
}

#[cfg(feature = "server")]
impl std::fmt::Debug for SignedApprovalVerifier {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SignedApprovalVerifier")
            .field("local_node_id", &self.local_node_id)
            .field("max_skew_ms", &self.max_skew_ms)
            .finish_non_exhaustive()
    }
}

#[cfg(feature = "server")]
impl SignedApprovalVerifier {
    /// Creates a [`SignedApprovalVerifier`] with the default 120-second freshness window.
    pub fn new(local_node_id: NodeId, db: StorageDb) -> Self {
        Self::with_max_skew_ms(local_node_id, db, MAX_APPROVAL_SKEW_MS)
    }

    /// Creates a [`SignedApprovalVerifier`] with a custom freshness window in milliseconds.
    pub fn with_max_skew_ms(local_node_id: NodeId, db: StorageDb, max_skew_ms: i64) -> Self {
        let peers = PairedPeersStore::new(db.clone());
        Self {
            local_node_id,
            db,
            peers,
            max_skew_ms,
            replay_cache: Mutex::new(HashSet::new()),
        }
    }

    /// Ensures the `consumed_signed_approvals` table exist.
    ///
    /// The schema is owned by the versioned `bs-storage` migration
    /// `002_federation.sql`; this only applies pending migrations when the handle was
    /// opened without them, so it is cheap and idempotent.
    pub async fn ensure_table(&self) -> Result<()> {
        self.db.ensure_migrated().await?;
        Ok(())
    }

    /// Verifies `envelope` against `expected_payload_sha256` at `now_ms` and records
    /// `(target_node_id, req_id)` to block replays.
    pub async fn verify_and_record(
        &self,
        envelope: &SignedApprovalEnvelope,
        expected_payload_sha256: &str,
        now_ms: i64,
    ) -> Result<PairedPeerRecord> {
        // 1. Target node match.
        if envelope.target_node_id != self.local_node_id {
            return Err(FederationError::ApprovalRejected(format!(
                "target_node_id `{}` does not match local node `{}`",
                envelope.target_node_id, self.local_node_id
            )));
        }

        // 2. Freshness window (<= 120s). `abs_diff` cannot overflow: the timestamp comes from
        //    the network and is checked before the signature.
        let skew = now_ms.abs_diff(envelope.timestamp_ms);
        if skew > self.max_skew_ms.max(0).unsigned_abs() {
            return Err(FederationError::ApprovalRejected(format!(
                "stale approval timestamp: skew {skew}ms exceeds max {}ms",
                self.max_skew_ms
            )));
        }

        // 3. Exact payload SHA-256 match (constant-time).
        let env_sha = envelope.payload_sha256.to_ascii_lowercase();
        let exp_sha = expected_payload_sha256.to_ascii_lowercase();
        let hash_matches = env_sha.len() == exp_sha.len()
            && bool::from(env_sha.as_bytes().ct_eq(exp_sha.as_bytes()));
        if !hash_matches {
            return Err(FederationError::ApprovalRejected(
                "payload_sha256 mismatch".to_owned(),
            ));
        }

        // 4. Signer must be in `paired_peers` with role == AdminClient.
        let signer = self
            .peers
            .get_peer(&envelope.signer_id)
            .await?
            .ok_or_else(|| FederationError::UnknownPeer(envelope.signer_id.to_string()))?;

        if signer.role != PeerRole::AdminClient {
            return Err(FederationError::UnauthorizedSignerRole(
                envelope.signer_id.to_string(),
            ));
        }

        // 5. Strict Ed25519 verification over canonical bytes.
        let verifying_key = parse_ed25519_pubkey_hex(&signer.ed25519_pubkey_hex)?;
        let sig_raw = hex::decode(&envelope.signature_hex)?;
        let sig_bytes: [u8; 64] = sig_raw.try_into().map_err(|_| {
            FederationError::ApprovalRejected("signature must be 64 bytes".to_owned())
        })?;
        let signature = Signature::from_bytes(&sig_bytes);
        let canonical = canonical_approval_signing_bytes(
            &envelope.target_node_id,
            &envelope.req_id,
            &env_sha,
            envelope.approved,
            envelope.note.as_deref(),
            envelope.timestamp_ms,
        );
        verifying_key.verify_strict(&canonical, &signature)?;

        // 6. Replay check & atomic persistence AFTER cryptographic verification so unauthenticated
        //    garbage cannot DoS legitimate approvals.
        {
            let guard = self
                .replay_cache
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if guard.contains(&(envelope.target_node_id.clone(), envelope.req_id.clone())) {
                return Err(FederationError::ApprovalReplay {
                    target_node_id: envelope.target_node_id.to_string(),
                    req_id: envelope.req_id.to_string(),
                });
            }
        }

        self.ensure_table().await?;
        let target_str = envelope.target_node_id.as_str().to_owned();
        let req_str = envelope.req_id.as_str().to_owned();
        let signer_str = envelope.signer_id.as_str().to_owned();
        let inserted = self
            .db
            .write(move |conn| {
                let rows = conn.execute(
                    "INSERT OR IGNORE INTO consumed_signed_approvals (
                        target_node_id, req_id, signer_id, verified_at_ms
                     ) VALUES (?1, ?2, ?3, ?4)",
                    (target_str, req_str, signer_str, now_ms),
                )?;
                Ok(rows > 0)
            })
            .await?;

        if !inserted {
            return Err(FederationError::ApprovalReplay {
                target_node_id: envelope.target_node_id.to_string(),
                req_id: envelope.req_id.to_string(),
            });
        }

        {
            let mut guard = self
                .replay_cache
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard.insert((envelope.target_node_id.clone(), envelope.req_id.clone()));
        }

        Ok(signer)
    }

    /// Verifies `envelope` against the persisted [`ChangeRequestRecord`] in SQLite,
    /// returning the verified record and authenticated `AdminClient` [`PairedPeerRecord`].
    pub async fn verify_change_request(
        &self,
        envelope: &SignedApprovalEnvelope,
        now_ms: i64,
    ) -> Result<(ChangeRequestRecord, PairedPeerRecord)> {
        let record = self
            .db
            .packages()
            .get_change_request(&envelope.req_id)
            .await?
            .ok_or_else(|| {
                FederationError::ApprovalRejected(format!(
                    "change request `{}` not found",
                    envelope.req_id
                ))
            })?;

        let expected_sha256 = compute_change_request_payload_sha256(&record)?;
        let signer = self
            .verify_and_record(envelope, &expected_sha256, now_ms)
            .await?;
        Ok((record, signer))
    }

    /// Fetches the pending [`ChangeRequestRecord`], verifies `envelope` against its canonical
    /// `payload_sha256`, records anti-replay state, and resolves via [`ApprovalGate::resolve_change_request`].
    pub async fn verify_and_apply_change_request(
        &self,
        envelope: &SignedApprovalEnvelope,
        approval_gate: &ApprovalGate,
        now_ms: i64,
    ) -> Result<ApprovalResolution> {
        let (_, signer) = self.verify_change_request(envelope, now_ms).await?;

        let decision = if envelope.approved {
            UserApprovalDecision::Approve {
                note: envelope.note.clone(),
            }
        } else {
            UserApprovalDecision::Reject {
                note: envelope.note.clone(),
            }
        };

        let actor = format!("admin_client:{}", signer.peer_id);
        let resolution = approval_gate
            .resolve_change_request(&envelope.req_id, decision, &actor)
            .await?;
        Ok(resolution)
    }
}

fn push_len_prefixed(buf: &mut Vec<u8>, slice: &[u8]) {
    buf.extend_from_slice(&(slice.len() as u32).to_be_bytes());
    buf.extend_from_slice(slice);
}

#[cfg(feature = "server")]
fn push_len_prefixed_hash(hasher: &mut Sha256, slice: &[u8]) {
    hasher.update((slice.len() as u32).to_be_bytes());
    hasher.update(slice);
}

#[cfg(all(test, feature = "server"))]
mod tests {
    use super::*;
    use anyhow::Result;
    use bs_storage::ChangeRequestStatus;
    use tempfile::TempDir;

    #[tokio::test]
    async fn signed_approval_accepts_admin_client_and_rejects_tamper_stale_replay_and_peer_node(
    ) -> Result<()> {
        let tmp = TempDir::new()?;
        let db = StorageDb::open_and_migrate(tmp.path().join("state.db")).await?;
        let node_b_id = NodeId::new("node_b_headless");
        let now_ms = 1_764_470_000_000;

        // Persist a pending ChangeRequest on headless Node B.
        let req_id = ChangeReqId::new_ulid();
        let req_rec = ChangeRequestRecord {
            req_id: req_id.clone(),
            session_id: None,
            bot_id: None,
            target_package_id: "sample-plugin".to_owned(),
            rationale: "Remote-approved greeting upgrade".to_owned(),
            diff_text: "--- a/plugin.ts\n+++ b/plugin.ts\n@@ -1 +1 @@\n-hi\n+remote\n".to_owned(),
            permission_delta: serde_json::json!({
                "added_net": ["docs.rs"],
                "added_exec": []
            }),
            status: ChangeRequestStatus::Pending,
            reviewer_note: None,
            created_at_ms: now_ms,
            resolved_at_ms: None,
        };
        db.packages().insert_change_request(&req_rec).await?;
        let payload_sha = compute_change_request_payload_sha256(&req_rec)?;

        // Register both an AdminClient (Node A) and a non-admin PeerNode (Node C) in Node B's paired_peers.
        let admin_a =
            DeviceIdentity::generate(NodeId::new("client_mac_admin"), PeerRole::AdminClient)?;
        let peer_c = DeviceIdentity::generate(NodeId::new("node_c_worker"), PeerRole::PeerNode)?;

        let peers_store = PairedPeersStore::new(db.clone());
        peers_store
            .upsert_peer(&PairedPeerRecord {
                peer_id: admin_a.peer_id().clone(),
                role: PeerRole::AdminClient,
                ed25519_pubkey_hex: admin_a.ed25519_pubkey_hex(),
                cert_sha256_hex: admin_a.cert_sha256_hex().to_owned(),
                last_endpoint: None,
                paired_at_ms: now_ms,
            })
            .await?;
        peers_store
            .upsert_peer(&PairedPeerRecord {
                peer_id: peer_c.peer_id().clone(),
                role: PeerRole::PeerNode,
                ed25519_pubkey_hex: peer_c.ed25519_pubkey_hex(),
                cert_sha256_hex: peer_c.cert_sha256_hex().to_owned(),
                last_endpoint: None,
                paired_at_ms: now_ms,
            })
            .await?;

        let verifier = SignedApprovalVerifier::new(node_b_id.clone(), db.clone());

        // (a) Tampered payload_sha256 must fail deterministically.
        let tampered_env = SignedApprovalEnvelope::sign_with_identity(
            &admin_a,
            node_b_id.clone(),
            req_id.clone(),
            "0".repeat(64),
            true,
            Some("tampered".to_owned()),
            now_ms,
        );
        let err = verifier
            .verify_change_request(&tampered_env, now_ms)
            .await
            .expect_err("tampered payload_sha256 must be rejected");
        assert!(matches!(err, FederationError::ApprovalRejected(_)));

        // (b) Stale timestamp > 120s must fail deterministically.
        let stale_env = SignedApprovalEnvelope::sign_with_identity(
            &admin_a,
            node_b_id.clone(),
            req_id.clone(),
            payload_sha.clone(),
            true,
            None,
            now_ms - MAX_APPROVAL_SKEW_MS - 1,
        );
        let err = verifier
            .verify_change_request(&stale_env, now_ms)
            .await
            .expect_err("stale approval > 120s must be rejected");
        assert!(matches!(err, FederationError::ApprovalRejected(_)));

        // (c) Valid signature from a PeerNode (non-admin) must fail with UnauthorizedSignerRole.
        let non_admin_env = SignedApprovalEnvelope::sign_with_identity(
            &peer_c,
            node_b_id.clone(),
            req_id.clone(),
            payload_sha.clone(),
            true,
            None,
            now_ms,
        );
        let err = verifier
            .verify_change_request(&non_admin_env, now_ms)
            .await
            .expect_err("PeerNode role must be rejected");
        assert!(matches!(err, FederationError::UnauthorizedSignerRole(_)));

        // (d) Valid AdminClient signature succeeds and verifies exact ChangeRequestRecord!
        let valid_env = SignedApprovalEnvelope::sign_with_identity(
            &admin_a,
            node_b_id.clone(),
            req_id.clone(),
            payload_sha.clone(),
            true,
            Some("Approved from MacBook".to_owned()),
            now_ms,
        );
        let (verified_rec, signer) = verifier.verify_change_request(&valid_env, now_ms).await?;
        assert_eq!(verified_rec.req_id, req_id);
        assert_eq!(signer.peer_id, NodeId::new("client_mac_admin"));
        assert_eq!(signer.role, PeerRole::AdminClient);

        // (e) Replaying the exact same signed envelope is deterministically rejected!
        let replay_err = verifier
            .verify_and_record(&valid_env, &payload_sha, now_ms)
            .await
            .expect_err("replayed envelope must be rejected");
        assert!(matches!(replay_err, FederationError::ApprovalReplay { .. }));

        // Even with a fresh verifier instance (simulating daemon restart), SQLite replay protection blocks it.
        let restarted_verifier = SignedApprovalVerifier::new(node_b_id, db);
        let replay_after_restart = restarted_verifier
            .verify_and_record(&valid_env, &payload_sha, now_ms)
            .await
            .expect_err("persisted SQLite replay protection must block replay");
        assert!(matches!(
            replay_after_restart,
            FederationError::ApprovalReplay { .. }
        ));
        Ok(())
    }

    /// Review-3 OPS-TESTS-B: the freshness check runs before the signature check, on a
    /// timestamp from the network. An extreme value is refused; it must not overflow (a panic
    /// in a debug build, a wrapped skew that passes in a release build).
    #[tokio::test]
    async fn extreme_timestamps_are_refused_without_overflow() -> Result<()> {
        let tmp = TempDir::new()?;
        let db = StorageDb::open_and_migrate(tmp.path().join("state.db")).await?;
        let node = NodeId::new("node_b");
        let admin = DeviceIdentity::generate(NodeId::new("admin"), PeerRole::AdminClient)?;
        let verifier = SignedApprovalVerifier::new(node.clone(), db);
        let now_ms: i64 = 1_764_470_000_000;
        // `now - (now - 2^63)` is exactly 2^63: the skew that wraps to `i64::MIN`.
        for timestamp_ms in [i64::MIN, i64::MAX, now_ms.wrapping_sub(i64::MIN)] {
            let envelope = SignedApprovalEnvelope::sign_with_identity(
                &admin,
                node.clone(),
                ChangeReqId::new_ulid(),
                "a".repeat(64),
                true,
                None,
                timestamp_ms,
            );
            let err = verifier
                .verify_and_record(&envelope, &"a".repeat(64), now_ms)
                .await
                .expect_err("an extreme timestamp must be refused");
            assert!(
                matches!(&err, FederationError::ApprovalRejected(m) if m.contains("stale")),
                "{timestamp_ms}: {err}"
            );
        }
        Ok(())
    }
}
