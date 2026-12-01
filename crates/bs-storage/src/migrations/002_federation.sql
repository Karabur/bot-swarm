-- Federation tables (T8.4 pairing + SEC-S3 signed approvals).
--
-- Before this migration these tables were created ad hoc by
-- `PairedPeersStore::ensure_table` and `SignedApprovalVerifier::ensure_table`.
-- Every statement uses IF NOT EXISTS so databases that already created them
-- through that path upgrade to version 2 without error. Column definitions are
-- identical to the ad-hoc DDL.

CREATE TABLE IF NOT EXISTS paired_peers (
    peer_id TEXT PRIMARY KEY,
    role TEXT NOT NULL,
    ed25519_pubkey_hex TEXT NOT NULL,
    cert_sha256_hex TEXT NOT NULL,
    last_endpoint TEXT,
    paired_at_ms INTEGER NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_paired_peers_cert_sha256
    ON paired_peers (cert_sha256_hex);

CREATE TABLE IF NOT EXISTS consumed_signed_approvals (
    target_node_id TEXT NOT NULL,
    req_id TEXT NOT NULL,
    signer_id TEXT NOT NULL,
    verified_at_ms INTEGER NOT NULL,
    PRIMARY KEY (target_node_id, req_id)
);
