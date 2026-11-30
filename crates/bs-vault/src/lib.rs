//! Secret storage, Aho-Corasick output scrubbing, HTTP credential proxy, and SUDO_ASKPASS helpers.

pub mod askpass;
pub mod keychain_macos;
pub mod leases;
pub mod scrubber;
pub mod store;

pub use askpass::{
    run_askpass_client_from_env, run_askpass_client_with_params, AskpassApprover,
    AskpassBoxFuture, AskpassBroker, ENV_ASKPASS_NONCE, ENV_ASKPASS_SOCK,
};
#[cfg(target_os = "macos")]
pub use keychain_macos::MacOsKeychainStore;
pub use leases::SecretLeaseManager;
pub use scrubber::{
    ScrubbingLineReader, ScrubbingReader, SecretScrubber, MIN_SCRUB_SECRET_LEN,
};
pub use store::{
    InMemorySecretStore, SecretMetadata, SecretSinkPolicy, SecretStore, SinkTarget, VaultError,
};
