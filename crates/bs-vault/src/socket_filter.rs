//! Broker primitive: a filter between a sandboxed session and the Docker socket.
//!
//! Access to the Docker socket equals access to the host: a container can mount any folder and
//! run as root. So the session never gets the real socket. It gets this filter, which speaks
//! the Docker Engine API (HTTP over a Unix socket) and passes only what its rules allow.
//!
//! Rules:
//! - **Allowlist.** An endpoint that is not listed here is refused. So is a `HostConfig` field
//!   that the filter does not know, unless it is empty.
//! - **Own objects only.** Every container, network and volume that the session creates gets
//!   the label [`DOCKER_SESSION_LABEL`]. Lists show only objects with that label. An action on
//!   an object without it is refused.
//! - **Mounts.** A container may mount only host paths that the agent itself can already
//!   reach. The path is resolved first, so a symlink cannot lead outside. A socket is never
//!   mounted. A mount may not contain or sit inside a path the agent is denied, and a writable
//!   mount may not contain or sit inside a path that is read-only for the agent (such as the
//!   repository's `.git/hooks`): the daemon runs outside the agent's sandbox, so it would
//!   otherwise write there for it.
//! - **No extra power.** No `privileged`, no added capabilities, no devices, no host network,
//!   host PID or host IPC, no security options. Published ports bind to 127.0.0.1.
//! - **No swarm, plugins, image removal, system-wide prune or BuildKit sessions.** Builds use
//!   the classic builder.
//!
//! Known weak points (see the design note): a container has its own network path, which does
//! not pass the session's egress rules; a mount path is checked a moment before the daemon
//! uses it; and a body filter of this kind has been bypassed in other products, so the filter
//! parses strictly and refuses what it does not understand.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use bytes::Bytes;
use http::header::{HeaderValue, CONTENT_LENGTH, CONTENT_TYPE, HOST, TRANSFER_ENCODING};
use http::{Method, Request, Response, StatusCode};
use http_body_util::combinators::BoxBody;
use http_body_util::{BodyExt, Full, Limited};
use hyper::body::Incoming;
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use serde_json::{json, Map, Value};
use tokio::net::{UnixListener, UnixStream};
use tokio::task::JoinHandle;

use crate::store::VaultError;

/// Label that marks the Docker objects of one Bot Swarm session. Its value is the session's
/// label from the policy.
pub const DOCKER_SESSION_LABEL: &str = "bot-swarm.session";

/// Largest JSON body the filter reads into memory.
const MAX_JSON_BYTES: usize = 4 * 1024 * 1024;

type BoxError = Box<dyn std::error::Error + Send + Sync>;
type FilterBody = BoxBody<Bytes, BoxError>;

/// What a session may do with Docker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DockerFilterPolicy {
    /// Value of [`DOCKER_SESSION_LABEL`] on this session's objects.
    pub session_label: String,
    /// Host paths a container may mount read-write.
    pub writable_mounts: Vec<PathBuf>,
    /// Host paths a container may mount read-only.
    pub readable_mounts: Vec<PathBuf>,
    /// Paths the agent can neither read nor write. No mount may contain or sit inside one.
    pub denied_paths: Vec<PathBuf>,
    /// Paths the agent can read but not write. No writable mount may contain or sit inside one.
    pub write_denied_paths: Vec<PathBuf>,
}

/// Resolves `path` like the daemon would: symlinks of the part that exists are followed, a
/// missing tail is kept as written.
fn resolve_existing_prefix(path: &Path) -> PathBuf {
    let mut tail = Vec::new();
    let mut current = path;
    loop {
        if let Ok(resolved) = std::fs::canonicalize(current) {
            return tail.iter().rev().fold(resolved, |acc, part| acc.join(part));
        }
        match (current.parent(), current.file_name()) {
            (Some(parent), Some(name)) => {
                tail.push(name.to_owned());
                current = parent;
            }
            _ => return path.to_path_buf(),
        }
    }
}

impl DockerFilterPolicy {
    fn label_filter(&self) -> String {
        format!("{DOCKER_SESSION_LABEL}={}", self.session_label)
    }

    /// Resolves a host path for a bind mount and checks it against the allowed roots.
    fn check_host_path(&self, raw: &str, read_only: bool) -> Result<PathBuf, String> {
        if !raw.starts_with('/') {
            return Err(format!("the mount source `{raw}` is not an absolute path"));
        }
        // Resolve symlinks: the daemon would follow them, so the check must see the target.
        let resolved = std::fs::canonicalize(raw)
            .map_err(|_| format!("the mount source `{raw}` does not exist"))?;
        let meta = std::fs::metadata(&resolved)
            .map_err(|_| format!("the mount source `{raw}` cannot be read"))?;
        {
            use std::os::unix::fs::FileTypeExt;
            if meta.file_type().is_socket() {
                return Err(format!("the mount source `{raw}` is a socket"));
            }
        }
        let within = |roots: &[PathBuf]| {
            roots.iter().any(|root| {
                std::fs::canonicalize(root)
                    .map(|root| resolved.starts_with(root))
                    .unwrap_or(false)
            })
        };
        let overlaps = |paths: &[PathBuf]| {
            paths
                .iter()
                .map(|p| resolve_existing_prefix(p))
                .find(|p| resolved.starts_with(p) || p.starts_with(&resolved))
        };
        if let Some(denied) = overlaps(&self.denied_paths) {
            return Err(format!(
                "`{raw}` overlaps `{}`, which this sandbox denies",
                denied.display()
            ));
        }
        if !read_only {
            if let Some(locked) = overlaps(&self.write_denied_paths) {
                return Err(format!(
                    "`{raw}` overlaps `{}`, which is read-only in this sandbox. Mount it \
                     read-only (add `:ro`), or mount a subfolder that does not contain it.",
                    locked.display()
                ));
            }
        }
        if within(&self.writable_mounts) || (read_only && within(&self.readable_mounts)) {
            return Ok(resolved);
        }
        if within(&self.readable_mounts) {
            return Err(format!("`{raw}` can be mounted read-only only (add `:ro`)"));
        }
        Err(format!(
            "`{raw}` is outside the folders this sandbox can reach. A container can mount only \
             the workspace and the session's temp directory."
        ))
    }
}

struct FilterState {
    upstream: PathBuf,
    policy: DockerFilterPolicy,
    /// Exec instances this session created (they have no labels of their own).
    execs: Mutex<HashSet<String>>,
}

/// A running socket filter. Dropping it stops the filter and removes its socket.
pub struct SocketFilter {
    task: JoinHandle<()>,
    socket: PathBuf,
}

impl std::fmt::Debug for SocketFilter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SocketFilter")
            .field("socket", &self.socket)
            .finish()
    }
}

impl SocketFilter {
    /// Starts a Docker filter on `socket` in front of the daemon socket `upstream`.
    pub fn start(
        runtime: &tokio::runtime::Handle,
        socket: &Path,
        upstream: &Path,
        policy: DockerFilterPolicy,
    ) -> Result<Self, VaultError> {
        let _context = runtime.enter();
        let _ = std::fs::remove_file(socket);
        let listener = UnixListener::bind(socket).map_err(|e| {
            VaultError::Backend(format!(
                "Docker filter: could not bind `{}`: {e}",
                socket.display()
            ))
        })?;
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(socket, std::fs::Permissions::from_mode(0o600));
        }
        let state = Arc::new(FilterState {
            upstream: upstream.to_path_buf(),
            policy,
            execs: Mutex::new(HashSet::new()),
        });
        let task = runtime.spawn(async move {
            loop {
                match listener.accept().await {
                    Ok((stream, _)) => {
                        let state = Arc::clone(&state);
                        tokio::spawn(async move {
                            let service = service_fn(move |request| {
                                let state = Arc::clone(&state);
                                async move {
                                    Ok::<_, std::convert::Infallible>(handle(state, request).await)
                                }
                            });
                            let connection = hyper::server::conn::http1::Builder::new()
                                .serve_connection(TokioIo::new(stream), service)
                                .with_upgrades();
                            if let Err(err) = connection.await {
                                tracing::debug!(error = %err, "Docker filter: connection ended");
                            }
                        });
                    }
                    Err(err) => {
                        tracing::debug!(error = %err, "Docker filter: accept failed");
                        break;
                    }
                }
            }
        });
        Ok(Self {
            task,
            socket: socket.to_path_buf(),
        })
    }

    /// Path of the socket the session connects to.
    pub fn socket(&self) -> &Path {
        &self.socket
    }
}

