//! The security kernel: closed base profile, extension merge, fixed rules and provenance.
//!
//! The kernel is not extensible. It is the part a reviewer must trust:
//!
//! 1. The deny list always wins over anything an extension asks for.
//! 2. An extension gets only what its manifest ceiling allows.
//! 3. A Unix socket must sit inside the session's own directories, unless the ceiling names it.
//! 4. Two extensions may not set the same environment variable.
//! 5. A broken fixed rule stops the session (fail closed); it is never skipped silently.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

use bs_sandbox::{canonicalize_best_effort, HostServices, SandboxSpec};
use thiserror::Error;

use crate::contract::{
    host_matches, host_pattern_within, AccessRequest, Applicability, BrokerSpec, Ceiling,
    Contribution, Decision, ExtensionHost, ExtensionManifest, FsAccess, HttpRoute, NetRule,
    NetworkMode, PathScope, SandboxExtension, SessionSecurityContext, SocketFilterPolicy,
    UserNotice,
};
use crate::grants::GrantSet;

/// Name of the kernel-owned directory inside the session's socket directory.
pub const SESSION_DIR_NAME: &str = ".bs-security";

/// Provenance label for rules that come from the runtime, not from an extension.
pub const PROVENANCE_BASE: &str = "base";

/// Provenance label for rules that come from a grant the user approved.
pub const PROVENANCE_GRANT: &str = "grant";

/// Proxy variables the kernel sets in [`NetworkMode::Proxy`].
const PROXY_ENV: &[&str] = &["HTTPS_PROXY", "HTTP_PROXY", "https_proxy", "http_proxy"];
/// "No proxy" variables: only the gateway's own address is reached directly (its URLs, such as
/// the git `insteadOf` base, use `127.0.0.1`). Any other loopback port is closed by the sandbox
/// unless granted, so `localhost` goes through the gateway, which asks the user.
const NO_PROXY_ENV: &[&str] = &["NO_PROXY", "no_proxy"];
const NO_PROXY_VALUE: &str = "127.0.0.1";

/// Host environment variables that pass into an otherwise empty agent environment.
///
/// Locale, terminal and proxy settings only. Credentials (`SSH_AUTH_SOCK`, `GH_TOKEN`, `AWS_*`,
/// provider keys) are never inherited: the runtime or an extension must set what a session needs.
pub const INHERITED_ENV_ALLOWLIST: &[&str] = &[
    "USER",
    "LOGNAME",
    "SHELL",
    "LANG",
    "LC_ALL",
    "LC_CTYPE",
    "TERM",
    "COLORTERM",
    "TZ",
    "__CF_USER_TEXT_ENCODING",
    "HTTP_PROXY",
    "HTTPS_PROXY",
    "NO_PROXY",
    "ALL_PROXY",
    "http_proxy",
    "https_proxy",
    "no_proxy",
    "all_proxy",
    "SSL_CERT_FILE",
    "SSL_CERT_DIR",
    "NODE_EXTRA_CA_CERTS",
];

/// What the runtime grants a session before any extension runs.
#[derive(Debug, Clone, Default)]
pub struct BaseGrants {
    /// Read-only paths.
    pub readable: Vec<PathBuf>,
    /// Read-write paths (the workspace root is added by the harness).
    pub writable: Vec<PathBuf>,
    /// Core and user deny list. Nothing can override it.
    pub denied: Vec<PathBuf>,
    /// Whole deny entries that [`BaseGrants::denied`] lists only in part, because the session's
    /// own paths inside them (its workspace, its sockets) must stay reachable. For example
    /// `~/.bot-swarm`, which `denied` lists child by child around the session's own paths.
    ///
    /// A grant inside or around one of them is never applied, so a grant cannot open a part
    /// that `denied` does not list (another session's sockets, a file created later).
    pub deny_roots: Vec<PathBuf>,
    /// Paths the session may read but never write, even inside a writable path (for example
    /// the protected `project.toml` of a Project in the repository the session works in).
    pub write_denied: Vec<PathBuf>,
    /// Environment set by the runtime (`PATH`, `HOME`, `TMPDIR`, provider settings).
    pub env: BTreeMap<String, String>,
    /// The session's private temp directory (writable).
    pub session_tmp: PathBuf,
    /// Core-owned `AF_UNIX` sockets the session must reach (the Core MCP socket).
    pub core_sockets: Vec<PathBuf>,
    /// What the user allowed for this session beyond the base profile.
    pub grants: GrantSet,
    /// Hosts from Settings that a session in [`NetworkMode::Proxy`] may reach without asking.
    pub egress_allowlist: Vec<String>,
    /// Hosts that the Bot's own vault secrets may be sent to. The gateway serves each one
    /// (with no credential of its own), so that a `{{BS_SECRET:…}}` placeholder can be
    /// resolved there. A host that an extension already routes keeps that route.
    pub secret_hosts: Vec<String>,
}

