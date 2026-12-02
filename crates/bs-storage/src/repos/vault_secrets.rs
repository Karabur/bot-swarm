//! Metadata of the vault secrets that Bots may use (`T2.1`, `SEC-U3`).
//!
//! Only names and sink policies are stored here, never a value. The value lives in the secret
//! store. Every change goes through Core code that also writes an `audit_logs` row.

use crate::db::StorageDb;
use crate::error::{Result, StorageError};
use chrono::Utc;
use rusqlite::{params, OptionalExtension, Row};
use serde::{Deserialize, Serialize};

/// Prefix of the vault names of Bot secrets. Other vault entries (provider sign-ins, SSH keys,
/// GitHub tokens, extension secrets) use other prefixes, so a Bot cannot name them.
pub const BOT_SECRET_NAME_PREFIX: &str = "bot.";

/// Where a Bot secret may be used.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct VaultSecretRecord {
    /// Name the user gave the secret (`stripe_prod`). Bots list it in `allowed_secrets`.
    pub name: String,
    /// Hosts that may receive the secret over HTTPS.
    pub allowed_domains: Vec<String>,
    /// Whether the secret may answer a `sudo` password prompt.
    pub allow_sudo_askpass: bool,
    /// Whether the secret may be used as an SSH key.
    pub allow_ssh_key: bool,
    /// Whether each use needs the user's approval.
    pub require_per_use_approval: bool,
    /// Free text shown in Settings.
    pub note: String,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
}

impl VaultSecretRecord {
    /// The name of the secret in the secret store.
    pub fn vault_name(&self) -> String {
        bot_secret_vault_name(&self.name)
    }
}

/// The name in the secret store of the Bot secret `name`.
pub fn bot_secret_vault_name(name: &str) -> String {
    format!("{BOT_SECRET_NAME_PREFIX}{name}")
}

/// Checks a Bot secret name: letters, digits, `_`, `-` and `.`, at most 64 characters.
pub fn validate_bot_secret_name(name: &str) -> Result<()> {
    let ok = !name.is_empty()
        && name.len() <= 64
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'));
    if ok {
        Ok(())
    } else {
        Err(StorageError::InvalidArgument(format!(
            "secret name `{name}`: use 1 to 64 letters, digits, `_`, `-` or `.`"
        )))
    }
}

/// Normalizes a host name for the sink policy: lower case, no scheme, path, port or final dot.
pub fn normalize_secret_domain(raw: &str) -> Result<String> {
    let trimmed = raw.trim().to_ascii_lowercase();
    let without_scheme = trimmed
        .strip_prefix("https://")
        .or_else(|| trimmed.strip_prefix("http://"))
        .unwrap_or(&trimmed);
    let host = without_scheme
        .split(['/', '?', '#'])
        .next()
        .unwrap_or_default()
        .trim_end_matches('.');
    let valid = !host.is_empty()
        && !host.contains(':')
        && !host.starts_with('.')
        && host
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '.'));
    if valid {
        Ok(host.to_owned())
    } else {
        Err(StorageError::InvalidArgument(format!(
            "`{raw}` is not a host name (example: api.stripe.com)"
        )))
    }
}

fn record_from_row(row: &Row<'_>) -> rusqlite::Result<VaultSecretRecord> {
    let domains_json: String = row.get(1)?;
    Ok(VaultSecretRecord {
        name: row.get(0)?,
        allowed_domains: serde_json::from_str(&domains_json).unwrap_or_default(),
        allow_sudo_askpass: row.get::<_, i64>(2)? != 0,
        allow_ssh_key: row.get::<_, i64>(3)? != 0,
        require_per_use_approval: row.get::<_, i64>(4)? != 0,
        note: row.get(5)?,
        created_at_ms: row.get(6)?,
        updated_at_ms: row.get(7)?,
    })
}

