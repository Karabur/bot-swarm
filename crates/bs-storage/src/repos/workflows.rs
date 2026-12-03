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

/// Result of [`WorkflowsRepo::try_acquire_workflow_run_lease`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorkflowLeaseAcquire {
    /// The caller now holds the lease.
    Acquired,
    /// Another executor holds a lease that has not expired.
    Held { owner: String, expires_at_ms: i64 },
    /// The run does not exist.
    Missing,
}

/// Result of a checkpoint write fenced by the run lease.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FencedWrite {
    /// The step row (if any) and the run row were written.
    Written,
    /// The caller no longer holds the run lease; nothing was written.
    LeaseLost,
    /// The step row is already `completed`; nothing was written.
    StepAlreadyCompleted,
}

/// The run-row fields a checkpoint updates.
#[derive(Debug, Clone, PartialEq)]
pub struct WorkflowRunUpdate {
    pub status: String,
    pub current_step_id: Option<String>,
    pub state: serde_json::Value,
    pub updated_at_ms: i64,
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

    /// Inserts a timer cursor only if none exists for its `trigger_key`. Returns `true` if
    /// this call created it. Use it to seed a cursor without overwriting one that another
    /// process (or an earlier tick) already advanced.
    pub async fn insert_timer_cursor_if_absent(&self, cursor: &TimerCursorRecord) -> Result<bool> {
        let trigger_key = cursor.trigger_key.clone();
        let last_fired_ms = cursor.last_fired_ms;
        let next_fire_ms = cursor.next_fire_ms;
        self.db
            .write(move |conn| {
                let changed = conn.execute(
                    "INSERT INTO timer_cursors (trigger_key, last_fired_ms, next_fire_ms)
                     VALUES (?1, ?2, ?3)
                     ON CONFLICT(trigger_key) DO NOTHING",
                    params![trigger_key, last_fired_ms, next_fire_ms],
                )?;
                Ok(changed > 0)
            })
            .await
    }

