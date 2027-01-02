//! Repository for the Telegram adapter tables: per-bot Telegram accounts, project-to-group
//! links, human Telegram users & yes/no project/bot access, discovered chats/users, message
//! deduplication/threading links, and one-click setup tokens.

use crate::db::StorageDb;
use crate::error::Result;
use bs_proto::{BotId, ProjectId};
use rusqlite::{params, OptionalExtension};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::str::FromStr;

/// Setup token kind: link or create a Telegram group for a Project via `?startgroup=`.
pub const TELEGRAM_TOKEN_LINK_PROJECT_GROUP: &str = "link_project_group";
/// Setup token kind: pair a human Telegram user via `?start=`.
pub const TELEGRAM_TOKEN_PAIR_USER: &str = "pair_user";

/// Direction of a linked Telegram message.
pub const TELEGRAM_MSG_INBOUND: &str = "inbound";
pub const TELEGRAM_MSG_OUTBOUND: &str = "outbound";

/// One Bot Swarm Bot's linked Telegram bot account (token is stored in Vault, never here).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TelegramBotAccountRecord {
    pub bot_id: BotId,
    pub telegram_bot_user_id: i64,
    pub username: String,
    pub display_name: String,
    pub can_join_groups: bool,
    pub can_read_all_group_messages: bool,
    pub enabled: bool,
    pub last_update_id: i64,
    pub last_error: Option<String>,
    pub updated_at_ms: i64,
}

/// Link between a Bot Swarm Project's group chat and a Telegram private group / supergroup.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TelegramProjectChatRecord {
    pub project_id: ProjectId,
    pub telegram_chat_id: i64,
    pub chat_title: String,
    pub chat_type: String,
    pub enabled: bool,
    pub relay_local_user_messages: bool,
    pub linked_by_bot_id: Option<BotId>,
    pub updated_at_ms: i64,
}

/// One human Telegram user configured in Bot Swarm (never a bot account).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TelegramUserRecord {
    pub telegram_user_id: i64,
    pub username: Option<String>,
    pub display_name: String,
    pub allowed: bool,
    pub allow_direct_messages: bool,
    pub allow_group_chats: bool,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
}

/// A Telegram user together with their explicit Yes/No Project and Bot access lists.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TelegramUserWithAccess {
    pub user: TelegramUserRecord,
    /// Project IDs for which this user has `allowed = true`.
    pub project_ids: Vec<ProjectId>,
    /// Bot IDs for which this user has `allowed = true`.
    pub bot_ids: Vec<BotId>,
}

/// A Telegram group/supergroup observed by one or more linked bots.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TelegramKnownChatRecord {
    pub telegram_chat_id: i64,
    pub chat_title: String,
    pub chat_type: String,
    pub seen_by_bots: Vec<BotId>,
    pub last_seen_ms: i64,
}

/// A human Telegram user observed messaging a bot or group (for one-click approval).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TelegramSeenUserRecord {
    pub telegram_user_id: i64,
    pub username: Option<String>,
    pub display_name: String,
    pub last_chat_id: Option<i64>,
    pub last_chat_title: Option<String>,
    pub last_seen_ms: i64,
}

/// Deduplication and reply-threading link between a Telegram message and a Bot Swarm message.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TelegramMessageLinkRecord {
    pub telegram_chat_id: i64,
    pub telegram_message_id: i64,
    pub direction: String,
    pub channel_id: String,
    pub bs_msg_id: Option<String>,
    pub bot_id: Option<BotId>,
    pub created_at_ms: i64,
}

/// Short-lived one-click setup deep-link token.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TelegramSetupTokenRecord {
    pub token: String,
    pub kind: String,
    pub target_id: Option<String>,
    pub bot_id: BotId,
    pub expires_at_ms: i64,
    pub used_at_ms: Option<i64>,
    pub created_at_ms: i64,
}

/// Async CRUD repository for Telegram adapter state.
#[derive(Debug, Clone)]
pub struct TelegramRepo {
    db: StorageDb,
}

impl TelegramRepo {
    pub fn new(db: StorageDb) -> Self {
        Self { db }
    }

    // ------------------------------------------------------------------------
    // Bot accounts
    // ------------------------------------------------------------------------

