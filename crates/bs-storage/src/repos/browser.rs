//! Repositories for sandboxed browser settings, profiles, secret providers, policies,
//! metadata caches, and user handover requests (`Plan 13`).
//!
//! Only non-sensitive metadata and policies live in SQLite. Plaintext passwords, TOTP seeds,
//! 1Password Service Account tokens, and encrypted session payloads live in `bs-vault`.

use crate::db::StorageDb;
use crate::error::{Result, StorageError};
use bs_proto::{BrowserConfig, BrowserNetworkPolicy, BrowserProfileScope, BrowserSecretScope};
use chrono::Utc;
use rusqlite::{params, OptionalExtension, Row};
use serde::{Deserialize, Serialize};

/// Scope key for node-wide browser defaults in `browser_settings`.
pub const BROWSER_SCOPE_NODE: &str = "node";

/// Bot access modes for a managed browser secret.
pub const BOT_ACCESS_USE_ONLY: &str = "use_only";
pub const BOT_ACCESS_USE_AND_SAVE: &str = "use_and_save";
pub const BOT_ACCESS_DENIED: &str = "denied";

/// Statuses of a temporary user handover request.
pub const TAKEOVER_STATUS_PENDING: &str = "pending";
pub const TAKEOVER_STATUS_ACTIVE: &str = "active";
pub const TAKEOVER_STATUS_RETURNED: &str = "returned";
pub const TAKEOVER_STATUS_CANCELLED: &str = "cancelled";

/// Partial override stored for `node`, `bot:<id>`, or `project:<id>`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct BrowserSettingsOverride {
    pub scope_key: String,
    pub enabled: Option<bool>,
    pub profile_scope: Option<BrowserProfileScope>,
    pub network_policy: Option<BrowserNetworkPolicy>,
    pub secret_scopes: Option<Vec<BrowserSecretScope>>,
    pub updated_at_ms: i64,
}

/// Persistent browser profile row.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BrowserProfileRecord {
    pub profile_id: String,
    pub scope: BrowserProfileScope,
    pub bot_id: Option<String>,
    pub project_id: Option<String>,
    pub created_at_ms: i64,
    pub last_used_at_ms: i64,
}

/// Configured browser secret provider row (non-secret config only).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BrowserSecretProviderRecord {
    pub provider_id: String,
    pub kind: String,
    pub display_name: String,
    pub config_json: String,
    pub enabled: bool,
    pub read_only: bool,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
}

/// Access policy & non-sensitive metadata for one browser secret.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BrowserSecretPolicyRecord {
    pub secret_id: String,
    pub provider_id: String,
    pub external_item_id: String,
    pub kind: String,
    pub label: String,
    pub allowed_origins: Vec<String>,
    pub username_hint: Option<String>,
    pub has_totp: bool,
    pub scope: String,
    pub bot_id: Option<String>,
    pub project_id: Option<String>,
    pub bot_access: String,
    pub require_per_use_approval: bool,
    pub expires_at_ms: Option<i64>,
    pub last_used_at_ms: Option<i64>,
    pub last_used_by_bot: Option<String>,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
}

/// Cached non-sensitive provider item metadata (for rate-limited providers like 1Password).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BrowserSecretCacheRecord {
    pub provider_id: String,
    pub external_item_id: String,
    pub meta_json: String,
    pub fetched_at_ms: i64,
}

/// Persisted temporary user takeover request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BrowserTakeoverRecord {
    pub request_id: String,
    pub profile_id: String,
    pub tab_id: String,
    pub session_id: String,
    pub bot_id: Option<String>,
    pub project_id: Option<String>,
    pub reason: String,
    pub url: String,
    pub status: String,
    pub user_note: Option<String>,
    pub created_at_ms: i64,
    pub resolved_at_ms: Option<i64>,
}

