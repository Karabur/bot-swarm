//! Integration triggers from outside the node (`T4.3`): signed webhooks and Slack Socket Mode.
//!
//! - **Webhooks.** A small HTTP listener (`127.0.0.1:8787` by default, off until the user turns
//!   it on) serves `POST /webhooks/<connector>/<hook_id>` for the hooks the user registered. Each
//!   request must carry a valid HMAC signature made with the hook's secret (GitHub, Slack,
//!   Linear), or it is refused with 401 before any Bot sees it.
//! - **Slack Socket Mode.** An outbound WebSocket to Slack, so no inbound port is needed. The
//!   app-level token (`xapp-…`) is leased for `slack.com` only and goes through the vault HTTP
//!   client; no Bot ever sees it.
//!
//! Events go to the [`IntegrationDispatcher`] of the trigger host, which starts `automation`
//! sessions for the trusted Bots whose `[[triggers]]` match.
//!
//! Settings live in `state.db` (key [`INTEGRATIONS_SETTINGS_KEY`]); secrets live in the secret
//! store under `integration.*`, a prefix that Bot secrets (`bot.*`) cannot name.

use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bs_core::{
    webhook_router, Clock, IntegrationDispatcher, SlackSocketClient, SystemClock,
    WebhookHookConfig, WebhookState, SLACK_API_BASE,
};
use bs_proto::SessionId;
use bs_storage::{NewAuditLog, StorageDb};
use bs_vault::{SecretLeaseManager, SecretSinkPolicy, SecretStore, VaultHttpClient};
use serde::{Deserialize, Serialize};
use tokio::task::JoinHandle;
use tracing::{info, warn};
use zeroize::Zeroizing;

/// `sandbox_settings` key of [`IntegrationSettings`].
pub const INTEGRATIONS_SETTINGS_KEY: &str = "integrations";
/// Vault name of the Slack app-level token.
pub const SLACK_APP_TOKEN_SECRET: &str = "integration.slack.app_token";
/// Default webhook port.
pub const DEFAULT_WEBHOOK_PORT: u16 = 8787;
/// Connectors whose webhook signatures the router can check.
pub const WEBHOOK_CONNECTORS: [&str; 3] = ["github", "slack", "linear"];
/// Audit action for a change of the integration settings or secrets.
pub const AUDIT_INTEGRATIONS: &str = "integrations.settings";

const SLACK_BACKOFF_START: Duration = Duration::from_secs(5);
const SLACK_BACKOFF_MAX: Duration = Duration::from_secs(300);
/// A connection that lasted this long resets the backoff.
const SLACK_STABLE_AFTER: Duration = Duration::from_secs(60);
const SLACK_LEASE_TTL: Duration = Duration::from_secs(60);

fn default_bind() -> String {
    "127.0.0.1".to_owned()
}

fn default_port() -> u16 {
    DEFAULT_WEBHOOK_PORT
}

/// One registered webhook endpoint.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WebhookHook {
    /// `github`, `slack` or `linear`.
    pub connector: String,
    /// The last part of the URL; letters, digits, `-` and `_`.
    pub hook_id: String,
}

impl WebhookHook {
    /// Vault name of this hook's signing secret.
    pub fn secret_name(&self) -> String {
        webhook_secret_name(&self.connector, &self.hook_id)
    }

    /// The path this hook is served at.
    pub fn path(&self) -> String {
        format!("/webhooks/{}/{}", self.connector, self.hook_id)
    }
}

/// Vault name of the signing secret of hook `connector/hook_id`.
pub fn webhook_secret_name(connector: &str, hook_id: &str) -> String {
    format!("integration.webhook.{connector}.{hook_id}")
}

/// The webhook listener.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WebhookSettings {
    #[serde(default)]
    pub enabled: bool,
    /// IP address to listen on. `127.0.0.1` keeps it on this computer; expose it on purpose
    /// (for example with `tailscale funnel`).
    #[serde(default = "default_bind")]
    pub bind: String,
    #[serde(default = "default_port")]
    pub port: u16,
    #[serde(default)]
    pub hooks: Vec<WebhookHook>,
}

