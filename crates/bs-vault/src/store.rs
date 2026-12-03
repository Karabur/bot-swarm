//! Core secret storage trait, sink policy types, vault errors, and in-memory test store.

use bs_proto::SessionId;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::RwLock;
use thiserror::Error;
use zeroize::Zeroizing;

/// Policy governing where and how a stored secret may be injected.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct SecretSinkPolicy {
    /// Hostnames permitted to receive this secret over HTTPS (case-insensitive).
    pub allowed_domains: Vec<String>,
    /// Whether this secret may be provided via `SUDO_ASKPASS`.
    pub allow_sudo_askpass: bool,
    /// Whether this secret may be used as an SSH key / passphrase.
    pub allow_ssh_key: bool,
    /// Whether each resolution requires an interactive user approval prompt.
    pub require_per_use_approval: bool,
}

/// Non-sensitive metadata describing a stored secret and its sink policy.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SecretMetadata {
    /// Unique name of the secret (e.g., `"stripe_prod"`).
    pub name: String,
    /// Sink policy controlling where the secret can be injected.
    #[serde(flatten)]
    pub policy: SecretSinkPolicy,
}

impl SecretMetadata {
    /// Creates metadata for a named secret with the given sink policy.
    pub fn new(name: impl Into<String>, policy: SecretSinkPolicy) -> Self {
        Self {
            name: name.into(),
            policy,
        }
    }
}

/// Destination sink requesting resolution of a secret lease.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum SinkTarget {
    /// Outbound HTTPS request to the given hostname (without port or scheme).
    HttpsDomain(String),
    /// Local `SUDO_ASKPASS` socket prompt.
    SudoAskpass,
    /// SSH agent / key operation.
    SshKey,
}

/// Errors returned by vault storage, lease resolution, and scrubbing operations.
#[derive(Debug, Error)]
pub enum VaultError {
    /// The requested secret does not exist in the store.
    #[error("secret not found: {0}")]
    SecretNotFound(String),

    /// The vault is currently locked and cannot read or mutate secrets.
    #[error("vault is locked")]
    VaultLocked,

    /// The encrypted disk vault has not been initialized yet.
    #[error("vault is not initialized")]
    VaultUninitialized,

    /// Attempted to initialize an encrypted disk vault that already exists.
    #[error("vault is already initialized")]
    VaultAlreadyInitialized,

    /// The supplied unseal passphrase or key failed AEAD verification.
    #[error("invalid unseal key or passphrase")]
    InvalidUnsealKey,

    /// Too many wrong passphrases in a row: unseal attempts are refused for a while.
    #[error("too many failed unseal attempts; try again in {retry_after_secs} s")]
    UnsealThrottled {
        /// Seconds until the next attempt is accepted.
        retry_after_secs: u64,
    },

    /// A new vault passphrase is too weak.
    #[error("passphrase too weak: {0}")]
    WeakPassphrase(String),

    /// The secret name was empty or contained reserved delimiter characters.
    #[error("invalid secret name: {0}")]
    InvalidSecretName(String),

    /// No active lease matches the provided placeholder token.
    #[error("lease not found or invalid placeholder")]
    LeaseNotFound,

    /// The lease's TTL has elapsed.
    #[error("lease has expired")]
    LeaseExpired,

    /// The lease is bound to a different session than the caller.
    #[error("lease does not belong to session {0}")]
    SessionMismatch(SessionId),

    /// The target HTTPS domain is not permitted by the secret's sink policy.
    #[error("domain '{domain}' is not allowed for secret '{secret_name}'")]
    DomainNotAllowed {
        /// Name of the secret whose policy rejected the domain.
        secret_name: String,
        /// Target domain that was rejected.
        domain: String,
    },

    /// The requested non-HTTPS sink is not permitted by the secret's sink policy.
    #[error("sink target '{sink}' is not allowed for secret '{secret_name}'")]
    SinkNotAllowed {
        /// Name of the secret whose policy rejected the sink.
        secret_name: String,
        /// Human-readable sink identifier.
        sink: String,
    },

    /// The secret needs the user's approval for each use, and no approval was given.
    #[error("secret '{0}' needs approval for each use")]
    PerUseApprovalRequired(String),

    /// An underlying OS keychain or storage backend failure occurred.
    #[error("secret store backend error: {0}")]
    Backend(String),

    /// Failed to construct the Aho-Corasick secret scrubber.
    #[error("scrubber construction error: {0}")]
    Scrubber(String),

    /// `SUDO_ASKPASS` broker or client error.
    #[error("askpass error: {0}")]
    Askpass(String),

    /// Interactive `SUDO_ASKPASS` approval was denied by the approver.
    #[error("askpass request rejected")]
    AskpassRejected,

    /// The supplied HTTP URL was malformed or missing a host.
    #[error("invalid HTTP URL: {0}")]
    InvalidHttpUrl(String),

    /// Secret substitution was attempted over a non-HTTPS scheme.
    #[error("HTTPS scheme required when substituting secrets, got '{0}'")]
    InsecureScheme(String),

    /// Outbound HTTP request execution failed.
    #[error("HTTP transport error: {0}")]
    HttpTransport(String),

    /// An internal synchronization lock was poisoned.
    #[error("internal lock poisoned")]
    LockPoisoned,
}

