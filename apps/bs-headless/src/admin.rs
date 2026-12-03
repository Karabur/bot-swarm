//! Local `0600` Unix-socket & generic-stream admin IPC (`status`, `pair`, `unseal`, `pause`/`resume`) (`T8.2`).

use crate::daemon::{HeadlessNodeRuntime, NodeStatusReport};
use crate::sandbox_cmd::HEADLESS_CLI_ACTOR;
use anyhow::{Context, Result};
use bs_federation::{PairedPeerRecord, PeerRole};
use bs_proto::NodeId;
use bs_runtime::integrations::{self, IntegrationsView};
use bs_runtime::secret_admin::{self, BotSecretInput, BotSecretView};
use bs_runtime::{ProviderError, ProviderId, ProviderStatus, SignInMethod};
use bs_storage::AppPaths;
use bs_vault::VaultLockState;
use serde::{Deserialize, Serialize};
use std::fs;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};
#[cfg(unix)]
use tokio::net::{UnixListener, UnixStream};
use zeroize::Zeroize;

/// A credential carried over the `0600` admin socket. Its `Debug` output is redacted.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct AdminSecret(pub String);

impl AdminSecret {
    /// Moves the value out into a [`zeroize::Zeroizing`] wrapper.
    pub fn into_zeroizing(mut self) -> zeroize::Zeroizing<String> {
        zeroize::Zeroizing::new(std::mem::take(&mut self.0))
    }
}

/// Wipes the value when the request is dropped.
impl Drop for AdminSecret {
    fn drop(&mut self) {
        self.0.zeroize();
    }
}

impl std::fmt::Debug for AdminSecret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("<redacted>")
    }
}

/// Request sent over `~/.bot-swarm/run/admin.sock` to the running `bot-swarm-daemon`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case")]
pub enum AdminRequest {
    Status,
    Pair {
        /// Advertised host; `None` lets the daemon pick a reachable address.
        #[serde(default)]
        host: Option<String>,
        /// Advertised port; `None` uses the federation listener's port.
        #[serde(default)]
        port: Option<u16>,
        /// Role the node grants the device that redeems the ticket.
        role: PeerRole,
    },
    Unseal {
        passphrase: AdminSecret,
    },
    /// Lists the paired peers.
    ListPeers,
    /// Removes a paired peer and closes its live connections.
    Unpair {
        peer_id: String,
    },
    Pause,
    Resume,
    /// Sign-in status of every provider.
    ProviderStatus,
    /// Removes a provider's credential.
    ProviderLogout {
        provider: String,
    },
    /// Stores a credential captured by `bot-swarm-daemon provider login` in the vault.
    ProviderImport {
        provider: String,
        method: String,
        secret_name: String,
        value: AdminSecret,
        #[serde(default)]
        account: Option<String>,
    },
    /// Records a sign-in whose credential the CLI wrote to the app-owned provider directory.
    ProviderRecordSignIn {
        provider: String,
        method: String,
        #[serde(default)]
        account: Option<String>,
    },
    /// Lists the Bot secrets (names and hosts, never values).
    BotSecretList,
    /// Creates or changes a Bot secret. `value: None` keeps the stored value.
    BotSecretSet {
        name: String,
        hosts: Vec<String>,
        #[serde(default)]
        note: String,
        #[serde(default)]
        value: Option<AdminSecret>,
    },
    /// Deletes a Bot secret.
    BotSecretDelete {
        name: String,
    },
    /// Integration settings, stored-secret flags and status.
    IntegrationView,
    /// Changes the webhook listener. `None` keeps a value.
    IntegrationSetWebhooks {
        #[serde(default)]
        enabled: Option<bool>,
        #[serde(default)]
        bind: Option<String>,
        #[serde(default)]
        port: Option<u16>,
    },
    /// Adds a webhook hook with its signing secret.
    IntegrationHookAdd {
        connector: String,
        hook_id: String,
        secret: AdminSecret,
    },
    /// Removes a webhook hook and its secret.
    IntegrationHookRemove {
        connector: String,
        hook_id: String,
    },
    /// Turns Slack Socket Mode on or off.
    IntegrationSetSlack {
        enabled: bool,
    },
    /// Stores the Slack app-level token, or deletes it with `None`.
    IntegrationSlackToken {
        #[serde(default)]
        token: Option<AdminSecret>,
    },
    /// Workflow steps that wait for the user's approval.
    WorkflowApprovals,
    /// Answers a paused workflow step.
    WorkflowApprovalResolve {
        session_id: String,
        step_id: String,
        approved: bool,
    },
    /// Fetches a package from a Git repository and queues it for approval.
    PackageImportGit {
        url: String,
        git_ref: String,
    },
    /// Status of the logic plugins.
    LogicPlugins,
}