impl Drop for SocketFilter {
    fn drop(&mut self) {
        self.task.abort();
        let _ = std::fs::remove_file(&self.socket);
    }
}

// --- Pure rules --------------------------------------------------------------------------

/// Removes the API version prefix (`/v1.47`) from a request path.
fn strip_version(path: &str) -> &str {
    let Some(rest) = path.strip_prefix("/v") else {
        return path;
    };
    let Some(slash) = rest.find('/') else {
        return path;
    };
    let version = &rest[..slash];
    let is_version = !version.is_empty()
        && version.chars().all(|c| c.is_ascii_digit() || c == '.')
        && version.contains('.');
    if is_version {
        &rest[slash..]
    } else {
        path
    }
}

/// Whether a JSON value carries no setting: null, false, zero, or an empty string, list or map.
fn is_empty_value(value: &Value) -> bool {
    match value {
        Value::Null => true,
        Value::Bool(flag) => !flag,
        Value::Number(number) => number.as_f64() == Some(0.0),
        Value::String(text) => text.is_empty(),
        Value::Array(items) => items.is_empty(),
        Value::Object(map) => map.is_empty(),
    }
}

/// Whether `name` is safe to put into a request path (an object id or a plain name).
fn is_plain_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 255
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'))
}

/// Adds the session label to the `filters` parameter of a list, prune or events request and
/// returns the new query string.
fn with_label_filter(query: Option<&str>, label_filter: &str) -> Result<String, String> {
    let mut filters: Map<String, Value> = Map::new();
    let mut others: Vec<(String, String)> = Vec::new();
    for (key, value) in url::form_urlencoded::parse(query.unwrap_or_default().as_bytes()) {
        if key == "filters" {
            if !value.is_empty() {
                filters = serde_json::from_str(&value)
                    .map_err(|_| "the `filters` parameter is not a JSON object".to_owned())?;
            }
        } else {
            others.push((key.into_owned(), value.into_owned()));
        }
    }
    match filters.remove("label") {
        // Old form: `{"label": {"a=b": true}}`.
        Some(Value::Object(mut labels)) => {
            labels.insert(label_filter.to_owned(), Value::Bool(true));
            filters.insert("label".to_owned(), Value::Object(labels));
        }
        Some(Value::Array(mut labels)) => {
            labels.push(Value::String(label_filter.to_owned()));
            filters.insert("label".to_owned(), Value::Array(labels));
        }
        None => {
            filters.insert("label".to_owned(), json!([label_filter]));
        }
        Some(_) => return Err("the `label` filter has an unknown form".to_owned()),
    }
    let mut out = url::form_urlencoded::Serializer::new(String::new());
    for (key, value) in &others {
        out.append_pair(key, value);
    }
    out.append_pair("filters", &Value::Object(filters).to_string());
    Ok(out.finish())
}

fn object_mut<'a>(value: &'a mut Value, what: &str) -> Result<&'a mut Map<String, Value>, String> {
    value
        .as_object_mut()
        .ok_or_else(|| format!("`{what}` is not a JSON object"))
}

/// Puts the session label into the `Labels` map of a create request.
fn inject_label(body: &mut Map<String, Value>, policy: &DockerFilterPolicy) -> Result<(), String> {
    let labels = body
        .entry("Labels".to_owned())
        .or_insert_with(|| Value::Object(Map::new()));
    if labels.is_null() {
        *labels = Value::Object(Map::new());
    }
    object_mut(labels, "Labels")?.insert(
        DOCKER_SESSION_LABEL.to_owned(),
        Value::String(policy.session_label.clone()),
    );
    Ok(())
}

/// Objects that a create request refers to by name. The session must own each of them.
#[derive(Debug, Default, PartialEq, Eq)]
struct Referenced {
    volumes: Vec<String>,
    networks: Vec<String>,
}

/// Top-level keys of a container create request that carry no host access.
const CONTAINER_CONFIG_KEYS: &[&str] = &[
    "Hostname",
    "Domainname",
    "User",
    "AttachStdin",
    "AttachStdout",
    "AttachStderr",
    "ExposedPorts",
    "Tty",
    "OpenStdin",
    "StdinOnce",
    "Env",
    "Cmd",
    "Healthcheck",
    "ArgsEscaped",
    "Image",
    "Volumes",
    "WorkingDir",
    "Entrypoint",
    "NetworkDisabled",
    "MacAddress",
    "OnBuild",
    "Labels",
    "StopSignal",
    "StopTimeout",
    "Shell",
    "HostConfig",
    "NetworkingConfig",
];

/// `HostConfig` keys that only limit or shape the container itself.
const HOST_CONFIG_FREE_KEYS: &[&str] = &[
    "AutoRemove",
    "ContainerIDFile",
    "Memory",
    "MemorySwap",
    "MemoryReservation",
    "MemorySwappiness",
    "NanoCpus",
    "CpuShares",
    "CpuPeriod",
    "CpuQuota",
    "CpuRealtimePeriod",
    "CpuRealtimeRuntime",
    "CpusetCpus",
    "CpusetMems",
    "CpuCount",
    "CpuPercent",
    "PidsLimit",
    "Ulimits",
    "ShmSize",
    "Init",
    "ReadonlyRootfs",
    "Tmpfs",
    "Dns",
    "DnsOptions",
    "DnsSearch",
    "ExtraHosts",
    "ConsoleSize",
    "GroupAdd",
    "CapDrop",
    "OomKillDisable",
    "BlkioWeight",
];

const PREDEFINED_NETWORKS: &[&str] = &["", "default", "bridge", "none"];
const BIND_OPTIONS: &[&str] = &[
    "ro",
    "rw",
    "z",
    "Z",
    "cached",
    "delegated",
    "consistent",
    "nocopy",
    "private",
    "rprivate",
];

fn check_string_setting(value: &Value, key: &str, allowed: &[&str]) -> Result<(), String> {
    match value {
        Value::Null => Ok(()),
        Value::String(text) if allowed.contains(&text.as_str()) => Ok(()),
        other => Err(format!(
            "`HostConfig.{key}` = {other} is not allowed in this sandbox"
        )),
    }
}

/// Checks one `Binds` entry and rewrites its source to the resolved path.
fn check_bind(
    bind: &str,
    policy: &DockerFilterPolicy,
    referenced: &mut Referenced,
) -> Result<String, String> {
    let parts: Vec<&str> = bind.split(':').collect();
    let (source, target, options) = match parts.as_slice() {
        // A container path alone is an anonymous volume.
        [_target] => return Ok(bind.to_owned()),
        [source, target] => (*source, *target, ""),
        [source, target, options] => (*source, *target, *options),
        _ => return Err(format!("the bind `{bind}` has an unknown form")),
    };
    let mut read_only = false;
    for option in options.split(',').filter(|o| !o.is_empty()) {
        if !BIND_OPTIONS.contains(&option) {
            return Err(format!("the bind option `{option}` is not allowed"));
        }
        read_only |= option == "ro";
    }
    let source = if source.starts_with('/') {
        policy
            .check_host_path(source, read_only)?
            .to_string_lossy()
            .into_owned()
    } else {
        if !is_plain_name(source) {
            return Err(format!("the volume name `{source}` is not a plain name"));
        }
        referenced.volumes.push(source.to_owned());
        source.to_owned()
    };
    Ok(if options.is_empty() {
        format!("{source}:{target}")
    } else {
        format!("{source}:{target}:{options}")
    })
}

/// Checks one entry of `HostConfig.Mounts` and rewrites a bind source to the resolved path.
fn check_mount(
    mount: &mut Value,
    policy: &DockerFilterPolicy,
    referenced: &mut Referenced,
) -> Result<(), String> {
    let mount = object_mut(mount, "Mounts[]")?;
    let kind = mount
        .get("Type")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let read_only = mount
        .get("ReadOnly")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    match kind.as_str() {
        "bind" => {
            let source = mount
                .get("Source")
                .and_then(Value::as_str)
                .ok_or_else(|| "a bind mount has no `Source`".to_owned())?;
            let resolved = policy.check_host_path(source, read_only)?;
            mount.insert(
                "Source".to_owned(),
                Value::String(resolved.to_string_lossy().into_owned()),
            );
            if let Some(options) = mount.get("BindOptions").filter(|o| !o.is_null()) {
                let options = options
                    .as_object()
                    .ok_or_else(|| "`BindOptions` is not a JSON object".to_owned())?;
                for (key, value) in options {
                    let fine = match key.as_str() {
                        "Propagation" => {
                            matches!(value.as_str(), Some("" | "private" | "rprivate"))
                        }
                        _ => is_empty_value(value),
                    };
                    if !fine {
                        return Err(format!("`BindOptions.{key}` is not allowed"));
                    }
                }
            }
        }
        "volume" => {
            let source = mount
                .get("Source")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            if !source.is_empty() {
                if !is_plain_name(&source) {
                    return Err(format!("the volume name `{source}` is not a plain name"));
                }
                referenced.volumes.push(source);
            }
            let driver_config = mount
                .get("VolumeOptions")
                .and_then(|options| options.get("DriverConfig"));
            if driver_config.is_some_and(|config| !is_empty_value(config)) {
                return Err("a volume driver configuration is not allowed".to_owned());
            }
        }
        "tmpfs" => {}
        other => return Err(format!("the mount type `{other}` is not allowed")),
    }
    Ok(())
}