    /// Compare-and-set: moves the cursor to `next` only if its `next_fire_ms` still equals
    /// `expected_next_fire_ms`. Returns `true` if this call advanced it. A tick that loses
    /// the race must not fire, so one due slot fires at most once.
    pub async fn advance_timer_cursor(
        &self,
        expected_next_fire_ms: i64,
        next: &TimerCursorRecord,
    ) -> Result<bool> {
        let trigger_key = next.trigger_key.clone();
        let last_fired_ms = next.last_fired_ms;
        let next_fire_ms = next.next_fire_ms;
        self.db
            .write(move |conn| {
                let changed = conn.execute(
                    "UPDATE timer_cursors SET last_fired_ms = ?2, next_fire_ms = ?3
                     WHERE trigger_key = ?1 AND next_fire_ms = ?4",
                    params![
                        trigger_key,
                        last_fired_ms,
                        next_fire_ms,
                        expected_next_fire_ms
                    ],
                )?;
                Ok(changed > 0)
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

    /// Inserts a new workflow run. Fails when `run_id` already exists.
    pub async fn insert_workflow_run(&self, run: &WorkflowRunRecord) -> Result<()> {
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
                     ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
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

    /// Takes the run lease for `owner` until `now_ms + ttl_ms` when it is free, expired, or
    /// already held by `owner`.
    pub async fn try_acquire_workflow_run_lease(
        &self,
        run_id: &WorkflowRunId,
        owner: &str,
        now_ms: i64,
        ttl_ms: i64,
    ) -> Result<WorkflowLeaseAcquire> {
        let run_id = run_id.as_str().to_owned();
        let owner = owner.to_owned();
        self.db
            .write(move |conn| {
                let tx = conn.transaction()?;
                let current: Option<(Option<String>, Option<i64>)> = tx
                    .query_row(
                        "SELECT lease_owner, lease_expires_at_ms FROM workflow_runs WHERE run_id = ?1",
                        params![run_id],
                        |r| Ok((r.get(0)?, r.get(1)?)),
                    )
                    .optional()?;
                let Some((holder, expires)) = current else {
                    return Ok(WorkflowLeaseAcquire::Missing);
                };
                if let (Some(holder), Some(expires)) = (holder, expires) {
                    if holder != owner && expires >= now_ms {
                        return Ok(WorkflowLeaseAcquire::Held {
                            owner: holder,
                            expires_at_ms: expires,
                        });
                    }
                }
                tx.execute(
                    "UPDATE workflow_runs SET lease_owner = ?2, lease_expires_at_ms = ?3
                     WHERE run_id = ?1",
                    params![run_id, owner, now_ms.saturating_add(ttl_ms)],
                )?;
                tx.commit()?;
                Ok(WorkflowLeaseAcquire::Acquired)
            })
            .await
    }

    /// Extends the lease of `owner`. Returns `false` when `owner` no longer holds it.
    pub async fn renew_workflow_run_lease(
        &self,
        run_id: &WorkflowRunId,
        owner: &str,
        now_ms: i64,
        ttl_ms: i64,
    ) -> Result<bool> {
        let run_id = run_id.as_str().to_owned();
        let owner = owner.to_owned();
        self.db
            .write(move |conn| {
                let n = conn.execute(
                    "UPDATE workflow_runs SET lease_expires_at_ms = ?3
                     WHERE run_id = ?1 AND lease_owner = ?2",
                    params![run_id, owner, now_ms.saturating_add(ttl_ms)],
                )?;
                Ok(n == 1)
            })
            .await
    }

    /// Gives up the lease of `owner` (no effect when another executor holds it).
    pub async fn release_workflow_run_lease(
        &self,
        run_id: &WorkflowRunId,
        owner: &str,
    ) -> Result<()> {
        let run_id = run_id.as_str().to_owned();
        let owner = owner.to_owned();
        self.db
            .write(move |conn| {
                conn.execute(
                    "UPDATE workflow_runs SET lease_owner = NULL, lease_expires_at_ms = NULL
                     WHERE run_id = ?1 AND lease_owner = ?2",
                    params![run_id, owner],
                )?;
                Ok(())
            })
            .await
    }

    /// Writes a checkpoint as the lease holder `owner`, in one transaction: the optional step
    /// row, then the run row. Nothing is written when `owner` lost the lease, or when the step
    /// row is already `completed` (a completed step is never overwritten).
    pub async fn write_workflow_checkpoint(
        &self,
        run_id: &WorkflowRunId,
        owner: &str,
        step: Option<&WorkflowStepRecord>,
        run: &WorkflowRunUpdate,
    ) -> Result<FencedWrite> {
        let run_id = run_id.as_str().to_owned();
        let owner = owner.to_owned();
        let step = match step {
            Some(step) => Some((
                step.step_id.clone(),
                step.iteration,
                step.status.clone(),
                step.output
                    .as_ref()
                    .map(serde_json::to_string)
                    .transpose()?,
                step.started_at_ms,
                step.finished_at_ms,
            )),
            None => None,
        };
        let status = run.status.clone();
        let current_step_id = run.current_step_id.clone();
        let state_json = serde_json::to_string(&run.state)?;
        let updated_at_ms = run.updated_at_ms;
        self.db
            .write(move |conn| {
                let tx = conn.transaction()?;
                let holder: Option<Option<String>> = tx
                    .query_row(
                        "SELECT lease_owner FROM workflow_runs WHERE run_id = ?1",
                        params![run_id],
                        |r| r.get(0),
                    )
                    .optional()?;
                if holder.flatten().as_deref() != Some(owner.as_str()) {
                    return Ok(FencedWrite::LeaseLost);
                }
                if let Some((step_id, iteration, step_status, output_json, started, finished)) =
                    step
                {
                    let existing: Option<String> = tx
                        .query_row(
                            "SELECT status FROM workflow_steps
                             WHERE run_id = ?1 AND step_id = ?2 AND iteration = ?3",
                            params![run_id, step_id, iteration],
                            |r| r.get(0),
                        )
                        .optional()?;
                    if existing.as_deref() == Some("completed") {
                        return Ok(FencedWrite::StepAlreadyCompleted);
                    }
                    tx.execute(
                        STEP_UPSERT_SQL,
                        params![
                            run_id,
                            step_id,
                            iteration,
                            step_status,
                            output_json,
                            started,
                            finished
                        ],
                    )?;
                }
                tx.execute(
                    "UPDATE workflow_runs SET status = ?2, current_step_id = ?3, state_json = ?4,
                        updated_at_ms = ?5
                     WHERE run_id = ?1",
                    params![run_id, status, current_step_id, state_json, updated_at_ms],
                )?;
                tx.commit()?;
                Ok(FencedWrite::Written)
            })
            .await
    }

    /// Updates the run row only when it is in `expected_status` at `expected_step_id` and no
    /// executor holds a live lease (compare-and-set). Returns whether it was written.
    pub async fn update_workflow_run_if(
        &self,
        run_id: &WorkflowRunId,
        expected_status: &str,
        expected_step_id: Option<&str>,
        now_ms: i64,
        run: &WorkflowRunUpdate,
    ) -> Result<bool> {
        let run_id = run_id.as_str().to_owned();
        let expected_status = expected_status.to_owned();
        let expected_step_id = expected_step_id.map(ToOwned::to_owned);
        let status = run.status.clone();
        let current_step_id = run.current_step_id.clone();
        let state_json = serde_json::to_string(&run.state)?;
        let updated_at_ms = run.updated_at_ms;
        self.db
            .write(move |conn| {
                let n = conn.execute(
                    "UPDATE workflow_runs SET status = ?4, current_step_id = ?5, state_json = ?6,
                        updated_at_ms = ?7
                     WHERE run_id = ?1 AND status = ?2 AND current_step_id IS ?3
                       AND (lease_owner IS NULL OR lease_expires_at_ms < ?8)",
                    params![
                        run_id,
                        expected_status,
                        expected_step_id,
                        status,
                        current_step_id,
                        state_json,
                        updated_at_ms,
                        now_ms
                    ],
                )?;
                Ok(n == 1)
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
    /// A row that is already `completed` is never overwritten.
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
                    STEP_UPSERT_SQL,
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

/// Step upsert that never overwrites a `completed` row and keeps the first start time.
const STEP_UPSERT_SQL: &str = "INSERT INTO workflow_steps (
        run_id, step_id, iteration, status, output_json, started_at_ms, finished_at_ms
     ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
     ON CONFLICT(run_id, step_id, iteration) DO UPDATE SET
        status = excluded.status,
        output_json = excluded.output_json,
        started_at_ms = COALESCE(excluded.started_at_ms, workflow_steps.started_at_ms),
        finished_at_ms = excluded.finished_at_ms
     WHERE workflow_steps.status <> 'completed'";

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
