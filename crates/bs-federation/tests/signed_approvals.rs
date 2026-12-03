//! Remote signed approvals (`SEC-S3`) through the public API (review-3 OPS-TESTS-B): the
//! freshness window, replay, the signer's key and role, and every signed field.

use anyhow::Result;
use bs_federation::{
    compute_change_request_payload_sha256, DeviceIdentity, FederationError, PairedPeerRecord,
    PairedPeersStore, PeerRole, SignedApprovalEnvelope, SignedApprovalVerifier,
    MAX_APPROVAL_SKEW_MS,
};
use bs_proto::{ChangeReqId, NodeId};
use bs_storage::{ChangeRequestRecord, ChangeRequestStatus, StorageDb};
use tempfile::TempDir;

const NOW_MS: i64 = 1_764_470_000_000;

struct Fixture {
    _dir: TempDir,
    db: StorageDb,
    node: NodeId,
    admin: DeviceIdentity,
    peer_node: DeviceIdentity,
    req: ChangeRequestRecord,
    sha: String,
}

async fn pin(db: &StorageDb, identity: &DeviceIdentity, role: PeerRole) -> Result<()> {
    PairedPeersStore::new(db.clone())
        .upsert_peer(&PairedPeerRecord {
            peer_id: identity.peer_id().clone(),
            role,
            ed25519_pubkey_hex: identity.ed25519_pubkey_hex(),
            cert_sha256_hex: identity.cert_sha256_hex().to_owned(),
            last_endpoint: None,
            paired_at_ms: NOW_MS,
        })
        .await?;
    Ok(())
}

async fn change_request(db: &StorageDb) -> Result<ChangeRequestRecord> {
    let req = ChangeRequestRecord {
        req_id: ChangeReqId::new_ulid(),
        session_id: None,
        bot_id: None,
        target_package_id: "sample-plugin".to_owned(),
        rationale: "greeting".to_owned(),
        diff_text: "-hi\n+hello\n".to_owned(),
        permission_delta: serde_json::json!({ "added_net": ["docs.rs"] }),
        status: ChangeRequestStatus::Pending,
        reviewer_note: None,
        created_at_ms: NOW_MS,
        resolved_at_ms: None,
    };
    db.packages().insert_change_request(&req).await?;
    Ok(req)
}

async fn fixture() -> Result<Fixture> {
    let dir = TempDir::new()?;
    let db = StorageDb::open_and_migrate(dir.path().join("state.db")).await?;
    let admin = DeviceIdentity::generate(NodeId::new("admin_mac"), PeerRole::AdminClient)?;
    let peer_node = DeviceIdentity::generate(NodeId::new("node_c"), PeerRole::PeerNode)?;
    pin(&db, &admin, PeerRole::AdminClient).await?;
    pin(&db, &peer_node, PeerRole::PeerNode).await?;
    let req = change_request(&db).await?;
    let sha = compute_change_request_payload_sha256(&req)?;
    Ok(Fixture {
        _dir: dir,
        db,
        node: NodeId::new("node_b"),
        admin,
        peer_node,
        req,
        sha,
    })
}

impl Fixture {
    fn verifier(&self) -> SignedApprovalVerifier {
        SignedApprovalVerifier::new(self.node.clone(), self.db.clone())
    }

    fn sign(&self, by: &DeviceIdentity, timestamp_ms: i64) -> SignedApprovalEnvelope {
        SignedApprovalEnvelope::sign_with_identity(
            by,
            self.node.clone(),
            self.req.req_id.clone(),
            self.sha.clone(),
            true,
            Some("ok".to_owned()),
            timestamp_ms,
        )
    }
}

fn rejected(result: Result<PairedPeerRecord, FederationError>) -> Result<FederationError> {
    match result {
        Err(err) => Ok(err),
        Ok(peer) => anyhow::bail!(
            "accepted an approval it must refuse (signer {})",
            peer.peer_id
        ),
    }
}

