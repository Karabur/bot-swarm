//! Repository for the `sessions` and `session_events` tables.

use crate::db::StorageDb;
use crate::error::{Result, StorageError};
use bs_proto::{BotId, ProjectId, SessionId, SessionKind, SessionState, TriggerProvenance};
use rusqlite::{params, OptionalExtension, Row, TransactionBehavior};
use std::str::FromStr;

/// Persisted row in the `sessions` table.
#[derive(Debug, Clone, PartialEq)]
pub struct SessionRecord {
    pub session_id: SessionId,
    pub project_id: Option<ProjectId>,
    pub bot_id: Option<BotId>,
    pub kind: SessionKind,
    pub channel_key: Option<String>,
    pub origin_session_id: Option<SessionId>,
    pub title: String,
    pub state: SessionState,
    pub worktree_path: Option<String>,
    pub worktree_branch: Option<String>,
    pub trigger_provenance: Option<TriggerProvenance>,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
}

/// Input payload for appending an event to `session_events`.
#[derive(Debug, Clone, PartialEq)]
pub struct NewSessionEvent {
    pub session_id: SessionId,
    /// Optional explicit sequence number; when `None`, assigns `MAX(seq) + 1` atomically.
    pub seq: Option<i64>,
    pub role: String,
    pub payload: serde_json::Value,
    pub created_at_ms: i64,
}

/// Persisted row in the `session_events` table.
#[derive(Debug, Clone, PartialEq)]
pub struct SessionEventRecord {
    pub id: i64,
    pub session_id: SessionId,
    pub seq: i64,
    pub role: String,
    pub payload: serde_json::Value,
    pub created_at_ms: i64,
}

/// The newest message of a direct chat that has text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LastMessage {
    /// Event role: `user`, `assistant` or `system_task_callback`.
    pub role: String,
    /// The start of its text (at most [`LAST_MESSAGE_CHARS`] characters).
    pub text: String,
}

/// Most characters of [`LastMessage::text`].
pub const LAST_MESSAGE_CHARS: usize = 600;

/// A direct chat of a Bot (a `chat` session without a group channel key), with what a list
/// shows of it. See [`SessionsRepo::list_direct_chats`].
#[derive(Debug, Clone, PartialEq)]
pub struct DirectChatRecord {
    pub record: SessionRecord,
    /// The text of its first user message that has text, if any.
    pub first_user_text: Option<String>,
    /// The title the user gave it (the newest `chat_title` event); `None`: the automatic one.
    pub user_title: Option<String>,
    pub last_message: Option<LastMessage>,
    /// When the user finished the chat; `None` while it is active.
    pub finished_at_ms: Option<i64>,
}

/// The columns of [`SessionsRepo::list_direct_chats`] after those of the session.
struct DirectChatExtras {
    first_user_text: Option<String>,
    user_title: Option<String>,
    last_message: Option<LastMessage>,
    finished_at_ms: Option<i64>,
}

/// Which direct chats of a Bot [`SessionsRepo::list_direct_chats`] lists.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DirectChatScope<'a> {
    /// The chats in exactly this Project; `None`: the chats outside any Project.
    Project(Option<&'a ProjectId>),
    /// The chats in every Project and outside any Project.
    AnyProject,
}

/// Persisted row in the `pending_chat_turns` table: a chat turn queued on a session's FIFO
/// that has not finished yet.
#[derive(Debug, Clone, PartialEq)]
pub struct PendingChatTurnRecord {
    /// Queue order (ascending).
    pub id: i64,
    pub session_id: SessionId,
    pub input_prompt: String,
    /// Who queued the turn: `user`, `group_wake` or `task_callback`.
    pub origin: String,
    /// What the origin needs to finish the turn (for example the group chat trigger message).
    pub origin_json: Option<serde_json::Value>,
    /// Set when the turn started running.
    pub started_at_ms: Option<i64>,
    pub created_at_ms: i64,
}