    pub async fn upsert_bot_account(&self, record: &TelegramBotAccountRecord) -> Result<()> {
        let rec = record.clone();
        self.db
            .write(move |conn| {
                conn.execute(
                    "INSERT INTO telegram_bot_accounts (
                        bot_id, telegram_bot_user_id, username, display_name,
                        can_join_groups, can_read_all_group_messages, enabled,
                        last_update_id, last_error, updated_at_ms
                     ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
                     ON CONFLICT(bot_id) DO UPDATE SET
                        telegram_bot_user_id = excluded.telegram_bot_user_id,
                        username = excluded.username,
                        display_name = excluded.display_name,
                        can_join_groups = excluded.can_join_groups,
                        can_read_all_group_messages = excluded.can_read_all_group_messages,
                        enabled = excluded.enabled,
                        last_update_id = excluded.last_update_id,
                        last_error = excluded.last_error,
                        updated_at_ms = excluded.updated_at_ms",
                    params![
                        rec.bot_id.as_str(),
                        rec.telegram_bot_user_id,
                        rec.username,
                        rec.display_name,
                        rec.can_join_groups,
                        rec.can_read_all_group_messages,
                        rec.enabled,
                        rec.last_update_id,
                        rec.last_error,
                        rec.updated_at_ms,
                    ],
                )?;
                Ok(())
            })
            .await
    }

    pub async fn get_bot_account(
        &self,
        bot_id: &BotId,
    ) -> Result<Option<TelegramBotAccountRecord>> {
        let id = bot_id.as_str().to_owned();
        self.db
            .read(move |conn| {
                let row = conn
                    .query_row(
                        "SELECT bot_id, telegram_bot_user_id, username, display_name,
                                can_join_groups, can_read_all_group_messages, enabled,
                                last_update_id, last_error, updated_at_ms
                         FROM telegram_bot_accounts WHERE bot_id = ?1",
                        params![id],
                        row_to_bot_account,
                    )
                    .optional()?;
                row.transpose()
            })
            .await
    }

    pub async fn list_bot_accounts(&self) -> Result<Vec<TelegramBotAccountRecord>> {
        self.db
            .read(move |conn| {
                let mut stmt = conn.prepare(
                    "SELECT bot_id, telegram_bot_user_id, username, display_name,
                            can_join_groups, can_read_all_group_messages, enabled,
                            last_update_id, last_error, updated_at_ms
                     FROM telegram_bot_accounts
                     ORDER BY bot_id ASC",
                )?;
                let rows = stmt.query_map([], row_to_bot_account)?;
                let mut out = Vec::new();
                for row in rows {
                    out.push(row??);
                }
                Ok(out)
            })
            .await
    }

    pub async fn set_bot_enabled(
        &self,
        bot_id: &BotId,
        enabled: bool,
        now_ms: i64,
    ) -> Result<bool> {
        let id = bot_id.as_str().to_owned();
        self.db
            .write(move |conn| {
                let updated = conn.execute(
                    "UPDATE telegram_bot_accounts
                     SET enabled = ?2, updated_at_ms = ?3
                     WHERE bot_id = ?1",
                    params![id, enabled, now_ms],
                )?;
                Ok(updated > 0)
            })
            .await
    }

    pub async fn update_bot_poll_state(
        &self,
        bot_id: &BotId,
        last_update_id: Option<i64>,
        last_error: Option<String>,
        now_ms: i64,
    ) -> Result<()> {
        let id = bot_id.as_str().to_owned();
        self.db
            .write(move |conn| {
                if let Some(uid) = last_update_id {
                    conn.execute(
                        "UPDATE telegram_bot_accounts
                         SET last_update_id = MAX(last_update_id, ?2),
                             last_error = ?3,
                             updated_at_ms = ?4
                         WHERE bot_id = ?1",
                        params![id, uid, last_error, now_ms],
                    )?;
                } else {
                    conn.execute(
                        "UPDATE telegram_bot_accounts
                         SET last_error = ?2,
                             updated_at_ms = ?3
                         WHERE bot_id = ?1",
                        params![id, last_error, now_ms],
                    )?;
                }
                Ok(())
            })
            .await
    }

    pub async fn delete_bot_account(&self, bot_id: &BotId) -> Result<bool> {
        let id = bot_id.as_str().to_owned();
        self.db
            .write(move |conn| {
                let deleted = conn.execute(
                    "DELETE FROM telegram_bot_accounts WHERE bot_id = ?1",
                    params![id],
                )?;
                Ok(deleted > 0)
            })
            .await
    }

