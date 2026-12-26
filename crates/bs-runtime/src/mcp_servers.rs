//! Managed external MCP server lifecycle, vault-backed credentials, OAuth 2.1 orchestration,
//! and Core MCP `mcp.*` tool handlers (`global` / `project` / `bot` scopes).

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, RwLock as StdRwLock, Weak};
use std::time::Duration;

use bs_core::{CancellationToken, ChatTurnOrigin, SessionScheduler};
use bs_mcp::{
    validate_http_mcp_url, CallToolResult, ExternalMcpCapabilities, ExternalMcpClient,
    HttpClientConfig, McpActionsList, McpClientError, McpSessionPrincipal, StdioClientConfig,
    TOOL_MCP_AUTHORIZE, TOOL_MCP_CALL, TOOL_MCP_CREATE_SERVER, TOOL_MCP_DELETE_SERVER,
    TOOL_MCP_LIST_ACTIONS, TOOL_MCP_LIST_SERVERS, TOOL_MCP_REQUEST_STATUS, TOOL_MCP_REVOKE_AUTH,
    TOOL_MCP_SET_ENABLED, TOOL_MCP_UPDATE_SERVER,
};
use bs_proto::{
    BotId, PolicyAction, PolicyDecision, ProjectId, SessionId, SessionKind, TriggerProvenance,
};
use bs_storage::{
    is_reserved_swarm_mcp_name, new_mcp_request_id, new_mcp_server_id, validate_mcp_auth_kind,
    validate_mcp_server_name, validate_mcp_transport_not_swarm_own, McpAuthMetadata,
    McpServerRecord, McpServerRequestRecord, McpServerScope, McpTransportConfig, NewAuditLog,
    StorageDb, StoredTrustStatus, MCP_AUTH_API_KEY, MCP_AUTH_BEARER_TOKEN, MCP_AUTH_HEADERS,
    MCP_AUTH_NONE, MCP_AUTH_OAUTH2, MCP_AUTH_STATUS_AUTHORIZED, MCP_AUTH_STATUS_ERROR,
    MCP_AUTH_STATUS_EXPIRED, MCP_AUTH_STATUS_NOT_REQUIRED, MCP_AUTH_STATUS_PENDING,
    MCP_AUTH_STATUS_UNAUTHORIZED, MCP_REQ_KIND_AUTHORIZE, MCP_REQ_KIND_CREATE, MCP_REQ_KIND_DELETE,
    MCP_REQ_KIND_REVOKE_AUTH, MCP_REQ_KIND_SET_ENABLED, MCP_REQ_KIND_UPDATE,
    MCP_REQ_STATUS_APPROVED, MCP_REQ_STATUS_DENIED, MCP_REQ_STATUS_PENDING, MCP_SCOPE_BOT,
    MCP_TRANSPORT_HTTP, MCP_TRANSPORT_STDIO, SWARM_OWN_MCP_RESTRICTED_MSG,
};
use bs_vault::SecretStore;
use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::sync::{Mutex, Notify, RwLock};
use zeroize::{Zeroize, Zeroizing};

use crate::mcp_backend::{fail, json_result, parse_args};
use crate::mcp_oauth::{
    discover_oauth, refresh_oauth_token, start_oauth_loopback_flow, OAuthTokenSet,
};
use crate::runtime::RuntimeShared;

const MCP_REQUEST_WAIT_BUDGET: Duration = Duration::from_secs(100);
const MCP_REQUEST_POLL_INTERVAL: Duration = Duration::from_millis(400);
const OAUTH_REFRESH_LEAD_MS: i64 = 60_000;

/// Secret payload stored exclusively in `bs-vault` under `mcp.secret.<server_id>.auth`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct McpAuthSecretPayload {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bearer_token: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_key: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub headers: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub oauth: Option<OAuthTokenSet>,
}

impl Drop for McpAuthSecretPayload {
    fn drop(&mut self) {
        if let Some(ref mut v) = self.bearer_token {
            v.zeroize();
        }
        if let Some(ref mut v) = self.api_key {
            v.zeroize();
        }
        for v in self.headers.values_mut() {
            v.zeroize();
        }
    }
}

/// Vault secret key for a server's auth payload.
pub fn mcp_auth_vault_key(server_id: &str) -> String {
    format!("mcp.secret.{server_id}.auth")
}

/// Vault secret key for one secret environment variable of a stdio MCP server.
pub fn mcp_env_vault_key(server_id: &str, env_key: &str) -> String {
    format!("mcp.secret.{server_id}.env.{env_key}")
}

/// User-facing non-secret input for creating or updating a managed MCP server.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpsertMcpServerInput {
    #[serde(default)]
    pub server_id: Option<String>,
    pub name: String,
    #[serde(default)]
    pub display_name: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    /// `"global"` | `"project"` | `"bot"`
    pub scope: String,
    #[serde(default)]
    pub project_id: Option<String>,
    #[serde(default)]
    pub bot_id: Option<String>,
    pub transport: McpTransportConfig,
    /// `"none"` | `"bearer_token"` | `"api_key"` | `"headers"` | `"oauth2"`
    #[serde(default = "default_auth_none")]
    pub auth_kind: String,
    #[serde(default)]
    pub auth_metadata: McpAuthMetadata,
    #[serde(default = "default_true")]
    pub enabled: bool,
}

fn default_auth_none() -> String {
    MCP_AUTH_NONE.to_owned()
}

fn default_true() -> bool {
    true
}

/// Secret credential input sent from Settings UI, Approval Panel, or CLI (never persisted to SQLite).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SetMcpAuthInput {
    #[serde(default)]
    pub auth_kind: Option<String>,
    #[serde(default)]
    pub bearer_token: Option<String>,
    #[serde(default)]
    pub api_key: Option<String>,
    #[serde(default)]
    pub header_name: Option<String>,
    #[serde(default)]
    pub header_prefix: Option<String>,
    #[serde(default)]
    pub secret_headers: BTreeMap<String, String>,
    #[serde(default)]
    pub secret_env: BTreeMap<String, String>,
    #[serde(default)]
    pub oauth_client_id: Option<String>,
    #[serde(default)]
    pub oauth_client_secret: Option<String>,
    #[serde(default)]
    pub oauth_authorization_endpoint: Option<String>,
    #[serde(default)]
    pub oauth_token_endpoint: Option<String>,
    #[serde(default)]
    pub oauth_scopes: Option<Vec<String>>,
}

/// Non-secret summary of a managed MCP server for UI, CLI, and `mcp.list_servers`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct McpServerSummary {
    pub server_id: String,
    pub name: String,
    pub display_name: String,
    pub description: String,
    pub scope: String,
    pub project_id: Option<String>,
    pub bot_id: Option<String>,
    pub transport_kind: String,
    pub transport: McpTransportConfig,
    pub auth_kind: String,
    pub auth_status: String,
    pub auth_metadata: McpAuthMetadata,
    pub enabled: bool,
    pub connected: bool,
    pub action_count: Option<usize>,
    pub created_by: String,
    pub last_connected_at_ms: Option<i64>,
    pub last_error: Option<String>,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
}

/// Discovered actions of one managed MCP server.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct McpServerActionsView {
    pub server_id: String,
    pub name: String,
    pub display_name: String,
    pub scope: String,
    pub capabilities: ExternalMcpCapabilities,
    pub actions: McpActionsList,
}

/// Pending or resolved bot request view for Approval Panel, Settings UI, and CLI.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpRequestView {
    pub request_id: String,
    pub kind: String,
    pub session_id: String,
    pub bot_id: Option<String>,
    pub project_id: Option<String>,
    pub server_id: Option<String>,
    pub server_name: String,
    pub scope: String,
    pub payload: Value,
    pub reason: String,
    pub status: String,
    pub user_note: Option<String>,
    pub created_at_ms: i64,
    pub resolved_at_ms: Option<i64>,
}

impl From<McpServerRequestRecord> for McpRequestView {
    fn from(r: McpServerRequestRecord) -> Self {
        let payload = serde_json::from_str(&r.payload_json).unwrap_or(Value::Null);
        Self {
            request_id: r.request_id,
            kind: r.kind,
            session_id: r.session_id,
            bot_id: r.bot_id,
            project_id: r.project_id,
            server_id: r.server_id,
            server_name: r.server_name,
            scope: r.scope,
            payload,
            reason: r.reason,
            status: r.status,
            user_note: r.user_note,
            created_at_ms: r.created_at_ms,
            resolved_at_ms: r.resolved_at_ms,
        }
    }
}

fn ensure_not_swarm_own_mcp_ref(server_ref: &str) -> Result<(), String> {
    if is_reserved_swarm_mcp_name(server_ref) {
        return Err(SWARM_OWN_MCP_RESTRICTED_MSG.to_owned());
    }
    Ok(())
}

fn ensure_not_swarm_own_record(record: &McpServerRecord) -> Result<(), String> {
    if is_reserved_swarm_mcp_name(&record.name) || is_reserved_swarm_mcp_name(&record.server_id) {
        return Err(SWARM_OWN_MCP_RESTRICTED_MSG.to_owned());
    }
    if let Ok(transport) = record.parsed_transport() {
        validate_mcp_transport_not_swarm_own(&transport).map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// Non-secret payload stored for a pending `update` MCP server request.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct McpUpdateRequestPayload {
    pub proposed: UpsertMcpServerInput,
    #[serde(default)]
    pub changes: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_name: Option<String>,
}

/// Non-secret payload stored for a pending `set_enabled` MCP server request.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct McpSetEnabledRequestPayload {
    pub server_id: String,
    pub enabled: bool,
    pub display_name: String,
    pub transport_kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bot_id: Option<String>,
}

/// Non-secret payload stored for a pending `delete` MCP server request.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct McpDeleteRequestPayload {
    pub server_id: String,
    pub display_name: String,
    pub transport_kind: String,
    pub transport: McpTransportConfig,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bot_id: Option<String>,
}

/// Non-secret payload stored for a pending `revoke_auth` MCP server request.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct McpRevokeAuthRequestPayload {
    pub server_id: String,
    pub display_name: String,
    pub auth_kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bot_id: Option<String>,
}

/// Result returned when starting an OAuth 2.1 browser authorization flow.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OAuthStartResult {
    pub server_id: String,
    pub authorize_url: String,
    pub redirect_uri: String,
}

struct ConnectedServer {
    client: Arc<ExternalMcpClient>,
    cached_actions: RwLock<Option<McpActionsList>>,
}

/// Central Core manager for all external MCP servers on this node.
pub struct McpServerManager {
    db: StorageDb,
    secret_store: Option<Arc<dyn SecretStore>>,
    connections: RwLock<HashMap<String, Arc<ConnectedServer>>>,
    /// Active OAuth flow abort handles keyed by `server_id`, so re-starting cancels the prior one.
    active_oauth: Mutex<HashMap<String, tokio::task::AbortHandle>>,
    /// Session scheduler used to wake the originating chat when an approval or OAuth callback
    /// finishes after the synchronous tool wait timed out.
    scheduler: StdRwLock<Option<Weak<SessionScheduler>>>,
    /// `request_id`s currently being synchronously awaited inside `wait_for_request_resolution`.
    active_waiters: Mutex<HashSet<String>>,
    /// Instant wakeup signal fired whenever any MCP request is resolved.
    request_notify: Arc<Notify>,
}

impl McpServerManager {
    pub fn new(db: StorageDb, secret_store: Option<Arc<dyn SecretStore>>) -> Self {
        Self {
            db,
            secret_store,
            connections: RwLock::new(HashMap::new()),
            active_oauth: Mutex::new(HashMap::new()),
            scheduler: StdRwLock::new(None),
            active_waiters: Mutex::new(HashSet::new()),
            request_notify: Arc::new(Notify::new()),
        }
    }

    /// Attaches the node's [`SessionScheduler`] so MCP approvals and OAuth callbacks that finish
    /// after the synchronous tool wait wake the Bot's chat session automatically.
    pub fn attach_scheduler(&self, scheduler: &Arc<SessionScheduler>) {
        *self.scheduler.write().unwrap_or_else(|p| p.into_inner()) =
            Some(Arc::downgrade(scheduler));
    }

    fn scheduler(&self) -> Option<Arc<SessionScheduler>> {
        self.scheduler
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .as_ref()
            .and_then(Weak::upgrade)
    }

    pub fn db(&self) -> &StorageDb {
        &self.db
    }

    async fn audit(
        &self,
        actor: &str,
        action_kind: &str,
        target: &str,
        decision: &str,
        details: Value,
    ) {
        let entry = NewAuditLog {
            timestamp_ms: Utc::now().timestamp_millis(),
            actor: actor.to_owned(),
            action_kind: action_kind.to_owned(),
            target: target.to_owned(),
            decision: decision.to_owned(),
            details,
        };
        if let Err(err) = self.db.audit().insert_audit_log(&entry).await {
            tracing::warn!(error = %err, action_kind, "could not write MCP audit log");
        }
    }

    fn require_secret_store(&self) -> Result<&Arc<dyn SecretStore>, String> {
        self.secret_store.as_ref().ok_or_else(|| {
            "secret vault is unavailable on this node; unlock or configure the vault first"
                .to_owned()
        })
    }

    fn load_auth_secret(&self, server_id: &str) -> Result<Option<McpAuthSecretPayload>, String> {
        let Some(store) = &self.secret_store else {
            return Ok(None);
        };
        let key = mcp_auth_vault_key(server_id);
        match store.get_secret(&key) {
            Ok(raw) => {
                let parsed: McpAuthSecretPayload = serde_json::from_str(&raw)
                    .map_err(|e| format!("corrupt MCP auth secret for `{server_id}`: {e}"))?;
                Ok(Some(parsed))
            }
            Err(bs_vault::VaultError::SecretNotFound(_)) => Ok(None),
            Err(err) => Err(format!("could not read MCP auth secret: {err}")),
        }
    }

    fn save_auth_secret(
        &self,
        server_id: &str,
        payload: &McpAuthSecretPayload,
    ) -> Result<(), String> {
        let store = self.require_secret_store()?;
        let serialized = serde_json::to_string(payload)
            .map_err(|e| format!("failed to encode MCP auth secret: {e}"))?;
        store
            .put_secret(&mcp_auth_vault_key(server_id), Zeroizing::new(serialized))
            .map_err(|e| format!("failed to store MCP auth secret in vault: {e}"))
    }

    fn delete_all_server_secrets(&self, server_id: &str) {
        let Some(store) = &self.secret_store else {
            return;
        };
        let prefix = format!("mcp.secret.{server_id}.");
        if let Ok(names) = store.list_secret_names() {
            for name in names {
                if name.starts_with(&prefix) {
                    let _ = store.delete_secret(&name);
                }
            }
        }
    }

    fn validate_transport(transport: &McpTransportConfig) -> Result<(), String> {
        validate_mcp_transport_not_swarm_own(transport).map_err(|e| e.to_string())?;
        match transport {
            McpTransportConfig::Http { url, .. } => {
                validate_http_mcp_url(url).map_err(|e| e.to_string())?;
                Ok(())
            }
            McpTransportConfig::Stdio { command, .. } => {
                if command.trim().is_empty() {
                    return Err("stdio MCP server requires a non-empty `command`".to_owned());
                }
                Ok(())
            }
        }
    }

