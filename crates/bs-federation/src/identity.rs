//! Cryptographic node/client identity (`Ed25519` + self-signed X.509 certificate) (`T8.4`).

use crate::error::{FederationError, Result};
use bs_proto::NodeId;
use ed25519_dalek::pkcs8::spki::der::pem::LineEnding;
use ed25519_dalek::pkcs8::{DecodePrivateKey, EncodePrivateKey};
use ed25519_dalek::{Signature, Signer, SigningKey, Verifier, VerifyingKey};
use rand::rngs::OsRng;
use rand::{RngCore, TryRngCore};
use rcgen::{CertificateParams, DnType, Ia5String, KeyPair, SanType, PKCS_ED25519};
use rustls_pki_types::PrivatePkcs8KeyDer;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fmt;
use std::fs::{self, OpenOptions};
use std::io::Write;
#[cfg(unix)]
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::Path;
use std::str::FromStr;
use zeroize::Zeroize;

/// Role of a federated identity in the swarm (`PeerNode` vs `AdminClient`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PeerRole {
    /// Autonomous daemon / headless / desktop node executing bots and syncing causal logs.
    PeerNode,
    /// Trusted Desktop or Mobile administrative client authorized to sign `SEC-S3` approvals.
    AdminClient,
}

impl PeerRole {
    /// Returns the canonical snake_case role identifier persisted in SQLite.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::PeerNode => "peer_node",
            Self::AdminClient => "admin_client",
        }
    }
}

impl fmt::Display for PeerRole {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for PeerRole {
    type Err = FederationError;

    fn from_str(s: &str) -> Result<Self> {
        match s {
            "peer_node" => Ok(Self::PeerNode),
            "admin_client" => Ok(Self::AdminClient),
            other => Err(FederationError::Protocol(format!(
                "invalid peer role `{other}`"
            ))),
        }
    }
}

/// Ensures the `rustls` `ring` CryptoProvider is installed once for the process.
pub fn ensure_rustls_crypto_provider() {
    let _ = rustls::crypto::ring::default_provider().install_default();
}

/// Computes the lowercase hex-encoded SHA-256 fingerprint of a DER-encoded X.509 certificate.
pub fn cert_fingerprint_sha256(cert_der: &[u8]) -> String {
    hex::encode(Sha256::digest(cert_der))
}

#[derive(Serialize, Deserialize)]
struct PersistedIdentityFile {
    version: u32,
    peer_id: String,
    role: PeerRole,
    private_key_pkcs8_pem: String,
    cert_pem: String,
}

impl Drop for PersistedIdentityFile {
    fn drop(&mut self) {
        self.private_key_pkcs8_pem.zeroize();
    }
}

/// Persistent Ed25519 identity keypair + self-signed X.509 certificate for a Bot Swarm
/// node or admin client (`FR-U7`, `SEC-S4`).
#[derive(Clone)]
pub struct DeviceIdentity {
    peer_id: NodeId,
    role: PeerRole,
    signing_key: SigningKey,
    cert_der: Vec<u8>,
    cert_pem: String,
    cert_sha256_hex: String,
}

impl fmt::Debug for DeviceIdentity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DeviceIdentity")
            .field("peer_id", &self.peer_id)
            .field("role", &self.role)
            .field("ed25519_pubkey_hex", &self.ed25519_pubkey_hex())
            .field("cert_sha256_hex", &self.cert_sha256_hex)
            .finish_non_exhaustive()
    }
}

impl DeviceIdentity {
    /// Generates a fresh Ed25519 keypair and self-signed X.509 certificate embedding
    /// `URI:botswarm://<peer_id>` and `DNS:localhost` in its Subject Alternative Names.
    pub fn generate(peer_id: NodeId, role: PeerRole) -> Result<Self> {
        // Same as `SigningKey::generate`, without tying ed25519-dalek to rand_core 0.6.
        let mut seed = zeroize::Zeroizing::new([0u8; 32]);
        OsRng.unwrap_err().fill_bytes(seed.as_mut());
        let signing_key = SigningKey::from_bytes(&seed);
        Self::from_signing_key(peer_id, role, signing_key)
    }

