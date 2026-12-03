//! Hardware-backed `AdminClient` Ed25519 identity and biometric approval gate (`T9.1`, `SEC-S3`, `SEC-S4`).

use bs_federation::{DeviceIdentity, FederationError, PeerRole, SignedApprovalEnvelope};
use bs_proto::{ChangeReqId, NodeId};
use ed25519_dalek::SigningKey;
use rand::rngs::OsRng;
use rand::{RngCore, TryRngCore};
use serde::{Deserialize, Serialize};
use std::fs::{self, OpenOptions};
use std::io::Write;
#[cfg(unix)]
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Mutex;
use thiserror::Error;
use ulid::Ulid;
use zeroize::{Zeroize, Zeroizing};

/// Unified error type for `bs-mobile` identity, biometric gating, and peer transport.
#[derive(Debug, Error)]
pub enum MobileError {
    /// Biometric / FaceID / TouchID user presence check failed or was cancelled.
    #[error("biometric verification rejected: {0}")]
    BiometricRejected(String),

    /// OS Keychain / Android Keystore / protected key file operation failed.
    #[error("secure keystore error: {0}")]
    KeyStore(String),

    /// Underlying federation pairing, TLS, or WebSocket error.
    #[error("federation error: {0}")]
    Federation(#[from] FederationError),

    /// Filesystem or network I/O error.
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),

    /// JSON serialization or deserialization error.
    #[error("json error: {0}")]
    Json(#[from] serde_json::Error),

    /// Target node has no active mTLS WebSocket session.
    #[error("node `{0}` is not connected")]
    NodeNotConnected(String),

    /// Unexpected RPC response or framing error.
    #[error("protocol error: {0}")]
    Protocol(String),

    /// The remote node received the request but failed to handle it.
    #[error("remote node error: {0}")]
    Remote(String),
}

/// Convenience result alias for `bs-mobile`.
pub type Result<T> = std::result::Result<T, MobileError>;

/// User-presence verification gate invoked immediately before signing `SEC-S3` approvals (`T9.1`).
pub trait BiometricAuthGate: Send + Sync {
    /// Verifies physical user presence (FaceID / BiometricPrompt) for `prompt`.
    fn verify_user_presence(&self, prompt: &str) -> Result<()>;
}

/// Platform biometric adapter. Meant for `LocalAuthentication` (iOS/macOS) and `BiometricPrompt`
/// (Android); today it only rejects an empty prompt and does not show a native prompt.
#[derive(Debug, Default)]
pub struct PlatformBiometricGate;

impl PlatformBiometricGate {
    /// Creates a new [`PlatformBiometricGate`].
    pub fn new() -> Self {
        Self
    }
}

impl BiometricAuthGate for PlatformBiometricGate {
    fn verify_user_presence(&self, prompt: &str) -> Result<()> {
        if prompt.trim().is_empty() {
            return Err(MobileError::BiometricRejected(
                "biometric prompt cannot be empty".to_owned(),
            ));
        }
        // No native LocalAuthentication / BiometricPrompt bridge exists yet, so this does not
        // ask for FaceID or a fingerprint: approvals are signed by the device key without a
        // biometric check (a declared gap, see docs/plan/09).
        tracing::debug!(prompt, "no platform biometric prompt; signing without one");
        Ok(())
    }
}

/// Deterministic biometric gate with atomic allow/deny toggle and call counter for unit & E2E tests.
#[derive(Debug)]
pub struct DeterministicBiometricGate {
    allow: AtomicBool,
    call_count: AtomicUsize,
    last_prompt: Mutex<Option<String>>,
}

impl DeterministicBiometricGate {
    /// Creates a [`DeterministicBiometricGate`] initially returning `allow`.
    pub fn new(allow: bool) -> Self {
        Self {
            allow: AtomicBool::new(allow),
            call_count: AtomicUsize::new(0),
            last_prompt: Mutex::new(None),
        }
    }

    /// Toggles whether subsequent `verify_user_presence` calls succeed or return `BiometricRejected`.
    pub fn set_allow(&self, allow: bool) {
        self.allow.store(allow, Ordering::SeqCst);
    }

    /// Returns the total number of times `verify_user_presence` was invoked.
    pub fn call_count(&self) -> usize {
        self.call_count.load(Ordering::SeqCst)
    }

    /// Returns the most recent prompt string passed to `verify_user_presence`.
    pub fn last_prompt(&self) -> Option<String> {
        self.last_prompt
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    }
}

impl BiometricAuthGate for DeterministicBiometricGate {
    fn verify_user_presence(&self, prompt: &str) -> Result<()> {
        self.call_count.fetch_add(1, Ordering::SeqCst);
        {
            let mut guard = self.last_prompt.lock().unwrap_or_else(|p| p.into_inner());
            *guard = Some(prompt.to_owned());
        }
        if self.allow.load(Ordering::SeqCst) {
            Ok(())
        } else {
            Err(MobileError::BiometricRejected(
                "user cancelled or failed biometric check".to_owned(),
            ))
        }
    }
}

/// Hardware/OS-backed storage abstraction for the mobile `AdminClient` Ed25519 seed (`SEC-S4`).
pub trait MobileSecureKeyStore: Send + Sync {
    /// Loads `(client_id, seed_32)` if already provisioned.
    fn load_seed(&self) -> Result<Option<(NodeId, Zeroizing<[u8; 32]>)>>;

