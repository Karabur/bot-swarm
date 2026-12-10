//! The sandbox-extension contract: what an extension is told, and what it may ask for.
//!
//! Built-in extensions are Rust types that implement [`SandboxExtension`]. Package extensions
//! (later) produce the same [`Contribution`] through a script. Both go through the same checks in
//! the [`crate::kernel`], so a built-in has no private door.

use std::collections::{BTreeMap, BTreeSet};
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
    /// The common git directory of the session's project repository, as Core resolved it from
    /// the project record before the turn (see [`crate::host::trusted_git_common_dir`]).
    /// `None` when the session has no project repository.
    ///
    /// The workspace's own `.git` pointer is agent-writable, so it never decides a grant
    /// outside the workspace on its own: it must name this directory.
    pub trusted_git_common_dir: Option<PathBuf>,
    /// Kernel-owned directory for this session's generated files. The agent can read it but
    /// cannot write it.
    pub session_dir: PathBuf,
    /// The session's private, writable temp directory.
    pub session_tmp: PathBuf,
    /// Kernel-owned directory for this session's broker sockets. It lies outside the sandbox
    /// grants and has a short path (Unix socket paths are limited to about 100 bytes).
    pub socket_dir: PathBuf,
    /// How the session reaches the network.
    pub network: NetworkMode,
    /// The session gateway, when Core runs one for this session.
    pub gateway: Option<GatewayEndpoint>,
    /// Identifiers of the extensions that are switched on for this session.
    pub enabled_extensions: BTreeSet<String>,
    /// Extension requests that the user approved for this session, by extension identifier
    /// (the `what` text of each [`AccessRequest::Extension`] grant).
    pub extension_grants: BTreeMap<String, Vec<String>>,
}

/// How a session reaches the network.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NetworkMode {
    /// The agent connects to any host directly.
    #[default]
    Open,
    /// The agent reaches only the loopback interface. Every outside connection goes through
    /// the session gateway, which allows a host by list or after the user's approval.
    Proxy,
}

impl NetworkMode {
    /// Stable name for settings and logs.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Proxy => "proxy",
        }
    }

    /// Parses [`NetworkMode::as_str`].
    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "open" => Some(Self::Open),
            "proxy" => Some(Self::Proxy),
            _ => None,
        }
    }
}

/// Where the session gateway of one session listens.
///
/// The gateway is a Core process part, outside the sandbox. It has two doors:
/// - a Unix socket for tools that can send plain HTTP over a socket (`gh`), and
/// - a loopback TCP port for tools that need a URL (git over HTTPS) or a proxy.
///
/// `token` is a random value for this session. It keeps other local processes and other
/// sessions out of both doors: the TCP door always needs it, and the Unix door needs it for a
/// route with a stored credential and for a `CONNECT` tunnel. It is not a vault secret: the
/// agent of this session may know it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GatewayEndpoint {
    /// Unix socket, inside [`SessionSecurityContext::socket_dir`].
    pub socket: PathBuf,
    /// Loopback TCP port.
    pub port: u16,
    /// Session token for both doors.
    pub token: String,
}

impl GatewayEndpoint {
    /// Base URL that reaches `https://<host>/` through the gateway, for tools that take a URL
    /// (for example a git `insteadOf` rule). It ends with a slash.
    pub fn https_base_url(&self, host: &str) -> String {
        format!(
            "http://127.0.0.1:{}/{}/https/{host}/",
            self.port, self.token
        )
    }

    /// Proxy URL for `HTTPS_PROXY` and `HTTP_PROXY`.
    pub fn proxy_url(&self) -> String {
        format!("http://bot-swarm:{}@127.0.0.1:{}", self.token, self.port)
    }

