//! Repository for `timer_cursors`, `workflow_runs`, and `workflow_steps` tables.

use crate::db::StorageDb;
use crate::error::Result;
use bs_proto::{SessionId, WorkflowRunId};
use rusqlite::{params, OptionalExtension, Row};
use std::str::FromStr;

/// Persisted schedule cursor in `timer_cursors`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TimerCursorRecord {
    pub trigger_key: String,
    pub last_fired_ms: i64,
    pub next_fire_ms: i64,
}

/// Persisted row in `workflow_runs`.
#[derive(Debug, Clone, PartialEq)]
pub struct WorkflowRunRecord {
    pub run_id: WorkflowRunId,
    pub session_id: SessionId,
    pub workflow_id: String,
    pub status: String,
    pub current_step_id: Option<String>,
    pub state: serde_json::Value,
    pub updated_at_ms: i64,
}

/// Persisted row in `workflow_steps`.
#[derive(Debug, Clone, PartialEq)]
pub struct WorkflowStepRecord {
    pub run_id: WorkflowRunId,
    pub step_id: String,
    pub iteration: i64,
    pub status: String,
    pub output: Option<serde_json::Value>,
    pub started_at_ms: Option<i64>,
    pub finished_at_ms: Option<i64>,
}

/// Async CRUD repository for timer cursors and durable workflow state.
#[derive(Debug, Clone)]
pub struct WorkflowsRepo {
    db: StorageDb,
}

impl WorkflowsRepo {
    pub fn new(db: StorageDb) -> Self {
        Self { db }
    }

    /// Inserts or updates a timer cursor by `trigger_key`.
    pub async fn upsert_timer_cursor(&self, cursor: &TimerCursorRecord) -> Result<()> {
        let trigger_key = cursor.trigger_key.clone();
        let last_fired_ms = cursor.last_fired_ms;
        let next_fire_ms = cursor.next_fire_ms;

        self.db
            .write(move |conn| {
                conn.execute(
                    "INSERT INTO timer_cursors (trigger_key, last_fired_ms, next_fire_ms)
                     VALUES (?1, ?2, ?3)
                     ON CONFLICT(trigger_key) DO UPDATE SET
                        last_fired_ms = excluded.last_fired_ms,
                        next_fire_ms = excluded.next_fire_ms",
                    params![trigger_key, last_fired_ms, next_fire_ms],
                )?;
                Ok(())
            })
            .await
    }

    /// Fetches a timer cursor by `trigger_key`.
    pub async fn get_timer_cursor(&self, trigger_key: &str) -> Result<Option<TimerCursorRecord>> {
        let key = trigger_key.to_owned();
        self.db
            .read(move |conn| {
                let row = conn
                    .query_row(
                        "SELECT trigger_key, last_fired_ms, next_fire_ms
                         FROM timer_cursors
                         WHERE trigger_key = ?1",
                        params![key],
                        |r| {
                            Ok(TimerCursorRecord {
                                trigger_key: r.get(0)?,
                                last_fired_ms: r.get(1)?,
                                next_fire_ms: r.get(2)?,
                            })
                        },
                    )
                    .optional()?;
                Ok(row)
            })
            .await
    }

