//! Repository for access requests and access grants of the security layer.
//!
//! The typed meaning of `request_json` / `what_json` belongs to `bs-security`; this repository
//! stores them as JSON text. Both tables live in `state.db`, which is on the core deny list, so
//! a sandboxed agent can neither answer a request nor add a grant.

use crate::db::StorageDb;
use crate::error::{Result, StorageError};
use chrono::Utc;
use rusqlite::{params, OptionalExtension, Row};
use serde::{Deserialize, Serialize};

/// Request status: waiting for the user.
pub const ACCESS_STATUS_PENDING: &str = "pending";
/// Request status: the user allowed it.
pub const ACCESS_STATUS_APPROVED: &str = "approved";
/// Request status: the user refused it.
pub const ACCESS_STATUS_DENIED: &str = "denied";
/// Request status: nobody answered in time, or the session ended.
pub const ACCESS_STATUS_EXPIRED: &str = "expired";

/// Grant scope: one use only. No grant is stored.
pub const GRANT_SCOPE_ONCE: &str = "once";
/// Grant scope: this session.
pub const GRANT_SCOPE_SESSION: &str = "session";
/// Grant scope: every session of this Bot.
pub const GRANT_SCOPE_BOT: &str = "bot";
/// Grant scope: every session in this project.
pub const GRANT_SCOPE_PROJECT: &str = "project";
/// Grant scope: every session on this node.
pub const GRANT_SCOPE_GLOBAL: &str = "global";

/// A new access request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewAccessRequest {
    pub session_id: String,
    pub bot_id: Option<String>,
    pub project_id: Option<String>,
    pub source: String,
    pub request_json: String,
    pub what_key: String,
    pub summary: String,
    pub reason: String,
}

/// One stored access request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccessRequestRecord {
    pub id: String,
    pub session_id: String,
    pub bot_id: Option<String>,
    pub project_id: Option<String>,
    pub source: String,
    pub request_json: String,
    pub what_key: String,
    pub summary: String,
    pub reason: String,
    pub status: String,
    pub grant_scope: Option<String>,
    pub created_at_ms: i64,
    pub resolved_at_ms: Option<i64>,
    pub resolved_by: Option<String>,
}

/// A new access grant.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewAccessGrant {
    pub scope_kind: String,
    pub scope_id: String,
    pub what_json: String,
    pub what_key: String,
    pub summary: String,
    pub request_id: Option<String>,
    pub created_by: String,
}

/// One stored access grant.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccessGrantRecord {
    pub id: String,
    pub scope_kind: String,
    pub scope_id: String,
    pub what_json: String,
    pub what_key: String,
    pub summary: String,
    pub request_id: Option<String>,
    pub created_at_ms: i64,
    pub created_by: String,
}

const REQUEST_COLUMNS: &str =
    "id, session_id, bot_id, project_id, source, request_json, what_key, \
     summary, reason, status, grant_scope, created_at_ms, resolved_at_ms, resolved_by";
const GRANT_COLUMNS: &str = "id, scope_kind, scope_id, what_json, what_key, summary, request_id, \
     created_at_ms, created_by";

fn request_from_row(row: &Row<'_>) -> rusqlite::Result<AccessRequestRecord> {
    Ok(AccessRequestRecord {
        id: row.get(0)?,
        session_id: row.get(1)?,
        bot_id: row.get(2)?,
        project_id: row.get(3)?,
        source: row.get(4)?,
        request_json: row.get(5)?,
        what_key: row.get(6)?,
        summary: row.get(7)?,
        reason: row.get(8)?,
        status: row.get(9)?,
        grant_scope: row.get(10)?,
        created_at_ms: row.get(11)?,
        resolved_at_ms: row.get(12)?,
        resolved_by: row.get(13)?,
    })
}

fn grant_from_row(row: &Row<'_>) -> rusqlite::Result<AccessGrantRecord> {
    Ok(AccessGrantRecord {
        id: row.get(0)?,
        scope_kind: row.get(1)?,
        scope_id: row.get(2)?,
        what_json: row.get(3)?,
        what_key: row.get(4)?,
        summary: row.get(5)?,
        request_id: row.get(6)?,
        created_at_ms: row.get(7)?,
        created_by: row.get(8)?,
    })
}

