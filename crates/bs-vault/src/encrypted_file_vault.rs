//! Encrypted headless disk vault backed by `Argon2id` + `XChaCha20Poly1305` (`SEC-U3`).
//!
//! Stores secrets encrypted at `<vault_dir>/vault.enc` (`0600` permissions, atomic rename).
//! On daemon boot, starts in [`VaultLockState::Locked`] unless opt-in `systemd-creds`
//! (`CREDENTIALS_DIRECTORY/bs_vault_key`) is present, keeping the decrypted master key
//! and plaintext secrets strictly in zeroized RAM while unlocked.

use crate::store::{validate_secret_name, SecretStore, VaultError};
use argon2::{Algorithm, Argon2, Params, Version};
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use base64::Engine;
use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{XChaCha20Poly1305, XNonce};
use rand::rngs::OsRng;
use rand::RngCore;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::fs::{self, OpenOptions};
use std::io::Write;
#[cfg(unix)]
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::RwLock;
use zeroize::{Zeroize, Zeroizing};

/// Default filename for the encrypted vault payload inside the vault directory.
pub const VAULT_FILE_NAME: &str = "vault.enc";

/// Credential filename read from `CREDENTIALS_DIRECTORY` for unattended `systemd-creds` unseal.
pub const SYSTEMD_CRED_KEY_NAME: &str = "bs_vault_key";

const VAULT_FORMAT_VERSION: u32 = 1;
const VAULT_CANARY: &str = "dev.botswarm.vault.v1";
const SALT_LEN: usize = 16;
const NONCE_LEN: usize = 24;
const KEY_LEN: usize = 32;

const DEFAULT_ARGON2_M_COST_KIB: u32 = 19_456;
const DEFAULT_ARGON2_T_COST: u32 = 2;
const DEFAULT_ARGON2_P_COST: u32 = 1;

/// Lifecycle lock state of an [`EncryptedFileVault`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VaultLockState {
    /// No `vault.enc` exists on disk yet; [`EncryptedFileVault::initialize_with_passphrase`] must run first.
    Uninitialized,
    /// `vault.enc` exists on disk, and no master key or plaintext secrets are present in RAM.
    Locked,
    /// Master key and decrypted secrets are unlocked in zeroized RAM.
    Unlocked,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct KdfParamsJson {
    algorithm: String,
    m_cost_kib: u32,
    t_cost: u32,
    p_cost: u32,
}