/// Why a rule is in the final plan: which extension (or the base) asked for it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProvenanceEntry {
    /// `base` or an extension identifier.
    pub source: String,
    /// The rule, in plain words.
    pub rule: String,
}

/// An extension that did not contribute, and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkippedExtension {
    /// Extension identifier.
    pub id: String,
    /// Reason shown in Settings and logs.
    pub reason: String,
}

/// The merged, checked security plan of one session.
#[derive(Debug, Clone, Default)]
pub struct SessionPlan {
    /// Read-only paths.
    pub readable: Vec<PathBuf>,
    /// Read-write paths.
    pub writable: Vec<PathBuf>,
    /// Paths that can be neither read nor written.
    pub denied: Vec<PathBuf>,
    /// Paths that stay readable but can never be written.
    pub write_denied: Vec<PathBuf>,
    /// The complete environment of the agent process (nothing else is inherited).
    pub env: BTreeMap<String, String>,
    /// `AF_UNIX` sockets the agent may connect to.
    pub unix_socket_connect: Vec<PathBuf>,
    /// Directories in which the agent may create its own `AF_UNIX` sockets.
    pub unix_socket_dirs: Vec<PathBuf>,
    /// Host services the agent may use.
    pub host_services: HostServices,
    /// How the session reaches the network.
    pub network: NetworkMode,
    /// In [`NetworkMode::Proxy`]: the loopback ports the agent may connect to directly (the
    /// gateway's TCP door, local services the user granted).
    pub loopback_ports: Vec<u16>,
    /// Broker primitives that Core must start before the agent runs, and keep until it ends.
    pub brokers: Vec<BrokerSpec>,
    /// Text for the agent about what works in this sandbox.
    pub preamble: String,
    /// Notices about what the session can do here. Logged by the runtime, not posted to the chat.
    pub notices: Vec<UserNotice>,
    /// Which source asked for which rule.
    pub provenance: Vec<ProvenanceEntry>,
    /// Extensions that were enabled and contributed.
    pub active_extensions: Vec<String>,
    /// Extensions that did not contribute, and why.
    pub skipped_extensions: Vec<SkippedExtension>,
}

impl SessionPlan {
    /// Copies the plan into a backend-neutral [`SandboxSpec`]. The plan's environment replaces
    /// the inherited one.
    pub fn apply_to_spec(&self, spec: &mut SandboxSpec) {
        spec.readable_paths.extend(self.readable.iter().cloned());
        spec.writable_paths.extend(self.writable.iter().cloned());
        spec.denied_paths.extend(self.denied.iter().cloned());
        spec.write_denied_paths
            .extend(self.write_denied.iter().cloned());
        spec.unix_socket_connect
            .extend(self.unix_socket_connect.iter().cloned());
        spec.unix_socket_dirs
            .extend(self.unix_socket_dirs.iter().cloned());
        spec.host_services = self.host_services;
        spec.local_network_only = self.network == NetworkMode::Proxy;
        spec.loopback_ports
            .extend(self.loopback_ports.iter().copied());
        spec.clear_env = true;
        spec.env
            .extend(self.env.iter().map(|(k, v)| (k.clone(), v.clone())));
    }
}

/// Errors from [`SecurityKernel::plan_session`]. Every one of them blocks the session.
#[derive(Debug, Error)]
pub enum SecurityError {
    /// An extension asked for something outside its ceiling or against a fixed rule.
    #[error("sandbox extension `{extension}` broke a security rule: {reason}")]
    ExtensionViolation {
        /// Extension identifier.
        extension: String,
        /// The rule and the offending value.
        reason: String,
    },
    /// Two sources set the same environment variable or generated file.
    #[error("sandbox extensions `{first}` and `{second}` both set `{what}`")]
    Conflict {
        /// Source that set it first.
        first: String,
        /// Source that set it again.
        second: String,
        /// The variable or file.
        what: String,
    },
    /// Writing a generated file failed.
    #[error("could not prepare the session security directory `{path}`: {source}")]
    Io {
        /// Path that failed.
        path: PathBuf,
        /// Underlying error.
        #[source]
        source: std::io::Error,
    },
}