    /// `Proxy-Authorization` value that carries the session token (for a `CONNECT` on the Unix
    /// door).
    pub fn proxy_authorization(&self) -> String {
        use base64::Engine as _;
        format!(
            "Basic {}",
            base64::engine::general_purpose::STANDARD.encode(format!("bot-swarm:{}", self.token))
        )
    }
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

/// One plain folder name for an extension identifier. `.`, `..` and the empty name would name
/// the session directory itself or its parent, so they become underscores.
fn sanitize_id(raw: &str) -> String {
    let name: String = raw
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.' {
                c
            } else {
                '_'
            }
        })
        .collect();
    if name.chars().all(|c| c == '.') {
        "_".repeat(name.len().max(1))
    } else {
        name
    }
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
    /// Whether anything exists at `path` (also a socket).
    fn path_exists(&self, path: &Path) -> bool {
        self.is_dir(path) || self.is_file(path)
    }
    /// `path` with its symlinks resolved. The same path when it cannot be resolved.
    fn resolve_path(&self, path: &Path) -> PathBuf {
        path.to_path_buf()
    }
    /// Value of host environment variable `name`, if it is set.
    fn host_env(&self, name: &str) -> Option<String>;
    /// The common git directory that the `.git` of `workspace` claims: `<workspace>/.git` for
    /// a normal repository, the main repository's `.git` for a linked worktree. `None` when
    /// `workspace` is not the root of a repository.
    ///
    /// The answer comes from agent-writable files. Use [`crate::session_git_common_dir`],
    /// which checks it against the trusted value, before it decides any grant.
    fn git_common_dir(&self, workspace: &Path) -> Option<PathBuf>;
    /// References to the vault secrets of `kind` that this session may use (for example
    /// `ssh-key`). A reference names a secret; it never carries the value.
    fn secret_refs(&self, _kind: &str, _ctx: &SessionSecurityContext) -> Vec<SecretRef> {
        Vec::new()
    }
}

/// Secret kind of SSH keys, for [`ExtensionHost::secret_refs`].
pub const SECRET_KIND_SSH_KEY: &str = "ssh-key";
/// Secret kind of the GitHub token a session may use (at most one reference is returned).
pub const SECRET_KIND_GITHUB_TOKEN: &str = "github-token";
/// Secret kind of credentials for git over HTTPS. Each reference names its git host in
/// [`SecretRef::host`].
pub const SECRET_KIND_GIT_HTTPS: &str = "git-https-credential";

/// Who a secret belongs to.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SecretOwner {
    /// Stored for one Bot.
    Bot,
    /// Stored for one project.
    Project,
    /// Stored for every Bot on this node.
    #[default]
    Global,
    /// The user's own login or key on this machine. A Bot that uses it acts as the user.
    User,
}

/// A reference to a secret. Extensions pass it to a broker; they never see the value.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SecretRef {
    /// Name of the secret: a vault name, or a name that Core resolves outside the vault (the
    /// user's own `gh` login, a key in the user's own ssh-agent).
    pub name: String,
    /// Plain description for notices, for example `Bot bot_main (SHA256:…)`. Never the value.
    pub label: String,
    /// Who the secret belongs to.
    #[serde(default)]
    pub owner: SecretOwner,
    /// The host this secret is for, when the kind has one.
    #[serde(default)]
    pub host: Option<String>,
}

impl SecretRef {
    /// A reference with the default owner and no host.
    pub fn new(name: impl Into<String>, label: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            label: label.into(),
            owner: SecretOwner::default(),
            host: None,
        }
    }

    /// Sets the owner.
    pub fn owned_by(mut self, owner: SecretOwner) -> Self {
        self.owner = owner;
        self
    }

    /// Sets the host.
    pub fn for_host(mut self, host: impl Into<String>) -> Self {
        self.host = Some(host.into());
        self
    }
}

/// How the session gateway presents a credential to the upstream server.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "scheme", rename_all = "snake_case")]
pub enum AuthScheme {
    /// `Authorization: Bearer <secret>`.
    Bearer,
    /// `Authorization: token <secret>` (the GitHub API form).
    Token,
    /// `Authorization: Basic base64(<username>:<secret>)` (git over HTTPS).
    BasicPassword {
        /// User name sent with the secret.
        username: String,
    },
}

/// The credential of an [`HttpRoute`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RouteCredential {
    /// The secret. The gateway resolves it; the extension never sees it.
    pub secret: SecretRef,
    /// How to send it.
    pub scheme: AuthScheme,
}

/// One host that the session gateway serves over its Unix socket and its URL door.
///
/// With a credential, the gateway replaces the `Authorization` header of each request to this
/// host. Without one, it forwards the request without any credential.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HttpRoute {
    /// Host name, or `*.suffix` for every sub-domain of `suffix`. Always reached over HTTPS.
    pub host: String,
    /// HTTP methods the route accepts. Empty means every method.
    #[serde(default)]
    pub methods: Vec<String>,
    /// Path prefixes the route accepts. Empty means every path.
    #[serde(default)]
    pub path_prefixes: Vec<String>,
    /// The credential to add, if any.
    #[serde(default)]
    pub credential: Option<RouteCredential>,
}

impl HttpRoute {
    /// A route that forwards every request to `host` without a credential.
    pub fn passthrough(host: impl Into<String>) -> Self {
        Self {
            host: host.into(),
            methods: Vec::new(),
            path_prefixes: Vec::new(),
            credential: None,
        }
    }

