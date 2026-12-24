//! Retention for the append-only tables and space reclamation (review-3 F9).
//!
//! The maintenance loop ([`crate::maintenance`]) deletes old rows in small batches (each
//! batch is one short write job, so other writes interleave), then returns free pages to
//! the file system with `PRAGMA incremental_vacuum` and truncates the WAL.
//!
//! # What is kept, and why
//!
//! A limit of `0` days keeps a table forever.
//!
//! - `session_events` (default 180 days): an event older than the limit is deleted only
//!   when it is not among the newest [`RetentionPolicy::session_events_keep_tail`] events
//!   of its session. Never deleted: the `task_seed` event (resume and recovery rebuild a
//!   task from it) and the newest `harness_session` event per harness (the next turn
//!   resumes the agent CLI's own session from it), and the newest `chat_title` event (the
//!   title that the user gave the chat). So a chat that is continued after a
//!   long pause still has its recent history.
//! - `group_messages` (default 365 days): an old message is deleted unless it is the
//!   newest message of its origin node in its channel. The federation sync frontier
//!   (review-3 F2) is the newest HLC per (channel, origin); keeping that row keeps the
//!   frontier where it was, so peers do not send the pruned history again. A peer that
//!   was offline for longer than the limit does not receive the pruned messages. Origin
//!   signatures of deleted messages are deleted with them. Held messages
//!   (`group_message_holds`) are not touched: authentic ones count in the frontier.
//! - `audit_logs` (default 365 days) and `token_usage` (default 365 days): by time.
//! - `consumed_signed_approvals` (default 30 days, never less than 1 day): a signed
//!   approval is only accepted within a few minutes of its timestamp, so a row that is
//!   days old can no longer block a replay that the freshness check would not block.
//! - `workflow_runs` (default 90 days): only finished runs (`completed`, `failed`,
//!   `cancelled`); their steps go with them. Running and waiting runs are never deleted,
//!   so resume and approvals keep working.

use crate::db::StorageDb;
use crate::error::Result;
use rusqlite::{params, Connection};
use serde::Deserialize;
use tracing::{info, warn};

/// Session event role of the event that seeds a task session.
pub const TASK_SEED_EVENT_ROLE: &str = "task_seed";
/// Session event role that records the agent CLI's external session id per harness.
pub const HARNESS_SESSION_EVENT_ROLE: &str = "harness_session";
/// Session event role that records the title the user gave a chat (`{"title": "…"}`). The
/// newest one counts; an empty title means the automatic one.
pub const CHAT_TITLE_EVENT_ROLE: &str = "chat_title";

/// Rows deleted per write job.
const DELETE_BATCH: i64 = 2_000;
const DAY_MS: i64 = 24 * 60 * 60 * 1000;

/// Retention limits in days (`[retention]` in `storage.toml`). `0` keeps rows forever.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct RetentionPolicy {
    pub session_events_days: u32,
    /// Newest events of each session that are kept whatever their age.
    pub session_events_keep_tail: u32,
    pub group_messages_days: u32,
    pub audit_logs_days: u32,
    pub token_usage_days: u32,
    pub consumed_signed_approvals_days: u32,
    pub workflow_runs_days: u32,
}

impl Default for RetentionPolicy {
    fn default() -> Self {
        Self {
            session_events_days: 180,
            session_events_keep_tail: 200,
            group_messages_days: 365,
            audit_logs_days: 365,
            token_usage_days: 365,
            consumed_signed_approvals_days: 30,
            workflow_runs_days: 90,
        }
    }
}

/// Rows deleted by one [`StorageDb::apply_retention`] pass.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RetentionReport {
    pub session_events: usize,
    pub group_messages: usize,
    pub audit_logs: usize,
    pub token_usage: usize,
    pub consumed_signed_approvals: usize,
    pub workflow_runs: usize,
}

impl RetentionReport {
    /// Total rows deleted.
    pub fn total(&self) -> usize {
        self.session_events
            + self.group_messages
            + self.audit_logs
            + self.token_usage
            + self.consumed_signed_approvals
            + self.workflow_runs
    }
}

fn cutoff(now_ms: i64, days: u32) -> Option<i64> {
    (days > 0).then(|| now_ms.saturating_sub(i64::from(days).saturating_mul(DAY_MS)))
}

const SESSION_EVENTS_SQL: &str = "
    DELETE FROM session_events WHERE id IN (
        SELECT e.id FROM session_events e
        WHERE e.created_at_ms < ?1
          AND e.role != 'task_seed'
          AND e.seq <= (SELECT MAX(m.seq) FROM session_events m
                        WHERE m.session_id = e.session_id) - ?2
          AND NOT (e.role = 'harness_session' AND e.seq = (
                SELECT MAX(h.seq) FROM session_events h
                WHERE h.session_id = e.session_id AND h.role = 'harness_session'
                  AND json_extract(h.payload_json, '$.harness')
                      IS json_extract(e.payload_json, '$.harness')))
          AND NOT (e.role = 'chat_title' AND e.seq = (
                SELECT MAX(t.seq) FROM session_events t
                WHERE t.session_id = e.session_id AND t.role = 'chat_title'))
        LIMIT ?3)";

const GROUP_MESSAGES_SQL: &str = "
    DELETE FROM group_messages WHERE msg_id IN (
        SELECT g.msg_id FROM group_messages g
        WHERE g.created_at_ms < ?1
          AND g.hlc < (SELECT MAX(n.hlc) FROM group_messages n
                       WHERE n.channel_id = g.channel_id
                         AND n.origin_node_id = g.origin_node_id)
        LIMIT ?2)";