    // ------------------------------------------------------------------------
    // Project <-> Telegram group chat links
    // ------------------------------------------------------------------------

    pub async fn upsert_project_chat(&self, record: &TelegramProjectChatRecord) -> Result<()> {
        let rec = record.clone();
        self.db
            .write(move |conn| {
                let tx = conn.transaction()?;
                // A Telegram group can only belong to one Project at a time: move it cleanly if
                // re-linked to another Project.
                tx.execute(
                    "DELETE FROM telegram_project_chats
                     WHERE telegram_chat_id = ?1 AND project_id != ?2",
                    params![rec.telegram_chat_id, rec.project_id.as_str()],
                )?;
                tx.execute(
                    "INSERT INTO telegram_project_chats (
                        project_id, telegram_chat_id, chat_title, chat_type,
                        enabled, relay_local_user_messages, linked_by_bot_id, updated_at_ms
                     ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
                     ON CONFLICT(project_id) DO UPDATE SET
                        telegram_chat_id = excluded.telegram_chat_id,
                        chat_title = excluded.chat_title,
                        chat_type = excluded.chat_type,
                        enabled = excluded.enabled,
                        relay_local_user_messages = excluded.relay_local_user_messages,
                        linked_by_bot_id = excluded.linked_by_bot_id,
                        updated_at_ms = excluded.updated_at_ms",
                    params![
                        rec.project_id.as_str(),
                        rec.telegram_chat_id,
                        rec.chat_title,
                        rec.chat_type,
                        rec.enabled,
                        rec.relay_local_user_messages,
                        rec.linked_by_bot_id.as_ref().map(|b| b.as_str()),
                        rec.updated_at_ms,
                    ],
                )?;
                tx.commit()?;
                Ok(())
            })
            .await
    }

    pub async fn get_project_chat(
        &self,
        project_id: &ProjectId,
    ) -> Result<Option<TelegramProjectChatRecord>> {
        let id = project_id.as_str().to_owned();
        self.db
            .read(move |conn| {
                let row = conn
                    .query_row(
                        "SELECT project_id, telegram_chat_id, chat_title, chat_type,
                                enabled, relay_local_user_messages, linked_by_bot_id, updated_at_ms
                         FROM telegram_project_chats WHERE project_id = ?1",
                        params![id],
                        row_to_project_chat,
                    )
                    .optional()?;
                row.transpose()
            })
            .await
    }

    pub async fn get_project_chat_by_telegram_id(
        &self,
        telegram_chat_id: i64,
    ) -> Result<Option<TelegramProjectChatRecord>> {
        self.db
            .read(move |conn| {
                let row = conn
                    .query_row(
                        "SELECT project_id, telegram_chat_id, chat_title, chat_type,
                                enabled, relay_local_user_messages, linked_by_bot_id, updated_at_ms
                         FROM telegram_project_chats WHERE telegram_chat_id = ?1",
                        params![telegram_chat_id],
                        row_to_project_chat,
                    )
                    .optional()?;
                row.transpose()
            })
            .await
    }

    pub async fn list_project_chats(&self) -> Result<Vec<TelegramProjectChatRecord>> {
        self.db
            .read(move |conn| {
                let mut stmt = conn.prepare(
                    "SELECT project_id, telegram_chat_id, chat_title, chat_type,
                            enabled, relay_local_user_messages, linked_by_bot_id, updated_at_ms
                     FROM telegram_project_chats
                     ORDER BY project_id ASC",
                )?;
                let rows = stmt.query_map([], row_to_project_chat)?;
                let mut out = Vec::new();
                for row in rows {
                    out.push(row??);
                }
                Ok(out)
            })
            .await
    }

    pub async fn delete_project_chat(&self, project_id: &ProjectId) -> Result<bool> {
        let id = project_id.as_str().to_owned();
        self.db
            .write(move |conn| {
                let deleted = conn.execute(
                    "DELETE FROM telegram_project_chats WHERE project_id = ?1",
                    params![id],
                )?;
                Ok(deleted > 0)
            })
            .await
    }

    // ------------------------------------------------------------------------
    // Telegram human users & Yes/No access
    // ------------------------------------------------------------------------