impl Default for WebhookSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            bind: default_bind(),
            port: default_port(),
            hooks: Vec::new(),
        }
    }
}

/// Slack Socket Mode.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SlackSettings {
    #[serde(default)]
    pub enabled: bool,
}

/// All integration settings.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct IntegrationSettings {
    #[serde(default)]
    pub webhooks: WebhookSettings,
    #[serde(default)]
    pub slack: SlackSettings,
}

impl IntegrationSettings {
    /// Checks and normalizes the settings. Returns the user-facing reason on failure.
    pub fn normalize(&mut self) -> Result<(), String> {
        let bind = self.webhooks.bind.trim();
        let bind = if bind.is_empty() { "127.0.0.1" } else { bind };
        bind.parse::<IpAddr>()
            .map_err(|_| format!("`{bind}` is not an IP address (example: 127.0.0.1)"))?;
        self.webhooks.bind = bind.to_owned();
        if self.webhooks.port == 0 {
            return Err("The webhook port must be between 1 and 65535.".to_owned());
        }
        let mut seen = std::collections::BTreeSet::new();
        for hook in &mut self.webhooks.hooks {
            hook.connector = hook.connector.trim().to_ascii_lowercase();
            hook.hook_id = hook.hook_id.trim().to_owned();
            validate_hook(&hook.connector, &hook.hook_id)?;
            if !seen.insert((hook.connector.clone(), hook.hook_id.clone())) {
                return Err(format!("The hook {} is listed twice.", hook.path()));
            }
        }
        Ok(())
    }
}

/// Checks a webhook connector and hook id.
pub fn validate_hook(connector: &str, hook_id: &str) -> Result<(), String> {
    if !WEBHOOK_CONNECTORS.contains(&connector) {
        return Err(format!(
            "Unknown webhook connector `{connector}` (expected one of: {}).",
            WEBHOOK_CONNECTORS.join(", ")
        ));
    }
    let ok = !hook_id.is_empty()
        && hook_id.len() <= 64
        && hook_id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
    if ok {
        Ok(())
    } else {
        Err(format!(
            "Hook id `{hook_id}`: use 1 to 64 letters, digits, `-` or `_`."
        ))
    }
}

/// Reads the integration settings (defaults when none are stored or they cannot be read).
pub async fn load_integration_settings(db: &StorageDb) -> IntegrationSettings {
    match db.sandbox_policy().setting(INTEGRATIONS_SETTINGS_KEY).await {
        Ok(Some(raw)) => serde_json::from_str(&raw).unwrap_or_else(|err| {
            warn!(error = %err, "the stored integration settings are not valid; using defaults");
            IntegrationSettings::default()
        }),
        Ok(None) => IntegrationSettings::default(),
        Err(err) => {
            warn!(error = %err, "could not read the integration settings; using defaults");
            IntegrationSettings::default()
        }
    }
}

async fn audit(db: &StorageDb, actor: &str, target: &str, details: serde_json::Value) {
    let entry = NewAuditLog {
        timestamp_ms: chrono::Utc::now().timestamp_millis(),
        actor: actor.to_owned(),
        action_kind: AUDIT_INTEGRATIONS.to_owned(),
        target: target.to_owned(),
        decision: "applied".to_owned(),
        details,
    };
    if let Err(err) = db.audit().insert_audit_log(&entry).await {
        warn!(error = %err, "could not write the integrations audit row");
    }
}