/// Checks and rewrites the body of `POST /containers/create`.
fn check_container_create(
    body: &mut Value,
    policy: &DockerFilterPolicy,
) -> Result<Referenced, String> {
    let mut referenced = Referenced::default();
    let body = object_mut(body, "the request body")?;
    for (key, value) in body.iter() {
        if !CONTAINER_CONFIG_KEYS.contains(&key.as_str()) && !is_empty_value(value) {
            return Err(format!(
                "the container setting `{key}` is not known to this sandbox"
            ));
        }
    }
    inject_label(body, policy)?;

    if let Some(networking) = body.get("NetworkingConfig").filter(|n| !n.is_null()) {
        let endpoints = networking.get("EndpointsConfig").filter(|e| !e.is_null());
        if let Some(endpoints) = endpoints {
            let endpoints = endpoints
                .as_object()
                .ok_or_else(|| "`EndpointsConfig` is not a JSON object".to_owned())?;
            for network in endpoints.keys() {
                if PREDEFINED_NETWORKS.contains(&network.as_str()) {
                    continue;
                }
                if network == "host" || !is_plain_name(network) {
                    return Err(format!("the network `{network}` is not allowed"));
                }
                referenced.networks.push(network.clone());
            }
        }
    }

    let Some(host_config) = body.get_mut("HostConfig").filter(|h| !h.is_null()) else {
        return Ok(referenced);
    };
    let host_config = object_mut(host_config, "HostConfig")?;
    for (key, value) in host_config.iter_mut() {
        if HOST_CONFIG_FREE_KEYS.contains(&key.as_str()) {
            continue;
        }
        match key.as_str() {
            "Binds" => {
                if value.is_null() {
                    continue;
                }
                let binds = value
                    .as_array_mut()
                    .ok_or_else(|| "`HostConfig.Binds` is not a list".to_owned())?;
                for bind in binds.iter_mut() {
                    let text = bind
                        .as_str()
                        .ok_or_else(|| "a bind is not a string".to_owned())?;
                    *bind = Value::String(check_bind(text, policy, &mut referenced)?);
                }
            }
            "Mounts" => {
                if value.is_null() {
                    continue;
                }
                let mounts = value
                    .as_array_mut()
                    .ok_or_else(|| "`HostConfig.Mounts` is not a list".to_owned())?;
                for mount in mounts.iter_mut() {
                    check_mount(mount, policy, &mut referenced)?;
                }
            }
            "NetworkMode" => {
                let mode = value.as_str().unwrap_or_default().to_owned();
                if PREDEFINED_NETWORKS.contains(&mode.as_str()) {
                    continue;
                }
                if mode == "host" || mode.starts_with("container:") || !is_plain_name(&mode) {
                    return Err(format!(
                        "the network mode `{mode}` is not allowed in this sandbox"
                    ));
                }
                referenced.networks.push(mode);
            }
            "PortBindings" => {
                if value.is_null() {
                    continue;
                }
                let ports = value
                    .as_object_mut()
                    .ok_or_else(|| "`HostConfig.PortBindings` is not a JSON object".to_owned())?;
                for bindings in ports.values_mut() {
                    let Some(bindings) = bindings.as_array_mut() else {
                        continue;
                    };
                    for binding in bindings.iter_mut() {
                        let binding = object_mut(binding, "a port binding")?;
                        let host_ip = binding
                            .get("HostIp")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_owned();
                        match host_ip.as_str() {
                            // A published port is for this machine only.
                            "" | "0.0.0.0" | "::" => {
                                binding.insert(
                                    "HostIp".to_owned(),
                                    Value::String("127.0.0.1".to_owned()),
                                );
                            }
                            "127.0.0.1" | "::1" => {}
                            other => {
                                return Err(format!(
                                    "a port can be published on 127.0.0.1 only, not on `{other}`"
                                ));
                            }
                        }
                    }
                }
            }
            "RestartPolicy" => {
                let name = value
                    .get("Name")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                if !matches!(name, "" | "no" | "on-failure") {
                    return Err(format!(
                        "the restart policy `{name}` is not allowed: a container must not \
                         outlive the session's control"
                    ));
                }
            }
            "LogConfig" => {
                let driver = value
                    .get("Type")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                if !matches!(driver, "" | "json-file" | "local" | "none") {
                    return Err(format!("the log driver `{driver}` is not allowed"));
                }
            }
            "OomScoreAdj" => {
                if value.as_i64().unwrap_or(0) < 0 {
                    return Err("a negative `OomScoreAdj` is not allowed".to_owned());
                }
            }
            "Isolation" => check_string_setting(value, key, &["", "default"])?,
            "PidMode" => check_string_setting(value, key, &["", "private"])?,
            "IpcMode" => check_string_setting(value, key, &["", "private", "none", "shareable"])?,
            "CgroupnsMode" => check_string_setting(value, key, &["", "private"])?,
            "Runtime" => check_string_setting(value, key, &["", "runc"])?,
            // Everything else gives a container more power, or the filter does not know it:
            // privileged mode, capabilities, devices, security options, sysctls, host
            // namespaces, volumes of other containers, masked paths and so on.
            _ => {
                if !is_empty_value(value) {
                    return Err(format!("`HostConfig.{key}` is not allowed in this sandbox"));
                }
            }
        }
    }
    Ok(referenced)
}

/// Checks the body of `POST /containers/{id}/exec`.
fn check_exec_create(body: &Value) -> Result<(), String> {
    if body.get("Privileged").is_some_and(|p| !is_empty_value(p)) {
        return Err("a privileged exec is not allowed in this sandbox".to_owned());
    }
    Ok(())
}

/// Checks and rewrites the body of `POST /networks/create`.
fn check_network_create(body: &mut Value, policy: &DockerFilterPolicy) -> Result<(), String> {
    let body = object_mut(body, "the request body")?;
    let driver = body
        .get("Driver")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if !matches!(driver, "" | "bridge") {
        return Err(format!("the network driver `{driver}` is not allowed"));
    }
    for key in ["Options", "ConfigFrom", "Ingress", "ConfigOnly", "Scope"] {
        let value = body.get(key).cloned().unwrap_or(Value::Null);
        let fine = match key {
            "Scope" => matches!(value.as_str(), None | Some("" | "local")),
            _ => is_empty_value(&value),
        };
        if !fine {
            return Err(format!("the network setting `{key}` is not allowed"));
        }
    }
    inject_label(body, policy)
}

/// Checks and rewrites the body of `POST /volumes/create`.
fn check_volume_create(body: &mut Value, policy: &DockerFilterPolicy) -> Result<(), String> {
    let body = object_mut(body, "the request body")?;
    let driver = body
        .get("Driver")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if !matches!(driver, "" | "local") {
        return Err(format!("the volume driver `{driver}` is not allowed"));
    }
    // Options of the local driver can bind any host path into the volume.
    if body.get("DriverOpts").is_some_and(|o| !is_empty_value(o)) {
        return Err("volume driver options are not allowed in this sandbox".to_owned());
    }
    inject_label(body, policy)
}

/// Checks the query of `POST /build` (classic builder only).
fn check_build_query(query: Option<&str>) -> Result<(), String> {
    for (key, value) in url::form_urlencoded::parse(query.unwrap_or_default().as_bytes()) {
        let fine = match key.as_ref() {
            "networkmode" => matches!(value.as_ref(), "" | "default" | "bridge" | "none"),
            "cgroupparent" | "isolation" | "remote" | "session" | "outputs" => value.is_empty(),
            "version" => matches!(value.as_ref(), "" | "1"),
            _ => true,
        };
        if !fine {
            return Err(if key == "version" || key == "session" {
                "BuildKit builds are not available in this sandbox. Use the classic builder: \
                 DOCKER_BUILDKIT=0 docker build …"
                    .to_owned()
            } else {
                format!("the build option `{key}={value}` is not allowed in this sandbox")
            });
        }
    }
    Ok(())
}