    /// Persists `(client_id, seed_32)` securely.
    fn store_seed(&self, client_id: &NodeId, seed: &Zeroizing<[u8; 32]>) -> Result<()>;
}

#[derive(Serialize, Deserialize)]
struct StoredSeedPayload {
    version: u32,
    client_id: String,
    seed_hex: String,
}

impl Drop for StoredSeedPayload {
    fn drop(&mut self) {
        self.seed_hex.zeroize();
    }
}

/// Apple Keychain-backed store (generic password item, `security-framework`).
#[derive(Debug, Clone)]
pub struct OsKeychainKeyStore {
    service: String,
    account: String,
}

impl OsKeychainKeyStore {
    /// Creates an [`OsKeychainKeyStore`] entry for `(service, account)`.
    pub fn new(service: impl Into<String>, account: impl Into<String>) -> Self {
        Self {
            service: service.into(),
            account: account.into(),
        }
    }
}

impl Default for OsKeychainKeyStore {
    fn default() -> Self {
        Self::new("dev.botswarm.mobile", "admin_client_ed25519_seed")
    }
}

impl MobileSecureKeyStore for OsKeychainKeyStore {
    #[cfg(target_vendor = "apple")]
    fn load_seed(&self) -> Result<Option<(NodeId, Zeroizing<[u8; 32]>)>> {
        /// `errSecItemNotFound`.
        const ERR_SEC_ITEM_NOT_FOUND: i32 = -25300;
        match security_framework::passwords::get_generic_password(&self.service, &self.account) {
            Ok(raw) => {
                let raw = Zeroizing::new(raw);
                let text = std::str::from_utf8(&raw)
                    .map_err(|_| MobileError::KeyStore("Keychain seed is not UTF-8".to_owned()))?;
                decode_stored_seed(text).map(Some)
            }
            Err(err) if err.code() == ERR_SEC_ITEM_NOT_FOUND => Ok(None),
            Err(err) => Err(MobileError::KeyStore(err.to_string())),
        }
    }

    #[cfg(target_vendor = "apple")]
    fn store_seed(&self, client_id: &NodeId, seed: &Zeroizing<[u8; 32]>) -> Result<()> {
        let encoded = encode_stored_seed(client_id, seed)?;
        security_framework::passwords::set_generic_password(
            &self.service,
            &self.account,
            encoded.as_bytes(),
        )
        .map_err(|e| MobileError::KeyStore(e.to_string()))
    }

    // No OS keychain backend off Apple platforms: the caller falls back to the `0600` file
    // keystore instead of keeping the seed only in memory.
    #[cfg(not(target_vendor = "apple"))]
    fn load_seed(&self) -> Result<Option<(NodeId, Zeroizing<[u8; 32]>)>> {
        Err(MobileError::KeyStore(
            "no OS keychain on this platform".to_owned(),
        ))
    }

    #[cfg(not(target_vendor = "apple"))]
    fn store_seed(&self, _client_id: &NodeId, _seed: &Zeroizing<[u8; 32]>) -> Result<()> {
        Err(MobileError::KeyStore(
            "no OS keychain on this platform".to_owned(),
        ))
    }
}

/// `0600` file-backed keystore for deterministic CI, sandboxed tests, and local desktop dev.
#[derive(Debug, Clone)]
pub struct FileProtectedKeyStore {
    path: PathBuf,
}

impl FileProtectedKeyStore {
    /// Creates a [`FileProtectedKeyStore`] storing the seed at `path`.
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    /// Returns the underlying key file path.
    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl MobileSecureKeyStore for FileProtectedKeyStore {
    fn load_seed(&self) -> Result<Option<(NodeId, Zeroizing<[u8; 32]>)>> {
        if !self.path.exists() {
            return Ok(None);
        }
        let raw = Zeroizing::new(fs::read_to_string(&self.path)?);
        decode_stored_seed(raw.as_str()).map(Some)
    }

    fn store_seed(&self, client_id: &NodeId, seed: &Zeroizing<[u8; 32]>) -> Result<()> {
        if let Some(parent) = self.path.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent)?;
            }
        }
        let encoded = encode_stored_seed(client_id, seed)?;
        let tmp_path = self.path.with_extension("json.tmp");
        let mut opts = OpenOptions::new();
        opts.write(true).create(true).truncate(true);
        #[cfg(unix)]
        opts.mode(0o600);

        let mut file = opts.open(&tmp_path)?;
        file.write_all(encoded.as_bytes())?;
        file.sync_all()?;
        drop(file);
        #[cfg(unix)]
        fs::set_permissions(&tmp_path, fs::Permissions::from_mode(0o600))?;
        fs::rename(&tmp_path, &self.path)?;
        Ok(())
    }
}