const SELECT_COLUMNS: &str = "SELECT name, allowed_domains_json, allow_sudo_askpass, \
     allow_ssh_key, require_per_use_approval, note, created_at_ms, updated_at_ms FROM vault_secrets";

/// Repository for [`VaultSecretRecord`]s.
#[derive(Clone)]
pub struct VaultSecretsRepo {
    db: StorageDb,
}

impl VaultSecretsRepo {
    pub fn new(db: StorageDb) -> Self {
        Self { db }
    }

    /// All Bot secrets, sorted by name.
    pub async fn list(&self) -> Result<Vec<VaultSecretRecord>> {
        self.db.ensure_migrated().await?;
        self.db
            .read(|conn| {
                let mut stmt = conn.prepare(&format!("{SELECT_COLUMNS} ORDER BY name"))?;
                let rows = stmt.query_map([], record_from_row)?;
                Ok(rows.collect::<std::result::Result<Vec<_>, _>>()?)
            })
            .await
    }

    /// The Bot secret `name`, if it exists.
    pub async fn get(&self, name: &str) -> Result<Option<VaultSecretRecord>> {
        self.db.ensure_migrated().await?;
        let name = name.to_owned();
        self.db
            .read(move |conn| {
                Ok(conn
                    .query_row(
                        &format!("{SELECT_COLUMNS} WHERE name = ?1"),
                        params![name],
                        record_from_row,
                    )
                    .optional()?)
            })
            .await
    }