/// Canonical profile ID for a `(scope, bot_id, project_id, session_id)` tuple.
pub fn canonical_profile_id(
    scope: BrowserProfileScope,
    bot_id: Option<&str>,
    project_id: Option<&str>,
    session_id: &str,
) -> Result<String> {
    let clean = |s: &str| -> String {
        s.chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                    c
                } else {
                    '_'
                }
            })
            .collect()
    };
    match scope {
        BrowserProfileScope::Bot => {
            let bot = bot_id
                .filter(|b| !b.is_empty())
                .map(clean)
                .unwrap_or_else(|| clean(session_id));
            Ok(format!("prof_bot_{bot}"))
        }
        BrowserProfileScope::Project => {
            let Some(proj) = project_id.filter(|p| !p.is_empty()) else {
                // Fall back to bot profile when a session has no Project ("No Project" chat).
                return canonical_profile_id(BrowserProfileScope::Bot, bot_id, None, session_id);
            };
            Ok(format!("prof_proj_{}", clean(proj)))
        }
        BrowserProfileScope::BotProject => {
            let bot = bot_id
                .filter(|b| !b.is_empty())
                .map(clean)
                .unwrap_or_else(|| clean(session_id));
            match project_id.filter(|p| !p.is_empty()) {
                // Length-prefix `bot` so `("a_b", "c")` and `("a", "b_c")` never collide.
                Some(proj) => Ok(format!("prof_bp_{}_{bot}__{}", bot.len(), clean(proj))),
                None => Ok(format!("prof_bot_{bot}")),
            }
        }
        BrowserProfileScope::Ephemeral => {
            if session_id.trim().is_empty() {
                return Err(StorageError::InvalidArgument(
                    "ephemeral browser profile requires a session_id".to_owned(),
                ));
            }
            Ok(format!("prof_eph_{}", clean(session_id)))
        }
    }
}

fn override_from_row(row: &Row<'_>) -> rusqlite::Result<BrowserSettingsOverride> {
    let profile_scope = row
        .get::<_, Option<String>>(2)?
        .and_then(|s| BrowserProfileScope::parse(&s));
    let network_policy = row
        .get::<_, Option<String>>(3)?
        .and_then(|s| BrowserNetworkPolicy::parse(&s));
    let secret_scopes = row
        .get::<_, Option<String>>(4)?
        .and_then(|s| serde_json::from_str::<Vec<BrowserSecretScope>>(&s).ok());
    Ok(BrowserSettingsOverride {
        scope_key: row.get(0)?,
        enabled: row.get::<_, Option<i64>>(1)?.map(|v| v != 0),
        profile_scope,
        network_policy,
        secret_scopes,
        updated_at_ms: row.get(5)?,
    })
}

fn profile_from_row(row: &Row<'_>) -> rusqlite::Result<BrowserProfileRecord> {
    let scope_raw: String = row.get(1)?;
    Ok(BrowserProfileRecord {
        profile_id: row.get(0)?,
        scope: BrowserProfileScope::parse(&scope_raw).unwrap_or_default(),
        bot_id: row.get(2)?,
        project_id: row.get(3)?,
        created_at_ms: row.get(4)?,
        last_used_at_ms: row.get(5)?,
    })
}

fn provider_from_row(row: &Row<'_>) -> rusqlite::Result<BrowserSecretProviderRecord> {
    Ok(BrowserSecretProviderRecord {
        provider_id: row.get(0)?,
        kind: row.get(1)?,
        display_name: row.get(2)?,
        config_json: row.get(3)?,
        enabled: row.get::<_, i64>(4)? != 0,
        read_only: row.get::<_, i64>(5)? != 0,
        created_at_ms: row.get(6)?,
        updated_at_ms: row.get(7)?,
    })
}

fn policy_from_row(row: &Row<'_>) -> rusqlite::Result<BrowserSecretPolicyRecord> {
    let origins_json: String = row.get(5)?;
    Ok(BrowserSecretPolicyRecord {
        secret_id: row.get(0)?,
        provider_id: row.get(1)?,
        external_item_id: row.get(2)?,
        kind: row.get(3)?,
        label: row.get(4)?,
        allowed_origins: serde_json::from_str(&origins_json).unwrap_or_default(),
        username_hint: row.get(6)?,
        has_totp: row.get::<_, i64>(7)? != 0,
        scope: row.get(8)?,
        bot_id: row.get(9)?,
        project_id: row.get(10)?,
        bot_access: row.get(11)?,
        require_per_use_approval: row.get::<_, i64>(12)? != 0,
        expires_at_ms: row.get(13)?,
        last_used_at_ms: row.get(14)?,
        last_used_by_bot: row.get(15)?,
        created_at_ms: row.get(16)?,
        updated_at_ms: row.get(17)?,
    })
}

fn takeover_from_row(row: &Row<'_>) -> rusqlite::Result<BrowserTakeoverRecord> {
    Ok(BrowserTakeoverRecord {
        request_id: row.get(0)?,
        profile_id: row.get(1)?,
        tab_id: row.get(2)?,
        session_id: row.get(3)?,
        bot_id: row.get(4)?,
        project_id: row.get(5)?,
        reason: row.get(6)?,
        url: row.get(7)?,
        status: row.get(8)?,
        user_note: row.get(9)?,
        created_at_ms: row.get(10)?,
        resolved_at_ms: row.get(11)?,
    })
}

/// Async SQLite repository for all browser & browser-secret tables.
#[derive(Clone)]
pub struct BrowserRepo {
    db: StorageDb,
}

