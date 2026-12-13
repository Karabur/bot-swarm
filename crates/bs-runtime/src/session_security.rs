//! Runs the security layer for one CLI turn: settings and grants in, a checked sandbox plan and
//! running brokers out.
//!
//! This is the only place where secret values leave the vault for a CLI turn. They go to a
//! broker that runs outside the sandbox (the SSH agent, the session gateway), never to the
//! agent.

use std::collections::{BTreeSet, HashMap};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use bs_harnesses::TurnRequest;
use bs_security::{
    host_matches, AccessRequest, AuthScheme, BrokerSpec, GatewayEndpoint, HttpRoute, NetRule,
    NetworkMode, SessionPlan,
};
use bs_storage::StorageDb;
use bs_vault::{
    basic_authorization, bearer_authorization, token_authorization, EgressAuthorizer, EgressFuture,
    GatewayRoute, GatewaySecretLeases, SessionGateway, SessionGatewayConfig, USER_GH_LOGIN_SECRET,
};
use zeroize::Zeroizing;

use crate::access::{
    load_settings, request_access, session_grants, AccessOutcome, AccessSubject,
    SOURCE_EGRESS_PROXY,
};
use crate::config::{dedup_paths, find_executable};
use crate::runtime::RuntimeShared;
use crate::sandbox_policy::SandboxPolicyPaths;

/// Something that must stay alive for the whole turn (a running broker).
pub(crate) type TurnGuard = Box<dyn std::any::Any + Send>;

/// How long the gateway holds a connection to a new host while the user decides.
const EGRESS_APPROVAL_WAIT: Duration = Duration::from_secs(90);
/// How long a refused host stays refused without a new prompt.
const EGRESS_DENIAL_MEMORY: Duration = Duration::from_secs(10 * 60);
/// File name of the gateway's Unix socket inside the session's socket directory.
const GATEWAY_SOCKET: &str = "gw.sock";

/// What the security layer produced for one turn.
pub(crate) struct SecuredTurn {
    /// Brokers that must run until the turn ends.
    pub guards: Vec<TurnGuard>,
    /// Notices for the user about what the Bot can do.
    pub notices: Vec<String>,
}

/// The folders that grants opened for the running turn of a session, as `(path, write)`.
pub(crate) type AppliedPathGrants = Vec<(PathBuf, bool)>;

/// Longest socket path we accept. macOS allows 103 bytes; keep room for the file name.
const MAX_SOCKET_DIR_LEN: usize = 80;

/// The kernel-owned directory for the broker sockets of one session.
///
/// A Unix socket path is limited to about 100 bytes, so the directory name is short: the last
/// characters of the session id (its random part). With a very long home path, the directory
/// moves to `/private/tmp`, which no sandbox can reach. Brokers create it with mode `0700` and
/// stop when another user owns it.
pub(crate) fn session_socket_dir(bot_swarm_home: &std::path::Path, session_id: &str) -> PathBuf {
    let tail: String = {
        let clean: Vec<char> = session_id
            .chars()
            .filter(char::is_ascii_alphanumeric)
            .collect();
        clean[clean.len().saturating_sub(14)..].iter().collect()
    };
    let preferred = bot_swarm_home.join("run").join("s").join(&tail);
    if preferred.as_os_str().len() <= MAX_SOCKET_DIR_LEN {
        return preferred;
    }
    use std::os::unix::fs::MetadataExt;
    // The owner of the Bot Swarm home is the user this app runs as.
    let uid = std::fs::metadata(bot_swarm_home)
        .map(|meta| meta.uid())
        .unwrap_or_default();
    PathBuf::from(format!("/private/tmp/bot-swarm-s-{uid}")).join(tail)
}

fn random_token() -> String {
    format!("{}{}", ulid::Ulid::new(), ulid::Ulid::new()).to_ascii_lowercase()
}

