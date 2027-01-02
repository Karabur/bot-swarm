//! Repository for the `group_messages` and `peer_sync_cursors` tables.

use crate::db::StorageDb;
use crate::error::Result;
use bs_proto::{ChatAttachment, HlcTimestamp, NodeId, ProjectId};
use rusqlite::{params, OptionalExtension, Row};
use std::collections::HashMap;
use std::str::FromStr;

/// Default message origin: written directly in Bot Swarm (desktop, mobile, or bot).
pub const GROUP_MESSAGE_SOURCE_LOCAL: &str = "local";
/// Message originated from a linked Telegram group chat.
pub const GROUP_MESSAGE_SOURCE_TELEGRAM: &str = "telegram";

/// Persisted row in the `group_messages` causal log table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GroupMessageRecord {
    pub msg_id: String,
    pub channel_id: String,
    pub project_id: Option<ProjectId>,
    pub hlc: HlcTimestamp,
    pub origin_node_id: NodeId,
    pub sender_kind: String,
    pub sender_id: String,
    pub body: String,
    pub mentions: Vec<String>,
    pub reply_to_msg_id: Option<String>,
    pub created_at_ms: i64,
    /// Origin platform of this message (`"local"` or `"telegram"`).
    pub source: String,
    /// Optional structured origin metadata (e.g. Telegram chat_id, message_id, user_id,
    /// username, display_name).
    pub source_meta: Option<serde_json::Value>,
    /// Files attached to this group message (e.g. downloaded Telegram images).
    pub attachments: Vec<ChatAttachment>,
}

/// Hold reason: the message's HLC is too far ahead of the local wall clock.
pub const HOLD_REASON_CLOCK_SKEW: &str = "clock_skew";

/// Hold reason: the origin node is not a paired peer node, so the message cannot be verified
/// (held with `authentic = false`; re-checked once the origin is paired).
pub const HOLD_REASON_UNVERIFIED_ORIGIN: &str = "unverified_origin";

/// Hold reason: an authentic message whose Project does not match its channel (never stored).
pub const HOLD_REASON_INVALID_PROJECT: &str = "invalid_project";

/// A synced message that sync could not store yet (`group_message_holds`, review-3 F6).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GroupMessageHoldRecord {
    pub msg_id: String,
    pub channel_id: String,
    pub origin_node_id: NodeId,
    pub hlc: HlcTimestamp,
    /// Why it is held, for example [`HOLD_REASON_CLOCK_SKEW`].
    pub reason: String,
    /// The origin node really wrote it, so its HLC counts in the sync frontier.
    pub authentic: bool,
    /// The peer it was pulled from.
    pub from_peer_id: NodeId,
    /// Human-readable detail (the recorded warning).
    pub detail: String,
    /// The wire message as JSON.
    pub message_json: String,
    pub held_at_ms: i64,
}

/// Persisted replication watermark in `peer_sync_cursors`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PeerSyncCursorRecord {
    pub peer_node_id: NodeId,
    pub channel_id: String,
    pub last_hlc: HlcTimestamp,
}

/// Async CRUD repository for group chat messages and peer HLC replication cursors.
#[derive(Debug, Clone)]
pub struct GroupChatRepo {
    db: StorageDb,
}

impl GroupChatRepo {
    pub fn new(db: StorageDb) -> Self {
        Self { db }
    }

