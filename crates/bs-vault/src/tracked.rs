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
    /// Fails closed (S-M13): when a secret the store lists cannot be read, or the names cannot
    /// be listed, the scrubber still redacts what it could read but is marked
    /// [`SecretScrubber::incomplete`], and an agent turn refuses to start with it. Such a
    /// scrubber is not cached, so the next call tries again.
    ///
    /// While the store is locked its values cannot be read. The scrubber built while it was
    /// last unlocked stays in use, so secrets this process has read stay redacted. A store that
    /// was never unlocked in this process gives an empty scrubber: none of its secrets was
    /// handed out yet.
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
        let scrubber = if locked {
            // The cached scrubber is the one built while unlocked (or a copy of it).
            match cache.as_ref() {
                Some(last) => Arc::clone(&last.scrubber),
                None => Arc::new(SecretScrubber::empty()),
            }
        } else {
            let built = Arc::new(build_scrubber(self.inner.as_ref()));
            if built.incomplete().is_some() {
                // Not cached: the next call reads the store again.
                return built;
            }
            built
        };
        *cache = Some(CachedScrubber {
            generation,
            locked,
            scrubber: Arc::clone(&scrubber),
        });
        scrubber
    }
}

/// Builds the scrubber for every secret in `store`. A secret that cannot be read marks the
/// result incomplete (a secret deleted since the listing does not).
fn build_scrubber(store: &dyn SecretStore) -> SecretScrubber {
    let names = match store.list_secret_names() {
        Ok(names) => names,
        Err(err) => {
            tracing::warn!(error = %err, "could not list secrets for output scrubbing");
            return SecretScrubber::empty()
                .with_incomplete(format!("the stored secrets could not be listed: {err}"));
        }
    };
    let mut entries: Vec<(String, Zeroizing<String>)> = Vec::with_capacity(names.len());
    let mut unreadable: Vec<String> = Vec::new();
    for name in names {
        match store.get_secret(&name) {
            Ok(value) => {
                // Unpack structured browser secret JSON items so inner passwords, TOTP seeds,
                // cookies, and tokens are scrubbed individually rather than only the outer JSON.
                if name.starts_with(crate::BROWSER_SECRET_VAULT_PREFIX) {
                    if let Ok(parsed) = serde_json::from_str::<serde_json::Value>(value.as_str()) {
                        if let Some(payload_val) = parsed.get("payload") {
                            if let Ok(payload) = serde_json::from_value::<crate::BrowserSecretPayload>(
                                payload_val.clone(),
                            ) {
                                for (idx, inner) in
                                    payload.sensitive_values().into_iter().enumerate()
                                {
                                    entries.push((
                                        format!("{name}#inner{idx}"),
                                        Zeroizing::new(inner),
                                    ));
                                }
                            }
                        }
                    }
                }
                entries.push((name, value));
            }
            Err(VaultError::SecretNotFound(_)) => {}
            Err(err) => {
                tracing::warn!(secret = %name, error = %err, "could not read a secret for output scrubbing");
                unreadable.push(name);
            }
        }
    }
    let scrubber = match SecretScrubber::from_secrets(entries) {
        Ok(scrubber) => scrubber,
        Err(err) => {
            tracing::warn!(error = %err, "could not build the output scrubber");
            return SecretScrubber::empty()
                .with_incomplete(format!("the output scrubber could not be built: {err}"));
        }
    };
    if unreadable.is_empty() {
        scrubber
    } else {
        scrubber.with_incomplete(format!(
            "the stored secret(s) {} could not be read, so they could not be redacted from \
             agent output",
            unreadable.join(", ")
        ))
    }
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

        // Locked: the values cannot be read, but what was read stays redacted.
        inner.set_locked(true);
        assert_eq!(
            store.scrubber().scrub_str("tok_abcdef1234"),
            "<REDACTED:api>"
        );
        assert_eq!(store.scrubber().incomplete(), None);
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

    /// A store whose `get_secret` fails for one name (a Keychain item the app may not read).
    struct OneUnreadable {
        inner: InMemorySecretStore,
        broken: &'static str,
    }

    impl SecretStore for OneUnreadable {
        fn put_secret(&self, name: &str, value: Zeroizing<String>) -> Result<(), VaultError> {
            self.inner.put_secret(name, value)
        }
        fn get_secret(&self, name: &str) -> Result<Zeroizing<String>, VaultError> {
            if name == self.broken {
                return Err(VaultError::Backend("access denied".to_owned()));
            }
            self.inner.get_secret(name)
        }
        fn delete_secret(&self, name: &str) -> Result<(), VaultError> {
            self.inner.delete_secret(name)
        }
        fn list_secret_names(&self) -> Result<Vec<String>, VaultError> {
            self.inner.list_secret_names()
        }
        fn is_locked(&self) -> bool {
            false
        }
    }

    /// Review-3 S-M13: a secret that cannot be read is not silently dropped. The scrubber
    /// says it is incomplete (and a turn refuses it), and it is not cached.
    #[test]
    fn an_unreadable_secret_marks_the_scrubber_incomplete() -> Result<()> {
        let backing = OneUnreadable {
            inner: InMemorySecretStore::new(),
            broken: "locked_item",
        };
        backing.put_secret("api", Zeroizing::new("tok_abcdef1234".to_owned()))?;
        backing.put_secret("locked_item", Zeroizing::new("hidden_value_77".to_owned()))?;
        let store = TrackedSecretStore::new(Arc::new(backing) as Arc<dyn SecretStore>);

        let scrubber = store.scrubber();
        let reason = scrubber.incomplete().unwrap_or_default().to_owned();
        assert!(reason.contains("locked_item"), "{reason}");
        assert!(!reason.contains("hidden_value_77"), "{reason}");
        // What could be read is still redacted.
        assert_eq!(scrubber.scrub_str("tok_abcdef1234"), "<REDACTED:api>");
        // Not cached: the store is read again on the next call.
        assert!(!Arc::ptr_eq(&scrubber, &store.scrubber()));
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