    /// Creates or updates a managed MCP server record. Disconnects any cached client for it.
    pub async fn upsert_server(
        &self,
        input: UpsertMcpServerInput,
        actor: &str,
    ) -> Result<McpServerSummary, String> {
        ensure_not_swarm_own_mcp_ref(&input.name)?;
        if let Some(ref sid) = input.server_id {
            ensure_not_swarm_own_mcp_ref(sid)?;
        }
        Self::validate_transport(&input.transport)?;
        let name = validate_mcp_server_name(&input.name).map_err(|e| e.to_string())?;
        let scope = McpServerScope::parse(&input.scope).map_err(|e| e.to_string())?;
        let auth_kind = validate_mcp_auth_kind(&input.auth_kind).map_err(|e| e.to_string())?;

        let existing = match input.server_id.as_deref().filter(|s| !s.trim().is_empty()) {
            Some(id) => self
                .db
                .mcp_servers()
                .get_server(id)
                .await
                .map_err(|e| e.to_string())?,
            None => None,
        };
        if let Some(ref ex) = existing {
            ensure_not_swarm_own_record(ex)?;
        }
        let server_id = existing
            .as_ref()
            .map(|r| r.server_id.clone())
            .or(input.server_id.filter(|s| !s.trim().is_empty()))
            .unwrap_or_else(new_mcp_server_id);

        let initial_auth_status = if let Some(ref ex) = existing {
            if ex.auth_kind == auth_kind {
                ex.auth_status.clone()
            } else if auth_kind == MCP_AUTH_NONE {
                MCP_AUTH_STATUS_NOT_REQUIRED.to_owned()
            } else {
                MCP_AUTH_STATUS_UNAUTHORIZED.to_owned()
            }
        } else if auth_kind == MCP_AUTH_NONE {
            MCP_AUTH_STATUS_NOT_REQUIRED.to_owned()
        } else {
            MCP_AUTH_STATUS_UNAUTHORIZED.to_owned()
        };

        let display_name = input
            .display_name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(&name)
            .to_owned();

        let record = McpServerRecord {
            server_id: server_id.clone(),
            name: name.clone(),
            display_name,
            description: input.description.unwrap_or_default().trim().to_owned(),
            scope: scope.as_str().to_owned(),
            project_id: input.project_id.filter(|s| !s.trim().is_empty()),
            bot_id: input.bot_id.filter(|s| !s.trim().is_empty()),
            transport_kind: input.transport.kind_str().to_owned(),
            transport_config_json: serde_json::to_string(&input.transport)
                .map_err(|e| e.to_string())?,
            auth_kind: auth_kind.to_owned(),
            auth_status: initial_auth_status,
            auth_config_json: serde_json::to_string(&input.auth_metadata)
                .map_err(|e| e.to_string())?,
            enabled: input.enabled,
            created_by: existing
                .as_ref()
                .map(|r| r.created_by.clone())
                .unwrap_or_else(|| actor.to_owned()),
            last_connected_at_ms: existing.as_ref().and_then(|r| r.last_connected_at_ms),
            last_error: None,
            created_at_ms: existing.as_ref().map_or(0, |r| r.created_at_ms),
            updated_at_ms: 0,
        };

        let saved = self
            .db
            .mcp_servers()
            .upsert_server(record)
            .await
            .map_err(|e| e.to_string())?;
        self.disconnect_server(&saved.server_id).await;
        self.audit(
            actor,
            "mcp.server.upsert",
            &saved.server_id,
            "applied",
            json!({
                "name": saved.name,
                "scope": saved.scope,
                "project_id": saved.project_id,
                "bot_id": saved.bot_id,
                "transport_kind": saved.transport_kind,
                "auth_kind": saved.auth_kind,
                "enabled": saved.enabled,
            }),
        )
        .await;
        Ok(self.summarize(saved).await)
    }

    pub async fn delete_server(&self, server_id: &str, actor: &str) -> Result<bool, String> {
        ensure_not_swarm_own_mcp_ref(server_id)?;
        if let Some(rec) = self
            .db
            .mcp_servers()
            .get_server(server_id)
            .await
            .map_err(|e| e.to_string())?
        {
            ensure_not_swarm_own_record(&rec)?;
        }
        self.disconnect_server(server_id).await;
        if let Some(handle) = self.active_oauth.lock().await.remove(server_id) {
            handle.abort();
        }
        self.delete_all_server_secrets(server_id);
        let deleted = self
            .db
            .mcp_servers()
            .delete_server(server_id)
            .await
            .map_err(|e| e.to_string())?;
        if deleted {
            self.audit(actor, "mcp.server.delete", server_id, "applied", json!({}))
                .await;
        }
        Ok(deleted)
    }

    pub async fn set_enabled(
        &self,
        server_id: &str,
        enabled: bool,
        actor: &str,
    ) -> Result<bool, String> {
        ensure_not_swarm_own_mcp_ref(server_id)?;
        if let Some(rec) = self
            .db
            .mcp_servers()
            .get_server(server_id)
            .await
            .map_err(|e| e.to_string())?
        {
            ensure_not_swarm_own_record(&rec)?;
        }
        let updated = self
            .db
            .mcp_servers()
            .set_enabled(server_id, enabled)
            .await
            .map_err(|e| e.to_string())?;
        if !enabled {
            self.disconnect_server(server_id).await;
        }
        if updated {
            self.audit(
                actor,
                "mcp.server.set_enabled",
                server_id,
                "applied",
                json!({ "enabled": enabled }),
            )
            .await;
        }
        Ok(updated)
    }

    /// Stores credential secrets for a managed MCP server in `bs-vault` and updates auth status.
    pub async fn set_server_auth(
        &self,
        server_id: &str,
        input: SetMcpAuthInput,
        actor: &str,
    ) -> Result<McpServerSummary, String> {
        self.set_server_auth_inner(server_id, input, actor, true)
            .await
    }

    async fn set_server_auth_inner(
        &self,
        server_id: &str,
        input: SetMcpAuthInput,
        actor: &str,
        auto_resolve_authorize_requests: bool,
    ) -> Result<McpServerSummary, String> {
        ensure_not_swarm_own_mcp_ref(server_id)?;
        let mut record = self
            .db
            .mcp_servers()
            .get_server(server_id)
            .await
            .map_err(|e| e.to_string())?
            .ok_or_else(|| format!("MCP server `{server_id}` not found"))?;
        ensure_not_swarm_own_record(&record)?;

        let auth_kind = match input.auth_kind.as_deref() {
            Some(raw) => validate_mcp_auth_kind(raw)
                .map_err(|e| e.to_string())?
                .to_owned(),
            None => record.auth_kind.clone(),
        };

        let mut meta = record.parsed_auth_metadata();
        if let Some(hdr) = input.header_name.filter(|h| !h.trim().is_empty()) {
            meta.header_name = Some(hdr.trim().to_owned());
        }
        if let Some(prefix) = input.header_prefix {
            meta.header_prefix = Some(prefix);
        }
        if let Some(cid) = input.oauth_client_id.filter(|s| !s.trim().is_empty()) {
            meta.client_id = Some(cid.trim().to_owned());
        }
        if let Some(ep) = input
            .oauth_authorization_endpoint
            .filter(|s| !s.trim().is_empty())
        {
            meta.authorization_endpoint = Some(ep.trim().to_owned());
        }
        if let Some(ep) = input.oauth_token_endpoint.filter(|s| !s.trim().is_empty()) {
            meta.token_endpoint = Some(ep.trim().to_owned());
        }
        if let Some(scopes) = input.oauth_scopes {
            meta.scopes = scopes;
        }

        let mut payload = self.load_auth_secret(server_id)?.unwrap_or_default();
        let mut has_secret_update = false;

        if let Some(tok) = input.bearer_token.filter(|s| !s.trim().is_empty()) {
            payload.bearer_token = Some(tok.trim().to_owned());
            has_secret_update = true;
        }
        if let Some(key) = input.api_key.filter(|s| !s.trim().is_empty()) {
            payload.api_key = Some(key.trim().to_owned());
            has_secret_update = true;
        }
        if !input.secret_headers.is_empty() {
            for (k, v) in input.secret_headers {
                let k = k.trim().to_owned();
                if !k.is_empty() && !v.trim().is_empty() {
                    payload.headers.insert(k, v.trim().to_owned());
                    has_secret_update = true;
                }
            }
            meta.secret_header_names = payload.headers.keys().cloned().collect();
        }
        if let Some(cs) = input.oauth_client_secret.filter(|s| !s.trim().is_empty()) {
            let oauth = payload.oauth.get_or_insert_with(|| OAuthTokenSet {
                access_token: String::new(),
                refresh_token: None,
                token_type: "Bearer".to_owned(),
                expires_at_ms: None,
                client_id: meta.client_id.clone(),
                client_secret: None,
            });
            oauth.client_secret = Some(cs.trim().to_owned());
            has_secret_update = true;
        }
        if has_secret_update {
            self.save_auth_secret(server_id, &payload)?;
        }

        // Store any stdio secret env vars individually in Vault and ensure their keys are tracked.
        if !input.secret_env.is_empty() {
            let store = self.require_secret_store()?;
            let mut transport = record.parsed_transport().map_err(|e| e.to_string())?;
            for (env_k, env_v) in input.secret_env {
                let env_k = env_k.trim().to_owned();
                if env_k.is_empty() || env_v.is_empty() {
                    continue;
                }
                store
                    .put_secret(&mcp_env_vault_key(server_id, &env_k), Zeroizing::new(env_v))
                    .map_err(|e| format!("failed to store secret env `{env_k}`: {e}"))?;
                if let McpTransportConfig::Stdio {
                    ref mut secret_env_keys,
                    ..
                } = transport
                {
                    if !secret_env_keys.contains(&env_k) {
                        secret_env_keys.push(env_k);
                    }
                }
                has_secret_update = true;
            }
            record.transport_config_json =
                serde_json::to_string(&transport).map_err(|e| e.to_string())?;
            self.db
                .mcp_servers()
                .upsert_server(record.clone())
                .await
                .map_err(|e| e.to_string())?;
        }

        let new_status = if auth_kind == MCP_AUTH_NONE && !has_secret_update {
            MCP_AUTH_STATUS_NOT_REQUIRED
        } else if auth_kind == MCP_AUTH_OAUTH2 {
            let has_tok = payload
                .oauth
                .as_ref()
                .is_some_and(|o| !o.access_token.is_empty());
            if has_tok {
                MCP_AUTH_STATUS_AUTHORIZED
            } else {
                MCP_AUTH_STATUS_UNAUTHORIZED
            }
        } else if has_secret_update
            || payload.bearer_token.is_some()
            || payload.api_key.is_some()
            || !payload.headers.is_empty()
        {
            MCP_AUTH_STATUS_AUTHORIZED
        } else {
            MCP_AUTH_STATUS_UNAUTHORIZED
        };

        let meta_json = serde_json::to_string(&meta).map_err(|e| e.to_string())?;
        self.db
            .mcp_servers()
            .update_auth_state(
                server_id,
                Some(&auth_kind),
                new_status,
                Some(&meta_json),
                Some(None),
            )
            .await
            .map_err(|e| e.to_string())?;

        self.disconnect_server(server_id).await;
        self.audit(
            actor,
            "mcp.server.set_auth",
            server_id,
            "applied",
            json!({ "auth_kind": auth_kind, "auth_status": new_status }),
        )
        .await;

        if auto_resolve_authorize_requests && new_status == MCP_AUTH_STATUS_AUTHORIZED {
            self.resolve_pending_authorize_requests_for_server(
                server_id,
                None,
                MCP_REQ_STATUS_APPROVED,
                None,
            )
            .await;
        }

        let updated = self
            .db
            .mcp_servers()
            .get_server(server_id)
            .await
            .map_err(|e| e.to_string())?
            .ok_or_else(|| format!("MCP server `{server_id}` not found"))?;
        Ok(self.summarize(updated).await)
    }

    pub async fn revoke_server_auth(&self, server_id: &str, actor: &str) -> Result<(), String> {
        ensure_not_swarm_own_mcp_ref(server_id)?;
        let record = self
            .db
            .mcp_servers()
            .get_server(server_id)
            .await
            .map_err(|e| e.to_string())?
            .ok_or_else(|| format!("MCP server `{server_id}` not found"))?;
        ensure_not_swarm_own_record(&record)?;
        self.delete_all_server_secrets(server_id);
        let status = if record.auth_kind == MCP_AUTH_NONE {
            MCP_AUTH_STATUS_NOT_REQUIRED
        } else {
            MCP_AUTH_STATUS_UNAUTHORIZED
        };
        let mut meta = record.parsed_auth_metadata();
        meta.expires_at_ms = None;
        let meta_json = serde_json::to_string(&meta).map_err(|e| e.to_string())?;
        self.db
            .mcp_servers()
            .update_auth_state(server_id, None, status, Some(&meta_json), Some(None))
            .await
            .map_err(|e| e.to_string())?;
        self.disconnect_server(server_id).await;
        self.audit(
            actor,
            "mcp.server.revoke_auth",
            server_id,
            "applied",
            json!({}),
        )
        .await;
        Ok(())
    }

    /// Starts an interactive OAuth 2.1 browser flow for `server_id` (only invoked on explicit user action).
    pub async fn start_oauth_flow(
        self: &Arc<Self>,
        server_id: &str,
        scopes_override: Option<Vec<String>>,
        resolve_request_id: Option<String>,
        actor: &str,
    ) -> Result<OAuthStartResult, String> {
        ensure_not_swarm_own_mcp_ref(server_id)?;
        let record = self
            .db
            .mcp_servers()
            .get_server(server_id)
            .await
            .map_err(|e| e.to_string())?
            .ok_or_else(|| format!("MCP server `{server_id}` not found"))?;
        ensure_not_swarm_own_record(&record)?;
        let McpTransportConfig::Http { url, .. } =
            record.parsed_transport().map_err(|e| e.to_string())?
        else {
            return Err("OAuth 2.1 sign-in is only supported for HTTP MCP servers".to_owned());
        };
        self.require_secret_store()?;

        let mut meta = record.parsed_auth_metadata();
        if meta.authorization_endpoint.is_none() || meta.token_endpoint.is_none() {
            let discovered = discover_oauth(&url, meta.resource_metadata_url.as_deref()).await?;
            meta.authorization_endpoint = Some(discovered.authorization_endpoint);
            meta.token_endpoint = Some(discovered.token_endpoint);
            if meta.registration_endpoint.is_none() {
                meta.registration_endpoint = discovered.registration_endpoint;
            }
            if meta.scopes.is_empty() {
                meta.scopes = discovered.scopes_supported;
            }
        }
        let scopes = scopes_override
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| meta.scopes.clone());
        let auth_ep = meta
            .authorization_endpoint
            .clone()
            .ok_or_else(|| "missing OAuth authorization_endpoint".to_owned())?;
        let token_ep = meta
            .token_endpoint
            .clone()
            .ok_or_else(|| "missing OAuth token_endpoint".to_owned())?;

        let existing_secret = self
            .load_auth_secret(server_id)?
            .and_then(|p| p.oauth.clone())
            .and_then(|o| o.client_secret.clone());

        let started = start_oauth_loopback_flow(
            &auth_ep,
            &token_ep,
            meta.registration_endpoint.as_deref(),
            meta.client_id.as_deref(),
            existing_secret.as_deref(),
            &scopes,
            Some(&url),
        )
        .await?;