    /// Inserts a group message idempotently by `msg_id`.
    ///
    /// Returns `Ok(true)` if the message was newly inserted, or `Ok(false)` if
    /// a message with the same `msg_id` was already present (e.g., duplicate gossip).
    pub async fn insert_group_message_idempotent(&self, msg: &GroupMessageRecord) -> Result<bool> {
        let msg_id = msg.msg_id.clone();
        let channel_id = msg.channel_id.clone();
        let project_id = msg.project_id.as_ref().map(|p| p.as_str().to_owned());
        let hlc = msg.hlc.to_string();
        let origin_node_id = msg.origin_node_id.as_str().to_owned();
        let sender_kind = msg.sender_kind.clone();
        let sender_id = msg.sender_id.clone();
        let body = msg.body.clone();
        let mentions_json = serde_json::to_string(&msg.mentions)?;
        let reply_to_msg_id = msg.reply_to_msg_id.clone();
        let created_at_ms = msg.created_at_ms;
        let source = if msg.source.trim().is_empty() {
            GROUP_MESSAGE_SOURCE_LOCAL.to_owned()
        } else {
            msg.source.clone()
        };
        let source_meta_json = msg
            .source_meta
            .as_ref()
            .map(serde_json::to_string)
            .transpose()?;
        let attachments_json = serde_json::to_string(&msg.attachments)?;

        self.db
            .write(move |conn| {
                let inserted = conn.execute(
                    "INSERT OR IGNORE INTO group_messages (
                        msg_id, channel_id, project_id, hlc, origin_node_id,
                        sender_kind, sender_id, body, mentions_json, reply_to_msg_id, created_at_ms,
                        source, source_meta_json, attachments_json
                     ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
                    params![
                        msg_id,
                        channel_id,
                        project_id,
                        hlc,
                        origin_node_id,
                        sender_kind,
                        sender_id,
                        body,
                        mentions_json,
                        reply_to_msg_id,
                        created_at_ms,
                        source,
                        source_meta_json,
                        attachments_json
                    ],
                )?;
                Ok(inserted > 0)
            })
            .await
    }

    /// Fetches a single group message by `msg_id`.
    pub async fn get_group_message(&self, msg_id: &str) -> Result<Option<GroupMessageRecord>> {
        let id = msg_id.to_owned();
        self.db
            .read(move |conn| {
                let row = conn
                    .query_row(
                        "SELECT msg_id, channel_id, project_id, hlc, origin_node_id,
                                sender_kind, sender_id, body, mentions_json, reply_to_msg_id, created_at_ms,
                                source, source_meta_json, attachments_json
                         FROM group_messages
                         WHERE msg_id = ?1",
                        params![id],
                        RawGroupMessageRow::from_row,
                    )
                    .optional()?;
                match row {
                    Some(raw) => Ok(Some(raw.into_record()?)),
                    None => Ok(None),
                }
            })
            .await
    }

    /// Lists messages in `channel_id` with `hlc > since_hlc` (or all if `None`), ordered by `hlc ASC`.
    pub async fn list_group_messages_since_hlc(
        &self,
        channel_id: &str,
        since_hlc: Option<&HlcTimestamp>,
        limit: Option<usize>,
    ) -> Result<Vec<GroupMessageRecord>> {
        let channel = channel_id.to_owned();
        let since_str = since_hlc.map(ToString::to_string);
        let limit_val = limit.map(|l| l as i64).unwrap_or(-1);

        self.db
            .read(move |conn| {
                let mut stmt = conn.prepare(
                    "SELECT msg_id, channel_id, project_id, hlc, origin_node_id,
                            sender_kind, sender_id, body, mentions_json, reply_to_msg_id, created_at_ms,
                            source, source_meta_json, attachments_json
                     FROM group_messages
                     WHERE channel_id = ?1
                       AND (?2 IS NULL OR hlc > ?2)
                     ORDER BY hlc ASC
                     LIMIT ?3",
                )?;
                let rows = stmt.query_map(
                    params![channel, since_str, limit_val],
                    RawGroupMessageRow::from_row,
                )?;
                let mut out = Vec::new();
                for row in rows {
                    out.push(row?.into_record()?);
                }
                Ok(out)
            })
            .await
    }

