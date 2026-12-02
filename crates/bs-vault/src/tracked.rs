//! A secret store that knows when its contents change, and the scrubber that follows it.
//!
//! Every secret in the store must be redacted from agent output, API error bodies, audit views
//! and upstream diffs. A scrubber built once at startup misses secrets added later (and is
//! empty while a vault is sealed). [`TrackedSecretStore`] rebuilds its scrubber only when the
//! store changed or its lock state changed, so the Keychain is not read on every turn.

use crate::scrubber::SecretScrubber;
use crate::store::{SecretStore, VaultError};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use zeroize::Zeroizing;

/// Gives the scrubber to use now. It may change while the app runs.
pub trait ScrubberSource: Send + Sync {
    /// The scrubber for the secrets known at this moment.
    fn current(&self) -> Arc<SecretScrubber>;
}

impl ScrubberSource for SecretScrubber {
    fn current(&self) -> Arc<SecretScrubber> {
        Arc::new(self.clone())
    }
}

struct CachedScrubber {
    generation: u64,
    locked: bool,
    scrubber: Arc<SecretScrubber>,
}

/// Wraps a [`SecretStore`]: counts its changes and keeps a matching [`SecretScrubber`].
pub struct TrackedSecretStore {
    inner: Arc<dyn SecretStore>,
    generation: AtomicU64,
    cache: Mutex<Option<CachedScrubber>>,
}

impl std::fmt::Debug for TrackedSecretStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TrackedSecretStore")
            .field("generation", &self.generation.load(Ordering::SeqCst))
            .finish_non_exhaustive()
    }
}

impl TrackedSecretStore {
    /// Tracks `inner`. All writes must go through the returned store.
    pub fn new(inner: Arc<dyn SecretStore>) -> Self {
        Self {
            inner,
            generation: AtomicU64::new(0),
            cache: Mutex::new(None),
        }
    }

    /// Marks the store as changed, for a change made outside this wrapper.
    pub fn invalidate(&self) {
        self.generation.fetch_add(1, Ordering::SeqCst);
    }

    /// The scrubber for all secrets in the store. Built again only after a change.
    ///
    /// A secret that cannot be read is left out (and logged); the others are still scrubbed.
    /// While the store is locked, the scrubber is empty.
    pub fn scrubber(&self) -> Arc<SecretScrubber> {
        let mut cache = self.cache.lock().unwrap_or_else(|p| p.into_inner());
        let generation = self.generation.load(Ordering::SeqCst);
        let locked = self.inner.is_locked();
        if let Some(cached) = cache
            .as_ref()
            .filter(|c| c.generation == generation && c.locked == locked)
        {
            return Arc::clone(&cached.scrubber);
        }
        let scrubber = Arc::new(if locked {
            SecretScrubber::empty()
        } else {
            build_scrubber(self.inner.as_ref())
        });
        *cache = Some(CachedScrubber {
            generation,
            locked,
            scrubber: Arc::clone(&scrubber),
        });
        scrubber
    }
}

fn build_scrubber(store: &dyn SecretStore) -> SecretScrubber {
    let names = match store.list_secret_names() {
        Ok(names) => names,
        Err(err) => {
            tracing::warn!(error = %err, "could not list secrets for output scrubbing");
            return SecretScrubber::empty();
        }
    };
    let mut entries: Vec<(String, Zeroizing<String>)> = Vec::with_capacity(names.len());
    for name in names {
        match store.get_secret(&name) {
            Ok(value) => entries.push((name, value)),
            Err(err) => {
                tracing::warn!(secret = %name, error = %err, "could not read a secret for output scrubbing");
            }
        }
    }
    SecretScrubber::from_secrets(entries).unwrap_or_else(|err| {
        tracing::warn!(error = %err, "could not build the output scrubber");
        SecretScrubber::empty()
    })
}

impl ScrubberSource for TrackedSecretStore {
    fn current(&self) -> Arc<SecretScrubber> {
        self.scrubber()
    }
}

impl SecretStore for TrackedSecretStore {
    fn put_secret(&self, name: &str, value: Zeroizing<String>) -> Result<(), VaultError> {
        let result = self.inner.put_secret(name, value);
        self.invalidate();
        result
    }

    fn get_secret(&self, name: &str) -> Result<Zeroizing<String>, VaultError> {
        self.inner.get_secret(name)
    }

    fn delete_secret(&self, name: &str) -> Result<(), VaultError> {
        let result = self.inner.delete_secret(name);
        self.invalidate();
        result
    }

    fn list_secret_names(&self) -> Result<Vec<String>, VaultError> {
        self.inner.list_secret_names()
    }

    fn is_locked(&self) -> bool {
        self.inner.is_locked()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::InMemorySecretStore;
    use anyhow::Result;

    #[test]
    fn scrubber_follows_changes_and_lock_state() -> Result<()> {
        let inner = Arc::new(InMemorySecretStore::new());
        let store = TrackedSecretStore::new(Arc::clone(&inner) as Arc<dyn SecretStore>);
        assert_eq!(
            store.scrubber().scrub_str("tok_abcdef1234"),
            "tok_abcdef1234"
        );

        store.put_secret("api", Zeroizing::new("tok_abcdef1234".to_owned()))?;
        assert_eq!(
            store.scrubber().scrub_str("x tok_abcdef1234"),
            "x <REDACTED:api>"
        );

        // Unchanged store: the same scrubber is reused.
        let first = store.scrubber();
        assert!(Arc::ptr_eq(&first, &store.scrubber()));

        inner.set_locked(true);
        assert_eq!(
            store.scrubber().scrub_str("tok_abcdef1234"),
            "tok_abcdef1234"
        );
        inner.set_locked(false);
        assert_eq!(
            store.current().scrub_str("tok_abcdef1234"),
            "<REDACTED:api>"
        );

        store.delete_secret("api")?;
        assert_eq!(
            store.scrubber().scrub_str("tok_abcdef1234"),
            "tok_abcdef1234"
        );
        Ok(())
    }

    #[test]
    fn a_change_made_outside_needs_invalidate() -> Result<()> {
        let inner = Arc::new(InMemorySecretStore::new());
        let store = TrackedSecretStore::new(Arc::clone(&inner) as Arc<dyn SecretStore>);
        let _ = store.scrubber();
        inner.put_secret("late", Zeroizing::new("late_value_99".to_owned()))?;
        assert_eq!(store.scrubber().scrub_str("late_value_99"), "late_value_99");
        store.invalidate();
        assert_eq!(
            store.scrubber().scrub_str("late_value_99"),
            "<REDACTED:late>"
        );
        Ok(())
    }
}