        meta.client_id = Some(started.client_id.clone());
        meta.scopes = scopes;
        let meta_json = serde_json::to_string(&meta).map_err(|e| e.to_string())?;
        self.db
            .mcp_servers()
            .update_auth_state(
                server_id,
                Some(MCP_AUTH_OAUTH2),
                MCP_AUTH_STATUS_PENDING,
                Some(&meta_json),
                Some(None),
            )
            .await
            .map_err(|e| e.to_string())?;

        let authorize_url = started.authorize_url.clone();
        let redirect_uri = started.redirect_uri.clone();
        let completion = started.completion;

        let manager = Arc::clone(self);
        let sid = server_id.to_owned();
        let actor_owned = actor.to_owned();
        let meta_for_bg = meta;
        let bg = tokio::spawn(async move {
            match completion.await {
                Ok(Ok(tokens)) => {
                    let mut payload = manager
                        .load_auth_secret(&sid)
                        .ok()
                        .flatten()
                        .unwrap_or_default();
                    let expires_at_ms = tokens.expires_at_ms;
                    payload.oauth = Some(tokens);
                    if let Err(err) = manager.save_auth_secret(&sid, &payload) {
                        let _ = manager
                            .db
                            .mcp_servers()
                            .update_auth_state(
                                &sid,
                                Some(MCP_AUTH_OAUTH2),
                                MCP_AUTH_STATUS_ERROR,
                                None,
                                Some(Some(&err)),
                            )
                            .await;
                        if let Some(req_id) = resolve_request_id.as_deref() {
                            let note = format!("OAuth authorization failed: {err}");
                            manager
                                .resolve_and_notify_request(
                                    req_id,
                                    MCP_REQ_STATUS_DENIED,
                                    Some(&sid),
                                    Some(&note),
                                )
                                .await;
                        }
                        manager.active_oauth.lock().await.remove(&sid);
                        return;
                    }
                    let mut updated_meta = meta_for_bg;
                    updated_meta.expires_at_ms = expires_at_ms;
                    let meta_json = serde_json::to_string(&updated_meta).ok();
                    let _ = manager
                        .db
                        .mcp_servers()
                        .update_auth_state(
                            &sid,
                            Some(MCP_AUTH_OAUTH2),
                            MCP_AUTH_STATUS_AUTHORIZED,
                            meta_json.as_deref(),
                            Some(None),
                        )
                        .await;
                    manager.disconnect_server(&sid).await;
                    manager
                        .resolve_pending_authorize_requests_for_server(
                            &sid,
                            resolve_request_id.as_deref(),
                            MCP_REQ_STATUS_APPROVED,
                            None,
                        )
                        .await;
                    manager
                        .audit(
                            &actor_owned,
                            "mcp.server.oauth_authorized",
                            &sid,
                            "approved",
                            json!({ "request_id": resolve_request_id }),
                        )
                        .await;
                }
                Ok(Err(err)) => {
                    let _ = manager
                        .db
                        .mcp_servers()
                        .update_auth_state(
                            &sid,
                            Some(MCP_AUTH_OAUTH2),
                            MCP_AUTH_STATUS_ERROR,
                            None,
                            Some(Some(&err)),
                        )
                        .await;
                    if let Some(req_id) = resolve_request_id.as_deref() {
                        let note = format!("OAuth authorization failed: {err}");
                        manager
                            .resolve_and_notify_request(
                                req_id,
                                MCP_REQ_STATUS_DENIED,
                                Some(&sid),
                                Some(&note),
                            )
                            .await;
                    }
                }
                Err(_) => {
                    let _ = manager
                        .db
                        .mcp_servers()
                        .update_auth_state(
                            &sid,
                            Some(MCP_AUTH_OAUTH2),
                            MCP_AUTH_STATUS_UNAUTHORIZED,
                            None,
                            Some(Some("OAuth flow was cancelled")),
                        )
                        .await;
                }
            }
            manager.active_oauth.lock().await.remove(&sid);
        });

        let mut flows = self.active_oauth.lock().await;
        if let Some(prev) = flows.insert(server_id.to_owned(), bg.abort_handle()) {
            prev.abort();
        }