    /// The newest `limit` messages of `channel_id` with `hlc <= up_to` (or the newest
    /// overall when `up_to` is `None`), returned in `hlc ASC` order. Reads only the tail
    /// of the channel, so its cost does not grow with the channel's age (review-3 R11).
    pub async fn list_group_messages_tail(
        &self,
        channel_id: &str,
        up_to: Option<&HlcTimestamp>,
        limit: usize,
    ) -> Result<Vec<GroupMessageRecord>> {
        let channel = channel_id.to_owned();
        let up_to = up_to.map(ToString::to_string);
        let limit_val = i64::try_from(limit).unwrap_or(i64::MAX);
        self.db
            .read(move |conn| {
                let mut stmt = conn.prepare(
                    "SELECT msg_id, channel_id, project_id, hlc, origin_node_id,
                            sender_kind, sender_id, body, mentions_json, reply_to_msg_id, created_at_ms,
                            source, source_meta_json, attachments_json
                     FROM group_messages
                     WHERE channel_id = ?1
                       AND (?2 IS NULL OR hlc <= ?2)
                     ORDER BY hlc DESC
                     LIMIT ?3",
                )?;
                let rows = stmt.query_map(
                    params![channel, up_to, limit_val],
                    RawGroupMessageRow::from_row,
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

    /// Returns the per-origin frontier of `channel_id`: for every origin node, the highest HLC
    /// stored from it (ordered by origin).
    ///
    /// Sync keeps each origin's stored messages a prefix of that origin's log (in HLC order), so
    /// this frontier names exactly what a peer still has to send (review-3 F2).
    pub async fn channel_frontier(&self, channel_id: &str) -> Result<Vec<(NodeId, HlcTimestamp)>> {
        let channel = channel_id.to_owned();
        self.db
            .read(move |conn| {
                // Authentic held messages count too: their origin wrote them, and asking for
                // them again would only hold them again (review-3 F6).
                let mut stmt = conn.prepare(
                    "SELECT origin_node_id, MAX(hlc)
                     FROM (
                        SELECT origin_node_id, hlc FROM group_messages WHERE channel_id = ?1
                        UNION ALL
                        SELECT origin_node_id, hlc FROM group_message_holds
                        WHERE channel_id = ?1 AND authentic = 1
                     )
                     GROUP BY origin_node_id
                     ORDER BY origin_node_id ASC",
                )?;
                let rows = stmt.query_map(params![channel], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
                })?;
                let mut out = Vec::new();
                for row in rows {
                    let (origin, hlc) = row?;
                    out.push((NodeId::from_str(&origin)?, HlcTimestamp::from_str(&hlc)?));
                }
                Ok(out)
            })
            .await
    }

    /// Lists messages in `channel_id` that lie above `frontier` for their origin (every message
    /// of an origin missing from `frontier`), lowest HLC first, at most `limit`.
    ///
    /// Each origin contributes a contiguous run in HLC order, so a page cut at `limit` still
    /// leaves the receiver with a prefix of every origin's log.
    pub async fn list_group_messages_after_frontier(
        &self,
        channel_id: &str,
        frontier: &[(NodeId, HlcTimestamp)],
        limit: Option<usize>,
    ) -> Result<Vec<GroupMessageRecord>> {
        let channel = channel_id.to_owned();
        let frontier: HashMap<String, String> = frontier
            .iter()
            .map(|(origin, hlc)| (origin.as_str().to_owned(), hlc.to_string()))
            .collect();
        let limit_val = limit.map(|l| l as i64).unwrap_or(-1);

        self.db
            .read(move |conn| {
                let origins: Vec<String> = {
                    let mut stmt = conn.prepare(
                        "SELECT DISTINCT origin_node_id FROM group_messages WHERE channel_id = ?1",
                    )?;
                    let rows = stmt.query_map(params![channel], |row| row.get(0))?;
                    rows.collect::<rusqlite::Result<_>>()?
                };
                let mut stmt = conn.prepare(
                    "SELECT msg_id, channel_id, project_id, hlc, origin_node_id,
                            sender_kind, sender_id, body, mentions_json, reply_to_msg_id, created_at_ms,
                            source, source_meta_json, attachments_json
                     FROM group_messages
                     WHERE channel_id = ?1 AND origin_node_id = ?2 AND hlc > ?3
                     ORDER BY hlc ASC
                     LIMIT ?4",
                )?;
                let mut out = Vec::new();
                for origin in origins {
                    let since = frontier.get(&origin).cloned().unwrap_or_default();
                    let rows = stmt.query_map(
                        params![channel, origin, since, limit_val],
                        RawGroupMessageRow::from_row,
                    )?;
                    for row in rows {
                        out.push(row?.into_record()?);
                    }
                }
                out.sort_by(|a, b| a.hlc.cmp(&b.hlc));
                if let Ok(limit) = usize::try_from(limit_val) {
                    out.truncate(limit);
                }
                Ok(out)
            })
            .await
    }

    /// Stores a synced message that cannot enter `group_messages` yet. Returns `false` if a hold
    /// with the same `msg_id` already exists.
    pub async fn insert_group_message_hold(&self, hold: &GroupMessageHoldRecord) -> Result<bool> {
        let hold = hold.clone();
        self.db
            .write(move |conn| {
                let inserted = conn.execute(
                    "INSERT OR IGNORE INTO group_message_holds (
                        msg_id, channel_id, origin_node_id, hlc, reason, authentic,
                        from_peer_id, detail, message_json, held_at_ms
                     ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
                    params![
                        hold.msg_id,
                        hold.channel_id,
                        hold.origin_node_id.as_str(),
                        hold.hlc.to_string(),
                        hold.reason,
                        hold.authentic,
                        hold.from_peer_id.as_str(),
                        hold.detail,
                        hold.message_json,
                        hold.held_at_ms
                    ],
                )?;
                Ok(inserted > 0)
            })
            .await
    }

    /// Lists held messages (of `channel_id`, or of every channel), lowest HLC first.
    pub async fn list_group_message_holds(
        &self,
        channel_id: Option<&str>,
    ) -> Result<Vec<GroupMessageHoldRecord>> {
        let channel = channel_id.map(str::to_owned);
        self.db
            .read(move |conn| {
                let mut stmt = conn.prepare(
                    "SELECT msg_id, channel_id, origin_node_id, hlc, reason, authentic,
                            from_peer_id, detail, message_json, held_at_ms
                     FROM group_message_holds
                     WHERE ?1 IS NULL OR channel_id = ?1
                     ORDER BY hlc ASC",
                )?;
                let rows = stmt.query_map(params![channel], |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, String>(3)?,
                        row.get::<_, String>(4)?,
                        row.get::<_, bool>(5)?,
                        row.get::<_, String>(6)?,
                        row.get::<_, String>(7)?,
                        row.get::<_, String>(8)?,
                        row.get::<_, i64>(9)?,
                    ))
                })?;
                let mut out = Vec::new();
                for row in rows {
                    let (
                        msg_id,
                        channel_id,
                        origin,
                        hlc,
                        reason,
                        authentic,
                        from,
                        detail,
                        json,
                        at,
                    ) = row?;
                    out.push(GroupMessageHoldRecord {
                        msg_id,
                        channel_id,
                        origin_node_id: NodeId::from_str(&origin)?,
                        hlc: HlcTimestamp::from_str(&hlc)?,
                        reason,
                        authentic,
                        from_peer_id: NodeId::from_str(&from)?,
                        detail,
                        message_json: json,
                        held_at_ms: at,
                    });
                }
                Ok(out)
            })
            .await
    }

