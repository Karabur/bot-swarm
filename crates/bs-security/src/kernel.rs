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
use std::sync::Arc;

use bs_sandbox::{canonicalize_best_effort, HostServices, SandboxSpec};
use thiserror::Error;

use crate::contract::{
    AccessRequest, Applicability, BrokerSpec, Ceiling, Contribution, Decision, ExtensionHost,
    FsAccess, PathScope, SandboxExtension, SessionSecurityContext, UserNotice,
};

/// Name of the kernel-owned directory inside the session's temp directory.
pub const SESSION_DIR_NAME: &str = ".bs-security";

/// Provenance label for rules that come from the runtime, not from an extension.
pub const PROVENANCE_BASE: &str = "base";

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
    /// Environment set by the runtime (`PATH`, `HOME`, `TMPDIR`, provider settings).
    pub env: BTreeMap<String, String>,
    /// The session's private temp directory (writable).
    pub session_tmp: PathBuf,
    /// Core-owned `AF_UNIX` sockets the session must reach (the Core MCP socket).
    pub core_sockets: Vec<PathBuf>,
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
    /// Broker primitives that Core must start before the agent runs, and keep until it ends.
    pub brokers: Vec<BrokerSpec>,
    /// Text for the agent about what works in this sandbox.
    pub preamble: String,
    /// Notices for the user.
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
    extensions: Vec<Arc<dyn SandboxExtension>>,
    host: Arc<dyn ExtensionHost>,
}

impl SecurityKernel {
    /// Creates a kernel with no extension: every session gets the closed base profile only.
    pub fn new(host: Arc<dyn ExtensionHost>) -> Self {
        Self {
            extensions: Vec::new(),
            host,
        }
    }

    /// Creates a kernel with the built-in extensions registered.
    pub fn with_builtin_extensions(host: Arc<dyn ExtensionHost>) -> Self {
        let mut kernel = Self::new(host);
        for extension in crate::extensions::builtin() {
            kernel.register(extension);
        }
        kernel
    }

    /// Registers an extension. Extensions run in registration order.
    pub fn register(&mut self, extension: Arc<dyn SandboxExtension>) {
        self.extensions.push(extension);
    }

    /// Identifiers of all registered extensions.
    pub fn extension_ids(&self) -> Vec<String> {
        self.extensions
            .iter()
            .map(|e| e.manifest().id.clone())
            .collect()
    }

    /// Kernel-owned directory for the generated files of a session.
    pub fn session_dir(session_tmp: &Path) -> PathBuf {
        session_tmp.join(SESSION_DIR_NAME)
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
        let mut plan = SessionPlan {
            readable: base.readable.clone(),
            writable: base.writable.clone(),
            denied: base.denied.clone(),
            ..SessionPlan::default()
        };
        let mut env_owner: BTreeMap<String, String> = BTreeMap::new();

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
        // The agent may create its own sockets where it may already write.
        plan.unix_socket_dirs.push(base.session_tmp.clone());
        plan.unix_socket_dirs.push(ctx.workspace_root.clone());
        // Generated files are readable (the session temp directory is) but never writable.
        plan.write_denied.push(ctx.session_dir.clone());
        plan.host_services = HostServices::default();

        // --- Extensions ------------------------------------------------------------------
        let mut active: BTreeSet<String> = BTreeSet::new();
        let mut preambles: Vec<String> = Vec::new();
        for extension in &self.extensions {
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
            )?;
            active.insert(id);
        }
        plan.active_extensions = active.into_iter().collect();
        plan.preamble = preambles.join("\n\n");
        Ok(plan)
    }

    /// Asks the active extensions to decide an access request. The first answer other than
    /// [`Decision::NotMine`] wins; a request nobody claims goes to the user.
    pub fn decide(&self, request: &AccessRequest, ctx: &SessionSecurityContext) -> Decision {
        for extension in &self.extensions {
            let decision = extension.decide(request, ctx);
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

    fn merge(
        &self,
        ctx: &SessionSecurityContext,
        id: &str,
        contribution: Contribution,
        plan: &mut SessionPlan,
        env_owner: &mut BTreeMap<String, String>,
        preambles: &mut Vec<String>,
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
            PathScope::GitCommonDir => self.host.git_common_dir(&ctx.workspace_root),
            PathScope::Absolute(path) => Some(path.clone()),
        }
    }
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

fn create_private_dir(dir: &Path) -> Result<(), SecurityError> {
    use std::os::unix::fs::PermissionsExt;
    let io = |source| SecurityError::Io {
        path: dir.to_path_buf(),
        source,
    };
    std::fs::create_dir_all(dir).map_err(io)?;
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700)).map_err(io)
}

fn write_private_file(path: &Path, contents: &str, executable: bool) -> Result<(), SecurityError> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let io = |source| SecurityError::Io {
        path: path.to_path_buf(),
        source,
    };
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(if executable { 0o700 } else { 0o600 })
        .open(path)
        .map_err(io)?;
    file.write_all(contents.as_bytes()).map_err(io)?;
    // `mode` applies only when the file is created; a file kept from an earlier turn may differ.
    use std::os::unix::fs::PermissionsExt;
    let mode = if executable { 0o700 } else { 0o600 };
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).map_err(io)
}
