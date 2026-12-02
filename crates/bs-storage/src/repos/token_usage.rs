//! Token usage per agent turn (`T3.6`).
//!
//! The executor writes one row per turn, harness and model. Reads give the rows of a session
//! or totals grouped by harness and model.

use crate::db::StorageDb;
use crate::error::Result;
use bs_proto::{BotId, ProjectId, SessionId, TokenUsage};
use rusqlite::{params, Row};
use std::collections::HashMap;

/// Input for [`TokenUsageRepo::record`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewTokenUsage {
    pub session_id: SessionId,
    /// Executor turn that used the tokens.
    pub turn_id: String,
    pub bot_id: Option<BotId>,
    pub project_id: Option<ProjectId>,
    /// Harness descriptor (`api:anthropic/<model>`, `cli:claude`, ...).
    pub harness: String,
    /// Model name, when the harness reports it.
    pub model: Option<String>,
    pub usage: TokenUsage,
    pub created_at_ms: i64,
}

/// Persisted row in the `token_usage` table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TokenUsageRecord {
    pub id: i64,
    pub session_id: SessionId,
    pub turn_id: String,
    pub bot_id: Option<BotId>,
    pub project_id: Option<ProjectId>,
    pub harness: String,
    pub model: Option<String>,
    pub usage: TokenUsage,
    pub created_at_ms: i64,
}

/// Filter for [`TokenUsageRepo::totals`]. Fields that are `None` do not filter.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TokenUsageQuery {
    pub session_id: Option<SessionId>,
    pub bot_id: Option<BotId>,
    pub project_id: Option<ProjectId>,
    /// Only rows created at or after this time.
    pub since_ms: Option<i64>,
}

/// Summed usage for one harness and model.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TokenUsageTotal {
    pub harness: String,
    pub model: Option<String>,
    /// Number of distinct turns that reported usage.
    pub turns: u64,
    pub usage: TokenUsage,
}

/// Async repository for the `token_usage` table.
#[derive(Debug, Clone)]
pub struct TokenUsageRepo {
    db: StorageDb,
}

fn to_db(n: u64) -> i64 {
    i64::try_from(n).unwrap_or(i64::MAX)
}

fn from_db(n: i64) -> u64 {
    u64::try_from(n).unwrap_or(0)
}

fn usage_from_row(row: &Row<'_>, first: usize) -> rusqlite::Result<TokenUsage> {
    Ok(TokenUsage {
        input_tokens: from_db(row.get(first)?),
        output_tokens: from_db(row.get(first + 1)?),
        cache_read_tokens: from_db(row.get(first + 2)?),
        cache_write_tokens: from_db(row.get(first + 3)?),
        reasoning_tokens: from_db(row.get(first + 4)?),
    })
}

fn record_from_row(row: &Row<'_>) -> rusqlite::Result<TokenUsageRecord> {
    Ok(TokenUsageRecord {
        id: row.get(0)?,
        session_id: SessionId::new(row.get::<_, String>(1)?),
        turn_id: row.get(2)?,
        bot_id: row.get::<_, Option<String>>(3)?.map(BotId::new),
        project_id: row.get::<_, Option<String>>(4)?.map(ProjectId::new),
        harness: row.get(5)?,
        model: row.get(6)?,
        usage: usage_from_row(row, 7)?,
        created_at_ms: row.get(12)?,
    })
}

impl TokenUsageRepo {
    pub fn new(db: StorageDb) -> Self {
        Self { db }
    }

    /// Stores the usage of one turn and returns the new row ID.
    pub async fn record(&self, entry: &NewTokenUsage) -> Result<i64> {
        self.db.ensure_migrated().await?;
        let entry = entry.clone();
        self.db
            .write(move |conn| {
                conn.execute(
                    "INSERT INTO token_usage (
                        session_id, turn_id, bot_id, project_id, harness, model,
                        input_tokens, output_tokens, cache_read_tokens, cache_write_tokens,
                        reasoning_tokens, created_at_ms
                    ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
                    params![
                        entry.session_id.as_str(),
                        entry.turn_id,
                        entry.bot_id.as_ref().map(|id| id.as_str().to_owned()),
                        entry.project_id.as_ref().map(|id| id.as_str().to_owned()),
                        entry.harness,
                        entry.model,
                        to_db(entry.usage.input_tokens),
                        to_db(entry.usage.output_tokens),
                        to_db(entry.usage.cache_read_tokens),
                        to_db(entry.usage.cache_write_tokens),
                        to_db(entry.usage.reasoning_tokens),
                        entry.created_at_ms,
                    ],
                )?;
                Ok(conn.last_insert_rowid())
            })
            .await
    }

    /// Lists the usage rows of a session, oldest first.
    pub async fn list_for_session(&self, session_id: &SessionId) -> Result<Vec<TokenUsageRecord>> {
        self.db.ensure_migrated().await?;
        let session_id = session_id.as_str().to_owned();
        self.db
            .read(move |conn| {
                let mut stmt = conn.prepare(
                    "SELECT id, session_id, turn_id, bot_id, project_id, harness, model,
                            input_tokens, output_tokens, cache_read_tokens, cache_write_tokens,
                            reasoning_tokens, created_at_ms
                     FROM token_usage WHERE session_id = ?1 ORDER BY created_at_ms, id",
                )?;
                let rows = stmt.query_map(params![session_id], record_from_row)?;
                Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
            })
            .await
    }