fn valid_scope(scope: &str) -> bool {
    matches!(
        scope,
        GRANT_SCOPE_SESSION | GRANT_SCOPE_BOT | GRANT_SCOPE_PROJECT | GRANT_SCOPE_GLOBAL
    )
}

/// Async repository for `access_requests` and `access_grants`.
#[derive(Debug, Clone)]
pub struct AccessRepo {
    db: StorageDb,
}

impl AccessRepo {
    pub fn new(db: StorageDb) -> Self {
        Self { db }
    }

    /// Stores a new pending request.
    ///
    /// When the same session already has a pending request for the same thing, that request is
    /// returned and no second row is written (a Bot that asks twice gets one prompt).
    pub async fn create_request(&self, new: NewAccessRequest) -> Result<AccessRequestRecord> {
        self.db.ensure_migrated().await?;
        self.db
            .write(move |conn| {
                let existing = conn
                    .query_row(
                        &format!(
                            "SELECT {REQUEST_COLUMNS} FROM access_requests
                             WHERE session_id = ?1 AND what_key = ?2 AND status = ?3
                             ORDER BY created_at_ms DESC LIMIT 1"
                        ),
                        params![new.session_id, new.what_key, ACCESS_STATUS_PENDING],
                        request_from_row,
                    )
                    .optional()?;
                if let Some(existing) = existing {
                    return Ok(existing);
                }
                let record = AccessRequestRecord {
                    id: ulid::Ulid::new().to_string(),
                    session_id: new.session_id,
                    bot_id: new.bot_id,
                    project_id: new.project_id,
                    source: new.source,
                    request_json: new.request_json,
                    what_key: new.what_key,
                    summary: new.summary,
                    reason: new.reason,
                    status: ACCESS_STATUS_PENDING.to_owned(),
                    grant_scope: None,
                    created_at_ms: Utc::now().timestamp_millis(),
                    resolved_at_ms: None,
                    resolved_by: None,
                };
                conn.execute(
                    "INSERT INTO access_requests
                         (id, session_id, bot_id, project_id, source, request_json, what_key,
                          summary, reason, status, created_at_ms)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
                    params![
                        record.id,
                        record.session_id,
                        record.bot_id,
                        record.project_id,
                        record.source,
                        record.request_json,
                        record.what_key,
                        record.summary,
                        record.reason,
                        record.status,
                        record.created_at_ms
                    ],
                )?;
                Ok(record)
            })
            .await
    }

    /// Returns one request.
    pub async fn get_request(&self, id: &str) -> Result<Option<AccessRequestRecord>> {
        self.db.ensure_migrated().await?;
        let id = id.to_owned();
        self.db
            .read(move |conn| {
                Ok(conn
                    .query_row(
                        &format!("SELECT {REQUEST_COLUMNS} FROM access_requests WHERE id = ?1"),
                        params![id],
                        request_from_row,
                    )
                    .optional()?)
            })
            .await
    }

    /// Lists requests, newest first. `status` filters by one status.
    pub async fn list_requests(
        &self,
        status: Option<&str>,
        limit: usize,
    ) -> Result<Vec<AccessRequestRecord>> {
        self.db.ensure_migrated().await?;
        let status = status.map(ToOwned::to_owned);
        let limit = limit.clamp(1, 1000) as i64;
        self.db
            .read(move |conn| {
                let mut stmt = conn.prepare(&format!(
                    "SELECT {REQUEST_COLUMNS} FROM access_requests
                     WHERE (?1 IS NULL OR status = ?1)
                     ORDER BY created_at_ms DESC, id DESC LIMIT ?2"
                ))?;
                let rows = stmt.query_map(params![status, limit], request_from_row)?;
                Ok(rows.collect::<std::result::Result<Vec<_>, _>>()?)
            })
            .await
    }

