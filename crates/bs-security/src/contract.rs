//! The sandbox-extension contract: what an extension is told, and what it may ask for.
//!
//! Built-in extensions are Rust types that implement [`SandboxExtension`]. Package extensions
//! (later) produce the same [`Contribution`] through a script. Both go through the same checks in
//! the [`crate::kernel`], so a built-in has no private door.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use bs_proto::{BotId, ProjectId, SessionId, SessionKind};
use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Facts about one session that extensions may use to decide what to contribute.
#[derive(Debug, Clone)]
pub struct SessionSecurityContext {
    /// Session that is about to run.
    pub session_id: SessionId,
    /// Kind of the session (`chat`, `task`, `automation`).
    pub session_kind: SessionKind,
    /// Bot that owns the session, if any.
    pub bot_id: Option<BotId>,
    /// Display name of the Bot, if any.
    pub bot_name: Option<String>,
    /// Project of the session, if any.
    pub project_id: Option<ProjectId>,
    /// Directory the agent works in (task worktree, project repository or Bot workspace).
    pub workspace_root: PathBuf,
    /// Kernel-owned directory for this session's generated files. The agent can read it but
    /// cannot write it.
    pub session_dir: PathBuf,
    /// The session's private, writable temp directory.
    pub session_tmp: PathBuf,
    /// Kernel-owned directory for this session's broker sockets. It lies outside the sandbox
    /// grants and has a short path (Unix socket paths are limited to about 100 bytes).
    pub socket_dir: PathBuf,
}

impl SessionSecurityContext {
    /// Directory that holds the generated files of extension `extension_id`.
    pub fn extension_dir(&self, extension_id: &str) -> PathBuf {
        self.session_dir.join(sanitize_id(extension_id))
    }

    /// Path of broker socket `name` of extension `extension_id`.
    pub fn socket_path(&self, name: &str) -> PathBuf {
        self.socket_dir.join(name)
    }

    /// Absolute path of generated file `name` of extension `extension_id`.
    pub fn file_path(&self, extension_id: &str, name: &str) -> PathBuf {
        self.extension_dir(extension_id).join(name)
    }
}

fn sanitize_id(raw: &str) -> String {
    raw.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

/// The only way an extension reaches the host. It gives lookups, never secret values, file
/// contents or process spawning.
pub trait ExtensionHost: Send + Sync {
    /// Absolute path of host executable `name`, if it is installed.
    fn find_host_binary(&self, name: &str) -> Option<PathBuf>;
    /// Directory of the active developer toolchain (the Xcode or Command Line Tools
    /// `Developer` directory on macOS), if one is installed.
    fn developer_dir(&self) -> Option<PathBuf>;
    /// Whether `path` is an existing directory.
    fn is_dir(&self, path: &Path) -> bool;
    /// Whether `path` is an existing regular file.
    fn is_file(&self, path: &Path) -> bool;
    /// Value of host environment variable `name`, if it is set.
    fn host_env(&self, name: &str) -> Option<String>;
    /// The common git directory of the repository at `workspace`: `<workspace>/.git` for a
    /// normal repository, the main repository's `.git` for a linked worktree. `None` when
    /// `workspace` is not the root of a repository.
    fn git_common_dir(&self, workspace: &Path) -> Option<PathBuf>;
    /// References to the vault secrets of `kind` that this session may use (for example
    /// `ssh-key`). A reference names a secret; it never carries the value.
    fn secret_refs(&self, _kind: &str, _ctx: &SessionSecurityContext) -> Vec<SecretRef> {
        Vec::new()
    }
}

/// Secret kind of Bot Swarm-owned SSH keys, for [`ExtensionHost::secret_refs`].
pub const SECRET_KIND_SSH_KEY: &str = "ssh-key";

/// A reference to a vault secret. Extensions pass it to a broker; they never see the value.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SecretRef {
    /// Vault name of the secret.
    pub name: String,
    /// Plain description for notices, for example `Bot bot_main (SHA256:…)`. Never the value.
    pub label: String,
}