/// The window is inclusive on both sides: 120 s late or early passes, one more millisecond
/// does not.
#[tokio::test]
async fn the_freshness_window_holds_on_both_sides() -> Result<()> {
    let fx = fixture().await?;
    let verifier = fx.verifier();
    for skew in [MAX_APPROVAL_SKEW_MS + 1, -(MAX_APPROVAL_SKEW_MS + 1)] {
        let err = rejected(
            verifier
                .verify_and_record(&fx.sign(&fx.admin, NOW_MS + skew), &fx.sha, NOW_MS)
                .await,
        )?;
        assert!(
            matches!(&err, FederationError::ApprovalRejected(m) if m.contains("stale")),
            "{skew}: {err}"
        );
    }
    // Signed from a clock that runs 120 s ahead: still accepted.
    let signer = verifier
        .verify_and_record(
            &fx.sign(&fx.admin, NOW_MS + MAX_APPROVAL_SKEW_MS),
            &fx.sha,
            NOW_MS,
        )
        .await?;
    assert_eq!(signer.peer_id, *fx.admin.peer_id());

    // 120 s late, on another request: accepted too.
    let other = change_request(&fx.db).await?;
    let late = SignedApprovalEnvelope::sign_with_identity(
        &fx.admin,
        fx.node.clone(),
        other.req_id.clone(),
        compute_change_request_payload_sha256(&other)?,
        false,
        None,
        NOW_MS - MAX_APPROVAL_SKEW_MS,
    );
    let (record, _) = verifier.verify_change_request(&late, NOW_MS).await?;
    assert_eq!(record.req_id, other.req_id);

    // A tighter window, as a node may configure.
    let strict = SignedApprovalVerifier::with_max_skew_ms(fx.node.clone(), fx.db.clone(), 1_000);
    let third = change_request(&fx.db).await?;
    let envelope = SignedApprovalEnvelope::sign_with_identity(
        &fx.admin,
        fx.node.clone(),
        third.req_id.clone(),
        compute_change_request_payload_sha256(&third)?,
        true,
        None,
        NOW_MS - 1_001,
    );
    assert!(strict
        .verify_change_request(&envelope, NOW_MS)
        .await
        .is_err());
    Ok(())
}

/// One approval per request: a second envelope for the same request is a replay, even when
/// it is signed again with another time or note. A refused envelope consumes nothing.
#[tokio::test]
async fn a_request_is_approved_once_and_refusals_consume_nothing() -> Result<()> {
    let fx = fixture().await?;
    let verifier = fx.verifier();

    // Refused attempts first: wrong key, wrong role, wrong hash.
    let forger = DeviceIdentity::generate(fx.admin.peer_id().clone(), PeerRole::AdminClient)?;
    assert!(verifier
        .verify_and_record(&fx.sign(&forger, NOW_MS), &fx.sha, NOW_MS)
        .await
        .is_err());
    assert!(verifier
        .verify_and_record(&fx.sign(&fx.peer_node, NOW_MS), &fx.sha, NOW_MS)
        .await
        .is_err());
    assert!(verifier
        .verify_and_record(&fx.sign(&fx.admin, NOW_MS), &"f".repeat(64), NOW_MS)
        .await
        .is_err());

    // The real approval still goes through.
    let (record, signer) = verifier
        .verify_change_request(&fx.sign(&fx.admin, NOW_MS), NOW_MS)
        .await?;
    assert_eq!(record.req_id, fx.req.req_id);
    assert_eq!(signer.role, PeerRole::AdminClient);

    // A fresh signature over the same request is a replay too.
    let again = SignedApprovalEnvelope::sign_with_identity(
        &fx.admin,
        fx.node.clone(),
        fx.req.req_id.clone(),
        fx.sha.clone(),
        false,
        Some("changed my mind".to_owned()),
        NOW_MS + 5,
    );
    let err = rejected(
        verifier
            .verify_and_record(&again, &fx.sha, NOW_MS + 5)
            .await,
    )?;
    assert!(
        matches!(err, FederationError::ApprovalReplay { .. }),
        "{err}"
    );

    // Another admin client cannot approve it a second time either.
    let second_admin = DeviceIdentity::generate(NodeId::new("admin_ipad"), PeerRole::AdminClient)?;
    pin(&fx.db, &second_admin, PeerRole::AdminClient).await?;
    let err = rejected(
        fx.verifier()
            .verify_and_record(&fx.sign(&second_admin, NOW_MS), &fx.sha, NOW_MS)
            .await,
    )?;
    assert!(
        matches!(err, FederationError::ApprovalReplay { .. }),
        "{err}"
    );
    Ok(())
}