/// Async CRUD repository for sessions and ordered session events.
#[derive(Debug, Clone)]
pub struct SessionsRepo {
    db: StorageDb,
}

impl SessionsRepo {
    pub fn new(db: StorageDb) -> Self {
        Self { db }
    }

    /// Inserts or updates a session record by `session_id`.
    pub async fn upsert_session(&self, record: &SessionRecord) -> Result<()> {
        let session_id = record.session_id.as_str().to_owned();
        let project_id = record.project_id.as_ref().map(|id| id.as_str().to_owned());
        let bot_id = record.bot_id.as_ref().map(|id| id.as_str().to_owned());
        let kind = record.kind.as_str().to_owned();
        let channel_key = record.channel_key.clone();
        let origin_session_id = record
            .origin_session_id
            .as_ref()
            .map(|id| id.as_str().to_owned());
        let title = record.title.clone();
        let state = record.state.as_str().to_owned();
        let worktree_path = record.worktree_path.clone();
        let worktree_branch = record.worktree_branch.clone();
        let trigger_provenance_json = record
            .trigger_provenance
            .as_ref()
            .map(serde_json::to_string)
            .transpose()?;
        let created_at_ms = record.created_at_ms;
        let updated_at_ms = record.updated_at_ms;

        self.db
            .write(move |conn| {
                conn.execute(
                    "INSERT INTO sessions (
                        session_id, project_id, bot_id, kind, channel_key, origin_session_id,
                        title, state, worktree_path, worktree_branch, trigger_provenance_json,
                        created_at_ms, updated_at_ms
                     ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)
                     ON CONFLICT(session_id) DO UPDATE SET
                        project_id = excluded.project_id,
                        bot_id = excluded.bot_id,
                        kind = excluded.kind,
                        channel_key = excluded.channel_key,
                        origin_session_id = excluded.origin_session_id,
                        title = excluded.title,
                        state = excluded.state,
                        worktree_path = excluded.worktree_path,
                        worktree_branch = excluded.worktree_branch,
                        trigger_provenance_json = excluded.trigger_provenance_json,
                        updated_at_ms = excluded.updated_at_ms",
                    params![
                        session_id,
                        project_id,
                        bot_id,
                        kind,
                        channel_key,
                        origin_session_id,
                        title,
                        state,
                        worktree_path,
                        worktree_branch,
                        trigger_provenance_json,
                        created_at_ms,
                        updated_at_ms
                    ],
                )?;
                Ok(())
            })
            .await
    }

    /// Fetches a session by `SessionId`.
    pub async fn get_session(&self, session_id: &SessionId) -> Result<Option<SessionRecord>> {
        let id = session_id.as_str().to_owned();
        self.db
            .read(move |conn| {
                let row = conn
                    .query_row(
                        "SELECT session_id, project_id, bot_id, kind, channel_key, origin_session_id,
                                title, state, worktree_path, worktree_branch, trigger_provenance_json,
                                created_at_ms, updated_at_ms
                         FROM sessions
                         WHERE session_id = ?1",
                        params![id],
                        RawSessionRow::from_row,
                    )
                    .optional()?;
                match row {
                    Some(raw) => Ok(Some(raw.into_record()?)),
                    None => Ok(None),
                }
            })
            .await
    }

    /// Lists sessions optionally filtered by `project_id` and/or `bot_id`.
    pub async fn list_sessions(
        &self,
        project_id: Option<&ProjectId>,
        bot_id: Option<&BotId>,
    ) -> Result<Vec<SessionRecord>> {
        let proj = project_id.map(|p| p.as_str().to_owned());
        let bot = bot_id.map(|b| b.as_str().to_owned());

        self.db
            .read(move |conn| {
                let mut stmt = conn.prepare(
                    "SELECT session_id, project_id, bot_id, kind, channel_key, origin_session_id,
                            title, state, worktree_path, worktree_branch, trigger_provenance_json,
                            created_at_ms, updated_at_ms
                     FROM sessions
                     WHERE (?1 IS NULL OR project_id = ?1)
                       AND (?2 IS NULL OR bot_id = ?2)
                     ORDER BY created_at_ms ASC, session_id ASC",
                )?;
                let rows = stmt.query_map(params![proj, bot], RawSessionRow::from_row)?;
                let mut out = Vec::new();
                for row in rows {
                    out.push(row?.into_record()?);
                }
                Ok(out)
            })
            .await
    }

    /// The direct chats of `bot_id` in `scope`: `chat` sessions without a group channel key,
    /// newest activity first (`updated_at_ms`, then `created_at_ms`, then id). Each comes with
    /// the title the user gave it, the text of its first user message that has text (for the
    /// automatic title) and its last message.
    pub async fn list_direct_chats(
        &self,
        scope: DirectChatScope<'_>,
        bot_id: &BotId,
    ) -> Result<Vec<DirectChatRecord>> {
        let (any_project, proj) = match scope {
            DirectChatScope::Project(project_id) => {
                (false, project_id.map(|p| p.as_str().to_owned()))
            }
            DirectChatScope::AnyProject => (true, None),
        };
        let bot = bot_id.as_str().to_owned();
        self.db
            .read(move |conn| {
                let mut stmt = conn.prepare(
                    "SELECT s.session_id, s.project_id, s.bot_id, s.kind, s.channel_key,
                            s.origin_session_id, s.title, s.state, s.worktree_path,
                            s.worktree_branch, s.trigger_provenance_json, s.created_at_ms,
                            s.updated_at_ms,
                            (SELECT json_extract(e.payload_json, '$.text')
                               FROM session_events e
                              WHERE e.session_id = s.session_id
                                AND e.role = 'user'
                                AND trim(COALESCE(json_extract(e.payload_json, '$.text'), ''))
                                    != ''
                              ORDER BY e.seq ASC
                              LIMIT 1) AS first_user_text,
                            s.finished_at_ms,
                            (SELECT json_extract(e.payload_json, '$.title')
                               FROM session_events e
                              WHERE e.session_id = s.session_id AND e.role = 'chat_title'
                              ORDER BY e.seq DESC
                              LIMIT 1) AS user_title,
                            last.role,
                            substr(json_extract(last.payload_json,
                                                CASE last.role WHEN 'system_task_callback'
                                                     THEN '$.summary' ELSE '$.text' END), 1, ?4)
                     FROM sessions s
                     LEFT JOIN session_events last ON last.id = (
                            SELECT e.id FROM session_events e
                             WHERE e.session_id = s.session_id
                               AND e.role IN ('user', 'assistant', 'system_task_callback')
                               AND trim(COALESCE(json_extract(e.payload_json,
                                                CASE e.role WHEN 'system_task_callback'
                                                     THEN '$.summary' ELSE '$.text' END), ''))
                                   != ''
                             ORDER BY e.seq DESC
                             LIMIT 1)
                     WHERE s.kind = 'chat'
                       AND s.channel_key IS NULL
                       AND s.bot_id = ?2
                       AND (?3 OR s.project_id IS ?1)
                     ORDER BY s.updated_at_ms DESC, s.created_at_ms DESC, s.session_id DESC",
                )?;
                let chars = LAST_MESSAGE_CHARS as i64;
                let rows = stmt.query_map(params![proj, bot, any_project, chars], |row| {
                    let role = row.get::<_, Option<String>>(16)?;
                    let text = row.get::<_, Option<String>>(17)?;
                    Ok((
                        RawSessionRow::from_row(row)?,
                        DirectChatExtras {
                            first_user_text: row.get(13)?,
                            finished_at_ms: row.get(14)?,
                            user_title: row.get(15)?,
                            last_message: role
                                .zip(text)
                                .map(|(role, text)| LastMessage { role, text }),
                        },
                    ))
                })?;
                let mut out = Vec::new();
                for row in rows {
                    let (raw, extras) = row?;
                    out.push(DirectChatRecord {
                        record: raw.into_record()?,
                        first_user_text: extras.first_user_text,
                        user_title: extras.user_title.filter(|title| !title.is_empty()),
                        last_message: extras.last_message,
                        finished_at_ms: extras.finished_at_ms,
                    });
                }
                Ok(out)
            })
            .await
    }

    /// Finishes (`finished_at_ms` is `Some`) or resumes (`None`) the direct chat `session_id`
    /// and sets its `updated_at_ms`. Returns `false` when `session_id` is not a direct chat
    /// (a `chat` session without a group channel key), or, to finish, when the chat is busy:
    /// its state is not terminal (a turn runs or waits) or a turn is queued for it. The check
    /// and the write are one statement, so a turn that starts at the same time cannot slip in.
    pub async fn set_direct_chat_finished(
        &self,
        session_id: &SessionId,
        finished_at_ms: Option<i64>,
        updated_at_ms: i64,
    ) -> Result<bool> {
        let id = session_id.as_str().to_owned();
        self.db
            .write(move |conn| {
                let changed = conn.execute(
                    "UPDATE sessions SET finished_at_ms = ?2, updated_at_ms = ?3
                     WHERE session_id = ?1 AND kind = 'chat' AND channel_key IS NULL
                       AND (?2 IS NULL
                            OR (state IN ('completed', 'failed', 'cancelled')
                                AND NOT EXISTS (SELECT 1 FROM pending_chat_turns p
                                                 WHERE p.session_id = sessions.session_id)))",
                    params![id, finished_at_ms, updated_at_ms],
                )?;
                Ok(changed > 0)
            })
            .await
    }

    /// When the user finished session `session_id`; `None` while it is active or when there is
    /// no such session.
    pub async fn session_finished_at(&self, session_id: &SessionId) -> Result<Option<i64>> {
        let id = session_id.as_str().to_owned();
        self.db
            .read(move |conn| {
                Ok(conn
                    .query_row(
                        "SELECT finished_at_ms FROM sessions WHERE session_id = ?1",
                        params![id],
                        |row| row.get::<_, Option<i64>>(0),
                    )
                    .optional()?
                    .flatten())
            })
            .await
    }

    /// Updates a session's lifecycle state and timestamp.
    pub async fn update_session_state(
        &self,
        session_id: &SessionId,
        state: SessionState,
        updated_at_ms: i64,
    ) -> Result<bool> {
        let id = session_id.as_str().to_owned();
        let state_str = state.as_str().to_owned();
        self.db
            .write(move |conn| {
                let changed = conn.execute(
                    "UPDATE sessions SET state = ?2, updated_at_ms = ?3 WHERE session_id = ?1",
                    params![id, state_str, updated_at_ms],
                )?;
                Ok(changed > 0)
            })
            .await
    }

    /// Forgets a session's task worktree (path and branch) once it was removed, without
    /// touching its state. Returns `true` if the row changed.
    pub async fn clear_session_worktree(
        &self,
        session_id: &SessionId,
        updated_at_ms: i64,
    ) -> Result<bool> {
        let id = session_id.as_str().to_owned();
        self.db
            .write(move |conn| {
                let changed = conn.execute(
                    "UPDATE sessions SET worktree_path = NULL, worktree_branch = NULL,
                     updated_at_ms = ?2 WHERE session_id = ?1",
                    params![id, updated_at_ms],
                )?;
                Ok(changed > 0)
            })
            .await
    }

    /// Compare-and-set: moves the session to `state` only if its current state is one of
    /// `from`. Returns `true` if the row changed. Use it for transitions that must not overwrite
    /// a concurrent one (a late turn result after `Cancelled`, a second resume).
    pub async fn transition_session_state(
        &self,
        session_id: &SessionId,
        from: &[SessionState],
        state: SessionState,
        updated_at_ms: i64,
    ) -> Result<bool> {
        if from.is_empty() {
            return Ok(false);
        }
        let id = session_id.as_str().to_owned();
        let state_str = state.as_str().to_owned();
        // The states are fixed enum names, so they are safe to inline.
        let from_list = from
            .iter()
            .map(|s| format!("'{}'", s.as_str()))
            .collect::<Vec<_>>()
            .join(", ");
        let sql = format!(
            "UPDATE sessions SET state = ?2, updated_at_ms = ?3
             WHERE session_id = ?1 AND state IN ({from_list})"
        );
        self.db
            .write(move |conn| {
                let changed = conn.execute(&sql, params![id, state_str, updated_at_ms])?;
                Ok(changed > 0)
            })
            .await
    }

    /// Deletes a session (cascading to `session_events` and `pending_chat_turns`).
    pub async fn delete_session(&self, session_id: &SessionId) -> Result<bool> {
        let id = session_id.as_str().to_owned();
        self.db
            .write(move |conn| {
                let changed =
                    conn.execute("DELETE FROM sessions WHERE session_id = ?1", params![id])?;
                Ok(changed > 0)
            })
            .await
    }

    /// Deletes all sessions belonging to `project_id` (cascading to `session_events` and
    /// `pending_chat_turns`, and removing any `workflow_runs` tied to those sessions). Returns
    /// the IDs of the deleted sessions.
    pub async fn delete_for_project(&self, project_id: &ProjectId) -> Result<Vec<SessionId>> {
        let pid = project_id.as_str().to_owned();
        self.db
            .write(move |conn| {
                let tx = conn.transaction()?;
                let ids: Vec<String> = {
                    let mut stmt =
                        tx.prepare("SELECT session_id FROM sessions WHERE project_id = ?1")?;
                    let rows = stmt.query_map(params![&pid], |row| row.get::<_, String>(0))?;
                    let mut out = Vec::new();
                    for row in rows {
                        out.push(row?);
                    }
                    out
                };
                if !ids.is_empty() {
                    tx.execute(
                        "DELETE FROM workflow_runs
                         WHERE session_id IN (SELECT session_id FROM sessions WHERE project_id = ?1)",
                        params![&pid],
                    )?;
                    tx.execute("DELETE FROM sessions WHERE project_id = ?1", params![&pid])?;
                }
                tx.commit()?;
                ids.into_iter()
                    .map(|raw| SessionId::from_str(&raw).map_err(Into::into))
                    .collect()
            })
            .await
    }

    /// Appends an ordered event to `session_events`, computing the next `seq` atomically if omitted.
    pub async fn append_session_event(
        &self,
        event: &NewSessionEvent,
    ) -> Result<SessionEventRecord> {
        let session_id_str = event.session_id.as_str().to_owned();
        let explicit_seq = event.seq;
        let role = event.role.clone();
        let payload_json = serde_json::to_string(&event.payload)?;
        let created_at_ms = event.created_at_ms;
        let session_id = event.session_id.clone();
        let payload = event.payload.clone();

        self.db
            .write(move |conn| {
                // IMMEDIATE takes the write lock before `MAX(seq)` is read, so another
                // process cannot allocate the same `seq` between the read and the insert.
                let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
                let seq = match explicit_seq {
                    Some(s) => s,
                    None => {
                        let max_seq: Option<i64> = tx.query_row(
                            "SELECT MAX(seq) FROM session_events WHERE session_id = ?1",
                            params![&session_id_str],
                            |r| r.get(0),
                        )?;
                        max_seq.map_or(1, |m| m + 1)
                    }
                };

                tx.execute(
                    "INSERT INTO session_events (session_id, seq, role, payload_json, created_at_ms)
                     VALUES (?1, ?2, ?3, ?4, ?5)",
                    params![&session_id_str, seq, &role, &payload_json, created_at_ms],
                )?;
                let id = tx.last_insert_rowid();
                tx.commit()?;

                Ok(SessionEventRecord {
                    id,
                    session_id,
                    seq,
                    role,
                    payload,
                    created_at_ms,
                })
            })
            .await
    }

    /// Lists events for `session_id` in ascending `seq` order.
    pub async fn list_session_events(
        &self,
        session_id: &SessionId,
        after_seq: Option<i64>,
        limit: Option<usize>,
    ) -> Result<Vec<SessionEventRecord>> {
        let id = session_id.as_str().to_owned();
        let min_seq = after_seq.unwrap_or(i64::MIN);
        let limit_val = limit.map(|l| l as i64).unwrap_or(-1);

        self.db
            .read(move |conn| {
                let mut stmt = conn.prepare(
                    "SELECT id, session_id, seq, role, payload_json, created_at_ms
                     FROM session_events
                     WHERE session_id = ?1 AND seq > ?2
                     ORDER BY seq ASC
                     LIMIT ?3",
                )?;
                let rows = stmt.query_map(
                    params![id, min_seq, limit_val],
                    RawSessionEventRow::from_row,
                )?;
                let mut out = Vec::new();
                for row in rows {
                    out.push(row?.into_record()?);
                }
                Ok(out)
            })
            .await
    }

    /// The newest `limit` events of `session_id` whose role is one of `roles` (any role
    /// when `roles` is empty), returned oldest first. Reads only the tail of the log
    /// through the `(session_id, seq)` index, so its cost does not grow with the age
    /// of the session (review-3 R11).
    pub async fn list_session_events_tail(
        &self,
        session_id: &SessionId,
        roles: &[&str],
        limit: usize,
    ) -> Result<Vec<SessionEventRecord>> {
        let id = session_id.as_str().to_owned();
        let roles_json = serde_json::to_string(roles)?;
        let any_role = roles.is_empty();
        let limit_val = i64::try_from(limit).unwrap_or(i64::MAX);
        self.db
            .read(move |conn| {
                let mut stmt = conn.prepare(
                    "SELECT id, session_id, seq, role, payload_json, created_at_ms
                     FROM session_events
                     WHERE session_id = ?1
                       AND (?2 OR role IN (SELECT value FROM json_each(?3)))
                     ORDER BY seq DESC
                     LIMIT ?4",
                )?;
                let rows = stmt.query_map(
                    params![id, any_role, roles_json, limit_val],
                    RawSessionEventRow::from_row,
                )?;
                let mut out = Vec::new();
                for row in rows {
                    out.push(row?.into_record()?);
                }
                out.reverse();
                Ok(out)
            })
            .await
    }

    /// The first (lowest `seq`) event of `session_id` with `role`, if any.
    pub async fn first_session_event_with_role(
        &self,
        session_id: &SessionId,
        role: &str,
    ) -> Result<Option<SessionEventRecord>> {
        let id = session_id.as_str().to_owned();
        let role = role.to_owned();
        self.db
            .read(move |conn| {
                let row = conn
                    .query_row(
                        "SELECT id, session_id, seq, role, payload_json, created_at_ms
                         FROM session_events
                         WHERE session_id = ?1 AND role = ?2
                         ORDER BY seq ASC
                         LIMIT 1",
                        params![id, role],
                        RawSessionEventRow::from_row,
                    )
                    .optional()?;
                row.map(RawSessionEventRow::into_record).transpose()
            })
            .await
    }

    /// The newest event of `session_id` with `role` whose JSON payload has
    /// `payload_key` equal to the string `payload_value`, if any.
    pub async fn latest_session_event_with_role_and_field(
        &self,
        session_id: &SessionId,
        role: &str,
        payload_key: &str,
        payload_value: &str,
    ) -> Result<Option<SessionEventRecord>> {
        let id = session_id.as_str().to_owned();
        let role = role.to_owned();
        let path = format!("$.{payload_key}");
        let value = payload_value.to_owned();
        self.db
            .read(move |conn| {
                let row = conn
                    .query_row(
                        "SELECT id, session_id, seq, role, payload_json, created_at_ms
                         FROM session_events
                         WHERE session_id = ?1 AND role = ?2
                           AND json_extract(payload_json, ?3) = ?4
                         ORDER BY seq DESC
                         LIMIT 1",
                        params![id, role, path, value],
                        RawSessionEventRow::from_row,
                    )
                    .optional()?;
                row.map(RawSessionEventRow::into_record).transpose()
            })
            .await
    }
}