    /// Returns, per origin, the highest HLC among held messages that are not known to be
    /// authentic (`authentic = 0`) in `channel_id`.
    pub async fn unverified_hold_frontier(
        &self,
        channel_id: &str,
    ) -> Result<Vec<(NodeId, HlcTimestamp)>> {
        let channel = channel_id.to_owned();
        self.db
            .read(move |conn| {
                let mut stmt = conn.prepare(
                    "SELECT origin_node_id, MAX(hlc)
                     FROM group_message_holds
                     WHERE channel_id = ?1 AND authentic = 0
                     GROUP BY origin_node_id
                     ORDER BY origin_node_id ASC",
                )?;
                let rows = stmt.query_map(params![channel], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
                })?;
                let mut out = Vec::new();
                for row in rows {
                    let (origin, hlc) = row?;
                    out.push((NodeId::from_str(&origin)?, HlcTimestamp::from_str(&hlc)?));
                }
                Ok(out)
            })
            .await
    }

    /// Stores the origin signature of a group message (first one wins).
    pub async fn put_group_message_sig(&self, msg_id: &str, origin_sig: &str) -> Result<()> {
        let id = msg_id.to_owned();
        let sig = origin_sig.to_owned();
        self.db
            .write(move |conn| {
                conn.execute(
                    "INSERT OR IGNORE INTO group_message_sigs (msg_id, origin_sig) VALUES (?1, ?2)",
                    params![id, sig],
                )?;
                Ok(())
            })
            .await
    }

    /// Returns the stored origin signatures of `msg_ids` (missing ids are left out).
    pub async fn list_group_message_sigs(
        &self,
        msg_ids: &[String],
    ) -> Result<HashMap<String, String>> {
        let ids = msg_ids.to_vec();
        self.db
            .read(move |conn| {
                let mut stmt =
                    conn.prepare("SELECT origin_sig FROM group_message_sigs WHERE msg_id = ?1")?;
                let mut out = HashMap::new();
                for id in ids {
                    let sig: Option<String> =
                        stmt.query_row(params![id], |row| row.get(0)).optional()?;
                    if let Some(sig) = sig {
                        out.insert(id, sig);
                    }
                }
                Ok(out)
            })
            .await
    }

    /// Removes a held message. Returns `true` if it was held.
    pub async fn delete_group_message_hold(&self, msg_id: &str) -> Result<bool> {
        let id = msg_id.to_owned();
        self.db
            .write(move |conn| {
                let deleted = conn.execute(
                    "DELETE FROM group_message_holds WHERE msg_id = ?1",
                    params![id],
                )?;
                Ok(deleted > 0)
            })
            .await
    }

    /// Lists every channel that holds at least one message, with its Project (if any), ordered
    /// by channel ID. Federation gossip pulls these channels from paired nodes (`T8.5`).
    pub async fn list_channels(&self) -> Result<Vec<(String, Option<ProjectId>)>> {
        self.db
            .read(move |conn| {
                let mut stmt = conn.prepare(
                    "SELECT channel_id, MAX(project_id)
                     FROM group_messages
                     GROUP BY channel_id
                     ORDER BY channel_id ASC",
                )?;
                let rows = stmt.query_map([], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?))
                })?;
                let mut out = Vec::new();
                for row in rows {
                    let (channel_id, project_id) = row?;
                    out.push((channel_id, project_id.map(ProjectId::new)));
                }
                Ok(out)
            })
            .await
    }

    /// Returns the highest HLC stored in `group_messages` (any channel, any origin).
    pub async fn max_group_message_hlc(&self) -> Result<Option<HlcTimestamp>> {
        self.db
            .read(move |conn| {
                let raw: Option<String> =
                    conn.query_row("SELECT MAX(hlc) FROM group_messages", [], |row| row.get(0))?;
                Ok(raw.as_deref().map(HlcTimestamp::from_str).transpose()?)
            })
            .await
    }

    /// Returns the stored anti-loop state of `channel_id`: `(consecutive_bot_turns, paused)`.
    pub async fn get_channel_state(&self, channel_id: &str) -> Result<Option<(u32, bool)>> {
        let channel = channel_id.to_owned();
        self.db
            .read(move |conn| {
                Ok(conn
                    .query_row(
                        "SELECT consecutive_bot_turns, paused
                         FROM group_chat_channel_state WHERE channel_id = ?1",
                        params![channel],
                        |row| Ok((row.get::<_, u32>(0)?, row.get::<_, bool>(1)?)),
                    )
                    .optional()?)
            })
            .await
    }

    /// Stores the anti-loop state of `channel_id`.
    pub async fn upsert_channel_state(
        &self,
        channel_id: &str,
        consecutive_bot_turns: u32,
        paused: bool,
        now_ms: i64,
    ) -> Result<()> {
        let channel = channel_id.to_owned();
        self.db
            .write(move |conn| {
                conn.execute(
                    "INSERT INTO group_chat_channel_state
                        (channel_id, consecutive_bot_turns, paused, updated_at_ms)
                     VALUES (?1, ?2, ?3, ?4)
                     ON CONFLICT(channel_id) DO UPDATE SET
                        consecutive_bot_turns = excluded.consecutive_bot_turns,
                        paused = excluded.paused,
                        updated_at_ms = excluded.updated_at_ms",
                    params![channel, consecutive_bot_turns, paused, now_ms],
                )?;
                Ok(())
            })
            .await
    }

    /// Deletes all group messages, signatures, holds, anti-loop channel states, and peer sync
    /// cursors belonging to `project_id`. Returns the number of deleted group messages.
    pub async fn delete_for_project(&self, project_id: &ProjectId) -> Result<usize> {
        let pid = project_id.as_str().to_owned();
        // Exact prefix range for `proj:<project_id>:` (`;` is ASCII `:` + 1, no LIKE wildcards).
        let chan_start = format!("proj:{pid}:");
        let chan_end = format!("proj:{pid};");
        self.db
            .write(move |conn| {
                let tx = conn.transaction()?;
                tx.execute(
                    "DELETE FROM group_message_sigs
                     WHERE msg_id IN (
                         SELECT msg_id FROM group_messages
                         WHERE project_id = ?1
                            OR (channel_id >= ?2 AND channel_id < ?3)
                     )",
                    params![&pid, &chan_start, &chan_end],
                )?;
                let deleted_msgs = tx.execute(
                    "DELETE FROM group_messages
                     WHERE project_id = ?1
                        OR (channel_id >= ?2 AND channel_id < ?3)",
                    params![&pid, &chan_start, &chan_end],
                )?;
                tx.execute(
                    "DELETE FROM group_chat_channel_state
                     WHERE channel_id >= ?1 AND channel_id < ?2",
                    params![&chan_start, &chan_end],
                )?;
                tx.execute(
                    "DELETE FROM group_message_holds
                     WHERE channel_id >= ?1 AND channel_id < ?2",
                    params![&chan_start, &chan_end],
                )?;
                tx.execute(
                    "DELETE FROM peer_sync_cursors
                     WHERE channel_id >= ?1 AND channel_id < ?2",
                    params![&chan_start, &chan_end],
                )?;
                tx.execute(
                    "DELETE FROM telegram_project_chats WHERE project_id = ?1",
                    params![&pid],
                )?;
                tx.execute(
                    "DELETE FROM telegram_user_project_access WHERE project_id = ?1",
                    params![&pid],
                )?;
                tx.execute(
                    "DELETE FROM telegram_message_links
                     WHERE channel_id >= ?1 AND channel_id < ?2",
                    params![&chan_start, &chan_end],
                )?;
                tx.commit()?;
                Ok(deleted_msgs)
            })
            .await
    }

    /// Returns the persisted HLC state of local node `node_id` (`node_clock`).
    pub async fn get_node_clock(&self, node_id: &NodeId) -> Result<Option<HlcTimestamp>> {
        let node = node_id.as_str().to_owned();
        self.db
            .read(move |conn| {
                let raw: Option<String> = conn
                    .query_row(
                        "SELECT last_hlc FROM node_clock WHERE node_id = ?1",
                        params![node],
                        |row| row.get(0),
                    )
                    .optional()?;
                Ok(raw.as_deref().map(HlcTimestamp::from_str).transpose()?)
            })
            .await
    }

    /// Stores `hlc` as the HLC state of local node `node_id`. The stored value never moves back:
    /// a lower `hlc` than the stored one is ignored.
    pub async fn save_node_clock(
        &self,
        node_id: &NodeId,
        hlc: &HlcTimestamp,
        now_ms: i64,
    ) -> Result<()> {
        let node = node_id.as_str().to_owned();
        let hlc = hlc.clone();
        self.db
            .write(move |conn| {
                let tx = conn.transaction()?;
                let existing: Option<String> = tx
                    .query_row(
                        "SELECT last_hlc FROM node_clock WHERE node_id = ?1",
                        params![node],
                        |row| row.get(0),
                    )
                    .optional()?;
                let newer = match existing.as_deref().map(HlcTimestamp::from_str) {
                    Some(Ok(stored)) => hlc > stored,
                    // A missing or unreadable row is replaced.
                    _ => true,
                };
                if newer {
                    tx.execute(
                        "INSERT INTO node_clock (node_id, last_hlc, updated_at_ms)
                         VALUES (?1, ?2, ?3)
                         ON CONFLICT(node_id) DO UPDATE SET
                            last_hlc = excluded.last_hlc,
                            updated_at_ms = excluded.updated_at_ms",
                        params![node, hlc.to_string(), now_ms],
                    )?;
                }
                tx.commit()?;
                Ok(())
            })
            .await
    }

    /// Inserts or updates the replication cursor for `(peer_node_id, channel_id)`.
    pub async fn upsert_peer_sync_cursor(&self, cursor: &PeerSyncCursorRecord) -> Result<()> {
        let peer_node_id = cursor.peer_node_id.as_str().to_owned();
        let channel_id = cursor.channel_id.clone();
        let last_hlc = cursor.last_hlc.to_string();

        self.db
            .write(move |conn| {
                conn.execute(
                    "INSERT INTO peer_sync_cursors (peer_node_id, channel_id, last_hlc)
                     VALUES (?1, ?2, ?3)
                     ON CONFLICT(peer_node_id, channel_id) DO UPDATE SET
                        last_hlc = excluded.last_hlc",
                    params![peer_node_id, channel_id, last_hlc],
                )?;
                Ok(())
            })
            .await
    }

    /// Fetches the replication cursor for `(peer_node_id, channel_id)`.
    pub async fn get_peer_sync_cursor(
        &self,
        peer_node_id: &NodeId,
        channel_id: &str,
    ) -> Result<Option<PeerSyncCursorRecord>> {
        let peer = peer_node_id.as_str().to_owned();
        let channel = channel_id.to_owned();
        self.db
            .read(move |conn| {
                let row = conn
                    .query_row(
                        "SELECT peer_node_id, channel_id, last_hlc
                         FROM peer_sync_cursors
                         WHERE peer_node_id = ?1 AND channel_id = ?2",
                        params![peer, channel],
                        RawPeerCursorRow::from_row,
                    )
                    .optional()?;
                match row {
                    Some(raw) => Ok(Some(raw.into_record()?)),
                    None => Ok(None),
                }
            })
            .await
    }

    /// Lists all channel sync cursors for a given peer node.
    pub async fn list_peer_sync_cursors(
        &self,
        peer_node_id: &NodeId,
    ) -> Result<Vec<PeerSyncCursorRecord>> {
        let peer = peer_node_id.as_str().to_owned();
        self.db
            .read(move |conn| {
                let mut stmt = conn.prepare(
                    "SELECT peer_node_id, channel_id, last_hlc
                     FROM peer_sync_cursors
                     WHERE peer_node_id = ?1
                     ORDER BY channel_id ASC",
                )?;
                let rows = stmt.query_map(params![peer], RawPeerCursorRow::from_row)?;
                let mut out = Vec::new();
                for row in rows {
                    out.push(row?.into_record()?);
                }
                Ok(out)
            })
            .await
    }
}