        Ok(OAuthStartResult {
            server_id: server_id.to_owned(),
            authorize_url,
            redirect_uri,
        })
    }

    pub async fn list_all_servers(&self) -> Result<Vec<McpServerSummary>, String> {
        let rows = self
            .db
            .mcp_servers()
            .list_all_servers()
            .await
            .map_err(|e| e.to_string())?;
        let mut out = Vec::with_capacity(rows.len());
        for row in rows {
            out.push(self.summarize(row).await);
        }
        Ok(out)
    }

    pub async fn list_visible_servers(
        &self,
        bot_id: Option<&str>,
        project_id: Option<&str>,
        scope_filter: Option<&str>,
        include_disabled: bool,
    ) -> Result<Vec<McpServerSummary>, String> {
        let rows = self
            .db
            .mcp_servers()
            .list_visible_servers(bot_id, project_id)
            .await
            .map_err(|e| e.to_string())?;
        let mut out = Vec::new();
        for row in rows {
            if !include_disabled && !row.enabled {
                continue;
            }
            if let Some(sf) = scope_filter {
                if row.scope != sf {
                    continue;
                }
            }
            out.push(self.summarize(row).await);
        }
        Ok(out)
    }

    async fn summarize(&self, record: McpServerRecord) -> McpServerSummary {
        let transport = record
            .parsed_transport()
            .unwrap_or(McpTransportConfig::Http {
                url: String::new(),
                headers: BTreeMap::new(),
            });
        let auth_metadata = record.parsed_auth_metadata();
        let (connected, action_count) = {
            let guard = self.connections.read().await;
            if let Some(conn) = guard.get(&record.server_id) {
                let actions = conn.cached_actions.read().await;
                let count = actions
                    .as_ref()
                    .map(|a| a.tools.len() + a.resources.len() + a.prompts.len());
                (true, count)
            } else {
                (false, None)
            }
        };
        McpServerSummary {
            server_id: record.server_id,
            name: record.name,
            display_name: record.display_name,
            description: record.description,
            scope: record.scope,
            project_id: record.project_id,
            bot_id: record.bot_id,
            transport_kind: record.transport_kind,
            transport,
            auth_kind: record.auth_kind,
            auth_status: record.auth_status,
            auth_metadata,
            enabled: record.enabled,
            connected,
            action_count,
            created_by: record.created_by,
            last_connected_at_ms: record.last_connected_at_ms,
            last_error: record.last_error,
            created_at_ms: record.created_at_ms,
            updated_at_ms: record.updated_at_ms,
        }
    }

    pub async fn disconnect_server(&self, server_id: &str) {
        let removed = self.connections.write().await.remove(server_id);
        if let Some(conn) = removed {
            conn.client.shutdown().await;
        }
    }

    pub async fn shutdown_all(&self) {
        let all: Vec<Arc<ConnectedServer>> = self
            .connections
            .write()
            .await
            .drain()
            .map(|(_, c)| c)
            .collect();
        for conn in all {
            conn.client.shutdown().await;
        }
        let mut flows = self.active_oauth.lock().await;
        for (_, handle) in flows.drain() {
            handle.abort();
        }
    }

    /// Resolves merged HTTP headers (static + decrypted Vault auth, refreshing OAuth token if expiring).
    async fn resolve_http_headers(
        &self,
        record: &McpServerRecord,
        base_headers: &BTreeMap<String, String>,
        url: &str,
    ) -> Result<BTreeMap<String, String>, String> {
        let mut merged = base_headers.clone();
        let meta = record.parsed_auth_metadata();
        let mut payload = self
            .load_auth_secret(&record.server_id)?
            .unwrap_or_default();

        match record.auth_kind.as_str() {
            MCP_AUTH_NONE => {}
            MCP_AUTH_BEARER_TOKEN => {
                let tok = payload.bearer_token.as_deref().ok_or_else(|| {
                    format!(
                        "MCP server `{}` requires a Bearer token; call `mcp.authorize` or configure it in Settings -> MCP Servers",
                        record.name
                    )
                })?;
                merged.insert("Authorization".to_owned(), format!("Bearer {tok}"));
            }
            MCP_AUTH_API_KEY => {
                let key = payload.api_key.as_deref().ok_or_else(|| {
                    format!(
                        "MCP server `{}` requires an API key; call `mcp.authorize` or configure it in Settings -> MCP Servers",
                        record.name
                    )
                })?;
                let header_name = meta
                    .header_name
                    .as_deref()
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or("Authorization");
                let prefix = meta.header_prefix.as_deref().unwrap_or("");
                merged.insert(header_name.to_owned(), format!("{prefix}{key}"));
            }
            MCP_AUTH_HEADERS => {
                if payload.headers.is_empty() {
                    return Err(format!(
                        "MCP server `{}` requires custom secret headers; call `mcp.authorize` or configure it in Settings -> MCP Servers",
                        record.name
                    ));
                }
                for (k, v) in &payload.headers {
                    merged.insert(k.clone(), v.clone());
                }
            }
            MCP_AUTH_OAUTH2 => {
                let Some(mut oauth) = payload.oauth.clone() else {
                    return Err(format!(
                        "MCP server `{}` requires OAuth 2.1 authorization; call `mcp.authorize` to request user sign-in",
                        record.name
                    ));
                };
                if oauth.access_token.is_empty() {
                    return Err(format!(
                        "MCP server `{}` is not authorized yet; call `mcp.authorize` to request user sign-in",
                        record.name
                    ));
                }
                let now = Utc::now().timestamp_millis();
                if let Some(exp) = oauth.expires_at_ms {
                    if exp - now <= OAUTH_REFRESH_LEAD_MS {
                        if let (Some(rt), Some(token_ep), Some(cid)) = (
                            oauth.refresh_token.as_deref(),
                            meta.token_endpoint.as_deref(),
                            oauth.client_id.as_deref().or(meta.client_id.as_deref()),
                        ) {
                            match refresh_oauth_token(
                                token_ep,
                                cid,
                                oauth.client_secret.as_deref(),
                                rt,
                                Some(url),
                            )
                            .await
                            {
                                Ok(refreshed) => {
                                    let new_exp = refreshed.expires_at_ms;
                                    oauth = refreshed.clone();
                                    payload.oauth = Some(refreshed);
                                    let _ = self.save_auth_secret(&record.server_id, &payload);
                                    let mut new_meta = meta.clone();
                                    new_meta.expires_at_ms = new_exp;
                                    let meta_json = serde_json::to_string(&new_meta).ok();
                                    let _ = self
                                        .db
                                        .mcp_servers()
                                        .update_auth_state(
                                            &record.server_id,
                                            None,
                                            MCP_AUTH_STATUS_AUTHORIZED,
                                            meta_json.as_deref(),
                                            Some(None),
                                        )
                                        .await;
                                }
                                Err(err) => {
                                    let _ = self
                                        .db
                                        .mcp_servers()
                                        .update_auth_state(
                                            &record.server_id,
                                            None,
                                            MCP_AUTH_STATUS_EXPIRED,
                                            None,
                                            Some(Some(&err)),
                                        )
                                        .await;
                                    return Err(format!(
                                        "OAuth token for MCP server `{}` expired and could not be refreshed ({err}); call `mcp.authorize` to sign in again",
                                        record.name
                                    ));
                                }
                            }
                        } else if exp <= now {
                            let _ = self
                                .db
                                .mcp_servers()
                                .update_auth_state(
                                    &record.server_id,
                                    None,
                                    MCP_AUTH_STATUS_EXPIRED,
                                    None,
                                    Some(Some("OAuth access token expired")),
                                )
                                .await;
                            return Err(format!(
                                "OAuth token for MCP server `{}` expired; call `mcp.authorize` to sign in again",
                                record.name
                            ));
                        }
                    }
                }
                let scheme = if oauth.token_type.trim().is_empty() {
                    "Bearer"
                } else {
                    oauth.token_type.trim()
                };
                merged.insert(
                    "Authorization".to_owned(),
                    format!("{scheme} {}", oauth.access_token),
                );
            }
            _ => {}
        }
        Ok(merged)
    }

    async fn get_or_connect(
        &self,
        record: &McpServerRecord,
        force_reconnect: bool,
    ) -> Result<Arc<ConnectedServer>, String> {
        if !record.enabled {
            return Err(format!("MCP server `{}` is disabled", record.name));
        }
        if force_reconnect {
            self.disconnect_server(&record.server_id).await;
        }
        if let Some(existing) = self
            .connections
            .read()
            .await
            .get(&record.server_id)
            .cloned()
        {
            // For HTTP servers, refresh headers in case OAuth token rotated.
            if let Ok(McpTransportConfig::Http { url, headers }) = record.parsed_transport() {
                let merged = self.resolve_http_headers(record, &headers, &url).await?;
                existing.client.update_http_headers(merged).await;
            }
            return Ok(existing);
        }

        let transport = record.parsed_transport().map_err(|e| e.to_string())?;
        let client_res = match transport {
            McpTransportConfig::Stdio {
                command,
                args,
                cwd,
                mut env,
                secret_env_keys,
            } => {
                if !secret_env_keys.is_empty() {
                    let store = self.require_secret_store()?;
                    for key in &secret_env_keys {
                        match store.get_secret(&mcp_env_vault_key(&record.server_id, key)) {
                            Ok(val) => {
                                env.insert(key.clone(), (*val).clone());
                            }
                            Err(bs_vault::VaultError::SecretNotFound(_)) => {
                                return Err(format!(
                                    "MCP server `{}` is missing required secret env `{key}`; call `mcp.authorize` or set it in Settings -> MCP Servers",
                                    record.name
                                ));
                            }
                            Err(err) => {
                                return Err(format!("could not read secret env `{key}`: {err}"));
                            }
                        }
                    }
                }
                ExternalMcpClient::connect_stdio(StdioClientConfig {
                    command,
                    args,
                    cwd: cwd.map(PathBuf::from),
                    env,
                    timeout: None,
                })
                .await
            }
            McpTransportConfig::Http { url, headers } => {
                let merged = self.resolve_http_headers(record, &headers, &url).await?;
                ExternalMcpClient::connect_http(HttpClientConfig {
                    url,
                    headers: merged,
                    timeout: None,
                })
                .await
            }
        };

        match client_res {
            Ok(client) => {
                let _ = self
                    .db
                    .mcp_servers()
                    .record_connection_result(&record.server_id, None)
                    .await;
                let conn = Arc::new(ConnectedServer {
                    client: Arc::new(client),
                    cached_actions: RwLock::new(None),
                });
                self.connections
                    .write()
                    .await
                    .insert(record.server_id.clone(), Arc::clone(&conn));
                Ok(conn)
            }
            Err(err) => {
                let msg = self.handle_client_error(record, err).await;
                Err(msg)
            }
        }
    }

    async fn handle_client_error(&self, record: &McpServerRecord, err: McpClientError) -> String {
        match err {
            McpClientError::Unauthorized {
                resource_metadata_url,
                message,
                ..
            } => {
                let mut meta = record.parsed_auth_metadata();
                if let Some(rmu) = resource_metadata_url {
                    meta.resource_metadata_url = Some(rmu);
                }
                let meta_json = serde_json::to_string(&meta).ok();
                let next_kind = if record.auth_kind == MCP_AUTH_NONE {
                    Some(MCP_AUTH_OAUTH2)
                } else {
                    None
                };
                let _ = self
                    .db
                    .mcp_servers()
                    .update_auth_state(
                        &record.server_id,
                        next_kind,
                        MCP_AUTH_STATUS_UNAUTHORIZED,
                        meta_json.as_deref(),
                        Some(Some(&message)),
                    )
                    .await;
                self.disconnect_server(&record.server_id).await;
                format!(
                    "MCP server `{}` requires authorization ({message}). Call `mcp.authorize` to request user authorization.",
                    record.name
                )
            }
            other => {
                let msg = other.to_string();
                let _ = self
                    .db
                    .mcp_servers()
                    .record_connection_result(&record.server_id, Some(&msg))
                    .await;
                // Drop stale stdio connection on transport failure so next attempt respawns cleanly.
                if matches!(other, McpClientError::Transport(_)) {
                    self.disconnect_server(&record.server_id).await;
                }
                msg
            }
        }
    }

    /// Connects to a server (by `server_id`) and returns its tools, resources, and prompts.
    pub async fn inspect_server_actions(
        &self,
        server_id: &str,
        refresh: bool,
    ) -> Result<McpServerActionsView, String> {
        let record = self
            .db
            .mcp_servers()
            .get_server(server_id)
            .await
            .map_err(|e| e.to_string())?
            .ok_or_else(|| format!("MCP server `{server_id}` not found"))?;
        self.inspect_record_actions(&record, refresh).await
    }

    async fn inspect_record_actions(
        &self,
        record: &McpServerRecord,
        refresh: bool,
    ) -> Result<McpServerActionsView, String> {
        let conn = self.get_or_connect(record, refresh).await?;
        if !refresh {
            if let Some(cached) = conn.cached_actions.read().await.clone() {
                return Ok(McpServerActionsView {
                    server_id: record.server_id.clone(),
                    name: record.name.clone(),
                    display_name: record.display_name.clone(),
                    scope: record.scope.clone(),
                    capabilities: conn.client.capabilities().clone(),
                    actions: cached,
                });
            }
        }
        let actions = match conn.client.list_all_actions().await {
            Ok(a) => a,
            Err(err) => return Err(self.handle_client_error(record, err).await),
        };
        *conn.cached_actions.write().await = Some(actions.clone());
        Ok(McpServerActionsView {
            server_id: record.server_id.clone(),
            name: record.name.clone(),
            display_name: record.display_name.clone(),
            scope: record.scope.clone(),
            capabilities: conn.client.capabilities().clone(),
            actions,
        })
    }

    /// Executes an action (`tool`, `resource`, or `prompt`) on `record`.
    pub async fn execute_action(
        &self,
        record: &McpServerRecord,
        kind: &str,
        action: &str,
        arguments: Value,
    ) -> Result<Value, String> {
        let conn = self.get_or_connect(record, false).await?;
        let res = match kind {
            "tool" => conn.client.call_tool(action, arguments).await,
            "resource" => conn.client.read_resource(action).await,
            "prompt" => {
                let args = if arguments.is_null() {
                    None
                } else {
                    Some(arguments)
                };
                conn.client.get_prompt(action, args).await
            }
            other => {
                return Err(format!(
                    "unsupported MCP action kind `{other}` (use `tool`, `resource`, or `prompt`)"
                ));
            }
        };
        match res {
            Ok(val) => Ok(val),
            Err(err) => Err(self.handle_client_error(record, err).await),
        }
    }

    // --- Bot approval request helpers ---

    pub async fn list_pending_requests(&self) -> Result<Vec<McpRequestView>, String> {
        let rows = self
            .db
            .mcp_servers()
            .list_pending_requests()
            .await
            .map_err(|e| e.to_string())?;
        Ok(rows.into_iter().map(McpRequestView::from).collect())
    }

    pub async fn list_recent_requests(&self, limit: usize) -> Result<Vec<McpRequestView>, String> {
        let rows = self
            .db
            .mcp_servers()
            .list_recent_requests(limit)
            .await
            .map_err(|e| e.to_string())?;
        Ok(rows.into_iter().map(McpRequestView::from).collect())
    }

    /// Approves a pending bot MCP management or authorization request.
    pub async fn approve_request(
        &self,
        request_id: &str,
        auth_input: Option<SetMcpAuthInput>,
        user_note: Option<String>,
        actor: &str,
    ) -> Result<McpRequestView, String> {
        let req = self
            .db
            .mcp_servers()
            .get_request(request_id)
            .await
            .map_err(|e| e.to_string())?
            .ok_or_else(|| format!("MCP request `{request_id}` not found"))?;
        if req.status != MCP_REQ_STATUS_PENDING {
            return Err(format!(
                "MCP request `{request_id}` is already {}",
                req.status
            ));
        }
        ensure_not_swarm_own_mcp_ref(&req.server_name)?;
        if let Some(ref sid) = req.server_id {
            ensure_not_swarm_own_mcp_ref(sid)?;
        }

        let target_server_id = match req.kind.as_str() {
            MCP_REQ_KIND_CREATE => {
                let input: UpsertMcpServerInput = serde_json::from_str(&req.payload_json)
                    .map_err(|e| format!("invalid proposed MCP server payload: {e}"))?;
                let created = self.upsert_server(input, actor).await?;
                if let Some(auth) = auth_input {
                    let _ = self
                        .set_server_auth_inner(&created.server_id, auth, actor, false)
                        .await?;
                }
                created.server_id
            }
            MCP_REQ_KIND_UPDATE => {
                let sid = req
                    .server_id
                    .clone()
                    .ok_or_else(|| "update request is missing `server_id`".to_owned())?;
                let existing = self
                    .db
                    .mcp_servers()
                    .get_server(&sid)
                    .await
                    .map_err(|e| e.to_string())?
                    .ok_or_else(|| format!("MCP server `{sid}` no longer exists"))?;
                ensure_not_swarm_own_record(&existing)?;
                let mut payload: McpUpdateRequestPayload = serde_json::from_str(&req.payload_json)
                    .map_err(|e| format!("invalid MCP update payload: {e}"))?;
                payload.proposed.server_id = Some(sid.clone());
                let updated = self.upsert_server(payload.proposed, actor).await?;
                if let Some(auth) = auth_input {
                    let _ = self
                        .set_server_auth_inner(&updated.server_id, auth, actor, false)
                        .await?;
                }
                updated.server_id
            }
            MCP_REQ_KIND_SET_ENABLED => {
                let sid = req
                    .server_id
                    .clone()
                    .ok_or_else(|| "set_enabled request is missing `server_id`".to_owned())?;
                let existing = self
                    .db
                    .mcp_servers()
                    .get_server(&sid)
                    .await
                    .map_err(|e| e.to_string())?
                    .ok_or_else(|| format!("MCP server `{sid}` no longer exists"))?;
                ensure_not_swarm_own_record(&existing)?;
                let payload: McpSetEnabledRequestPayload = serde_json::from_str(&req.payload_json)
                    .map_err(|e| format!("invalid MCP set_enabled payload: {e}"))?;
                self.set_enabled(&sid, payload.enabled, actor).await?;
                sid
            }
            MCP_REQ_KIND_DELETE => {
                let sid = req
                    .server_id
                    .clone()
                    .ok_or_else(|| "delete request is missing `server_id`".to_owned())?;
                let existing = self
                    .db
                    .mcp_servers()
                    .get_server(&sid)
                    .await
                    .map_err(|e| e.to_string())?
                    .ok_or_else(|| format!("MCP server `{sid}` no longer exists"))?;
                ensure_not_swarm_own_record(&existing)?;
                self.delete_server(&sid, actor).await?;
                sid
            }
            MCP_REQ_KIND_REVOKE_AUTH => {
                let sid = req
                    .server_id
                    .clone()
                    .ok_or_else(|| "revoke_auth request is missing `server_id`".to_owned())?;
                let existing = self
                    .db
                    .mcp_servers()
                    .get_server(&sid)
                    .await
                    .map_err(|e| e.to_string())?
                    .ok_or_else(|| format!("MCP server `{sid}` no longer exists"))?;
                ensure_not_swarm_own_record(&existing)?;
                self.revoke_server_auth(&sid, actor).await?;
                sid
            }
            MCP_REQ_KIND_AUTHORIZE => {
                let sid = req
                    .server_id
                    .clone()
                    .ok_or_else(|| "authorize request is missing `server_id`".to_owned())?;
                let srv = self
                    .db
                    .mcp_servers()
                    .get_server(&sid)
                    .await
                    .map_err(|e| e.to_string())?
                    .ok_or_else(|| format!("MCP server `{sid}` no longer exists"))?;
                ensure_not_swarm_own_record(&srv)?;
                if let Some(auth) = auth_input {
                    let _ = self.set_server_auth_inner(&sid, auth, actor, false).await?;
                } else if srv.auth_kind != MCP_AUTH_NONE
                    && srv.auth_status != MCP_AUTH_STATUS_AUTHORIZED
                {
                    return Err(
                        "provide credentials or complete OAuth sign-in before approving authorization"
                            .to_owned(),
                    );
                }
                sid
            }
            other => return Err(format!("unknown MCP request kind `{other}`")),
        };

        self.db
            .mcp_servers()
            .resolve_request(
                request_id,
                MCP_REQ_STATUS_APPROVED,
                Some(&target_server_id),
                user_note.as_deref(),
            )
            .await
            .map_err(|e| e.to_string())?;
        self.audit(
            actor,
            "mcp.request.approve",
            request_id,
            "approved",
            json!({
                "kind": req.kind,
                "server_id": target_server_id,
                "server_name": req.server_name,
                "scope": req.scope,
            }),
        )
        .await;

        let updated = self
            .db
            .mcp_servers()
            .get_request(request_id)
            .await
            .map_err(|e| e.to_string())?
            .ok_or_else(|| format!("MCP request `{request_id}` not found"))?;
        self.notify_request_resolved(&updated).await;
        Ok(McpRequestView::from(updated))
    }

    pub async fn deny_request(
        &self,
        request_id: &str,
        user_note: Option<String>,
        actor: &str,
    ) -> Result<McpRequestView, String> {
        let req = self
            .db
            .mcp_servers()
            .get_request(request_id)
            .await
            .map_err(|e| e.to_string())?
            .ok_or_else(|| format!("MCP request `{request_id}` not found"))?;
        if req.status != MCP_REQ_STATUS_PENDING {
            return Err(format!(
                "MCP request `{request_id}` is already {}",
                req.status
            ));
        }
        self.db
            .mcp_servers()
            .resolve_request(
                request_id,
                MCP_REQ_STATUS_DENIED,
                None,
                user_note.as_deref(),
            )
            .await
            .map_err(|e| e.to_string())?;
        self.audit(
            actor,
            "mcp.request.deny",
            request_id,
            "denied",
            json!({
                "kind": req.kind,
                "server_name": req.server_name,
                "scope": req.scope,
                "user_note": user_note,
            }),
        )
        .await;
        let updated = self
            .db
            .mcp_servers()
            .get_request(request_id)
            .await
            .map_err(|e| e.to_string())?
            .ok_or_else(|| format!("MCP request `{request_id}` not found"))?;
        self.notify_request_resolved(&updated).await;
        Ok(McpRequestView::from(updated))
    }

    /// Resolves `request_id` (if still pending) and wakes any synchronous waiter or the
    /// originating chat session.
    async fn resolve_and_notify_request(
        &self,
        request_id: &str,
        status: &str,
        server_id: Option<&str>,
        user_note: Option<&str>,
    ) {
        let Ok(true) = self
            .db
            .mcp_servers()
            .resolve_request(request_id, status, server_id, user_note)
            .await
        else {
            return;
        };
        if let Ok(Some(updated)) = self.db.mcp_servers().get_request(request_id).await {
            self.notify_request_resolved(&updated).await;
        }
    }

    /// Resolves `explicit_request_id` (if any) and every other pending `authorize` request
    /// targeting `server_id`, waking each waiter or originating chat session.
    async fn resolve_pending_authorize_requests_for_server(
        &self,
        server_id: &str,
        explicit_request_id: Option<&str>,
        status: &str,
        user_note: Option<&str>,
    ) {
        let mut to_resolve: Vec<String> = Vec::new();
        if let Some(req_id) = explicit_request_id {
            to_resolve.push(req_id.to_owned());
        }
        if let Ok(pending) = self.db.mcp_servers().list_pending_requests().await {
            for req in pending {
                if req.kind == MCP_REQ_KIND_AUTHORIZE
                    && req.server_id.as_deref() == Some(server_id)
                    && !to_resolve.iter().any(|id| id == &req.request_id)
                {
                    to_resolve.push(req.request_id);
                }
            }
        }
        for req_id in to_resolve {
            self.resolve_and_notify_request(&req_id, status, Some(server_id), user_note)
                .await;
        }
    }

    /// Wakes an active synchronous waiter for `req`, or — when the tool call already timed out
    /// and returned `pending` — queues a notice turn on the originating chat session so the Bot
    /// resumes automatically.
    async fn notify_request_resolved(&self, req: &McpServerRequestRecord) {
        self.request_notify.notify_waiters();
        let has_active_waiter = self.active_waiters.lock().await.contains(&req.request_id);
        if has_active_waiter {
            return;
        }
        let Some(scheduler) = self.scheduler() else {
            return;
        };
        let session_id = SessionId::new(req.session_id.clone());
        let chat_id = match self.db.sessions().get_session(&session_id).await {
            Ok(Some(rec)) if rec.kind == SessionKind::Chat => rec.session_id,
            Ok(Some(rec)) => match rec.origin_session_id {
                Some(origin) => origin,
                None => return,
            },
            _ => return,
        };
        let origin = ChatTurnOrigin::McpRequest {
            request_id: req.request_id.clone(),
        };
        let prompt = mcp_request_callback_prompt(req);
        match scheduler
            .deliver_notice_turn(&chat_id, origin, prompt)
            .await
        {
            Ok(true) => {
                tracing::info!(
                    request_id = %req.request_id,
                    session_id = %chat_id,
                    status = %req.status,
                    "MCP request outcome delivered to chat session"
                );
            }
            Ok(false) => {}
            Err(err) => {
                tracing::warn!(
                    request_id = %req.request_id,
                    session_id = %chat_id,
                    error = %err,
                    "could not wake chat session with MCP request outcome"
                );
            }
        }
    }

    async fn wait_for_request_resolution(
        &self,
        request_id: &str,
        cancel: Option<CancellationToken>,
        wait: Duration,
    ) -> Result<McpServerRequestRecord, String> {
        self.active_waiters
            .lock()
            .await
            .insert(request_id.to_owned());
        let res = self
            .wait_for_request_resolution_inner(request_id, cancel, wait)
            .await;
        // Remove from `active_waiters` BEFORE the final DB check so no resolution racing with
        // the deadline can skip both the waiter and `deliver_notice_turn`.
        self.active_waiters.lock().await.remove(request_id);
        match res {
            Ok(rec) if rec.status == MCP_REQ_STATUS_PENDING => self
                .db
                .mcp_servers()
                .get_request(request_id)
                .await
                .map_err(|e| e.to_string())?
                .ok_or_else(|| format!("MCP request `{request_id}` disappeared")),
            other => other,
        }
    }

    async fn wait_for_request_resolution_inner(
        &self,
        request_id: &str,
        cancel: Option<CancellationToken>,
        wait: Duration,
    ) -> Result<McpServerRequestRecord, String> {
        let deadline = tokio::time::Instant::now() + wait;
        loop {
            let notified = self.request_notify.notified();
            let rec = self
                .db
                .mcp_servers()
                .get_request(request_id)
                .await
                .map_err(|e| e.to_string())?
                .ok_or_else(|| format!("MCP request `{request_id}` disappeared"))?;
            if rec.status != MCP_REQ_STATUS_PENDING {
                return Ok(rec);
            }
            let now = tokio::time::Instant::now();
            if now >= deadline {
                return Ok(rec);
            }
            let sleep_for = (deadline - now).min(MCP_REQUEST_POLL_INTERVAL);
            if let Some(ref token) = cancel {
                if token.is_cancelled() {
                    let _ = self
                        .db
                        .mcp_servers()
                        .expire_pending_for_session(&rec.session_id)
                        .await;
                    return self
                        .db
                        .mcp_servers()
                        .get_request(request_id)
                        .await
                        .map_err(|e| e.to_string())?
                        .ok_or_else(|| format!("MCP request `{request_id}` disappeared"));
                }
                tokio::select! {
                    _ = token.cancelled() => continue,
                    _ = notified => {}
                    _ = tokio::time::sleep(sleep_for) => {}
                }
            } else {
                tokio::select! {
                    _ = notified => {}
                    _ = tokio::time::sleep(sleep_for) => {}
                }
            }
        }
    }
}