impl BrowserRepo {
    pub fn new(db: StorageDb) -> Self {
        Self { db }
    }

    // --- Settings ------------------------------------------------------------------------

    /// Resolves effective [`BrowserConfig`] by layering `node` -> `project:<id>` -> `bot:<id>`.
    pub async fn resolve_config(
        &self,
        bot_id: Option<&str>,
        project_id: Option<&str>,
    ) -> Result<BrowserConfig> {
        self.db.ensure_migrated().await?;
        let mut keys = vec![BROWSER_SCOPE_NODE.to_owned()];
        if let Some(p) = project_id.filter(|s| !s.is_empty()) {
            keys.push(format!("project:{p}"));
        }
        if let Some(b) = bot_id.filter(|s| !s.is_empty()) {
            keys.push(format!("bot:{b}"));
        }
        self.db
            .read(move |conn| {
                let mut cfg = BrowserConfig::default();
                for key in keys {
                    let row = conn
                        .query_row(
                            "SELECT scope_key, enabled, profile_scope, network_policy, \
                             secret_scopes_json, updated_at_ms FROM browser_settings \
                             WHERE scope_key = ?1",
                            params![key],
                            override_from_row,
                        )
                        .optional()?;
                    if let Some(ov) = row {
                        if let Some(v) = ov.enabled {
                            cfg.enabled = v;
                        }
                        if let Some(v) = ov.profile_scope {
                            cfg.profile_scope = v;
                        }
                        if let Some(v) = ov.network_policy {
                            cfg.network_policy = v;
                        }
                        if let Some(v) = ov.secret_scopes {
                            cfg.secret_scopes = v;
                        }
                    }
                }
                Ok(cfg)
            })
            .await
    }

    /// Saves a node, project, or Bot browser settings override and writes an `audit_logs` row.
    pub async fn upsert_settings(
        &self,
        mut settings: BrowserSettingsOverride,
        actor: &str,
    ) -> Result<BrowserSettingsOverride> {
        self.db.ensure_migrated().await?;
        let now = Utc::now().timestamp_millis();
        settings.updated_at_ms = now;
        let actor = actor.to_owned();
        let out = settings.clone();
        self.db
            .write(move |conn| {
                let scopes_json = settings
                    .secret_scopes
                    .as_ref()
                    .map(serde_json::to_string)
                    .transpose()?;
                conn.execute(
                    "INSERT INTO browser_settings \
                     (scope_key, enabled, profile_scope, network_policy, secret_scopes_json, updated_at_ms) \
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6) \
                     ON CONFLICT(scope_key) DO UPDATE SET \
                       enabled = excluded.enabled, \
                       profile_scope = excluded.profile_scope, \
                       network_policy = excluded.network_policy, \
                       secret_scopes_json = excluded.secret_scopes_json, \
                       updated_at_ms = excluded.updated_at_ms",
                    params![
                        settings.scope_key,
                        settings.enabled.map(i64::from),
                        settings.profile_scope.map(|s| s.as_str()),
                        settings.network_policy.map(|n| n.as_str()),
                        scopes_json,
                        now,
                    ],
                )?;
                write_audit(conn, &actor, "browser.settings", &settings.scope_key, "allow", now)?;
                Ok(out)
            })
            .await
    }

    /// Removes project-scoped browser settings (`project:<project_id>`), if any exist.
    pub async fn delete_settings_for_project(&self, project_id: &str) -> Result<bool> {
        let scope_key = format!("project:{project_id}");
        self.db
            .write(move |conn| {
                let changed = conn.execute(
                    "DELETE FROM browser_settings WHERE scope_key = ?1",
                    params![scope_key],
                )?;
                Ok(changed > 0)
            })
            .await
    }

    // --- Profiles ------------------------------------------------------------------------

    /// Records or touches a persistent profile when a browser session opens it.
    pub async fn touch_profile(
        &self,
        profile_id: &str,
        scope: BrowserProfileScope,
        bot_id: Option<&str>,
        project_id: Option<&str>,
    ) -> Result<BrowserProfileRecord> {
        self.db.ensure_migrated().await?;
        let now = Utc::now().timestamp_millis();
        let profile_id = profile_id.to_owned();
        let bot_id = bot_id.map(ToOwned::to_owned);
        let project_id = project_id.map(ToOwned::to_owned);
        self.db
            .write(move |conn| {
                conn.execute(
                    "INSERT INTO browser_profiles \
                     (profile_id, scope, bot_id, project_id, created_at_ms, last_used_at_ms) \
                     VALUES (?1, ?2, ?3, ?4, ?5, ?5) \
                     ON CONFLICT(profile_id) DO UPDATE SET last_used_at_ms = excluded.last_used_at_ms",
                    params![profile_id, scope.as_str(), bot_id, project_id, now],
                )?;
                let rec = conn.query_row(
                    "SELECT profile_id, scope, bot_id, project_id, created_at_ms, last_used_at_ms \
                     FROM browser_profiles WHERE profile_id = ?1",
                    params![profile_id],
                    profile_from_row,
                )?;
                Ok(rec)
            })
            .await
    }