    pub async fn upsert_user(&self, user: &TelegramUserRecord) -> Result<()> {
        let u = user.clone();
        self.db
            .write(move |conn| {
                conn.execute(
                    "INSERT INTO telegram_users (
                        telegram_user_id, username, display_name, allowed,
                        allow_direct_messages, allow_group_chats, created_at_ms, updated_at_ms
                     ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
                     ON CONFLICT(telegram_user_id) DO UPDATE SET
                        username = excluded.username,
                        display_name = excluded.display_name,
                        allowed = excluded.allowed,
                        allow_direct_messages = excluded.allow_direct_messages,
                        allow_group_chats = excluded.allow_group_chats,
                        updated_at_ms = excluded.updated_at_ms",
                    params![
                        u.telegram_user_id,
                        u.username,
                        u.display_name,
                        u.allowed,
                        u.allow_direct_messages,
                        u.allow_group_chats,
                        u.created_at_ms,
                        u.updated_at_ms,
                    ],
                )?;
                Ok(())
            })
            .await
    }

    pub async fn get_user(&self, telegram_user_id: i64) -> Result<Option<TelegramUserRecord>> {
        self.db
            .read(move |conn| {
                conn.query_row(
                    "SELECT telegram_user_id, username, display_name, allowed,
                            allow_direct_messages, allow_group_chats, created_at_ms, updated_at_ms
                     FROM telegram_users WHERE telegram_user_id = ?1",
                    params![telegram_user_id],
                    row_to_user,
                )
                .optional()
                .map_err(Into::into)
            })
            .await
    }

    pub async fn list_users_with_access(&self) -> Result<Vec<TelegramUserWithAccess>> {
        self.db
            .read(move |conn| {
                let users: Vec<TelegramUserRecord> = {
                    let mut stmt = conn.prepare(
                        "SELECT telegram_user_id, username, display_name, allowed,
                                allow_direct_messages, allow_group_chats, created_at_ms, updated_at_ms
                         FROM telegram_users
                         ORDER BY display_name COLLATE NOCASE ASC, telegram_user_id ASC",
                    )?;
                    let rows = stmt.query_map([], row_to_user)?;
                    rows.collect::<rusqlite::Result<_>>()?
                };

                let mut proj_stmt = conn.prepare(
                    "SELECT project_id FROM telegram_user_project_access
                     WHERE telegram_user_id = ?1 AND allowed = 1
                     ORDER BY project_id ASC",
                )?;
                let mut bot_stmt = conn.prepare(
                    "SELECT bot_id FROM telegram_user_bot_access
                     WHERE telegram_user_id = ?1 AND allowed = 1
                     ORDER BY bot_id ASC",
                )?;

                let mut out = Vec::with_capacity(users.len());
                for user in users {
                    let uid = user.telegram_user_id;
                    let project_ids = proj_stmt
                        .query_map(params![uid], |r| r.get::<_, String>(0))?
                        .collect::<rusqlite::Result<Vec<_>>>()?
                        .into_iter()
                        .map(|s| ProjectId::from_str(&s))
                        .collect::<std::result::Result<Vec<_>, _>>()?;
                    let bot_ids = bot_stmt
                        .query_map(params![uid], |r| r.get::<_, String>(0))?
                        .collect::<rusqlite::Result<Vec<_>>>()?
                        .into_iter()
                        .map(|s| BotId::from_str(&s))
                        .collect::<std::result::Result<Vec<_>, _>>()?;
                    out.push(TelegramUserWithAccess {
                        user,
                        project_ids,
                        bot_ids,
                    });
                }
                Ok(out)
            })
            .await
    }

    pub async fn delete_user(&self, telegram_user_id: i64) -> Result<bool> {
        self.db
            .write(move |conn| {
                let deleted = conn.execute(
                    "DELETE FROM telegram_users WHERE telegram_user_id = ?1",
                    params![telegram_user_id],
                )?;
                Ok(deleted > 0)
            })
            .await
    }

