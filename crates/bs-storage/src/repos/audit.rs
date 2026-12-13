//! Repository for the `audit_logs` table.

use crate::db::StorageDb;
use crate::error::Result;
use rusqlite::{params, Row};

/// Input payload for appending a structured audit entry to `audit_logs`.
#[derive(Debug, Clone, PartialEq)]
pub struct NewAuditLog {
    pub timestamp_ms: i64,
    pub actor: String,
    pub action_kind: String,
    pub target: String,
    pub decision: String,
    pub details: serde_json::Value,
}

/// Persisted row in `audit_logs`.
#[derive(Debug, Clone, PartialEq)]
pub struct AuditLogRecord {
    pub id: i64,
    pub timestamp_ms: i64,
    pub actor: String,
    pub action_kind: String,
    pub target: String,
    pub decision: String,
    pub details: serde_json::Value,
}

/// Maximum page size accepted by [`AuditRepo::query_audit_logs`].
pub const MAX_AUDIT_PAGE_SIZE: usize = 500;

/// Filtered, keyset-paginated audit log query (newest first).
///
/// Text filters match case-insensitively as substrings; `decision` matches exactly.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AuditLogQuery {
    /// Only return rows with `id < before_id` (keyset pagination cursor).
    pub before_id: Option<i64>,
    /// Page size (clamped to `1..=MAX_AUDIT_PAGE_SIZE`).
    pub limit: usize,
    /// Substring filter on `actor`.
    pub actor: Option<String>,
    /// Substring filter on `action_kind`.
    pub action_kind: Option<String>,
    /// Exact filter on `decision`.
    pub decision: Option<String>,
    /// Substring filter across `actor`, `action_kind`, `target`, `decision`, and `details_json`.
    pub text: Option<String>,
}

/// Async repository for append-only audit logs.
#[derive(Debug, Clone)]
pub struct AuditRepo {
    db: StorageDb,
}

impl AuditRepo {
    pub fn new(db: StorageDb) -> Self {
        Self { db }
    }

    /// Inserts a new audit entry and returns its autoincrement row ID.
    pub async fn insert_audit_log(&self, entry: &NewAuditLog) -> Result<i64> {
        let timestamp_ms = entry.timestamp_ms;
        let actor = entry.actor.clone();
        let action_kind = entry.action_kind.clone();
        let target = entry.target.clone();
        let decision = entry.decision.clone();
        let details_json = serde_json::to_string(&entry.details)?;

        self.db
            .write(move |conn| {
                conn.execute(
                    "INSERT INTO audit_logs (timestamp_ms, actor, action_kind, target, decision, details_json)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                    params![
                        timestamp_ms,
                        actor,
                        action_kind,
                        target,
                        decision,
                        details_json
                    ],
                )?;
                Ok(conn.last_insert_rowid())
            })
            .await
    }

    /// Lists audit log records newest first, optionally filtered by `action_kind` and `limit`.
    pub async fn list_audit_logs(
        &self,
        limit: Option<usize>,
        action_kind: Option<&str>,
    ) -> Result<Vec<AuditLogRecord>> {
        let kind = action_kind.map(ToOwned::to_owned);
        let limit_val = limit.map(|l| l as i64).unwrap_or(-1);

        self.db
            .read(move |conn| {
                let mut stmt = conn.prepare(
                    "SELECT id, timestamp_ms, actor, action_kind, target, decision, details_json
                     FROM audit_logs
                     WHERE (?1 IS NULL OR action_kind = ?1)
                     ORDER BY id DESC
                     LIMIT ?2",
                )?;
                let rows = stmt.query_map(params![kind, limit_val], RawAuditRow::from_row)?;
                let mut out = Vec::new();
                for row in rows {
                    out.push(row?.into_record()?);
                }
                Ok(out)
            })
            .await
    }

    /// Pages audit log records newest first with optional filters (see [`AuditLogQuery`]).
    pub async fn query_audit_logs(&self, query: &AuditLogQuery) -> Result<Vec<AuditLogRecord>> {
        let limit = query.limit.clamp(1, MAX_AUDIT_PAGE_SIZE) as i64;
        let before_id = query.before_id;
        let actor = non_empty(query.actor.as_ref()).map(|v| like_pattern(&v));
        let action_kind = non_empty(query.action_kind.as_ref()).map(|v| like_pattern(&v));
        let decision = non_empty(query.decision.as_ref());
        let text = non_empty(query.text.as_ref()).map(|v| like_pattern(&v));

        self.db
            .read(move |conn| {
                let mut stmt = conn.prepare(
                    "SELECT id, timestamp_ms, actor, action_kind, target, decision, details_json
                     FROM audit_logs
                     WHERE (?1 IS NULL OR id < ?1)
                       AND (?2 IS NULL OR actor LIKE ?2 ESCAPE '\\')
                       AND (?3 IS NULL OR action_kind LIKE ?3 ESCAPE '\\')
                       AND (?4 IS NULL OR decision = ?4)
                       AND (?5 IS NULL
                            OR actor LIKE ?5 ESCAPE '\\'
                            OR action_kind LIKE ?5 ESCAPE '\\'
                            OR target LIKE ?5 ESCAPE '\\'
                            OR decision LIKE ?5 ESCAPE '\\'
                            OR details_json LIKE ?5 ESCAPE '\\')
                     ORDER BY id DESC
                     LIMIT ?6",
                )?;
                let rows = stmt.query_map(
                    params![before_id, actor, action_kind, decision, text, limit],
                    RawAuditRow::from_row,
                )?;
                let mut out = Vec::new();
                for row in rows {
                    out.push(row?.into_record_lenient());
                }
                Ok(out)
            })
            .await
    }
}