/// Checks and stores the settings, and writes an audit row. Returns the stored settings.
pub async fn save_integration_settings(
    db: &StorageDb,
    actor: &str,
    mut settings: IntegrationSettings,
) -> Result<IntegrationSettings, String> {
    settings.normalize()?;
    let json = serde_json::to_string(&settings).map_err(|e| e.to_string())?;
    db.sandbox_policy()
        .set_setting(INTEGRATIONS_SETTINGS_KEY, &json)
        .await
        .map_err(|e| e.to_string())?;
    audit(
        db,
        actor,
        INTEGRATIONS_SETTINGS_KEY,
        serde_json::to_value(&settings).unwrap_or_default(),
    )
    .await;
    Ok(settings)
}

async fn blocking<T: Send + 'static>(
    f: impl FnOnce() -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|e| format!("the secret store task failed: {e}"))?
}

/// Adds (or replaces the secret of) a webhook hook. The secret goes to the secret store.
pub async fn add_webhook_hook(
    db: &StorageDb,
    store: Arc<dyn SecretStore>,
    actor: &str,
    connector: &str,
    hook_id: &str,
    secret: Zeroizing<String>,
) -> Result<IntegrationSettings, String> {
    let hook = WebhookHook {
        connector: connector.trim().to_ascii_lowercase(),
        hook_id: hook_id.trim().to_owned(),
    };
    validate_hook(&hook.connector, &hook.hook_id)?;
    if secret.trim().is_empty() {
        return Err("The signing secret is empty.".to_owned());
    }
    let name = hook.secret_name();
    blocking(move || store.put_secret(&name, secret).map_err(|e| e.to_string())).await?;
    let mut settings = load_integration_settings(db).await;
    if !settings.webhooks.hooks.contains(&hook) {
        settings.webhooks.hooks.push(hook);
    }
    save_integration_settings(db, actor, settings).await
}

/// Removes a webhook hook and its secret.
pub async fn remove_webhook_hook(
    db: &StorageDb,
    store: Arc<dyn SecretStore>,
    actor: &str,
    connector: &str,
    hook_id: &str,
) -> Result<IntegrationSettings, String> {
    let name = webhook_secret_name(connector.trim(), hook_id.trim());
    blocking(move || match store.delete_secret(&name) {
        Ok(()) | Err(bs_vault::VaultError::SecretNotFound(_)) => Ok(()),
        Err(err) => Err(err.to_string()),
    })
    .await?;
    let mut settings = load_integration_settings(db).await;
    settings
        .webhooks
        .hooks
        .retain(|h| !(h.connector == connector.trim() && h.hook_id == hook_id.trim()));
    save_integration_settings(db, actor, settings).await
}

/// Stores the Slack app-level token (`xapp-…`), or deletes it with `None`.
pub async fn set_slack_app_token(
    db: &StorageDb,
    store: Arc<dyn SecretStore>,
    actor: &str,
    token: Option<Zeroizing<String>>,
) -> Result<(), String> {
    let stored = token.is_some();
    match token {
        Some(token) => {
            if !token.trim().starts_with("xapp-") {
                return Err(
                    "A Slack app-level token starts with `xapp-` (Slack app settings → Basic \
                     Information → App-Level Tokens, scope `connections:write`)."
                        .to_owned(),
                );
            }
            let token = Zeroizing::new(token.trim().to_owned());
            blocking(move || {
                store
                    .put_secret(SLACK_APP_TOKEN_SECRET, token)
                    .map_err(|e| e.to_string())
            })
            .await?;
        }
        None => {
            blocking(move || match store.delete_secret(SLACK_APP_TOKEN_SECRET) {
                Ok(()) | Err(bs_vault::VaultError::SecretNotFound(_)) => Ok(()),
                Err(err) => Err(err.to_string()),
            })
            .await?;
        }
    }
    audit(
        db,
        actor,
        SLACK_APP_TOKEN_SECRET,
        serde_json::json!({ "stored": stored }),
    )
    .await;
    Ok(())
}

/// What the integrations are doing now.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct IntegrationStatus {
    /// `http://<addr>` while the webhook listener runs.
    pub webhook_listening: Option<String>,
    /// Why the webhook listener does not run, when it should.
    pub webhook_error: Option<String>,
    /// `off`, `connecting`, `connected`, or `waiting: <reason>`.
    pub slack: String,
}