    /// Lists all tracked browser profiles, most recently used first.
    pub async fn list_profiles(&self) -> Result<Vec<BrowserProfileRecord>> {
        self.db.ensure_migrated().await?;
        self.db
            .read(|conn| {
                let mut stmt = conn.prepare(
                    "SELECT profile_id, scope, bot_id, project_id, created_at_ms, last_used_at_ms \
                     FROM browser_profiles ORDER BY last_used_at_ms DESC",
                )?;
                let rows = stmt.query_map([], profile_from_row)?;
                Ok(rows.collect::<std::result::Result<Vec<_>, _>>()?)
            })
            .await
    }

    /// Deletes a browser profile row.
    pub async fn delete_profile(&self, profile_id: &str, actor: &str) -> Result<bool> {
        self.db.ensure_migrated().await?;
        let profile_id = profile_id.to_owned();
        let actor = actor.to_owned();
        let now = Utc::now().timestamp_millis();
        self.db
            .write(move |conn| {
                let n = conn.execute(
                    "DELETE FROM browser_profiles WHERE profile_id = ?1",
                    params![profile_id],
                )?;
                if n > 0 {
                    write_audit(
                        conn,
                        &actor,
                        "browser.profile_delete",
                        &profile_id,
                        "allow",
                        now,
                    )?;
                }
                Ok(n > 0)
            })
            .await
    }

    // --- Secret Providers ----------------------------------------------------------------

    pub async fn upsert_provider(
        &self,
        record: BrowserSecretProviderRecord,
        actor: &str,
    ) -> Result<BrowserSecretProviderRecord> {
        self.db.ensure_migrated().await?;
        let now = Utc::now().timestamp_millis();
        let actor = actor.to_owned();
        self.db
            .write(move |conn| {
                conn.execute(
                    "INSERT INTO browser_secret_providers \
                     (provider_id, kind, display_name, config_json, enabled, read_only, created_at_ms, updated_at_ms) \
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?7) \
                     ON CONFLICT(provider_id) DO UPDATE SET \
                       display_name = excluded.display_name, \
                       config_json = excluded.config_json, \
                       enabled = excluded.enabled, \
                       read_only = excluded.read_only, \
                       updated_at_ms = excluded.updated_at_ms",
                    params![
                        record.provider_id,
                        record.kind,
                        record.display_name,
                        record.config_json,
                        i64::from(record.enabled),
                        i64::from(record.read_only),
                        now,
                    ],
                )?;
                write_audit(
                    conn,
                    &actor,
                    "secret_provider.connect",
                    &record.provider_id,
                    "allow",
                    now,
                )?;
                let saved = conn.query_row(
                    "SELECT provider_id, kind, display_name, config_json, enabled, read_only, \
                     created_at_ms, updated_at_ms FROM browser_secret_providers WHERE provider_id = ?1",
                    params![record.provider_id],
                    provider_from_row,
                )?;
                Ok(saved)
            })
            .await
    }

    pub async fn list_providers(&self) -> Result<Vec<BrowserSecretProviderRecord>> {
        self.db.ensure_migrated().await?;
        self.db
            .read(|conn| {
                let mut stmt = conn.prepare(
                    "SELECT provider_id, kind, display_name, config_json, enabled, read_only, \
                     created_at_ms, updated_at_ms FROM browser_secret_providers ORDER BY provider_id",
                )?;
                let rows = stmt.query_map([], provider_from_row)?;
                Ok(rows.collect::<std::result::Result<Vec<_>, _>>()?)
            })
            .await
    }

    pub async fn delete_provider(&self, provider_id: &str, actor: &str) -> Result<bool> {
        self.db.ensure_migrated().await?;
        let provider_id = provider_id.to_owned();
        let actor = actor.to_owned();
        let now = Utc::now().timestamp_millis();
        self.db
            .write(move |conn| {
                conn.execute(
                    "DELETE FROM browser_secret_policies WHERE provider_id = ?1",
                    params![provider_id],
                )?;
                conn.execute(
                    "DELETE FROM browser_secret_cache WHERE provider_id = ?1",
                    params![provider_id],
                )?;
                let n = conn.execute(
                    "DELETE FROM browser_secret_providers WHERE provider_id = ?1",
                    params![provider_id],
                )?;
                if n > 0 {
                    write_audit(
                        conn,
                        &actor,
                        "secret_provider.disconnect",
                        &provider_id,
                        "allow",
                        now,
                    )?;
                }
                Ok(n > 0)
            })
            .await
    }

