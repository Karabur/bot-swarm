//! The encrypted file vault through its public API (review-3 OPS-TESTS-B): a round trip that
//! survives a restart, a wrong passphrase, and a header or ciphertext changed on disk.
//!
//! Every unseal runs Argon2id with the production costs, so the tests keep the number of
//! unseal attempts small.

use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use anyhow::Result;
use bs_vault::{EncryptedFileVault, SecretStore, VaultError, VaultLockState, VAULT_FILE_NAME};
use serde_json::Value;
use tempfile::TempDir;
use zeroize::Zeroizing;

const PASSPHRASE: &str = "orbit-lantern-quiet-47";

fn secret(value: &str) -> Zeroizing<String> {
    Zeroizing::new(value.to_owned())
}

fn open(dir: &Path) -> Result<EncryptedFileVault> {
    Ok(EncryptedFileVault::open_with_systemd_cred_dir(dir, None)?)
}

#[test]
fn values_survive_a_restart_and_never_reach_the_disk_in_clear() -> Result<()> {
    let tmp = TempDir::new()?;
    let pem = "-----BEGIN KEY-----\nline-one-secret\nline-two-secret\n-----END KEY-----\n";
    {
        let vault = open(tmp.path())?;
        assert_eq!(vault.lock_state()?, VaultLockState::Uninitialized);
        assert!(matches!(
            vault.put_secret("x", secret("value_123")),
            Err(VaultError::VaultUninitialized)
        ));
        // A weak passphrase never creates a vault.
        assert!(matches!(
            vault.initialize_with_passphrase("short"),
            Err(VaultError::WeakPassphrase(_))
        ));
        assert_eq!(vault.lock_state()?, VaultLockState::Uninitialized);

        vault.initialize_with_passphrase(PASSPHRASE)?;
        vault.put_secret("stripe_prod", secret("sk_live_round_trip_value"))?;
        vault.put_secret("deploy_key", secret(pem))?;
        vault.put_secret("stripe_prod", secret("sk_live_second_value"))?;
        assert!(matches!(
            vault.put_secret("bad name", secret("value_123")),
            Err(VaultError::InvalidSecretName(_))
        ));
        assert!(matches!(
            vault.initialize_with_passphrase(PASSPHRASE),
            Err(VaultError::VaultAlreadyInitialized)
        ));

        let file = tmp.path().join(VAULT_FILE_NAME);
        assert_eq!(vault.vault_file_path(), file.as_path());
        assert_eq!(
            std::fs::metadata(&file)?.permissions().mode() & 0o777,
            0o600
        );
        let on_disk = std::fs::read_to_string(&file)?;
        for clear in [
            "sk_live_round_trip_value",
            "sk_live_second_value",
            "line-one-secret",
            "stripe_prod",
            "deploy_key",
            PASSPHRASE,
        ] {
            assert!(!on_disk.contains(clear), "{clear} is on disk in clear");
        }
        assert!(!tmp.path().join("vault.enc.tmp").exists());

        // Locking wipes the values from memory: nothing can be read or written.
        vault.lock();
        assert!(vault.is_locked());
        assert!(matches!(
            vault.get_secret("stripe_prod"),
            Err(VaultError::VaultLocked)
        ));
        assert!(matches!(
            vault.list_secret_names(),
            Err(VaultError::VaultLocked)
        ));
        assert!(matches!(
            vault.put_secret("new_one", secret("value_123")),
            Err(VaultError::VaultLocked)
        ));
    }

    // A new process: the vault starts sealed, and only the right passphrase opens it.
    let vault = open(tmp.path())?;
    assert_eq!(vault.lock_state()?, VaultLockState::Locked);
    assert!(matches!(
        vault.unseal("orbit-lantern-quiet-48"),
        Err(VaultError::InvalidUnsealKey)
    ));
    assert!(matches!(
        vault.unseal(""),
        Err(VaultError::InvalidUnsealKey)
    ));
    assert_eq!(vault.lock_state()?, VaultLockState::Locked);
    vault.unseal(PASSPHRASE)?;
    assert_eq!(
        vault.list_secret_names()?,
        vec!["deploy_key".to_owned(), "stripe_prod".to_owned()]
    );
    assert_eq!(
        vault.get_secret("stripe_prod")?.as_str(),
        "sk_live_second_value"
    );
    assert_eq!(vault.get_secret("deploy_key")?.as_str(), pem);
    assert!(matches!(
        vault.get_secret("missing"),
        Err(VaultError::SecretNotFound(_))
    ));
    vault.delete_secret("deploy_key")?;
    assert!(matches!(
        vault.delete_secret("deploy_key"),
        Err(VaultError::SecretNotFound(_))
    ));
    drop(vault);

    // The deletion is on disk too.
    let vault = open(tmp.path())?;
    vault.unseal(PASSPHRASE)?;
    assert_eq!(vault.list_secret_names()?, vec!["stripe_prod".to_owned()]);
    Ok(())
}