    /// A route that adds `secret` to every request to `host`.
    pub fn with_credential(host: impl Into<String>, secret: SecretRef, scheme: AuthScheme) -> Self {
        Self {
            host: host.into(),
            methods: Vec::new(),
            path_prefixes: Vec::new(),
            credential: Some(RouteCredential { secret, scheme }),
        }
    }
}

/// A network destination the session may reach through the gateway in
/// [`NetworkMode::Proxy`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NetRule {
    /// Host name, `*.suffix`, or `*` for every host.
    pub host: String,
    /// Port, or `None` for every port.
    #[serde(default)]
    pub port: Option<u16>,
}

impl NetRule {
    /// Every port of `host`.
    pub fn host(host: impl Into<String>) -> Self {
        Self {
            host: host.into(),
            port: None,
        }
    }
}

/// Whether host pattern `pattern` (`host`, `*.suffix` or `*`) covers `host`. Case does not
/// matter. `*.example.com` covers `a.example.com` and `a.b.example.com`, not `example.com`.
pub fn host_matches(pattern: &str, host: &str) -> bool {
    let pattern = pattern.trim().trim_end_matches('.').to_ascii_lowercase();
    let host = host.trim().trim_end_matches('.').to_ascii_lowercase();
    if pattern.is_empty() || host.is_empty() {
        return false;
    }
    if pattern == "*" {
        return true;
    }
    match pattern.strip_prefix("*.") {
        Some(suffix) => {
            host.len() > suffix.len() + 1
                && host.ends_with(suffix)
                && host.as_bytes()[host.len() - suffix.len() - 1] == b'.'
        }
        None => pattern == host,
    }
}

/// Whether pattern `inner` allows nothing that pattern `outer` does not allow.
pub fn host_pattern_within(outer: &str, inner: &str) -> bool {
    let outer_l = outer.trim().to_ascii_lowercase();
    let inner_l = inner.trim().to_ascii_lowercase();
    if outer_l == "*" || outer_l == inner_l {
        return true;
    }
    match (outer_l.strip_prefix("*."), inner_l.strip_prefix("*.")) {
        // `*.a.example.com` lies within `*.example.com`.
        (Some(outer_suffix), Some(inner_suffix)) => {
            inner_suffix.ends_with(&format!(".{outer_suffix}"))
        }
        (Some(_), None) => inner_l != "*" && host_matches(&outer_l, &inner_l),
        _ => false,
    }
}

/// A broker primitive that Core must start outside the sandbox for this session.
///
/// Extensions choose and configure primitives; they cannot add one. A primitive is the only
/// code that touches secret bytes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "broker", rename_all = "snake_case")]
pub enum BrokerSpec {
    /// An SSH agent that can sign with the referenced keys and listens on `socket`.
    SshAgent {
        /// Socket path, inside [`SessionSecurityContext::socket_dir`].
        socket: PathBuf,
        /// Keys the agent may use.
        keys: Vec<SecretRef>,
    },
    /// The session gateway. Only the kernel creates this spec, from the routes and network
    /// rules that extensions contribute.
    HttpGateway {
        /// Where it listens.
        endpoint: GatewayEndpoint,
        /// Hosts it serves, with the extension that asked for each.
        routes: Vec<HttpRoute>,
        /// `Some` in [`NetworkMode::Proxy`]: the gateway is also the session's proxy, and
        /// these destinations are allowed without asking the user.
        egress_allow: Option<Vec<NetRule>>,
    },
    /// A filter between the session and a host Unix socket that speaks HTTP.
    SocketFilter {
        /// Socket the agent connects to, inside [`SessionSecurityContext::socket_dir`].
        socket: PathBuf,
        /// The host socket behind the filter. The agent never reaches it directly.
        upstream: PathBuf,
        /// What the filter lets through.
        policy: SocketFilterPolicy,
    },
}

/// The rule set of a [`BrokerSpec::SocketFilter`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "protocol", rename_all = "snake_case")]
pub enum SocketFilterPolicy {
    /// The Docker Engine API, limited to objects of this session.
    Docker {
        /// Value of the label that marks this session's containers, networks and volumes.
        session_label: String,
        /// Host paths a container may mount read-write.
        writable_mounts: Vec<PathBuf>,
        /// Host paths a container may mount read-only.
        readable_mounts: Vec<PathBuf>,
        /// The session's denied paths. The kernel fills this in from the final plan; what an
        /// extension puts here is replaced.
        #[serde(default)]
        denied_paths: Vec<PathBuf>,
        /// The session's write-denied paths (such as `.git/hooks` and the kernel session
        /// directory). The kernel fills this in from the final plan; what an extension puts
        /// here is replaced.
        #[serde(default)]
        write_denied_paths: Vec<PathBuf>,
    },
}

