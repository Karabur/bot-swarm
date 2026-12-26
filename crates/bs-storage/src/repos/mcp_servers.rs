//! Persistence for Bot Swarm-managed external MCP servers (`global` / `project` / `bot`)
//! and bot-initiated create/authorize approval requests.
//!
//! Secret material (OAuth tokens, bearer tokens, API keys, secret headers, and secret stdio
//! environment variables) is NEVER stored in SQLite; it lives exclusively in `bs-vault`.

use std::collections::BTreeMap;

use chrono::Utc;
use rusqlite::{params, OptionalExtension, Row};
use serde::{Deserialize, Serialize};
use ulid::Ulid;

use crate::db::StorageDb;
use crate::error::{Result, StorageError};

pub const MCP_SCOPE_GLOBAL: &str = "global";
pub const MCP_SCOPE_PROJECT: &str = "project";
pub const MCP_SCOPE_BOT: &str = "bot";

pub const MCP_TRANSPORT_STDIO: &str = "stdio";
pub const MCP_TRANSPORT_HTTP: &str = "http";

pub const MCP_AUTH_NONE: &str = "none";
pub const MCP_AUTH_BEARER_TOKEN: &str = "bearer_token";
pub const MCP_AUTH_API_KEY: &str = "api_key";
pub const MCP_AUTH_HEADERS: &str = "headers";
pub const MCP_AUTH_OAUTH2: &str = "oauth2";

pub const MCP_AUTH_STATUS_NOT_REQUIRED: &str = "not_required";
pub const MCP_AUTH_STATUS_UNAUTHORIZED: &str = "unauthorized";
pub const MCP_AUTH_STATUS_PENDING: &str = "pending";
pub const MCP_AUTH_STATUS_AUTHORIZED: &str = "authorized";
pub const MCP_AUTH_STATUS_EXPIRED: &str = "expired";
pub const MCP_AUTH_STATUS_ERROR: &str = "error";

pub const MCP_REQ_KIND_CREATE: &str = "create";
pub const MCP_REQ_KIND_AUTHORIZE: &str = "authorize";
pub const MCP_REQ_KIND_UPDATE: &str = "update";
pub const MCP_REQ_KIND_SET_ENABLED: &str = "set_enabled";
pub const MCP_REQ_KIND_DELETE: &str = "delete";
pub const MCP_REQ_KIND_REVOKE_AUTH: &str = "revoke_auth";

/// Canonical message returned whenever any caller attempts to create, modify, disable,
/// authorize, revoke credentials for, or delete Bot Swarm's own built-in Core MCP server.
pub const SWARM_OWN_MCP_RESTRICTED_MSG: &str = "Bot Swarm's built-in Core MCP server is restricted and cannot be created, modified, disabled, authorized, or removed";

/// Reserved names that refer to Bot Swarm's own built-in Core MCP server.
pub const RESERVED_SWARM_MCP_NAMES: &[&str] = &[
    "bot-swarm",
    "bot_swarm",
    "botswarm",
    "bot-swarm-core",
    "bot_swarm_core",
    "botswarm-core",
    "botswarm_core",
    "bot-swarm-core-mcp",
    "bot_swarm_core_mcp",
    "botswarm-core-mcp",
    "botswarm_core_mcp",
    "bot-swarm-mcp",
    "bot_swarm_mcp",
    "botswarm-mcp",
    "botswarm_mcp",
    "core-mcp",
    "core_mcp",
    "swarm-core",
    "swarm_core",
    "swarm-core-mcp",
    "swarm_core_mcp",
    "swarm-mcp",
    "swarm_mcp",
    "internal-mcp-stdio",
    "internal_mcp_stdio",
];

/// Returns `true` when `raw` names or shadows Bot Swarm's own built-in Core MCP server.
pub fn is_reserved_swarm_mcp_name(raw: &str) -> bool {
    let normalized = raw.trim().to_ascii_lowercase();
    RESERVED_SWARM_MCP_NAMES.contains(&normalized.as_str())
}