impl SessionsRepo {
    /// Queues a chat turn for `session_id` and returns its queue id.
    pub async fn insert_pending_chat_turn(
        &self,
        session_id: &SessionId,
        input_prompt: &str,
        origin: &str,
        origin_json: Option<&serde_json::Value>,
        created_at_ms: i64,
    ) -> Result<i64> {
        let id = session_id.as_str().to_owned();
        let prompt = input_prompt.to_owned();
        let origin = origin.to_owned();
        let origin_json = origin_json.map(serde_json::to_string).transpose()?;
        self.db
            .write(move |conn| {
                conn.execute(
                    "INSERT INTO pending_chat_turns
                         (session_id, input_prompt, origin, origin_json, created_at_ms)
                     VALUES (?1, ?2, ?3, ?4, ?5)",
                    params![id, prompt, origin, origin_json, created_at_ms],
                )?;
                Ok(conn.last_insert_rowid())
            })
            .await
    }

    /// Marks a queued chat turn as started (a started turn is not replayed after a restart).
    pub async fn mark_pending_chat_turn_started(&self, id: i64, started_at_ms: i64) -> Result<()> {
        self.db
            .write(move |conn| {
                conn.execute(
                    "UPDATE pending_chat_turns SET started_at_ms = ?2 WHERE id = ?1",
                    params![id, started_at_ms],
                )?;
                Ok(())
            })
            .await
    }