/// First words of the callback notice turn that wakes a chat when a pending MCP request resolves
/// after the synchronous tool wait returned `pending`.
pub const MCP_REQUEST_CALLBACK_MARKER: &str = "[MCP server]";

/// Builds the system notice prompt delivered to the Bot's chat when `req` resolves asynchronously.
pub fn mcp_request_callback_prompt(req: &McpServerRequestRecord) -> String {
    let name = &req.server_name;
    let id_suffix = req
        .server_id
        .as_deref()
        .map(|id| format!(" (`{id}`)"))
        .unwrap_or_default();
    let note_suffix = req
        .user_note
        .as_deref()
        .map(str::trim)
        .filter(|n| !n.is_empty())
        .map(|n| format!(" Note: {n}"))
        .unwrap_or_default();

    if req.status == MCP_REQ_STATUS_APPROVED {
        match req.kind.as_str() {
            MCP_REQ_KIND_AUTHORIZE => format!(
                "{MCP_REQUEST_CALLBACK_MARKER} The user completed authorization for MCP server `{name}`{id_suffix} (request `{}`). You can call `mcp.list_actions` and `mcp.call` on `{name}` now. Continue where you left off and tell the user.{note_suffix}",
                req.request_id
            ),
            MCP_REQ_KIND_CREATE => format!(
                "{MCP_REQUEST_CALLBACK_MARKER} The user approved creating MCP server `{name}`{id_suffix} (scope: `{}`, request `{}`). Continue where you left off (inspect its actions or request authorization if needed) and tell the user.{note_suffix}",
                req.scope, req.request_id
            ),
            MCP_REQ_KIND_UPDATE => format!(
                "{MCP_REQUEST_CALLBACK_MARKER} The user approved updating MCP server `{name}`{id_suffix} (request `{}`). Continue where you left off and tell the user.{note_suffix}",
                req.request_id
            ),
            MCP_REQ_KIND_SET_ENABLED => {
                let enabled = serde_json::from_str::<Value>(&req.payload_json)
                    .ok()
                    .and_then(|v| v.get("enabled").and_then(Value::as_bool));
                let verb = match enabled {
                    Some(true) => "enabling",
                    Some(false) => "disabling",
                    None => "toggling",
                };
                format!(
                    "{MCP_REQUEST_CALLBACK_MARKER} The user approved {verb} MCP server `{name}`{id_suffix} (request `{}`). Continue where you left off and tell the user.{note_suffix}",
                    req.request_id
                )
            }
            MCP_REQ_KIND_DELETE => format!(
                "{MCP_REQUEST_CALLBACK_MARKER} The user approved deleting MCP server `{name}`{id_suffix} (request `{}`). Tell the user it has been removed.{note_suffix}",
                req.request_id
            ),
            MCP_REQ_KIND_REVOKE_AUTH => format!(
                "{MCP_REQUEST_CALLBACK_MARKER} The user approved revoking stored credentials for MCP server `{name}`{id_suffix} (request `{}`). Tell the user.{note_suffix}",
                req.request_id
            ),
            _ => format!(
                "{MCP_REQUEST_CALLBACK_MARKER} The user approved your `{}` request for MCP server `{name}`{id_suffix} (request `{}`). Continue where you left off and tell the user.{note_suffix}",
                req.kind, req.request_id
            ),
        }
    } else {
        format!(
            "{MCP_REQUEST_CALLBACK_MARKER} Your `{}` request for MCP server `{name}`{id_suffix} (request `{}`) ended with status `{}`.{note_suffix} Tell the user and adjust accordingly.",
            req.kind, req.request_id, req.status
        )
    }
}

// ============================================================================
// Core MCP `mcp.*` tool dispatch
// ============================================================================

fn deserialize_some<'de, T, D>(deserializer: D) -> std::result::Result<Option<T>, D::Error>
where
    T: Deserialize<'de>,
    D: serde::Deserializer<'de>,
{
    Deserialize::deserialize(deserializer).map(Some)
}

#[derive(Debug, Default, Deserialize)]
struct ListServersArgs {
    #[serde(default)]
    scope: Option<String>,
    #[serde(default)]
    bot_id: Option<String>,
    #[serde(default)]
    project_id: Option<String>,
    #[serde(default)]
    include_disabled: Option<bool>,
}

#[derive(Debug, Default, Deserialize)]
struct ListActionsArgs {
    #[serde(default)]
    server: Option<String>,
    #[serde(default)]
    refresh: bool,
}

#[derive(Debug, Deserialize)]
struct CallActionArgs {
    server: String,
    action: String,
    #[serde(default = "default_kind_tool")]
    kind: String,
    #[serde(default)]
    arguments: Value,
}

fn default_kind_tool() -> String {
    "tool".to_owned()
}

#[derive(Debug, Deserialize)]
struct CreateServerArgs {
    name: String,
    #[serde(default)]
    display_name: Option<String>,
    #[serde(default)]
    description: Option<String>,
    #[serde(default = "default_bot_scope")]
    scope: String,
    #[serde(default)]
    project_id: Option<String>,
    #[serde(default)]
    bot_id: Option<String>,
    transport: String,
    #[serde(default)]
    url: Option<String>,
    #[serde(default)]
    headers: BTreeMap<String, String>,
    #[serde(default)]
    command: Option<String>,
    #[serde(default)]
    args: Vec<String>,
    #[serde(default)]
    cwd: Option<String>,
    #[serde(default)]
    env: BTreeMap<String, String>,
    #[serde(default)]
    secret_env_keys: Vec<String>,
    #[serde(default = "default_auth_none")]
    auth_kind: String,
    #[serde(default)]
    auth_header_name: Option<String>,
    #[serde(default)]
    oauth_scopes: Vec<String>,
    reason: String,
}

#[derive(Debug, Deserialize)]
struct UpdateServerArgs {
    server: String,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    display_name: Option<String>,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    scope: Option<String>,
    #[serde(default)]
    project_id: Option<String>,
    #[serde(default)]
    bot_id: Option<String>,
    #[serde(default)]
    transport: Option<String>,
    #[serde(default)]
    url: Option<String>,
    #[serde(default)]
    headers: Option<BTreeMap<String, String>>,
    #[serde(default)]
    command: Option<String>,
    #[serde(default)]
    args: Option<Vec<String>>,
    #[serde(default, deserialize_with = "deserialize_some")]
    cwd: Option<Option<String>>,
    #[serde(default)]
    env: Option<BTreeMap<String, String>>,
    #[serde(default)]
    secret_env_keys: Option<Vec<String>>,
    #[serde(default)]
    auth_kind: Option<String>,
    #[serde(default, deserialize_with = "deserialize_some")]
    auth_header_name: Option<Option<String>>,
    #[serde(default)]
    oauth_scopes: Option<Vec<String>>,
    #[serde(default)]
    enabled: Option<bool>,
    reason: String,
}

#[derive(Debug, Deserialize)]
struct SetEnabledArgs {
    server: String,
    enabled: bool,
    reason: String,
}

#[derive(Debug, Deserialize)]
struct DeleteServerArgs {
    server: String,
    reason: String,
}

#[derive(Debug, Deserialize)]
struct RevokeAuthArgs {
    server: String,
    reason: String,
}

fn default_bot_scope() -> String {
    MCP_SCOPE_BOT.to_owned()
}

#[derive(Debug, Deserialize)]
struct AuthorizeServerArgs {
    server: String,
    reason: String,
    #[serde(default)]
    scopes: Vec<String>,
}

#[derive(Debug, Deserialize)]
struct RequestStatusArgs {
    request_id: String,
}

fn check_policy(
    shared: &RuntimeShared,
    principal: &McpSessionPrincipal,
    action: PolicyAction,
) -> Result<(), CallToolResult> {
    match shared
        .policy_gate
        .check(&principal.to_policy_context(), &action)
    {
        PolicyDecision::Allow => Ok(()),
        PolicyDecision::Deny { reason } => Err(fail(format!("policy denied: {reason}"))),
        PolicyDecision::RequireUserApproval { prompt } => {
            Err(fail(format!("user approval required: {prompt}")))
        }
    }
}

/// Verifies both the session principal AND the stored trusted Bot manifest agree the caller is
/// the swarm's coordinator (Crewmate).
async fn is_verified_coordinator(
    shared: &RuntimeShared,
    principal: &McpSessionPrincipal,
) -> Result<bool, CallToolResult> {
    if !principal.coordinator {
        return Ok(false);
    }
    let Some(bot_id) = &principal.bot_id else {
        return Ok(false);
    };
    let rec = shared
        .db
        .bots()
        .find_bot(principal.project_id.as_ref(), bot_id)
        .await
        .map_err(fail)?;
    Ok(rec.is_some_and(|b| b.manifest.coordinator && b.trust_status == StoredTrustStatus::Trusted))
}

async fn require_coordinator(
    shared: &RuntimeShared,
    principal: &McpSessionPrincipal,
    action_desc: &str,
) -> Result<(), CallToolResult> {
    if !is_verified_coordinator(shared, principal).await? {
        return Err(fail(format!(
            "only the coordinator Bot (Crewmate) may {action_desc}"
        )));
    }
    Ok(())
}

async fn ensure_project_exists(
    shared: &RuntimeShared,
    project_id: &str,
) -> Result<String, CallToolResult> {
    let pid = project_id.trim();
    if pid.is_empty() {
        return Err(fail("`project_id` must not be empty"));
    }
    let exists = shared
        .db
        .projects()
        .get_project(&ProjectId::new(pid))
        .await
        .map_err(fail)?
        .is_some();
    if !exists {
        return Err(fail(format!("Project `{pid}` does not exist on this node")));
    }
    Ok(pid.to_owned())
}

async fn ensure_bot_exists(shared: &RuntimeShared, bot_id: &str) -> Result<String, CallToolResult> {
    let bid = bot_id.trim();
    if bid.is_empty() {
        return Err(fail("`bot_id` must not be empty"));
    }
    let target = BotId::new(bid);
    let bots = shared.db.bots().list_all_bots().await.map_err(fail)?;
    if !bots.iter().any(|b| b.bot_id == target) {
        return Err(fail(format!("Bot `{bid}` does not exist on this node")));
    }
    Ok(bid.to_owned())
}

/// Resolves an existing managed MCP server across the entire node for the coordinator,
/// rejecting Bot Swarm's own Core MCP server and flagging ambiguous names across scopes.
async fn resolve_coordinator_server(
    shared: &RuntimeShared,
    server_ref: &str,
) -> Result<McpServerRecord, CallToolResult> {
    ensure_not_swarm_own_mcp_ref(server_ref).map_err(fail)?;
    let needle = server_ref.trim();
    if needle.is_empty() {
        return Err(fail("`server` must not be empty"));
    }
    let all = shared
        .db
        .mcp_servers()
        .list_all_servers()
        .await
        .map_err(fail)?;
    if let Some(exact) = all.iter().find(|s| s.server_id == needle) {
        ensure_not_swarm_own_record(exact).map_err(fail)?;
        return Ok(exact.clone());
    }
    let lower = needle.to_ascii_lowercase();
    let matches: Vec<McpServerRecord> = all.into_iter().filter(|s| s.name == lower).collect();
    match matches.len() {
        0 => Err(fail(format!(
            "MCP server `{server_ref}` not found (check `mcp.list_servers`)"
        ))),
        1 => {
            let rec = matches.into_iter().next().expect("checked len == 1");
            ensure_not_swarm_own_record(&rec).map_err(fail)?;
            Ok(rec)
        }
        _ => {
            let choices: Vec<String> = matches
                .iter()
                .map(|m| {
                    let target = match m.scope.as_str() {
                        "project" => format!("project:{}", m.project_id.as_deref().unwrap_or("?")),
                        "bot" => format!("bot:{}", m.bot_id.as_deref().unwrap_or("?")),
                        other => other.to_owned(),
                    };
                    format!("`{}` ({target})", m.server_id)
                })
                .collect();
            Err(fail(format!(
                "multiple MCP servers are named `{server_ref}` across scopes: {}; pass the exact `server_id`",
                choices.join(", ")
            )))
        }
    }
}

fn scope_display(scope: &str, project_id: Option<&str>, bot_id: Option<&str>) -> String {
    match scope {
        "project" => format!("project({})", project_id.unwrap_or("?")),
        "bot" => format!("bot({})", bot_id.unwrap_or("?")),
        other => other.to_owned(),
    }
}