    /// Sums usage per harness and model for the rows that match `query`.
    pub async fn totals(&self, query: &TokenUsageQuery) -> Result<Vec<TokenUsageTotal>> {
        self.db.ensure_migrated().await?;
        let query = query.clone();
        self.db
            .read(move |conn| {
                let mut stmt = conn.prepare(
                    "SELECT harness, model, COUNT(DISTINCT turn_id),
                            SUM(input_tokens), SUM(output_tokens), SUM(cache_read_tokens),
                            SUM(cache_write_tokens), SUM(reasoning_tokens)
                     FROM token_usage
                     WHERE (?1 IS NULL OR session_id = ?1)
                       AND (?2 IS NULL OR bot_id = ?2)
                       AND (?3 IS NULL OR project_id = ?3)
                       AND (?4 IS NULL OR created_at_ms >= ?4)
                     GROUP BY harness, model
                     ORDER BY harness, model",
                )?;
                let rows = stmt.query_map(
                    params![
                        query.session_id.as_ref().map(|id| id.as_str().to_owned()),
                        query.bot_id.as_ref().map(|id| id.as_str().to_owned()),
                        query.project_id.as_ref().map(|id| id.as_str().to_owned()),
                        query.since_ms,
                    ],
                    |row| {
                        Ok(TokenUsageTotal {
                            harness: row.get(0)?,
                            model: row.get(1)?,
                            turns: from_db(row.get(2)?),
                            usage: usage_from_row(row, 3)?,
                        })
                    },
                )?;
                Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
            })
            .await
    }

    /// Total usage of every session that has usage rows (used to hydrate the World Graph).
    pub async fn session_totals(&self) -> Result<HashMap<SessionId, TokenUsage>> {
        self.db.ensure_migrated().await?;
        self.db
            .read(|conn| {
                let mut stmt = conn.prepare(
                    "SELECT session_id, SUM(input_tokens), SUM(output_tokens),
                            SUM(cache_read_tokens), SUM(cache_write_tokens), SUM(reasoning_tokens)
                     FROM token_usage GROUP BY session_id",
                )?;
                let rows = stmt.query_map([], |row| {
                    Ok((
                        SessionId::new(row.get::<_, String>(0)?),
                        usage_from_row(row, 1)?,
                    ))
                })?;
                Ok(rows.collect::<rusqlite::Result<HashMap<_, _>>>()?)
            })
            .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::Result;

    fn usage(input: u64, output: u64) -> TokenUsage {
        TokenUsage {
            input_tokens: input,
            output_tokens: output,
            cache_read_tokens: 1,
            ..TokenUsage::default()
        }
    }

    #[tokio::test]
    async fn records_lists_and_sums_usage() -> Result<()> {
        let db = StorageDb::open_in_memory().await?;
        let repo = db.token_usage();
        let sess_a = SessionId::new("sess_a");
        let sess_b = SessionId::new("sess_b");
        let entry = |session: &SessionId, turn: &str, model: Option<&str>, u: TokenUsage, at| {
            NewTokenUsage {
                session_id: session.clone(),
                turn_id: turn.to_owned(),
                bot_id: Some(BotId::new("bot_main")),
                project_id: Some(ProjectId::new("proj_x")),
                harness: "api:anthropic/claude-x".to_owned(),
                model: model.map(ToOwned::to_owned),
                usage: u,
                created_at_ms: at,
            }
        };
        repo.record(&entry(
            &sess_a,
            "turn_1",
            Some("claude-x"),
            usage(10, 5),
            100,
        ))
        .await?;
        repo.record(&entry(
            &sess_a,
            "turn_1",
            Some("claude-x"),
            usage(20, 7),
            110,
        ))
        .await?;
        repo.record(&entry(
            &sess_a,
            "turn_2",
            Some("claude-x"),
            usage(1, 1),
            200,
        ))
        .await?;
        repo.record(&entry(&sess_b, "turn_9", None, usage(u64::MAX, 2), 300))
            .await?;

        let rows = repo.list_for_session(&sess_a).await?;
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[0].usage, usage(10, 5));
        assert_eq!(rows[0].bot_id, Some(BotId::new("bot_main")));

        let totals = repo
            .totals(&TokenUsageQuery {
                session_id: Some(sess_a.clone()),
                ..TokenUsageQuery::default()
            })
            .await?;
        assert_eq!(totals.len(), 1);
        assert_eq!(totals[0].turns, 2);
        assert_eq!(totals[0].usage.input_tokens, 31);
        assert_eq!(totals[0].usage.output_tokens, 13);
        assert_eq!(totals[0].usage.cache_read_tokens, 3);

        let recent = repo
            .totals(&TokenUsageQuery {
                bot_id: Some(BotId::new("bot_main")),
                since_ms: Some(150),
                ..TokenUsageQuery::default()
            })
            .await?;
        assert_eq!(recent.len(), 2, "grouped by model (None and claude-x)");

        let by_session = repo.session_totals().await?;
        assert_eq!(by_session.get(&sess_a).map(|u| u.input_tokens), Some(31));
        assert_eq!(
            by_session.get(&sess_b).map(|u| u.input_tokens),
            Some(i64::MAX as u64)
        );
        Ok(())
    }
}