/// Response returned by [`handle_admin_stream`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum AdminResponse {
    Status(NodeStatusReport),
    Pair {
        uri: String,
        banner: String,
        expires_at_ms: i64,
        /// `host:port` the ticket tells devices to connect to.
        #[serde(default)]
        endpoint: String,
    },
    Peers {
        peers: Vec<PairedPeerRecord>,
    },
    Unpaired {
        peer_id: String,
        removed: bool,
    },
    Unseal {
        ok: bool,
        lock_state: VaultLockState,
        #[serde(default)]
        error: Option<String>,
    },
    Paused {
        paused: bool,
    },
    Providers {
        providers: Vec<ProviderStatus>,
    },
    ProviderOk,
    BotSecrets {
        secrets: Vec<BotSecretView>,
    },
    BotSecretDeleted {
        existed: bool,
    },
    Integrations {
        view: IntegrationsView,
    },
    WorkflowApprovals {
        items: Vec<bs_runtime::WorkflowApprovalItem>,
    },
    WorkflowApprovalResolved,
    /// A package import waits for approval from a paired device.
    PackageImportQueued {
        req_id: String,
        package_id: String,
        permission_delta: bs_plugins::PermissionDelta,
    },
    /// The package failed validation; nothing was queued.
    PackageImportRejected {
        errors: Vec<String>,
    },
    LogicPlugins {
        plugins: Vec<bs_runtime::LogicPluginInfo>,
        /// Package directories that did not load and were skipped.
        #[serde(default)]
        package_errors: Vec<bs_plugins::PackageScanError>,
    },
    Error {
        message: String,
    },
}

/// Returns the default admin Unix socket path (`<home>/run/admin.sock`).
pub fn admin_socket_path(paths: &AppPaths) -> PathBuf {
    paths.home_dir().join("run").join("admin.sock")
}

/// Binds a `0600`-protected Unix domain socket listener at `socket_path`.
#[cfg(unix)]
pub fn bind_admin_uds_listener(socket_path: &Path) -> Result<UnixListener> {
    if let Some(parent) = socket_path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent).with_context(|| {
                format!("failed to create admin socket dir {}", parent.display())
            })?;
            let _ = fs::set_permissions(parent, fs::Permissions::from_mode(0o700));
        }
    }
    if socket_path.exists() {
        // Only a stale socket may be replaced; a live one belongs to another daemon.
        if std::os::unix::net::UnixStream::connect(socket_path).is_ok() {
            anyhow::bail!(
                "another daemon is serving the admin socket {}",
                socket_path.display()
            );
        }
        let _ = fs::remove_file(socket_path);
    }

    let listener = UnixListener::bind(socket_path)
        .with_context(|| format!("failed to bind admin socket {}", socket_path.display()))?;
    fs::set_permissions(socket_path, fs::Permissions::from_mode(0o600)).with_context(|| {
        format!(
            "failed to set 0600 permissions on {}",
            socket_path.display()
        )
    })?;
    Ok(listener)
}

/// Processes a single newline-delimited [`AdminRequest`] over any `AsyncRead + AsyncWrite + Unpin` stream.
pub async fn handle_admin_stream<S>(stream: S, runtime: &HeadlessNodeRuntime) -> Result<()>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let (read_half, mut write_half) = tokio::io::split(stream);
    let mut reader = BufReader::new(read_half);
    let mut line = String::new();
    let n = reader.read_line(&mut line).await?;
    if n == 0 {
        return Ok(());
    }

    let resp = match serde_json::from_str::<AdminRequest>(line.trim()) {
        Ok(req) => dispatch_admin_request(req, runtime).await,
        Err(err) => AdminResponse::Error {
            message: format!("invalid admin request JSON: {err}"),
        },
    };

    let mut out = serde_json::to_vec(&resp)?;
    out.push(b'\n');
    write_half.write_all(&out).await?;
    write_half.flush().await?;
    Ok(())
}