    /// Lists all timer cursors ordered by `next_fire_ms ASC`.
    pub async fn list_timer_cursors(&self) -> Result<Vec<TimerCursorRecord>> {
        self.db
            .read(|conn| {
                let mut stmt = conn.prepare(
                    "SELECT trigger_key, last_fired_ms, next_fire_ms
                     FROM timer_cursors
                     ORDER BY next_fire_ms ASC, trigger_key ASC",
                )?;
                let rows = stmt.query_map([], |r| {
                    Ok(TimerCursorRecord {
                        trigger_key: r.get(0)?,
                        last_fired_ms: r.get(1)?,
                        next_fire_ms: r.get(2)?,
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

    /// Inserts or updates a workflow run record.
    pub async fn upsert_workflow_run(&self, run: &WorkflowRunRecord) -> Result<()> {
        let run_id = run.run_id.as_str().to_owned();
        let session_id = run.session_id.as_str().to_owned();
        let workflow_id = run.workflow_id.clone();
        let status = run.status.clone();
        let current_step_id = run.current_step_id.clone();
        let state_json = serde_json::to_string(&run.state)?;
        let updated_at_ms = run.updated_at_ms;

        self.db
            .write(move |conn| {
                conn.execute(
                    "INSERT INTO workflow_runs (
                        run_id, session_id, workflow_id, status, current_step_id, state_json, updated_at_ms
                     ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
                     ON CONFLICT(run_id) DO UPDATE SET
                        session_id = excluded.session_id,
                        workflow_id = excluded.workflow_id,
                        status = excluded.status,
                        current_step_id = excluded.current_step_id,
                        state_json = excluded.state_json,
                        updated_at_ms = excluded.updated_at_ms",
                    params![
                        run_id,
                        session_id,
                        workflow_id,
                        status,
                        current_step_id,
                        state_json,
                        updated_at_ms
                    ],
                )?;
                Ok(())
            })
            .await
    }

    /// Fetches a workflow run by `WorkflowRunId`.
    pub async fn get_workflow_run(
        &self,
        run_id: &WorkflowRunId,
    ) -> Result<Option<WorkflowRunRecord>> {
        let id = run_id.as_str().to_owned();
        self.db
            .read(move |conn| {
                let row = conn
                    .query_row(
                        "SELECT run_id, session_id, workflow_id, status, current_step_id, state_json, updated_at_ms
                         FROM workflow_runs
                         WHERE run_id = ?1",
                        params![id],
                        RawWorkflowRunRow::from_row,
                    )
                    .optional()?;
                match row {
                    Some(raw) => Ok(Some(raw.into_record()?)),
                    None => Ok(None),
                }
            })
            .await
    }

    /// Lists workflow runs bound to a `SessionId`.
    pub async fn list_workflow_runs_for_session(
        &self,
        session_id: &SessionId,
    ) -> Result<Vec<WorkflowRunRecord>> {
        let id = session_id.as_str().to_owned();
        self.db
            .read(move |conn| {
                let mut stmt = conn.prepare(
                    "SELECT run_id, session_id, workflow_id, status, current_step_id, state_json, updated_at_ms
                     FROM workflow_runs
                     WHERE session_id = ?1
                     ORDER BY updated_at_ms DESC",
                )?;
                let rows = stmt.query_map(params![id], RawWorkflowRunRow::from_row)?;
                let mut out = Vec::new();
                for row in rows {
                    out.push(row?.into_record()?);
                }
                Ok(out)
            })
            .await
    }

    /// Lists workflow runs with `status` (for example `waiting_input`), newest change first.
    pub async fn list_workflow_runs_by_status(
        &self,
        status: &str,
    ) -> Result<Vec<WorkflowRunRecord>> {
        let status = status.to_owned();
        self.db
            .read(move |conn| {
                let mut stmt = conn.prepare(
                    "SELECT run_id, session_id, workflow_id, status, current_step_id, state_json, updated_at_ms
                     FROM workflow_runs
                     WHERE status = ?1
                     ORDER BY updated_at_ms DESC",
                )?;
                let rows = stmt.query_map(params![status], RawWorkflowRunRow::from_row)?;
                let mut out = Vec::new();
                for row in rows {
                    out.push(row?.into_record()?);
                }
                Ok(out)
            })
            .await
    }

    /// Inserts or updates a workflow step record keyed by `(run_id, step_id, iteration)`.
    pub async fn upsert_workflow_step(&self, step: &WorkflowStepRecord) -> Result<()> {
        let run_id = step.run_id.as_str().to_owned();
        let step_id = step.step_id.clone();
        let iteration = step.iteration;
        let status = step.status.clone();
        let output_json = step
            .output
            .as_ref()
            .map(serde_json::to_string)
            .transpose()?;
        let started_at_ms = step.started_at_ms;
        let finished_at_ms = step.finished_at_ms;

        self.db
            .write(move |conn| {
                conn.execute(
                    "INSERT INTO workflow_steps (
                        run_id, step_id, iteration, status, output_json, started_at_ms, finished_at_ms
                     ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
                     ON CONFLICT(run_id, step_id, iteration) DO UPDATE SET
                        status = excluded.status,
                        output_json = excluded.output_json,
                        started_at_ms = excluded.started_at_ms,
                        finished_at_ms = excluded.finished_at_ms",
                    params![
                        run_id,
                        step_id,
                        iteration,
                        status,
                        output_json,
                        started_at_ms,
                        finished_at_ms
                    ],
                )?;
                Ok(())
            })
            .await
    }

    /// Lists all step executions for a workflow run.
    pub async fn list_workflow_steps(
        &self,
        run_id: &WorkflowRunId,
    ) -> Result<Vec<WorkflowStepRecord>> {
        let id = run_id.as_str().to_owned();
        self.db
            .read(move |conn| {
                let mut stmt = conn.prepare(
                    "SELECT run_id, step_id, iteration, status, output_json, started_at_ms, finished_at_ms
                     FROM workflow_steps
                     WHERE run_id = ?1
                     ORDER BY iteration ASC, step_id ASC",
                )?;
                let rows = stmt.query_map(params![id], RawWorkflowStepRow::from_row)?;
                let mut out = Vec::new();
                for row in rows {
                    out.push(row?.into_record()?);
                }
                Ok(out)
            })
            .await
    }
}

struct RawWorkflowRunRow {
    run_id: String,
    session_id: String,
    workflow_id: String,
    status: String,
    current_step_id: Option<String>,
    state_json: String,
    updated_at_ms: i64,
}

impl RawWorkflowRunRow {
    fn from_row(row: &Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            run_id: row.get(0)?,
            session_id: row.get(1)?,
            workflow_id: row.get(2)?,
            status: row.get(3)?,
            current_step_id: row.get(4)?,
            state_json: row.get(5)?,
            updated_at_ms: row.get(6)?,
        })
    }

    fn into_record(self) -> Result<WorkflowRunRecord> {
        Ok(WorkflowRunRecord {
            run_id: WorkflowRunId::from_str(&self.run_id)?,
            session_id: SessionId::from_str(&self.session_id)?,
            workflow_id: self.workflow_id,
            status: self.status,
            current_step_id: self.current_step_id,
            state: serde_json::from_str(&self.state_json)?,
            updated_at_ms: self.updated_at_ms,
        })
    }
}

struct RawWorkflowStepRow {
    run_id: String,
    step_id: String,
    iteration: i64,
    status: String,
    output_json: Option<String>,
    started_at_ms: Option<i64>,
    finished_at_ms: Option<i64>,
}

impl RawWorkflowStepRow {
    fn from_row(row: &Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            run_id: row.get(0)?,
            step_id: row.get(1)?,
            iteration: row.get(2)?,
            status: row.get(3)?,
            output_json: row.get(4)?,
            started_at_ms: row.get(5)?,
            finished_at_ms: row.get(6)?,
        })
    }

    fn into_record(self) -> Result<WorkflowStepRecord> {
        Ok(WorkflowStepRecord {
            run_id: WorkflowRunId::from_str(&self.run_id)?,
            step_id: self.step_id,
            iteration: self.iteration,
            status: self.status,
            output: self
                .output_json
                .as_deref()
                .map(serde_json::from_str)
                .transpose()?,
            started_at_ms: self.started_at_ms,
            finished_at_ms: self.finished_at_ms,
        })
    }
}