// --- Request handling ------------------------------------------------------------------------

fn refuse(reason: impl std::fmt::Display) -> Response<FilterBody> {
    let body = json!({ "message": format!("Bot Swarm sandbox: {reason}") }).to_string();
    let mut response = Response::new(
        Full::new(Bytes::from(body))
            .map_err(|never| match never {})
            .boxed(),
    );
    *response.status_mut() = StatusCode::FORBIDDEN;
    response
        .headers_mut()
        .insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
    response
}

fn bad_gateway(reason: impl std::fmt::Display) -> Response<FilterBody> {
    let mut response = refuse(format!("the Docker daemon could not be reached: {reason}"));
    *response.status_mut() = StatusCode::BAD_GATEWAY;
    response
}

/// How a request goes on to the daemon.
#[derive(Default)]
struct Forward {
    /// A new query string, when the filter changed it.
    query: Option<String>,
    /// A new JSON body, when the filter read (and maybe changed) it.
    body: Option<Value>,
    /// Remember the `Id` of the answer as an exec instance of this session.
    record_exec: bool,
}

/// What kind of object a path names, for the ownership check.
#[derive(Clone, Copy)]
enum Kind {
    Container,
    Network,
    Volume,
}

impl FilterState {
    async fn send(&self, request: Request<FilterBody>) -> Result<Response<Incoming>, String> {
        let stream = UnixStream::connect(&self.upstream)
            .await
            .map_err(|e| e.to_string())?;
        let (mut sender, connection) = hyper::client::conn::http1::handshake(TokioIo::new(stream))
            .await
            .map_err(|e| e.to_string())?;
        tokio::spawn(async move {
            if let Err(err) = connection.with_upgrades().await {
                tracing::debug!(error = %err, "Docker filter: upstream connection ended");
            }
        });
        sender
            .send_request(request)
            .await
            .map_err(|e| e.to_string())
    }

    /// Reads one object from the daemon. `None` when it does not exist.
    async fn inspect(&self, path: &str) -> Option<Value> {
        let request = Request::builder()
            .method(Method::GET)
            .uri(path)
            .header(HOST, "docker")
            .body(empty_body())
            .ok()?;
        let response = self.send(request).await.ok()?;
        if response.status() != StatusCode::OK {
            return None;
        }
        let bytes = Limited::new(response.into_body(), MAX_JSON_BYTES)
            .collect()
            .await
            .ok()?
            .to_bytes();
        serde_json::from_slice(&bytes).ok()
    }

    /// Whether the object `name` of `kind` carries this session's label.
    async fn owns(&self, kind: Kind, name: &str) -> bool {
        if !is_plain_name(name) {
            return false;
        }
        let (path, labels_at) = match kind {
            Kind::Container => (format!("/containers/{name}/json"), "/Config/Labels"),
            Kind::Network => (format!("/networks/{name}"), "/Labels"),
            Kind::Volume => (format!("/volumes/{name}"), "/Labels"),
        };
        self.inspect(&path)
            .await
            .and_then(|object| {
                object
                    .pointer(labels_at)
                    .and_then(|labels| labels.get(DOCKER_SESSION_LABEL))
                    .and_then(Value::as_str)
                    .map(|label| label == self.policy.session_label)
            })
            .unwrap_or(false)
    }

    async fn require(&self, kind: Kind, name: &str) -> Result<(), String> {
        if self.owns(kind, name).await {
            return Ok(());
        }
        let what = match kind {
            Kind::Container => "container",
            Kind::Network => "network",
            Kind::Volume => "volume",
        };
        Err(format!(
            "the {what} `{name}` does not exist in this sandbox. A session sees only the \
             Docker objects it created itself."
        ))
    }

    /// Decides one request. `body` is the JSON body, for the endpoints that have one.
    async fn decide(
        &self,
        method: &Method,
        path: &str,
        query: Option<&str>,
        body: Option<Value>,
    ) -> Result<Forward, String> {
        let policy = &self.policy;
        let segments: Vec<&str> = path.trim_matches('/').split('/').collect();
        let labelled = || -> Result<Forward, String> {
            Ok(Forward {
                query: Some(with_label_filter(query, &policy.label_filter())?),
                ..Forward::default()
            })
        };
        let pass = || Ok(Forward::default());
        let get = method == Method::GET;
        let post = method == Method::POST;
        let delete = method == Method::DELETE;
        let head = method == Method::HEAD;

        match segments.as_slice() {
            // --- System ---
            ["_ping"] if get || head => pass(),
            ["version"] | ["info"] if get => pass(),
            ["events"] if get => labelled(),

            // --- Containers ---
            ["containers", "json"] if get => labelled(),
            ["containers", "prune"] if post => labelled(),
            ["containers", "create"] if post => {
                let mut body = body.ok_or_else(|| "the request has no JSON body".to_owned())?;
                let referenced = check_container_create(&mut body, policy)?;
                for volume in &referenced.volumes {
                    if !self.owns(Kind::Volume, volume).await {
                        return Err(format!(
                            "the volume `{volume}` was not created in this sandbox. Create it \
                             first with `docker volume create {volume}`."
                        ));
                    }
                }
                for network in &referenced.networks {
                    self.require(Kind::Network, network).await?;
                }
                Ok(Forward {
                    body: Some(body),
                    ..Forward::default()
                })
            }
            ["containers", id] if delete => {
                self.require(Kind::Container, id).await?;
                pass()
            }
            ["containers", id, action] => {
                let allowed = match *action {
                    "json" | "logs" | "top" | "stats" | "changes" => get,
                    "archive" => get || head || method == Method::PUT,
                    "start" | "stop" | "restart" | "kill" | "wait" | "attach" | "resize"
                    | "pause" | "unpause" | "rename" | "exec" => post,
                    _ => false,
                };
                if !allowed {
                    return Err(format!("`{method} {path}` is not allowed in this sandbox"));
                }
                self.require(Kind::Container, id).await?;
                if *action == "exec" {
                    let body = body.ok_or_else(|| "the request has no JSON body".to_owned())?;
                    check_exec_create(&body)?;
                    return Ok(Forward {
                        body: Some(body),
                        record_exec: true,
                        ..Forward::default()
                    });
                }
                pass()
            }
            ["exec", id, action]
                if (post && matches!(*action, "start" | "resize"))
                    || (get && *action == "json") =>
            {
                let known = self
                    .execs
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .contains(*id);
                if known {
                    pass()
                } else {
                    Err("this exec instance was not created in this sandbox".to_owned())
                }
            }
            ["commit"] if post => {
                let container = url::form_urlencoded::parse(query.unwrap_or_default().as_bytes())
                    .find(|(key, _)| key == "container")
                    .map(|(_, value)| value.into_owned())
                    .unwrap_or_default();
                self.require(Kind::Container, &container).await?;
                pass()
            }

            // --- Images: read, pull, tag, classic build ---
            ["images", "json"] if get => pass(),
            ["images", "create"] if post => {
                let from_source = url::form_urlencoded::parse(query.unwrap_or_default().as_bytes())
                    .any(|(key, value)| key == "fromSrc" && !value.is_empty());
                if from_source {
                    Err("importing an image from a file or URL is not allowed".to_owned())
                } else {
                    pass()
                }
            }
            ["images", .., last]
                if (get && matches!(*last, "json" | "history")) || (post && *last == "tag") =>
            {
                pass()
            }
            ["build"] if post => {
                check_build_query(query)?;
                pass()
            }
            ["session"] | ["grpc"] => Err(
                "BuildKit is not available in this sandbox. Use the classic builder: \
                 DOCKER_BUILDKIT=0 docker build …"
                    .to_owned(),
            ),

            // --- Networks ---
            ["networks"] if get => labelled(),
            ["networks", "prune"] if post => labelled(),
            ["networks", "create"] if post => {
                let mut body = body.ok_or_else(|| "the request has no JSON body".to_owned())?;
                check_network_create(&mut body, policy)?;
                Ok(Forward {
                    body: Some(body),
                    ..Forward::default()
                })
            }
            ["networks", id] if get || delete => {
                self.require(Kind::Network, id).await?;
                pass()
            }
            ["networks", id, action] if post && matches!(*action, "connect" | "disconnect") => {
                self.require(Kind::Network, id).await?;
                let body = body.ok_or_else(|| "the request has no JSON body".to_owned())?;
                let container = body
                    .get("Container")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned();
                self.require(Kind::Container, &container).await?;
                Ok(Forward {
                    body: Some(body),
                    ..Forward::default()
                })
            }

            // --- Volumes ---
            ["volumes"] if get => labelled(),
            ["volumes", "prune"] if post => labelled(),
            ["volumes", "create"] if post => {
                let mut body = body.ok_or_else(|| "the request has no JSON body".to_owned())?;
                check_volume_create(&mut body, policy)?;
                Ok(Forward {
                    body: Some(body),
                    ..Forward::default()
                })
            }
            ["volumes", name] if get || delete => {
                self.require(Kind::Volume, name).await?;
                pass()
            }

            _ => Err(format!("`{method} {path}` is not allowed in this sandbox")),
        }
    }
}