    pub async fn set_user_project_access(
        &self,
        telegram_user_id: i64,
        project_id: &ProjectId,
        allowed: bool,
    ) -> Result<()> {
        let pid = project_id.as_str().to_owned();
        self.db
            .write(move |conn| {
                if allowed {
                    conn.execute(
                        "INSERT INTO telegram_user_project_access (telegram_user_id, project_id, allowed)
                         VALUES (?1, ?2, 1)
                         ON CONFLICT(telegram_user_id, project_id) DO UPDATE SET allowed = 1",
                        params![telegram_user_id, pid],
                    )?;
                } else {
                    conn.execute(
                        "DELETE FROM telegram_user_project_access
                         WHERE telegram_user_id = ?1 AND project_id = ?2",
                        params![telegram_user_id, pid],
                    )?;
                }
                Ok(())
            })
            .await
    }

    pub async fn set_user_bot_access(
        &self,
        telegram_user_id: i64,
        bot_id: &BotId,
        allowed: bool,
    ) -> Result<()> {
        let bid = bot_id.as_str().to_owned();
        self.db
            .write(move |conn| {
                if allowed {
                    conn.execute(
                        "INSERT INTO telegram_user_bot_access (telegram_user_id, bot_id, allowed)
                         VALUES (?1, ?2, 1)
                         ON CONFLICT(telegram_user_id, bot_id) DO UPDATE SET allowed = 1",
                        params![telegram_user_id, bid],
                    )?;
                } else {
                    conn.execute(
                        "DELETE FROM telegram_user_bot_access
                         WHERE telegram_user_id = ?1 AND bot_id = ?2",
                        params![telegram_user_id, bid],
                    )?;
                }
                Ok(())
            })
            .await
    }

    pub async fn user_has_project_access(
        &self,
        telegram_user_id: i64,
        project_id: &ProjectId,
    ) -> Result<bool> {
        let pid = project_id.as_str().to_owned();
        self.db
            .read(move |conn| {
                let allowed: Option<bool> = conn
                    .query_row(
                        "SELECT allowed FROM telegram_user_project_access
                         WHERE telegram_user_id = ?1 AND project_id = ?2",
                        params![telegram_user_id, pid],
                        |r| r.get(0),
                    )
                    .optional()?;
                Ok(allowed.unwrap_or(false))
            })
            .await
    }

    pub async fn user_has_bot_access(&self, telegram_user_id: i64, bot_id: &BotId) -> Result<bool> {
        let bid = bot_id.as_str().to_owned();
        self.db
            .read(move |conn| {
                let allowed: Option<bool> = conn
                    .query_row(
                        "SELECT allowed FROM telegram_user_bot_access
                         WHERE telegram_user_id = ?1 AND bot_id = ?2",
                        params![telegram_user_id, bid],
                        |r| r.get(0),
                    )
                    .optional()?;
                Ok(allowed.unwrap_or(false))
            })
            .await
    }

    // ------------------------------------------------------------------------
    // Discovered chats & seen users (for one-click setup)
    // ------------------------------------------------------------------------