/// Validates a secret name so it cannot collide with lease placeholder delimiters.
pub(crate) fn validate_secret_name(name: &str) -> Result<(), VaultError> {
    if name.is_empty()
        || name.chars().any(char::is_whitespace)
        || name.contains(':')
        || name.contains('{')
        || name.contains('}')
    {
        return Err(VaultError::InvalidSecretName(name.to_owned()));
    }
    Ok(())
}

/// Abstraction over a backend holding raw zeroized secret values.
pub trait SecretStore: Send + Sync {
    /// Stores or overwrites a secret value under `name`.
    fn put_secret(&self, name: &str, value: Zeroizing<String>) -> Result<(), VaultError>;

    /// Retrieves a secret value by `name`.
    fn get_secret(&self, name: &str) -> Result<Zeroizing<String>, VaultError>;

    /// Deletes a secret by `name`.
    fn delete_secret(&self, name: &str) -> Result<(), VaultError>;

    /// Lists the names of secrets currently stored in the vault.
    fn list_secret_names(&self) -> Result<Vec<String>, VaultError>;

    /// Returns `true` if the secret store is currently locked.
    fn is_locked(&self) -> bool;
}

/// Thread-safe in-memory [`SecretStore`] for unit tests and ephemeral runs.
#[derive(Debug, Default)]
pub struct InMemorySecretStore {
    secrets: RwLock<HashMap<String, Zeroizing<String>>>,
    locked: AtomicBool,
}

impl InMemorySecretStore {
    /// Creates an empty, unlocked in-memory secret store.
    pub fn new() -> Self {
        Self::default()
    }

    /// Sets the lock state of the in-memory store (useful in tests).
    pub fn set_locked(&self, locked: bool) {
        self.locked.store(locked, Ordering::SeqCst);
    }

    fn ensure_unlocked(&self) -> Result<(), VaultError> {
        if self.is_locked() {
            return Err(VaultError::VaultLocked);
        }
        Ok(())
    }
}

impl SecretStore for InMemorySecretStore {
    fn put_secret(&self, name: &str, value: Zeroizing<String>) -> Result<(), VaultError> {
        self.ensure_unlocked()?;
        validate_secret_name(name)?;
        let mut guard = self.secrets.write().map_err(|_| VaultError::LockPoisoned)?;
        guard.insert(name.to_owned(), value);
        Ok(())
    }

    fn get_secret(&self, name: &str) -> Result<Zeroizing<String>, VaultError> {
        self.ensure_unlocked()?;
        let guard = self.secrets.read().map_err(|_| VaultError::LockPoisoned)?;
        guard
            .get(name)
            .cloned()
            .ok_or_else(|| VaultError::SecretNotFound(name.to_owned()))
    }

    fn delete_secret(&self, name: &str) -> Result<(), VaultError> {
        self.ensure_unlocked()?;
        let mut guard = self.secrets.write().map_err(|_| VaultError::LockPoisoned)?;
        guard
            .remove(name)
            .map(|_| ())
            .ok_or_else(|| VaultError::SecretNotFound(name.to_owned()))
    }

    fn list_secret_names(&self) -> Result<Vec<String>, VaultError> {
        self.ensure_unlocked()?;
        let guard = self.secrets.read().map_err(|_| VaultError::LockPoisoned)?;
        let mut names: Vec<String> = guard.keys().cloned().collect();
        names.sort();
        Ok(names)
    }

    fn is_locked(&self) -> bool {
        self.locked.load(Ordering::SeqCst)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::Result;

    #[test]
    fn in_memory_store_crud_and_lock() -> Result<()> {
        let store = InMemorySecretStore::new();
        assert!(!store.is_locked());
        assert!(store.list_secret_names()?.is_empty());

        store.put_secret("stripe_prod", Zeroizing::new("sk_live_abc123".to_owned()))?;
        store.put_secret("alpha_key", Zeroizing::new("ak_123456".to_owned()))?;

        assert_eq!(
            store.list_secret_names()?,
            vec!["alpha_key".to_owned(), "stripe_prod".to_owned()]
        );
        assert_eq!(store.get_secret("stripe_prod")?.as_str(), "sk_live_abc123");

        store.set_locked(true);
        assert!(store.is_locked());
        assert!(matches!(
            store.get_secret("stripe_prod"),
            Err(VaultError::VaultLocked)
        ));
        assert!(matches!(
            store.put_secret("x", Zeroizing::new("123456".to_owned())),
            Err(VaultError::VaultLocked)
        ));

        store.set_locked(false);
        store.delete_secret("alpha_key")?;
        assert!(matches!(
            store.get_secret("alpha_key"),
            Err(VaultError::SecretNotFound(_))
        ));
        assert!(matches!(
            store.delete_secret("alpha_key"),
            Err(VaultError::SecretNotFound(_))
        ));
        Ok(())
    }

    #[test]
    fn invalid_secret_names_rejected() {
        let store = InMemorySecretStore::new();
        for bad in ["", "bad:name", "has space", "{brace}", "a}b"] {
            let res = store.put_secret(bad, Zeroizing::new("secret_val".to_owned()));
            assert!(
                matches!(res, Err(VaultError::InvalidSecretName(_))),
                "expected InvalidSecretName for {bad:?}"
            );
        }
    }
}
