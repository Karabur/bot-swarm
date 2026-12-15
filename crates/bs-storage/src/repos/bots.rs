//! Repository for the `bots` table.

use crate::db::StorageDb;
use crate::error::Result;
use crate::repos::StoredTrustStatus;
use bs_proto::{BotId, BotManifest, ProjectId};
use rusqlite::{params, OptionalExtension, Row};
use std::str::FromStr;

/// Persisted row in the `bots` table, scoped by `(Option<ProjectId>, BotId)`.
#[derive(Debug, Clone, PartialEq)]
pub struct BotRecord {
    pub scope_project_id: Option<ProjectId>,
    pub bot_id: BotId,
    pub workspace_path: String,
    pub manifest: BotManifest,
    pub trust_status: StoredTrustStatus,
    pub paused: bool,
    pub updated_at_ms: i64,
}

/// Async CRUD repository for persistent Bots.
#[derive(Debug, Clone)]
pub struct BotsRepo {
    db: StorageDb,
}

impl BotsRepo {
    pub fn new(db: StorageDb) -> Self {
        Self { db }
    }

    /// Inserts or updates a Bot record keyed by `(scope_project_id, bot_id)`.
    pub async fn upsert_bot(&self, record: &BotRecord) -> Result<()> {
        let scope_project_id = scope_key(record.scope_project_id.as_ref());
        let bot_id = record.bot_id.as_str().to_owned();
        let workspace_path = record.workspace_path.clone();
        let manifest_json = serde_json::to_string(&record.manifest)?;
        let trust_status = record.trust_status.as_str().to_owned();
        let paused: i64 = i64::from(record.paused);
        let updated_at_ms = record.updated_at_ms;

        self.db
            .write(move |conn| {
                conn.execute(
                    "INSERT INTO bots (
                        scope_project_id, bot_id, workspace_path, manifest_json, trust_status, paused, updated_at_ms
                     ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
                     ON CONFLICT(scope_project_id, bot_id) DO UPDATE SET
                        workspace_path = excluded.workspace_path,
                        manifest_json = excluded.manifest_json,
                        trust_status = excluded.trust_status,
                        paused = excluded.paused,
                        updated_at_ms = excluded.updated_at_ms",
                    params![
                        scope_project_id,
                        bot_id,
                        workspace_path,
                        manifest_json,
                        trust_status,
                        paused,
                        updated_at_ms
                    ],
                )?;
                Ok(())
            })
            .await
    }

    /// Fetches a Bot by `(scope_project_id, bot_id)`.
    pub async fn get_bot(
        &self,
        scope_project_id: Option<&ProjectId>,
        bot_id: &BotId,
    ) -> Result<Option<BotRecord>> {
        let scope = scope_key(scope_project_id);
        let bot = bot_id.as_str().to_owned();
        self.db
            .read(move |conn| {
                let row = conn
                    .query_row(
                        "SELECT scope_project_id, bot_id, workspace_path, manifest_json, trust_status, paused, updated_at_ms
                         FROM bots
                         WHERE scope_project_id = ?1 AND bot_id = ?2",
                        params![scope, bot],
                        RawBotRow::from_row,
                    )
                    .optional()?;
                match row {
                    Some(raw) => Ok(Some(raw.into_record()?)),
                    None => Ok(None),
                }
            })
            .await
    }

    /// The Bot `bot_id` of a session in `project_id`: the Project's own Bot, else the global
    /// Bot. A session without a Project takes the global Bot, else the one Project Bot with this
    /// id (any Bot can work without a Project). `None` when there is no such Bot, or when
    /// several Projects have a Bot with this id and no global Bot has it.
    ///
    /// It does not check that a global Bot may work in `project_id`; the caller does.
    pub async fn find_bot(
        &self,
        project_id: Option<&ProjectId>,
        bot_id: &BotId,
    ) -> Result<Option<BotRecord>> {
        if let Some(bot) = self.get_bot(project_id, bot_id).await? {
            return Ok(Some(bot));
        }
        if project_id.is_some() {
            return self.get_bot(None, bot_id).await;
        }
        let bot = bot_id.as_str().to_owned();
        self.db
            .read(move |conn| {
                let mut stmt = conn.prepare(
                    "SELECT scope_project_id, bot_id, workspace_path, manifest_json, trust_status, paused, updated_at_ms
                     FROM bots
                     WHERE bot_id = ?1
                     LIMIT 2",
                )?;
                let rows = stmt
                    .query_map(params![bot], RawBotRow::from_row)?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                match <[RawBotRow; 1]>::try_from(rows) {
                    Ok([only]) => Ok(Some(only.into_record()?)),
                    Err(_) => Ok(None),
                }
            })
            .await
    }