/// The security kernel of one node: the registered extensions and the host they may query.
pub struct SecurityKernel {
    extensions: RwLock<Vec<Arc<dyn SandboxExtension>>>,
    host: Arc<dyn ExtensionHost>,
}

impl SecurityKernel {
    /// Creates a kernel with no extension: every session gets the closed base profile only.
    pub fn new(host: Arc<dyn ExtensionHost>) -> Self {
        Self {
            extensions: RwLock::new(Vec::new()),
            host,
        }
    }

    /// Creates a kernel with the built-in extensions registered.
    pub fn with_builtin_extensions(host: Arc<dyn ExtensionHost>) -> Self {
        let kernel = Self::new(host);
        for extension in crate::extensions::builtin() {
            kernel.register(extension);
        }
        kernel
    }

    fn extensions(&self) -> Vec<Arc<dyn SandboxExtension>> {
        self.extensions
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    /// Registers an extension. Extensions run in registration order. An extension with the
    /// same identifier is replaced in place.
    pub fn register(&self, extension: Arc<dyn SandboxExtension>) {
        let mut extensions = self
            .extensions
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let id = extension.manifest().id.clone();
        match extensions.iter().position(|e| e.manifest().id == id) {
            Some(index) => extensions[index] = extension,
            None => extensions.push(extension),
        }
    }

    /// Removes the extension `id`. Returns whether it was registered.
    pub fn unregister(&self, id: &str) -> bool {
        let mut extensions = self
            .extensions
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let before = extensions.len();
        extensions.retain(|e| e.manifest().id != id);
        extensions.len() != before
    }

    /// Identifiers of all registered extensions.
    pub fn extension_ids(&self) -> Vec<String> {
        self.extensions()
            .iter()
            .map(|e| e.manifest().id.clone())
            .collect()
    }

    /// Manifests of all registered extensions, in the order they run.
    pub fn manifests(&self) -> Vec<ExtensionManifest> {
        self.extensions()
            .iter()
            .map(|e| e.manifest().clone())
            .collect()
    }

    /// The host that extensions query.
    pub fn host(&self) -> &Arc<dyn ExtensionHost> {
        &self.host
    }

    /// Kernel-owned directory for the generated files of a session, inside its socket
    /// directory ([`SessionSecurityContext::socket_dir`]).
    ///
    /// It must never be inside a path that the agent or a container can write (such as the
    /// session's temp directory): the daemon writes these files, so a planted symbolic link
    /// there would make it write wherever the link points.
    pub fn session_dir(socket_dir: &Path) -> PathBuf {
        socket_dir.join(SESSION_DIR_NAME)
    }

    /// Builds the security plan of one session.
    ///
    /// `is_enabled` says whether an extension is switched on for this session (node, project
    /// and Bot settings). The kernel writes the generated files and returns the merged plan.
    pub fn plan_session(
        &self,
        ctx: &SessionSecurityContext,
        base: BaseGrants,
        is_enabled: &dyn Fn(&str) -> bool,
    ) -> Result<SessionPlan, SecurityError> {
        let denied: Vec<PathBuf> = base
            .denied
            .iter()
            .map(|p| canonicalize_best_effort(p))
            .collect();
        let deny_roots: Vec<PathBuf> = base
            .deny_roots
            .iter()
            .map(|p| canonicalize_best_effort(p))
            .collect();
        let mut plan = SessionPlan {
            readable: base.readable.clone(),
            writable: base.writable.clone(),
            denied: base.denied.clone(),
            network: ctx.network,
            ..SessionPlan::default()
        };
        let mut env_owner: BTreeMap<String, String> = BTreeMap::new();
        let mut routes: Vec<(String, HttpRoute)> = Vec::new();
        let mut net_rules: Vec<NetRule> = Vec::new();

        // --- Closed base profile ---------------------------------------------------------
        for name in INHERITED_ENV_ALLOWLIST {
            if let Some(value) = self.host.host_env(name) {
                plan.env.insert((*name).to_owned(), value);
            }
        }
        for (key, value) in &base.env {
            plan.env.insert(key.clone(), value.clone());
            env_owner.insert(key.clone(), PROVENANCE_BASE.to_owned());
        }
        for socket in &base.core_sockets {
            plan.unix_socket_connect.push(socket.clone());
            note(
                &mut plan,
                PROVENANCE_BASE,
                format!("connect to Core socket {}", socket.display()),
            );
        }
        // The agent may create its own sockets where it may already write, but never in a
        // folder around a deny root: a socket rule is not a file rule, so the deny list would
        // not stop a connection to another session's broker there.
        for dir in [&base.session_tmp, &ctx.workspace_root] {
            let canonical = canonicalize_best_effort(dir);
            if deny_roots.iter().any(|root| root.starts_with(&canonical)) {
                continue;
            }
            plan.unix_socket_dirs.push(dir.clone());
        }
        // Generated files are readable but never writable.
        create_private_dir(&ctx.session_dir)?;
        plan.readable.push(ctx.session_dir.clone());
        plan.write_denied.push(ctx.session_dir.clone());
        for path in &base.write_denied {
            plan.write_denied.push(path.clone());
            note(
                &mut plan,
                PROVENANCE_BASE,
                format!("read only: {}", path.display()),
            );
        }
        plan.host_services = HostServices::default();

        // --- Proxy mode: the gateway is the only way out ---------------------------------
        if ctx.network == NetworkMode::Proxy {
            let Some(gateway) = &ctx.gateway else {
                return Err(SecurityError::ExtensionViolation {
                    extension: PROVENANCE_BASE.to_owned(),
                    reason: "the network mode is `proxy`, but the session has no gateway"
                        .to_owned(),
                });
            };
            for name in PROXY_ENV {
                plan.env.insert((*name).to_owned(), gateway.proxy_url());
                env_owner.insert((*name).to_owned(), PROVENANCE_BASE.to_owned());
            }
            for name in NO_PROXY_ENV {
                plan.env
                    .insert((*name).to_owned(), NO_PROXY_VALUE.to_owned());
                env_owner.insert((*name).to_owned(), PROVENANCE_BASE.to_owned());
            }
            plan.env.remove("ALL_PROXY");
            plan.env.remove("all_proxy");
            plan.loopback_ports.push(gateway.port);
            note(
                &mut plan,
                PROVENANCE_BASE,
                "network only through the session gateway".to_owned(),
            );
            for host in &base.egress_allowlist {
                net_rules.push(NetRule::host(host.clone()));
            }
        }

        // --- Grants the user approved ----------------------------------------------------
        for (path, write) in base.grants.paths() {
            let canonical = canonicalize_best_effort(&path);
            if let Some(blocked) = denied
                .iter()
                .chain(&deny_roots)
                .find(|d| canonical.starts_with(d) || d.starts_with(&canonical))
            {
                plan.notices.push(UserNotice {
                    text: format!(
                        "The grant for {} is not applied, because it overlaps the denied path {}.",
                        path.display(),
                        blocked.display()
                    ),
                });
                continue;
            }
            if write {
                plan.writable.push(path.clone());
                plan.unix_socket_dirs.push(path.clone());
            } else {
                plan.readable.push(path.clone());
            }
            note(
                &mut plan,
                PROVENANCE_GRANT,
                format!(
                    "{} {}",
                    if write { "write" } else { "read" },
                    path.display()
                ),
            );
        }
        for (host, port) in base.grants.hosts() {
            // A granted local service on a fixed port is reached directly; without a port it
            // goes through the gateway.
            if let Some(port) = port.filter(|_| is_loopback_host(&host)) {
                if ctx.network == NetworkMode::Proxy && !plan.loopback_ports.contains(&port) {
                    plan.loopback_ports.push(port);
                }
            }
            note(&mut plan, PROVENANCE_GRANT, format!("reach {host}"));
            net_rules.push(NetRule { host, port });
        }

        // --- Extensions ------------------------------------------------------------------
        let mut active: BTreeSet<String> = BTreeSet::new();
        let mut preambles: Vec<String> = Vec::new();
        for extension in &self.extensions() {
            let manifest = extension.manifest();
            let id = manifest.id.clone();
            if !is_enabled(&id) {
                skip(&mut plan, &id, "not enabled");
                continue;
            }
            if let Some(missing) = manifest.uses.iter().find(|dep| !active.contains(*dep)) {
                skip(&mut plan, &id, &format!("needs extension `{missing}`"));
                continue;
            }
            if let Applicability::NotApplicable(reason) = extension.detect(ctx, self.host.as_ref())
            {
                skip(&mut plan, &id, &reason);
                continue;
            }
            let contribution = match extension.prepare(ctx, self.host.as_ref()) {
                Ok(contribution) => contribution,
                Err(err) => {
                    skip(&mut plan, &id, &err.to_string());
                    continue;
                }
            };
            self.check_contribution(ctx, &manifest.ceiling, &id, &contribution, &denied)?;
            self.merge(
                ctx,
                &id,
                contribution,
                &mut plan,
                &mut env_owner,
                &mut preambles,
                &mut routes,
                &mut net_rules,
            )?;
            active.insert(id);
        }
        plan.active_extensions = active.into_iter().collect();

        // --- Hosts of the Bot's own secrets ----------------------------------------------
        for host in &base.secret_hosts {
            if routes
                .iter()
                .any(|(_, route)| host_matches(&route.host, host))
            {
                continue;
            }
            note(
                &mut plan,
                PROVENANCE_BASE,
                format!("gateway host {host} (Bot secret placeholders)"),
            );
            routes.push((
                PROVENANCE_BASE.to_owned(),
                HttpRoute {
                    host: host.clone(),
                    methods: Vec::new(),
                    path_prefixes: Vec::new(),
                    credential: None,
                },
            ));
        }

        // --- The session gateway ---------------------------------------------------------
        let proxy = ctx.network == NetworkMode::Proxy;
        if let Some(endpoint) = ctx.gateway.as_ref().filter(|_| proxy || !routes.is_empty()) {
            plan.unix_socket_connect.push(endpoint.socket.clone());
            plan.brokers.push(BrokerSpec::HttpGateway {
                endpoint: endpoint.clone(),
                routes: routes.into_iter().map(|(_, route)| route).collect(),
                egress_allow: proxy.then_some(net_rules),
            });
            note(&mut plan, PROVENANCE_BASE, "session gateway".to_owned());
        }
        if proxy {
            preambles.insert(
                0,
                "Network: outside connections go through a proxy (HTTPS_PROXY is set). A host \
                 that is not on the allowed list waits for the user's approval; a refused \
                 host answers with HTTP 403."
                    .to_owned(),
            );
        }
        plan.preamble = preambles.join("\n\n");
        // A container daemon runs outside the agent's sandbox. Its filter gets the final deny
        // and write-deny lists, so a container cannot write where the agent may not.
        let denied = plan.denied.clone();
        let write_denied = plan.write_denied.clone();
        for broker in &mut plan.brokers {
            if let BrokerSpec::SocketFilter {
                policy:
                    SocketFilterPolicy::Docker {
                        denied_paths,
                        write_denied_paths,
                        ..
                    },
                ..
            } = broker
            {
                denied_paths.clone_from(&denied);
                write_denied_paths.clone_from(&write_denied);
            }
        }
        Ok(plan)
    }

    /// Asks the active extensions to decide an access request. The first answer other than
    /// [`Decision::NotMine`] wins; a request nobody claims goes to the user.
    pub fn decide(&self, request: &AccessRequest) -> Decision {
        for extension in &self.extensions() {
            let decision = extension.decide(request);
            if decision != Decision::NotMine {
                return decision;
            }
        }
        Decision::NotMine
    }

    fn check_contribution(
        &self,
        ctx: &SessionSecurityContext,
        ceiling: &Ceiling,
        id: &str,
        contribution: &Contribution,
        denied: &[PathBuf],
    ) -> Result<(), SecurityError> {
        let violation = |reason: String| SecurityError::ExtensionViolation {
            extension: id.to_owned(),
            reason,
        };
        let within = |scopes: &[PathScope], path: &Path| -> bool {
            let path = canonicalize_best_effort(path);
            scopes.iter().any(|scope| {
                self.resolve_scope(ctx, id, scope)
                    .is_some_and(|root| path.starts_with(canonicalize_best_effort(&root)))
            })
        };
        let overlaps_denied = |path: &Path| -> Option<PathBuf> {
            let path = canonicalize_best_effort(path);
            denied
                .iter()
                .find(|d| path.starts_with(d) || d.starts_with(&path))
                .cloned()
        };

        for rule in &contribution.fs {
            if !rule.path.is_absolute() {
                return Err(violation(format!(
                    "path `{}` is not absolute",
                    rule.path.display()
                )));
            }
            match rule.access {
                FsAccess::Read | FsAccess::Write => {
                    let scopes = if rule.access == FsAccess::Read {
                        &ceiling.fs_read
                    } else {
                        &ceiling.fs_write
                    };
                    if !within(scopes, &rule.path) {
                        return Err(violation(format!(
                            "access to `{}` is outside its ceiling",
                            rule.path.display()
                        )));
                    }
                    if let Some(d) = overlaps_denied(&rule.path) {
                        return Err(violation(format!(
                            "access to `{}` overlaps the denied path `{}`",
                            rule.path.display(),
                            d.display()
                        )));
                    }
                }
                // Taking access away is always allowed.
                FsAccess::DenyWrite | FsAccess::Deny => {}
            }
        }
        for key in contribution.env.keys() {
            if !ceiling.env.iter().any(|allowed| allowed == key) {
                return Err(violation(format!(
                    "environment variable `{key}` is outside its ceiling"
                )));
            }
        }
        for dir in &contribution.path_prepend {
            if !within(&ceiling.path_prepend, dir) {
                return Err(violation(format!(
                    "PATH entry `{}` is outside its ceiling",
                    dir.display()
                )));
            }
        }
        let socket_dir = canonicalize_best_effort(&ctx.socket_dir);
        for socket in &contribution.unix_sockets {
            let canonical = canonicalize_best_effort(socket);
            let own = canonical.starts_with(&socket_dir);
            let approved = ceiling
                .external_unix_sockets
                .iter()
                .any(|s| canonicalize_best_effort(s) == canonical);
            if !own && !approved {
                return Err(violation(format!(
                    "Unix socket `{}` is outside the session and not in its ceiling",
                    socket.display()
                )));
            }
        }
        // A secret reference must be one that the host offers this session for a secret kind
        // in the ceiling. So an extension cannot name an arbitrary vault secret.
        let offered: BTreeSet<String> = ceiling
            .secrets
            .iter()
            .flat_map(|kind| self.host.secret_refs(kind, ctx))
            .map(|secret| secret.name)
            .collect();
        let check_secret = |name: &str| -> Result<(), SecurityError> {
            if offered.contains(name) {
                Ok(())
            } else {
                Err(violation(format!(
                    "secret `{name}` is not offered to this session for a secret kind in its \
                     ceiling"
                )))
            }
        };
        for broker in &contribution.brokers {
            if !ceiling.brokers.iter().any(|kind| kind == broker.kind()) {
                return Err(violation(format!(
                    "broker `{}` is outside its ceiling",
                    broker.kind()
                )));
            }
            if !canonicalize_best_effort(broker.socket()).starts_with(&socket_dir) {
                return Err(violation(format!(
                    "broker socket `{}` is outside the session's socket directory",
                    broker.socket().display()
                )));
            }
            match broker {
                BrokerSpec::SshAgent { keys, .. } => {
                    for key in keys {
                        check_secret(&key.name)?;
                    }
                }
                BrokerSpec::HttpGateway { .. } => {
                    return Err(violation(
                        "only the kernel starts the session gateway; contribute `http_routes`"
                            .to_owned(),
                    ));
                }
                BrokerSpec::SocketFilter {
                    upstream, policy, ..
                } => {
                    let upstream = canonicalize_best_effort(upstream);
                    if !ceiling
                        .external_unix_sockets
                        .iter()
                        .any(|s| canonicalize_best_effort(s) == upstream)
                    {
                        return Err(violation(format!(
                            "host socket `{}` is not in its ceiling",
                            upstream.display()
                        )));
                    }
                    let SocketFilterPolicy::Docker {
                        writable_mounts,
                        readable_mounts,
                        ..
                    } = policy;
                    // A container may mount only what the agent itself can already reach.
                    let own = [
                        canonicalize_best_effort(&ctx.workspace_root),
                        canonicalize_best_effort(&ctx.session_tmp),
                    ];
                    for mount in writable_mounts.iter().chain(readable_mounts) {
                        let canonical = canonicalize_best_effort(mount);
                        if !own.iter().any(|root| canonical.starts_with(root)) {
                            return Err(violation(format!(
                                "mount path `{}` is outside the workspace and the session's \
                                 temp directory",
                                mount.display()
                            )));
                        }
                        if let Some(d) = overlaps_denied(mount) {
                            return Err(violation(format!(
                                "mount path `{}` overlaps the denied path `{}`",
                                mount.display(),
                                d.display()
                            )));
                        }
                    }
                }
            }
        }
        for route in &contribution.http_routes {
            if !ceiling
                .http_hosts
                .iter()
                .any(|allowed| host_pattern_within(allowed, &route.host))
            {
                return Err(violation(format!(
                    "gateway host `{}` is outside its ceiling",
                    route.host
                )));
            }
            if let Some(credential) = &route.credential {
                if !ceiling.brokers.iter().any(|kind| kind == "http_injector") {
                    return Err(violation(format!(
                        "a credential for `{}` needs the broker `http_injector` in its ceiling",
                        route.host
                    )));
                }
                check_secret(&credential.secret.name)?;
            }
        }
        for rule in &contribution.network {
            if !ceiling
                .net
                .iter()
                .any(|allowed| host_pattern_within(allowed, &rule.host))
            {
                return Err(violation(format!(
                    "network host `{}` is outside its ceiling",
                    rule.host
                )));
            }
        }
        for file in &contribution.files {
            let plain = !file.name.is_empty()
                && !file.name.starts_with('.')
                && file
                    .name
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-' || c == '_');
            if !plain {
                return Err(violation(format!(
                    "generated file name `{}` is not a plain file name",
                    file.name
                )));
            }
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn merge(
        &self,
        ctx: &SessionSecurityContext,
        id: &str,
        contribution: Contribution,
        plan: &mut SessionPlan,
        env_owner: &mut BTreeMap<String, String>,
        preambles: &mut Vec<String>,
        routes: &mut Vec<(String, HttpRoute)>,
        net_rules: &mut Vec<NetRule>,
    ) -> Result<(), SecurityError> {
        for rule in contribution.fs {
            let what = match rule.access {
                FsAccess::Read => {
                    plan.readable.push(rule.path.clone());
                    "read"
                }
                FsAccess::Write => {
                    plan.writable.push(rule.path.clone());
                    "write"
                }
                FsAccess::DenyWrite => {
                    plan.write_denied.push(rule.path.clone());
                    "read-only"
                }
                FsAccess::Deny => {
                    plan.denied.push(rule.path.clone());
                    "deny"
                }
            };
            note(plan, id, format!("{what} {}", rule.path.display()));
        }
        for (key, value) in contribution.env {
            if let Some(first) = env_owner.get(&key) {
                return Err(SecurityError::Conflict {
                    first: first.clone(),
                    second: id.to_owned(),
                    what: key,
                });
            }
            note(plan, id, format!("set {key}"));
            env_owner.insert(key.clone(), id.to_owned());
            plan.env.insert(key, value);
        }
        if !contribution.path_prepend.is_empty() {
            let mut entries: Vec<PathBuf> = contribution.path_prepend.clone();
            if let Some(current) = plan.env.get("PATH") {
                entries.extend(std::env::split_paths(current));
            }
            if let Ok(joined) = std::env::join_paths(entries) {
                plan.env
                    .insert("PATH".to_owned(), joined.to_string_lossy().into_owned());
            }
            for dir in &contribution.path_prepend {
                note(plan, id, format!("PATH += {}", dir.display()));
            }
        }
        for socket in contribution.unix_sockets {
            note(plan, id, format!("connect to socket {}", socket.display()));
            plan.unix_socket_connect.push(socket);
        }
        if !contribution.files.is_empty() {
            let dir = ctx.extension_dir(id);
            create_private_dir(&dir)?;
            for file in contribution.files {
                let path = dir.join(&file.name);
                write_private_file(&path, &file.contents, file.executable)?;
                note(plan, id, format!("generated {}", path.display()));
            }
        }
        for broker in contribution.brokers {
            note(plan, id, format!("broker {}", broker.kind()));
            plan.brokers.push(broker);
        }
        for route in contribution.http_routes {
            if let Some((first, existing)) = routes
                .iter()
                .find(|(_, existing)| existing.host.eq_ignore_ascii_case(&route.host))
            {
                if *existing != route {
                    return Err(SecurityError::Conflict {
                        first: first.clone(),
                        second: id.to_owned(),
                        what: format!("gateway host {}", route.host),
                    });
                }
                continue;
            }
            note(
                plan,
                id,
                format!(
                    "gateway host {}{}",
                    route.host,
                    if route.credential.is_some() {
                        " (with a credential)"
                    } else {
                        ""
                    }
                ),
            );
            // A routed host is also reachable in proxy mode.
            net_rules.push(NetRule::host(route.host.clone()));
            routes.push((id.to_owned(), route));
        }
        for rule in contribution.network {
            note(plan, id, format!("reach {}", rule.host));
            net_rules.push(rule);
        }
        plan.notices.extend(contribution.notices);
        if let Some(text) = contribution.preamble.filter(|t| !t.trim().is_empty()) {
            preambles.push(text);
        }
        Ok(())
    }

    fn resolve_scope(
        &self,
        ctx: &SessionSecurityContext,
        id: &str,
        scope: &PathScope,
    ) -> Option<PathBuf> {
        match scope {
            PathScope::Workspace => Some(ctx.workspace_root.clone()),
            PathScope::ExtensionDir => Some(ctx.extension_dir(id)),
            PathScope::DeveloperDir => self.host.developer_dir(),
            PathScope::GitCommonDir => crate::host::session_git_common_dir(ctx, self.host.as_ref())
                .ok()
                .flatten(),
            PathScope::HostBinaryDir(name) => self.host.find_host_binary(name).and_then(|binary| {
                self.host
                    .resolve_path(&binary)
                    .parent()
                    .map(Path::to_path_buf)
            }),
            PathScope::HostBinaryPackageDir(name) => {
                self.host.find_host_binary(name).and_then(|binary| {
                    self.host
                        .resolve_path(&binary)
                        .parent()
                        .and_then(Path::parent)
                        .map(Path::to_path_buf)
                })
            }
            PathScope::Absolute(path) => Some(path.clone()),
        }
    }
}

/// Whether `host` names the loopback interface.
fn is_loopback_host(host: &str) -> bool {
    let host = host.trim_start_matches('[').trim_end_matches(']');
    host.eq_ignore_ascii_case("localhost")
        || host
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.is_loopback())
}

fn note(plan: &mut SessionPlan, source: &str, rule: String) {
    plan.provenance.push(ProvenanceEntry {
        source: source.to_owned(),
        rule,
    });
}

fn skip(plan: &mut SessionPlan, id: &str, reason: &str) {
    plan.skipped_extensions.push(SkippedExtension {
        id: id.to_owned(),
        reason: reason.to_owned(),
    });
}

/// Creates `dir` (mode `0700`). The directory itself must not be a symbolic link.
fn create_private_dir(dir: &Path) -> Result<(), SecurityError> {
    use std::os::unix::fs::PermissionsExt;
    let io = |source| SecurityError::Io {
        path: dir.to_path_buf(),
        source,
    };
    std::fs::create_dir_all(dir).map_err(io)?;
    let meta = std::fs::symlink_metadata(dir).map_err(io)?;
    if !meta.is_dir() {
        return Err(io(std::io::Error::other(
            "it is not a directory (a symbolic link or a file is in its place)",
        )));
    }
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700)).map_err(io)
}

/// Writes a generated file as a new file. Whatever is at `path` is removed first, and the
/// file is opened with `O_CREAT | O_EXCL | O_NOFOLLOW`: a symbolic link planted there is
/// replaced, never written through.
fn write_private_file(path: &Path, contents: &str, executable: bool) -> Result<(), SecurityError> {
    use std::io::Write;
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    let io = |source| SecurityError::Io {
        path: path.to_path_buf(),
        source,
    };
    match std::fs::remove_file(path) {
        Ok(()) => {}
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        Err(err) => return Err(io(err)),
    }
    let mode = if executable { 0o700 } else { 0o600 };
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .custom_flags(libc::O_NOFOLLOW)
        .mode(mode)
        .open(path)
        .map_err(io)?;
    file.write_all(contents.as_bytes()).map_err(io)?;
    // The umask may have taken bits away; set the mode on the open file, not by path.
    file.set_permissions(std::fs::Permissions::from_mode(mode))
        .map_err(io)
}