    /// Removes any `browser_secret_policies` rows for `provider_id` whose `external_item_id` is
    /// no longer in `keep_external_ids` (used during provider sync to prune deleted remote items).
    pub async fn prune_provider_policies(
        &self,
        provider_id: &str,
        keep_external_ids: &[String],
    ) -> Result<usize> {
        self.db.ensure_migrated().await?;
        let provider_id = provider_id.to_owned();
        let keep: std::collections::HashSet<String> = keep_external_ids.iter().cloned().collect();
        self.db
            .write(move |conn| {
                let mut stmt = conn.prepare(
                    "SELECT secret_id, external_item_id FROM browser_secret_policies \
                     WHERE provider_id = ?1",
                )?;
                let existing: Vec<(String, String)> = stmt
                    .query_map(params![provider_id], |row| Ok((row.get(0)?, row.get(1)?)))?
                    .collect::<std::result::Result<Vec<_>, _>>()?;
                drop(stmt);
                let mut removed = 0usize;
                for (secret_id, ext_id) in existing {
                    if !keep.contains(&ext_id) {
                        removed += conn.execute(
                            "DELETE FROM browser_secret_policies WHERE secret_id = ?1",
                            params![secret_id],
                        )?;
                    }
                }
                Ok(removed)
            })
            .await
    }

    // --- Secret Policies -----------------------------------------------------------------

    pub async fn upsert_secret_policy(
        &self,
        mut policy: BrowserSecretPolicyRecord,
        actor: &str,
    ) -> Result<BrowserSecretPolicyRecord> {
        self.db.ensure_migrated().await?;
        let now = Utc::now().timestamp_millis();
        let actor = actor.to_owned();
        self.db
            .write(move |conn| {
                // If a row already exists for `(provider_id, external_item_id)` with a different
                // `secret_id`, reuse its `secret_id` so upsert updates cleanly instead of hitting
                // the `UNIQUE(provider_id, external_item_id)` constraint.
                let existing_id: Option<String> = conn
                    .query_row(
                        "SELECT secret_id FROM browser_secret_policies \
                         WHERE provider_id = ?1 AND external_item_id = ?2",
                        params![policy.provider_id, policy.external_item_id],
                        |row| row.get(0),
                    )
                    .optional()?;
                if let Some(id) = existing_id {
                    policy.secret_id = id;
                }
                let origins_json = serde_json::to_string(&policy.allowed_origins)?;
                conn.execute(
                    "INSERT INTO browser_secret_policies \
                     (secret_id, provider_id, external_item_id, kind, label, allowed_origins_json, \
                      username_hint, has_totp, scope, bot_id, project_id, bot_access, \
                      require_per_use_approval, expires_at_ms, last_used_at_ms, last_used_by_bot, \
                      created_at_ms, updated_at_ms) \
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?17) \
                     ON CONFLICT(secret_id) DO UPDATE SET \
                       label = excluded.label, \
                       allowed_origins_json = excluded.allowed_origins_json, \
                       username_hint = excluded.username_hint, \
                       has_totp = excluded.has_totp, \
                       scope = excluded.scope, \
                       bot_id = excluded.bot_id, \
                       project_id = excluded.project_id, \
                       bot_access = excluded.bot_access, \
                       require_per_use_approval = excluded.require_per_use_approval, \
                       expires_at_ms = excluded.expires_at_ms, \
                       updated_at_ms = excluded.updated_at_ms",
                    params![
                        policy.secret_id,
                        policy.provider_id,
                        policy.external_item_id,
                        policy.kind,
                        policy.label,
                        origins_json,
                        policy.username_hint,
                        i64::from(policy.has_totp),
                        policy.scope,
                        policy.bot_id,
                        policy.project_id,
                        policy.bot_access,
                        i64::from(policy.require_per_use_approval),
                        policy.expires_at_ms,
                        policy.last_used_at_ms,
                        policy.last_used_by_bot,
                        now,
                    ],
                )?;
                write_audit(
                    conn,
                    &actor,
                    "browser.secret_policy_set",
                    &policy.secret_id,
                    "allow",
                    now,
                )?;
                let saved = conn.query_row(
                    "SELECT secret_id, provider_id, external_item_id, kind, label, allowed_origins_json, \
                     username_hint, has_totp, scope, bot_id, project_id, bot_access, \
                     require_per_use_approval, expires_at_ms, last_used_at_ms, last_used_by_bot, \
                     created_at_ms, updated_at_ms FROM browser_secret_policies WHERE secret_id = ?1",
                    params![policy.secret_id],
                    policy_from_row,
                )?;
                Ok(saved)
            })
            .await
    }