const ORPHAN_SIGS_SQL: &str = "
    DELETE FROM group_message_sigs
    WHERE msg_id NOT IN (SELECT msg_id FROM group_messages)
      AND msg_id NOT IN (SELECT msg_id FROM group_message_holds)";

const AUDIT_LOGS_SQL: &str = "
    DELETE FROM audit_logs WHERE id IN (
        SELECT id FROM audit_logs WHERE timestamp_ms < ?1 LIMIT ?2)";

const TOKEN_USAGE_SQL: &str = "
    DELETE FROM token_usage WHERE id IN (
        SELECT id FROM token_usage WHERE created_at_ms < ?1 LIMIT ?2)";

const CONSUMED_APPROVALS_SQL: &str = "
    DELETE FROM consumed_signed_approvals WHERE rowid IN (
        SELECT rowid FROM consumed_signed_approvals WHERE verified_at_ms < ?1 LIMIT ?2)";

const WORKFLOW_RUNS_SQL: &str = "
    DELETE FROM workflow_runs WHERE run_id IN (
        SELECT run_id FROM workflow_runs
        WHERE status IN ('completed', 'failed', 'cancelled') AND updated_at_ms < ?1
        LIMIT ?2)";

impl StorageDb {
    /// Deletes rows past their retention limit (see the module docs for the rules).
    pub async fn apply_retention(
        &self,
        policy: &RetentionPolicy,
        now_ms: i64,
    ) -> Result<RetentionReport> {
        let mut report = RetentionReport::default();
        if let Some(cut) = cutoff(now_ms, policy.session_events_days) {
            let keep_tail = i64::from(policy.session_events_keep_tail);
            report.session_events = self
                .delete_in_batches(move |conn| {
                    Ok(conn.execute(SESSION_EVENTS_SQL, params![cut, keep_tail, DELETE_BATCH])?)
                })
                .await?;
        }
        if let Some(cut) = cutoff(now_ms, policy.group_messages_days) {
            report.group_messages = self
                .delete_in_batches(move |conn| {
                    Ok(conn.execute(GROUP_MESSAGES_SQL, params![cut, DELETE_BATCH])?)
                })
                .await?;
            if report.group_messages > 0 {
                self.write(|conn| Ok(conn.execute(ORPHAN_SIGS_SQL, [])?))
                    .await?;
            }
        }
        if let Some(cut) = cutoff(now_ms, policy.audit_logs_days) {
            report.audit_logs = self
                .delete_in_batches(move |conn| {
                    Ok(conn.execute(AUDIT_LOGS_SQL, params![cut, DELETE_BATCH])?)
                })
                .await?;
        }
        if let Some(cut) = cutoff(now_ms, policy.token_usage_days) {
            report.token_usage = self
                .delete_in_batches(move |conn| {
                    Ok(conn.execute(TOKEN_USAGE_SQL, params![cut, DELETE_BATCH])?)
                })
                .await?;
        }
        if let Some(cut) = cutoff(now_ms, policy.consumed_signed_approvals_days.max(1)) {
            report.consumed_signed_approvals = self
                .delete_in_batches(move |conn| {
                    Ok(conn.execute(CONSUMED_APPROVALS_SQL, params![cut, DELETE_BATCH])?)
                })
                .await?;
        }
        if let Some(cut) = cutoff(now_ms, policy.workflow_runs_days) {
            report.workflow_runs = self
                .delete_in_batches(move |conn| {
                    Ok(conn.execute(WORKFLOW_RUNS_SQL, params![cut, DELETE_BATCH])?)
                })
                .await?;
        }
        if report.total() > 0 {
            info!(?report, "storage retention deleted old rows");
        }
        Ok(report)
    }

    async fn delete_in_batches<F>(&self, batch: F) -> Result<usize>
    where
        F: Fn(&mut Connection) -> Result<usize> + Send + Sync + Clone + 'static,
    {
        let mut total = 0;
        loop {
            let step = batch.clone();
            let deleted = self.write(move |conn| step(conn)).await?;
            total += deleted;
            if i64::try_from(deleted).unwrap_or(i64::MAX) < DELETE_BATCH {
                return Ok(total);
            }
        }
    }

    /// Returns free pages to the file system and truncates the WAL.
    ///
    /// A database created before incremental vacuum was on is converted once with a full
    /// `VACUUM` (the writer waits while it runs).
    pub async fn reclaim_space(&self) -> Result<()> {
        if self.path().is_none() {
            return Ok(());
        }
        self.write(|conn| {
            let mode: i64 = conn.query_row("PRAGMA auto_vacuum", [], |row| row.get(0))?;
            if mode != AUTO_VACUUM_INCREMENTAL {
                info!("turning on incremental vacuum for state.db (one full VACUUM)");
                conn.execute_batch("PRAGMA auto_vacuum = INCREMENTAL; VACUUM;")?;
            }
            conn.execute_batch("PRAGMA incremental_vacuum;")?;
            if let Err(err) = conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(())) {
                warn!(%err, "wal checkpoint failed");
            }
            Ok(())
        })
        .await
    }
}

/// `PRAGMA auto_vacuum` value of `INCREMENTAL`.
pub(crate) const AUTO_VACUUM_INCREMENTAL: i64 = 2;