/// A broker primitive that Core must start outside the sandbox for this session.
///
/// Extensions choose and configure primitives; they cannot add one. A primitive is the only
/// code that touches secret bytes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "broker", rename_all = "snake_case")]
pub enum BrokerSpec {
    /// A private `ssh-agent` that holds the referenced keys and listens on `socket`.
    SshAgent {
        /// Socket path, inside [`SessionSecurityContext::socket_dir`].
        socket: PathBuf,
        /// Keys to load.
        keys: Vec<SecretRef>,
    },
}

impl BrokerSpec {
    /// Kind name used in a [`Ceiling`].
    pub fn kind(&self) -> &'static str {
        match self {
            Self::SshAgent { .. } => "ssh_agent",
        }
    }

    /// The socket this broker listens on.
    pub fn socket(&self) -> &Path {
        match self {
            Self::SshAgent { socket, .. } => socket,
        }
    }
}

/// A place that a [`Ceiling`] can name without knowing the concrete session paths.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PathScope {
    /// The session's workspace root and everything below it.
    Workspace,
    /// The extension's own directory of generated files.
    ExtensionDir,
    /// The active developer toolchain directory.
    DeveloperDir,
    /// The common git directory of the workspace repository (see
    /// [`ExtensionHost::git_common_dir`]).
    GitCommonDir,
    /// One fixed absolute path and everything below it.
    Absolute(PathBuf),
}

/// The most an extension may ever contribute. The user approves the ceiling; the kernel refuses
/// any [`Contribution`] that goes beyond it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ceiling {
    /// Environment variables the extension may set (exact names).
    #[serde(default)]
    pub env: Vec<String>,
    /// Where the extension may grant read access.
    #[serde(default)]
    pub fs_read: Vec<PathScope>,
    /// Where the extension may grant write access.
    #[serde(default)]
    pub fs_write: Vec<PathScope>,
    /// Where the extension may add directories to `PATH`.
    #[serde(default)]
    pub path_prepend: Vec<PathScope>,
    /// `AF_UNIX` sockets outside the session directory that the extension may open. Each one is
    /// a host socket, so each one needs the user's approval.
    #[serde(default)]
    pub external_unix_sockets: Vec<PathBuf>,
    /// Kinds of broker primitive the extension may ask for ([`BrokerSpec::kind`]).
    #[serde(default)]
    pub brokers: Vec<String>,
}

/// Static description of an extension.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExtensionManifest {
    /// Stable identifier, for example `bundled.sandbox.git`.
    pub id: String,
    /// Version of the extension.
    pub version: String,
    /// One sentence for Settings: what this extension opens.
    pub description: String,
    /// Identifiers of extensions that must be enabled for this one to work.
    #[serde(default)]
    pub uses: Vec<String>,
    /// The most this extension may contribute.
    #[serde(default)]
    pub ceiling: Ceiling,
}

/// Whether an extension has anything to do for a session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Applicability {
    /// The extension contributes to this session.
    Applies,
    /// The extension has nothing to do here, for this reason (shown in Settings).
    NotApplicable(String),
}

/// Kind of filesystem access in an [`FsRule`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FsAccess {
    /// Read access to the path and everything below it.
    Read,
    /// Read and write access to the path and everything below it.
    Write,
    /// The path stays readable but can never be written, even inside a writable path.
    DenyWrite,
    /// The path can be neither read nor written.
    Deny,
}

/// One filesystem rule asked for by an extension.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FsRule {
    /// Kind of access.
    pub access: FsAccess,
    /// Absolute path the rule applies to.
    pub path: PathBuf,
}

impl FsRule {
    /// Read access to `path`.
    pub fn read(path: impl Into<PathBuf>) -> Self {
        Self {
            access: FsAccess::Read,
            path: path.into(),
        }
    }