    /// Removes a queued chat turn (it finished or was dropped).
    pub async fn delete_pending_chat_turn(&self, id: i64) -> Result<bool> {
        self.db
            .write(move |conn| {
                let changed =
                    conn.execute("DELETE FROM pending_chat_turns WHERE id = ?1", params![id])?;
                Ok(changed > 0)
            })
            .await
    }

    /// Removes every queued chat turn of `session_id`. Returns how many were removed.
    pub async fn delete_pending_chat_turns_for_session(
        &self,
        session_id: &SessionId,
    ) -> Result<usize> {
        let id = session_id.as_str().to_owned();
        self.db
            .write(move |conn| {
                Ok(conn.execute(
                    "DELETE FROM pending_chat_turns WHERE session_id = ?1",
                    params![id],
                )?)
            })
            .await
    }

    /// Lists every queued chat turn in queue order.
    pub async fn list_pending_chat_turns(&self) -> Result<Vec<PendingChatTurnRecord>> {
        self.db
            .read(move |conn| {
                let mut stmt = conn.prepare(
                    "SELECT id, session_id, input_prompt, origin, origin_json, started_at_ms,
                            created_at_ms
                     FROM pending_chat_turns
                     ORDER BY id ASC",
                )?;
                let rows = stmt.query_map([], |row| {
                    Ok((
                        row.get::<_, i64>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, String>(3)?,
                        row.get::<_, Option<String>>(4)?,
                        row.get::<_, Option<i64>>(5)?,
                        row.get::<_, i64>(6)?,
                    ))
                })?;
                let mut out = Vec::new();
                for row in rows {
                    let (id, session_id, input_prompt, origin, origin_json, started, created) =
                        row?;
                    out.push(PendingChatTurnRecord {
                        id,
                        session_id: SessionId::from_str(&session_id)?,
                        input_prompt,
                        origin,
                        origin_json: origin_json
                            .as_deref()
                            .map(serde_json::from_str)
                            .transpose()?,
                        started_at_ms: started,
                        created_at_ms: created,
                    });
                }
                Ok(out)
            })
            .await
    }
}

