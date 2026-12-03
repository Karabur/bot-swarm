//! The `docker` extension: the Docker CLI works through a filter, and the session never gets
//! the real Docker socket.
//!
//! Access to the Docker socket equals access to the host. So this extension is **off by
//! default**. When the user switches it on, Core starts a `socket_filter` broker in front of
//! the daemon socket, and `DOCKER_HOST` points to the filter.
//!
//! What the filter lets a session do (see `bs_vault::socket_filter` for the rules):
//! - Run containers that mount only the workspace and the session's temp directory, never a
//!   denied path, and a path that is read-only for the agent (`.git/hooks`) only read-only.
//! - See and control only the containers, networks and volumes it created itself.
//! - Pull images and build with the classic builder.
//!
//! What stays closed: privileged mode, added capabilities, devices, host namespaces, ports
//! published to other machines, BuildKit, swarm, plugins, image removal.
//!
//! Known weak point: a container has its own network path. It does not pass the session's
//! network rules.

use std::path::{Path, PathBuf};

use crate::contract::{
    Applicability, BrokerSpec, Ceiling, Contribution, ExtensionError, ExtensionHost,
    ExtensionManifest, FsRule, GeneratedFile, PathScope, SandboxExtension, SessionSecurityContext,
    SocketFilterPolicy, UserNotice,
};

/// Identifier of the built-in docker extension.
pub const DOCKER_EXTENSION_ID: &str = "bundled.sandbox.docker";

/// File name of the filter's socket inside the session's socket directory.
const FILTER_SOCKET: &str = "docker.sock";
/// File name of the generated (empty) Docker CLI config.
const CONFIG_FILE: &str = "config.json";

/// The built-in docker extension.
#[derive(Debug, Clone)]
pub struct DockerExtension {
    manifest: ExtensionManifest,
    /// Places where a Docker daemon socket can be, in the order they are tried.
    daemon_sockets: Vec<PathBuf>,
}

impl DockerExtension {
    /// Creates the extension. `user_home` is where per-user Docker installs keep their socket
    /// (Docker Desktop, Colima, OrbStack, Rancher Desktop).
    pub fn new(user_home: Option<&Path>) -> Self {
        let mut daemon_sockets = Vec::new();
        if let Some(home) = user_home {
            daemon_sockets.push(home.join(".docker/run/docker.sock"));
            daemon_sockets.push(home.join(".colima/default/docker.sock"));
            daemon_sockets.push(home.join(".orbstack/run/docker.sock"));
            daemon_sockets.push(home.join(".rd/docker.sock"));
        }
        daemon_sockets.push(PathBuf::from("/var/run/docker.sock"));
        Self {
            manifest: ExtensionManifest {
                id: DOCKER_EXTENSION_ID.to_owned(),
                version: "1.0.0".to_owned(),
                description: "Lets the Bot use Docker through a filter: its own containers \
                              only, mounts of its workspace only, no privileged mode. Off by \
                              default, because Docker can reach the whole machine."
                    .to_owned(),
                uses: Vec::new(),
                ceiling: Ceiling {
                    env: vec![
                        "DOCKER_HOST".to_owned(),
                        "DOCKER_CONFIG".to_owned(),
                        "DOCKER_BUILDKIT".to_owned(),
                    ],
                    fs_read: vec![PathScope::HostBinaryDir("docker".to_owned())],
                    brokers: vec!["socket_filter".to_owned()],
                    // Core's filter connects to the daemon socket. The agent never does.
                    external_unix_sockets: daemon_sockets.clone(),
                    ..Ceiling::default()
                },
                default_enabled: false,
            },
            daemon_sockets,
        }
    }

    fn daemon_socket(&self, host: &dyn ExtensionHost) -> Option<PathBuf> {
        self.daemon_sockets
            .iter()
            .find(|socket| host.path_exists(socket))
            .cloned()
    }
}

impl SandboxExtension for DockerExtension {
    fn manifest(&self) -> &ExtensionManifest {
        &self.manifest
    }

    fn detect(&self, _ctx: &SessionSecurityContext, host: &dyn ExtensionHost) -> Applicability {
        if host.find_host_binary("docker").is_none() {
            return Applicability::NotApplicable(
                "docker is not installed on this machine".to_owned(),
            );
        }
        if self.daemon_socket(host).is_none() {
            return Applicability::NotApplicable(
                "no Docker daemon socket was found (is Docker running?)".to_owned(),
            );
        }
        Applicability::Applies
    }

    fn prepare(
        &self,
        ctx: &SessionSecurityContext,
        host: &dyn ExtensionHost,
    ) -> Result<Contribution, ExtensionError> {
        let upstream = self
            .daemon_socket(host)
            .ok_or_else(|| ExtensionError::Unavailable("no Docker daemon socket".to_owned()))?;
        let socket = ctx.socket_path(FILTER_SOCKET);
        let mut contribution = Contribution::default();

        // The CLI binary may sit outside the paths a sandbox can read (Docker Desktop keeps it
        // in its application bundle).
        if let Some(binary) = host.find_host_binary("docker") {
            if let Some(dir) = host.resolve_path(&binary).parent() {
                contribution.fs.push(FsRule::read(dir));
            }
        }
        // An empty CLI config: no credential helper, no contexts, no plugins of the user.
        contribution.files.push(GeneratedFile {
            name: CONFIG_FILE.to_owned(),
            contents: "{}\n".to_owned(),
            executable: false,
        });
        contribution.env.insert(
            "DOCKER_CONFIG".to_owned(),
            ctx.extension_dir(DOCKER_EXTENSION_ID)
                .to_string_lossy()
                .into_owned(),
        );
        contribution.env.insert(
            "DOCKER_HOST".to_owned(),
            format!("unix://{}", socket.display()),
        );
        // The filter refuses BuildKit sessions; the classic builder works.
        contribution
            .env
            .insert("DOCKER_BUILDKIT".to_owned(), "0".to_owned());
        contribution.unix_sockets.push(socket.clone());
        contribution.brokers.push(BrokerSpec::SocketFilter {
            socket,
            upstream,
            policy: SocketFilterPolicy::Docker {
                session_label: ctx.session_id.as_str().to_owned(),
                writable_mounts: vec![ctx.workspace_root.clone(), ctx.session_tmp.clone()],
                readable_mounts: Vec::new(),
                // The kernel fills both in from the final plan.
                denied_paths: Vec::new(),
                write_denied_paths: Vec::new(),
            },
        });
        contribution.notices.push(UserNotice {
            text: "This Bot can run Docker containers through a filter. It reaches only its \
                   own containers, and a container can mount only the Bot's workspace. A \
                   container's network does not pass the Bot's network rules."
                .to_owned(),
        });
        contribution.preamble = Some(
            "Docker: `docker` works through a filter. You see and control only the containers, \
             networks and volumes that you created in this session. A container can mount only \
             your workspace and $TMPDIR, and a folder that is read-only for you (such as the \
             repository's `.git/hooks`) only read-only: mount the workspace with `:ro`, or mount \
             a subfolder. Not available: privileged mode, added capabilities, \
             devices, the host network, ports published on other addresses than 127.0.0.1, \
             BuildKit (builds use the classic builder), image removal and swarm. Create a named \
             volume with `docker volume create` before you mount it. A refused request answers \
             with \"Bot Swarm sandbox: …\" and the reason."
                .to_owned(),
        );
        Ok(contribution)
    }
}