/// Runs the security kernel over a planned CLI turn and starts the brokers it asks for.
///
/// The kernel takes the grants the runtime computed, starts from a closed base profile (empty
/// environment, no Unix socket except Core's own, no host service), lets the enabled sandbox
/// extensions open what their tool needs, and writes the result back into the request.
pub(crate) async fn apply_security_layer(
    shared: &Arc<RuntimeShared>,
    request: &mut TurnRequest,
    bot_name: Option<&str>,
    allowed_secrets: &[String],
) -> Result<SecuredTurn, String> {
    let config = &shared.config;
    let session_id = request.principal.session_id.clone();
    let bot_id = request.principal.bot_id.clone();
    let project_id = request.principal.project_id.clone();
    let session_tmp = config.session_tmp_root.join(session_id.as_str());

    // Settings and grants are read fresh for every turn: a change needs no restart of the app.
    let settings = load_settings(&shared.db).await;
    let grants = session_grants(
        &shared.db,
        &session_id,
        bot_id.as_ref(),
        project_id.as_ref(),
    )
    .await
    .map_err(|e| format!("Agent run blocked: could not load the access grants ({e})"))?;
    let bot_key = bot_id.as_ref().map(|b| b.as_str().to_owned());
    let project_key = project_id.as_ref().map(|p| p.as_str().to_owned());
    let enabled: BTreeSet<String> = shared
        .security
        .manifests()
        .into_iter()
        .filter(|manifest| {
            settings.extension_enabled(
                &manifest.id,
                manifest.default_enabled,
                bot_key.as_deref(),
                project_key.as_deref(),
            )
        })
        .map(|manifest| manifest.id)
        .collect();
    let network = settings.network_mode_for(bot_key.as_deref(), project_key.as_deref());
    let ask_before_new_ssh_host = settings.ssh_host_approval;
    // The extension host reads the linked keys when the `ssh` extension asks for key references.
    *shared
        .linked_ssh_keys
        .write()
        .unwrap_or_else(|p| p.into_inner()) = settings.linked_ssh_keys.clone();

    // The Bot's own vault secrets: leases now, placeholders for the agent, hosts for the gateway.
    let turn_secrets =
        crate::bot_secrets::prepare_turn_secrets(shared, &request.principal, allowed_secrets).await;

    let socket_dir = session_socket_dir(&config.bot_swarm_home, session_id.as_str());
    // The gateway's TCP door. Core binds it now, so the port is known before the plan is made
    // and no other process can take it in between.
    let tcp_listener = std::net::TcpListener::bind("127.0.0.1:0")
        .map_err(|e| format!("Agent run blocked: could not open the session gateway port ({e})"))?;
    let port = tcp_listener
        .local_addr()
        .map_err(|e| format!("Agent run blocked: could not read the session gateway port ({e})"))?
        .port();
    let gateway = GatewayEndpoint {
        socket: socket_dir.join(GATEWAY_SOCKET),
        port,
        token: random_token(),
    };

    // The git common dir comes from the project record, never from the workspace's `.git`.
    let trusted_git_common_dir = match &project_id {
        Some(project_id) => crate::executor::project_repo_root(shared, project_id)
            .await
            .and_then(|repo| bs_security::trusted_git_common_dir(&repo)),
        None => None,
    };
    let ctx = bs_security::SessionSecurityContext {
        session_id: session_id.clone(),
        session_kind: request.principal.session_kind,
        bot_id: bot_id.clone(),
        bot_name: bot_name.map(ToOwned::to_owned),
        project_id: project_id.clone(),
        workspace_root: request.workspace_root.clone(),
        trusted_git_common_dir,
        // Generated files live in the kernel-owned socket directory, which neither the agent
        // nor a container can write: never in the session's temp directory.
        session_dir: bs_security::SecurityKernel::session_dir(&socket_dir),
        session_tmp: session_tmp.clone(),
        socket_dir,
        network,
        gateway: Some(gateway),
        enabled_extensions: enabled.clone(),
        extension_grants: grants.extension_requests(),
    };
    let applied_path_grants = grants.paths();
    // The Bot Swarm home is denied as a whole. Only what the runtime itself grants this session
    // stays reachable: its workspace, its readable and writable paths, its own socket
    // directory (gateway, SSH agent, generated files), the Core MCP socket, and the project's
    // git directory. A grant can never open another part of it (`deny_roots`).
    let keep: Vec<PathBuf> = std::iter::once(request.workspace_root.clone())
        .chain(request.extra_readable_paths.iter().cloned())
        .chain(request.extra_writable_paths.iter().cloned())
        .chain(std::iter::once(ctx.socket_dir.clone()))
        .chain(ctx.trusted_git_common_dir.iter().cloned())
        .collect();
    request
        .denied_paths
        .extend(crate::config::bot_swarm_home_denies(config, &keep));
    request
        .deny_roots
        .push(bs_sandbox::canonicalize_best_effort(&config.bot_swarm_home));
    let base = bs_security::BaseGrants {
        readable: std::mem::take(&mut request.extra_readable_paths),
        writable: std::mem::take(&mut request.extra_writable_paths),
        denied: dedup_paths(std::mem::take(&mut request.denied_paths)),
        deny_roots: dedup_paths(std::mem::take(&mut request.deny_roots)),
        write_denied: dedup_paths(std::mem::take(&mut request.write_denied_paths)),
        env: std::mem::take(&mut request.extra_env).into_iter().collect(),
        session_tmp,
        core_sockets: config.mcp_socket_path.iter().cloned().collect(),
        grants,
        egress_allowlist: settings.egress_allowlist.clone(),
        secret_hosts: turn_secrets.hosts.clone(),
    };
    let subject = AccessSubject::new(
        session_id.clone(),
        bot_id,
        project_id,
        &request.principal.trigger_provenance,
    )
    .with_cancel(shared.turn_cancel(&session_id));

    // Planning reads the vault and writes small files; brokers start processes. Keep all of it
    // off the async workers.
    let worker = Arc::clone(shared);
    let runtime = tokio::runtime::Handle::current();
    let gateway_leases = turn_secrets.gateway_leases.clone();
    let (plan, guards) = tokio::task::spawn_blocking(move || {
        let plan = worker
            .security
            .plan_session(&ctx, base, &|id| enabled.contains(id))
            .map_err(|e| format!("Agent run blocked by the security layer: {e}"))?;
        let guards = start_brokers(
            &worker,
            &runtime,
            &plan,
            tcp_listener,
            &subject,
            ask_before_new_ssh_host,
            gateway_leases,
        )?;
        Ok::<_, String>((plan, guards))
    })
    .await
    .map_err(|e| format!("The security layer stopped unexpectedly: {e}"))??;
    for skipped in &plan.skipped_extensions {
        tracing::debug!(extension = %skipped.id, reason = %skipped.reason, "sandbox extension skipped");
    }
    // The self-update tools exist only for a turn where the self-dev extension is active.
    shared.self_update.set_session_enabled(
        &session_id,
        plan.active_extensions
            .iter()
            .any(|id| id == bs_security::SELF_DEV_EXTENSION_ID),
    );
    shared
        .applied_path_grants
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .insert(session_id, applied_path_grants);

    let SessionPlan {
        readable,
        writable,
        denied,
        write_denied,
        env,
        unix_socket_connect,
        unix_socket_dirs,
        network,
        loopback_ports,
        preamble,
        notices,
        brokers,
        ..
    } = plan;
    let gateway_endpoint = brokers.iter().find_map(|broker| match broker {
        BrokerSpec::HttpGateway { endpoint, .. } => Some(endpoint.clone()),
        _ => None,
    });
    request.extra_readable_paths = dedup_paths(readable);
    request.extra_writable_paths = dedup_paths(writable);
    request.denied_paths = dedup_paths(denied);
    request.write_denied_paths = dedup_paths(write_denied);
    request.unix_socket_connect = dedup_paths(unix_socket_connect);
    request.unix_socket_dirs = dedup_paths(unix_socket_dirs);
    request.extra_env = env.into_iter().collect();
    let mut notices: Vec<String> = notices.into_iter().map(|notice| notice.text).collect();
    notices.extend(turn_secrets.notices.iter().cloned());
    let mut secrets_text = None;
    match gateway_endpoint {
        Some(endpoint) if turn_secrets.gateway_leases.is_some() => {
            // Placeholders are not secrets: the gateway resolves them only for allowed hosts.
            for (name, placeholder) in &turn_secrets.env {
                request.extra_env.insert(name.clone(), placeholder.clone());
            }
            request.extra_env.insert(
                crate::bot_secrets::ENV_SECRET_GATEWAY.to_owned(),
                format!(
                    "http://127.0.0.1:{}/{}/https",
                    endpoint.port, endpoint.token
                ),
            );
            secrets_text = crate::bot_secrets::preamble(&turn_secrets);
        }
        _ if !turn_secrets.usable.is_empty() => notices.push(
            "The Bot's secrets are not available in this session: no session gateway runs."
                .to_owned(),
        ),
        _ => {}
    }
    request.local_network_only = network == NetworkMode::Proxy;
    request.loopback_ports = loopback_ports;
    // The plan's environment is complete: nothing is inherited from the app's own environment.
    request.clear_env = true;
    request.env_remove.clear();

    let mut sandbox_text = preamble;
    if let Some(text) = secrets_text {
        if !sandbox_text.is_empty() {
            sandbox_text.push_str("\n\n");
        }
        sandbox_text.push_str(&text);
    }
    if shared.mcp_server().is_some() {
        if !sandbox_text.is_empty() {
            sandbox_text.push_str("\n\n");
        }
        sandbox_text.push_str(
            "More access: you run in a sandbox. If a folder outside your workspace gives \
             \"Operation not permitted\", or a host is refused, call the tool `access.request` \
             and say why. The user decides. After a folder is granted, you are restarted with \
             the same conversation and the new access.",
        );
    }
    if !sandbox_text.is_empty() {
        if !request.system_preamble.is_empty() {
            request.system_preamble.push_str("\n\n");
        }
        request.system_preamble.push_str("## Sandbox\n");
        request.system_preamble.push_str(&sandbox_text);
    }
    Ok(SecuredTurn { guards, notices })
}