    /// Lists the requests of one requester, newest first: the requests of `bot_id` in
    /// `project_id` (`None` = outside any Project), or, with no Bot, the requests of
    /// `session_id`. `status` filters by one status.
    pub async fn list_requests_of(
        &self,
        bot_id: Option<&str>,
        project_id: Option<&str>,
        session_id: &str,
        status: Option<&str>,
        limit: usize,
    ) -> Result<Vec<AccessRequestRecord>> {
        self.db.ensure_migrated().await?;
        let bot_id = bot_id.map(ToOwned::to_owned);
        let project_id = project_id.map(ToOwned::to_owned);
        let session_id = session_id.to_owned();
        let status = status.map(ToOwned::to_owned);
        let limit = limit.clamp(1, 1000) as i64;
        self.db
            .read(move |conn| {
                let mut stmt = conn.prepare(&format!(
                    "SELECT {REQUEST_COLUMNS} FROM access_requests
                     WHERE CASE WHEN ?1 IS NULL THEN session_id = ?3 AND bot_id IS NULL
                                ELSE bot_id = ?1 AND project_id IS ?2 END
                       AND (?4 IS NULL OR status = ?4)
                     ORDER BY created_at_ms DESC, id DESC LIMIT ?5"
                ))?;
                let rows = stmt.query_map(
                    params![bot_id, project_id, session_id, status, limit],
                    request_from_row,
                )?;
                Ok(rows.collect::<std::result::Result<Vec<_>, _>>()?)
            })
            .await
    }

    /// Resolves a pending request. Returns the updated record, or `None` when the request does
    /// not exist or is no longer pending (the first answer wins).
    pub async fn resolve_request(
        &self,
        id: &str,
        status: &str,
        grant_scope: Option<&str>,
        resolved_by: &str,
    ) -> Result<Option<AccessRequestRecord>> {
        if !matches!(
            status,
            ACCESS_STATUS_APPROVED | ACCESS_STATUS_DENIED | ACCESS_STATUS_EXPIRED
        ) {
            return Err(StorageError::InvalidArgument(format!(
                "`{status}` is not a final access request status"
            )));
        }
        self.db.ensure_migrated().await?;
        let id = id.to_owned();
        let status = status.to_owned();
        let grant_scope = grant_scope.map(ToOwned::to_owned);
        let resolved_by = resolved_by.to_owned();
        self.db
            .write(move |conn| {
                let changed = conn.execute(
                    "UPDATE access_requests
                     SET status = ?2, grant_scope = ?3, resolved_at_ms = ?4, resolved_by = ?5
                     WHERE id = ?1 AND status = ?6",
                    params![
                        id,
                        status,
                        grant_scope,
                        Utc::now().timestamp_millis(),
                        resolved_by,
                        ACCESS_STATUS_PENDING
                    ],
                )?;
                if changed == 0 {
                    return Ok(None);
                }
                Ok(conn
                    .query_row(
                        &format!("SELECT {REQUEST_COLUMNS} FROM access_requests WHERE id = ?1"),
                        params![id],
                        request_from_row,
                    )
                    .optional()?)
            })
            .await
    }

    /// Marks every pending request of `session_id` as expired. Returns how many changed.
    pub async fn expire_pending_for_session(&self, session_id: &str) -> Result<usize> {
        self.db.ensure_migrated().await?;
        let session_id = session_id.to_owned();
        self.db
            .write(move |conn| {
                Ok(conn.execute(
                    "UPDATE access_requests
                     SET status = ?2, resolved_at_ms = ?3, resolved_by = 'core'
                     WHERE session_id = ?1 AND status = ?4",
                    params![
                        session_id,
                        ACCESS_STATUS_EXPIRED,
                        Utc::now().timestamp_millis(),
                        ACCESS_STATUS_PENDING
                    ],
                )?)
            })
            .await
    }

