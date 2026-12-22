//! At-rest envelope encryption (`XChaCha20-Poly1305`) for persistent Chromium profile state.
//!
//! Chromium runs with `--use-mock-keychain` / `--password-store=basic` so it never accesses the
//! user's OS Keychain or D-Bus Secret Service. To keep cookies and web storage encrypted at rest
//! on disk, Core stores a 256-bit per-profile key in Bot Swarm's [`SecretStore`]
//! (`browser.profile.<profile_id>`) and seals sensitive profile files into `<profile_dir>/state.enc`
//! whenever the browser shuts down (and unseals them into `<active_dir>/user-data/` on launch).

use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::Write;
#[cfg(unix)]
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine as _;
use bs_vault::{SecretStore, VaultError, BROWSER_PROFILE_KEY_PREFIX};
use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{XChaCha20Poly1305, XNonce};
use rand::rngs::OsRng;
use rand::TryRngCore;
use serde::{Deserialize, Serialize};
use walkdir::WalkDir;
use zeroize::Zeroizing;

use crate::error::{BrowserError, Result};

const ENVELOPE_FILE: &str = "state.enc";
const ENVELOPE_VERSION: u32 = 1;
const ENVELOPE_AAD: &[u8] = b"dev.botswarm.browser.profile.v1";
const KEY_LEN: usize = 32;
const NONCE_LEN: usize = 24;

/// Relative paths inside Chromium's `user-data-dir` that carry persistent session state
/// (cookies, web storage, IndexedDB, preferences). Disposable caches are excluded.
const PERSISTED_SUBPATHS: &[&str] = &[
    "Local State",
    "Default/Cookies",
    "Default/Cookies-journal",
    "Default/Network/Cookies",
    "Default/Network/Cookies-journal",
    "Default/Preferences",
    "Default/Secure Preferences",
    "Default/Local Storage",
    "Default/Session Storage",
    "Default/IndexedDB",
];

#[derive(Debug, Serialize, Deserialize)]
struct EnvelopeHeader {
    version: u32,
    nonce_b64: String,
    ciphertext_b64: String,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct SealedProfileArchive {
    /// Relative POSIX path -> base64 file contents.
    files: BTreeMap<String, String>,
}

/// Manages per-profile `XChaCha20-Poly1305` sealing and unsealing.
#[derive(Clone)]
pub struct ProfileEnvelope {
    store: Arc<dyn SecretStore>,
}

impl ProfileEnvelope {
    pub fn new(store: Arc<dyn SecretStore>) -> Self {
        Self { store }
    }

    fn key_name(profile_id: &str) -> String {
        format!("{BROWSER_PROFILE_KEY_PREFIX}{profile_id}")
    }

    /// Loads or creates the 256-bit data key for `profile_id` inside Bot Swarm's `SecretStore`.
    fn get_or_create_key(&self, profile_id: &str) -> Result<Zeroizing<[u8; KEY_LEN]>> {
        let name = Self::key_name(profile_id);
        match self.store.get_secret(&name) {
            Ok(encoded) => decode_key(&encoded),
            Err(VaultError::SecretNotFound(_)) => {
                let mut raw = Zeroizing::new([0u8; KEY_LEN]);
                OsRng
                    .try_fill_bytes(&mut *raw)
                    .map_err(|e| BrowserError::Envelope(format!("OS RNG failed: {e}")))?;
                let encoded = Zeroizing::new(B64.encode(*raw));
                self.store.put_secret(&name, encoded)?;
                Ok(raw)
            }
            Err(err) => Err(BrowserError::Vault(err)),
        }
    }