fn encode_stored_seed(client_id: &NodeId, seed: &Zeroizing<[u8; 32]>) -> Result<Zeroizing<String>> {
    let payload = StoredSeedPayload {
        version: 1,
        client_id: client_id.as_str().to_owned(),
        seed_hex: hex::encode(seed.as_ref()),
    };
    Ok(Zeroizing::new(serde_json::to_string_pretty(&payload)?))
}

fn decode_stored_seed(raw: &str) -> Result<(NodeId, Zeroizing<[u8; 32]>)> {
    let payload: StoredSeedPayload = serde_json::from_str(raw)?;
    if payload.version != 1 {
        return Err(MobileError::KeyStore(format!(
            "unsupported mobile identity version {}",
            payload.version
        )));
    }
    let client_id = payload
        .client_id
        .parse::<NodeId>()
        .map_err(|e| MobileError::KeyStore(e.to_string()))?;
    let bytes = Zeroizing::new(
        hex::decode(&payload.seed_hex).map_err(|e| MobileError::KeyStore(e.to_string()))?,
    );
    let seed_arr: [u8; 32] = bytes
        .as_slice()
        .try_into()
        .map_err(|_| MobileError::KeyStore("invalid 32-byte Ed25519 seed length".to_owned()))?;
    Ok((client_id, Zeroizing::new(seed_arr)))
}

/// Mobile device cryptographic identity (`PeerRole::AdminClient`) with biometric-gated `SEC-S3` signing.
#[derive(Debug, Clone)]
pub struct MobileAdminIdentity {
    identity: DeviceIdentity,
}

impl MobileAdminIdentity {
    /// Loads the existing `AdminClient` Ed25519 key from `store` or provisions a new one.
    pub fn load_or_create(store: &dyn MobileSecureKeyStore) -> Result<Self> {
        let (client_id, seed) = match store.load_seed()? {
            Some(existing) => existing,
            None => {
                let client_id =
                    NodeId::new(format!("client_{}", Ulid::new().to_string().to_lowercase()));
                let mut seed = Zeroizing::new([0u8; 32]);
                OsRng.unwrap_err().fill_bytes(seed.as_mut());
                store.store_seed(&client_id, &seed)?;
                (client_id, seed)
            }
        };

        let signing_key = SigningKey::from_bytes(&seed);
        let identity =
            DeviceIdentity::from_signing_key(client_id, PeerRole::AdminClient, signing_key)?;
        Ok(Self { identity })
    }

    /// Returns the underlying `AdminClient` [`DeviceIdentity`] used for pairing and mTLS auth.
    pub fn device_identity(&self) -> &DeviceIdentity {
        &self.identity
    }

    /// Returns this mobile client's canonical [`NodeId`].
    pub fn client_id(&self) -> &NodeId {
        self.identity.peer_id()
    }

    /// Verifies biometric user presence BEFORE signing a [`SignedApprovalEnvelope`] (`SEC-S3`).
    #[allow(clippy::too_many_arguments)]
    pub fn sign_approval(
        &self,
        biometric: &dyn BiometricAuthGate,
        target_node_id: NodeId,
        req_id: ChangeReqId,
        payload_sha256: String,
        approved: bool,
        note: Option<String>,
        timestamp_ms: i64,
    ) -> Result<SignedApprovalEnvelope> {
        let action_label = if approved { "Approve" } else { "Reject" };
        let prompt = format!("{action_label} change request {req_id} on node {target_node_id}");
        biometric.verify_user_presence(&prompt)?;

        Ok(SignedApprovalEnvelope::sign_with_identity(
            &self.identity,
            target_node_id,
            req_id,
            payload_sha256,
            approved,
            note,
            timestamp_ms,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn mobile_identity_persists_seed_and_requires_biometric_before_signing() -> anyhow::Result<()> {
        let tmp = TempDir::new()?;
        let store = FileProtectedKeyStore::new(tmp.path().join("admin_seed.json"));

        let first = MobileAdminIdentity::load_or_create(&store)?;
        let second = MobileAdminIdentity::load_or_create(&store)?;
        assert_eq!(first.client_id(), second.client_id());
        assert_eq!(
            first.device_identity().ed25519_pubkey_hex(),
            second.device_identity().ed25519_pubkey_hex()
        );

        let gate = DeterministicBiometricGate::new(false);
        let err = first
            .sign_approval(
                &gate,
                NodeId::new("node_alpha"),
                ChangeReqId::new_ulid(),
                "abcd".repeat(16),
                true,
                Some("ship it".to_owned()),
                1_764_470_000_000,
            )
            .expect_err("biometric rejection must block signing");
        assert!(matches!(err, MobileError::BiometricRejected(_)));
        assert_eq!(gate.call_count(), 1);

        gate.set_allow(true);
        let env = first.sign_approval(
            &gate,
            NodeId::new("node_alpha"),
            ChangeReqId::new_ulid(),
            "abcd".repeat(16),
            true,
            None,
            1_764_470_000_000,
        )?;
        assert_eq!(&env.signer_id, first.client_id());
        assert_eq!(gate.call_count(), 2);
        Ok(())
    }
}