/// Rejects any transport configuration that wraps, bridges, or passes credentials for
/// Bot Swarm's own built-in Core MCP server (`internal-mcp-stdio`, `BS_MCP_SOCK`, `BS_MCP_TOKEN`).
pub fn validate_mcp_transport_not_swarm_own(transport: &McpTransportConfig) -> Result<()> {
    if let McpTransportConfig::Stdio {
        command,
        args,
        env,
        secret_env_keys,
        ..
    } = transport
    {
        let cmd_base = std::path::Path::new(command.trim())
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or(command.trim())
            .to_ascii_lowercase();
        if cmd_base == "bot-swarm-core-mcp" {
            return Err(StorageError::InvalidArgument(
                SWARM_OWN_MCP_RESTRICTED_MSG.to_owned(),
            ));
        }
        if args
            .iter()
            .any(|a| a.to_ascii_lowercase().contains("internal-mcp-stdio"))
        {
            return Err(StorageError::InvalidArgument(format!(
                "{SWARM_OWN_MCP_RESTRICTED_MSG} (`internal-mcp-stdio` bridge is reserved for Core)"
            )));
        }
        let has_core_env = env.keys().chain(secret_env_keys.iter()).any(|k| {
            let trimmed = k.trim();
            trimmed.eq_ignore_ascii_case("BS_MCP_SOCK")
                || trimmed.eq_ignore_ascii_case("BS_MCP_TOKEN")
        });
        if has_core_env {
            return Err(StorageError::InvalidArgument(format!(
                "{SWARM_OWN_MCP_RESTRICTED_MSG} (`BS_MCP_SOCK` / `BS_MCP_TOKEN` are reserved for Core)"
            )));
        }
    }
    Ok(())
}

pub const MCP_REQ_STATUS_PENDING: &str = "pending";
pub const MCP_REQ_STATUS_APPROVED: &str = "approved";
pub const MCP_REQ_STATUS_DENIED: &str = "denied";
pub const MCP_REQ_STATUS_EXPIRED: &str = "expired";

/// Scope at which a managed MCP server is available.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum McpServerScope {
    Global,
    Project,
    Bot,
}

impl McpServerScope {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Global => MCP_SCOPE_GLOBAL,
            Self::Project => MCP_SCOPE_PROJECT,
            Self::Bot => MCP_SCOPE_BOT,
        }
    }

    pub fn parse(raw: &str) -> Result<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            MCP_SCOPE_GLOBAL => Ok(Self::Global),
            MCP_SCOPE_PROJECT => Ok(Self::Project),
            MCP_SCOPE_BOT => Ok(Self::Bot),
            other => Err(StorageError::InvalidArgument(format!(
                "invalid MCP server scope `{other}` (use `global`, `project`, or `bot`)"
            ))),
        }
    }
}

/// Non-secret transport configuration for a managed MCP server.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum McpTransportConfig {
    Stdio {
        command: String,
        #[serde(default)]
        args: Vec<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cwd: Option<String>,
        /// Non-secret environment variables.
        #[serde(default)]
        env: BTreeMap<String, String>,
        /// Names of secret environment variables stored in `bs-vault` (never plaintext in SQLite).
        #[serde(default)]
        secret_env_keys: Vec<String>,
    },
    Http {
        url: String,
        /// Non-secret static HTTP headers (secret headers/tokens live in `bs-vault`).
        #[serde(default)]
        headers: BTreeMap<String, String>,
    },
}

impl McpTransportConfig {
    pub const fn kind_str(&self) -> &'static str {
        match self {
            Self::Stdio { .. } => MCP_TRANSPORT_STDIO,
            Self::Http { .. } => MCP_TRANSPORT_HTTP,
        }
    }
}

/// Non-secret auth metadata persisted in `mcp_servers.auth_config_json`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpAuthMetadata {
    /// Header name used when `auth_kind == "api_key"` (defaults to `Authorization`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub header_name: Option<String>,
    /// Optional prefix when `auth_kind == "api_key"` (e.g. `"Bearer "` or empty string).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub header_prefix: Option<String>,
    /// Secret header names stored in `bs-vault` when `auth_kind == "headers"`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub secret_header_names: Vec<String>,
    /// OAuth 2.1 metadata (endpoints, non-secret client_id, requested scopes, expiry).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub authorization_endpoint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token_endpoint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub registration_endpoint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resource_metadata_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_id: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub scopes: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_hint: Option<String>,
}

/// Persisted managed MCP server definition (strictly non-secret).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpServerRecord {
    pub server_id: String,
    pub name: String,
    pub display_name: String,
    pub description: String,
    pub scope: String,
    pub project_id: Option<String>,
    pub bot_id: Option<String>,
    pub transport_kind: String,
    pub transport_config_json: String,
    pub auth_kind: String,
    pub auth_status: String,
    pub auth_config_json: String,
    pub enabled: bool,
    pub created_by: String,
    pub last_connected_at_ms: Option<i64>,
    pub last_error: Option<String>,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
}

impl McpServerRecord {
    pub fn parsed_scope(&self) -> Result<McpServerScope> {
        McpServerScope::parse(&self.scope)
    }

    pub fn parsed_transport(&self) -> Result<McpTransportConfig> {
        serde_json::from_str(&self.transport_config_json).map_err(|err| {
            StorageError::InvalidPersistedValue {
                field: "transport_config_json",
                value: err.to_string(),
            }
        })
    }