fn non_empty(value: Option<&String>) -> Option<String> {
    value.map(|v| v.trim().to_owned()).filter(|v| !v.is_empty())
}

/// Builds a `LIKE` pattern matching `needle` as a literal substring (escape char `\\`).
fn like_pattern(needle: &str) -> String {
    let mut out = String::with_capacity(needle.len() + 2);
    out.push('%');
    for ch in needle.chars() {
        if matches!(ch, '%' | '_' | '\\') {
            out.push('\\');
        }
        out.push(ch);
    }
    out.push('%');
    out
}

struct RawAuditRow {
    id: i64,
    timestamp_ms: i64,
    actor: String,
    action_kind: String,
    target: String,
    decision: String,
    details_json: String,
}

impl RawAuditRow {
    fn from_row(row: &Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            id: row.get(0)?,
            timestamp_ms: row.get(1)?,
            actor: row.get(2)?,
            action_kind: row.get(3)?,
            target: row.get(4)?,
            decision: row.get(5)?,
            details_json: row.get(6)?,
        })
    }

    /// Like [`Self::into_record`] but keeps malformed `details_json` as a plain string
    /// instead of failing the whole page.
    fn into_record_lenient(self) -> AuditLogRecord {
        let details = serde_json::from_str(&self.details_json)
            .unwrap_or(serde_json::Value::String(self.details_json));
        AuditLogRecord {
            id: self.id,
            timestamp_ms: self.timestamp_ms,
            actor: self.actor,
            action_kind: self.action_kind,
            target: self.target,
            decision: self.decision,
            details,
        }
    }

    fn into_record(self) -> Result<AuditLogRecord> {
        Ok(AuditLogRecord {
            id: self.id,
            timestamp_ms: self.timestamp_ms,
            actor: self.actor,
            action_kind: self.action_kind,
            target: self.target,
            decision: self.decision,
            details: serde_json::from_str(&self.details_json)?,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::Result;
    use tempfile::TempDir;

    fn entry(ts: i64, actor: &str, kind: &str, target: &str, decision: &str) -> NewAuditLog {
        NewAuditLog {
            timestamp_ms: ts,
            actor: actor.to_owned(),
            action_kind: kind.to_owned(),
            target: target.to_owned(),
            decision: decision.to_owned(),
            details: serde_json::json!({ "note": format!("{kind} on {target}") }),
        }
    }

    #[tokio::test]
    async fn query_pages_newest_first_and_applies_filters() -> Result<()> {
        let tmp = TempDir::new()?;
        let db = StorageDb::open_and_migrate(tmp.path().join("state.db")).await?;
        let repo = db.audit();
        for i in 0..5 {
            repo.insert_audit_log(&entry(
                i,
                "policy_gate",
                "session.start",
                "bot_main",
                "allow",
            ))
            .await?;
        }
        repo.insert_audit_log(&entry(
            10,
            "skin:skin-classic-dashboard",
            "approval_gate.reject",
            "pkg_x",
            "deny",
        ))
        .await?;
        repo.insert_audit_log(&entry(
            11,
            "user",
            "config_trust",
            "/tmp/100%_bot.toml",
            "allow",
        ))
        .await?;

        // Newest first + keyset pagination.
        let page1 = repo
            .query_audit_logs(&AuditLogQuery {
                limit: 3,
                ..AuditLogQuery::default()
            })
            .await?;
        assert_eq!(page1.len(), 3);
        assert!(page1[0].id > page1[1].id && page1[1].id > page1[2].id);
        assert_eq!(page1[0].action_kind, "config_trust");
        let page2 = repo
            .query_audit_logs(&AuditLogQuery {
                limit: 3,
                before_id: Some(page1[2].id),
                ..AuditLogQuery::default()
            })
            .await?;
        assert_eq!(page2.len(), 3);
        assert!(page2[0].id < page1[2].id);

        // Exact decision filter.
        let denied = repo
            .query_audit_logs(&AuditLogQuery {
                limit: 50,
                decision: Some("deny".to_owned()),
                ..AuditLogQuery::default()
            })
            .await?;
        assert_eq!(denied.len(), 1);
        assert_eq!(denied[0].target, "pkg_x");

        // Case-insensitive substring filters on actor / action_kind.
        let by_actor = repo
            .query_audit_logs(&AuditLogQuery {
                limit: 50,
                actor: Some("POLICY".to_owned()),
                action_kind: Some("session".to_owned()),
                ..AuditLogQuery::default()
            })
            .await?;
        assert_eq!(by_actor.len(), 5);

        // Free text searches details and escapes LIKE wildcards literally.
        let by_text = repo
            .query_audit_logs(&AuditLogQuery {
                limit: 50,
                text: Some("100%_".to_owned()),
                ..AuditLogQuery::default()
            })
            .await?;
        assert_eq!(by_text.len(), 1);
        let wildcard_only = repo
            .query_audit_logs(&AuditLogQuery {
                limit: 50,
                text: Some("%".to_owned()),
                ..AuditLogQuery::default()
            })
            .await?;
        assert_eq!(
            wildcard_only.len(),
            1,
            "`%` must match literally, not everything"
        );
        Ok(())
    }
}