fn parse_session_kind(raw: &str) -> Result<SessionKind> {
    match raw {
        "chat" => Ok(SessionKind::Chat),
        "task" => Ok(SessionKind::Task),
        "automation" => Ok(SessionKind::Automation),
        other => Err(StorageError::InvalidPersistedValue {
            field: "sessions.kind",
            value: other.to_owned(),
        }),
    }
}

fn parse_session_state(raw: &str) -> Result<SessionState> {
    match raw {
        "queued" => Ok(SessionState::Queued),
        "thinking" => Ok(SessionState::Thinking),
        "acting" => Ok(SessionState::Acting),
        "waiting_input" => Ok(SessionState::WaitingInput),
        "completed" => Ok(SessionState::Completed),
        "failed" => Ok(SessionState::Failed),
        "cancelled" => Ok(SessionState::Cancelled),
        other => Err(StorageError::InvalidPersistedValue {
            field: "sessions.state",
            value: other.to_owned(),
        }),
    }
}

struct RawSessionRow {
    session_id: String,
    project_id: Option<String>,
    bot_id: Option<String>,
    kind: String,
    channel_key: Option<String>,
    origin_session_id: Option<String>,
    title: String,
    state: String,
    worktree_path: Option<String>,
    worktree_branch: Option<String>,
    trigger_provenance_json: Option<String>,
    created_at_ms: i64,
    updated_at_ms: i64,
}