    /// Read and write access to `path`.
    pub fn write(path: impl Into<PathBuf>) -> Self {
        Self {
            access: FsAccess::Write,
            path: path.into(),
        }
    }

    /// Makes `path` read-only even inside a writable path.
    pub fn deny_write(path: impl Into<PathBuf>) -> Self {
        Self {
            access: FsAccess::DenyWrite,
            path: path.into(),
        }
    }
}

/// A config file the kernel writes into the extension's directory before the session starts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GeneratedFile {
    /// File name inside the extension directory (no path separators).
    pub name: String,
    /// Full contents. Never a secret: the agent can read this file.
    pub contents: String,
    /// Whether the agent may execute the file (a small wrapper script).
    #[serde(default)]
    pub executable: bool,
}

/// Something the user must know about what a Bot can do through an extension.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UserNotice {
    /// One or two plain sentences.
    pub text: String,
}

/// Everything one extension asks for, for one session. All values are public data.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Contribution {
    /// Filesystem rules.
    #[serde(default)]
    pub fs: Vec<FsRule>,
    /// Environment variables for the agent process. Never a secret.
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    /// Directories put in front of `PATH`.
    #[serde(default)]
    pub path_prepend: Vec<PathBuf>,
    /// `AF_UNIX` sockets the agent may connect to.
    #[serde(default)]
    pub unix_sockets: Vec<PathBuf>,
    /// Files the kernel writes into the extension's directory.
    #[serde(default)]
    pub files: Vec<GeneratedFile>,
    /// Broker primitives that Core must start for this session.
    #[serde(default)]
    pub brokers: Vec<BrokerSpec>,
    /// Notices for the user.
    #[serde(default)]
    pub notices: Vec<UserNotice>,
    /// Text for the agent: what works here and how to ask for more.
    #[serde(default)]
    pub preamble: Option<String>,
}

/// A request from an agent for more access.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum AccessRequest {
    /// Read or write access to a folder.
    Path {
        /// Absolute path.
        path: PathBuf,
        /// Whether write access is wanted.
        write: bool,
    },
    /// A network host.
    NetworkHost {
        /// Host name.
        host: String,
        /// Port, if the request names one.
        port: Option<u16>,
    },
    /// A request that only a named extension understands.
    Extension {
        /// Identifier of the extension.
        extension_id: String,
        /// What is wanted, in the extension's own terms.
        what: String,
    },
}

/// An extension's answer to an [`AccessRequest`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "decision", rename_all = "snake_case")]
pub enum Decision {
    /// The request is fine without asking the user.
    Allow,
    /// The request is refused, for this reason.
    Deny {
        /// Reason shown to the agent.
        reason: String,
    },
    /// The user must decide in the trusted approval window.
    AskUser {
        /// Question shown to the user.
        prompt: String,
    },
    /// This extension does not handle the request.
    NotMine,
}

/// Errors an extension may return from [`SandboxExtension::prepare`].
#[derive(Debug, Error)]
pub enum ExtensionError {
    /// The extension cannot work in this session.
    #[error("{0}")]
    Unavailable(String),
}

/// One security-layer plugin: it knows one tool family and says what that tool needs.
pub trait SandboxExtension: Send + Sync {
    /// Static description and ceiling.
    fn manifest(&self) -> &ExtensionManifest;

    /// Whether this extension has anything to do for the session.
    fn detect(&self, ctx: &SessionSecurityContext, host: &dyn ExtensionHost) -> Applicability;

    /// What the session needs. No side effects: the kernel writes the files and applies the rules.
    fn prepare(
        &self,
        ctx: &SessionSecurityContext,
        host: &dyn ExtensionHost,
    ) -> Result<Contribution, ExtensionError>;

    /// Decides an access request that belongs to this extension.
    fn decide(&self, _request: &AccessRequest, _ctx: &SessionSecurityContext) -> Decision {
        Decision::NotMine
    }
}
