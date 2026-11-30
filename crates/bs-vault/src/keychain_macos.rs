//! macOS Login Keychain backend for [`crate::store::SecretStore`].

#[cfg(target_os = "macos")]
mod inner {
    use crate::store::{validate_secret_name, SecretStore, VaultError};
    use keyring::Entry;
    use std::collections::BTreeSet;
    use std::sync::RwLock;
    use zeroize::Zeroizing;

    const KEYCHAIN_SERVICE: &str = "dev.botswarm.vault";

    /// macOS Keychain-backed [`SecretStore`] storing secrets under service `"dev.botswarm.vault"`.
    #[derive(Debug, Default)]
    pub struct MacOsKeychainStore {
        known_names: RwLock<BTreeSet<String>>,
    }

    impl MacOsKeychainStore {
        /// Creates a new macOS Keychain secret store handle.
        pub fn new() -> Self {
            Self::default()
        }

        fn entry(name: &str) -> Result<Entry, VaultError> {
            Entry::new(KEYCHAIN_SERVICE, name).map_err(|err| VaultError::Backend(err.to_string()))
        }
    }

    impl SecretStore for MacOsKeychainStore {
        fn put_secret(&self, name: &str, value: Zeroizing<String>) -> Result<(), VaultError> {
            validate_secret_name(name)?;
            let entry = Self::entry(name)?;
            entry
                .set_password(value.as_str())
                .map_err(|err| VaultError::Backend(err.to_string()))?;
            let mut guard = self
                .known_names
                .write()
                .map_err(|_| VaultError::LockPoisoned)?;
            guard.insert(name.to_owned());
            Ok(())
        }

        fn get_secret(&self, name: &str) -> Result<Zeroizing<String>, VaultError> {
            validate_secret_name(name)?;
            let entry = Self::entry(name)?;
            match entry.get_password() {
                Ok(secret) => Ok(Zeroizing::new(secret)),
                Err(keyring::Error::NoEntry) => Err(VaultError::SecretNotFound(name.to_owned())),
                Err(err) => Err(VaultError::Backend(err.to_string())),
            }
        }

        fn delete_secret(&self, name: &str) -> Result<(), VaultError> {
            validate_secret_name(name)?;
            let entry = Self::entry(name)?;
            match entry.delete_credential() {
                Ok(()) => {
                    let mut guard = self
                        .known_names
                        .write()
                        .map_err(|_| VaultError::LockPoisoned)?;
                    guard.remove(name);
                    Ok(())
                }
                Err(keyring::Error::NoEntry) => Err(VaultError::SecretNotFound(name.to_owned())),
                Err(err) => Err(VaultError::Backend(err.to_string())),
            }
        }

        fn list_secret_names(&self) -> Result<Vec<String>, VaultError> {
            let guard = self
                .known_names
                .read()
                .map_err(|_| VaultError::LockPoisoned)?;
            Ok(guard.iter().cloned().collect())
        }

        fn is_locked(&self) -> bool {
            false
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use anyhow::Result;

        #[test]
        #[ignore = "requires interactive macOS keychain"]
        fn macos_keychain_round_trip() -> Result<()> {
            let store = MacOsKeychainStore::new();
            let key = "bs_vault_test_keychain_roundtrip";
            store.put_secret(key, Zeroizing::new("super_secret_test_value".to_owned()))?;
            let fetched = store.get_secret(key)?;
            assert_eq!(fetched.as_str(), "super_secret_test_value");
            assert!(store.list_secret_names()?.contains(&key.to_owned()));
            store.delete_secret(key)?;
            assert!(matches!(
                store.get_secret(key),
                Err(VaultError::SecretNotFound(_))
            ));
            Ok(())
        }
    }
}

#[cfg(target_os = "macos")]
pub use inner::MacOsKeychainStore;