    pub async fn get_secret_policy(
        &self,
        secret_id: &str,
    ) -> Result<Option<BrowserSecretPolicyRecord>> {
        self.db.ensure_migrated().await?;
        let secret_id = secret_id.to_owned();
        self.db
            .read(move |conn| {
                Ok(conn
                    .query_row(
                        "SELECT secret_id, provider_id, external_item_id, kind, label, allowed_origins_json, \
                         username_hint, has_totp, scope, bot_id, project_id, bot_access, \
                         require_per_use_approval, expires_at_ms, last_used_at_ms, last_used_by_bot, \
                         created_at_ms, updated_at_ms FROM browser_secret_policies WHERE secret_id = ?1",
                        params![secret_id],
                        policy_from_row,
                    )
                    .optional()?)
            })
            .await
    }

    pub async fn list_secret_policies(&self) -> Result<Vec<BrowserSecretPolicyRecord>> {
        self.db.ensure_migrated().await?;
        self.db
            .read(|conn| {
                let mut stmt = conn.prepare(
                    "SELECT secret_id, provider_id, external_item_id, kind, label, allowed_origins_json, \
                     username_hint, has_totp, scope, bot_id, project_id, bot_access, \
                     require_per_use_approval, expires_at_ms, last_used_at_ms, last_used_by_bot, \
                     created_at_ms, updated_at_ms FROM browser_secret_policies ORDER BY label",
                )?;
                let rows = stmt.query_map([], policy_from_row)?;
                Ok(rows.collect::<std::result::Result<Vec<_>, _>>()?)
            })
            .await
    }

    pub async fn record_secret_use(&self, secret_id: &str, bot_id: &str) -> Result<()> {
        self.db.ensure_migrated().await?;
        let secret_id = secret_id.to_owned();
        let bot_id = bot_id.to_owned();
        let now = Utc::now().timestamp_millis();
        self.db
            .write(move |conn| {
                conn.execute(
                    "UPDATE browser_secret_policies SET last_used_at_ms = ?1, last_used_by_bot = ?2 \
                     WHERE secret_id = ?3",
                    params![now, bot_id, secret_id],
                )?;
                write_audit(conn, &bot_id, "browser.secret_fill", &secret_id, "allow", now)?;
                Ok(())
            })
            .await
    }

    pub async fn delete_secret_policy(&self, secret_id: &str, actor: &str) -> Result<bool> {
        self.db.ensure_migrated().await?;
        let secret_id = secret_id.to_owned();
        let actor = actor.to_owned();
        let now = Utc::now().timestamp_millis();
        self.db
            .write(move |conn| {
                let n = conn.execute(
                    "DELETE FROM browser_secret_policies WHERE secret_id = ?1",
                    params![secret_id],
                )?;
                if n > 0 {
                    write_audit(
                        conn,
                        &actor,
                        "browser.secret_delete",
                        &secret_id,
                        "allow",
                        now,
                    )?;
                }
                Ok(n > 0)
            })
            .await
    }

    // --- Metadata Cache ------------------------------------------------------------------

    pub async fn replace_provider_cache(
        &self,
        provider_id: &str,
        items: Vec<(String, String)>,
    ) -> Result<()> {
        self.db.ensure_migrated().await?;
        let provider_id = provider_id.to_owned();
        let now = Utc::now().timestamp_millis();
        self.db
            .write(move |conn| {
                let tx = conn.transaction()?;
                tx.execute(
                    "DELETE FROM browser_secret_cache WHERE provider_id = ?1",
                    params![provider_id],
                )?;
                for (external_item_id, meta_json) in items {
                    tx.execute(
                        "INSERT INTO browser_secret_cache \
                         (provider_id, external_item_id, meta_json, fetched_at_ms) \
                         VALUES (?1, ?2, ?3, ?4)",
                        params![provider_id, external_item_id, meta_json, now],
                    )?;
                }
                tx.commit()?;
                Ok(())
            })
            .await
    }

    pub async fn list_provider_cache(
        &self,
        provider_id: &str,
    ) -> Result<Vec<BrowserSecretCacheRecord>> {
        self.db.ensure_migrated().await?;
        let provider_id = provider_id.to_owned();
        self.db
            .read(move |conn| {
                let mut stmt = conn.prepare(
                    "SELECT provider_id, external_item_id, meta_json, fetched_at_ms \
                     FROM browser_secret_cache WHERE provider_id = ?1 ORDER BY external_item_id",
                )?;
                let rows = stmt.query_map(params![provider_id], |row| {
                    Ok(BrowserSecretCacheRecord {
                        provider_id: row.get(0)?,
                        external_item_id: row.get(1)?,
                        meta_json: row.get(2)?,
                        fetched_at_ms: row.get(3)?,
                    })
                })?;
                Ok(rows.collect::<std::result::Result<Vec<_>, _>>()?)
            })
            .await
    }

