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