/// Reads the value of one secret reference for a broker.
fn resolve_secret(
    shared: &RuntimeShared,
    name: &str,
    label: &str,
    cache: &mut HashMap<String, Zeroizing<String>>,
) -> Result<Zeroizing<String>, String> {
    if let Some(value) = cache.get(name) {
        return Ok(value.clone());
    }
    let value = if name == USER_GH_LOGIN_SECRET {
        let gh = find_executable("gh", &shared.config.search_path)
            .ok_or_else(|| "the `gh` CLI was not found".to_owned())?;
        bs_vault::read_user_gh_token(&gh).map_err(|e| e.to_string())?
    } else if name.starts_with("github.token.") {
        shared
            .github_tokens
            .as_ref()
            .ok_or_else(|| "the secret store is not available on this node".to_owned())?
            .token(name)
            .map_err(|e| e.to_string())?
    } else if name.starts_with(crate::security_host::EXTENSION_SECRET_NAME_PREFIX) {
        // A secret the user stored for package extensions. Only this prefix is open to them.
        shared
            .secret_store
            .as_ref()
            .ok_or_else(|| "the secret store is not available on this node".to_owned())?
            .get_secret(name)
            .map_err(|e| e.to_string())?
    } else {
        return Err(format!("no broker may read the secret `{label}`"));
    };
    cache.insert(name.to_owned(), value.clone());
    Ok(value)
}