    /// Marks as expired every pending request whose session has ended: the session is gone,
    /// was cancelled, or is a task or automation that completed or failed. A chat session that
    /// completed a turn has not ended. Returns how many changed (review-3 R17).
    pub async fn expire_pending_for_ended_sessions(&self) -> Result<usize> {
        self.db.ensure_migrated().await?;
        self.db
            .write(move |conn| {
                Ok(conn.execute(
                    "UPDATE access_requests
                     SET status = ?1, resolved_at_ms = ?2, resolved_by = 'core'
                     WHERE status = ?3
                       AND NOT EXISTS (
                           SELECT 1 FROM sessions s
                           WHERE s.session_id = access_requests.session_id
                             AND s.state <> 'cancelled'
                             AND (s.kind = 'chat' OR s.state NOT IN ('completed', 'failed'))
                       )",
                    params![
                        ACCESS_STATUS_EXPIRED,
                        Utc::now().timestamp_millis(),
                        ACCESS_STATUS_PENDING
                    ],
                )?)
            })
            .await
    }

    /// Stores a grant. A grant for the same thing in the same scope is kept, not duplicated.
    pub async fn insert_grant(&self, new: NewAccessGrant) -> Result<AccessGrantRecord> {
        if !valid_scope(&new.scope_kind) {
            return Err(StorageError::InvalidArgument(format!(
                "`{}` is not a grant scope",
                new.scope_kind
            )));
        }
        self.db.ensure_migrated().await?;
        self.db
            .write(move |conn| {
                conn.execute(
                    "INSERT INTO access_grants
                         (id, scope_kind, scope_id, what_json, what_key, summary, request_id,
                          created_at_ms, created_by)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
                     ON CONFLICT(scope_kind, scope_id, what_key) DO NOTHING",
                    params![
                        ulid::Ulid::new().to_string(),
                        new.scope_kind,
                        new.scope_id,
                        new.what_json,
                        new.what_key,
                        new.summary,
                        new.request_id,
                        Utc::now().timestamp_millis(),
                        new.created_by
                    ],
                )?;
                Ok(conn.query_row(
                    &format!(
                        "SELECT {GRANT_COLUMNS} FROM access_grants
                         WHERE scope_kind = ?1 AND scope_id = ?2 AND what_key = ?3"
                    ),
                    params![new.scope_kind, new.scope_id, new.what_key],
                    grant_from_row,
                )?)
            })
            .await
    }

    /// Lists every grant, newest first.
    pub async fn list_grants(&self) -> Result<Vec<AccessGrantRecord>> {
        self.db.ensure_migrated().await?;
        self.db
            .read(|conn| {
                let mut stmt = conn.prepare(&format!(
                    "SELECT {GRANT_COLUMNS} FROM access_grants ORDER BY created_at_ms DESC, id DESC"
                ))?;
                let rows = stmt.query_map([], grant_from_row)?;
                Ok(rows.collect::<std::result::Result<Vec<_>, _>>()?)
            })
            .await
    }

    /// The grants that apply to one session: its own, its Bot's, its project's and the global
    /// ones.
    pub async fn grants_for_session(
        &self,
        session_id: &str,
        bot_id: Option<&str>,
        project_id: Option<&str>,
    ) -> Result<Vec<AccessGrantRecord>> {
        self.db.ensure_migrated().await?;
        let session_id = session_id.to_owned();
        let bot_id = bot_id.map(ToOwned::to_owned);
        let project_id = project_id.map(ToOwned::to_owned);
        self.db
            .read(move |conn| {
                let mut stmt = conn.prepare(&format!(
                    "SELECT {GRANT_COLUMNS} FROM access_grants
                     WHERE scope_kind = 'global'
                        OR (scope_kind = 'session' AND scope_id = ?1)
                        OR (scope_kind = 'bot' AND ?2 IS NOT NULL AND scope_id = ?2)
                        OR (scope_kind = 'project' AND ?3 IS NOT NULL AND scope_id = ?3)
                     ORDER BY created_at_ms"
                ))?;
                let rows =
                    stmt.query_map(params![session_id, bot_id, project_id], grant_from_row)?;
                Ok(rows.collect::<std::result::Result<Vec<_>, _>>()?)
            })
            .await
    }

