//! macOS Login Keychain backend for [`crate::store::SecretStore`].

#[cfg(target_os = "macos")]
mod inner {
    use crate::store::{validate_secret_name, SecretStore, VaultError};
    use keyring::Entry;
    use security_framework::item::{ItemClass, ItemSearchOptions, Limit};
    use std::collections::BTreeSet;
    use zeroize::Zeroizing;

    const KEYCHAIN_SERVICE: &str = "dev.botswarm.vault";
    /// `errSecItemNotFound`: a search found nothing.
    const ERR_SEC_ITEM_NOT_FOUND: i32 = -25300;

    /// macOS Keychain-backed [`SecretStore`] storing secrets under service `"dev.botswarm.vault"`.
    #[derive(Debug, Default)]
    pub struct MacOsKeychainStore {
        _private: (),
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
                .map_err(|err| VaultError::Backend(err.to_string()))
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
                Ok(()) => Ok(()),
                Err(keyring::Error::NoEntry) => Err(VaultError::SecretNotFound(name.to_owned())),
                Err(err) => Err(VaultError::Backend(err.to_string())),
            }
        }

        /// Lists the items of the Bot Swarm service in the Keychain.
        ///
        /// Only the item attributes are read, not the values. So the Keychain does not ask the
        /// user, and names written by an earlier run of the app are listed too.
        fn list_secret_names(&self) -> Result<Vec<String>, VaultError> {
            let found = ItemSearchOptions::new()
                .class(ItemClass::generic_password())
                .service(KEYCHAIN_SERVICE)
                .load_attributes(true)
                .limit(Limit::All)
                .search();
            let results = match found {
                Ok(results) => results,
                Err(err) if err.code() == ERR_SEC_ITEM_NOT_FOUND => return Ok(Vec::new()),
                Err(err) => return Err(VaultError::Backend(err.to_string())),
            };
            let names: BTreeSet<String> = results
                .iter()
                .filter_map(|result| result.simplify_dict())
                .filter_map(|attributes| attributes.get("acct").cloned())
                .filter(|name| validate_secret_name(name).is_ok())
                .collect();
            Ok(names.into_iter().collect())
        }

        /// Always `false`: the login Keychain has no lock state this store can rely on. It is
        /// unlocked with the user's session, and while it is locked macOS asks the user (or a
        /// read fails) instead of the store refusing up front. A read that fails is what
        /// counts: [`crate::TrackedSecretStore`] then marks its scrubber incomplete and agent
        /// turns refuse to start, so this value can never make redaction weaker.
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
            // A new handle (a new app run) lists the item too.
            assert!(MacOsKeychainStore::new()
                .list_secret_names()?
                .contains(&key.to_owned()));
            store.delete_secret(key)?;
            assert!(!MacOsKeychainStore::new()
                .list_secret_names()?
                .contains(&key.to_owned()));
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