    /// Creates or replaces the metadata of `record.name` and writes an audit row. The domains
    /// are normalized. Returns the stored record.
    pub async fn upsert(
        &self,
        record: &VaultSecretRecord,
        actor: &str,
    ) -> Result<VaultSecretRecord> {
        validate_bot_secret_name(&record.name)?;
        let mut domains = record
            .allowed_domains
            .iter()
            .map(|d| normalize_secret_domain(d))
            .collect::<Result<Vec<_>>>()?;
        domains.sort();
        domains.dedup();
        let mut stored = record.clone();
        stored.allowed_domains = domains;
        stored.note = stored.note.trim().to_owned();
        self.db.ensure_migrated().await?;
        let actor = actor.to_owned();
        let to_write = stored.clone();
        let created_at_ms = self
            .db
            .write(move |conn| {
                let tx = conn.transaction()?;
                let now = Utc::now().timestamp_millis();
                let created: Option<i64> = tx
                    .query_row(
                        "SELECT created_at_ms FROM vault_secrets WHERE name = ?1",
                        params![to_write.name],
                        |row| row.get(0),
                    )
                    .optional()?;
                let created_at_ms = created.unwrap_or(now);
                let domains_json = serde_json::to_string(&to_write.allowed_domains)
                    .map_err(|e| StorageError::InvalidArgument(e.to_string()))?;
                tx.execute(
                    "INSERT INTO vault_secrets (name, allowed_domains_json, allow_sudo_askpass,
                         allow_ssh_key, require_per_use_approval, note, created_at_ms, updated_at_ms)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
                     ON CONFLICT(name) DO UPDATE SET
                         allowed_domains_json = excluded.allowed_domains_json,
                         allow_sudo_askpass = excluded.allow_sudo_askpass,
                         allow_ssh_key = excluded.allow_ssh_key,
                         require_per_use_approval = excluded.require_per_use_approval,
                         note = excluded.note,
                         updated_at_ms = excluded.updated_at_ms",
                    params![
                        to_write.name,
                        domains_json,
                        i64::from(to_write.allow_sudo_askpass),
                        i64::from(to_write.allow_ssh_key),
                        i64::from(to_write.require_per_use_approval),
                        to_write.note,
                        created_at_ms,
                        now
                    ],
                )?;
                let details = serde_json::json!({
                    "allowed_domains": to_write.allowed_domains,
                    "allow_sudo_askpass": to_write.allow_sudo_askpass,
                    "allow_ssh_key": to_write.allow_ssh_key,
                    "require_per_use_approval": to_write.require_per_use_approval,
                })
                .to_string();
                tx.execute(
                    "INSERT INTO audit_logs (timestamp_ms, actor, action_kind, target, decision, details_json)
                     VALUES (?1, ?2, 'vault_secret_set', ?3, 'applied', ?4)",
                    params![now, actor, format!("vault_secret:{}", to_write.name), details],
                )?;
                tx.commit()?;
                Ok(created_at_ms)
            })
            .await?;
        stored.created_at_ms = created_at_ms;
        stored.updated_at_ms = Utc::now().timestamp_millis();
        Ok(stored)
    }

    /// Deletes the metadata of `name` and writes an audit row. Returns `false` if it did not
    /// exist.
    pub async fn delete(&self, name: &str, actor: &str) -> Result<bool> {
        self.db.ensure_migrated().await?;
        let name = name.to_owned();
        let actor = actor.to_owned();
        self.db
            .write(move |conn| {
                let tx = conn.transaction()?;
                let removed = tx.execute("DELETE FROM vault_secrets WHERE name = ?1", params![name])?;
                if removed > 0 {
                    tx.execute(
                        "INSERT INTO audit_logs (timestamp_ms, actor, action_kind, target, decision, details_json)
                         VALUES (?1, ?2, 'vault_secret_delete', ?3, 'applied', '{}')",
                        params![Utc::now().timestamp_millis(), actor, format!("vault_secret:{name}")],
                    )?;
                }
                tx.commit()?;
                Ok(removed > 0)
            })
            .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::Result;

    #[tokio::test]
    async fn upsert_normalizes_lists_and_deletes_with_audit() -> Result<()> {
        let db = StorageDb::open_in_memory().await?;
        let repo = db.vault_secrets();
        let stored = repo
            .upsert(
                &VaultSecretRecord {
                    name: "stripe_prod".to_owned(),
                    allowed_domains: vec![
                        "https://API.Stripe.com/v1".to_owned(),
                        "api.stripe.com".to_owned(),
                    ],
                    note: "  billing  ".to_owned(),
                    ..VaultSecretRecord::default()
                },
                "user",
            )
            .await?;
        assert_eq!(stored.allowed_domains, vec!["api.stripe.com".to_owned()]);
        assert_eq!(stored.note, "billing");
        assert_eq!(stored.vault_name(), "bot.stripe_prod");

        let fetched = repo.get("stripe_prod").await?.expect("stored");
        assert_eq!(fetched.allowed_domains, vec!["api.stripe.com".to_owned()]);
        assert_eq!(repo.list().await?.len(), 1);

        assert!(repo.delete("stripe_prod", "user").await?);
        assert!(!repo.delete("stripe_prod", "user").await?);
        assert!(repo.get("stripe_prod").await?.is_none());

        let audit = db
            .audit()
            .query_audit_logs(&crate::repos::AuditLogQuery {
                limit: 50,
                ..crate::repos::AuditLogQuery::default()
            })
            .await?;
        let kinds: Vec<&str> = audit.iter().map(|r| r.action_kind.as_str()).collect();
        assert!(kinds.contains(&"vault_secret_set"), "{kinds:?}");
        assert!(kinds.contains(&"vault_secret_delete"), "{kinds:?}");
        Ok(())
    }

    #[test]
    fn names_and_domains_are_checked() {
        assert!(validate_bot_secret_name("stripe_prod").is_ok());
        assert!(validate_bot_secret_name("bad name").is_err());
        assert!(validate_bot_secret_name("a:b").is_err());
        assert!(validate_bot_secret_name("").is_err());
        assert!(normalize_secret_domain("evil.com:8443").is_err());
        assert!(normalize_secret_domain("*.example.com").is_err());
        assert_eq!(
            normalize_secret_domain("http://Example.COM./x")
                .ok()
                .as_deref(),
            Some("example.com")
        );
    }
}