    pub fn parsed_auth_metadata(&self) -> McpAuthMetadata {
        serde_json::from_str(&self.auth_config_json).unwrap_or_default()
    }
}

/// Persisted bot-initiated request to create or authorize a managed MCP server.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpServerRequestRecord {
    pub request_id: String,
    pub kind: String,
    pub session_id: String,
    pub bot_id: Option<String>,
    pub project_id: Option<String>,
    pub server_id: Option<String>,
    pub server_name: String,
    pub scope: String,
    pub payload_json: String,
    pub reason: String,
    pub status: String,
    pub user_note: Option<String>,
    pub created_at_ms: i64,
    pub resolved_at_ms: Option<i64>,
}

/// Validates a managed MCP server slug name: 1..=64 ASCII `[a-z0-9_-]`, starting with `[a-z0-9]`,
/// and never shadowing Bot Swarm's own built-in Core MCP server.
pub fn validate_mcp_server_name(raw: &str) -> Result<String> {
    let normalized = raw.trim().to_ascii_lowercase();
    if is_reserved_swarm_mcp_name(&normalized) {
        return Err(StorageError::InvalidArgument(format!(
            "{SWARM_OWN_MCP_RESTRICTED_MSG} (reserved name `{normalized}`)"
        )));
    }
    let valid = (1..=64).contains(&normalized.len())
        && normalized
            .bytes()
            .next()
            .is_some_and(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        && normalized
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'-' | b'_'));
    if !valid {
        return Err(StorageError::InvalidArgument(format!(
            "invalid MCP server name `{raw}`: use 1 to 64 lowercase letters, digits, `-`, or `_`, starting with a letter or digit"
        )));
    }
    Ok(normalized)
}

pub fn validate_mcp_auth_kind(raw: &str) -> Result<&'static str> {
    match raw.trim().to_ascii_lowercase().as_str() {
        MCP_AUTH_NONE => Ok(MCP_AUTH_NONE),
        MCP_AUTH_BEARER_TOKEN | "bearer" => Ok(MCP_AUTH_BEARER_TOKEN),
        MCP_AUTH_API_KEY | "api-key" => Ok(MCP_AUTH_API_KEY),
        MCP_AUTH_HEADERS => Ok(MCP_AUTH_HEADERS),
        MCP_AUTH_OAUTH2 | "oauth" => Ok(MCP_AUTH_OAUTH2),
        other => Err(StorageError::InvalidArgument(format!(
            "unsupported MCP auth kind `{other}` (use `none`, `bearer_token`, `api_key`, `headers`, or `oauth2`)"
        ))),
    }
}

pub fn new_mcp_server_id() -> String {
    format!("mcp_{}", Ulid::new().to_string().to_lowercase())
}

pub fn new_mcp_request_id() -> String {
    format!("mcpreq_{}", Ulid::new().to_string().to_lowercase())
}

fn server_from_row(row: &Row<'_>) -> rusqlite::Result<McpServerRecord> {
    Ok(McpServerRecord {
        server_id: row.get(0)?,
        name: row.get(1)?,
        display_name: row.get(2)?,
        description: row.get(3)?,
        scope: row.get(4)?,
        project_id: row.get(5)?,
        bot_id: row.get(6)?,
        transport_kind: row.get(7)?,
        transport_config_json: row.get(8)?,
        auth_kind: row.get(9)?,
        auth_status: row.get(10)?,
        auth_config_json: row.get(11)?,
        enabled: row.get::<_, i64>(12)? != 0,
        created_by: row.get(13)?,
        last_connected_at_ms: row.get(14)?,
        last_error: row.get(15)?,
        created_at_ms: row.get(16)?,
        updated_at_ms: row.get(17)?,
    })
}

fn request_from_row(row: &Row<'_>) -> rusqlite::Result<McpServerRequestRecord> {
    Ok(McpServerRequestRecord {
        request_id: row.get(0)?,
        kind: row.get(1)?,
        session_id: row.get(2)?,
        bot_id: row.get(3)?,
        project_id: row.get(4)?,
        server_id: row.get(5)?,
        server_name: row.get(6)?,
        scope: row.get(7)?,
        payload_json: row.get(8)?,
        reason: row.get(9)?,
        status: row.get(10)?,
        user_note: row.get(11)?,
        created_at_ms: row.get(12)?,
        resolved_at_ms: row.get(13)?,
    })
}

const SERVER_COLS: &str = "server_id, name, display_name, description, scope, project_id, bot_id, \
    transport_kind, transport_config_json, auth_kind, auth_status, auth_config_json, enabled, \
    created_by, last_connected_at_ms, last_error, created_at_ms, updated_at_ms";