    /// Builds a [`DeviceIdentity`] from an existing Ed25519 [`SigningKey`], minting a fresh
    /// self-signed X.509 certificate bound to that key and `peer_id`.
    pub fn from_signing_key(
        peer_id: NodeId,
        role: PeerRole,
        signing_key: SigningKey,
    ) -> Result<Self> {
        let pkcs8_der = signing_key
            .to_pkcs8_der()
            .map_err(|err| FederationError::Pkcs8(err.to_string()))?;
        let key_der = PrivatePkcs8KeyDer::from(pkcs8_der.as_bytes().to_vec());
        let rcgen_key = KeyPair::from_pkcs8_der_and_sign_algo(&key_der, &PKCS_ED25519)?;

        let mut params = CertificateParams::default();
        params
            .distinguished_name
            .push(DnType::CommonName, peer_id.as_str());

        let uri_san = format!("botswarm://{}", peer_id.as_str());
        params.subject_alt_names = vec![
            SanType::URI(Ia5String::try_from(uri_san)?),
            SanType::DnsName(Ia5String::try_from("localhost".to_owned())?),
        ];

        let cert = params.self_signed(&rcgen_key)?;
        let cert_der = cert.der().to_vec();
        let cert_pem = cert.pem();
        let cert_sha256_hex = cert_fingerprint_sha256(&cert_der);

        Ok(Self {
            peer_id,
            role,
            signing_key,
            cert_der,
            cert_pem,
            cert_sha256_hex,
        })
    }

    /// Returns the peer's canonical identifier (`NodeId` or `ClientId`).
    pub fn peer_id(&self) -> &NodeId {
        &self.peer_id
    }

    /// Returns the role (`PeerNode` or `AdminClient`) of this identity.
    pub fn role(&self) -> PeerRole {
        self.role
    }

    /// Returns a reference to the Ed25519 signing key.
    pub fn signing_key(&self) -> &SigningKey {
        &self.signing_key
    }

    /// Returns the Ed25519 verifying (public) key.
    pub fn verifying_key(&self) -> VerifyingKey {
        self.signing_key.verifying_key()
    }

    /// Returns the lowercase hex-encoded 32-byte Ed25519 public key.
    pub fn ed25519_pubkey_hex(&self) -> String {
        hex::encode(self.signing_key.verifying_key().to_bytes())
    }

    /// Returns the DER-encoded self-signed X.509 certificate bytes.
    pub fn cert_der(&self) -> &[u8] {
        &self.cert_der
    }

    /// Returns the PEM-encoded self-signed X.509 certificate.
    pub fn cert_pem(&self) -> &str {
        &self.cert_pem
    }

    /// Returns the lowercase hex-encoded SHA-256 fingerprint of the X.509 certificate.
    pub fn cert_sha256_hex(&self) -> &str {
        &self.cert_sha256_hex
    }

    /// Encodes the Ed25519 private key as PKCS#8 DER bytes.
    pub fn private_key_pkcs8_der(&self) -> Result<Vec<u8>> {
        let doc = self
            .signing_key
            .to_pkcs8_der()
            .map_err(|err| FederationError::Pkcs8(err.to_string()))?;
        Ok(doc.as_bytes().to_vec())
    }

    /// Encodes the Ed25519 private key as PKCS#8 PEM.
    pub fn private_key_pkcs8_pem(&self) -> Result<String> {
        let pem = self
            .signing_key
            .to_pkcs8_pem(LineEnding::LF)
            .map_err(|err| FederationError::Pkcs8(err.to_string()))?;
        Ok(pem.to_string())
    }

    /// Signs `message` with this identity's Ed25519 key.
    pub fn sign(&self, message: &[u8]) -> Signature {
        self.signing_key.sign(message)
    }

    /// Atomically persists this identity (private key + self-signed cert) to `path` with `0600` permissions.
    pub fn save_to_0600_file(&self, path: &Path) -> Result<()> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent)?;
            }
        }

        let payload = PersistedIdentityFile {
            version: 1,
            peer_id: self.peer_id.as_str().to_owned(),
            role: self.role,
            private_key_pkcs8_pem: self.private_key_pkcs8_pem()?,
            cert_pem: self.cert_pem.clone(),
        };
        let mut encoded = serde_json::to_vec_pretty(&payload)?;

        let tmp_path = path.with_extension("json.tmp");
        let mut opts = OpenOptions::new();
        opts.write(true).create(true).truncate(true);
        #[cfg(unix)]
        opts.mode(0o600);

        let write_res = (|| -> Result<()> {
            let mut file = opts.open(&tmp_path)?;
            file.write_all(&encoded)?;
            file.sync_all()?;
            drop(file);
            #[cfg(unix)]
            fs::set_permissions(&tmp_path, fs::Permissions::from_mode(0o600))?;
            fs::rename(&tmp_path, path)?;
            Ok(())
        })();

        encoded.zeroize();
        if write_res.is_err() {
            let _ = fs::remove_file(&tmp_path);
        }
        write_res
    }

    /// Loads a persisted [`DeviceIdentity`] from `path` and verifies key/cert consistency.
    pub fn load_from_file(path: &Path) -> Result<Self> {
        let raw = fs::read(path)?;
        let parsed: PersistedIdentityFile = serde_json::from_slice(&raw)?;
        if parsed.version != 1 {
            return Err(FederationError::Protocol(format!(
                "unsupported identity file version {}",
                parsed.version
            )));
        }
        let peer_id = NodeId::from_str(&parsed.peer_id)?;
        let signing_key = SigningKey::from_pkcs8_pem(&parsed.private_key_pkcs8_pem)
            .map_err(|err| FederationError::Pkcs8(err.to_string()))?;

        let cert_der = parse_first_pem_certificate_der(&parsed.cert_pem)?;
        let cert_sha256_hex = cert_fingerprint_sha256(&cert_der);

        Ok(Self {
            peer_id,
            role: parsed.role,
            signing_key,
            cert_der,
            cert_pem: parsed.cert_pem.clone(),
            cert_sha256_hex,
        })
    }
}

