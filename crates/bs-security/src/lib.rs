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
pub mod grants;
pub mod host;
pub mod kernel;
pub mod settings;

pub use contract::{
    host_matches, host_pattern_within, AccessRequest, Applicability, AuthScheme, BrokerSpec,
    Ceiling, Contribution, Decision, ExtensionError, ExtensionHost, ExtensionManifest, FsAccess,
    FsRule, GatewayEndpoint, GeneratedFile, HttpRoute, NetRule, NetworkMode, PathScope,
    RouteCredential, SandboxExtension, SecretOwner, SecretRef, SessionSecurityContext,
    SocketFilterPolicy, UserNotice, SECRET_KIND_GITHUB_TOKEN, SECRET_KIND_GIT_HTTPS,
    SECRET_KIND_SSH_KEY,
};
pub use extensions::docker::{DockerExtension, DOCKER_EXTENSION_ID};
pub use extensions::gh::{
    gh_placeholder_token, GhExtension, GH_EXTENSION_ID, GH_PLACEHOLDER_TOKEN,
};
pub use extensions::git::{risky_git_config_keys, GitExtension, GIT_EXTENSION_ID};
pub use extensions::self_dev::{SelfDevExtension, SELF_DEV_EXTENSION_ID, SELF_DEV_REPO_MARKER};
pub use extensions::ssh::{ssh_proxy_command_script, SshExtension, SSH_EXTENSION_ID};
pub use extensions::toolchain::{ToolchainExtension, TOOLCHAIN_CACHE_DIR, TOOLCHAIN_EXTENSION_ID};
pub use grants::{covers, describe_request, grant_key, Grant, GrantScope, GrantSet};
pub use host::{session_git_common_dir, trusted_git_common_dir, SystemExtensionHost};
pub use kernel::{
    BaseGrants, ProvenanceEntry, SecurityError, SecurityKernel, SessionPlan, SkippedExtension,
    INHERITED_ENV_ALLOWLIST, PROVENANCE_BASE, PROVENANCE_GRANT, SESSION_DIR_NAME,
};
pub use settings::{
    LinkedSshKey, ScopeSettings, SecuritySettings, DEFAULT_EGRESS_ALLOWLIST, SETTINGS_KEY,
};