impl RawSessionRow {
    fn from_row(row: &Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            session_id: row.get(0)?,
            project_id: row.get(1)?,
            bot_id: row.get(2)?,
            kind: row.get(3)?,
            channel_key: row.get(4)?,
            origin_session_id: row.get(5)?,
            title: row.get(6)?,
            state: row.get(7)?,
            worktree_path: row.get(8)?,
            worktree_branch: row.get(9)?,
            trigger_provenance_json: row.get(10)?,
            created_at_ms: row.get(11)?,
            updated_at_ms: row.get(12)?,
        })
    }

    fn into_record(self) -> Result<SessionRecord> {
        Ok(SessionRecord {
            session_id: SessionId::from_str(&self.session_id)?,
            project_id: self
                .project_id
                .as_deref()
                .map(ProjectId::from_str)
                .transpose()?,
            bot_id: self.bot_id.as_deref().map(BotId::from_str).transpose()?,
            kind: parse_session_kind(&self.kind)?,
            channel_key: self.channel_key,
            origin_session_id: self
                .origin_session_id
                .as_deref()
                .map(SessionId::from_str)
                .transpose()?,
            title: self.title,
            state: parse_session_state(&self.state)?,
            worktree_path: self.worktree_path,
            worktree_branch: self.worktree_branch,
            trigger_provenance: self
                .trigger_provenance_json
                .as_deref()
                .map(serde_json::from_str)
                .transpose()?,
            created_at_ms: self.created_at_ms,
            updated_at_ms: self.updated_at_ms,
        })
    }
}

struct RawSessionEventRow {
    id: i64,
    session_id: String,
    seq: i64,
    role: String,
    payload_json: String,
    created_at_ms: i64,
}

impl RawSessionEventRow {
    fn from_row(row: &Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            id: row.get(0)?,
            session_id: row.get(1)?,
            seq: row.get(2)?,
            role: row.get(3)?,
            payload_json: row.get(4)?,
            created_at_ms: row.get(5)?,
        })
    }

    fn into_record(self) -> Result<SessionEventRecord> {
        Ok(SessionEventRecord {
            id: self.id,
            session_id: SessionId::from_str(&self.session_id)?,
            seq: self.seq,
            role: self.role,
            payload: serde_json::from_str(&self.payload_json)?,
            created_at_ms: self.created_at_ms,
        })
    }
}