impl BrokerSpec {
    /// Kind name used in a [`Ceiling`].
    pub fn kind(&self) -> &'static str {
        match self {
            Self::SshAgent { .. } => "ssh_agent",
            Self::HttpGateway { .. } => "http_injector",
            Self::SocketFilter { .. } => "socket_filter",
        }
    }

    /// The socket this broker listens on.
    pub fn socket(&self) -> &Path {
        match self {
            Self::SshAgent { socket, .. } | Self::SocketFilter { socket, .. } => socket,
            Self::HttpGateway { endpoint, .. } => &endpoint.socket,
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
    /// The directory that holds the host executable of this name, after symlinks are
    /// resolved (for a tool that is installed outside the paths a sandbox can read).
    HostBinaryDir(String),
    /// The parent of [`PathScope::HostBinaryDir`]: the package folder of a script executable
    /// whose code sits next to its `bin` folder (`npm` resolves to
    /// `<prefix>/lib/node_modules/npm/bin/npm-cli.js`, and its code is in `.../npm/lib`).
    HostBinaryPackageDir(String),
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
    /// Hosts the extension may add to the session gateway (`host` or `*.suffix`). A route with
    /// a credential also needs `http_injector` in `brokers`.
    #[serde(default)]
    pub http_hosts: Vec<String>,
    /// Kinds of secret the extension may refer to (for example `ssh-key`).
    #[serde(default)]
    pub secrets: Vec<String>,
    /// Network destinations the extension may open in [`NetworkMode::Proxy`] (`host`,
    /// `*.suffix` or `*`).
    #[serde(default)]
    pub net: Vec<String>,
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
    /// Whether the extension is on when no setting says otherwise. Only built-in extensions
    /// that open nothing risky are on by default.
    #[serde(default)]
    pub default_enabled: bool,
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
    /// Hosts the session gateway must serve.
    #[serde(default)]
    pub http_routes: Vec<HttpRoute>,
    /// Network destinations the session may reach in [`NetworkMode::Proxy`].
    #[serde(default)]
    pub network: Vec<NetRule>,
    /// Notices about what the session can do here. The runtime writes them to the log; they
    /// are not posted to the chat.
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
    /// Use of an SSH key on one host. The host is named by its host key, because only the
    /// key is proven during the SSH handshake.
    SshHost {
        /// Fingerprint of the host key (`SHA256:…`).
        host_key_fingerprint: String,
        /// A name for the host, when Core knows one (never taken from the agent).
        #[serde(default)]
        host_name: Option<String>,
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
    /// The user must decide in the trusted approval panel.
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
    fn decide(&self, _request: &AccessRequest) -> Decision {
        Decision::NotMine
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bs_proto::{SessionId, SessionKind};
    use std::path::Component;

    /// Review-3 OPS-TESTS-B: no extension identifier leads its folder out of the kernel
    /// session directory.
    #[test]
    fn extension_folders_stay_inside_the_session_directory() {
        let ctx = SessionSecurityContext {
            session_id: SessionId::new("sess_ids"),
            session_kind: SessionKind::Chat,
            bot_id: None,
            bot_name: None,
            project_id: None,
            workspace_root: PathBuf::from("/ws"),
            trusted_git_common_dir: None,
            session_dir: PathBuf::from("/run/s/.bs-security"),
            session_tmp: PathBuf::from("/tmp/s"),
            socket_dir: PathBuf::from("/run/s"),
            network: NetworkMode::Open,
            gateway: None,
            enabled_extensions: BTreeSet::new(),
            extension_grants: BTreeMap::new(),
        };
        for id in [
            "../../evil",
            "a/b",
            "..",
            ".",
            "...",
            "",
            "x y",
            "bundled.sandbox.git",
        ] {
            let dir = ctx.extension_dir(id);
            let rest = dir
                .strip_prefix(&ctx.session_dir)
                .map(|rest| rest.components().collect::<Vec<_>>());
            assert!(
                matches!(rest.as_deref(), Ok([Component::Normal(_)])),
                "{id:?} -> {}",
                dir.display()
            );
        }
        assert_eq!(
            ctx.extension_dir("bundled.sandbox.git"),
            ctx.session_dir.join("bundled.sandbox.git")
        );
    }
}
