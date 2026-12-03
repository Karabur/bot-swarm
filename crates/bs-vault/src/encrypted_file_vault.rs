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
use rand::{RngCore, TryRngCore};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::fs::{self, OpenOptions};
use std::io::Write;
#[cfg(unix)]
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, RwLock};
use std::time::{Duration, Instant};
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

/// Argon2id cost for new vaults: 64 MiB, 3 passes, 1 lane (RFC 9106 second recommended option
/// with one lane). Vaults made with the older 19 MiB / 2-pass setting still open, and are
/// re-encrypted with these costs on the next successful unseal.
const DEFAULT_ARGON2_M_COST_KIB: u32 = 64 * 1024;
const DEFAULT_ARGON2_T_COST: u32 = 3;
const DEFAULT_ARGON2_P_COST: u32 = 1;

/// Bounds on the Argon2id costs read from a vault header. The lower bounds accept every vault
/// this code has written; the upper bounds stop a tampered header from making an unseal allocate
/// or compute without limit.
const MIN_ARGON2_M_COST_KIB: u32 = 19_456;
const MAX_ARGON2_M_COST_KIB: u32 = 1024 * 1024;
const MIN_ARGON2_T_COST: u32 = 1;
const MAX_ARGON2_T_COST: u32 = 16;
const MAX_ARGON2_P_COST: u32 = 16;

/// Minimum length (in characters) of a new vault passphrase.
pub const MIN_PASSPHRASE_CHARS: usize = 12;
/// Minimum number of distinct characters in a new vault passphrase.
const MIN_PASSPHRASE_DISTINCT_CHARS: usize = 6;

/// Wrong passphrases accepted in a row before unseal attempts are delayed.
const FREE_UNSEAL_FAILURES: u32 = 3;
/// Longest delay between unseal attempts while backing off.
const MAX_UNSEAL_BACKOFF: Duration = Duration::from_secs(15 * 60);
/// Consecutive failures after which every further failure locks unseal for [`UNSEAL_LOCKOUT`].
const UNSEAL_LOCKOUT_AFTER: u32 = 10;
/// Lockout period once [`UNSEAL_LOCKOUT_AFTER`] failures are reached.
const UNSEAL_LOCKOUT: Duration = Duration::from_secs(60 * 60);

pub use bs_proto::VaultLockState;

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

impl KdfParamsJson {
    /// Rejects costs outside the accepted bounds before any key derivation runs.
    fn check_bounds(&self) -> Result<(), VaultError> {
        let ok = (MIN_ARGON2_M_COST_KIB..=MAX_ARGON2_M_COST_KIB).contains(&self.m_cost_kib)
            && (MIN_ARGON2_T_COST..=MAX_ARGON2_T_COST).contains(&self.t_cost)
            && (1..=MAX_ARGON2_P_COST).contains(&self.p_cost);
        if ok {
            Ok(())
        } else {
            Err(VaultError::Backend(format!(
                "vault KDF parameters out of bounds (m={} KiB, t={}, p={})",
                self.m_cost_kib, self.t_cost, self.p_cost
            )))
        }
    }

    /// `true` if these costs are below the costs new vaults use.
    fn is_weaker_than_default(&self) -> bool {
        self.m_cost_kib < DEFAULT_ARGON2_M_COST_KIB || self.t_cost < DEFAULT_ARGON2_T_COST
    }
}

/// Checks that a new vault passphrase is not trivially guessable: at least
/// [`MIN_PASSPHRASE_CHARS`] characters, with enough distinct characters to rule out repeats
/// such as `aaaaaaaaaaaa` or `121212121212`. Existing vaults are not re-checked on unseal.
pub fn check_passphrase_strength(passphrase: &str) -> Result<(), VaultError> {
    let chars = passphrase.chars().count();
    if chars < MIN_PASSPHRASE_CHARS {
        return Err(VaultError::WeakPassphrase(format!(
            "use at least {MIN_PASSPHRASE_CHARS} characters (got {chars})"
        )));
    }
    let mut distinct: Vec<char> = passphrase.chars().collect();
    distinct.sort_unstable();
    distinct.dedup();
    let distinct_count = distinct.len();
    distinct.zeroize();
    if distinct_count < MIN_PASSPHRASE_DISTINCT_CHARS {
        return Err(VaultError::WeakPassphrase(format!(
            "use at least {MIN_PASSPHRASE_DISTINCT_CHARS} different characters"
        )));
    }
    Ok(())
}