/// The settings, which secrets are stored, and the live status. Never a secret value.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IntegrationsView {
    pub settings: IntegrationSettings,
    /// Hooks whose signing secret is missing from the store.
    pub hooks_without_secret: Vec<String>,
    pub slack_token_stored: bool,
    pub status: IntegrationStatus,
}

/// A running webhook listener. Dropping the sender stops it, including kept-alive connections.
struct RunningWebhook {
    addr: SocketAddr,
    stop: tokio::sync::oneshot::Sender<()>,
}

struct Running {
    webhook: Option<RunningWebhook>,
    slack: Option<JoinHandle<()>>,
    applied: Option<IntegrationSettings>,
}

/// Runs the webhook listener and the Slack connection of a node.
pub struct IntegrationService {
    db: StorageDb,
    store: Arc<dyn SecretStore>,
    dispatcher: Arc<IntegrationDispatcher>,
    http: Option<(Arc<VaultHttpClient>, Arc<SecretLeaseManager>)>,
    slack_api_base: String,
    running: tokio::sync::Mutex<Running>,
    status: Arc<Mutex<IntegrationStatus>>,
}

impl std::fmt::Debug for IntegrationService {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("IntegrationService").finish_non_exhaustive()
    }
}

impl Drop for IntegrationService {
    fn drop(&mut self) {
        if let Ok(mut running) = self.running.try_lock() {
            // Dropping the stop sender ends the listener.
            running.webhook = None;
            if let Some(task) = &running.slack {
                task.abort();
            }
        }
    }
}

impl IntegrationService {
    /// A service that starts nothing until [`IntegrationService::apply`]. Without `http`
    /// (no vault HTTP client on this node), Slack cannot connect.
    pub fn new(
        db: StorageDb,
        store: Arc<dyn SecretStore>,
        dispatcher: Arc<IntegrationDispatcher>,
        http: Option<(Arc<VaultHttpClient>, Arc<SecretLeaseManager>)>,
    ) -> Arc<Self> {
        Self::with_slack_api_base(db, store, dispatcher, http, SLACK_API_BASE)
    }

    /// Like [`IntegrationService::new`] with another Slack API base (tests).
    pub fn with_slack_api_base(
        db: StorageDb,
        store: Arc<dyn SecretStore>,
        dispatcher: Arc<IntegrationDispatcher>,
        http: Option<(Arc<VaultHttpClient>, Arc<SecretLeaseManager>)>,
        slack_api_base: &str,
    ) -> Arc<Self> {
        Arc::new(Self {
            db,
            store,
            dispatcher,
            http,
            slack_api_base: slack_api_base.trim_end_matches('/').to_owned(),
            running: tokio::sync::Mutex::new(Running {
                webhook: None,
                slack: None,
                applied: None,
            }),
            status: Arc::new(Mutex::new(IntegrationStatus {
                slack: "off".to_owned(),
                ..IntegrationStatus::default()
            })),
        })
    }

    fn set_status(&self, change: impl FnOnce(&mut IntegrationStatus)) {
        change(&mut self.status.lock().unwrap_or_else(|p| p.into_inner()));
    }

    /// The live status.
    pub fn status(&self) -> IntegrationStatus {
        self.status
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    }

    /// Settings, stored-secret flags and status, for the trusted UI.
    pub async fn view(&self) -> IntegrationsView {
        let settings = load_integration_settings(&self.db).await;
        let store = Arc::clone(&self.store);
        let names = blocking(move || store.list_secret_names().map_err(|e| e.to_string()))
            .await
            .unwrap_or_default();
        IntegrationsView {
            hooks_without_secret: settings
                .webhooks
                .hooks
                .iter()
                .filter(|h| !names.contains(&h.secret_name()))
                .map(WebhookHook::path)
                .collect(),
            slack_token_stored: names.iter().any(|n| n == SLACK_APP_TOKEN_SECRET),
            settings,
            status: self.status(),
        }
    }