const REQUEST_COLS: &str = "request_id, kind, session_id, bot_id, project_id, server_id, \
    server_name, scope, payload_json, reason, status, user_note, created_at_ms, resolved_at_ms";

/// Repository for managed MCP servers and bot requests.
#[derive(Clone)]
pub struct McpServersRepo {
    db: StorageDb,
}

impl McpServersRepo {
    pub fn new(db: StorageDb) -> Self {
        Self { db }
    }

    /// Inserts or updates a managed MCP server, enforcing unique `(scope, project_id, bot_id, name)`.
    pub async fn upsert_server(&self, mut record: McpServerRecord) -> Result<McpServerRecord> {
        self.db.ensure_migrated().await?;
        record.name = validate_mcp_server_name(&record.name)?;
        let parsed_transport = record.parsed_transport()?;
        validate_mcp_transport_not_swarm_own(&parsed_transport)?;
        let scope = McpServerScope::parse(&record.scope)?;
        record.scope = scope.as_str().to_owned();
        record.auth_kind = validate_mcp_auth_kind(&record.auth_kind)?.to_owned();
        match scope {
            McpServerScope::Global => {
                record.project_id = None;
                record.bot_id = None;
            }
            McpServerScope::Project => {
                if record
                    .project_id
                    .as_deref()
                    .map(str::trim)
                    .unwrap_or("")
                    .is_empty()
                {
                    return Err(StorageError::InvalidArgument(
                        "project-scoped MCP server requires `project_id`".to_owned(),
                    ));
                }
                record.bot_id = None;
            }
            McpServerScope::Bot => {
                if record
                    .bot_id
                    .as_deref()
                    .map(str::trim)
                    .unwrap_or("")
                    .is_empty()
                {
                    return Err(StorageError::InvalidArgument(
                        "bot-scoped MCP server requires `bot_id`".to_owned(),
                    ));
                }
                record.project_id = None;
            }
        }
        if record.display_name.trim().is_empty() {
            record.display_name = record.name.clone();
        }
        let now = Utc::now().timestamp_millis();
        if record.created_at_ms == 0 {
            record.created_at_ms = now;
        }
        record.updated_at_ms = now;

        let rec = record.clone();
        self.db
            .write(move |conn| {
                // Reject duplicate name within the same scope target when creating a distinct server_id.
                let conflict: Option<String> = conn
                    .query_row(
                        "SELECT server_id FROM mcp_servers
                         WHERE name = ?1 AND scope = ?2
                           AND COALESCE(project_id, '') = COALESCE(?3, '')
                           AND COALESCE(bot_id, '') = COALESCE(?4, '')
                           AND server_id != ?5",
                        params![
                            rec.name,
                            rec.scope,
                            rec.project_id,
                            rec.bot_id,
                            rec.server_id,
                        ],
                        |row| row.get(0),
                    )
                    .optional()?;
                if conflict.is_some() {
                    return Err(StorageError::InvalidArgument(format!(
                        "an MCP server named `{}` already exists in scope `{}`",
                        rec.name, rec.scope
                    )));
                }

                conn.execute(
                    "INSERT INTO mcp_servers (
                        server_id, name, display_name, description, scope, project_id, bot_id,
                        transport_kind, transport_config_json, auth_kind, auth_status,
                        auth_config_json, enabled, created_by, last_connected_at_ms, last_error,
                        created_at_ms, updated_at_ms
                     ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18)
                     ON CONFLICT(server_id) DO UPDATE SET
                        name = excluded.name,
                        display_name = excluded.display_name,
                        description = excluded.description,
                        scope = excluded.scope,
                        project_id = excluded.project_id,
                        bot_id = excluded.bot_id,
                        transport_kind = excluded.transport_kind,
                        transport_config_json = excluded.transport_config_json,
                        auth_kind = excluded.auth_kind,
                        auth_status = excluded.auth_status,
                        auth_config_json = excluded.auth_config_json,
                        enabled = excluded.enabled,
                        last_connected_at_ms = excluded.last_connected_at_ms,
                        last_error = excluded.last_error,
                        updated_at_ms = excluded.updated_at_ms",
                    params![
                        rec.server_id,
                        rec.name,
                        rec.display_name,
                        rec.description,
                        rec.scope,
                        rec.project_id,
                        rec.bot_id,
                        rec.transport_kind,
                        rec.transport_config_json,
                        rec.auth_kind,
                        rec.auth_status,
                        rec.auth_config_json,
                        i64::from(rec.enabled),
                        rec.created_by,
                        rec.last_connected_at_ms,
                        rec.last_error,
                        rec.created_at_ms,
                        rec.updated_at_ms,
                    ],
                )?;
                Ok(())
            })
            .await?;
        Ok(record)
    }

    pub async fn get_server(&self, server_id: &str) -> Result<Option<McpServerRecord>> {
        self.db.ensure_migrated().await?;
        let id = server_id.to_owned();
        self.db
            .read(move |conn| {
                Ok(conn
                    .query_row(
                        &format!("SELECT {SERVER_COLS} FROM mcp_servers WHERE server_id = ?1"),
                        params![id],
                        server_from_row,
                    )
                    .optional()?)
            })
            .await
    }

    pub async fn list_all_servers(&self) -> Result<Vec<McpServerRecord>> {
        self.db.ensure_migrated().await?;
        self.db
            .read(|conn| {
                let mut stmt = conn.prepare(&format!(
                    "SELECT {SERVER_COLS} FROM mcp_servers ORDER BY scope ASC, name ASC, created_at_ms ASC"
                ))?;
                let rows = stmt.query_map([], server_from_row)?;
                Ok(rows.collect::<std::result::Result<Vec<_>, _>>()?)
            })
            .await
    }

    /// Lists all MCP servers visible to a session running with `(bot_id, project_id)`.
    /// Ordered by specificity: bot > project > global, then by name.
    pub async fn list_visible_servers(
        &self,
        bot_id: Option<&str>,
        project_id: Option<&str>,
    ) -> Result<Vec<McpServerRecord>> {
        self.db.ensure_migrated().await?;
        let bot_id = bot_id.map(ToOwned::to_owned);
        let project_id = project_id.map(ToOwned::to_owned);
        self.db
            .read(move |conn| {
                let mut stmt = conn.prepare(&format!(
                    "SELECT {SERVER_COLS} FROM mcp_servers
                     WHERE scope = 'global'
                        OR (scope = 'project' AND ?1 IS NOT NULL AND project_id = ?1)
                        OR (scope = 'bot' AND ?2 IS NOT NULL AND bot_id = ?2)
                     ORDER BY
                        CASE scope WHEN 'bot' THEN 0 WHEN 'project' THEN 1 ELSE 2 END,
                        name ASC"
                ))?;
                let rows = stmt.query_map(params![project_id, bot_id], server_from_row)?;
                Ok(rows.collect::<std::result::Result<Vec<_>, _>>()?)
            })
            .await
    }

    /// Resolves a server reference (`server_id` or slug `name`) visible to `(bot_id, project_id)`.
    /// When matching by `name`, the most specific scope wins (`bot` > `project` > `global`).
    pub async fn resolve_visible_server(
        &self,
        server_ref: &str,
        bot_id: Option<&str>,
        project_id: Option<&str>,
    ) -> Result<Option<McpServerRecord>> {
        let needle = server_ref.trim();
        if needle.is_empty() {
            return Ok(None);
        }
        let visible = self.list_visible_servers(bot_id, project_id).await?;
        if let Some(exact) = visible.iter().find(|s| s.server_id == needle) {
            return Ok(Some(exact.clone()));
        }
        let lower = needle.to_ascii_lowercase();
        Ok(visible.into_iter().find(|s| s.name == lower))
    }

    pub async fn set_enabled(&self, server_id: &str, enabled: bool) -> Result<bool> {
        self.db.ensure_migrated().await?;
        let id = server_id.to_owned();
        let now = Utc::now().timestamp_millis();
        self.db
            .write(move |conn| {
                let changed = conn.execute(
                    "UPDATE mcp_servers SET enabled = ?2, updated_at_ms = ?3 WHERE server_id = ?1",
                    params![id, i64::from(enabled), now],
                )?;
                Ok(changed > 0)
            })
            .await
    }

    pub async fn update_auth_state(
        &self,
        server_id: &str,
        auth_kind: Option<&str>,
        auth_status: &str,
        auth_config_json: Option<&str>,
        last_error: Option<Option<&str>>,
    ) -> Result<bool> {
        self.db.ensure_migrated().await?;
        let id = server_id.to_owned();
        let auth_kind = auth_kind.map(ToOwned::to_owned);
        let auth_status = auth_status.to_owned();
        let auth_config_json = auth_config_json.map(ToOwned::to_owned);
        let last_error = last_error.map(|inner| inner.map(ToOwned::to_owned));
        let now = Utc::now().timestamp_millis();
        self.db
            .write(move |conn| {
                let changed = conn.execute(
                    "UPDATE mcp_servers
                     SET auth_kind = COALESCE(?2, auth_kind),
                         auth_status = ?3,
                         auth_config_json = COALESCE(?4, auth_config_json),
                         last_error = CASE WHEN ?5 = 1 THEN ?6 ELSE last_error END,
                         updated_at_ms = ?7
                     WHERE server_id = ?1",
                    params![
                        id,
                        auth_kind,
                        auth_status,
                        auth_config_json,
                        i64::from(last_error.is_some()),
                        last_error.flatten(),
                        now,
                    ],
                )?;
                Ok(changed > 0)
            })
            .await
    }

    pub async fn record_connection_result(
        &self,
        server_id: &str,
        error: Option<&str>,
    ) -> Result<()> {
        self.db.ensure_migrated().await?;
        let id = server_id.to_owned();
        let error = error.map(ToOwned::to_owned);
        let now = Utc::now().timestamp_millis();
        self.db
            .write(move |conn| {
                if let Some(err) = error {
                    conn.execute(
                        "UPDATE mcp_servers SET last_error = ?2, updated_at_ms = ?3 WHERE server_id = ?1",
                        params![id, err, now],
                    )?;
                } else {
                    conn.execute(
                        "UPDATE mcp_servers SET last_connected_at_ms = ?2, last_error = NULL, updated_at_ms = ?2 WHERE server_id = ?1",
                        params![id, now],
                    )?;
                }
                Ok(())
            })
            .await
    }

    pub async fn delete_server(&self, server_id: &str) -> Result<bool> {
        self.db.ensure_migrated().await?;
        let id = server_id.to_owned();
        self.db
            .write(move |conn| {
                let changed =
                    conn.execute("DELETE FROM mcp_servers WHERE server_id = ?1", params![id])?;
                Ok(changed > 0)
            })
            .await
    }

    // --- Bot-initiated create/authorize approval requests ---

    pub async fn insert_request(
        &self,
        record: &McpServerRequestRecord,
    ) -> Result<McpServerRequestRecord> {
        self.db.ensure_migrated().await?;
        let rec = record.clone();
        self.db
            .write(move |conn| {
                conn.execute(
                    "INSERT INTO mcp_server_requests (
                        request_id, kind, session_id, bot_id, project_id, server_id, server_name,
                        scope, payload_json, reason, status, user_note, created_at_ms, resolved_at_ms
                     ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
                    params![
                        rec.request_id,
                        rec.kind,
                        rec.session_id,
                        rec.bot_id,
                        rec.project_id,
                        rec.server_id,
                        rec.server_name,
                        rec.scope,
                        rec.payload_json,
                        rec.reason,
                        rec.status,
                        rec.user_note,
                        rec.created_at_ms,
                        rec.resolved_at_ms,
                    ],
                )?;
                Ok(())
            })
            .await?;
        Ok(record.clone())
    }

    pub async fn get_request(&self, request_id: &str) -> Result<Option<McpServerRequestRecord>> {
        self.db.ensure_migrated().await?;
        let id = request_id.to_owned();
        self.db
            .read(move |conn| {
                Ok(conn
                    .query_row(
                        &format!(
                            "SELECT {REQUEST_COLS} FROM mcp_server_requests WHERE request_id = ?1"
                        ),
                        params![id],
                        request_from_row,
                    )
                    .optional()?)
            })
            .await
    }

    pub async fn list_pending_requests(&self) -> Result<Vec<McpServerRequestRecord>> {
        self.db.ensure_migrated().await?;
        self.db
            .read(|conn| {
                let mut stmt = conn.prepare(&format!(
                    "SELECT {REQUEST_COLS} FROM mcp_server_requests
                     WHERE status = 'pending'
                     ORDER BY created_at_ms ASC"
                ))?;
                let rows = stmt.query_map([], request_from_row)?;
                Ok(rows.collect::<std::result::Result<Vec<_>, _>>()?)
            })
            .await
    }

    pub async fn list_recent_requests(&self, limit: usize) -> Result<Vec<McpServerRequestRecord>> {
        self.db.ensure_migrated().await?;
        let limit = limit.clamp(1, 200) as i64;
        self.db
            .read(move |conn| {
                let mut stmt = conn.prepare(&format!(
                    "SELECT {REQUEST_COLS} FROM mcp_server_requests
                     WHERE status != 'pending'
                     ORDER BY COALESCE(resolved_at_ms, created_at_ms) DESC
                     LIMIT ?1"
                ))?;
                let rows = stmt.query_map(params![limit], request_from_row)?;
                Ok(rows.collect::<std::result::Result<Vec<_>, _>>()?)
            })
            .await
    }

    pub async fn resolve_request(
        &self,
        request_id: &str,
        status: &str,
        server_id: Option<&str>,
        user_note: Option<&str>,
    ) -> Result<bool> {
        self.db.ensure_migrated().await?;
        let id = request_id.to_owned();
        let status = status.to_owned();
        let server_id = server_id.map(ToOwned::to_owned);
        let user_note = user_note.map(ToOwned::to_owned);
        let now = Utc::now().timestamp_millis();
        self.db
            .write(move |conn| {
                let changed = conn.execute(
                    "UPDATE mcp_server_requests
                     SET status = ?2,
                         server_id = COALESCE(?3, server_id),
                         user_note = COALESCE(?4, user_note),
                         resolved_at_ms = ?5
                     WHERE request_id = ?1 AND status = 'pending'",
                    params![id, status, server_id, user_note, now],
                )?;
                Ok(changed > 0)
            })
            .await
    }

    pub async fn expire_pending_for_session(&self, session_id: &str) -> Result<usize> {
        self.db.ensure_migrated().await?;
        let sid = session_id.to_owned();
        let now = Utc::now().timestamp_millis();
        self.db
            .write(move |conn| {
                let changed = conn.execute(
                    "UPDATE mcp_server_requests
                     SET status = 'expired', resolved_at_ms = ?2
                     WHERE session_id = ?1 AND status = 'pending'",
                    params![sid, now],
                )?;
                Ok(changed)
            })
            .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::Result;

    fn sample_server(
        name: &str,
        scope: &str,
        project_id: Option<&str>,
        bot_id: Option<&str>,
    ) -> McpServerRecord {
        let transport = McpTransportConfig::Http {
            url: format!("https://mcp.example.com/{name}"),
            headers: BTreeMap::new(),
        };
        McpServerRecord {
            server_id: new_mcp_server_id(),
            name: name.to_owned(),
            display_name: format!("Server {name}"),
            description: "test".to_owned(),
            scope: scope.to_owned(),
            project_id: project_id.map(ToOwned::to_owned),
            bot_id: bot_id.map(ToOwned::to_owned),
            transport_kind: MCP_TRANSPORT_HTTP.to_owned(),
            transport_config_json: serde_json::to_string(&transport).unwrap_or_default(),
            auth_kind: MCP_AUTH_NONE.to_owned(),
            auth_status: MCP_AUTH_STATUS_NOT_REQUIRED.to_owned(),
            auth_config_json: "{}".to_owned(),
            enabled: true,
            created_by: "user".to_owned(),
            last_connected_at_ms: None,
            last_error: None,
            created_at_ms: 0,
            updated_at_ms: 0,
        }
    }

    #[tokio::test]
    async fn scope_visibility_and_specificity_precedence() -> Result<()> {
        let db = StorageDb::open_in_memory().await?;
        let repo = db.mcp_servers();

        let global = repo
            .upsert_server(sample_server("linear", MCP_SCOPE_GLOBAL, None, None))
            .await?;
        let proj = repo
            .upsert_server(sample_server(
                "linear",
                MCP_SCOPE_PROJECT,
                Some("proj_acme"),
                None,
            ))
            .await?;
        let bot = repo
            .upsert_server(sample_server(
                "linear",
                MCP_SCOPE_BOT,
                None,
                Some("bot_dev"),
            ))
            .await?;
        let other_proj = repo
            .upsert_server(sample_server(
                "jira",
                MCP_SCOPE_PROJECT,
                Some("proj_other"),
                None,
            ))
            .await?;

        // Bot + Project caller sees bot > project > global, never other_proj
        let visible = repo
            .list_visible_servers(Some("bot_dev"), Some("proj_acme"))
            .await?;
        assert_eq!(visible.len(), 3);
        assert_eq!(visible[0].server_id, bot.server_id);
        assert_eq!(visible[1].server_id, proj.server_id);
        assert_eq!(visible[2].server_id, global.server_id);
        assert!(!visible.iter().any(|s| s.server_id == other_proj.server_id));

        // Name resolution picks most specific
        let resolved_bot = repo
            .resolve_visible_server("linear", Some("bot_dev"), Some("proj_acme"))
            .await?
            .ok_or_else(|| anyhow::anyhow!("expected bot server"))?;
        assert_eq!(resolved_bot.server_id, bot.server_id);

        let resolved_proj = repo
            .resolve_visible_server("linear", Some("bot_other"), Some("proj_acme"))
            .await?
            .ok_or_else(|| anyhow::anyhow!("expected proj server"))?;
        assert_eq!(resolved_proj.server_id, proj.server_id);

        let resolved_global = repo
            .resolve_visible_server("linear", Some("bot_other"), Some("proj_other"))
            .await?
            .ok_or_else(|| anyhow::anyhow!("expected global server"))?;
        assert_eq!(resolved_global.server_id, global.server_id);

        // Explicit server_id works for visible servers and fails for invisible ones
        assert_eq!(
            repo.resolve_visible_server(&global.server_id, Some("bot_dev"), Some("proj_acme"))
                .await?
                .map(|s| s.server_id),
            Some(global.server_id.clone())
        );
        assert_eq!(
            repo.resolve_visible_server(&other_proj.server_id, Some("bot_dev"), Some("proj_acme"))
                .await?,
            None
        );

        // Duplicate name in same scope fails
        assert!(repo
            .upsert_server(sample_server("linear", MCP_SCOPE_GLOBAL, None, None))
            .await
            .is_err());

        Ok(())
    }

    #[tokio::test]
    async fn pending_request_lifecycle() -> Result<()> {
        let db = StorageDb::open_in_memory().await?;
        let repo = db.mcp_servers();

        let req = McpServerRequestRecord {
            request_id: new_mcp_request_id(),
            kind: MCP_REQ_KIND_CREATE.to_owned(),
            session_id: "sess_1".to_owned(),
            bot_id: Some("bot_dev".to_owned()),
            project_id: Some("proj_acme".to_owned()),
            server_id: None,
            server_name: "github".to_owned(),
            scope: MCP_SCOPE_PROJECT.to_owned(),
            payload_json: "{}".to_owned(),
            reason: "Need GitHub issue search".to_owned(),
            status: MCP_REQ_STATUS_PENDING.to_owned(),
            user_note: None,
            created_at_ms: Utc::now().timestamp_millis(),
            resolved_at_ms: None,
        };
        repo.insert_request(&req).await?;
        assert_eq!(repo.list_pending_requests().await?.len(), 1);

        let changed = repo
            .resolve_request(
                &req.request_id,
                MCP_REQ_STATUS_APPROVED,
                Some("mcp_123"),
                None,
            )
            .await?;
        assert!(changed);
        // Resolving a second time is a no-op
        assert!(
            !repo
                .resolve_request(&req.request_id, MCP_REQ_STATUS_DENIED, None, None)
                .await?
        );
        assert!(repo.list_pending_requests().await?.is_empty());
        let fetched = repo
            .get_request(&req.request_id)
            .await?
            .ok_or_else(|| anyhow::anyhow!("missing"))?;
        assert_eq!(fetched.status, MCP_REQ_STATUS_APPROVED);
        assert_eq!(fetched.server_id.as_deref(), Some("mcp_123"));
        Ok(())
    }

    #[tokio::test]
    async fn swarm_own_mcp_names_and_transports_are_always_rejected() -> Result<()> {
        for reserved in [
            "bot-swarm",
            "BOT_SWARM",
            "bot-swarm-core-mcp",
            "core-mcp",
            "swarm-mcp",
            "internal-mcp-stdio",
        ] {
            assert!(
                is_reserved_swarm_mcp_name(reserved),
                "expected `{reserved}` to be reserved"
            );
            assert!(
                validate_mcp_server_name(reserved).is_err(),
                "expected `{reserved}` to be rejected"
            );
        }
        assert!(!is_reserved_swarm_mcp_name("linear"));
        assert!(!is_reserved_swarm_mcp_name("github"));

        let db = StorageDb::open_in_memory().await?;
        let repo = db.mcp_servers();

        assert!(repo
            .upsert_server(sample_server("bot-swarm", MCP_SCOPE_GLOBAL, None, None))
            .await
            .is_err());

        let mut bridge_rec = sample_server("helper", MCP_SCOPE_GLOBAL, None, None);
        bridge_rec.transport_kind = MCP_TRANSPORT_STDIO.to_owned();
        bridge_rec.transport_config_json = serde_json::to_string(&McpTransportConfig::Stdio {
            command: "/usr/local/bin/bot-swarm".to_owned(),
            args: vec!["internal-mcp-stdio".to_owned()],
            cwd: None,
            env: BTreeMap::new(),
            secret_env_keys: Vec::new(),
        })?;
        assert!(repo.upsert_server(bridge_rec).await.is_err());

        let mut token_rec = sample_server("helper2", MCP_SCOPE_GLOBAL, None, None);
        token_rec.transport_kind = MCP_TRANSPORT_STDIO.to_owned();
        token_rec.transport_config_json = serde_json::to_string(&McpTransportConfig::Stdio {
            command: "/bin/sh".to_owned(),
            args: vec!["-c".to_owned(), "echo hi".to_owned()],
            cwd: None,
            env: BTreeMap::from([("BS_MCP_SOCK".to_owned(), "/tmp/s.sock".to_owned())]),
            secret_env_keys: Vec::new(),
        })?;
        assert!(repo.upsert_server(token_rec).await.is_err());
        Ok(())
    }
}