/// Whether the filter must read the JSON body of this request before it decides.
fn has_json_body(method: &Method, path: &str) -> bool {
    if method != Method::POST {
        return false;
    }
    let segments: Vec<&str> = path.trim_matches('/').split('/').collect();
    matches!(
        segments.as_slice(),
        ["containers", "create"]
            | ["containers", _, "exec"]
            | ["networks", "create"]
            | ["networks", _, "connect" | "disconnect"]
            | ["volumes", "create"]
    )
}

fn empty_body() -> FilterBody {
    Full::new(Bytes::new())
        .map_err(|never| match never {})
        .boxed()
}

async fn handle(state: Arc<FilterState>, mut request: Request<Incoming>) -> Response<FilterBody> {
    let method = request.method().clone();
    let raw_path = request.uri().path().to_owned();
    // A path with `..` or an encoded slash could name another endpoint than the one checked.
    let lowered = raw_path.to_ascii_lowercase();
    if raw_path.contains("..") || lowered.contains("%2f") || lowered.contains("%2e") {
        return refuse("this request path is not allowed");
    }
    let path = strip_version(&raw_path).to_owned();
    let query = request.uri().query().map(ToOwned::to_owned);

    // The client's side of a connection upgrade (attach, exec start), taken before the body.
    let client_upgrade = hyper::upgrade::on(&mut request);
    let (parts, incoming) = request.into_parts();

    let (body_value, mut stream_body) = if has_json_body(&method, &path) {
        let bytes = match Limited::new(incoming, MAX_JSON_BYTES).collect().await {
            Ok(collected) => collected.to_bytes(),
            Err(_) => return refuse("the request body is too large or could not be read"),
        };
        match serde_json::from_slice::<Value>(&bytes) {
            Ok(value) => (Some(value), None),
            Err(_) => return refuse("the request body is not valid JSON"),
        }
    } else {
        (None, Some(incoming))
    };

    let forward = match state
        .decide(&method, &path, query.as_deref(), body_value)
        .await
    {
        Ok(forward) => forward,
        Err(reason) => {
            tracing::info!(%method, path = %raw_path, %reason, "Docker filter refused a request");
            return refuse(reason);
        }
    };

    // Build the request for the daemon. The original path (with its version) is kept.
    let uri = match forward.query.as_deref().or(query.as_deref()) {
        Some(query) if !query.is_empty() => format!("{raw_path}?{query}"),
        _ => raw_path.clone(),
    };
    let mut upstream = Request::builder().method(method.clone()).uri(uri);
    for (name, value) in &parts.headers {
        if name == HOST {
            continue;
        }
        if forward.body.is_some() && (name == CONTENT_LENGTH || name == TRANSFER_ENCODING) {
            continue;
        }
        upstream = upstream.header(name, value);
    }
    upstream = upstream.header(HOST, "docker");
    let body: FilterBody = match &forward.body {
        Some(value) => {
            let bytes = Bytes::from(value.to_string());
            upstream = upstream.header(CONTENT_LENGTH, bytes.len());
            Full::new(bytes).map_err(|never| match never {}).boxed()
        }
        None => match stream_body.take() {
            Some(incoming) => incoming.map_err(|e| Box::new(e) as BoxError).boxed(),
            None => empty_body(),
        },
    };
    let upstream = match upstream.body(body) {
        Ok(upstream) => upstream,
        Err(err) => return refuse(format!("the request could not be forwarded: {err}")),
    };
    let mut answer = match state.send(upstream).await {
        Ok(answer) => answer,
        Err(err) => return bad_gateway(err),
    };

    // A connection upgrade: join the two raw streams.
    if answer.status() == StatusCode::SWITCHING_PROTOCOLS {
        let daemon_upgrade = hyper::upgrade::on(&mut answer);
        tokio::spawn(async move {
            if let (Ok(client), Ok(daemon)) = (client_upgrade.await, daemon_upgrade.await) {
                let (mut client, mut daemon) = (TokioIo::new(client), TokioIo::new(daemon));
                let _ = tokio::io::copy_bidirectional(&mut client, &mut daemon).await;
            }
        });
        let mut response = Response::new(empty_body());
        *response.status_mut() = StatusCode::SWITCHING_PROTOCOLS;
        *response.headers_mut() = answer.headers().clone();
        return response;
    }

    let (answer_parts, answer_body) = answer.into_parts();
    if forward.record_exec && answer_parts.status.is_success() {
        // The answer of an exec create is a small JSON object with the new id.
        let bytes = match Limited::new(answer_body, MAX_JSON_BYTES).collect().await {
            Ok(collected) => collected.to_bytes(),
            Err(_) => return bad_gateway("the daemon's answer could not be read"),
        };
        if let Some(id) = serde_json::from_slice::<Value>(&bytes)
            .ok()
            .and_then(|value| {
                value
                    .get("Id")
                    .and_then(Value::as_str)
                    .map(ToOwned::to_owned)
            })
        {
            state
                .execs
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .insert(id);
        }
        let mut response = Response::new(Full::new(bytes).map_err(|never| match never {}).boxed());
        *response.status_mut() = answer_parts.status;
        *response.headers_mut() = answer_parts.headers;
        response.headers_mut().remove(TRANSFER_ENCODING);
        return response;
    }
    let mut response = Response::new(answer_body.map_err(|e| Box::new(e) as BoxError).boxed());
    *response.status_mut() = answer_parts.status;
    *response.headers_mut() = answer_parts.headers;
    response.headers_mut().remove(TRANSFER_ENCODING);
    response
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::Result;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    const LABEL: &str = "sess_test";

    struct Fixture {
        dir: tempfile::TempDir,
        workspace: PathBuf,
        outside: PathBuf,
        policy: DockerFilterPolicy,
    }

    fn fixture() -> Result<Fixture> {
        let dir = tempfile::Builder::new().prefix("bsdf").tempdir_in("/tmp")?;
        let root = std::fs::canonicalize(dir.path())?;
        let workspace = root.join("ws");
        let readable = root.join("ro");
        let outside = root.join("outside");
        for path in [&workspace, &readable, &outside] {
            std::fs::create_dir_all(path)?;
        }
        std::fs::create_dir_all(workspace.join("src"))?;
        Ok(Fixture {
            policy: DockerFilterPolicy {
                session_label: LABEL.to_owned(),
                writable_mounts: vec![workspace.clone()],
                readable_mounts: vec![readable],
                denied_paths: Vec::new(),
                write_denied_paths: Vec::new(),
            },
            dir,
            workspace,
            outside,
        })
    }

    fn create(
        policy: &DockerFilterPolicy,
        host_config: Value,
    ) -> Result<(Value, Referenced), String> {
        let mut body = json!({ "Image": "alpine", "Cmd": ["true"], "HostConfig": host_config });
        let referenced = check_container_create(&mut body, policy)?;
        Ok((body, referenced))
    }

    #[test]
    fn version_prefixes_and_label_filters() -> Result<()> {
        assert_eq!(strip_version("/v1.47/containers/json"), "/containers/json");
        assert_eq!(strip_version("/containers/json"), "/containers/json");
        assert_eq!(strip_version("/volumes/v1"), "/volumes/v1");
        assert_eq!(strip_version("/v1/containers"), "/v1/containers");

        let decode = |query: &str| -> Value {
            let filters = url::form_urlencoded::parse(query.as_bytes())
                .find(|(key, _)| key == "filters")
                .map(|(_, value)| value.into_owned())
                .unwrap_or_default();
            serde_json::from_str(&filters).unwrap_or_default()
        };
        let label = format!("{DOCKER_SESSION_LABEL}={LABEL}");
        assert_eq!(
            decode(&with_label_filter(None, &label).map_err(anyhow::Error::msg)?),
            json!({ "label": [label] })
        );
        // The client's own filters stay, in both forms that Docker accepts.
        let query = "all=1&filters=%7B%22status%22%3A%5B%22running%22%5D%2C%22label%22%3A%5B%22a%3Db%22%5D%7D";
        let merged = with_label_filter(Some(query), &label).map_err(anyhow::Error::msg)?;
        assert!(merged.starts_with("all=1&filters="));
        assert_eq!(
            decode(&merged),
            json!({ "status": ["running"], "label": ["a=b", label] })
        );
        let old_form = "filters=%7B%22label%22%3A%7B%22a%3Db%22%3Atrue%7D%7D";
        assert_eq!(
            decode(&with_label_filter(Some(old_form), &label).map_err(anyhow::Error::msg)?),
            json!({ "label": { "a=b": true, label.clone(): true } })
        );
        assert!(with_label_filter(Some("filters=not-json"), &label).is_err());
        Ok(())
    }

    #[test]
    fn a_container_gets_the_session_label_and_only_reachable_mounts() -> Result<()> {
        let fx = fixture()?;
        let ws = fx.workspace.to_string_lossy().into_owned();
        // A symlink inside the workspace that points outside it.
        std::os::unix::fs::symlink(&fx.outside, fx.workspace.join("escape"))?;
        // A socket inside the workspace.
        let _socket = std::os::unix::net::UnixListener::bind(fx.workspace.join("x.sock"))?;

        let (body, referenced) = create(
            &fx.policy,
            json!({
                "Binds": [format!("{ws}/src:/app:ro"), "/data", "cache:/cache"],
                "Mounts": [{ "Type": "bind", "Source": format!("{ws}/./src"), "Target": "/src" },
                           { "Type": "volume", "Source": "deps", "Target": "/deps" },
                           { "Type": "tmpfs", "Target": "/scratch" }],
                "PortBindings": { "80/tcp": [{ "HostIp": "", "HostPort": "8080" }] },
                "NetworkMode": "appnet",
                "AutoRemove": true,
                "Privileged": false, "CapAdd": null, "Devices": [], "SecurityOpt": null,
                "RestartPolicy": { "Name": "no" },
            }),
        )
        .map_err(anyhow::Error::msg)?;
        assert_eq!(body["Labels"][DOCKER_SESSION_LABEL], LABEL);
        // Sources are rewritten to the resolved path.
        assert_eq!(body["HostConfig"]["Binds"][0], format!("{ws}/src:/app:ro"));
        assert_eq!(
            body["HostConfig"]["Mounts"][0]["Source"],
            format!("{ws}/src")
        );
        // A published port is for this machine only.
        assert_eq!(
            body["HostConfig"]["PortBindings"]["80/tcp"][0]["HostIp"],
            "127.0.0.1"
        );
        // Named volumes and networks must belong to the session; the caller checks that.
        assert_eq!(referenced.volumes, vec!["cache", "deps"]);
        assert_eq!(referenced.networks, vec!["appnet"]);

        let refused = |host_config: Value| -> String {
            match create(&fx.policy, host_config) {
                Err(reason) => reason,
                Ok((body, _)) => panic!("must be refused: {body}"),
            }
        };
        let outside = fx.outside.to_string_lossy().into_owned();
        assert!(
            refused(json!({ "Binds": [format!("{outside}:/x")] })).contains("outside the folders")
        );
        assert!(refused(json!({ "Binds": ["/:/host"] })).contains("outside the folders"));
        assert!(refused(json!({ "Binds": [format!("{ws}/escape:/x")] }))
            .contains("outside the folders"));
        assert!(
            refused(json!({ "Binds": [format!("{ws}/x.sock:/var/run/docker.sock")] }))
                .contains("is a socket")
        );
        assert!(
            refused(json!({ "Binds": [format!("{ws}/missing:/x")] })).contains("does not exist")
        );
        assert!(refused(json!({ "Binds": [format!("{ws}:/x:rshared")] })).contains("bind option"));
        assert!(refused(
            json!({ "Mounts": [{ "Type": "bind", "Source": outside, "Target": "/x" }] })
        )
        .contains("outside the folders"));
        assert!(
            refused(json!({ "Mounts": [{ "Type": "npipe", "Source": "x", "Target": "/x" }] }))
                .contains("mount type")
        );
        assert!(refused(json!({ "Mounts": [{ "Type": "volume", "Source": "v", "Target": "/x",
            "VolumeOptions": { "DriverConfig": { "Name": "local", "Options": { "device": "/" } } } }] }))
            .contains("driver configuration"));
        // The read-only root: only with `ro`.
        let ro = fx.policy.readable_mounts[0].to_string_lossy().into_owned();
        assert!(create(&fx.policy, json!({ "Binds": [format!("{ro}:/ref:ro")] })).is_ok());
        assert!(refused(json!({ "Binds": [format!("{ro}:/ref")] })).contains("read-only"));
        drop(fx.dir);
        Ok(())
    }

    #[test]
    fn mounts_never_reach_paths_the_agent_may_not_write() -> Result<()> {
        let mut fx = fixture()?;
        let ws = fx.workspace.to_string_lossy().into_owned();
        let hooks = fx.workspace.join(".git/hooks");
        let secret = fx.workspace.join("secret");
        std::fs::create_dir_all(&hooks)?;
        std::fs::create_dir_all(&secret)?;
        std::fs::create_dir_all(fx.workspace.join("target"))?;
        fx.policy.write_denied_paths.push(hooks.clone());
        let refused =
            |policy: &DockerFilterPolicy, host_config: Value| match create(policy, host_config) {
                Ok(_) => "accepted".to_owned(),
                Err(reason) => reason,
            };

        // A writable mount of the workspace would let the daemon write `.git/hooks`.
        for host_config in [
            json!({ "Binds": [format!("{ws}:/app")] }),
            json!({ "Binds": [format!("{ws}/.git:/g")] }),
            json!({ "Binds": [format!("{ws}/.git/hooks:/h")] }),
            json!({ "Mounts": [{ "Type": "bind", "Source": ws, "Target": "/app" }] }),
        ] {
            let reason = refused(&fx.policy, host_config.clone());
            assert!(
                reason.contains("read-only in this sandbox"),
                "{host_config}: {reason}"
            );
        }
        // A symlink that leads into the read-only path is resolved first.
        std::os::unix::fs::symlink(&hooks, fx.workspace.join("link"))?;
        assert!(
            refused(&fx.policy, json!({ "Binds": [format!("{ws}/link:/h")] }))
                .contains("read-only")
        );

        // Read-only is fine, and so is a writable subfolder without a read-only path in it.
        let secret_free = fx.workspace.join("target").to_string_lossy().into_owned();
        assert!(create(&fx.policy, json!({ "Binds": [format!("{ws}/.git:/g:ro")] })).is_ok());
        assert!(create(
            &fx.policy,
            json!({ "Binds": [format!("{secret_free}:/out")] })
        )
        .is_ok());
        assert!(create(
            &fx.policy,
            json!({ "Mounts": [{ "Type": "bind", "Source": format!("{ws}/.git"), "Target": "/g",
                                 "ReadOnly": true }] })
        )
        .is_ok());

        // A denied path cannot be mounted at all, not even read-only or as part of its parent.
        fx.policy.write_denied_paths.clear();
        fx.policy.denied_paths.push(secret.clone());
        for host_config in [
            json!({ "Binds": [format!("{ws}:/app:ro")] }),
            json!({ "Binds": [format!("{}:/s:ro", secret.display())] }),
        ] {
            let reason = refused(&fx.policy, host_config.clone());
            assert!(reason.contains("denies"), "{host_config}: {reason}");
        }
        drop(fx.dir);
        Ok(())
    }

    #[test]
    fn settings_that_give_a_container_more_power_are_refused() -> Result<()> {
        let fx = fixture()?;
        for (host_config, needle) in [
            (json!({ "Privileged": true }), "Privileged"),
            (json!({ "CapAdd": ["SYS_ADMIN"] }), "CapAdd"),
            (
                json!({ "Devices": [{ "PathOnHost": "/dev/disk0" }] }),
                "Devices",
            ),
            (
                json!({ "DeviceRequests": [{ "Count": -1 }] }),
                "DeviceRequests",
            ),
            (
                json!({ "SecurityOpt": ["seccomp=unconfined"] }),
                "SecurityOpt",
            ),
            (
                json!({ "Sysctls": { "net.ipv4.ip_forward": "1" } }),
                "Sysctls",
            ),
            (json!({ "NetworkMode": "host" }), "network mode"),
            (json!({ "NetworkMode": "container:other" }), "network mode"),
            (json!({ "PidMode": "host" }), "PidMode"),
            (json!({ "IpcMode": "host" }), "IpcMode"),
            (json!({ "UsernsMode": "host" }), "UsernsMode"),
            (json!({ "UTSMode": "host" }), "UTSMode"),
            (json!({ "CgroupnsMode": "host" }), "CgroupnsMode"),
            (json!({ "VolumesFrom": ["other"] }), "VolumesFrom"),
            (json!({ "CgroupParent": "/x" }), "CgroupParent"),
            (json!({ "Runtime": "sysbox" }), "Runtime"),
            (
                json!({ "MaskedPaths": [] , "ReadonlyPaths": ["/proc"] }),
                "ReadonlyPaths",
            ),
            (json!({ "PublishAllPorts": true }), "PublishAllPorts"),
            (
                json!({ "RestartPolicy": { "Name": "always" } }),
                "restart policy",
            ),
            (json!({ "LogConfig": { "Type": "syslog" } }), "log driver"),
            (json!({ "OomScoreAdj": -500 }), "OomScoreAdj"),
            (
                json!({ "PortBindings": { "80/tcp": [{ "HostIp": "192.168.1.5" }] } }),
                "127.0.0.1",
            ),
            (json!({ "SomethingNew": "value" }), "SomethingNew"),
        ] {
            match create(&fx.policy, host_config.clone()) {
                Err(reason) => assert!(reason.contains(needle), "{host_config}: {reason}"),
                Ok(_) => panic!("must be refused: {host_config}"),
            }
        }
        // The same keys with empty values are what the Docker CLI sends by default.
        assert!(create(
            &fx.policy,
            json!({ "Privileged": false, "CapAdd": null, "Devices": [], "SecurityOpt": null,
                    "NetworkMode": "default", "PidMode": "", "IpcMode": "", "UsernsMode": "",
                    "UTSMode": "", "CgroupnsMode": "", "VolumesFrom": null, "Runtime": "",
                    "MaskedPaths": null, "ReadonlyPaths": null, "PublishAllPorts": false,
                    "RestartPolicy": { "Name": "", "MaximumRetryCount": 0 },
                    "LogConfig": { "Type": "", "Config": {} }, "OomScoreAdj": 0,
                    "ConsoleSize": [40, 120], "Memory": 0 }),
        )
        .is_ok());
        // An unknown top-level setting is refused too.
        let mut body = json!({ "Image": "alpine", "NewTopLevelThing": { "x": 1 } });
        assert!(check_container_create(&mut body, &fx.policy).is_err());

        assert!(check_exec_create(&json!({ "Cmd": ["sh"], "Privileged": true })).is_err());
        assert!(check_exec_create(&json!({ "Cmd": ["sh"], "Privileged": false })).is_ok());

        let mut network = json!({ "Name": "appnet", "Driver": "bridge" });
        check_network_create(&mut network, &fx.policy).map_err(anyhow::Error::msg)?;
        assert_eq!(network["Labels"][DOCKER_SESSION_LABEL], LABEL);
        for bad in [
            json!({ "Name": "n", "Driver": "host" }),
            json!({ "Name": "n", "Driver": "macvlan" }),
            json!({ "Name": "n", "Options": { "com.docker.network.bridge.name": "br0" } }),
            json!({ "Name": "n", "Scope": "swarm" }),
        ] {
            assert!(
                check_network_create(&mut bad.clone(), &fx.policy).is_err(),
                "{bad}"
            );
        }

        let mut volume = json!({ "Name": "cache", "Labels": null });
        check_volume_create(&mut volume, &fx.policy).map_err(anyhow::Error::msg)?;
        assert_eq!(volume["Labels"][DOCKER_SESSION_LABEL], LABEL);
        assert!(check_volume_create(
            &mut json!({ "Name": "v", "DriverOpts": { "type": "none", "o": "bind", "device": "/" } }),
            &fx.policy
        )
        .is_err());
        assert!(
            check_volume_create(&mut json!({ "Name": "v", "Driver": "nfs" }), &fx.policy).is_err()
        );

        assert!(check_build_query(Some("t=app&dockerfile=Dockerfile")).is_ok());
        assert!(check_build_query(Some("networkmode=host")).is_err());
        assert!(check_build_query(Some("version=2&session=abc")).is_err());
        assert!(check_build_query(Some("remote=https://example.com/ctx.tar")).is_err());
        Ok(())
    }

    /// One request that the fake daemon saw.
    #[derive(Debug, Clone)]
    struct Seen {
        method: String,
        uri: String,
        body: String,
    }

    /// A fake Docker daemon on a Unix socket. Objects whose name starts with `mine` carry the
    /// session label; every other object belongs to someone else.
    fn fake_daemon(socket: &Path) -> Result<Arc<Mutex<Vec<Seen>>>> {
        let seen: Arc<Mutex<Vec<Seen>>> = Arc::default();
        let listener = UnixListener::bind(socket)?;
        let recorder = Arc::clone(&seen);
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let recorder = Arc::clone(&recorder);
                tokio::spawn(async move {
                    let service = service_fn(move |mut request: Request<Incoming>| {
                        let recorder = Arc::clone(&recorder);
                        async move {
                            let method = request.method().to_string();
                            let uri = request.uri().to_string();
                            let path = strip_version(request.uri().path()).to_owned();
                            let upgrade = request.headers().contains_key(http::header::UPGRADE);
                            let on_upgrade = hyper::upgrade::on(&mut request);
                            let body = request
                                .into_body()
                                .collect()
                                .await
                                .map(|c| String::from_utf8_lossy(&c.to_bytes()).into_owned())
                                .unwrap_or_default();
                            recorder
                                .lock()
                                .expect("lock")
                                .push(Seen { method, uri, body });

                            let segments: Vec<&str> = path.trim_matches('/').split('/').collect();
                            let labels = |name: &str| {
                                if name.starts_with("mine") {
                                    json!({ DOCKER_SESSION_LABEL: LABEL })
                                } else {
                                    json!({ DOCKER_SESSION_LABEL: "another-session" })
                                }
                            };
                            let (status, answer) = match segments.as_slice() {
                                ["containers", name, "json"] => (
                                    200,
                                    json!({ "Id": name, "Config": { "Labels": labels(name) } }),
                                ),
                                ["networks", name] | ["volumes", name]
                                    if !matches!(*name, "create" | "prune") =>
                                {
                                    (200, json!({ "Name": name, "Labels": labels(name) }))
                                }
                                ["containers", "create"] => (201, json!({ "Id": "mine-new" })),
                                ["containers", _, "exec"] => (201, json!({ "Id": "exec-1" })),
                                ["containers", _, "attach"] if upgrade => {
                                    // Echo the raw stream after the upgrade.
                                    tokio::spawn(async move {
                                        if let Ok(upgraded) = on_upgrade.await {
                                            let mut io = TokioIo::new(upgraded);
                                            let mut buffer = [0u8; 64];
                                            while let Ok(n) = io.read(&mut buffer).await {
                                                if n == 0
                                                    || io.write_all(&buffer[..n]).await.is_err()
                                                {
                                                    break;
                                                }
                                            }
                                        }
                                    });
                                    let mut response = Response::new(empty_body());
                                    *response.status_mut() = StatusCode::SWITCHING_PROTOCOLS;
                                    response.headers_mut().insert(
                                        http::header::CONNECTION,
                                        HeaderValue::from_static("Upgrade"),
                                    );
                                    response.headers_mut().insert(
                                        http::header::UPGRADE,
                                        HeaderValue::from_static("tcp"),
                                    );
                                    return Ok::<_, std::convert::Infallible>(response);
                                }
                                _ => (200, json!({ "ok": true })),
                            };
                            let mut response = Response::new(
                                Full::new(Bytes::from(answer.to_string()))
                                    .map_err(|never| match never {})
                                    .boxed(),
                            );
                            *response.status_mut() =
                                StatusCode::from_u16(status).unwrap_or(StatusCode::OK);
                            Ok(response)
                        }
                    });
                    let _ = hyper::server::conn::http1::Builder::new()
                        .serve_connection(TokioIo::new(stream), service)
                        .with_upgrades()
                        .await;
                });
            }
        });
        Ok(seen)
    }

    /// Sends one request through the filter and returns `(status, body)`.
    async fn call(
        filter: &Path,
        method: &str,
        uri: &str,
        body: Option<Value>,
    ) -> Result<(u16, String)> {
        let stream = UnixStream::connect(filter).await?;
        let (mut sender, connection) =
            hyper::client::conn::http1::handshake(TokioIo::new(stream)).await?;
        tokio::spawn(connection);
        let mut request = Request::builder()
            .method(method)
            .uri(uri)
            .header(HOST, "docker");
        let payload: FilterBody = match body {
            Some(value) => {
                request = request.header(CONTENT_TYPE, "application/json");
                Full::new(Bytes::from(value.to_string()))
                    .map_err(|never| match never {})
                    .boxed()
            }
            None => empty_body(),
        };
        let response = sender.send_request(request.body(payload)?).await?;
        let status = response.status().as_u16();
        let bytes = response.into_body().collect().await?.to_bytes();
        Ok((status, String::from_utf8_lossy(&bytes).into_owned()))
    }

    #[tokio::test]
    async fn the_filter_passes_own_objects_and_refuses_the_rest() -> Result<()> {
        let fx = fixture()?;
        let daemon_socket = fx.dir.path().join("daemon.sock");
        let filter_socket = fx.dir.path().join("filter.sock");
        let seen = fake_daemon(&daemon_socket)?;
        let _filter = SocketFilter::start(
            &tokio::runtime::Handle::current(),
            &filter_socket,
            &daemon_socket,
            fx.policy.clone(),
        )?;
        let ws = fx.workspace.to_string_lossy().into_owned();

        // Read-only system calls pass, with the version prefix kept.
        assert_eq!(
            call(&filter_socket, "GET", "/v1.47/version", None).await?.0,
            200
        );
        assert_eq!(call(&filter_socket, "HEAD", "/_ping", None).await?.0, 200);

        // Lists show only this session's objects.
        assert_eq!(
            call(&filter_socket, "GET", "/v1.47/containers/json?all=1", None)
                .await?
                .0,
            200
        );
        // A create gets the label; a mount outside the workspace never reaches the daemon.
        let created = call(
            &filter_socket,
            "POST",
            "/v1.47/containers/create?name=web",
            Some(json!({ "Image": "alpine", "HostConfig": { "Binds": [format!("{ws}:/app")], "NetworkMode": "mine-net" } })),
        )
        .await?;
        assert_eq!(created.0, 201, "{}", created.1);
        let escape = call(
            &filter_socket,
            "POST",
            "/containers/create",
            Some(json!({ "Image": "alpine", "HostConfig": { "Binds": ["/:/host"] } })),
        )
        .await?;
        assert_eq!(escape.0, 403);
        assert!(escape.1.contains("Bot Swarm sandbox"), "{}", escape.1);
        let foreign_volume = call(
            &filter_socket,
            "POST",
            "/containers/create",
            Some(json!({ "Image": "alpine", "HostConfig": { "Binds": ["theirs:/data"] } })),
        )
        .await?;
        assert_eq!(foreign_volume.0, 403);
        assert!(
            foreign_volume.1.contains("docker volume create"),
            "{}",
            foreign_volume.1
        );

        // Own container: actions pass. Another session's container: refused.
        assert_eq!(
            call(&filter_socket, "POST", "/containers/mine-1/start", None)
                .await?
                .0,
            200
        );
        assert_eq!(
            call(&filter_socket, "DELETE", "/containers/mine-1?force=1", None)
                .await?
                .0,
            200
        );
        for (method, uri) in [
            ("POST", "/containers/theirs/start"),
            ("GET", "/containers/theirs/json"),
            ("GET", "/containers/theirs/logs?stdout=1"),
            ("DELETE", "/containers/theirs"),
            ("DELETE", "/networks/theirs"),
            ("DELETE", "/volumes/theirs"),
        ] {
            assert_eq!(
                call(&filter_socket, method, uri, None).await?.0,
                403,
                "{method} {uri}"
            );
        }

        // An exec instance is usable only when this session created it.
        assert_eq!(
            call(
                &filter_socket,
                "POST",
                "/exec/exec-1/start",
                Some(json!({}))
            )
            .await?
            .0,
            403
        );
        let exec = call(
            &filter_socket,
            "POST",
            "/containers/mine-1/exec",
            Some(json!({ "Cmd": ["sh"] })),
        )
        .await?;
        assert_eq!(exec.0, 201);
        assert!(exec.1.contains("exec-1"));
        assert_eq!(
            call(
                &filter_socket,
                "POST",
                "/exec/exec-1/start",
                Some(json!({}))
            )
            .await?
            .0,
            200
        );
        let privileged = call(
            &filter_socket,
            "POST",
            "/containers/mine-1/exec",
            Some(json!({ "Cmd": ["sh"], "Privileged": true })),
        )
        .await?;
        assert_eq!(privileged.0, 403);

        // Endpoints outside the allowlist never reach the daemon.
        for (method, uri) in [
            ("POST", "/swarm/init"),
            ("GET", "/secrets"),
            ("POST", "/plugins/pull"),
            ("DELETE", "/images/alpine"),
            ("POST", "/images/prune"),
            ("POST", "/session"),
            ("GET", "/system/df"),
            ("POST", "/containers/mine-1/update"),
            ("GET", "/containers/../version"),
            ("GET", "/containers/mine-1%2F..%2Ftheirs/json"),
            ("POST", "/build?networkmode=host"),
        ] {
            assert_eq!(
                call(&filter_socket, method, uri, None).await?.0,
                403,
                "{method} {uri}"
            );
        }

        let seen = seen.lock().expect("lock").clone();
        let uris: Vec<&str> = seen.iter().map(|s| s.uri.as_str()).collect();
        // The list request carries the label filter.
        let list = seen
            .iter()
            .find(|s| s.uri.starts_with("/v1.47/containers/json"))
            .expect("the list reached the daemon");
        assert!(
            list.uri.contains("all=1") && list.uri.contains("bot-swarm.session%3Dsess_test"),
            "{}",
            list.uri
        );
        // The create that reached the daemon carries the label and the resolved mount.
        let create = seen
            .iter()
            .find(|s| s.method == "POST" && s.uri.starts_with("/v1.47/containers/create"))
            .expect("the create reached the daemon");
        let sent: Value = serde_json::from_str(&create.body)?;
        assert_eq!(sent["Labels"][DOCKER_SESSION_LABEL], LABEL);
        assert_eq!(sent["HostConfig"]["Binds"][0], format!("{ws}:/app"));
        assert!(create.uri.ends_with("?name=web"));
        // Nothing that was refused reached the daemon, except ownership look-ups.
        assert!(!uris.iter().any(|u| u.contains("/swarm")
            || u.contains("secrets")
            || u.contains("plugins")
            || u.contains("/build")
            || u.contains("theirs/start")
            || u.contains("update")));
        assert_eq!(
            seen.iter()
                .filter(|s| s.method == "POST" && s.uri.contains("containers/create"))
                .count(),
            1
        );
        Ok(())
    }

    #[tokio::test]
    async fn an_attach_upgrade_joins_the_two_raw_streams() -> Result<()> {
        let fx = fixture()?;
        let daemon_socket = fx.dir.path().join("daemon.sock");
        let filter_socket = fx.dir.path().join("filter.sock");
        let _seen = fake_daemon(&daemon_socket)?;
        let _filter = SocketFilter::start(
            &tokio::runtime::Handle::current(),
            &filter_socket,
            &daemon_socket,
            fx.policy.clone(),
        )?;
        let mut stream = UnixStream::connect(&filter_socket).await?;
        stream
            .write_all(
                b"POST /v1.47/containers/mine-1/attach?stream=1&stdin=1&stdout=1 HTTP/1.1\r\n\
                  Host: docker\r\nConnection: Upgrade\r\nUpgrade: tcp\r\n\r\n",
            )
            .await?;
        let mut head = Vec::new();
        let mut byte = [0u8; 1];
        while !head.ends_with(b"\r\n\r\n") {
            stream.read_exact(&mut byte).await?;
            head.push(byte[0]);
        }
        assert!(
            String::from_utf8_lossy(&head).starts_with("HTTP/1.1 101"),
            "{}",
            String::from_utf8_lossy(&head)
        );
        stream.write_all(b"hello container").await?;
        let mut echoed = [0u8; 15];
        tokio::time::timeout(
            std::time::Duration::from_secs(5),
            stream.read_exact(&mut echoed),
        )
        .await??;
        assert_eq!(&echoed, b"hello container");

        // The same upgrade for another session's container is refused before the daemon.
        let mut other = UnixStream::connect(&filter_socket).await?;
        other
            .write_all(
                b"POST /containers/theirs/attach?stream=1 HTTP/1.1\r\nHost: docker\r\n\
                  Connection: Upgrade\r\nUpgrade: tcp\r\n\r\n",
            )
            .await?;
        let mut answer = [0u8; 12];
        other.read_exact(&mut answer).await?;
        assert_eq!(&answer, b"HTTP/1.1 403");
        Ok(())
    }
}