/// Dispatches an [`AdminRequest`] against `runtime`.
pub async fn dispatch_admin_request(
    req: AdminRequest,
    runtime: &HeadlessNodeRuntime,
) -> AdminResponse {
    match req {
        AdminRequest::Status => match runtime.status_report().await {
            Ok(report) => AdminResponse::Status(report),
            Err(err) => AdminResponse::Error {
                message: err.to_string(),
            },
        },
        AdminRequest::Pair { host, port, role } => {
            let (host, port) = match runtime.resolve_pairing_endpoint(host, port) {
                Ok(endpoint) => endpoint,
                Err(err) => {
                    return AdminResponse::Error {
                        message: format!("{err:#}"),
                    }
                }
            };
            let ticket = runtime.issue_pairing_ticket(&host, port, role);
            let endpoint = if host.contains(':') {
                format!("[{host}]:{port}")
            } else {
                format!("{host}:{port}")
            };
            AdminResponse::Pair {
                uri: ticket.to_uri(),
                banner: ticket.render_pairing_banner(),
                expires_at_ms: ticket.expires_at_ms,
                endpoint,
            }
        }
        AdminRequest::Unseal { passphrase } => {
            let res = runtime.vault().unseal(&passphrase.0);
            let lock_state = runtime
                .vault()
                .lock_state()
                .unwrap_or(VaultLockState::Locked);
            match res {
                Ok(()) => AdminResponse::Unseal {
                    ok: true,
                    lock_state,
                    error: None,
                },
                Err(err) => AdminResponse::Unseal {
                    ok: false,
                    lock_state,
                    error: Some(err.to_string()),
                },
            }
        }
        AdminRequest::ListPeers => match runtime.list_paired_peers().await {
            Ok(peers) => AdminResponse::Peers { peers },
            Err(err) => AdminResponse::Error {
                message: format!("{err:#}"),
            },
        },
        AdminRequest::Unpair { peer_id } => {
            let id = match NodeId::from_str(&peer_id) {
                Ok(id) => id,
                Err(err) => {
                    return AdminResponse::Error {
                        message: format!("invalid peer id `{peer_id}`: {err}"),
                    }
                }
            };
            match runtime.unpair_peer(&id).await {
                Ok(removed) => AdminResponse::Unpaired { peer_id, removed },
                Err(err) => AdminResponse::Error {
                    message: format!("{err:#}"),
                },
            }
        }
        AdminRequest::Pause => {
            runtime.set_paused(true);
            AdminResponse::Paused { paused: true }
        }
        AdminRequest::Resume => {
            runtime.set_paused(false);
            AdminResponse::Paused { paused: false }
        }
        AdminRequest::ProviderStatus => AdminResponse::Providers {
            providers: runtime.providers().status_all().await,
        },
        AdminRequest::ProviderLogout { provider } => {
            provider_result(async {
                let provider = parse_provider(&provider)?;
                runtime.providers().sign_out(provider).await
            })
            .await
        }
        AdminRequest::ProviderImport {
            provider,
            method,
            secret_name,
            value,
            account,
        } => {
            provider_result(async {
                let provider = parse_provider(&provider)?;
                let method = parse_method(&method)?;
                runtime
                    .providers()
                    .import_secret(
                        provider,
                        method,
                        &secret_name,
                        value.into_zeroizing(),
                        account,
                    )
                    .await
            })
            .await
        }
        AdminRequest::ProviderRecordSignIn {
            provider,
            method,
            account,
        } => {
            provider_result(async {
                let provider = parse_provider(&provider)?;
                let method = parse_method(&method)?;
                runtime
                    .providers()
                    .record_app_dir_sign_in(provider, method, account)
                    .await
            })
            .await
        }
        AdminRequest::BotSecretList => {
            let store = std::sync::Arc::clone(runtime.providers().store());
            match secret_admin::list_bot_secrets(runtime.db(), store).await {
                Ok(secrets) => AdminResponse::BotSecrets { secrets },
                Err(message) => AdminResponse::Error { message },
            }
        }
        AdminRequest::BotSecretSet {
            name,
            hosts,
            note,
            value,
        } => {
            let store = std::sync::Arc::clone(runtime.providers().store());
            let input = BotSecretInput {
                name,
                allowed_domains: hosts,
                require_per_use_approval: false,
                note,
                value: value.map(|v| v.into_zeroizing()),
            };
            match secret_admin::set_bot_secret(runtime.db(), store, input, HEADLESS_CLI_ACTOR).await
            {
                Ok(secret) => AdminResponse::BotSecrets {
                    secrets: vec![secret],
                },
                Err(message) => AdminResponse::Error { message },
            }
        }
        AdminRequest::BotSecretDelete { name } => {
            let store = std::sync::Arc::clone(runtime.providers().store());
            match secret_admin::delete_bot_secret(runtime.db(), store, &name, HEADLESS_CLI_ACTOR)
                .await
            {
                Ok(existed) => AdminResponse::BotSecretDeleted { existed },
                Err(message) => AdminResponse::Error { message },
            }
        }
        AdminRequest::IntegrationView => AdminResponse::Integrations {
            view: runtime.integrations().view().await,
        },
        AdminRequest::IntegrationSetWebhooks {
            enabled,
            bind,
            port,
        } => {
            let mut settings = integrations::load_integration_settings(runtime.db()).await;
            if let Some(enabled) = enabled {
                settings.webhooks.enabled = enabled;
            }
            if let Some(bind) = bind {
                settings.webhooks.bind = bind;
            }
            if let Some(port) = port {
                settings.webhooks.port = port;
            }
            integration_result(
                runtime,
                integrations::save_integration_settings(runtime.db(), HEADLESS_CLI_ACTOR, settings)
                    .await
                    .map(|_| ()),
            )
            .await
        }
        AdminRequest::IntegrationHookAdd {
            connector,
            hook_id,
            secret,
        } => {
            let store = std::sync::Arc::clone(runtime.providers().store());
            let result = integrations::add_webhook_hook(
                runtime.db(),
                store,
                HEADLESS_CLI_ACTOR,
                &connector,
                &hook_id,
                secret.into_zeroizing(),
            )
            .await
            .map(|_| ());
            integration_result(runtime, result).await
        }
        AdminRequest::IntegrationHookRemove { connector, hook_id } => {
            let store = std::sync::Arc::clone(runtime.providers().store());
            let result = integrations::remove_webhook_hook(
                runtime.db(),
                store,
                HEADLESS_CLI_ACTOR,
                &connector,
                &hook_id,
            )
            .await
            .map(|_| ());
            integration_result(runtime, result).await
        }
        AdminRequest::IntegrationSetSlack { enabled } => {
            let mut settings = integrations::load_integration_settings(runtime.db()).await;
            settings.slack.enabled = enabled;
            let result =
                integrations::save_integration_settings(runtime.db(), HEADLESS_CLI_ACTOR, settings)
                    .await
                    .map(|_| ());
            integration_result(runtime, result).await
        }
        AdminRequest::PackageImportGit { url, git_ref } => {
            match runtime
                .approval_gate()
                .submit_git_import(&url, &git_ref, HEADLESS_CLI_ACTOR)
                .await
            {
                Ok(bs_core::ChangeSubmissionOutcome::ValidationFailed { errors }) => {
                    AdminResponse::PackageImportRejected { errors }
                }
                Ok(bs_core::ChangeSubmissionOutcome::QueuedForApproval {
                    req_id,
                    permission_delta,
                    ..
                }) => {
                    let package_id = runtime
                        .db()
                        .packages()
                        .get_change_request(&req_id)
                        .await
                        .ok()
                        .flatten()
                        .map(|r| r.target_package_id)
                        .unwrap_or_default();
                    AdminResponse::PackageImportQueued {
                        req_id: req_id.to_string(),
                        package_id,
                        permission_delta,
                    }
                }
                Err(err) => AdminResponse::Error {
                    message: err.to_string(),
                },
            }
        }
        AdminRequest::LogicPlugins => AdminResponse::LogicPlugins {
            plugins: runtime.logic_plugins().status(),
            package_errors: runtime.logic_plugins().package_errors(),
        },
        AdminRequest::WorkflowApprovals => {
            match bs_runtime::list_waiting_approvals(runtime.db()).await {
                Ok(items) => AdminResponse::WorkflowApprovals { items },
                Err(err) => AdminResponse::Error {
                    message: err.to_string(),
                },
            }
        }
        AdminRequest::WorkflowApprovalResolve {
            session_id,
            step_id,
            approved,
        } => match session_id.parse::<bs_proto::SessionId>() {
            Err(_) => AdminResponse::Error {
                message: format!("`{session_id}` is not a session id"),
            },
            Ok(session) => match bs_runtime::resolve_workflow_approval(
                runtime.session_scheduler(),
                runtime.db(),
                &session,
                &step_id,
                approved,
            )
            .await
            {
                Ok(run_id) => {
                    let _ = runtime
                        .db()
                        .audit()
                        .insert_audit_log(&bs_storage::NewAuditLog {
                            timestamp_ms: chrono::Utc::now().timestamp_millis(),
                            actor: HEADLESS_CLI_ACTOR.to_owned(),
                            action_kind: "workflow.approval".to_owned(),
                            target: format!("{run_id}/{step_id}"),
                            decision: if approved { "allow" } else { "deny" }.to_owned(),
                            details: serde_json::json!({ "session_id": session_id }),
                        })
                        .await;
                    AdminResponse::WorkflowApprovalResolved
                }
                Err(err) => AdminResponse::Error {
                    message: err.to_string(),
                },
            },
        },
        AdminRequest::IntegrationSlackToken { token } => {
            let store = std::sync::Arc::clone(runtime.providers().store());
            match integrations::set_slack_app_token(
                runtime.db(),
                store,
                HEADLESS_CLI_ACTOR,
                token.map(|t| t.into_zeroizing()),
            )
            .await
            {
                Ok(()) => {
                    runtime.integrations().reconnect_slack().await;
                    AdminResponse::Integrations {
                        view: runtime.integrations().view().await,
                    }
                }
                Err(message) => AdminResponse::Error { message },
            }
        }
    }
}