fn gateway_route(
    shared: &RuntimeShared,
    route: &HttpRoute,
    cache: &mut HashMap<String, Zeroizing<String>>,
) -> Result<GatewayRoute, String> {
    let authorization = match &route.credential {
        None => None,
        Some(credential) => {
            let secret = resolve_secret(
                shared,
                &credential.secret.name,
                &credential.secret.label,
                cache,
            )
            .map_err(|e| {
                format!(
                    "Could not read the credential for {} ({}): {e}",
                    route.host, credential.secret.label
                )
            })?;
            Some(match &credential.scheme {
                AuthScheme::Bearer => bearer_authorization(&secret),
                AuthScheme::Token => token_authorization(&secret),
                AuthScheme::BasicPassword { username } => basic_authorization(username, &secret),
            })
        }
    };
    Ok(GatewayRoute {
        host: route.host.clone(),
        methods: route.methods.clone(),
        path_prefixes: route.path_prefixes.clone(),
        authorization,
        upstream_base: shared
            .gateway_upstream_override
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .as_ref()
            .map(|base| base.replace("{host}", &route.host)),
    })
}

/// Starts the broker primitives of a session plan.
fn start_brokers(
    shared: &Arc<RuntimeShared>,
    runtime: &tokio::runtime::Handle,
    plan: &SessionPlan,
    tcp_listener: std::net::TcpListener,
    subject: &AccessSubject,
    ask_before_new_ssh_host: bool,
    secret_leases: Option<GatewaySecretLeases>,
) -> Result<Vec<TurnGuard>, String> {
    let mut guards: Vec<TurnGuard> = Vec::new();
    let mut tcp_listener = Some(tcp_listener);
    let mut secrets: HashMap<String, Zeroizing<String>> = HashMap::new();
    for broker in &plan.brokers {
        match broker {
            BrokerSpec::SshAgent { socket, keys } => {
                guards.push(crate::ssh_broker::start(
                    shared,
                    runtime,
                    socket,
                    keys,
                    subject,
                    ask_before_new_ssh_host,
                )?);
            }
            BrokerSpec::HttpGateway {
                endpoint,
                routes,
                egress_allow,
            } => {
                let listener = tcp_listener
                    .take()
                    .ok_or_else(|| "a session has one gateway only".to_owned())?;
                let routes = routes
                    .iter()
                    .map(|route| gateway_route(shared, route, &mut secrets))
                    .collect::<Result<Vec<_>, _>>()?;
                if let Some(dir) = endpoint.socket.parent() {
                    create_private_dir(dir)?;
                }
                let egress = egress_allow.as_ref().map(|allow| {
                    Arc::new(SessionEgress {
                        db: shared.db.clone(),
                        policy_paths: SandboxPolicyPaths::from_config(&shared.config),
                        subject: subject.clone(),
                        allow: allow.clone(),
                        refused: Mutex::new(HashMap::new()),
                    }) as Arc<dyn EgressAuthorizer>
                });
                let gateway = SessionGateway::start(
                    runtime,
                    SessionGatewayConfig {
                        unix_socket: endpoint.socket.clone(),
                        tcp_listener: Some(listener),
                        token: endpoint.token.clone(),
                        routes,
                        egress,
                        secret_leases: secret_leases.clone(),
                    },
                )
                .map_err(|e| format!("Could not start the session gateway: {e}"))?;
                guards.push(Box::new(gateway));
            }
            BrokerSpec::SocketFilter {
                socket,
                upstream,
                policy,
            } => {
                if let Some(dir) = socket.parent() {
                    create_private_dir(dir)?;
                }
                let bs_security::SocketFilterPolicy::Docker {
                    session_label,
                    writable_mounts,
                    readable_mounts,
                    denied_paths,
                    write_denied_paths,
                } = policy;
                let filter = bs_vault::SocketFilter::start(
                    runtime,
                    socket,
                    upstream,
                    bs_vault::DockerFilterPolicy {
                        session_label: session_label.clone(),
                        writable_mounts: writable_mounts.clone(),
                        readable_mounts: readable_mounts.clone(),
                        denied_paths: denied_paths.clone(),
                        write_denied_paths: write_denied_paths.clone(),
                    },
                )
                .map_err(|e| format!("Could not start the Docker filter: {e}"))?;
                guards.push(Box::new(filter));
            }
        }
    }
    Ok(guards)
}