struct RawGroupMessageRow {
    msg_id: String,
    channel_id: String,
    project_id: Option<String>,
    hlc: String,
    origin_node_id: String,
    sender_kind: String,
    sender_id: String,
    body: String,
    mentions_json: String,
    reply_to_msg_id: Option<String>,
    created_at_ms: i64,
    source: String,
    source_meta_json: Option<String>,
    attachments_json: String,
}

impl RawGroupMessageRow {
    fn from_row(row: &Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            msg_id: row.get(0)?,
            channel_id: row.get(1)?,
            project_id: row.get(2)?,
            hlc: row.get(3)?,
            origin_node_id: row.get(4)?,
            sender_kind: row.get(5)?,
            sender_id: row.get(6)?,
            body: row.get(7)?,
            mentions_json: row.get(8)?,
            reply_to_msg_id: row.get(9)?,
            created_at_ms: row.get(10)?,
            source: row.get(11)?,
            source_meta_json: row.get(12)?,
            attachments_json: row.get(13)?,
        })
    }

    fn into_record(self) -> Result<GroupMessageRecord> {
        let source_meta = self
            .source_meta_json
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .map(serde_json::from_str)
            .transpose()?;
        let attachments = serde_json::from_str(&self.attachments_json).unwrap_or_default();
        Ok(GroupMessageRecord {
            msg_id: self.msg_id,
            channel_id: self.channel_id,
            project_id: self
                .project_id
                .as_deref()
                .map(ProjectId::from_str)
                .transpose()?,
            hlc: HlcTimestamp::from_str(&self.hlc)?,
            origin_node_id: NodeId::from_str(&self.origin_node_id)?,
            sender_kind: self.sender_kind,
            sender_id: self.sender_id,
            body: self.body,
            mentions: serde_json::from_str(&self.mentions_json)?,
            reply_to_msg_id: self.reply_to_msg_id,
            created_at_ms: self.created_at_ms,
            source: if self.source.trim().is_empty() {
                GROUP_MESSAGE_SOURCE_LOCAL.to_owned()
            } else {
                self.source
            },
            source_meta,
            attachments,
        })
    }
}

struct RawPeerCursorRow {
    peer_node_id: String,
    channel_id: String,
    last_hlc: String,
}

impl RawPeerCursorRow {
    fn from_row(row: &Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            peer_node_id: row.get(0)?,
            channel_id: row.get(1)?,
            last_hlc: row.get(2)?,
        })
    }

    fn into_record(self) -> Result<PeerSyncCursorRecord> {
        Ok(PeerSyncCursorRecord {
            peer_node_id: NodeId::from_str(&self.peer_node_id)?,
            channel_id: self.channel_id,
            last_hlc: HlcTimestamp::from_str(&self.last_hlc)?,
        })
    }
}