    /// Lists all Bots across global and project scopes.
    pub async fn list_all_bots(&self) -> Result<Vec<BotRecord>> {
        self.db
            .read(|conn| {
                let mut stmt = conn.prepare(
                    "SELECT scope_project_id, bot_id, workspace_path, manifest_json, trust_status, paused, updated_at_ms
                     FROM bots
                     ORDER BY scope_project_id ASC, bot_id ASC",
                )?;
                let rows = stmt.query_map([], RawBotRow::from_row)?;
                let mut out = Vec::new();
                for row in rows {
                    out.push(row?.into_record()?);
                }
                Ok(out)
            })
            .await
    }

    /// Lists Bots within a specific scope (`None` = global bots, `Some(project_id)` = project bots).
    pub async fn list_bots_in_scope(
        &self,
        scope_project_id: Option<&ProjectId>,
    ) -> Result<Vec<BotRecord>> {
        let scope = scope_key(scope_project_id);
        self.db
            .read(move |conn| {
                let mut stmt = conn.prepare(
                    "SELECT scope_project_id, bot_id, workspace_path, manifest_json, trust_status, paused, updated_at_ms
                     FROM bots
                     WHERE scope_project_id = ?1
                     ORDER BY bot_id ASC",
                )?;
                let rows = stmt.query_map(params![scope], RawBotRow::from_row)?;
                let mut out = Vec::new();
                for row in rows {
                    out.push(row?.into_record()?);
                }
                Ok(out)
            })
            .await
    }

    /// Updates the `paused` flag of a Bot.
    pub async fn set_paused(
        &self,
        scope_project_id: Option<&ProjectId>,
        bot_id: &BotId,
        paused: bool,
        updated_at_ms: i64,
    ) -> Result<bool> {
        let scope = scope_key(scope_project_id);
        let bot = bot_id.as_str().to_owned();
        let paused_int = i64::from(paused);
        self.db
            .write(move |conn| {
                let changed = conn.execute(
                    "UPDATE bots SET paused = ?3, updated_at_ms = ?4
                     WHERE scope_project_id = ?1 AND bot_id = ?2",
                    params![scope, bot, paused_int, updated_at_ms],
                )?;
                Ok(changed > 0)
            })
            .await
    }

    /// Updates the `trust_status` of a Bot.
    pub async fn update_trust_status(
        &self,
        scope_project_id: Option<&ProjectId>,
        bot_id: &BotId,
        trust_status: StoredTrustStatus,
        updated_at_ms: i64,
    ) -> Result<bool> {
        let scope = scope_key(scope_project_id);
        let bot = bot_id.as_str().to_owned();
        let status = trust_status.as_str().to_owned();
        self.db
            .write(move |conn| {
                let changed = conn.execute(
                    "UPDATE bots SET trust_status = ?3, updated_at_ms = ?4
                     WHERE scope_project_id = ?1 AND bot_id = ?2",
                    params![scope, bot, status, updated_at_ms],
                )?;
                Ok(changed > 0)
            })
            .await
    }

    /// Deletes a Bot record, returning `true` if a row was removed.
    pub async fn delete_bot(
        &self,
        scope_project_id: Option<&ProjectId>,
        bot_id: &BotId,
    ) -> Result<bool> {
        let scope = scope_key(scope_project_id);
        let bot = bot_id.as_str().to_owned();
        self.db
            .write(move |conn| {
                let changed = conn.execute(
                    "DELETE FROM bots WHERE scope_project_id = ?1 AND bot_id = ?2",
                    params![scope, bot],
                )?;
                Ok(changed > 0)
            })
            .await
    }
}

fn scope_key(scope_project_id: Option<&ProjectId>) -> String {
    match scope_project_id {
        Some(id) => id.as_str().to_owned(),
        None => String::new(),
    }
}

struct RawBotRow {
    scope_project_id: String,
    bot_id: String,
    workspace_path: String,
    manifest_json: String,
    trust_status: String,
    paused: i64,
    updated_at_ms: i64,
}

impl RawBotRow {
    fn from_row(row: &Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            scope_project_id: row.get(0)?,
            bot_id: row.get(1)?,
            workspace_path: row.get(2)?,
            manifest_json: row.get(3)?,
            trust_status: row.get(4)?,
            paused: row.get(5)?,
            updated_at_ms: row.get(6)?,
        })
    }

    fn into_record(self) -> Result<BotRecord> {
        let scope_project_id = if self.scope_project_id.is_empty() {
            None
        } else {
            Some(ProjectId::from_str(&self.scope_project_id)?)
        };

        Ok(BotRecord {
            scope_project_id,
            bot_id: BotId::from_str(&self.bot_id)?,
            workspace_path: self.workspace_path,
            manifest: serde_json::from_str(&self.manifest_json)?,
            trust_status: StoredTrustStatus::from_str(&self.trust_status)?,
            paused: self.paused != 0,
            updated_at_ms: self.updated_at_ms,
        })
    }
}