    // --- Takeover Requests ---------------------------------------------------------------

    pub async fn create_takeover(
        &self,
        mut req: BrowserTakeoverRecord,
    ) -> Result<BrowserTakeoverRecord> {
        self.db.ensure_migrated().await?;
        let now = Utc::now().timestamp_millis();
        req.created_at_ms = now;
        req.status = TAKEOVER_STATUS_PENDING.to_owned();
        let out = req.clone();
        self.db
            .write(move |conn| {
                conn.execute(
                    "INSERT INTO browser_takeover_requests \
                     (request_id, profile_id, tab_id, session_id, bot_id, project_id, reason, url, \
                      status, user_note, created_at_ms, resolved_at_ms) \
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
                    params![
                        req.request_id,
                        req.profile_id,
                        req.tab_id,
                        req.session_id,
                        req.bot_id,
                        req.project_id,
                        req.reason,
                        req.url,
                        req.status,
                        req.user_note,
                        now,
                        req.resolved_at_ms,
                    ],
                )?;
                let actor = req.bot_id.as_deref().unwrap_or(&req.session_id);
                write_audit(
                    conn,
                    actor,
                    "browser.takeover_request",
                    &req.request_id,
                    "allow",
                    now,
                )?;
                Ok(out)
            })
            .await
    }

    pub async fn update_takeover_status(
        &self,
        request_id: &str,
        status: &str,
        user_note: Option<String>,
        actor: &str,
    ) -> Result<Option<BrowserTakeoverRecord>> {
        self.db.ensure_migrated().await?;
        let request_id = request_id.to_owned();
        let status = status.to_owned();
        let actor = actor.to_owned();
        let now = Utc::now().timestamp_millis();
        let resolved_at = matches!(
            status.as_str(),
            TAKEOVER_STATUS_RETURNED | TAKEOVER_STATUS_CANCELLED
        )
        .then_some(now);
        self.db
            .write(move |conn| {
                let n = conn.execute(
                    "UPDATE browser_takeover_requests \
                     SET status = ?1, user_note = COALESCE(?2, user_note), \
                         resolved_at_ms = COALESCE(?3, resolved_at_ms) \
                     WHERE request_id = ?4",
                    params![status, user_note, resolved_at, request_id],
                )?;
                if n == 0 {
                    return Ok(None);
                }
                let action = if status == TAKEOVER_STATUS_ACTIVE {
                    "browser.takeover_start"
                } else {
                    "browser.takeover_end"
                };
                write_audit(conn, &actor, action, &request_id, "allow", now)?;
                let rec = conn
                    .query_row(
                        "SELECT request_id, profile_id, tab_id, session_id, bot_id, project_id, \
                         reason, url, status, user_note, created_at_ms, resolved_at_ms \
                         FROM browser_takeover_requests WHERE request_id = ?1",
                        params![request_id],
                        takeover_from_row,
                    )
                    .optional()?;
                Ok(rec)
            })
            .await
    }

    pub async fn list_pending_takeovers(&self) -> Result<Vec<BrowserTakeoverRecord>> {
        self.db.ensure_migrated().await?;
        self.db
            .read(|conn| {
                let mut stmt = conn.prepare(
                    "SELECT request_id, profile_id, tab_id, session_id, bot_id, project_id, \
                     reason, url, status, user_note, created_at_ms, resolved_at_ms \
                     FROM browser_takeover_requests \
                     WHERE status IN ('pending', 'active') \
                     ORDER BY created_at_ms ASC",
                )?;
                let rows = stmt.query_map([], takeover_from_row)?;
                Ok(rows.collect::<std::result::Result<Vec<_>, _>>()?)
            })
            .await
    }

    /// Appends one audit log row for a browser file/security action.
    pub async fn record_audit(
        &self,
        actor: &str,
        action_kind: &str,
        target: &str,
        decision: &str,
    ) -> Result<()> {
        self.db.ensure_migrated().await?;
        let actor = actor.to_owned();
        let action_kind = action_kind.to_owned();
        let target = target.to_owned();
        let decision = decision.to_owned();
        let now = Utc::now().timestamp_millis();
        self.db
            .write(move |conn| write_audit(conn, &actor, &action_kind, &target, &decision, now))
            .await
    }