/// Opening the vault at the file path is the same as opening its folder.
#[test]
fn open_accepts_the_folder_or_the_file() -> Result<()> {
    let tmp = TempDir::new()?;
    let by_file = open(&tmp.path().join(VAULT_FILE_NAME))?;
    let by_dir = open(tmp.path())?;
    assert_eq!(by_file.vault_file_path(), by_dir.vault_file_path());
    Ok(())
}

/// Any change to the header or the ciphertext stops the unseal, and the vault stays sealed.
/// The salt, the KDF costs and the format version are bound to the ciphertext as associated
/// data, so even a change that still derives a key fails the AEAD check.
#[test]
fn a_changed_header_or_ciphertext_never_unseals() -> Result<()> {
    let tmp = TempDir::new()?;
    let original = {
        let vault = open(tmp.path())?;
        vault.initialize_with_passphrase(PASSPHRASE)?;
        vault.put_secret("api", secret("tok_tamper_check_value"))?;
        let text = std::fs::read_to_string(vault.vault_file_path())?;
        serde_json::from_str::<Value>(&text)?
    };

    let flip_b64 = |value: &Value| -> Value {
        // Change the first character to another valid Base64 character.
        let text = value.as_str().unwrap_or_default();
        let mut chars: Vec<char> = text.chars().collect();
        if let Some(first) = chars.first_mut() {
            *first = if *first == 'A' { 'B' } else { 'A' };
        }
        Value::String(chars.into_iter().collect())
    };
    type Tamper = Box<dyn Fn(&mut Value)>;
    let cases: Vec<(&str, Tamper, bool)> = vec![
        // (what, change, whether the key derivation still runs and the AEAD check refuses)
        (
            "salt",
            Box::new(move |v: &mut Value| v["salt_b64"] = flip_b64(&v["salt_b64"])),
            true,
        ),
        (
            "nonce",
            Box::new(move |v: &mut Value| v["nonce_b64"] = flip_b64(&v["nonce_b64"])),
            true,
        ),
        (
            "ciphertext",
            Box::new(move |v: &mut Value| v["ciphertext_b64"] = flip_b64(&v["ciphertext_b64"])),
            true,
        ),
        (
            "kdf memory cost within bounds",
            Box::new(|v: &mut Value| v["kdf"]["m_cost_kib"] = Value::from(32 * 1024)),
            true,
        ),
        (
            "format version",
            Box::new(|v: &mut Value| v["version"] = Value::from(2)),
            false,
        ),
        (
            "kdf algorithm",
            Box::new(|v: &mut Value| v["kdf"]["algorithm"] = Value::from("argon2i")),
            false,
        ),
        (
            "kdf passes out of bounds",
            Box::new(|v: &mut Value| v["kdf"]["t_cost"] = Value::from(1000)),
            false,
        ),
        (
            "salt length",
            Box::new(|v: &mut Value| v["salt_b64"] = Value::from("AAAA")),
            false,
        ),
        (
            "ciphertext not Base64",
            Box::new(|v: &mut Value| v["ciphertext_b64"] = Value::from("!!not base64!!")),
            false,
        ),
        (
            "not JSON",
            Box::new(|v: &mut Value| *v = Value::from("garbage")),
            false,
        ),
    ];

    for (what, tamper, derives) in cases {
        let dir = TempDir::new()?;
        let mut header = original.clone();
        tamper(&mut header);
        std::fs::write(
            dir.path().join(VAULT_FILE_NAME),
            serde_json::to_vec(&header)?,
        )?;
        let vault = open(dir.path())?;
        let result = vault.unseal(PASSPHRASE);
        if derives {
            assert!(
                matches!(result, Err(VaultError::InvalidUnsealKey)),
                "{what}: {result:?}"
            );
        } else {
            assert!(
                matches!(result, Err(VaultError::Backend(_))),
                "{what}: {result:?}"
            );
        }
        assert_eq!(vault.lock_state()?, VaultLockState::Locked, "{what}");
        assert!(
            matches!(vault.get_secret("api"), Err(VaultError::VaultLocked)),
            "{what}"
        );
    }

    // The untouched file still opens.
    let dir = TempDir::new()?;
    std::fs::write(
        dir.path().join(VAULT_FILE_NAME),
        serde_json::to_vec(&original)?,
    )?;
    let vault = open(dir.path())?;
    vault.unseal(PASSPHRASE)?;
    assert_eq!(vault.get_secret("api")?.as_str(), "tok_tamper_check_value");
    Ok(())
}