pub(crate) fn create_private_dir(dir: &std::path::Path) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::create_dir_all(dir)
        .and_then(|()| std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700)))
        .map_err(|e| format!("Could not create `{}`: {e}", dir.display()))
}

/// The egress rule of one session in proxy mode: allowed hosts pass, a new host waits for the
/// user's answer, and a refused host stays refused for a while without a new prompt.
struct SessionEgress {
    db: StorageDb,
    policy_paths: SandboxPolicyPaths,
    subject: AccessSubject,
    allow: Vec<NetRule>,
    refused: Mutex<HashMap<String, Instant>>,
}

impl EgressAuthorizer for SessionEgress {
    fn authorize<'a>(&'a self, host: &'a str, port: u16) -> EgressFuture<'a> {
        Box::pin(async move {
            let host = host.trim().trim_end_matches('.').to_ascii_lowercase();
            if self
                .allow
                .iter()
                .any(|rule| host_matches(&rule.host, &host) && rule.port.is_none_or(|p| p == port))
            {
                return true;
            }
            {
                let mut refused = self.refused.lock().unwrap_or_else(|p| p.into_inner());
                refused.retain(|_, at| at.elapsed() < EGRESS_DENIAL_MEMORY);
                if refused.contains_key(&host) {
                    return false;
                }
            }
            // The grant covers every port of the host: one question per host is enough.
            let outcome = request_access(
                &self.db,
                None,
                &self.policy_paths,
                &self.subject,
                AccessRequest::NetworkHost {
                    host: host.clone(),
                    port: None,
                },
                "",
                SOURCE_EGRESS_PROXY,
                EGRESS_APPROVAL_WAIT,
            )
            .await;
            match outcome {
                AccessOutcome::Granted { .. } => true,
                AccessOutcome::Denied { reason } => {
                    tracing::info!(session_id = %self.subject.session_id, %host, %reason, "egress refused");
                    self.refused
                        .lock()
                        .unwrap_or_else(|p| p.into_inner())
                        .insert(host, Instant::now());
                    false
                }
                // Still waiting: refuse this connection. The request stays open, so a later
                // connection passes once the user allowed the host.
                AccessOutcome::Pending { .. } => false,
            }
        })
    }
}