    /// Reads the stored settings and starts, restarts or stops the listener and the Slack
    /// connection to match. Call it at start and after every change.
    pub async fn apply(self: &Arc<Self>) -> IntegrationStatus {
        let settings = load_integration_settings(&self.db).await;
        let mut running = self.running.lock().await;

        // Webhooks: restart on any change of the webhook settings (hooks are part of the
        // router state).
        let webhook_changed = running
            .applied
            .as_ref()
            .is_none_or(|a| a.webhooks != settings.webhooks);
        if webhook_changed {
            if let Some(webhook) = running.webhook.take() {
                let _ = webhook.stop.send(());
            }
            self.set_status(|s| {
                s.webhook_listening = None;
                s.webhook_error = None;
            });
            if settings.webhooks.enabled {
                match self.start_webhooks(&settings.webhooks).await {
                    Ok(webhook) => {
                        let addr = webhook.addr;
                        info!(%addr, hooks = settings.webhooks.hooks.len(), "webhook listener started");
                        self.set_status(|s| s.webhook_listening = Some(format!("http://{addr}")));
                        running.webhook = Some(webhook);
                    }
                    Err(err) => {
                        warn!(error = %err, "webhook listener did not start");
                        self.set_status(|s| s.webhook_error = Some(err));
                    }
                }
            }
        }

        let slack_changed = running
            .applied
            .as_ref()
            .is_none_or(|a| a.slack != settings.slack);
        if slack_changed {
            if let Some(task) = running.slack.take() {
                task.abort();
            }
            if settings.slack.enabled {
                running.slack = Some(self.start_slack());
            } else {
                self.set_status(|s| s.slack = "off".to_owned());
            }
        }
        running.applied = Some(settings);
        self.status()
    }

    /// Restarts the Slack connection (after a new token).
    pub async fn reconnect_slack(self: &Arc<Self>) {
        let mut running = self.running.lock().await;
        let enabled = running.applied.as_ref().is_some_and(|a| a.slack.enabled);
        if let Some(task) = running.slack.take() {
            task.abort();
        }
        if enabled {
            running.slack = Some(self.start_slack());
        }
    }

    /// The address of the webhook listener while it runs.
    pub async fn webhook_addr(&self) -> Option<SocketAddr> {
        self.running.lock().await.webhook.as_ref().map(|w| w.addr)
    }

    async fn start_webhooks(&self, settings: &WebhookSettings) -> Result<RunningWebhook, String> {
        let ip: IpAddr = settings
            .bind
            .parse()
            .map_err(|_| format!("`{}` is not an IP address", settings.bind))?;
        let listener = tokio::net::TcpListener::bind((ip, settings.port))
            .await
            .map_err(|e| {
                format!(
                    "could not listen on {}:{}: {e}",
                    settings.bind, settings.port
                )
            })?;
        let addr = listener
            .local_addr()
            .map_err(|e| format!("could not read the listener address: {e}"))?;
        let clock: Arc<dyn Clock> = Arc::new(SystemClock::new());
        let state = Arc::new(WebhookState::new(
            Arc::clone(&self.store),
            Arc::clone(&self.dispatcher),
            clock,
        ));
        for hook in &settings.hooks {
            state.register_hook(
                hook.connector.clone(),
                hook.hook_id.clone(),
                WebhookHookConfig::new(hook.secret_name()),
            );
        }
        let router = webhook_router(state);
        let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
        tokio::spawn(async move {
            // Graceful shutdown also closes idle kept-alive connections, so no request reaches
            // the hooks after the listener is turned off.
            let serving = axum::serve(listener, router).with_graceful_shutdown(async move {
                let _ = stopped.await;
            });
            if let Err(err) = serving.await {
                warn!(error = %err, "webhook listener stopped");
            }
        });
        Ok(RunningWebhook { addr, stop })
    }