impl Default for KdfParamsJson {
    fn default() -> Self {
        Self {
            algorithm: "argon2id".to_owned(),
            m_cost_kib: DEFAULT_ARGON2_M_COST_KIB,
            t_cost: DEFAULT_ARGON2_T_COST,
            p_cost: DEFAULT_ARGON2_P_COST,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct EncryptedVaultFile {
    version: u32,
    salt_b64: String,
    nonce_b64: String,
    kdf: KdfParamsJson,
    ciphertext_b64: String,
}

#[derive(Serialize, Deserialize)]
struct DecryptedVaultPayload {
    canary: String,
    secrets: BTreeMap<String, String>,
}

impl Drop for DecryptedVaultPayload {
    fn drop(&mut self) {
        self.canary.zeroize();
        for val in self.secrets.values_mut() {
            val.zeroize();
        }
    }
}

enum InnerState {
    Uninitialized,
    Locked,
    Unlocked {
        master_key: Zeroizing<[u8; KEY_LEN]>,
        salt: [u8; SALT_LEN],
        kdf: KdfParamsJson,
        secrets: HashMap<String, Zeroizing<String>>,
    },
}

impl Drop for InnerState {
    fn drop(&mut self) {
        self.wipe_in_place();
    }
}

impl InnerState {
    fn wipe_in_place(&mut self) {
        if let InnerState::Unlocked {
            master_key,
            secrets,
            ..
        } = self
        {
            master_key.zeroize();
            for (_, mut val) in secrets.drain() {
                val.zeroize();
            }
        }
    }

    fn wipe_unlocked_to(&mut self, next: InnerState) {
        self.wipe_in_place();
        *self = next;
    }
}

/// Encrypted headless disk vault storing secrets in `vault.enc` (`Argon2id` + `XChaCha20Poly1305`).
pub struct EncryptedFileVault {
    vault_file: PathBuf,
    state: RwLock<InnerState>,
}

impl EncryptedFileVault {
    /// Opens an [`EncryptedFileVault`] at `vault_path` (either `<vault_dir>` or `<vault_dir>/vault.enc`).
    ///
    /// Checks the `CREDENTIALS_DIRECTORY` environment variable for `bs_vault_key` (`systemd-creds`)
    /// to auto-unseal unattended if `vault.enc` exists; otherwise starts in [`VaultLockState::Locked`]
    /// (or [`VaultLockState::Uninitialized`] if `vault.enc` does not exist yet).
    pub fn open(vault_path: impl AsRef<Path>) -> Result<Self, VaultError> {
        let env_cred_dir = std::env::var_os("CREDENTIALS_DIRECTORY").map(PathBuf::from);
        Self::open_with_systemd_cred_dir(vault_path, env_cred_dir.as_deref())
    }

    /// Opens an [`EncryptedFileVault`] with an explicit optional `systemd-creds` directory.
    ///
    /// Prefer this constructor in deterministic unit tests so process-global environment
    /// variables are never mutated.
    pub fn open_with_systemd_cred_dir(
        vault_path: impl AsRef<Path>,
        systemd_cred_dir: Option<&Path>,
    ) -> Result<Self, VaultError> {
        let vault_file = resolve_vault_file_path(vault_path.as_ref());
        let exists = vault_file.exists();
        let initial_state = if exists {
            InnerState::Locked
        } else {
            InnerState::Uninitialized
        };

        let vault = Self {
            vault_file,
            state: RwLock::new(initial_state),
        };

        if exists {
            if let Some(cred_dir) = systemd_cred_dir {
                let cred_file = cred_dir.join(SYSTEMD_CRED_KEY_NAME);
                if cred_file.is_file() {
                    let raw = fs::read_to_string(&cred_file).map_err(|err| {
                        VaultError::Backend(format!(
                            "failed to read systemd credential {}: {err}",
                            cred_file.display()
                        ))
                    })?;
                    let key = Zeroizing::new(raw.trim_end_matches(['\r', '\n']).to_owned());
                    drop(raw);
                    vault.unseal(key.as_str())?;
                    tracing::info!(
                        vault_file = %vault.vault_file.display(),
                        "unsealed encrypted vault via systemd-creds"
                    );
                }
            }
        }

        Ok(vault)
    }

    /// Returns the resolved path to `vault.enc`.
    pub fn vault_file_path(&self) -> &Path {
        &self.vault_file
    }

    /// Returns the current [`VaultLockState`].
    pub fn lock_state(&self) -> Result<VaultLockState, VaultError> {
        let guard = self.state.read().map_err(|_| VaultError::LockPoisoned)?;
        Ok(match &*guard {
            InnerState::Uninitialized => VaultLockState::Uninitialized,
            InnerState::Locked => VaultLockState::Locked,
            InnerState::Unlocked { .. } => VaultLockState::Unlocked,
        })
    }

    /// Initializes a new encrypted vault on disk protected by `passphrase` and transitions to `Unlocked`.
    pub fn initialize_with_passphrase(&self, passphrase: &str) -> Result<(), VaultError> {
        if passphrase.is_empty() {
            return Err(VaultError::InvalidUnsealKey);
        }

        let mut guard = self.state.write().map_err(|_| VaultError::LockPoisoned)?;
        if !matches!(&*guard, InnerState::Uninitialized) || self.vault_file.exists() {
            return Err(VaultError::VaultAlreadyInitialized);
        }

        let mut salt = [0u8; SALT_LEN];
        OsRng.fill_bytes(&mut salt);
        let kdf = KdfParamsJson::default();
        let master_key = derive_key_argon2id(passphrase, &salt, &kdf)?;
        let empty_secrets: HashMap<String, Zeroizing<String>> = HashMap::new();

        write_encrypted_vault_atomic(&self.vault_file, &master_key, &salt, &kdf, &empty_secrets)?;

        *guard = InnerState::Unlocked {
            master_key,
            salt,
            kdf,
            secrets: empty_secrets,
        };
        tracing::info!(vault_file = %self.vault_file.display(), "initialized encrypted disk vault");
        Ok(())
    }

    /// Verifies `passphrase` against `vault.enc` via `Argon2id` + AEAD decryption and unlocks in RAM.
    ///
    /// Leaves the vault unchanged in [`VaultLockState::Locked`] if `passphrase` is invalid.
    pub fn unseal(&self, passphrase: &str) -> Result<(), VaultError> {
        if passphrase.is_empty() {
            return Err(VaultError::InvalidUnsealKey);
        }

        let mut guard = self.state.write().map_err(|_| VaultError::LockPoisoned)?;
        if matches!(&*guard, InnerState::Uninitialized) || !self.vault_file.exists() {
            return Err(VaultError::VaultUninitialized);
        }

        let disk_bytes = fs::read(&self.vault_file).map_err(|err| {
            VaultError::Backend(format!(
                "failed to read vault file {}: {err}",
                self.vault_file.display()
            ))
        })?;

        let header: EncryptedVaultFile = serde_json::from_slice(&disk_bytes)
            .map_err(|err| VaultError::Backend(format!("corrupt vault header: {err}")))?;
        if header.version != VAULT_FORMAT_VERSION {
            return Err(VaultError::Backend(format!(
                "unsupported vault format version {}",
                header.version
            )));
        }
        if !header.kdf.algorithm.eq_ignore_ascii_case("argon2id") {
            return Err(VaultError::Backend(format!(
                "unsupported vault KDF algorithm {}",
                header.kdf.algorithm
            )));
        }

        let salt_vec = BASE64_STANDARD
            .decode(&header.salt_b64)
            .map_err(|err| VaultError::Backend(format!("corrupt vault salt: {err}")))?;
        let salt: [u8; SALT_LEN] = salt_vec
            .try_into()
            .map_err(|_| VaultError::Backend("invalid vault salt length".to_owned()))?;

        let nonce_vec = BASE64_STANDARD
            .decode(&header.nonce_b64)
            .map_err(|err| VaultError::Backend(format!("corrupt vault nonce: {err}")))?;
        let nonce_bytes: [u8; NONCE_LEN] = nonce_vec
            .try_into()
            .map_err(|_| VaultError::Backend("invalid vault nonce length".to_owned()))?;

        let ciphertext = BASE64_STANDARD
            .decode(&header.ciphertext_b64)
            .map_err(|err| VaultError::Backend(format!("corrupt vault ciphertext: {err}")))?;

        let master_key = derive_key_argon2id(passphrase, &salt, &header.kdf)?;
        let aad = build_aad(header.version, &header.salt_b64, &header.kdf);

        let cipher = XChaCha20Poly1305::new(master_key.as_ref().into());
        let nonce = XNonce::from_slice(&nonce_bytes);
        let plaintext = Zeroizing::new(
            cipher
                .decrypt(
                    nonce,
                    Payload {
                        msg: &ciphertext,
                        aad: aad.as_bytes(),
                    },
                )
                .map_err(|_| VaultError::InvalidUnsealKey)?,
        );

        let payload: DecryptedVaultPayload = serde_json::from_slice(plaintext.as_slice())
            .map_err(|_| VaultError::InvalidUnsealKey)?;
        if payload.canary != VAULT_CANARY {
            return Err(VaultError::InvalidUnsealKey);
        }

        let mut ram_secrets = HashMap::with_capacity(payload.secrets.len());
        for (name, value) in &payload.secrets {
            ram_secrets.insert(name.clone(), Zeroizing::new(value.clone()));
        }

        guard.wipe_unlocked_to(InnerState::Unlocked {
            master_key,
            salt,
            kdf: header.kdf,
            secrets: ram_secrets,
        });

        tracing::info!(vault_file = %self.vault_file.display(), "unsealed encrypted disk vault");
        Ok(())
    }

    /// Wipes the in-memory master key and decrypted secrets, returning to [`VaultLockState::Locked`].
    pub fn lock(&self) {
        if let Ok(mut guard) = self.state.write() {
            if !matches!(&*guard, InnerState::Uninitialized) {
                guard.wipe_unlocked_to(InnerState::Locked);
                tracing::info!(vault_file = %self.vault_file.display(), "locked encrypted disk vault");
            }
        }
    }
}

impl SecretStore for EncryptedFileVault {
    fn put_secret(&self, name: &str, value: Zeroizing<String>) -> Result<(), VaultError> {
        validate_secret_name(name)?;
        let mut guard = self.state.write().map_err(|_| VaultError::LockPoisoned)?;
        let InnerState::Unlocked {
            master_key,
            salt,
            kdf,
            secrets,
        } = &mut *guard
        else {
            return Err(match &*guard {
                InnerState::Uninitialized => VaultError::VaultUninitialized,
                InnerState::Locked | InnerState::Unlocked { .. } => VaultError::VaultLocked,
            });
        };

        let previous = secrets.insert(name.to_owned(), value);
        if let Err(err) = write_encrypted_vault_atomic(&self.vault_file, master_key, salt, kdf, secrets)
        {
            // Roll back RAM state so RAM and disk stay consistent if disk write fails.
            match previous {
                Some(old) => {
                    secrets.insert(name.to_owned(), old);
                }
                None => {
                    secrets.remove(name);
                }
            }
            return Err(err);
        }
        Ok(())
    }

    fn get_secret(&self, name: &str) -> Result<Zeroizing<String>, VaultError> {
        let guard = self.state.read().map_err(|_| VaultError::LockPoisoned)?;
        let InnerState::Unlocked { secrets, .. } = &*guard else {
            return Err(match &*guard {
                InnerState::Uninitialized => VaultError::VaultUninitialized,
                InnerState::Locked | InnerState::Unlocked { .. } => VaultError::VaultLocked,
            });
        };
        secrets
            .get(name)
            .cloned()
            .ok_or_else(|| VaultError::SecretNotFound(name.to_owned()))
    }

    fn delete_secret(&self, name: &str) -> Result<(), VaultError> {
        let mut guard = self.state.write().map_err(|_| VaultError::LockPoisoned)?;
        let InnerState::Unlocked {
            master_key,
            salt,
            kdf,
            secrets,
        } = &mut *guard
        else {
            return Err(match &*guard {
                InnerState::Uninitialized => VaultError::VaultUninitialized,
                InnerState::Locked | InnerState::Unlocked { .. } => VaultError::VaultLocked,
            });
        };

        let removed = secrets
            .remove(name)
            .ok_or_else(|| VaultError::SecretNotFound(name.to_owned()))?;
        if let Err(err) = write_encrypted_vault_atomic(&self.vault_file, master_key, salt, kdf, secrets)
        {
            secrets.insert(name.to_owned(), removed);
            return Err(err);
        }
        Ok(())
    }

    fn list_secret_names(&self) -> Result<Vec<String>, VaultError> {
        let guard = self.state.read().map_err(|_| VaultError::LockPoisoned)?;
        let InnerState::Unlocked { secrets, .. } = &*guard else {
            return Err(match &*guard {
                InnerState::Uninitialized => VaultError::VaultUninitialized,
                InnerState::Locked | InnerState::Unlocked { .. } => VaultError::VaultLocked,
            });
        };
        let mut names: Vec<String> = secrets.keys().cloned().collect();
        names.sort();
        Ok(names)
    }

    fn is_locked(&self) -> bool {
        match self.state.read() {
            Ok(guard) => !matches!(&*guard, InnerState::Unlocked { .. }),
            Err(_) => true,
        }
    }
}

fn resolve_vault_file_path(path: &Path) -> PathBuf {
    if path.extension().is_some_and(|ext| ext == "enc") {
        path.to_path_buf()
    } else {
        path.join(VAULT_FILE_NAME)
    }
}

fn derive_key_argon2id(
    passphrase: &str,
    salt: &[u8; SALT_LEN],
    kdf: &KdfParamsJson,
) -> Result<Zeroizing<[u8; KEY_LEN]>, VaultError> {
    let params = Params::new(kdf.m_cost_kib, kdf.t_cost, kdf.p_cost, Some(KEY_LEN))
        .map_err(|err| VaultError::Backend(format!("invalid Argon2id params: {err}")))?;
    let argon2 = Argon2::new(Algorithm::Argon2id, Version::V0x13, params);
    let mut key = Zeroizing::new([0u8; KEY_LEN]);
    argon2
        .hash_password_into(passphrase.as_bytes(), salt, key.as_mut())
        .map_err(|err| VaultError::Backend(format!("Argon2id key derivation failed: {err}")))?;
    Ok(key)
}

fn build_aad(version: u32, salt_b64: &str, kdf: &KdfParamsJson) -> String {
    format!(
        "v{version}:{salt_b64}:{}:{}:{}:{}",
        kdf.algorithm, kdf.m_cost_kib, kdf.t_cost, kdf.p_cost
    )
}

fn write_encrypted_vault_atomic(
    vault_file: &Path,
    master_key: &Zeroizing<[u8; KEY_LEN]>,
    salt: &[u8; SALT_LEN],
    kdf: &KdfParamsJson,
    secrets: &HashMap<String, Zeroizing<String>>,
) -> Result<(), VaultError> {
    if let Some(parent) = vault_file.parent() {
        fs::create_dir_all(parent).map_err(|err| {
            VaultError::Backend(format!(
                "failed to create vault directory {}: {err}",
                parent.display()
            ))
        })?;
    }

    let mut nonce_bytes = [0u8; NONCE_LEN];
    OsRng.fill_bytes(&mut nonce_bytes);

    let mut secret_map = BTreeMap::new();
    for (name, val) in secrets {
        secret_map.insert(name.clone(), val.as_str().to_owned());
    }
    let payload = DecryptedVaultPayload {
        canary: VAULT_CANARY.to_owned(),
        secrets: secret_map,
    };
    let plaintext = Zeroizing::new(
        serde_json::to_vec(&payload)
            .map_err(|err| VaultError::Backend(format!("failed to serialize vault payload: {err}")))?,
    );

    let salt_b64 = BASE64_STANDARD.encode(salt);
    let nonce_b64 = BASE64_STANDARD.encode(nonce_bytes);
    let aad = build_aad(VAULT_FORMAT_VERSION, &salt_b64, kdf);

    let cipher = XChaCha20Poly1305::new(master_key.as_ref().into());
    let nonce = XNonce::from_slice(&nonce_bytes);
    let ciphertext = cipher
        .encrypt(
            nonce,
            Payload {
                msg: plaintext.as_slice(),
                aad: aad.as_bytes(),
            },
        )
        .map_err(|err| VaultError::Backend(format!("vault AEAD encryption failed: {err}")))?;

    let envelope = EncryptedVaultFile {
        version: VAULT_FORMAT_VERSION,
        salt_b64,
        nonce_b64,
        kdf: kdf.clone(),
        ciphertext_b64: BASE64_STANDARD.encode(&ciphertext),
    };
    let encoded = serde_json::to_vec_pretty(&envelope)
        .map_err(|err| VaultError::Backend(format!("failed to serialize vault header: {err}")))?;

    let tmp_path = vault_file.with_extension("enc.tmp");
    let mut opts = OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    opts.mode(0o600);

    let mut file = opts.open(&tmp_path).map_err(|err| {
        VaultError::Backend(format!(
            "failed to open temp vault file {}: {err}",
            tmp_path.display()
        ))
    })?;
    file.write_all(&encoded).map_err(|err| {
        VaultError::Backend(format!(
            "failed to write temp vault file {}: {err}",
            tmp_path.display()
        ))
    })?;
    file.sync_all().map_err(|err| {
        VaultError::Backend(format!(
            "failed to sync temp vault file {}: {err}",
            tmp_path.display()
        ))
    })?;
    drop(file);

    #[cfg(unix)]
    fs::set_permissions(&tmp_path, fs::Permissions::from_mode(0o600)).map_err(|err| {
        VaultError::Backend(format!(
            "failed to set 0600 permissions on {}: {err}",
            tmp_path.display()
        ))
    })?;

    fs::rename(&tmp_path, vault_file).map_err(|err| {
        VaultError::Backend(format!(
            "failed to atomically replace {}: {err}",
            vault_file.display()
        ))
    })?;

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::leases::SecretLeaseManager;
    use crate::store::{SecretSinkPolicy, SinkTarget};
    use anyhow::Result;
    use bs_proto::SessionId;
    use std::sync::Arc;
    use std::time::Duration;
    use tempfile::TempDir;

    #[test]
    fn lifecycle_lock_remote_unseal_lease_and_disk_secrecy() -> Result<()> {
        let temp = TempDir::new()?;
        let passphrase = "correct-horse-battery-staple-99";
        let secrets = [
            ("stripe_prod", "sk_live_top_secret_alpha"),
            ("linear_api", "lin_api_secret_beta_22"),
            ("sudo_default", "ubuntu_sudo_pw_gamma_33"),
        ];

        // 1. Initialize vault, write 3 secrets, verify nonce re-randomization on writes, then drop.
        let vault = EncryptedFileVault::open_with_systemd_cred_dir(temp.path(), None)?;
        assert_eq!(vault.lock_state()?, VaultLockState::Uninitialized);
        assert!(vault.is_locked());

        vault.initialize_with_passphrase(passphrase)?;
        assert_eq!(vault.lock_state()?, VaultLockState::Unlocked);
        assert!(!vault.is_locked());

        let initial_disk: EncryptedVaultFile =
            serde_json::from_slice(&fs::read(vault.vault_file_path())?)?;

        for (name, val) in &secrets {
            vault.put_secret(name, Zeroizing::new((*val).to_owned()))?;
        }
        assert_eq!(
            vault.list_secret_names()?,
            vec![
                "linear_api".to_owned(),
                "stripe_prod".to_owned(),
                "sudo_default".to_owned(),
            ]
        );

        let updated_disk: EncryptedVaultFile =
            serde_json::from_slice(&fs::read(vault.vault_file_path())?)?;
        assert_eq!(updated_disk.version, 1);
        assert_ne!(
            initial_disk.nonce_b64, updated_disk.nonce_b64,
            "24-byte XChaCha20Poly1305 nonce must be re-randomized on every write"
        );

        #[cfg(unix)]
        {
            let mode = fs::metadata(vault.vault_file_path())?.permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }

        drop(vault);

        // 2. Inspect raw vault.enc on disk: zero plaintext secret names, values, or passphrase.
        let raw_disk_bytes = fs::read(temp.path().join(VAULT_FILE_NAME))?;
        let raw_disk_str = String::from_utf8_lossy(&raw_disk_bytes);
        assert!(!raw_disk_str.contains(passphrase));
        for (name, val) in &secrets {
            assert!(!raw_disk_str.contains(name), "secret name leaked to disk: {name}");
            assert!(!raw_disk_str.contains(val), "secret value leaked to disk");
        }

        // 3. Reopen after simulated reboot -> starts Locked; SecretLeaseManager must reject.
        let reopened = Arc::new(EncryptedFileVault::open_with_systemd_cred_dir(
            temp.path(),
            None,
        )?);
        assert_eq!(reopened.lock_state()?, VaultLockState::Locked);
        assert!(reopened.is_locked());
        assert!(matches!(
            reopened.get_secret("stripe_prod"),
            Err(VaultError::VaultLocked)
        ));
        assert!(matches!(
            reopened.put_secret("new_key", Zeroizing::new("val123456".to_owned())),
            Err(VaultError::VaultLocked)
        ));

        let leases = SecretLeaseManager::new(reopened.clone());
        let session_id = SessionId::new_ulid();
        let stripe_policy = SecretSinkPolicy {
            allowed_domains: vec!["api.stripe.com".to_owned()],
            allow_sudo_askpass: false,
            allow_ssh_key: false,
            require_per_use_approval: false,
        };
        assert!(matches!(
            leases.mint_lease(
                &session_id,
                "stripe_prod",
                stripe_policy.clone(),
                Duration::from_secs(60)
            ),
            Err(VaultError::VaultLocked)
        ));

        // 4. Wrong passphrase fails with InvalidUnsealKey and remains Locked.
        assert!(matches!(
            reopened.unseal("wrong-pass"),
            Err(VaultError::InvalidUnsealKey)
        ));
        assert_eq!(reopened.lock_state()?, VaultLockState::Locked);
        assert!(reopened.is_locked());

        // 5. Correct passphrase unlocks in RAM and resolves leases.
        reopened.unseal(passphrase)?;
        assert_eq!(reopened.lock_state()?, VaultLockState::Unlocked);
        assert!(!reopened.is_locked());

        let lease = leases.mint_lease(
            &session_id,
            "stripe_prod",
            stripe_policy,
            Duration::from_secs(60),
        )?;
        let resolved = leases.resolve_for_sink(
            lease.as_str(),
            &session_id,
            &SinkTarget::HttpsDomain("api.stripe.com".to_owned()),
        )?;
        assert_eq!(resolved.as_str(), "sk_live_top_secret_alpha");

        // 6. lock() wipes RAM and existing lease resolution fails with VaultLocked.
        reopened.lock();
        assert_eq!(reopened.lock_state()?, VaultLockState::Locked);
        assert!(reopened.is_locked());
        assert!(matches!(
            leases.resolve_for_sink(
                lease.as_str(),
                &session_id,
                &SinkTarget::HttpsDomain("api.stripe.com".to_owned()),
            ),
            Err(VaultError::VaultLocked)
        ));

        Ok(())
    }

    #[test]
    fn systemd_creds_auto_unseals_on_open() -> Result<()> {
        let vault_dir = TempDir::new()?;
        let cred_dir = TempDir::new()?;
        let passphrase = "systemd-tpm2-sealed-key-42";

        {
            let vault = EncryptedFileVault::open_with_systemd_cred_dir(vault_dir.path(), None)?;
            vault.initialize_with_passphrase(passphrase)?;
            vault.put_secret("db_password", Zeroizing::new("pg_secret_987654".to_owned()))?;
        }

        // Write credential with trailing newline just like systemd/shell output.
        fs::write(
            cred_dir.path().join(SYSTEMD_CRED_KEY_NAME),
            format!("{passphrase}\n"),
        )?;

        let auto_vault = EncryptedFileVault::open_with_systemd_cred_dir(
            vault_dir.path(),
            Some(cred_dir.path()),
        )?;
        assert_eq!(auto_vault.lock_state()?, VaultLockState::Unlocked);
        assert!(!auto_vault.is_locked());
        assert_eq!(
            auto_vault.get_secret("db_password")?.as_str(),
            "pg_secret_987654"
        );

        // Wrong credential file must fail with InvalidUnsealKey.
        fs::write(cred_dir.path().join(SYSTEMD_CRED_KEY_NAME), "wrong-cred")?;
        let err = EncryptedFileVault::open_with_systemd_cred_dir(
            vault_dir.path(),
            Some(cred_dir.path()),
        );
        assert!(matches!(err, Err(VaultError::InvalidUnsealKey)));
        Ok(())
    }
}