/// The signer must be pinned, with the admin-client role, and the signature must come from
/// its pinned key.
#[tokio::test]
async fn only_a_pinned_admin_client_key_signs() -> Result<()> {
    let fx = fixture().await?;
    let verifier = fx.verifier();

    // Wrong key: a device that claims the admin's id but has its own key.
    let forger = DeviceIdentity::generate(fx.admin.peer_id().clone(), PeerRole::AdminClient)?;
    let err = rejected(
        verifier
            .verify_and_record(&fx.sign(&forger, NOW_MS), &fx.sha, NOW_MS)
            .await,
    )?;
    assert!(matches!(err, FederationError::Ed25519(_)), "{err}");

    // Wrong role: a paired peer node, with its own valid key.
    let err = rejected(
        verifier
            .verify_and_record(&fx.sign(&fx.peer_node, NOW_MS), &fx.sha, NOW_MS)
            .await,
    )?;
    assert!(
        matches!(err, FederationError::UnauthorizedSignerRole(_)),
        "{err}"
    );

    // Not paired at all.
    let stranger = DeviceIdentity::generate(NodeId::new("stranger"), PeerRole::AdminClient)?;
    let err = rejected(
        verifier
            .verify_and_record(&fx.sign(&stranger, NOW_MS), &fx.sha, NOW_MS)
            .await,
    )?;
    assert!(matches!(err, FederationError::UnknownPeer(_)), "{err}");

    // An admin that is re-paired as a peer node loses the right to approve.
    pin(&fx.db, &fx.admin, PeerRole::PeerNode).await?;
    let err = rejected(
        verifier
            .verify_and_record(&fx.sign(&fx.admin, NOW_MS), &fx.sha, NOW_MS)
            .await,
    )?;
    assert!(
        matches!(err, FederationError::UnauthorizedSignerRole(_)),
        "{err}"
    );
    Ok(())
}

/// Every field is covered by the signature: a change after signing is refused. The target
/// node is checked first, so an approval for one node never consumes a request on another.
#[tokio::test]
async fn a_field_changed_after_signing_is_refused() -> Result<()> {
    let fx = fixture().await?;
    let verifier = fx.verifier();
    let signed = fx.sign(&fx.admin, NOW_MS);

    type Change = fn(&mut SignedApprovalEnvelope);
    let changes: [(&str, Change); 5] = [
        ("decision", |e| e.approved = !e.approved),
        ("note", |e| e.note = Some("rm -rf".to_owned())),
        ("no note", |e| e.note = None),
        ("time", |e| e.timestamp_ms += 1),
        ("request", |e| e.req_id = ChangeReqId::new_ulid()),
    ];
    for (what, change) in changes {
        let mut envelope = signed.clone();
        change(&mut envelope);
        let err = rejected(verifier.verify_and_record(&envelope, &fx.sha, NOW_MS).await)?;
        assert!(matches!(err, FederationError::Ed25519(_)), "{what}: {err}");
    }

    let mut other_node = signed.clone();
    other_node.target_node_id = NodeId::new("node_x");
    let err = rejected(
        verifier
            .verify_and_record(&other_node, &fx.sha, NOW_MS)
            .await,
    )?;
    assert!(
        matches!(&err, FederationError::ApprovalRejected(m) if m.contains("target_node_id")),
        "{err}"
    );

    // A malformed signature.
    let mut short = signed.clone();
    short.signature_hex = "ab".repeat(32);
    assert!(matches!(
        rejected(verifier.verify_and_record(&short, &fx.sha, NOW_MS).await)?,
        FederationError::ApprovalRejected(_)
    ));
    let mut not_hex = signed.clone();
    not_hex.signature_hex = "zz".repeat(64);
    assert!(matches!(
        rejected(verifier.verify_and_record(&not_hex, &fx.sha, NOW_MS).await)?,
        FederationError::Hex(_)
    ));

    // A changed stored request changes its hash: the old approval does not fit it.
    let mut edited = fx.req.clone();
    edited.diff_text.push_str("+evil\n");
    assert_ne!(compute_change_request_payload_sha256(&edited)?, fx.sha);

    // The hash compares without case, and the untouched envelope is accepted.
    verifier
        .verify_and_record(&signed, &fx.sha.to_ascii_uppercase(), NOW_MS)
        .await?;
    Ok(())
}