    fn start_slack(self: &Arc<Self>) -> JoinHandle<()> {
        let weak = Arc::downgrade(self);
        tokio::spawn(async move {
            let mut backoff = SLACK_BACKOFF_START;
            loop {
                let Some(service) = weak.upgrade() else { break };
                service.set_status(|s| s.slack = "connecting".to_owned());
                let started = std::time::Instant::now();
                let outcome = service.slack_session().await;
                let wait = match outcome {
                    Ok(()) => {
                        info!("Slack Socket Mode connection ended; reconnecting");
                        Duration::from_secs(1)
                    }
                    Err(reason) => {
                        warn!(%reason, "Slack Socket Mode connection failed");
                        service.set_status(|s| s.slack = format!("waiting: {reason}"));
                        backoff
                    }
                };
                drop(service);
                backoff = if started.elapsed() >= SLACK_STABLE_AFTER {
                    SLACK_BACKOFF_START
                } else {
                    (backoff * 2).min(SLACK_BACKOFF_MAX)
                };
                tokio::time::sleep(wait).await;
            }
        })
    }

    /// One Slack connection: lease the token for the API host, ask for a WebSocket URL, and run
    /// the socket until it closes.
    async fn slack_session(self: &Arc<Self>) -> Result<(), String> {
        let Some((http, leases)) = self.http.clone() else {
            return Err("this node has no vault HTTP client".to_owned());
        };
        let host = url::Url::parse(&self.slack_api_base)
            .ok()
            .and_then(|u| u.host_str().map(ToOwned::to_owned))
            .ok_or_else(|| "the Slack API address is not valid".to_owned())?;
        // A session id of its own, so the lease cannot be used by any agent session.
        let session = SessionId::new_ulid();
        let minting = Arc::clone(&leases);
        let lease_session = session.clone();
        let placeholder = blocking(move || {
            minting
                .mint_lease(
                    &lease_session,
                    SLACK_APP_TOKEN_SECRET,
                    SecretSinkPolicy {
                        allowed_domains: vec![host],
                        ..SecretSinkPolicy::default()
                    },
                    SLACK_LEASE_TTL,
                )
                .map(|lease| lease.as_str().to_owned())
                .map_err(|e| match e {
                    bs_vault::VaultError::SecretNotFound(_) => {
                        "no Slack app-level token is stored".to_owned()
                    }
                    other => other.to_string(),
                })
        })
        .await?;
        let url = SlackSocketClient::open_connection_url_at(
            &http,
            &session,
            &placeholder,
            &self.slack_api_base,
        )
        .await;
        // The WebSocket URL is a one-time ticket; the token is not needed any more.
        leases.revoke_session_leases(&session);
        let url = url.map_err(|e| e.to_string())?;
        self.set_status(|s| s.slack = "connected".to_owned());
        SlackSocketClient::new(Arc::clone(&self.dispatcher))
            .run_url(&url)
            .await
            .map(|_| ())
            .map_err(|e| e.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_are_checked() {
        let mut ok = IntegrationSettings::default();
        ok.webhooks.hooks.push(WebhookHook {
            connector: " GitHub ".to_owned(),
            hook_id: "repo-main".to_owned(),
        });
        assert!(ok.normalize().is_ok());
        assert_eq!(ok.webhooks.hooks[0].connector, "github");
        assert_eq!(
            ok.webhooks.hooks[0].secret_name(),
            "integration.webhook.github.repo-main"
        );

        let mut bad_bind = IntegrationSettings::default();
        bad_bind.webhooks.bind = "localhost".to_owned();
        assert!(bad_bind.normalize().is_err());

        assert!(validate_hook("gitlab", "x").is_err());
        assert!(validate_hook("github", "a/b").is_err());
        assert!(validate_hook("github", "").is_err());
    }
}