    pub async fn record_known_chat(
        &self,
        telegram_chat_id: i64,
        chat_title: &str,
        chat_type: &str,
        seen_by_bot: &BotId,
        now_ms: i64,
    ) -> Result<()> {
        let title = chat_title.to_owned();
        let ctype = chat_type.to_owned();
        let bot = seen_by_bot.as_str().to_owned();
        self.db
            .write(move |conn| {
                let existing: Option<String> = conn
                    .query_row(
                        "SELECT seen_by_bots_json FROM telegram_known_chats WHERE telegram_chat_id = ?1",
                        params![telegram_chat_id],
                        |r| r.get(0),
                    )
                    .optional()?;
                let mut set: BTreeSet<String> = existing
                    .as_deref()
                    .and_then(|raw| serde_json::from_str(raw).ok())
                    .unwrap_or_default();
                set.insert(bot);
                let json = serde_json::to_string(&set.into_iter().collect::<Vec<_>>())?;
                conn.execute(
                    "INSERT INTO telegram_known_chats (
                        telegram_chat_id, chat_title, chat_type, seen_by_bots_json, last_seen_ms
                     ) VALUES (?1, ?2, ?3, ?4, ?5)
                     ON CONFLICT(telegram_chat_id) DO UPDATE SET
                        chat_title = excluded.chat_title,
                        chat_type = excluded.chat_type,
                        seen_by_bots_json = excluded.seen_by_bots_json,
                        last_seen_ms = excluded.last_seen_ms",
                    params![telegram_chat_id, title, ctype, json, now_ms],
                )?;
                Ok(())
            })
            .await
    }

    pub async fn list_known_chats(&self) -> Result<Vec<TelegramKnownChatRecord>> {
        self.db
            .read(move |conn| {
                let mut stmt = conn.prepare(
                    "SELECT telegram_chat_id, chat_title, chat_type, seen_by_bots_json, last_seen_ms
                     FROM telegram_known_chats
                     ORDER BY last_seen_ms DESC",
                )?;
                let rows = stmt.query_map([], |r| {
                    Ok((
                        r.get::<_, i64>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, String>(3)?,
                        r.get::<_, i64>(4)?,
                    ))
                })?;
                let mut out = Vec::new();
                for row in rows {
                    let (chat_id, chat_title, chat_type, bots_json, last_seen_ms) = row?;
                    let bot_strs: Vec<String> = serde_json::from_str(&bots_json).unwrap_or_default();
                    let seen_by_bots = bot_strs
                        .into_iter()
                        .filter_map(|s| BotId::from_str(&s).ok())
                        .collect();
                    out.push(TelegramKnownChatRecord {
                        telegram_chat_id: chat_id,
                        chat_title,
                        chat_type,
                        seen_by_bots,
                        last_seen_ms,
                    });
                }
                Ok(out)
            })
            .await
    }

    pub async fn record_seen_user(&self, seen: &TelegramSeenUserRecord) -> Result<()> {
        let s = seen.clone();
        self.db
            .write(move |conn| {
                conn.execute(
                    "INSERT INTO telegram_seen_users (
                        telegram_user_id, username, display_name,
                        last_chat_id, last_chat_title, last_seen_ms
                     ) VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                     ON CONFLICT(telegram_user_id) DO UPDATE SET
                        username = excluded.username,
                        display_name = excluded.display_name,
                        last_chat_id = excluded.last_chat_id,
                        last_chat_title = excluded.last_chat_title,
                        last_seen_ms = excluded.last_seen_ms",
                    params![
                        s.telegram_user_id,
                        s.username,
                        s.display_name,
                        s.last_chat_id,
                        s.last_chat_title,
                        s.last_seen_ms,
                    ],
                )?;
                Ok(())
            })
            .await
    }

    pub async fn list_seen_users(&self) -> Result<Vec<TelegramSeenUserRecord>> {
        self.db
            .read(move |conn| {
                let mut stmt = conn.prepare(
                    "SELECT telegram_user_id, username, display_name,
                            last_chat_id, last_chat_title, last_seen_ms
                     FROM telegram_seen_users
                     ORDER BY last_seen_ms DESC
                     LIMIT 50",
                )?;
                let rows = stmt.query_map([], |r| {
                    Ok(TelegramSeenUserRecord {
                        telegram_user_id: r.get(0)?,
                        username: r.get(1)?,
                        display_name: r.get(2)?,
                        last_chat_id: r.get(3)?,
                        last_chat_title: r.get(4)?,
                        last_seen_ms: r.get(5)?,
                    })
                })?;
                let mut out = Vec::new();
                for row in rows {
                    out.push(row?);
                }
                Ok(out)
            })
            .await
    }

    pub async fn delete_seen_user(&self, telegram_user_id: i64) -> Result<()> {
        self.db
            .write(move |conn| {
                conn.execute(
                    "DELETE FROM telegram_seen_users WHERE telegram_user_id = ?1",
                    params![telegram_user_id],
                )?;
                Ok(())
            })
            .await
    }

    // ------------------------------------------------------------------------
    // Message deduplication & reply threading
    // ------------------------------------------------------------------------

    /// Atomically claims `(telegram_chat_id, telegram_message_id)`.
    /// Returns `Ok(true)` if newly inserted (caller should ingest), or `Ok(false)` if another
    /// bot already claimed/sent this Telegram message.
    pub async fn claim_message_link(&self, link: &TelegramMessageLinkRecord) -> Result<bool> {
        let l = link.clone();
        self.db
            .write(move |conn| {
                let inserted = conn.execute(
                    "INSERT OR IGNORE INTO telegram_message_links (
                        telegram_chat_id, telegram_message_id, direction,
                        channel_id, bs_msg_id, bot_id, created_at_ms
                     ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                    params![
                        l.telegram_chat_id,
                        l.telegram_message_id,
                        l.direction,
                        l.channel_id,
                        l.bs_msg_id,
                        l.bot_id.as_ref().map(|b| b.as_str()),
                        l.created_at_ms,
                    ],
                )?;
                Ok(inserted > 0)
            })
            .await
    }

    pub async fn set_message_link_bs_msg_id(
        &self,
        telegram_chat_id: i64,
        telegram_message_id: i64,
        bs_msg_id: &str,
    ) -> Result<()> {
        let msg_id = bs_msg_id.to_owned();
        self.db
            .write(move |conn| {
                conn.execute(
                    "UPDATE telegram_message_links
                     SET bs_msg_id = ?3
                     WHERE telegram_chat_id = ?1 AND telegram_message_id = ?2",
                    params![telegram_chat_id, telegram_message_id, msg_id],
                )?;
                Ok(())
            })
            .await
    }

    pub async fn get_message_link(
        &self,
        telegram_chat_id: i64,
        telegram_message_id: i64,
    ) -> Result<Option<TelegramMessageLinkRecord>> {
        self.db
            .read(move |conn| {
                let row = conn
                    .query_row(
                        "SELECT telegram_chat_id, telegram_message_id, direction,
                                channel_id, bs_msg_id, bot_id, created_at_ms
                         FROM telegram_message_links
                         WHERE telegram_chat_id = ?1 AND telegram_message_id = ?2",
                        params![telegram_chat_id, telegram_message_id],
                        row_to_message_link,
                    )
                    .optional()?;
                row.transpose()
            })
            .await
    }

    pub async fn get_message_link_by_bs_msg(
        &self,
        bs_msg_id: &str,
    ) -> Result<Option<TelegramMessageLinkRecord>> {
        let id = bs_msg_id.to_owned();
        self.db
            .read(move |conn| {
                let row = conn
                    .query_row(
                        "SELECT telegram_chat_id, telegram_message_id, direction,
                                channel_id, bs_msg_id, bot_id, created_at_ms
                         FROM telegram_message_links
                         WHERE bs_msg_id = ?1
                         ORDER BY created_at_ms DESC
                         LIMIT 1",
                        params![id],
                        row_to_message_link,
                    )
                    .optional()?;
                row.transpose()
            })
            .await
    }

    // ------------------------------------------------------------------------
    // One-click setup tokens
    // ------------------------------------------------------------------------

    pub async fn insert_setup_token(&self, record: &TelegramSetupTokenRecord) -> Result<()> {
        let rec = record.clone();
        self.db
            .write(move |conn| {
                conn.execute(
                    "INSERT INTO telegram_setup_tokens (
                        token, kind, target_id, bot_id, expires_at_ms, used_at_ms, created_at_ms
                     ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                    params![
                        rec.token,
                        rec.kind,
                        rec.target_id,
                        rec.bot_id.as_str(),
                        rec.expires_at_ms,
                        rec.used_at_ms,
                        rec.created_at_ms,
                    ],
                )?;
                Ok(())
            })
            .await
    }

    /// Consumes a valid, unexpired, unused setup token atomically and returns it.
    pub async fn consume_setup_token(
        &self,
        token: &str,
        expected_kind: &str,
        now_ms: i64,
    ) -> Result<Option<TelegramSetupTokenRecord>> {
        let tok = token.to_owned();
        let kind = expected_kind.to_owned();
        self.db
            .write(move |conn| {
                let tx = conn.transaction()?;
                let found = tx
                    .query_row(
                        "SELECT token, kind, target_id, bot_id, expires_at_ms, used_at_ms, created_at_ms
                         FROM telegram_setup_tokens
                         WHERE token = ?1 AND kind = ?2 AND used_at_ms IS NULL AND expires_at_ms > ?3",
                        params![tok, kind, now_ms],
                        row_to_setup_token,
                    )
                    .optional()?
                    .transpose()?;
                if let Some(mut rec) = found {
                    tx.execute(
                        "UPDATE telegram_setup_tokens SET used_at_ms = ?2 WHERE token = ?1",
                        params![rec.token, now_ms],
                    )?;
                    rec.used_at_ms = Some(now_ms);
                    tx.commit()?;
                    Ok(Some(rec))
                } else {
                    Ok(None)
                }
            })
            .await
    }
}

