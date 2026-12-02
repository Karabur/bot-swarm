//! The security layer: a closed base profile plus sandbox extensions.
//!
//! - [`kernel`] builds the base profile, merges what extensions contribute, and enforces the
//!   fixed rules. It is not extensible.
//! - [`contract`] is the public surface of an extension.
//! - [`extensions`] holds the built-in extensions. Each one is self-contained.
//! - [`host`] is the production [`ExtensionHost`].
//!
//! Short rule: extensions wire, brokers hold, the kernel decides, the backend enforces.
//! Design: `docs/plan/spikes/res-4-sandbox-extensions-design.md`.

pub mod contract;
pub mod extensions;
pub mod host;
pub mod kernel;

pub use contract::{
    AccessRequest, Applicability, BrokerSpec, Ceiling, Contribution, Decision, ExtensionError,
    ExtensionHost, ExtensionManifest, FsAccess, FsRule, GeneratedFile, PathScope, SandboxExtension,
    SecretRef, SessionSecurityContext, UserNotice, SECRET_KIND_SSH_KEY,
};
pub use extensions::git::{risky_git_config_keys, GitExtension, GIT_EXTENSION_ID};
pub use extensions::ssh::{SshExtension, SSH_EXTENSION_ID};
pub use host::SystemExtensionHost;
pub use kernel::{
    BaseGrants, ProvenanceEntry, SecurityError, SecurityKernel, SessionPlan, SkippedExtension,
    INHERITED_ENV_ALLOWLIST, PROVENANCE_BASE, SESSION_DIR_NAME,
};