/// Dispatches any reserved `mcp.*` Core MCP tool call on behalf of a Bot session.
pub(crate) async fn handle_mcp_tool(
    shared: &Arc<RuntimeShared>,
    principal: &McpSessionPrincipal,
    tool_name: &str,
    arguments: Value,
) -> Result<CallToolResult, CallToolResult> {
    let mgr = &shared.mcp_servers;
    let bot_id = principal.bot_id.as_ref().map(|b| b.as_str());
    let project_id = principal.project_id.as_ref().map(|p| p.as_str());
    let is_coord = is_verified_coordinator(shared, principal).await?;

    let res = match tool_name {
        TOOL_MCP_LIST_SERVERS => {
            let args: ListServersArgs = parse_args(arguments)?;
            if let Some(ref s) = args.scope {
                McpServerScope::parse(s).map_err(fail)?;
            }
            if is_coord {
                let include_disabled = args.include_disabled.unwrap_or(true);
                let mut servers = mgr.list_all_servers().await.map_err(fail)?;
                if !include_disabled {
                    servers.retain(|s| s.enabled);
                }
                if let Some(ref sf) = args.scope {
                    let sf = sf.trim().to_ascii_lowercase();
                    servers.retain(|s| s.scope == sf);
                }
                if let Some(bid) = args
                    .bot_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    servers.retain(|s| s.bot_id.as_deref() == Some(bid));
                }
                if let Some(pid) = args
                    .project_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    servers.retain(|s| s.project_id.as_deref() == Some(pid));
                }
                json_result(&json!({ "servers": servers }))
            } else {
                if let Some(req_bid) = args
                    .bot_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    if bot_id != Some(req_bid) {
                        return Err(fail(
                            "only the coordinator Bot (Crewmate) may list MCP servers of another Bot",
                        ));
                    }
                }
                if let Some(req_pid) = args
                    .project_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    if project_id != Some(req_pid) {
                        return Err(fail(
                            "only the coordinator Bot (Crewmate) may list MCP servers of another Project",
                        ));
                    }
                }
                let servers = mgr
                    .list_visible_servers(
                        bot_id,
                        project_id,
                        args.scope.as_deref(),
                        args.include_disabled.unwrap_or(false),
                    )
                    .await
                    .map_err(fail)?;
                json_result(&json!({ "servers": servers }))
            }
        }
        TOOL_MCP_LIST_ACTIONS => {
            let args: ListActionsArgs = parse_args(arguments)?;
            if let Some(server_ref) = args.server.as_deref().filter(|s| !s.trim().is_empty()) {
                if is_reserved_swarm_mcp_name(server_ref) {
                    return Err(fail(
                        "Bot Swarm's built-in Core MCP server is already connected directly to your session; call its tools directly",
                    ));
                }
                let record = if is_coord {
                    resolve_coordinator_server(shared, server_ref).await?
                } else {
                    shared
                        .db
                        .mcp_servers()
                        .resolve_visible_server(server_ref, bot_id, project_id)
                        .await
                        .map_err(fail)?
                        .ok_or_else(|| {
                            fail(format!(
                                "MCP server `{server_ref}` not found in your scope (check `mcp.list_servers`)"
                            ))
                        })?
                };
                let view = mgr
                    .inspect_record_actions(&record, args.refresh)
                    .await
                    .map_err(fail)?;
                json_result(&serde_json::to_value(&view).map_err(fail)?)
            } else {
                let visible = shared
                    .db
                    .mcp_servers()
                    .list_visible_servers(bot_id, project_id)
                    .await
                    .map_err(fail)?;
                let mut results = Vec::new();
                let mut errors = Vec::new();
                for rec in visible.into_iter().filter(|r| r.enabled) {
                    match mgr.inspect_record_actions(&rec, args.refresh).await {
                        Ok(view) => results.push(view),
                        Err(err) => errors.push(json!({
                            "server_id": rec.server_id,
                            "name": rec.name,
                            "scope": rec.scope,
                            "error": err,
                        })),
                    }
                }
                json_result(&json!({ "servers": results, "errors": errors }))
            }
        }
        TOOL_MCP_CALL => {
            let args: CallActionArgs = parse_args(arguments)?;
            if is_reserved_swarm_mcp_name(&args.server) {
                return Err(fail(
                    "Bot Swarm's built-in Core MCP server is already connected directly to your session; call its tools directly",
                ));
            }
            let record = shared
                .db
                .mcp_servers()
                .resolve_visible_server(&args.server, bot_id, project_id)
                .await
                .map_err(fail)?
                .ok_or_else(|| {
                    fail(format!(
                        "MCP server `{}` not found in your scope (check `mcp.list_servers`)",
                        args.server
                    ))
                })?;
            check_policy(
                shared,
                principal,
                PolicyAction::McpServerCall {
                    server_id: record.server_id.clone(),
                    server_name: record.name.clone(),
                    action_kind: args.kind.clone(),
                    action_name: args.action.clone(),
                },
            )?;
            let actor = bot_id
                .map(|b| format!("bot:{b}"))
                .unwrap_or_else(|| format!("session:{}", principal.session_id));
            let result = mgr
                .execute_action(&record, &args.kind, &args.action, args.arguments)
                .await
                .map_err(fail)?;
            mgr.audit(
                &actor,
                "mcp.action.call",
                &format!("{}:{}", record.name, args.action),
                "allow",
                json!({
                    "server_id": record.server_id,
                    "scope": record.scope,
                    "kind": args.kind,
                    "action": args.action,
                }),
            )
            .await;
            json_result(&json!({
                "server_id": record.server_id,
                "server": record.name,
                "kind": args.kind,
                "action": args.action,
                "result": result,
            }))
        }
        TOOL_MCP_CREATE_SERVER => {
            let args: CreateServerArgs = parse_args(arguments)?;
            if !matches!(
                principal.trigger_provenance,
                TriggerProvenance::UserInteractive
            ) {
                return Err(fail(
                    "only interactive user-started sessions may request creating a new MCP server",
                ));
            }
            ensure_not_swarm_own_mcp_ref(&args.name).map_err(fail)?;
            let name = validate_mcp_server_name(&args.name).map_err(fail)?;
            let scope = McpServerScope::parse(&args.scope).map_err(fail)?;
            let requested_project = args
                .project_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let requested_bot = args
                .bot_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty());

            let (req_project_id, req_bot_id) = match scope {
                McpServerScope::Global => {
                    if requested_project.is_some() || requested_bot.is_some() {
                        return Err(fail(
                            "`global`-scoped MCP servers must not specify `project_id` or `bot_id`",
                        ));
                    }
                    (None, None)
                }
                McpServerScope::Project => {
                    if requested_bot.is_some() {
                        return Err(fail(
                            "`project`-scoped MCP servers must not specify `bot_id`",
                        ));
                    }
                    let pid = match requested_project {
                        Some(target) if project_id != Some(target) => {
                            require_coordinator(
                                shared,
                                principal,
                                "create MCP servers for another Project",
                            )
                            .await?;
                            ensure_project_exists(shared, target).await?
                        }
                        Some(target) => target.to_owned(),
                        None => project_id
                            .ok_or_else(|| {
                                fail(
                                    "cannot create a `project`-scoped MCP server outside a Project (coordinator may pass `project_id`)",
                                )
                            })?
                            .to_owned(),
                    };
                    (Some(pid), None)
                }
                McpServerScope::Bot => {
                    if requested_project.is_some() {
                        return Err(fail(
                            "`bot`-scoped MCP servers must not specify `project_id`",
                        ));
                    }
                    let bid = match requested_bot {
                        Some(target) if bot_id != Some(target) => {
                            require_coordinator(
                                shared,
                                principal,
                                "create MCP servers for another Bot",
                            )
                            .await?;
                            ensure_bot_exists(shared, target).await?
                        }
                        Some(target) => target.to_owned(),
                        None => bot_id
                            .ok_or_else(|| {
                                fail(
                                    "cannot create a `bot`-scoped MCP server in a session without a Bot",
                                )
                            })?
                            .to_owned(),
                    };
                    (None, Some(bid))
                }
            };
            let transport = match args.transport.trim().to_ascii_lowercase().as_str() {
                MCP_TRANSPORT_HTTP => {
                    let url = args
                        .url
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .ok_or_else(|| fail("transport `http` requires `url`"))?;
                    validate_http_mcp_url(url).map_err(fail)?;
                    McpTransportConfig::Http {
                        url: url.to_owned(),
                        headers: args.headers,
                    }
                }
                MCP_TRANSPORT_STDIO => {
                    let command = args
                        .command
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .ok_or_else(|| fail("transport `stdio` requires `command`"))?;
                    McpTransportConfig::Stdio {
                        command: command.to_owned(),
                        args: args.args,
                        cwd: args.cwd.filter(|s| !s.trim().is_empty()),
                        env: args.env,
                        secret_env_keys: args.secret_env_keys,
                    }
                }
                other => {
                    return Err(fail(format!(
                        "unsupported transport `{other}` (use `http` or `stdio`)"
                    )));
                }
            };
            validate_mcp_transport_not_swarm_own(&transport).map_err(fail)?;
            let auth_kind = validate_mcp_auth_kind(&args.auth_kind).map_err(fail)?;
            check_policy(
                shared,
                principal,
                PolicyAction::McpServerManage {
                    operation: "create".to_owned(),
                    server_name: name.clone(),
                    scope: scope.as_str().to_owned(),
                },
            )?;

            let proposed = UpsertMcpServerInput {
                server_id: None,
                name: name.clone(),
                display_name: args.display_name,
                description: args.description,
                scope: scope.as_str().to_owned(),
                project_id: req_project_id,
                bot_id: req_bot_id,
                transport,
                auth_kind: auth_kind.to_owned(),
                auth_metadata: McpAuthMetadata {
                    header_name: args.auth_header_name,
                    scopes: args.oauth_scopes,
                    ..McpAuthMetadata::default()
                },
                enabled: true,
            };
            let req_id = new_mcp_request_id();
            let record = McpServerRequestRecord {
                request_id: req_id.clone(),
                kind: MCP_REQ_KIND_CREATE.to_owned(),
                session_id: principal.session_id.as_str().to_owned(),
                bot_id: bot_id.map(ToOwned::to_owned),
                project_id: project_id.map(ToOwned::to_owned),
                server_id: None,
                server_name: name.clone(),
                scope: scope.as_str().to_owned(),
                payload_json: serde_json::to_string(&proposed).map_err(fail)?,
                reason: args.reason.trim().to_owned(),
                status: MCP_REQ_STATUS_PENDING.to_owned(),
                user_note: None,
                created_at_ms: Utc::now().timestamp_millis(),
                resolved_at_ms: None,
            };
            shared
                .db
                .mcp_servers()
                .insert_request(&record)
                .await
                .map_err(fail)?;
            mgr.audit(
                &bot_id
                    .map(|b| format!("bot:{b}"))
                    .unwrap_or_else(|| format!("session:{}", principal.session_id)),
                "mcp.request.create",
                &req_id,
                "pending",
                json!({
                    "name": name,
                    "scope": scope.as_str(),
                    "target_project_id": proposed.project_id,
                    "target_bot_id": proposed.bot_id,
                }),
            )
            .await;

            let resolved = mgr
                .wait_for_request_resolution(
                    &req_id,
                    shared.turn_cancel(&principal.session_id),
                    MCP_REQUEST_WAIT_BUDGET,
                )
                .await
                .map_err(fail)?;

            let message = match resolved.status.as_str() {
                MCP_REQ_STATUS_APPROVED => format!(
                    "Approved! MCP server `{name}` is now registered ({}). Call `mcp.list_actions` to inspect its actions.",
                    resolved.server_id.as_deref().unwrap_or("")
                ),
                MCP_REQ_STATUS_DENIED => format!(
                    "The user denied creating MCP server `{name}`{}",
                    resolved
                        .user_note
                        .as_deref()
                        .filter(|n| !n.is_empty())
                        .map(|n| format!(": {n}"))
                        .unwrap_or_default()
                ),
                _ => format!(
                    "Waiting for the user to approve creating MCP server `{name}` in this chat's approval panel (or Settings -> MCP Servers). Check later with `mcp.request_status` using request_id `{req_id}`."
                ),
            };
            json_result(&json!({
                "outcome": resolved.status,
                "request_id": resolved.request_id,
                "server_id": resolved.server_id,
                "server_name": resolved.server_name,
                "scope": resolved.scope,
                "user_note": resolved.user_note,
                "message": message,
            }))
        }
        TOOL_MCP_UPDATE_SERVER => {
            let args: UpdateServerArgs = parse_args(arguments)?;
            require_coordinator(shared, principal, "update MCP servers").await?;
            if !matches!(
                principal.trigger_provenance,
                TriggerProvenance::UserInteractive
            ) {
                return Err(fail(
                    "only interactive user-started sessions may request updating an MCP server",
                ));
            }
            let existing = resolve_coordinator_server(shared, &args.server).await?;
            let existing_transport = existing.parsed_transport().map_err(fail)?;
            let existing_meta = existing.parsed_auth_metadata();
            let mut changes = Vec::new();

            // Name
            let new_name = match args.name.as_deref() {
                Some(raw) => {
                    ensure_not_swarm_own_mcp_ref(raw).map_err(fail)?;
                    let validated = validate_mcp_server_name(raw).map_err(fail)?;
                    if validated != existing.name {
                        changes.push(format!("name: {} -> {}", existing.name, validated));
                    }
                    validated
                }
                None => existing.name.clone(),
            };

            // Display name & description
            let new_display_name = match args.display_name.as_deref() {
                Some(raw) => {
                    let trimmed = raw.trim().to_owned();
                    let effective = if trimmed.is_empty() {
                        new_name.clone()
                    } else {
                        trimmed
                    };
                    if effective != existing.display_name {
                        changes.push(format!(
                            "display_name: {} -> {}",
                            existing.display_name, effective
                        ));
                    }
                    effective
                }
                None => existing.display_name.clone(),
            };
            let new_description = match args.description.as_deref() {
                Some(raw) => {
                    let trimmed = raw.trim().to_owned();
                    if trimmed != existing.description {
                        changes.push("description updated".to_owned());
                    }
                    trimmed
                }
                None => existing.description.clone(),
            };

            // Scope + target project/bot
            let new_scope = match args.scope.as_deref() {
                Some(raw) => McpServerScope::parse(raw).map_err(fail)?,
                None => existing.parsed_scope().map_err(fail)?,
            };
            let arg_project = args
                .project_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let arg_bot = args
                .bot_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let (new_project_id, new_bot_id) = match new_scope {
                McpServerScope::Global => {
                    if arg_project.is_some() || arg_bot.is_some() {
                        return Err(fail(
                            "`global`-scoped MCP servers must not specify `project_id` or `bot_id`",
                        ));
                    }
                    (None, None)
                }
                McpServerScope::Project => {
                    if arg_bot.is_some() {
                        return Err(fail(
                            "`project`-scoped MCP servers must not specify `bot_id`",
                        ));
                    }
                    let pid = match arg_project {
                        Some(p) => ensure_project_exists(shared, p).await?,
                        None => existing.project_id.clone().ok_or_else(|| {
                            fail("changing scope to `project` requires `project_id`")
                        })?,
                    };
                    (Some(pid), None)
                }
                McpServerScope::Bot => {
                    if arg_project.is_some() {
                        return Err(fail(
                            "`bot`-scoped MCP servers must not specify `project_id`",
                        ));
                    }
                    let bid = match arg_bot {
                        Some(b) => ensure_bot_exists(shared, b).await?,
                        None => existing
                            .bot_id
                            .clone()
                            .ok_or_else(|| fail("changing scope to `bot` requires `bot_id`"))?,
                    };
                    (None, Some(bid))
                }
            };
            if new_scope.as_str() != existing.scope
                || new_project_id != existing.project_id
                || new_bot_id != existing.bot_id
            {
                changes.push(format!(
                    "scope: {} -> {}",
                    scope_display(
                        &existing.scope,
                        existing.project_id.as_deref(),
                        existing.bot_id.as_deref(),
                    ),
                    scope_display(
                        new_scope.as_str(),
                        new_project_id.as_deref(),
                        new_bot_id.as_deref(),
                    ),
                ));
            }

            // Transport
            let target_transport_kind = match args.transport.as_deref() {
                Some(raw) => match raw.trim().to_ascii_lowercase().as_str() {
                    MCP_TRANSPORT_HTTP => MCP_TRANSPORT_HTTP,
                    MCP_TRANSPORT_STDIO => MCP_TRANSPORT_STDIO,
                    other => {
                        return Err(fail(format!(
                            "unsupported transport `{other}` (use `http` or `stdio`)"
                        )));
                    }
                },
                None => existing.transport_kind.as_str(),
            };
            let new_transport = match target_transport_kind {
                MCP_TRANSPORT_HTTP => {
                    if args.command.is_some()
                        || args.args.is_some()
                        || args.cwd.is_some()
                        || args.env.is_some()
                        || args.secret_env_keys.is_some()
                    {
                        return Err(fail(
                            "stdio fields (`command`, `args`, `cwd`, `env`, `secret_env_keys`) cannot be used with `http` transport",
                        ));
                    }
                    let (base_url, base_headers) = match &existing_transport {
                        McpTransportConfig::Http { url, headers } => (url.clone(), headers.clone()),
                        McpTransportConfig::Stdio { .. } => (String::new(), BTreeMap::new()),
                    };
                    let url = match args.url.as_deref() {
                        Some(u) => {
                            let trimmed = u.trim();
                            if trimmed.is_empty() {
                                return Err(fail("transport `http` requires a non-empty `url`"));
                            }
                            trimmed.to_owned()
                        }
                        None => {
                            if base_url.is_empty() {
                                return Err(fail("switching transport to `http` requires `url`"));
                            }
                            base_url
                        }
                    };
                    validate_http_mcp_url(&url).map_err(fail)?;
                    let headers = args.headers.unwrap_or(base_headers);
                    McpTransportConfig::Http { url, headers }
                }
                MCP_TRANSPORT_STDIO => {
                    if args.url.is_some() || args.headers.is_some() {
                        return Err(fail(
                            "http fields (`url`, `headers`) cannot be used with `stdio` transport",
                        ));
                    }
                    let (base_cmd, base_args, base_cwd, base_env, base_secret_keys) =
                        match &existing_transport {
                            McpTransportConfig::Stdio {
                                command,
                                args,
                                cwd,
                                env,
                                secret_env_keys,
                            } => (
                                command.clone(),
                                args.clone(),
                                cwd.clone(),
                                env.clone(),
                                secret_env_keys.clone(),
                            ),
                            McpTransportConfig::Http { .. } => {
                                (String::new(), Vec::new(), None, BTreeMap::new(), Vec::new())
                            }
                        };
                    let command = match args.command.as_deref() {
                        Some(c) => {
                            let trimmed = c.trim();
                            if trimmed.is_empty() {
                                return Err(fail(
                                    "transport `stdio` requires a non-empty `command`",
                                ));
                            }
                            trimmed.to_owned()
                        }
                        None => {
                            if base_cmd.is_empty() {
                                return Err(fail(
                                    "switching transport to `stdio` requires `command`",
                                ));
                            }
                            base_cmd
                        }
                    };
                    let new_args = args.args.unwrap_or(base_args);
                    let new_cwd = match args.cwd {
                        Some(Some(c)) => {
                            let t = c.trim().to_owned();
                            if t.is_empty() {
                                None
                            } else {
                                Some(t)
                            }
                        }
                        Some(None) => None,
                        None => base_cwd,
                    };
                    let new_env = args.env.unwrap_or(base_env);
                    let new_secret_keys = args.secret_env_keys.unwrap_or(base_secret_keys);
                    McpTransportConfig::Stdio {
                        command,
                        args: new_args,
                        cwd: new_cwd,
                        env: new_env,
                        secret_env_keys: new_secret_keys,
                    }
                }
                other => return Err(fail(format!("unsupported transport `{other}`"))),
            };
            validate_mcp_transport_not_swarm_own(&new_transport).map_err(fail)?;
            if new_transport != existing_transport {
                match (&existing_transport, &new_transport) {
                    (
                        McpTransportConfig::Http {
                            url: old_url,
                            headers: old_h,
                        },
                        McpTransportConfig::Http {
                            url: new_url,
                            headers: new_h,
                        },
                    ) => {
                        if old_url != new_url {
                            changes.push(format!("url: {old_url} -> {new_url}"));
                        }
                        if old_h != new_h {
                            changes.push("headers updated".to_owned());
                        }
                    }
                    (
                        McpTransportConfig::Stdio {
                            command: old_c,
                            args: old_a,
                            cwd: old_cwd,
                            env: old_env,
                            secret_env_keys: old_sk,
                        },
                        McpTransportConfig::Stdio {
                            command: new_c,
                            args: new_a,
                            cwd: new_cwd,
                            env: new_env,
                            secret_env_keys: new_sk,
                        },
                    ) => {
                        if old_c != new_c {
                            changes.push(format!("command: {old_c} -> {new_c}"));
                        }
                        if old_a != new_a {
                            changes.push("args updated".to_owned());
                        }
                        if old_cwd != new_cwd {
                            changes.push("cwd updated".to_owned());
                        }
                        if old_env != new_env {
                            changes.push("env updated".to_owned());
                        }
                        if old_sk != new_sk {
                            changes.push("secret_env_keys updated".to_owned());
                        }
                    }
                    _ => {
                        changes.push(format!(
                            "transport: {} -> {}",
                            existing_transport.kind_str(),
                            new_transport.kind_str()
                        ));
                    }
                }
            }

            // Auth kind & metadata
            let new_auth_kind = match args.auth_kind.as_deref() {
                Some(raw) => {
                    let k = validate_mcp_auth_kind(raw).map_err(fail)?.to_owned();
                    if k != existing.auth_kind {
                        changes.push(format!("auth_kind: {} -> {}", existing.auth_kind, k));
                    }
                    k
                }
                None => existing.auth_kind.clone(),
            };
            let mut new_meta = existing_meta.clone();
            if let Some(hdr_opt) = args.auth_header_name {
                let next_hdr = hdr_opt
                    .map(|s| s.trim().to_owned())
                    .filter(|s| !s.is_empty());
                if next_hdr != new_meta.header_name {
                    new_meta.header_name = next_hdr;
                    changes.push("auth_header_name updated".to_owned());
                }
            }
            if let Some(scopes) = args.oauth_scopes {
                if scopes != new_meta.scopes {
                    new_meta.scopes = scopes;
                    changes.push("oauth_scopes updated".to_owned());
                }
            }

            // Enabled
            let new_enabled = args.enabled.unwrap_or(existing.enabled);
            if new_enabled != existing.enabled {
                changes.push(format!("enabled: {} -> {}", existing.enabled, new_enabled));
            }

            if changes.is_empty() {
                return Err(fail(format!(
                    "no changes specified for MCP server `{}`",
                    existing.name
                )));
            }

            check_policy(
                shared,
                principal,
                PolicyAction::McpServerManage {
                    operation: "update".to_owned(),
                    server_name: new_name.clone(),
                    scope: new_scope.as_str().to_owned(),
                },
            )?;

            let proposed = UpsertMcpServerInput {
                server_id: Some(existing.server_id.clone()),
                name: new_name.clone(),
                display_name: Some(new_display_name),
                description: Some(new_description),
                scope: new_scope.as_str().to_owned(),
                project_id: new_project_id,
                bot_id: new_bot_id,
                transport: new_transport,
                auth_kind: new_auth_kind,
                auth_metadata: new_meta,
                enabled: new_enabled,
            };
            let payload = McpUpdateRequestPayload {
                proposed,
                changes: changes.clone(),
                previous_name: (new_name != existing.name).then(|| existing.name.clone()),
            };
            let req_id = new_mcp_request_id();
            let req = McpServerRequestRecord {
                request_id: req_id.clone(),
                kind: MCP_REQ_KIND_UPDATE.to_owned(),
                session_id: principal.session_id.as_str().to_owned(),
                bot_id: bot_id.map(ToOwned::to_owned),
                project_id: project_id.map(ToOwned::to_owned),
                server_id: Some(existing.server_id.clone()),
                server_name: new_name.clone(),
                scope: new_scope.as_str().to_owned(),
                payload_json: serde_json::to_string(&payload).map_err(fail)?,
                reason: args.reason.trim().to_owned(),
                status: MCP_REQ_STATUS_PENDING.to_owned(),
                user_note: None,
                created_at_ms: Utc::now().timestamp_millis(),
                resolved_at_ms: None,
            };
            shared
                .db
                .mcp_servers()
                .insert_request(&req)
                .await
                .map_err(fail)?;
            mgr.audit(
                &bot_id
                    .map(|b| format!("bot:{b}"))
                    .unwrap_or_else(|| format!("session:{}", principal.session_id)),
                "mcp.request.update",
                &req_id,
                "pending",
                json!({
                    "server_id": existing.server_id,
                    "server_name": new_name,
                    "scope": new_scope.as_str(),
                    "changes": changes,
                }),
            )
            .await;

            let resolved = mgr
                .wait_for_request_resolution(
                    &req_id,
                    shared.turn_cancel(&principal.session_id),
                    MCP_REQUEST_WAIT_BUDGET,
                )
                .await
                .map_err(fail)?;

            let message = match resolved.status.as_str() {
                MCP_REQ_STATUS_APPROVED => format!(
                    "Approved! MCP server `{}` ({}) has been updated.",
                    resolved.server_name, existing.server_id
                ),
                MCP_REQ_STATUS_DENIED => format!(
                    "The user denied updating MCP server `{}`{}",
                    existing.name,
                    resolved
                        .user_note
                        .as_deref()
                        .filter(|n| !n.is_empty())
                        .map(|n| format!(": {n}"))
                        .unwrap_or_default()
                ),
                _ => format!(
                    "Waiting for the user to approve updating MCP server `{}` in this chat's approval panel (or Settings -> MCP Servers). Check later with `mcp.request_status` using request_id `{req_id}`.",
                    existing.name
                ),
            };
            json_result(&json!({
                "outcome": resolved.status,
                "request_id": resolved.request_id,
                "server_id": existing.server_id,
                "server_name": resolved.server_name,
                "scope": resolved.scope,
                "changes": changes,
                "user_note": resolved.user_note,
                "message": message,
            }))
        }
        TOOL_MCP_SET_ENABLED => {
            let args: SetEnabledArgs = parse_args(arguments)?;
            require_coordinator(shared, principal, "enable or disable MCP servers").await?;
            if !matches!(
                principal.trigger_provenance,
                TriggerProvenance::UserInteractive
            ) {
                return Err(fail(
                    "only interactive user-started sessions may request enabling or disabling an MCP server",
                ));
            }
            let existing = resolve_coordinator_server(shared, &args.server).await?;
            if existing.enabled == args.enabled {
                return json_result(&json!({
                    "outcome": "unchanged",
                    "server_id": existing.server_id,
                    "server_name": existing.name,
                    "enabled": existing.enabled,
                    "message": format!(
                        "MCP server `{}` is already {}.",
                        existing.name,
                        if existing.enabled { "enabled" } else { "disabled" }
                    ),
                }));
            }
            let op = if args.enabled { "enable" } else { "disable" };
            check_policy(
                shared,
                principal,
                PolicyAction::McpServerManage {
                    operation: op.to_owned(),
                    server_name: existing.name.clone(),
                    scope: existing.scope.clone(),
                },
            )?;
            let payload = McpSetEnabledRequestPayload {
                server_id: existing.server_id.clone(),
                enabled: args.enabled,
                display_name: existing.display_name.clone(),
                transport_kind: existing.transport_kind.clone(),
                project_id: existing.project_id.clone(),
                bot_id: existing.bot_id.clone(),
            };
            let req_id = new_mcp_request_id();
            let req = McpServerRequestRecord {
                request_id: req_id.clone(),
                kind: MCP_REQ_KIND_SET_ENABLED.to_owned(),
                session_id: principal.session_id.as_str().to_owned(),
                bot_id: bot_id.map(ToOwned::to_owned),
                project_id: project_id.map(ToOwned::to_owned),
                server_id: Some(existing.server_id.clone()),
                server_name: existing.name.clone(),
                scope: existing.scope.clone(),
                payload_json: serde_json::to_string(&payload).map_err(fail)?,
                reason: args.reason.trim().to_owned(),
                status: MCP_REQ_STATUS_PENDING.to_owned(),
                user_note: None,
                created_at_ms: Utc::now().timestamp_millis(),
                resolved_at_ms: None,
            };
            shared
                .db
                .mcp_servers()
                .insert_request(&req)
                .await
                .map_err(fail)?;
            mgr.audit(
                &bot_id
                    .map(|b| format!("bot:{b}"))
                    .unwrap_or_else(|| format!("session:{}", principal.session_id)),
                "mcp.request.set_enabled",
                &req_id,
                "pending",
                json!({
                    "server_id": existing.server_id,
                    "server_name": existing.name,
                    "enabled": args.enabled,
                }),
            )
            .await;

            let resolved = mgr
                .wait_for_request_resolution(
                    &req_id,
                    shared.turn_cancel(&principal.session_id),
                    MCP_REQUEST_WAIT_BUDGET,
                )
                .await
                .map_err(fail)?;

            let verb = if args.enabled { "enabled" } else { "disabled" };
            let verb_ing = if args.enabled {
                "enabling"
            } else {
                "disabling"
            };
            let message = match resolved.status.as_str() {
                MCP_REQ_STATUS_APPROVED => format!(
                    "Approved! MCP server `{}` is now {verb}.",
                    existing.name
                ),
                MCP_REQ_STATUS_DENIED => format!(
                    "The user denied {verb_ing} MCP server `{}`{}",
                    existing.name,
                    resolved
                        .user_note
                        .as_deref()
                        .filter(|n| !n.is_empty())
                        .map(|n| format!(": {n}"))
                        .unwrap_or_default()
                ),
                _ => format!(
                    "Waiting for the user to approve {verb_ing} MCP server `{}` in this chat's approval panel (or Settings -> MCP Servers). Check later with `mcp.request_status` using request_id `{req_id}`.",
                    existing.name
                ),
            };
            json_result(&json!({
                "outcome": resolved.status,
                "request_id": resolved.request_id,
                "server_id": existing.server_id,
                "server_name": existing.name,
                "enabled": args.enabled,
                "user_note": resolved.user_note,
                "message": message,
            }))
        }
        TOOL_MCP_DELETE_SERVER => {
            let args: DeleteServerArgs = parse_args(arguments)?;
            require_coordinator(shared, principal, "delete MCP servers").await?;
            if !matches!(
                principal.trigger_provenance,
                TriggerProvenance::UserInteractive
            ) {
                return Err(fail(
                    "only interactive user-started sessions may request deleting an MCP server",
                ));
            }
            let existing = resolve_coordinator_server(shared, &args.server).await?;
            let transport = existing.parsed_transport().map_err(fail)?;
            check_policy(
                shared,
                principal,
                PolicyAction::McpServerManage {
                    operation: "delete".to_owned(),
                    server_name: existing.name.clone(),
                    scope: existing.scope.clone(),
                },
            )?;
            let payload = McpDeleteRequestPayload {
                server_id: existing.server_id.clone(),
                display_name: existing.display_name.clone(),
                transport_kind: existing.transport_kind.clone(),
                transport,
                project_id: existing.project_id.clone(),
                bot_id: existing.bot_id.clone(),
            };
            let req_id = new_mcp_request_id();
            let req = McpServerRequestRecord {
                request_id: req_id.clone(),
                kind: MCP_REQ_KIND_DELETE.to_owned(),
                session_id: principal.session_id.as_str().to_owned(),
                bot_id: bot_id.map(ToOwned::to_owned),
                project_id: project_id.map(ToOwned::to_owned),
                server_id: Some(existing.server_id.clone()),
                server_name: existing.name.clone(),
                scope: existing.scope.clone(),
                payload_json: serde_json::to_string(&payload).map_err(fail)?,
                reason: args.reason.trim().to_owned(),
                status: MCP_REQ_STATUS_PENDING.to_owned(),
                user_note: None,
                created_at_ms: Utc::now().timestamp_millis(),
                resolved_at_ms: None,
            };
            shared
                .db
                .mcp_servers()
                .insert_request(&req)
                .await
                .map_err(fail)?;
            mgr.audit(
                &bot_id
                    .map(|b| format!("bot:{b}"))
                    .unwrap_or_else(|| format!("session:{}", principal.session_id)),
                "mcp.request.delete",
                &req_id,
                "pending",
                json!({
                    "server_id": existing.server_id,
                    "server_name": existing.name,
                    "scope": existing.scope,
                }),
            )
            .await;

            let resolved = mgr
                .wait_for_request_resolution(
                    &req_id,
                    shared.turn_cancel(&principal.session_id),
                    MCP_REQUEST_WAIT_BUDGET,
                )
                .await
                .map_err(fail)?;

            let message = match resolved.status.as_str() {
                MCP_REQ_STATUS_APPROVED => format!(
                    "Approved! MCP server `{}` ({}) has been deleted.",
                    existing.name, existing.server_id
                ),
                MCP_REQ_STATUS_DENIED => format!(
                    "The user denied deleting MCP server `{}`{}",
                    existing.name,
                    resolved
                        .user_note
                        .as_deref()
                        .filter(|n| !n.is_empty())
                        .map(|n| format!(": {n}"))
                        .unwrap_or_default()
                ),
                _ => format!(
                    "Waiting for the user to approve deleting MCP server `{}` in this chat's approval panel (or Settings -> MCP Servers). Check later with `mcp.request_status` using request_id `{req_id}`.",
                    existing.name
                ),
            };
            json_result(&json!({
                "outcome": resolved.status,
                "request_id": resolved.request_id,
                "server_id": existing.server_id,
                "server_name": existing.name,
                "scope": existing.scope,
                "user_note": resolved.user_note,
                "message": message,
            }))
        }
        TOOL_MCP_REVOKE_AUTH => {
            let args: RevokeAuthArgs = parse_args(arguments)?;
            require_coordinator(shared, principal, "revoke MCP server credentials").await?;
            if !matches!(
                principal.trigger_provenance,
                TriggerProvenance::UserInteractive
            ) {
                return Err(fail(
                    "only interactive user-started sessions may request revoking MCP server credentials",
                ));
            }
            let existing = resolve_coordinator_server(shared, &args.server).await?;
            check_policy(
                shared,
                principal,
                PolicyAction::McpServerManage {
                    operation: "revoke_auth".to_owned(),
                    server_name: existing.name.clone(),
                    scope: existing.scope.clone(),
                },
            )?;
            let payload = McpRevokeAuthRequestPayload {
                server_id: existing.server_id.clone(),
                display_name: existing.display_name.clone(),
                auth_kind: existing.auth_kind.clone(),
                project_id: existing.project_id.clone(),
                bot_id: existing.bot_id.clone(),
            };
            let req_id = new_mcp_request_id();
            let req = McpServerRequestRecord {
                request_id: req_id.clone(),
                kind: MCP_REQ_KIND_REVOKE_AUTH.to_owned(),
                session_id: principal.session_id.as_str().to_owned(),
                bot_id: bot_id.map(ToOwned::to_owned),
                project_id: project_id.map(ToOwned::to_owned),
                server_id: Some(existing.server_id.clone()),
                server_name: existing.name.clone(),
                scope: existing.scope.clone(),
                payload_json: serde_json::to_string(&payload).map_err(fail)?,
                reason: args.reason.trim().to_owned(),
                status: MCP_REQ_STATUS_PENDING.to_owned(),
                user_note: None,
                created_at_ms: Utc::now().timestamp_millis(),
                resolved_at_ms: None,
            };
            shared
                .db
                .mcp_servers()
                .insert_request(&req)
                .await
                .map_err(fail)?;
            mgr.audit(
                &bot_id
                    .map(|b| format!("bot:{b}"))
                    .unwrap_or_else(|| format!("session:{}", principal.session_id)),
                "mcp.request.revoke_auth",
                &req_id,
                "pending",
                json!({
                    "server_id": existing.server_id,
                    "server_name": existing.name,
                }),
            )
            .await;

            let resolved = mgr
                .wait_for_request_resolution(
                    &req_id,
                    shared.turn_cancel(&principal.session_id),
                    MCP_REQUEST_WAIT_BUDGET,
                )
                .await
                .map_err(fail)?;

            let message = match resolved.status.as_str() {
                MCP_REQ_STATUS_APPROVED => format!(
                    "Approved! Stored credentials for MCP server `{}` have been revoked.",
                    existing.name
                ),
                MCP_REQ_STATUS_DENIED => format!(
                    "The user denied revoking credentials for MCP server `{}`{}",
                    existing.name,
                    resolved
                        .user_note
                        .as_deref()
                        .filter(|n| !n.is_empty())
                        .map(|n| format!(": {n}"))
                        .unwrap_or_default()
                ),
                _ => format!(
                    "Waiting for the user to approve revoking credentials for MCP server `{}` in this chat's approval panel (or Settings -> MCP Servers). Check later with `mcp.request_status` using request_id `{req_id}`.",
                    existing.name
                ),
            };
            json_result(&json!({
                "outcome": resolved.status,
                "request_id": resolved.request_id,
                "server_id": existing.server_id,
                "server_name": existing.name,
                "user_note": resolved.user_note,
                "message": message,
            }))
        }
        TOOL_MCP_AUTHORIZE => {
            let args: AuthorizeServerArgs = parse_args(arguments)?;
            if !matches!(
                principal.trigger_provenance,
                TriggerProvenance::UserInteractive
            ) {
                return Err(fail(
                    "only interactive user-started sessions may request MCP server authorization",
                ));
            }
            ensure_not_swarm_own_mcp_ref(&args.server).map_err(fail)?;
            let record = if is_coord {
                resolve_coordinator_server(shared, &args.server).await?
            } else {
                shared
                    .db
                    .mcp_servers()
                    .resolve_visible_server(&args.server, bot_id, project_id)
                    .await
                    .map_err(fail)?
                    .ok_or_else(|| {
                        fail(format!(
                            "MCP server `{}` not found in your scope (check `mcp.list_servers`)",
                            args.server
                        ))
                    })?
            };
            ensure_not_swarm_own_record(&record).map_err(fail)?;

            check_policy(
                shared,
                principal,
                PolicyAction::McpServerManage {
                    operation: "authorize".to_owned(),
                    server_name: record.name.clone(),
                    scope: record.scope.clone(),
                },
            )?;

            // Probe OAuth metadata for HTTP OAuth servers if not yet discovered.
            let mut meta = record.parsed_auth_metadata();
            let transport = record.parsed_transport().map_err(fail)?;
            let mut effective_auth_kind = record.auth_kind.clone();
            if let McpTransportConfig::Http { ref url, .. } = transport {
                if (effective_auth_kind == MCP_AUTH_OAUTH2 || effective_auth_kind == MCP_AUTH_NONE)
                    && meta.authorization_endpoint.is_none()
                {
                    if let Ok(discovered) =
                        discover_oauth(url, meta.resource_metadata_url.as_deref()).await
                    {
                        meta.authorization_endpoint = Some(discovered.authorization_endpoint);
                        meta.token_endpoint = Some(discovered.token_endpoint);
                        meta.registration_endpoint = discovered.registration_endpoint;
                        if meta.scopes.is_empty() {
                            meta.scopes = discovered.scopes_supported;
                        }
                        if effective_auth_kind == MCP_AUTH_NONE {
                            effective_auth_kind = MCP_AUTH_OAUTH2.to_owned();
                        }
                        let meta_json = serde_json::to_string(&meta).ok();
                        let _ = shared
                            .db
                            .mcp_servers()
                            .update_auth_state(
                                &record.server_id,
                                Some(&effective_auth_kind),
                                MCP_AUTH_STATUS_UNAUTHORIZED,
                                meta_json.as_deref(),
                                None,
                            )
                            .await;
                    }
                }
            }

            let secret_env_keys = match &transport {
                McpTransportConfig::Stdio {
                    secret_env_keys, ..
                } => secret_env_keys.clone(),
                _ => Vec::new(),
            };
            let req_id = new_mcp_request_id();
            let payload = json!({
                "server_id": record.server_id,
                "name": record.name,
                "display_name": record.display_name,
                "transport_kind": record.transport_kind,
                "auth_kind": effective_auth_kind,
                "header_name": meta.header_name,
                "secret_env_keys": secret_env_keys,
                "oauth_available": meta.authorization_endpoint.is_some(),
                "scopes": if args.scopes.is_empty() { meta.scopes } else { args.scopes },
                "project_id": record.project_id,
                "bot_id": record.bot_id,
            });
            let req = McpServerRequestRecord {
                request_id: req_id.clone(),
                kind: MCP_REQ_KIND_AUTHORIZE.to_owned(),
                session_id: principal.session_id.as_str().to_owned(),
                bot_id: bot_id.map(ToOwned::to_owned),
                project_id: project_id.map(ToOwned::to_owned),
                server_id: Some(record.server_id.clone()),
                server_name: record.name.clone(),
                scope: record.scope.clone(),
                payload_json: serde_json::to_string(&payload).map_err(fail)?,
                reason: args.reason.trim().to_owned(),
                status: MCP_REQ_STATUS_PENDING.to_owned(),
                user_note: None,
                created_at_ms: Utc::now().timestamp_millis(),
                resolved_at_ms: None,
            };
            shared
                .db
                .mcp_servers()
                .insert_request(&req)
                .await
                .map_err(fail)?;
            mgr.audit(
                &bot_id
                    .map(|b| format!("bot:{b}"))
                    .unwrap_or_else(|| format!("session:{}", principal.session_id)),
                "mcp.request.authorize",
                &req_id,
                "pending",
                json!({
                    "server_id": record.server_id,
                    "server_name": record.name,
                    "auth_kind": effective_auth_kind,
                }),
            )
            .await;

            let resolved = mgr
                .wait_for_request_resolution(
                    &req_id,
                    shared.turn_cancel(&principal.session_id),
                    MCP_REQUEST_WAIT_BUDGET,
                )
                .await
                .map_err(fail)?;

            let message = match resolved.status.as_str() {
                MCP_REQ_STATUS_APPROVED => format!(
                    "MCP server `{}` is now authorized. You can call `mcp.list_actions` and `mcp.call` now.",
                    record.name
                ),
                MCP_REQ_STATUS_DENIED => format!(
                    "The user denied authorizing MCP server `{}`{}",
                    record.name,
                    resolved
                        .user_note
                        .as_deref()
                        .filter(|n| !n.is_empty())
                        .map(|n| format!(": {n}"))
                        .unwrap_or_default()
                ),
                _ => format!(
                    "Waiting for the user to authorize MCP server `{}` in this chat's approval panel (or Settings -> MCP Servers). Check later with `mcp.request_status` using request_id `{req_id}`.",
                    record.name
                ),
            };
            json_result(&json!({
                "outcome": resolved.status,
                "request_id": resolved.request_id,
                "server_id": record.server_id,
                "server_name": record.name,
                "user_note": resolved.user_note,
                "message": message,
            }))
        }
        TOOL_MCP_REQUEST_STATUS => {
            let args: RequestStatusArgs = parse_args(arguments)?;
            let rec = shared
                .db
                .mcp_servers()
                .get_request(&args.request_id)
                .await
                .map_err(fail)?
                .filter(|r| r.session_id == principal.session_id.as_str())
                .ok_or_else(|| fail("no MCP request of this session has that id"))?;
            json_result(&serde_json::to_value(McpRequestView::from(rec)).map_err(fail)?)
        }
        other => Err(fail(format!("unknown MCP tool `{other}`"))),
    };

    // Always scrub outputs through Bot Swarm's SecretScrubber so vault secrets can never leak.
    let scrubber = (shared.scrubber)();
    match res {
        Ok(mut ok) => {
            for content in &mut ok.content {
                match content {
                    bs_mcp::McpContent::Text { text } => *text = scrubber.scrub_str(text),
                }
            }
            Ok(ok)
        }
        Err(mut err) => {
            for content in &mut err.content {
                match content {
                    bs_mcp::McpContent::Text { text } => *text = scrubber.scrub_str(text),
                }
            }
            Err(err)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::Result;
    use bs_vault::InMemorySecretStore;

    #[tokio::test]
    async fn manager_upserts_scopes_vault_secrets_and_executes_stdio_actions() -> Result<()> {
        let db = StorageDb::open_in_memory().await?;
        let store: Arc<dyn SecretStore> = Arc::new(InMemorySecretStore::new());
        let mgr = McpServerManager::new(db.clone(), Some(Arc::clone(&store)));

        let script = r#"
while IFS= read -r line; do
  case "$line" in
    *'"initialize"'*)
      echo '{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"2024-11-05","capabilities":{"tools":{}},"serverInfo":{"name":"demo","version":"1"}}}'
      ;;
    *'"tools/list"'*)
      echo '{"jsonrpc":"2.0","id":2,"result":{"tools":[{"name":"greet","description":"Greet user","inputSchema":{"type":"object","properties":{"who":{"type":"string"}}}}]}}'
      ;;
    *'"tools/call"'*)
      echo '{"jsonrpc":"2.0","id":3,"result":{"content":[{"type":"text","text":"hello-'"$API_TOKEN"'"}]}}'
      ;;
  esac