/// Applies the stored integration settings after a change and returns the new view.
async fn integration_result(
    runtime: &HeadlessNodeRuntime,
    result: std::result::Result<(), String>,
) -> AdminResponse {
    match result {
        Ok(()) => {
            runtime.integrations().apply().await;
            AdminResponse::Integrations {
                view: runtime.integrations().view().await,
            }
        }
        Err(message) => AdminResponse::Error { message },
    }
}

fn parse_provider(raw: &str) -> std::result::Result<ProviderId, ProviderError> {
    ProviderId::parse(raw).ok_or_else(|| ProviderError::UnknownProvider(raw.to_owned()))
}

fn parse_method(raw: &str) -> std::result::Result<SignInMethod, ProviderError> {
    SignInMethod::parse(raw).ok_or_else(|| ProviderError::UnknownMethod(raw.to_owned()))
}

async fn provider_result<F>(fut: F) -> AdminResponse
where
    F: std::future::Future<Output = std::result::Result<(), ProviderError>>,
{
    match fut.await {
        Ok(()) => AdminResponse::ProviderOk,
        Err(err) => AdminResponse::Error {
            message: err.to_string(),
        },
    }
}

/// Sends an [`AdminRequest`] over any `AsyncRead + AsyncWrite + Unpin` stream and reads [`AdminResponse`].
pub async fn send_admin_request<S>(stream: S, req: &AdminRequest) -> Result<AdminResponse>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let (read_half, mut write_half) = tokio::io::split(stream);
    let mut payload = serde_json::to_vec(req)?;
    payload.push(b'\n');
    write_half.write_all(&payload).await?;
    write_half.flush().await?;

    let mut reader = BufReader::new(read_half);
    let mut line = String::new();
    let n = reader.read_line(&mut line).await?;
    anyhow::ensure!(n > 0, "admin socket closed before sending response");
    Ok(serde_json::from_str(line.trim())?)
}

/// Connects to the local `admin.sock` and executes `req`.
#[cfg(unix)]
pub async fn query_admin_uds(socket_path: &Path, req: &AdminRequest) -> Result<AdminResponse> {
    let stream = UnixStream::connect(socket_path)
        .await
        .with_context(|| format!("failed to connect to {}", socket_path.display()))?;
    send_admin_request(stream, req).await
}