    /// Deletes one grant. Returns the deleted record, if it existed.
    pub async fn delete_grant(&self, id: &str) -> Result<Option<AccessGrantRecord>> {
        self.db.ensure_migrated().await?;
        let id = id.to_owned();
        self.db
            .write(move |conn| {
                let existing = conn
                    .query_row(
                        &format!("SELECT {GRANT_COLUMNS} FROM access_grants WHERE id = ?1"),
                        params![id],
                        grant_from_row,
                    )
                    .optional()?;
                if existing.is_some() {
                    conn.execute("DELETE FROM access_grants WHERE id = ?1", params![id])?;
                }
                Ok(existing)
            })
            .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::Result;

    fn request(session: &str, key: &str) -> NewAccessRequest {
        NewAccessRequest {
            session_id: session.to_owned(),
            bot_id: Some("bot_a".to_owned()),
            project_id: Some("proj".to_owned()),
            source: "bot".to_owned(),
            request_json: "{}".to_owned(),
            what_key: key.to_owned(),
            summary: "Read /data".to_owned(),
            reason: "needs it".to_owned(),
        }
    }

    fn grant(scope: &str, id: &str, key: &str) -> NewAccessGrant {
        NewAccessGrant {
            scope_kind: scope.to_owned(),
            scope_id: id.to_owned(),
            what_json: "{}".to_owned(),
            what_key: key.to_owned(),
            summary: key.to_owned(),
            request_id: None,
            created_by: "user".to_owned(),
        }
    }

    #[tokio::test]
    async fn a_repeated_request_reuses_the_pending_row_and_the_first_answer_wins() -> Result<()> {
        let repo = AccessRepo::new(StorageDb::open_in_memory().await?);
        let first = repo.create_request(request("s1", "path:r:/data")).await?;
        let again = repo.create_request(request("s1", "path:r:/data")).await?;
        assert_eq!(first.id, again.id);
        assert_eq!(
            repo.list_requests(Some(ACCESS_STATUS_PENDING), 10)
                .await?
                .len(),
            1
        );

        let resolved = repo
            .resolve_request(
                &first.id,
                ACCESS_STATUS_APPROVED,
                Some(GRANT_SCOPE_BOT),
                "user",
            )
            .await?
            .expect("resolved");
        assert_eq!(resolved.status, ACCESS_STATUS_APPROVED);
        assert_eq!(resolved.grant_scope.as_deref(), Some(GRANT_SCOPE_BOT));
        // A second answer changes nothing.
        assert!(repo
            .resolve_request(&first.id, ACCESS_STATUS_DENIED, None, "user")
            .await?
            .is_none());
        // After the answer, the same question makes a new request.
        let third = repo.create_request(request("s1", "path:r:/data")).await?;
        assert_ne!(third.id, first.id);
        assert_eq!(repo.expire_pending_for_session("s1").await?, 1);
        Ok(())
    }

    #[tokio::test]
    async fn requests_are_listed_per_bot_and_project_only() -> Result<()> {
        let repo = AccessRepo::new(StorageDb::open_in_memory().await?);
        let mine = repo.create_request(request("s1", "path:r:/a")).await?;
        let mut other_bot = request("s2", "path:r:/b");
        other_bot.bot_id = Some("bot_b".to_owned());
        repo.create_request(other_bot).await?;
        let mut other_project = request("s3", "path:r:/c");
        other_project.project_id = Some("proj_2".to_owned());
        repo.create_request(other_project).await?;
        let mut botless = request("s4", "path:r:/d");
        botless.bot_id = None;
        let botless = repo.create_request(botless).await?;

        let ids =
            |rows: Vec<AccessRequestRecord>| rows.into_iter().map(|r| r.id).collect::<Vec<_>>();
        let listed = repo
            .list_requests_of(Some("bot_a"), Some("proj"), "s9", None, 50)
            .await?;
        assert_eq!(ids(listed), vec![mine.id.clone()]);
        // Without a Bot, only the session's own requests.
        let listed = repo
            .list_requests_of(None, Some("proj"), "s4", None, 50)
            .await?;
        assert_eq!(ids(listed), vec![botless.id]);
        let listed = repo
            .list_requests_of(None, Some("proj"), "s1", None, 50)
            .await?;
        assert!(listed.is_empty());
        // Status filter.
        let listed = repo
            .list_requests_of(
                Some("bot_a"),
                Some("proj"),
                "s9",
                Some(ACCESS_STATUS_DENIED),
                50,
            )
            .await?;
        assert!(listed.is_empty());
        Ok(())
    }

    #[tokio::test]
    async fn grants_apply_by_scope_and_do_not_duplicate() -> Result<()> {
        let repo = AccessRepo::new(StorageDb::open_in_memory().await?);
        repo.insert_grant(grant(GRANT_SCOPE_GLOBAL, "", "net:example.com"))
            .await?;
        repo.insert_grant(grant(GRANT_SCOPE_SESSION, "s1", "path:r:/a"))
            .await?;
        repo.insert_grant(grant(GRANT_SCOPE_BOT, "bot_a", "path:r:/b"))
            .await?;
        repo.insert_grant(grant(GRANT_SCOPE_PROJECT, "proj", "path:r:/c"))
            .await?;
        let dup = repo
            .insert_grant(grant(GRANT_SCOPE_BOT, "bot_a", "path:r:/b"))
            .await?;
        assert_eq!(repo.list_grants().await?.len(), 4);

        let keys = |grants: Vec<AccessGrantRecord>| -> Vec<String> {
            let mut keys: Vec<String> = grants.into_iter().map(|g| g.what_key).collect();
            keys.sort();
            keys
        };
        assert_eq!(
            keys(
                repo.grants_for_session("s1", Some("bot_a"), Some("proj"))
                    .await?
            ),
            vec!["net:example.com", "path:r:/a", "path:r:/b", "path:r:/c"]
        );
        assert_eq!(
            keys(repo.grants_for_session("s2", Some("bot_b"), None).await?),
            vec!["net:example.com"]
        );
        assert!(repo.delete_grant(&dup.id).await?.is_some());
        assert!(repo.delete_grant(&dup.id).await?.is_none());
        assert!(repo.insert_grant(grant("everyone", "", "x")).await.is_err());
        Ok(())
    }

    #[tokio::test]
    async fn requests_of_ended_sessions_expire_and_live_ones_stay() -> Result<()> {
        use crate::repos::sessions::SessionRecord;
        use bs_proto::{SessionId, SessionKind, SessionState};
        let dir = tempfile::tempdir()?;
        let db = StorageDb::open_and_migrate(dir.path().join("state.db")).await?;
        let repo = AccessRepo::new(db.clone());
        let sessions = crate::repos::sessions::SessionsRepo::new(db.clone());
        let session = |id: &str, kind: SessionKind, state: SessionState| SessionRecord {
            session_id: SessionId::new(id),
            project_id: None,
            bot_id: None,
            kind,
            channel_key: None,
            origin_session_id: None,
            title: id.to_owned(),
            state,
            worktree_path: None,
            worktree_branch: None,
            trigger_provenance: None,
            created_at_ms: 1,
            updated_at_ms: 1,
        };
        for rec in [
            session("chat_done", SessionKind::Chat, SessionState::Completed),
            session("chat_cancelled", SessionKind::Chat, SessionState::Cancelled),
            session("task_running", SessionKind::Task, SessionState::Thinking),
            session(
                "task_waiting",
                SessionKind::Task,
                SessionState::WaitingInput,
            ),
            session("task_done", SessionKind::Task, SessionState::Completed),
            session("task_failed", SessionKind::Automation, SessionState::Failed),
        ] {
            sessions.upsert_session(&rec).await?;
        }
        for id in [
            "chat_done",
            "chat_cancelled",
            "task_running",
            "task_waiting",
            "task_done",
            "task_failed",
            "gone",
        ] {
            repo.create_request(request(id, "net:example.com")).await?;
        }

        assert_eq!(repo.expire_pending_for_ended_sessions().await?, 4);
        let mut still: Vec<String> = repo
            .list_requests(Some(ACCESS_STATUS_PENDING), 100)
            .await?
            .into_iter()
            .map(|r| r.session_id)
            .collect();
        still.sort();
        assert_eq!(still, vec!["chat_done", "task_running", "task_waiting"]);
        Ok(())
    }
}