done
"#;

        let created = mgr
            .upsert_server(
                UpsertMcpServerInput {
                    server_id: None,
                    name: "demo".to_owned(),
                    display_name: Some("Demo MCP".to_owned()),
                    description: Some("Local test MCP".to_owned()),
                    scope: bs_storage::MCP_SCOPE_PROJECT.to_owned(),
                    project_id: Some("proj_acme".to_owned()),
                    bot_id: None,
                    transport: McpTransportConfig::Stdio {
                        command: "/bin/sh".to_owned(),
                        args: vec!["-c".to_owned(), script.to_owned()],
                        cwd: None,
                        env: BTreeMap::new(),
                        secret_env_keys: vec!["API_TOKEN".to_owned()],
                    },
                    auth_kind: MCP_AUTH_NONE.to_owned(),
                    auth_metadata: McpAuthMetadata::default(),
                    enabled: true,
                },
                "user",
            )
            .await
            .map_err(anyhow::Error::msg)?;

        // Before storing the secret env, connecting fails with a clear authorize hint.
        let err = mgr
            .inspect_server_actions(&created.server_id, false)
            .await
            .err()
            .ok_or_else(|| anyhow::anyhow!("expected missing secret error"))?;
        assert!(err.contains("API_TOKEN"));

        // Store the secret env in vault (never in SQLite).
        let mut secret_env = BTreeMap::new();
        secret_env.insert("API_TOKEN".to_owned(), "supersecret99".to_owned());
        mgr.set_server_auth(
            &created.server_id,
            SetMcpAuthInput {
                secret_env,
                ..SetMcpAuthInput::default()
            },
            "user",
        )
        .await
        .map_err(anyhow::Error::msg)?;

        // Inspect actions & execute tool
        let actions = mgr
            .inspect_server_actions(&created.server_id, false)
            .await
            .map_err(anyhow::Error::msg)?;
        assert_eq!(actions.actions.tools.len(), 1);
        assert_eq!(actions.actions.tools[0].name, "greet");

        let rec = db
            .mcp_servers()
            .get_server(&created.server_id)
            .await?
            .ok_or_else(|| anyhow::anyhow!("missing"))?;
        let out = mgr
            .execute_action(&rec, "tool", "greet", json!({ "who": "world" }))
            .await
            .map_err(anyhow::Error::msg)?;
        assert_eq!(out["content"][0]["text"], "hello-supersecret99");

        // Deleting cleans up vault secrets and kills child process.
        mgr.delete_server(&created.server_id, "user")
            .await
            .map_err(anyhow::Error::msg)?;
        assert!(store.list_secret_names()?.is_empty());
        mgr.shutdown_all().await;
        Ok(())
    }
}