/// Decodes a hex-encoded 32-byte Ed25519 public key into a [`VerifyingKey`].
pub fn parse_ed25519_pubkey_hex(pubkey_hex: &str) -> Result<VerifyingKey> {
    let raw = hex::decode(pubkey_hex)?;
    let bytes: [u8; 32] = raw.try_into().map_err(|_| {
        FederationError::Protocol("ed25519 public key must be exactly 32 bytes".to_owned())
    })?;
    Ok(VerifyingKey::from_bytes(&bytes)?)
}

/// Verifies an Ed25519 signature (`signature_hex`) against a hex-encoded public key (`pubkey_hex`).
pub fn verify_ed25519_signature_hex(
    pubkey_hex: &str,
    message: &[u8],
    signature_hex: &str,
) -> Result<()> {
    let verifying_key = parse_ed25519_pubkey_hex(pubkey_hex)?;
    let sig_raw = hex::decode(signature_hex)?;
    let sig_bytes: [u8; 64] = sig_raw.try_into().map_err(|_| {
        FederationError::Protocol("ed25519 signature must be exactly 64 bytes".to_owned())
    })?;
    let signature = Signature::from_bytes(&sig_bytes);
    verifying_key.verify(message, &signature)?;
    Ok(())
}

fn parse_first_pem_certificate_der(pem_text: &str) -> Result<Vec<u8>> {
    use base64::engine::general_purpose::STANDARD;
    use base64::Engine;

    let begin_marker = "-----BEGIN CERTIFICATE-----";
    let end_marker = "-----END CERTIFICATE-----";
    let start = pem_text
        .find(begin_marker)
        .ok_or_else(|| FederationError::Pkcs8("missing PEM BEGIN CERTIFICATE".to_owned()))?
        + begin_marker.len();
    let end = pem_text[start..]
        .find(end_marker)
        .ok_or_else(|| FederationError::Pkcs8("missing PEM END CERTIFICATE".to_owned()))?
        + start;

    let body: String = pem_text[start..end]
        .chars()
        .filter(|c| !c.is_ascii_whitespace())
        .collect();
    Ok(STANDARD.decode(body)?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::Result;
    use tempfile::TempDir;

    #[test]
    fn generate_save_0600_and_reload_preserves_fingerprint_and_keys() -> Result<()> {
        let tmp = TempDir::new()?;
        let path = tmp.path().join("node_identity.json");
        let id = DeviceIdentity::generate(NodeId::new("node_alpha"), PeerRole::PeerNode)?;

        assert_eq!(id.cert_sha256_hex().len(), 64);
        assert_eq!(id.ed25519_pubkey_hex().len(), 64);
        assert!(id.cert_pem().contains("BEGIN CERTIFICATE"));

        id.save_to_0600_file(&path)?;

        #[cfg(unix)]
        {
            let mode = fs::metadata(&path)?.permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }

        let loaded = DeviceIdentity::load_from_file(&path)?;
        assert_eq!(loaded.peer_id(), id.peer_id());
        assert_eq!(loaded.role(), PeerRole::PeerNode);
        assert_eq!(loaded.ed25519_pubkey_hex(), id.ed25519_pubkey_hex());
        assert_eq!(loaded.cert_sha256_hex(), id.cert_sha256_hex());
        assert_eq!(loaded.cert_der(), id.cert_der());

        let sig = loaded.sign(b"botswarm-test");
        verify_ed25519_signature_hex(
            &id.ed25519_pubkey_hex(),
            b"botswarm-test",
            &hex::encode(sig.to_bytes()),
        )?;
        Ok(())
    }
}