    /// Unseals `<profile_dir>/state.enc` (if present) into `<user_data_dir>`.
    pub fn unseal_into(&self, profile_id: &str, profile_dir: &Path, user_data_dir: &Path) -> Result<usize> {
        create_private_dir(user_data_dir)?;
        let enc_path = profile_dir.join(ENVELOPE_FILE);
        if !enc_path.exists() {
            return Ok(0);
        }
        let key = self.get_or_create_key(profile_id)?;
        let raw_json = fs::read_to_string(&enc_path)?;
        let env: EnvelopeHeader = serde_json::from_str(&raw_json)
            .map_err(|e| BrowserError::Envelope(format!("corrupt state.enc: {e}")))?;
        if env.version != ENVELOPE_VERSION {
            return Err(BrowserError::Envelope(format!(
                "unsupported profile envelope version {}",
                env.version
            )));
        }
        let nonce_bytes = B64
            .decode(&env.nonce_b64)
            .map_err(|e| BrowserError::Envelope(format!("bad nonce: {e}")))?;
        if nonce_bytes.len() != NONCE_LEN {
            return Err(BrowserError::Envelope("invalid nonce length".to_owned()));
        }
        let ciphertext = B64
            .decode(&env.ciphertext_b64)
            .map_err(|e| BrowserError::Envelope(format!("bad ciphertext: {e}")))?;
        let cipher = XChaCha20Poly1305::new_from_slice(&*key)
            .map_err(|e| BrowserError::Envelope(format!("cipher init failed: {e}")))?;
        let plaintext = Zeroizing::new(
            cipher
                .decrypt(
                    XNonce::from_slice(&nonce_bytes),
                    Payload {
                        msg: &ciphertext,
                        aad: ENVELOPE_AAD,
                    },
                )
                .map_err(|_| {
                    BrowserError::Envelope("profile envelope AEAD verification failed".to_owned())
                })?,
        );
        let archive: SealedProfileArchive = serde_json::from_slice(&plaintext)
            .map_err(|e| BrowserError::Envelope(format!("corrupt sealed archive: {e}")))?;

        let mut count = 0usize;
        for (rel, b64_data) in archive.files {
            let dest = safe_join_rel(user_data_dir, &rel)?;
            if let Some(parent) = dest.parent() {
                create_private_dir(parent)?;
            }
            let bytes = B64
                .decode(b64_data)
                .map_err(|e| BrowserError::Envelope(format!("bad file payload for {rel}: {e}")))?;
            write_private_file(&dest, &bytes)?;
            count += 1;
        }
        Ok(count)
    }

    /// Seals sensitive state files from `<user_data_dir>` into `<profile_dir>/state.enc` atomically.
    pub fn seal_from(&self, profile_id: &str, user_data_dir: &Path, profile_dir: &Path) -> Result<usize> {
        create_private_dir(profile_dir)?;
        let mut archive = SealedProfileArchive::default();

        for sub in PERSISTED_SUBPATHS {
            let full = user_data_dir.join(sub);
            if !full.exists() {
                continue;
            }
            if full.is_file() {
                let bytes = fs::read(&full)?;
                archive.files.insert((*sub).to_owned(), B64.encode(bytes));
            } else if full.is_dir() {
                for entry in WalkDir::new(&full).follow_links(false) {
                    let Ok(entry) = entry else {
                        continue;
                    };
                    if !entry.file_type().is_file() {
                        continue;
                    }
                    let Ok(rel) = entry.path().strip_prefix(user_data_dir) else {
                        continue;
                    };
                    let rel_str = rel.to_string_lossy().replace('\\', "/");
                    // Skip Chromium lock files inside LevelDB dirs.
                    if rel_str.ends_with("/LOCK") || rel_str == "LOCK" {
                        continue;
                    }
                    if let Ok(bytes) = fs::read(entry.path()) {
                        archive.files.insert(rel_str, B64.encode(bytes));
                    }
                }
            }
        }

        let count = archive.files.len();
        let key = self.get_or_create_key(profile_id)?;
        let plaintext = Zeroizing::new(
            serde_json::to_vec(&archive)
                .map_err(|e| BrowserError::Envelope(format!("archive encode failed: {e}")))?,
        );
        let mut nonce = [0u8; NONCE_LEN];
        OsRng
            .try_fill_bytes(&mut nonce)
            .map_err(|e| BrowserError::Envelope(format!("OS RNG failed: {e}")))?;
        let cipher = XChaCha20Poly1305::new_from_slice(&*key)
            .map_err(|e| BrowserError::Envelope(format!("cipher init failed: {e}")))?;
        let ciphertext = cipher
            .encrypt(
                XNonce::from_slice(&nonce),
                Payload {
                    msg: &plaintext,
                    aad: ENVELOPE_AAD,
                },
            )
            .map_err(|_| BrowserError::Envelope("AEAD encryption failed".to_owned()))?;

        let env = EnvelopeHeader {
            version: ENVELOPE_VERSION,
            nonce_b64: B64.encode(nonce),
            ciphertext_b64: B64.encode(ciphertext),
        };
        let encoded = serde_json::to_vec_pretty(&env)
            .map_err(|e| BrowserError::Envelope(format!("header encode failed: {e}")))?;

        let final_path = profile_dir.join(ENVELOPE_FILE);
        let tmp_path = profile_dir.join(format!(
            ".state.{}.tmp",
            ulid::Ulid::new().to_string().to_lowercase()
        ));
        write_private_file(&tmp_path, &encoded)?;
        fs::rename(&tmp_path, &final_path)?;
        Ok(count)
    }