fn row_to_bot_account(row: &rusqlite::Row<'_>) -> rusqlite::Result<Result<TelegramBotAccountRecord>> {
    let bot_id_raw: String = row.get(0)?;
    let telegram_bot_user_id: i64 = row.get(1)?;
    let username: String = row.get(2)?;
    let display_name: String = row.get(3)?;
    let can_join_groups: bool = row.get(4)?;
    let can_read_all_group_messages: bool = row.get(5)?;
    let enabled: bool = row.get(6)?;
    let last_update_id: i64 = row.get(7)?;
    let last_error: Option<String> = row.get(8)?;
    let updated_at_ms: i64 = row.get(9)?;
    Ok(BotId::from_str(&bot_id_raw)
        .map_err(Into::into)
        .map(|bot_id| TelegramBotAccountRecord {
            bot_id,
            telegram_bot_user_id,
            username,
            display_name,
            can_join_groups,
            can_read_all_group_messages,
            enabled,
            last_update_id,
            last_error,
            updated_at_ms,
        }))
}

fn row_to_project_chat(
    row: &rusqlite::Row<'_>,
) -> rusqlite::Result<Result<TelegramProjectChatRecord>> {
    let project_id_raw: String = row.get(0)?;
    let telegram_chat_id: i64 = row.get(1)?;
    let chat_title: String = row.get(2)?;
    let chat_type: String = row.get(3)?;
    let enabled: bool = row.get(4)?;
    let relay_local_user_messages: bool = row.get(5)?;
    let linked_by_bot_raw: Option<String> = row.get(6)?;
    let updated_at_ms: i64 = row.get(7)?;
    Ok((|| -> Result<TelegramProjectChatRecord> {
        Ok(TelegramProjectChatRecord {
            project_id: ProjectId::from_str(&project_id_raw)?,
            telegram_chat_id,
            chat_title,
            chat_type,
            enabled,
            relay_local_user_messages,
            linked_by_bot_id: linked_by_bot_raw
                .as_deref()
                .map(BotId::from_str)
                .transpose()?,
            updated_at_ms,
        })
    })())
}