/// Consecutive wrong passphrases and when the next attempt is allowed.
#[derive(Debug, Default)]
struct UnsealThrottle {
    consecutive_failures: u32,
    next_attempt_at: Option<Instant>,
}

impl UnsealThrottle {
    fn check(&self, now: Instant) -> Result<(), VaultError> {
        match self.next_attempt_at {
            Some(at) if now < at => Err(VaultError::UnsealThrottled {
                retry_after_secs: at.duration_since(now).as_secs().max(1),
            }),
            _ => Ok(()),
        }
    }

    fn record_failure(&mut self, now: Instant) {
        self.consecutive_failures = self.consecutive_failures.saturating_add(1);
        let delay = unseal_delay_after(self.consecutive_failures);
        self.next_attempt_at = (!delay.is_zero()).then(|| now + delay);
    }

    fn record_success(&mut self) {
        *self = Self::default();
    }
}

/// Delay before the next unseal attempt after `failures` wrong passphrases in a row: none for the
/// first [`FREE_UNSEAL_FAILURES`], then 1 s doubling up to [`MAX_UNSEAL_BACKOFF`], and
/// [`UNSEAL_LOCKOUT`] from [`UNSEAL_LOCKOUT_AFTER`] failures on.
fn unseal_delay_after(failures: u32) -> Duration {
    if failures <= FREE_UNSEAL_FAILURES {
        return Duration::ZERO;
    }
    if failures >= UNSEAL_LOCKOUT_AFTER {
        return UNSEAL_LOCKOUT;
    }
    let exp = (failures - FREE_UNSEAL_FAILURES - 1).min(20);
    Duration::from_secs(1u64 << exp).min(MAX_UNSEAL_BACKOFF)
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
    /// Backoff and lockout for wrong passphrases (every unseal path: admin socket, paired admin
    /// client, `systemd-creds`).
    unseal_throttle: Mutex<UnsealThrottle>,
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
            unseal_throttle: Mutex::new(UnsealThrottle::default()),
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
    ///
    /// `passphrase` must pass [`check_passphrase_strength`].
    pub fn initialize_with_passphrase(&self, passphrase: &str) -> Result<(), VaultError> {
        if passphrase.is_empty() {
            return Err(VaultError::InvalidUnsealKey);
        }
        check_passphrase_strength(passphrase)?;

        let mut guard = self.state.write().map_err(|_| VaultError::LockPoisoned)?;
        if !matches!(&*guard, InnerState::Uninitialized) || self.vault_file.exists() {
            return Err(VaultError::VaultAlreadyInitialized);
        }

        let mut salt = [0u8; SALT_LEN];
        OsRng.unwrap_err().fill_bytes(&mut salt);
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
    /// After a few wrong passphrases in a row, further attempts are refused with
    /// [`VaultError::UnsealThrottled`] (exponential backoff, then a one-hour lockout) without
    /// running the key derivation. A vault written with weaker KDF costs than the current
    /// default is re-encrypted with the current costs.
    pub fn unseal(&self, passphrase: &str) -> Result<(), VaultError> {
        self.unseal_at(passphrase, Instant::now())
    }

    fn unseal_at(&self, passphrase: &str, now: Instant) -> Result<(), VaultError> {
        if passphrase.is_empty() {
            return Err(VaultError::InvalidUnsealKey);
        }

        // Holding the state write lock serializes attempts, so the throttle sees each result.
        let mut guard = self.state.write().map_err(|_| VaultError::LockPoisoned)?;
        if matches!(&*guard, InnerState::Uninitialized) || !self.vault_file.exists() {
            return Err(VaultError::VaultUninitialized);
        }
        let mut throttle = self
            .unseal_throttle
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        throttle.check(now)?;
        let result = self.unseal_locked(&mut guard, passphrase);
        match &result {
            Ok(()) => throttle.record_success(),
            Err(VaultError::InvalidUnsealKey) => {
                throttle.record_failure(now);
                tracing::warn!(
                    vault_file = %self.vault_file.display(),
                    consecutive_failures = throttle.consecutive_failures,
                    "vault unseal rejected: wrong passphrase"
                );
            }
            Err(_) => {}
        }
        result
    }

    fn unseal_locked(&self, guard: &mut InnerState, passphrase: &str) -> Result<(), VaultError> {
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
        header.kdf.check_bounds()?;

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

        let (master_key, salt, kdf) = if header.kdf.is_weaker_than_default() {
            self.upgrade_kdf(passphrase, &ram_secrets)
                .unwrap_or((master_key, salt, header.kdf))
        } else {
            (master_key, salt, header.kdf)
        };

        guard.wipe_unlocked_to(InnerState::Unlocked {
            master_key,
            salt,
            kdf,
            secrets: ram_secrets,
        });

        tracing::info!(vault_file = %self.vault_file.display(), "unsealed encrypted disk vault");
        Ok(())
    }

    /// Re-encrypts the vault with a fresh salt and the current default KDF costs. Returns `None`
    /// (and keeps the old file) if that fails.
    fn upgrade_kdf(
        &self,
        passphrase: &str,
        secrets: &HashMap<String, Zeroizing<String>>,
    ) -> Option<(Zeroizing<[u8; KEY_LEN]>, [u8; SALT_LEN], KdfParamsJson)> {
        let mut salt = [0u8; SALT_LEN];
        OsRng.unwrap_err().fill_bytes(&mut salt);
        let kdf = KdfParamsJson::default();
        let upgraded = derive_key_argon2id(passphrase, &salt, &kdf).and_then(|key| {
            write_encrypted_vault_atomic(&self.vault_file, &key, &salt, &kdf, secrets)?;
            Ok(key)
        });
        match upgraded {
            Ok(key) => {
                tracing::info!(
                    vault_file = %self.vault_file.display(),
                    "re-encrypted vault with stronger Argon2id parameters"
                );
                Some((key, salt, kdf))
            }
            Err(err) => {
                tracing::warn!(
                    vault_file = %self.vault_file.display(),
                    error = %err,
                    "could not upgrade vault KDF parameters; keeping the old ones"
                );
                None
            }
        }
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
        if let Err(err) =
            write_encrypted_vault_atomic(&self.vault_file, master_key, salt, kdf, secrets)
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
        if let Err(err) =
            write_encrypted_vault_atomic(&self.vault_file, master_key, salt, kdf, secrets)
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
    OsRng.unwrap_err().fill_bytes(&mut nonce_bytes);

    let mut secret_map = BTreeMap::new();
    for (name, val) in secrets {
        secret_map.insert(name.clone(), val.as_str().to_owned());
    }
    let payload = DecryptedVaultPayload {
        canary: VAULT_CANARY.to_owned(),
        secrets: secret_map,
    };
    let plaintext =
        Zeroizing::new(serde_json::to_vec(&payload).map_err(|err| {
            VaultError::Backend(format!("failed to serialize vault payload: {err}"))
        })?);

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
            assert!(
                !raw_disk_str.contains(name),
                "secret name leaked to disk: {name}"
            );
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
        let err =
            EncryptedFileVault::open_with_systemd_cred_dir(vault_dir.path(), Some(cred_dir.path()));
        assert!(matches!(err, Err(VaultError::InvalidUnsealKey)));
        Ok(())
    }

    #[test]
    fn new_vault_rejects_weak_passphrases_and_uses_strong_kdf() -> Result<()> {
        let temp = TempDir::new()?;
        let vault = EncryptedFileVault::open_with_systemd_cred_dir(temp.path(), None)?;
        for weak in ["short", "aaaaaaaaaaaaaaaa", "121212121212121212"] {
            assert!(
                matches!(
                    vault.initialize_with_passphrase(weak),
                    Err(VaultError::WeakPassphrase(_))
                ),
                "{weak} must be rejected"
            );
        }
        assert_eq!(vault.lock_state()?, VaultLockState::Uninitialized);

        vault.initialize_with_passphrase("long enough vault passphrase")?;
        let disk: EncryptedVaultFile = serde_json::from_slice(&fs::read(vault.vault_file_path())?)?;
        assert_eq!(disk.kdf.m_cost_kib, DEFAULT_ARGON2_M_COST_KIB);
        assert_eq!(disk.kdf.t_cost, DEFAULT_ARGON2_T_COST);
        assert!(disk.kdf.m_cost_kib >= 64 * 1024);
        Ok(())
    }

    #[test]
    fn unseal_backs_off_then_locks_out_and_success_resets() -> Result<()> {
        let temp = TempDir::new()?;
        let passphrase = "correct-horse-battery-staple-99";
        {
            let vault = EncryptedFileVault::open_with_systemd_cred_dir(temp.path(), None)?;
            vault.initialize_with_passphrase(passphrase)?;
        }
        let vault = EncryptedFileVault::open_with_systemd_cred_dir(temp.path(), None)?;
        let t0 = Instant::now();

        // The first few typos are free.
        for _ in 0..FREE_UNSEAL_FAILURES {
            assert!(matches!(
                vault.unseal_at("wrong-passphrase", t0),
                Err(VaultError::InvalidUnsealKey)
            ));
        }
        // The next failure starts the backoff.
        assert!(matches!(
            vault.unseal_at("wrong-passphrase", t0),
            Err(VaultError::InvalidUnsealKey)
        ));
        // Even the right passphrase is refused while backing off, without a KDF run.
        assert!(matches!(
            vault.unseal_at(passphrase, t0),
            Err(VaultError::UnsealThrottled { .. })
        ));
        assert_eq!(vault.lock_state()?, VaultLockState::Locked);

        // After the delay, the right passphrase works and resets the counter.
        let later = t0 + Duration::from_secs(2);
        vault.unseal_at(passphrase, later)?;
        assert_eq!(vault.lock_state()?, VaultLockState::Unlocked);
        vault.lock();
        assert!(matches!(
            vault.unseal_at("wrong-passphrase", later),
            Err(VaultError::InvalidUnsealKey)
        ));
        vault.unseal_at(passphrase, later)?;
        Ok(())
    }

    #[test]
    fn unseal_delay_grows_and_caps_at_lockout() {
        assert_eq!(unseal_delay_after(1), Duration::ZERO);
        assert_eq!(unseal_delay_after(FREE_UNSEAL_FAILURES), Duration::ZERO);
        assert_eq!(
            unseal_delay_after(FREE_UNSEAL_FAILURES + 1),
            Duration::from_secs(1)
        );
        assert_eq!(
            unseal_delay_after(FREE_UNSEAL_FAILURES + 2),
            Duration::from_secs(2)
        );
        let mut previous = Duration::ZERO;
        for n in 1..UNSEAL_LOCKOUT_AFTER {
            let d = unseal_delay_after(n);
            assert!(d >= previous && d <= MAX_UNSEAL_BACKOFF);
            previous = d;
        }
        assert_eq!(unseal_delay_after(UNSEAL_LOCKOUT_AFTER), UNSEAL_LOCKOUT);
        assert_eq!(unseal_delay_after(u32::MAX), UNSEAL_LOCKOUT);
    }

    /// Rewrites the vault header with other KDF costs (re-encrypting so the AEAD still matches).
    fn rewrite_with_kdf(vault_file: &Path, passphrase: &str, kdf: &KdfParamsJson) -> Result<()> {
        let mut salt = [0u8; SALT_LEN];
        OsRng.unwrap_err().fill_bytes(&mut salt);
        let key = derive_key_argon2id(passphrase, &salt, kdf)?;
        let mut secrets = HashMap::new();
        secrets.insert(
            "api_key".to_owned(),
            Zeroizing::new("value-123456".to_owned()),
        );
        write_encrypted_vault_atomic(vault_file, &key, &salt, kdf, &secrets)?;
        Ok(())
    }

    #[test]
    fn old_kdf_params_still_open_and_are_upgraded_but_out_of_bounds_are_refused() -> Result<()> {
        let temp = TempDir::new()?;
        let passphrase = "correct-horse-battery-staple-99";
        let vault_file = temp.path().join(VAULT_FILE_NAME);

        // A vault written with the earlier default (19 MiB, t=2) still opens...
        let legacy = KdfParamsJson {
            algorithm: "argon2id".to_owned(),
            m_cost_kib: 19_456,
            t_cost: 2,
            p_cost: 1,
        };
        rewrite_with_kdf(&vault_file, passphrase, &legacy)?;
        let vault = EncryptedFileVault::open_with_systemd_cred_dir(temp.path(), None)?;
        vault.unseal(passphrase)?;
        assert_eq!(vault.get_secret("api_key")?.as_str(), "value-123456");
        // ...and is re-encrypted with the current costs.
        let disk: EncryptedVaultFile = serde_json::from_slice(&fs::read(&vault_file)?)?;
        assert_eq!(disk.kdf.m_cost_kib, DEFAULT_ARGON2_M_COST_KIB);
        assert_eq!(disk.kdf.t_cost, DEFAULT_ARGON2_T_COST);
        drop(vault);
        let reopened = EncryptedFileVault::open_with_systemd_cred_dir(temp.path(), None)?;
        reopened.unseal(passphrase)?;
        assert_eq!(reopened.get_secret("api_key")?.as_str(), "value-123456");

        // A header asking for absurd costs is refused before any derivation runs.
        let mut disk: EncryptedVaultFile = serde_json::from_slice(&fs::read(&vault_file)?)?;
        disk.kdf.m_cost_kib = 64 * 1024 * 1024;
        fs::write(&vault_file, serde_json::to_vec(&disk)?)?;
        let tampered = EncryptedFileVault::open_with_systemd_cred_dir(temp.path(), None)?;
        assert!(matches!(
            tampered.unseal(passphrase),
            Err(VaultError::Backend(msg)) if msg.contains("out of bounds")
        ));
        Ok(())
    }

    /// review-3 S-TESTS: every KDF field read from the header is bounded, below and above, and
    /// an unknown algorithm is refused. Each case is refused before any key derivation runs, so
    /// the absurd costs never cost anything here.
    #[test]
    fn every_out_of_bounds_kdf_header_field_is_refused() -> Result<()> {
        let temp = TempDir::new()?;
        let passphrase = "correct-horse-battery-staple-99";
        let vault_file = temp.path().join(VAULT_FILE_NAME);
        rewrite_with_kdf(&vault_file, passphrase, &KdfParamsJson::default())?;
        let good: EncryptedVaultFile = serde_json::from_slice(&fs::read(&vault_file)?)?;

        type Tamper = fn(&mut KdfParamsJson);
        let cases: [(&str, Tamper); 8] = [
            ("m below min", |k| k.m_cost_kib = MIN_ARGON2_M_COST_KIB - 1),
            ("m zero", |k| k.m_cost_kib = 0),
            ("m above max", |k| k.m_cost_kib = MAX_ARGON2_M_COST_KIB + 1),
            ("t zero", |k| k.t_cost = 0),
            ("t above max", |k| k.t_cost = MAX_ARGON2_T_COST + 1),
            ("p zero", |k| k.p_cost = 0),
            ("p above max", |k| k.p_cost = MAX_ARGON2_P_COST + 1),
            ("p huge", |k| k.p_cost = u32::MAX),
        ];
        for (name, tamper) in cases {
            let mut disk = good.clone();
            tamper(&mut disk.kdf);
            fs::write(&vault_file, serde_json::to_vec(&disk)?)?;
            let vault = EncryptedFileVault::open_with_systemd_cred_dir(temp.path(), None)?;
            let started = std::time::Instant::now();
            let res = vault.unseal(passphrase);
            assert!(
                matches!(&res, Err(VaultError::Backend(msg)) if msg.contains("out of bounds")),
                "{name}: {res:?}"
            );
            assert!(
                started.elapsed() < Duration::from_secs(2),
                "{name}: refused only after deriving a key"
            );
            assert_eq!(vault.lock_state()?, VaultLockState::Locked, "{name}");
        }

        let mut disk = good.clone();
        disk.kdf.algorithm = "pbkdf2".to_owned();
        fs::write(&vault_file, serde_json::to_vec(&disk)?)?;
        let vault = EncryptedFileVault::open_with_systemd_cred_dir(temp.path(), None)?;
        assert!(matches!(
            vault.unseal(passphrase),
            Err(VaultError::Backend(msg)) if msg.contains("unsupported vault KDF algorithm")
        ));

        // The untouched header still opens.
        fs::write(&vault_file, serde_json::to_vec(&good)?)?;
        let vault = EncryptedFileVault::open_with_systemd_cred_dir(temp.path(), None)?;
        vault.unseal(passphrase)?;
        assert_eq!(vault.get_secret("api_key")?.as_str(), "value-123456");
        Ok(())
    }
}