    /// Removes the sealed envelope file and deletes the profile's encryption key from the vault.
    pub fn delete_profile_state(&self, profile_id: &str, profile_dir: &Path) -> Result<()> {
        let enc_path = profile_dir.join(ENVELOPE_FILE);
        if enc_path.exists() {
            let _ = fs::remove_file(&enc_path);
        }
        let name = Self::key_name(profile_id);
        match self.store.delete_secret(&name) {
            Ok(()) | Err(VaultError::SecretNotFound(_)) => Ok(()),
            Err(err) => Err(BrowserError::Vault(err)),
        }
    }
}

fn decode_key(encoded: &str) -> Result<Zeroizing<[u8; KEY_LEN]>> {
    let decoded = Zeroizing::new(
        B64.decode(encoded.trim())
            .map_err(|e| BrowserError::Envelope(format!("corrupt profile key: {e}")))?,
    );
    if decoded.len() != KEY_LEN {
        return Err(BrowserError::Envelope("invalid profile key length".to_owned()));
    }
    let mut key = Zeroizing::new([0u8; KEY_LEN]);
    key.copy_from_slice(&decoded);
    Ok(key)
}

fn safe_join_rel(root: &Path, rel: &str) -> Result<PathBuf> {
    let p = Path::new(rel);
    if p.is_absolute()
        || p.components().any(|c| {
            matches!(
                c,
                std::path::Component::ParentDir
                    | std::path::Component::RootDir
                    | std::path::Component::Prefix(_)
            )
        })
    {
        return Err(BrowserError::Envelope(format!(
            "unsafe relative path in sealed profile: `{rel}`"
        )));
    }
    Ok(root.join(p))
}

fn create_private_dir(dir: &Path) -> Result<()> {
    fs::create_dir_all(dir)?;
    #[cfg(unix)]
    fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
    Ok(())
}

fn write_private_file(path: &Path, bytes: &[u8]) -> Result<()> {
    let mut opts = OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    opts.mode(0o600);
    let mut f = opts.open(path)?;
    f.write_all(bytes)?;
    f.flush()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use bs_vault::InMemorySecretStore;
    use tempfile::TempDir;

    #[test]
    fn seal_and_unseal_round_trip_encrypts_cookies_at_rest() -> anyhow::Result<()> {
        let store: Arc<dyn SecretStore> = Arc::new(InMemorySecretStore::new());
        let env = ProfileEnvelope::new(Arc::clone(&store));
        let tmp = TempDir::new()?;
        let profile_dir = tmp.path().join("profile");
        let run1 = tmp.path().join("run1");
        let run2 = tmp.path().join("run2");

        fs::create_dir_all(run1.join("Default/Network"))?;
        fs::create_dir_all(run1.join("Default/Local Storage/leveldb"))?;
        fs::write(run1.join("Default/Network/Cookies"), b"SUPER_SECRET_COOKIE_SQLITE")?;
        fs::write(
            run1.join("Default/Local Storage/leveldb/000001.ldb"),
            b"JWT_TOKEN_VALUE",
        )?;
        // Disposable cache should NOT be sealed.
        fs::create_dir_all(run1.join("Default/Cache"))?;
        fs::write(run1.join("Default/Cache/big.bin"), b"CACHE_BYTES")?;

        let sealed = env.seal_from("prof_bot_qa", &run1, &profile_dir)?;
        assert_eq!(sealed, 2);

        // Plaintext secret must not appear on disk in state.enc.
        let disk_bytes = fs::read_to_string(profile_dir.join(ENVELOPE_FILE))?;
        assert!(!disk_bytes.contains("SUPER_SECRET_COOKIE_SQLITE"));
        assert!(!disk_bytes.contains("JWT_TOKEN_VALUE"));

        // Unseal into a clean second runtime directory.
        let restored = env.unseal_into("prof_bot_qa", &profile_dir, &run2)?;
        assert_eq!(restored, 2);
        assert_eq!(
            fs::read(run2.join("Default/Network/Cookies"))?,
            b"SUPER_SECRET_COOKIE_SQLITE"
        );
        assert_eq!(
            fs::read(run2.join("Default/Local Storage/leveldb/000001.ldb"))?,
            b"JWT_TOKEN_VALUE"
        );
        assert!(!run2.join("Default/Cache/big.bin").exists());

        env.delete_profile_state("prof_bot_qa", &profile_dir)?;
        assert!(!profile_dir.join(ENVELOPE_FILE).exists());
        Ok(())
    }
}