fn row_to_user(row: &rusqlite::Row<'_>) -> rusqlite::Result<TelegramUserRecord> {
    Ok(TelegramUserRecord {
        telegram_user_id: row.get(0)?,
        username: row.get(1)?,
        display_name: row.get(2)?,
        allowed: row.get(3)?,
        allow_direct_messages: row.get(4)?,
        allow_group_chats: row.get(5)?,
        created_at_ms: row.get(6)?,
        updated_at_ms: row.get(7)?,
    })
}

fn row_to_message_link(
    row: &rusqlite::Row<'_>,
) -> rusqlite::Result<Result<TelegramMessageLinkRecord>> {
    let telegram_chat_id: i64 = row.get(0)?;
    let telegram_message_id: i64 = row.get(1)?;
    let direction: String = row.get(2)?;
    let channel_id: String = row.get(3)?;
    let bs_msg_id: Option<String> = row.get(4)?;
    let bot_id_raw: Option<String> = row.get(5)?;
    let created_at_ms: i64 = row.get(6)?;
    Ok((|| -> Result<TelegramMessageLinkRecord> {
        Ok(TelegramMessageLinkRecord {
            telegram_chat_id,
            telegram_message_id,
            direction,
            channel_id,
            bs_msg_id,
            bot_id: bot_id_raw.as_deref().map(BotId::from_str).transpose()?,
            created_at_ms,
        })
    })())
}

fn row_to_setup_token(
    row: &rusqlite::Row<'_>,
) -> rusqlite::Result<Result<TelegramSetupTokenRecord>> {
    let token: String = row.get(0)?;
    let kind: String = row.get(1)?;
    let target_id: Option<String> = row.get(2)?;
    let bot_id_raw: String = row.get(3)?;
    let expires_at_ms: i64 = row.get(4)?;
    let used_at_ms: Option<i64> = row.get(5)?;
    let created_at_ms: i64 = row.get(6)?;
    Ok(BotId::from_str(&bot_id_raw)
        .map_err(Into::into)
        .map(|bot_id| TelegramSetupTokenRecord {
            token,
            kind,
            target_id,
            bot_id,
            expires_at_ms,
            used_at_ms,
            created_at_ms,
        }))
}