    /// Cancels all lingering `'pending'` or `'active'` takeover rows (used on startup recovery
    /// so takeovers orphaned by a prior crash/restart never become undismissable ghost cards).
    pub async fn cancel_all_pending_takeovers(&self, actor: &str) -> Result<usize> {
        self.db.ensure_migrated().await?;
        let actor = actor.to_owned();
        let now = Utc::now().timestamp_millis();
        self.db
            .write(move |conn| {
                let n = conn.execute(
                    "UPDATE browser_takeover_requests \
                     SET status = ?1, resolved_at_ms = ?2, \
                         user_note = COALESCE(user_note, 'Cancelled on restart') \
                     WHERE status IN ('pending', 'active')",
                    params![TAKEOVER_STATUS_CANCELLED, now],
                )?;
                if n > 0 {
                    write_audit(
                        conn,
                        &actor,
                        "browser.takeover_recover_cancel",
                        &format!("count:{n}"),
                        "allow",
                        now,
                    )?;
                }
                Ok(n)
            })
            .await
    }
}

fn write_audit(
    conn: &rusqlite::Connection,
    actor: &str,
    action_kind: &str,
    target: &str,
    decision: &str,
    timestamp_ms: i64,
) -> Result<()> {
    conn.execute(
        "INSERT INTO audit_logs (timestamp_ms, actor, action_kind, target, decision, details_json) \
         VALUES (?1, ?2, ?3, ?4, ?5, '{}')",
        params![timestamp_ms, actor, action_kind, target, decision],
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn browser_settings_layering_and_defaults() -> anyhow::Result<()> {
        let db = StorageDb::open_in_memory().await?;
        let repo = db.browser();

        // Defaults: enabled, bot profile scope, open_public network policy.
        let def = repo.resolve_config(Some("bot_a"), Some("proj_1")).await?;
        assert!(def.enabled);
        assert_eq!(def.profile_scope, BrowserProfileScope::Bot);
        assert_eq!(def.network_policy, BrowserNetworkPolicy::OpenPublic);

        // Node switches to proxy_allowlist; project overrides back to open_public.
        repo.upsert_settings(
            BrowserSettingsOverride {
                scope_key: BROWSER_SCOPE_NODE.to_owned(),
                network_policy: Some(BrowserNetworkPolicy::ProxyAllowlist),
                ..BrowserSettingsOverride::default()
            },
            "user",
        )
        .await?;
        let strict = repo.resolve_config(Some("bot_a"), Some("proj_1")).await?;
        assert_eq!(strict.network_policy, BrowserNetworkPolicy::ProxyAllowlist);

        repo.upsert_settings(
            BrowserSettingsOverride {
                scope_key: "bot:bot_a".to_owned(),
                profile_scope: Some(BrowserProfileScope::BotProject),
                network_policy: Some(BrowserNetworkPolicy::OpenPublic),
                ..BrowserSettingsOverride::default()
            },
            "user",
        )
        .await?;
        let overridden = repo.resolve_config(Some("bot_a"), Some("proj_1")).await?;
        assert_eq!(overridden.profile_scope, BrowserProfileScope::BotProject);
        assert_eq!(overridden.network_policy, BrowserNetworkPolicy::OpenPublic);
        Ok(())
    }

    #[test]
    fn canonical_profile_ids_respect_scopes() -> anyhow::Result<()> {
        assert_eq!(
            canonical_profile_id(
                BrowserProfileScope::Bot,
                Some("bot_qa"),
                Some("proj_acme"),
                "sess_1"
            )?,
            "prof_bot_bot_qa"
        );
        assert_eq!(
            canonical_profile_id(
                BrowserProfileScope::Project,
                Some("bot_qa"),
                Some("proj_acme"),
                "sess_1"
            )?,
            "prof_proj_proj_acme"
        );
        assert_eq!(
            canonical_profile_id(
                BrowserProfileScope::BotProject,
                Some("bot_qa"),
                Some("proj_acme"),
                "sess_1"
            )?,
            "prof_bp_6_bot_qa__proj_acme"
        );
        // Delimiter collision freedom: ("a_b", "c") != ("a", "b_c")
        assert_ne!(
            canonical_profile_id(
                BrowserProfileScope::BotProject,
                Some("a_b"),
                Some("c"),
                "s1"
            )?,
            canonical_profile_id(
                BrowserProfileScope::BotProject,
                Some("a"),
                Some("b_c"),
                "s1"
            )?,
        );
        assert_eq!(
            canonical_profile_id(
                BrowserProfileScope::Ephemeral,
                Some("bot_qa"),
                None,
                "sess_1"
            )?,
            "prof_eph_sess_1"
        );
        Ok(())
    }
}
