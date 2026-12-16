//! Persistent cron & interval trigger scheduler with OS sleep/wake catch-up (`T4.1`, `FR-U4`, `FR-U14`, `SEC-S2`).

use crate::error::{CoreError, Result};
use crate::scheduler::SessionScheduler;
use crate::triggers::{dispatch_trigger_action, load_trusted_bot_manifest, WorkflowTriggerEvent};
use bs_proto::{
    BotId, BotManifest, CatchUpPolicy, NodeId, PolicyGate, ProjectId, SessionId, TriggerAction,
    TriggerProvenance, TriggerSpec,
};
use bs_storage::{StorageDb, TimerCursorRecord};
use chrono::{DateTime, Local, TimeZone, Utc};
use chrono_tz::Tz;
use croner::Cron;
use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Instant;
use tokio::sync::broadcast;

/// Wall-clock vs monotonic-clock divergence threshold indicating OS sleep/wake (`30s`).
pub const SLEEP_JUMP_THRESHOLD_MS: i64 = 30_000;

/// How long a claimed timer slot is held while its action is dispatched (`2 min`). A slot whose
/// dispatch failed, or whose process died before it recorded the fire, is due again after this.
pub const TIMER_CLAIM_LEASE_MS: i64 = 120_000;

/// Controllable clock abstraction for deterministic scheduling & sleep/wake testing.
pub trait Clock: Send + Sync {
    /// Current wall-clock Unix epoch time in milliseconds.
    fn now_ms(&self) -> i64;
    /// Monotonically increasing process uptime in milliseconds (pauses during OS sleep).
    fn monotonic_ms(&self) -> u64;
}

/// Production [`Clock`] backed by `Utc::now()` and `std::time::Instant`.
#[derive(Debug)]
pub struct SystemClock {
    epoch: Instant,
}

impl Default for SystemClock {
    fn default() -> Self {
        Self::new()
    }
}

impl SystemClock {
    /// Creates a [`SystemClock`] anchored at `Instant::now()`.
    pub fn new() -> Self {
        Self {
            epoch: Instant::now(),
        }
    }
}

impl Clock for SystemClock {
    fn now_ms(&self) -> i64 {
        Utc::now().timestamp_millis()
    }

    fn monotonic_ms(&self) -> u64 {
        self.epoch.elapsed().as_millis() as u64
    }
}

/// Deterministic controllable [`Clock`] for unit tests (including simulated laptop sleep jumps).
#[derive(Debug)]
pub struct ManualTestClock {
    wall_ms: AtomicI64,
    monotonic_ms: AtomicU64,
}

impl ManualTestClock {
    /// Creates a [`ManualTestClock`] initialized at `initial_wall_ms` and `0` monotonic ms.
    pub fn new(initial_wall_ms: i64) -> Self {
        Self {
            wall_ms: AtomicI64::new(initial_wall_ms),
            monotonic_ms: AtomicU64::new(0),
        }
    }

    /// Advances both wall clock and monotonic clock together (normal awake elapsed time).
    pub fn advance_ms(&self, delta_ms: i64) {
        self.wall_ms.fetch_add(delta_ms, Ordering::SeqCst);
        if delta_ms > 0 {
            self.monotonic_ms
                .fetch_add(delta_ms as u64, Ordering::SeqCst);
        }
    }

    /// Simulates OS sleep: advances `wall_ms` by `sleep_ms` while `monotonic_ms` stays unchanged.
    pub fn simulate_sleep_ms(&self, sleep_ms: i64) {
        self.wall_ms.fetch_add(sleep_ms, Ordering::SeqCst);
    }

    /// Sets the wall clock directly.
    pub fn set_wall_ms(&self, wall_ms: i64) {
        self.wall_ms.store(wall_ms, Ordering::SeqCst);
    }

    /// Sets the monotonic clock directly.
    pub fn set_monotonic_ms(&self, monotonic_ms: u64) {
        self.monotonic_ms.store(monotonic_ms, Ordering::SeqCst);
    }
}

impl Clock for ManualTestClock {
    fn now_ms(&self) -> i64 {
        self.wall_ms.load(Ordering::SeqCst)
    }

    fn monotonic_ms(&self) -> u64 {
        self.monotonic_ms.load(Ordering::SeqCst)
    }
}

/// Time zone a cron expression is evaluated in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ScheduleTz {
    /// This machine's local time zone (the default).
    Local,
    /// A named IANA zone from the trigger's `tz`.
    Named(Tz),
}

#[derive(Debug, Clone)]
enum ParsedSchedule {
    Cron {
        expr: String,
        parsed: Box<Cron>,
        tz: ScheduleTz,
    },
    Interval {
        interval_ms: i64,
    },
}

impl ParsedSchedule {
    /// The first fire time strictly after `after_ms`. Cron fields are matched against the wall
    /// clock of the schedule's time zone, so DST changes move the UTC instant: a time that the
    /// spring-forward gap skips fires at the first valid time after it, and a time that the
    /// fall-back overlap repeats fires once.
    fn next_fire_after(&self, after_ms: i64) -> Result<i64> {
        match self {
            Self::Cron { parsed, tz, .. } => {
                let dt: DateTime<Utc> =
                    Utc.timestamp_millis_opt(after_ms).single().ok_or_else(|| {
                        CoreError::InvalidSchedule(format!("invalid timestamp {after_ms}"))
                    })?;
                let next_ms = match tz {
                    ScheduleTz::Local => parsed
                        .find_next_occurrence(&dt.with_timezone(&Local), false)
                        .map(|next| next.timestamp_millis()),
                    ScheduleTz::Named(zone) => parsed
                        .find_next_occurrence(&dt.with_timezone(zone), false)
                        .map(|next| next.timestamp_millis()),
                };
                next_ms.map_err(|err| CoreError::InvalidSchedule(err.to_string()))
            }
            Self::Interval { interval_ms } => Ok(after_ms.saturating_add(*interval_ms)),
        }
    }

    fn summary(&self) -> String {
        match self {
            Self::Cron {
                expr,
                tz: ScheduleTz::Named(zone),
                ..
            } => format!("cron:{expr} ({})", zone.name()),
            Self::Cron { expr, .. } => format!("cron:{expr}"),
            Self::Interval { interval_ms } => format!("interval:{}s", interval_ms / 1000),
        }
    }
}

#[derive(Debug, Clone)]
struct RegisteredTimerTrigger {
    trigger_key: String,
    project_id: Option<ProjectId>,
    bot_id: BotId,
    schedule: ParsedSchedule,
    catch_up: CatchUpPolicy,
    action: TriggerAction,
}

#[derive(Debug, Default)]
struct TickWatermark {
    last_wall_ms: Option<i64>,
    last_mono_ms: Option<u64>,
}

/// Persistent cron & interval scheduler backed by `timer_cursors` (`WorkflowsRepo`),
/// `ConfigTrustVerifier` (`SEC-S2`), OS sleep/wake catch-up policies, and a global `paused` flag.
pub struct TriggerScheduler {
    node_id: NodeId,
    db: StorageDb,
    scheduler: Arc<SessionScheduler>,
    policy_gate: Arc<dyn PolicyGate>,
    clock: Arc<dyn Clock>,
    paused: Arc<AtomicBool>,
    triggers: RwLock<HashMap<String, RegisteredTimerTrigger>>,
    watermark: Mutex<TickWatermark>,
    workflow_tx: broadcast::Sender<WorkflowTriggerEvent>,
}

impl std::fmt::Debug for TriggerScheduler {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TriggerScheduler")
            .field("node_id", &self.node_id)
            .field("paused", &self.paused.load(Ordering::Relaxed))
            .finish_non_exhaustive()
    }
}

impl TriggerScheduler {
    /// Creates a new [`TriggerScheduler`] sharing `paused` and `clock`.
    pub fn new(
        node_id: NodeId,
        db: StorageDb,
        scheduler: Arc<SessionScheduler>,
        policy_gate: Arc<dyn PolicyGate>,
        clock: Arc<dyn Clock>,
        paused: Arc<AtomicBool>,
    ) -> Self {
        let (workflow_tx, _) = broadcast::channel(128);
        Self {
            node_id,
            db,
            scheduler,
            policy_gate,
            clock,
            paused,
            triggers: RwLock::new(HashMap::new()),
            watermark: Mutex::new(TickWatermark::default()),
            workflow_tx,
        }
    }

    /// Returns a clone of the shared *Pause All Bots & Triggers* atomic flag (`FR-U14`).
    pub fn paused_flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.paused)
    }

    /// Sets the global pause state (`FR-U14`).
    pub fn set_paused(&self, paused: bool) {
        self.paused.store(paused, Ordering::SeqCst);
    }

    /// Returns `true` if triggers are globally paused.
    pub fn is_paused(&self) -> bool {
        self.paused.load(Ordering::SeqCst)
    }

    /// Subscribes to deterministic workflow trigger dispatches.
    pub fn subscribe_workflows(&self) -> broadcast::Receiver<WorkflowTriggerEvent> {
        self.workflow_tx.subscribe()
    }

    /// Loads `[[triggers]]` (`TriggerSpec::Timer`) from `bot_toml_path` ONLY when
    /// `ConfigTrustVerifier::verify_file` returns `TrustStatus::Trusted` (`SEC-S2`).
    ///
    /// Returns `Ok(false)` and removes any prior triggers for `(project_id, bot_id)` if untrusted.
    pub async fn load_bot_manifest(
        &self,
        project_id: Option<ProjectId>,
        bot_id: BotId,
        bot_toml_path: &Path,
    ) -> Result<bool> {
        let Some(manifest) = load_trusted_bot_manifest(&self.db, bot_toml_path).await? else {
            self.remove_bot_triggers(project_id.as_ref(), &bot_id);
            return Ok(false);
        };
        self.register_trusted_manifest(project_id, bot_id, &manifest)
            .await?;
        Ok(true)
    }

    /// Registers all `TriggerSpec::Timer` entries from a verified-trusted [`BotManifest`]
    /// and ensures each has an initialized [`TimerCursorRecord`] in SQLite.
    pub async fn register_trusted_manifest(
        &self,
        project_id: Option<ProjectId>,
        bot_id: BotId,
        manifest: &BotManifest,
    ) -> Result<usize> {
        self.remove_bot_triggers(project_id.as_ref(), &bot_id);
        let now_ms = self.clock.now_ms();
        let mut new_triggers = Vec::new();

        for (idx, spec) in manifest.triggers.iter().enumerate() {
            if let TriggerSpec::Timer {
                id,
                cron,
                tz,
                interval_sec,
                catch_up,
                action,
            } = spec
            {
                let schedule = parse_timer_schedule(cron.as_deref(), tz.as_deref(), *interval_sec)?;
                let suffix = id.clone().unwrap_or_else(|| format!("timer_{idx}"));
                let scope = project_id.as_ref().map(|p| p.as_str()).unwrap_or("global");
                let trigger_key = format!("timer:{scope}:{bot_id}:{suffix}");

                if self
                    .db
                    .workflows()
                    .get_timer_cursor(&trigger_key)
                    .await?
                    .is_none()
                {
                    let next_fire_ms = schedule.next_fire_after(now_ms)?;
                    self.db
                        .workflows()
                        .insert_timer_cursor_if_absent(&TimerCursorRecord {
                            trigger_key: trigger_key.clone(),
                            last_fired_ms: 0,
                            next_fire_ms,
                        })
                        .await?;
                }

                new_triggers.push(RegisteredTimerTrigger {
                    trigger_key,
                    project_id: project_id.clone(),
                    bot_id: bot_id.clone(),
                    schedule,
                    catch_up: *catch_up,
                    action: action.clone(),
                });
            }
        }

        let count = new_triggers.len();
        {
            let mut guard = self
                .triggers
                .write()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            for t in new_triggers {
                guard.insert(t.trigger_key.clone(), t);
            }
        }

        Ok(count)
    }

    /// Removes all timer triggers registered for `(project_id, bot_id)`.
    pub fn remove_bot_triggers(&self, project_id: Option<&ProjectId>, bot_id: &BotId) {
        let mut guard = self
            .triggers
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.retain(|_, t| !(t.project_id.as_ref() == project_id && &t.bot_id == bot_id));
    }

    /// Evaluates all registered timer triggers at the current clock reading, persisting updated
    /// cursors and applying `CatchUpPolicy` when OS sleep/wake jumps are detected.
    pub async fn tick(&self) -> Result<Vec<SessionId>> {
        let now_ms = self.clock.now_ms();
        let mono_ms = self.clock.monotonic_ms();

        let wake_detected = {
            let mut wm = self
                .watermark
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let jumped = match (wm.last_wall_ms, wm.last_mono_ms) {
                (Some(prev_wall), Some(prev_mono)) => {
                    let wall_delta = now_ms.saturating_sub(prev_wall);
                    let mono_delta = mono_ms.saturating_sub(prev_mono) as i64;
                    wall_delta.saturating_sub(mono_delta) > SLEEP_JUMP_THRESHOLD_MS
                }
                _ => false,
            };
            wm.last_wall_ms = Some(now_ms);
            wm.last_mono_ms = Some(mono_ms);
            jumped
        };

        if self.is_paused() {
            return Ok(Vec::new());
        }

        let registered: Vec<RegisteredTimerTrigger> = {
            let guard = self
                .triggers
                .read()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard.values().cloned().collect()
        };

        let mut spawned = Vec::new();
        for trig in registered {
            // One timer's failure does not stop the others; a failed dispatch keeps its claim
            // and is retried once the claim expires.
            match self.evaluate_timer(&trig, now_ms, wake_detected).await {
                Ok(Some(session_id)) => spawned.push(session_id),
                Ok(None) => {}
                Err(err) => tracing::warn!(
                    trigger_key = %trig.trigger_key,
                    error = %err,
                    "timer trigger evaluation failed"
                ),
            }
        }

        Ok(spawned)
    }

    /// Evaluates one timer at `now_ms`. A due slot is claimed first: the cursor's
    /// `next_fire_ms` moves (compare-and-set) to a short claim lease, so a second tick cannot
    /// fire the same slot. Only after the dispatch succeeds does the cursor advance to the next
    /// slot and record `last_fired_ms`. If the dispatch fails or the process dies in between,
    /// the lease slot stays in the cursor and the occurrence fires again when it comes due.
    async fn evaluate_timer(
        &self,
        trig: &RegisteredTimerTrigger,
        now_ms: i64,
        wake_detected: bool,
    ) -> Result<Option<SessionId>> {
        let workflows = self.db.workflows();
        let cursor = match workflows.get_timer_cursor(&trig.trigger_key).await? {
            Some(c) => c,
            None => {
                let next_fire_ms = trig.schedule.next_fire_after(now_ms)?;
                let init = TimerCursorRecord {
                    trigger_key: trig.trigger_key.clone(),
                    last_fired_ms: 0,
                    next_fire_ms,
                };
                if !workflows.insert_timer_cursor_if_absent(&init).await? {
                    // Another tick seeded it first; evaluate it on the next tick.
                    return Ok(None);
                }
                init
            }
        };

        if now_ms < cursor.next_fire_ms {
            return Ok(None);
        }

        // Compute next future fire slot strictly > now_ms (never replaying missed back-to-back ticks).
        let next_future_ms = trig.schedule.next_fire_after(now_ms)?;

        let missed_multiple_or_slept =
            wake_detected || now_ms.saturating_sub(cursor.next_fire_ms) > SLEEP_JUMP_THRESHOLD_MS;

        if trig.catch_up == CatchUpPolicy::SkipMissed && missed_multiple_or_slept {
            workflows
                .advance_timer_cursor(
                    cursor.next_fire_ms,
                    &TimerCursorRecord {
                        trigger_key: trig.trigger_key.clone(),
                        last_fired_ms: cursor.last_fired_ms,
                        next_fire_ms: next_future_ms,
                    },
                )
                .await?;
            return Ok(None);
        }

        // CatchUpPolicy::RunOnceOnWake (or normal due tick): fire at most 1 automation session.
        // Claim the slot: the compare-and-set on the cursor we read means a slot that another
        // tick already claimed does not fire twice. `last_fired_ms` is kept until the dispatch
        // succeeds.
        let lease_ms = now_ms.saturating_add(TIMER_CLAIM_LEASE_MS);
        let claimed = workflows
            .advance_timer_cursor(
                cursor.next_fire_ms,
                &TimerCursorRecord {
                    trigger_key: trig.trigger_key.clone(),
                    last_fired_ms: cursor.last_fired_ms,
                    next_fire_ms: lease_ms,
                },
            )
            .await?;
        if !claimed {
            return Ok(None);
        }

        let summary = trig.schedule.summary();
        let dispatched = dispatch_trigger_action(
            &self.node_id,
            &self.scheduler,
            self.policy_gate.as_ref(),
            Some(&self.workflow_tx),
            trig.project_id.clone(),
            trig.bot_id.clone(),
            summary.clone(),
            format!("Scheduled: {summary}"),
            TriggerProvenance::Timer,
            &trig.action,
            None,
        )
        .await;

        let (session_id, last_fired_ms) = match dispatched {
            Ok(session_id) => (Some(session_id), now_ms),
            // The policy gate decided this occurrence: it is done, not retried.
            Err(
                err @ (CoreError::PolicyDenied { .. } | CoreError::PolicyRequiresApproval { .. }),
            ) => {
                tracing::warn!(
                    trigger_key = %trig.trigger_key,
                    error = %err,
                    "timer trigger refused by policy"
                );
                (None, cursor.last_fired_ms)
            }
            // Keep the claim: the slot fires again when the lease comes due.
            Err(err) => return Err(err),
        };

        // Commit: advance from our lease slot to the next real slot.
        let committed = workflows
            .advance_timer_cursor(
                lease_ms,
                &TimerCursorRecord {
                    trigger_key: trig.trigger_key.clone(),
                    last_fired_ms,
                    next_fire_ms: next_future_ms,
                },
            )
            .await?;
        if !committed {
            tracing::warn!(
                trigger_key = %trig.trigger_key,
                "timer cursor changed while its slot was being dispatched"
            );
        }
        Ok(session_id)
    }

    /// Runs a periodic background polling loop checking timers every `poll_interval`.
    pub fn spawn_loop(
        self: &Arc<Self>,
        poll_interval: std::time::Duration,
    ) -> tokio::task::JoinHandle<()> {
        let this = Arc::clone(self);
        tokio::spawn(async move {
            let mut ticker = tokio::time::interval(poll_interval);
            loop {
                ticker.tick().await;
                if let Err(err) = this.tick().await {
                    tracing::warn!(error = %err, "trigger scheduler tick failed");
                }
            }
        })
    }
}

fn parse_timer_schedule(
    cron: Option<&str>,
    tz: Option<&str>,
    interval_sec: Option<u64>,
) -> Result<ParsedSchedule> {
    if let Some(expr) = cron {
        let parsed = Cron::new(expr)
            .parse()
            .map_err(|err| CoreError::InvalidSchedule(format!("invalid cron `{expr}`: {err}")))?;
        let tz = match tz.map(str::trim) {
            None => ScheduleTz::Local,
            Some(name) => ScheduleTz::Named(name.parse::<Tz>().map_err(|_| {
                CoreError::InvalidSchedule(format!(
                    "unknown time zone `{name}`; use an IANA name such as `Europe/Berlin`"
                ))
            })?),
        };
        return Ok(ParsedSchedule::Cron {
            expr: expr.to_owned(),
            parsed: Box::new(parsed),
            tz,
        });
    }
    if tz.is_some() {
        return Err(CoreError::InvalidSchedule(
            "`tz` applies only to `cron` timers".to_owned(),
        ));
    }
    if let Some(sec) = interval_sec {
        if sec == 0 {
            return Err(CoreError::InvalidSchedule(
                "interval_sec must be greater than 0".to_owned(),
            ));
        }
        return Ok(ParsedSchedule::Interval {
            interval_ms: (sec as i64).saturating_mul(1000),
        });
    }
    Err(CoreError::InvalidSchedule(
        "timer trigger must specify either `cron` or `interval_sec`".to_owned(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::policy_gate::AllowAllV1PolicyGate;
    use crate::scheduler::{
        BoxFuture, CancellationToken, SessionExecutor, SessionTurnContext, SessionTurnResult,
    };
    use crate::world_hub::WorldHub;
    use anyhow::Result;
    use bs_proto::{BotManifest, SessionKind, SessionState};
    use bs_sandbox::WorktreeManager;
    use bs_storage::ConfigTrustVerifier;
    use tempfile::TempDir;

    struct NoopExecutor;

    impl SessionExecutor for NoopExecutor {
        fn execute_turn(
            &self,
            ctx: SessionTurnContext,
            _cancel: CancellationToken,
        ) -> BoxFuture<'_, crate::error::Result<SessionTurnResult>> {
            Box::pin(async move { Ok(SessionTurnResult::completed(format!("ok: {}", ctx.title))) })
        }
    }

    #[tokio::test]
    async fn six_hour_sleep_fires_once_on_wake_and_ignores_untrusted_bot_toml() -> Result<()> {
        let dir = TempDir::new()?;
        let db = StorageDb::open_and_migrate(dir.path().join("state.db")).await?;
        let node_id = NodeId::new("node_local");
        let hub = Arc::new(WorldHub::with_local_node_id(node_id.clone()));
        let gate = Arc::new(AllowAllV1PolicyGate::new(db.clone()));
        let exec = Arc::new(NoopExecutor);
        let sess_sched = Arc::new(SessionScheduler::new(
            node_id.clone(),
            db.clone(),
            Arc::clone(&hub),
            gate.clone(),
            exec,
            Arc::new(WorktreeManager::new()),
        ));

        // 2026-01-01 00:00:00 UTC
        let start_ms = 1_767_225_600_000i64;
        let clock = Arc::new(ManualTestClock::new(start_ms));
        let paused = Arc::new(AtomicBool::new(false));
        let trig_sched = TriggerScheduler::new(
            node_id,
            db.clone(),
            Arc::clone(&sess_sched),
            gate,
            clock.clone(),
            Arc::clone(&paused),
        );

        let bot_id = BotId::new("bot_cron");
        let bot_toml = dir.path().join("bot.toml");
        let toml_raw = r#"
name = "CronBot"
harness = "claude"

[[triggers]]
id = "quarter_hourly"
kind = "timer"
cron = "*/15 * * * *"
catch_up = "run_once_on_wake"
action = { session_prompt = "Run 15m check" }
"#;
        tokio::fs::write(&bot_toml, toml_raw).await?;

        // 1. Untrusted bot.toml MUST NOT register triggers (SEC-S2).
        let loaded_untrusted = trig_sched
            .load_bot_manifest(None, bot_id.clone(), &bot_toml)
            .await?;
        assert!(!loaded_untrusted);
        assert!(trig_sched.tick().await?.is_empty());

        // 2. Trust bot.toml -> triggers load and initialize timer cursor at +15m.
        ConfigTrustVerifier::trust_file(&db, &bot_toml, "user").await?;
        let loaded_trusted = trig_sched
            .load_bot_manifest(None, bot_id.clone(), &bot_toml)
            .await?;
        assert!(loaded_trusted);

        // Initial tick before 15m fires 0 sessions.
        assert!(trig_sched.tick().await?.is_empty());

        // 3. Simulate 6-hour laptop sleep (24 missed 15m intervals!).
        let six_hours_ms = 6 * 60 * 60 * 1000;
        clock.simulate_sleep_ms(six_hours_ms);

        let fired = trig_sched.tick().await?;
        assert_eq!(fired.len(), 1, "RunOnceOnWake must fire exactly 1 session");

        let cursor = db
            .workflows()
            .get_timer_cursor("timer:global:bot_cron:quarter_hourly")
            .await?
            .expect("cursor persisted");
        assert_eq!(cursor.last_fired_ms, start_ms + six_hours_ms);
        assert!(
            cursor.next_fire_ms > start_ms + six_hours_ms,
            "next_fire_ms must advance strictly into the future"
        );

        let sess = db
            .sessions()
            .get_session(&fired[0])
            .await?
            .expect("session created");
        assert_eq!(sess.kind, SessionKind::Automation);
        assert_eq!(sess.trigger_provenance, Some(TriggerProvenance::Timer));

        // Immediate subsequent tick does not fire again.
        assert!(trig_sched.tick().await?.is_empty());

        // 4. Global paused flag suppresses firing even when next_fire_ms arrives.
        paused.store(true, Ordering::SeqCst);
        clock.advance_ms(20 * 60 * 1000);
        assert!(trig_sched.tick().await?.is_empty());

        // 5. External modification makes bot.toml UntrustedModified -> triggers removed.
        paused.store(false, Ordering::SeqCst);
        tokio::fs::write(&bot_toml, format!("{toml_raw}\n# tampered\n")).await?;
        assert!(
            !trig_sched
                .load_bot_manifest(None, bot_id.clone(), &bot_toml)
                .await?
        );
        assert!(trig_sched.tick().await?.is_empty());

        // Silence unused SessionState import check in test scope.
        let _ = SessionState::Completed;
        Ok(())
    }

    #[tokio::test]
    async fn skip_missed_policy_advances_cursor_without_firing_after_sleep() -> Result<()> {
        let dir = TempDir::new()?;
        let db = StorageDb::open_and_migrate(dir.path().join("state.db")).await?;
        let node_id = NodeId::new("node_local");
        let hub = Arc::new(WorldHub::with_local_node_id(node_id.clone()));
        let gate = Arc::new(AllowAllV1PolicyGate::new(db.clone()));
        let sess_sched = Arc::new(SessionScheduler::new(
            node_id.clone(),
            db.clone(),
            hub,
            gate.clone(),
            Arc::new(NoopExecutor),
            Arc::new(WorktreeManager::new()),
        ));

        let clock = Arc::new(ManualTestClock::new(1_767_225_600_000));
        let paused = Arc::new(AtomicBool::new(false));
        let trig_sched =
            TriggerScheduler::new(node_id, db.clone(), sess_sched, gate, clock.clone(), paused);

        let manifest = BotManifest {
            id: Some(BotId::new("bot_skip")),
            name: "SkipBot".to_owned(),
            role: None,
            harness: "claude".to_owned(),
            max_concurrent_sessions: 2,
            triggers: vec![TriggerSpec::Timer {
                id: Some("interval_5m".to_owned()),
                cron: None,
                tz: None,
                interval_sec: Some(300),
                catch_up: CatchUpPolicy::SkipMissed,
                action: TriggerAction::SessionPrompt {
                    session_prompt: "ping".to_owned(),
                },
            }],
            allowed_secrets: Vec::new(),
            cli_mode: None,
            model: None,
            effort: None,
            coordinator: false,
        };
        trig_sched
            .register_trusted_manifest(None, BotId::new("bot_skip"), &manifest)
            .await?;

        assert!(trig_sched.tick().await?.is_empty());
        clock.simulate_sleep_ms(3_600_000);
        let fired = trig_sched.tick().await?;
        assert!(
            fired.is_empty(),
            "SkipMissed must not fire catch-up session"
        );

        let cursor = db
            .workflows()
            .get_timer_cursor("timer:global:bot_skip:interval_5m")
            .await?
            .expect("cursor exists");
        assert!(cursor.next_fire_ms > clock.now_ms());
        Ok(())
    }

    #[tokio::test]
    async fn failed_dispatch_keeps_the_slot_and_concurrent_ticks_fire_once() -> Result<()> {
        let dir = TempDir::new()?;
        let db = StorageDb::open_and_migrate(dir.path().join("state.db")).await?;
        let node_id = NodeId::new("node_local");
        let hub = Arc::new(WorldHub::with_local_node_id(node_id.clone()));
        let gate = Arc::new(AllowAllV1PolicyGate::new(db.clone()));
        let sess_sched = Arc::new(SessionScheduler::new(
            node_id.clone(),
            db.clone(),
            hub,
            gate.clone(),
            Arc::new(NoopExecutor),
            Arc::new(WorktreeManager::new()),
        ));
        let start_ms = 1_767_225_600_000;
        let clock = Arc::new(ManualTestClock::new(start_ms));
        let trig_sched = TriggerScheduler::new(
            node_id,
            db.clone(),
            Arc::clone(&sess_sched),
            gate,
            clock.clone(),
            Arc::new(AtomicBool::new(false)),
        );
        let manifest = BotManifest {
            id: Some(BotId::new("bot_retry")),
            name: "RetryBot".to_owned(),
            role: None,
            harness: "claude".to_owned(),
            max_concurrent_sessions: 2,
            triggers: vec![TriggerSpec::Timer {
                id: Some("hourly".to_owned()),
                cron: None,
                tz: None,
                interval_sec: Some(3_600),
                catch_up: CatchUpPolicy::RunOnceOnWake,
                action: TriggerAction::SessionPrompt {
                    session_prompt: "ping".to_owned(),
                },
            }],
            allowed_secrets: Vec::new(),
            cli_mode: None,
            model: None,
            effort: None,
            coordinator: false,
        };
        trig_sched
            .register_trusted_manifest(None, BotId::new("bot_retry"), &manifest)
            .await?;
        let key = "timer:global:bot_retry:hourly";

        // The slot comes due while the session scheduler refuses new sessions: nothing fires,
        // and the occurrence is not lost.
        clock.advance_ms(3_600_000);
        sess_sched.set_paused(true);
        assert!(trig_sched.tick().await?.is_empty());
        let cursor = db
            .workflows()
            .get_timer_cursor(key)
            .await?
            .expect("cursor exists");
        assert_eq!(cursor.last_fired_ms, 0, "a failed dispatch is not a fire");
        assert_eq!(cursor.next_fire_ms, clock.now_ms() + TIMER_CLAIM_LEASE_MS);

        // While the claim is held, no tick fires the slot.
        sess_sched.set_paused(false);
        assert!(trig_sched.tick().await?.is_empty());

        // Once the claim expires the occurrence fires, exactly once even with two ticks racing.
        clock.advance_ms(TIMER_CLAIM_LEASE_MS);
        let (a, b) = tokio::join!(trig_sched.tick(), trig_sched.tick());
        assert_eq!(a?.len() + b?.len(), 1);
        let cursor = db
            .workflows()
            .get_timer_cursor(key)
            .await?
            .expect("cursor exists");
        assert_eq!(cursor.last_fired_ms, clock.now_ms());
        assert_eq!(cursor.next_fire_ms, clock.now_ms() + 3_600_000);
        Ok(())
    }

    fn utc_ms(y: i32, mo: u32, d: u32, h: u32, mi: u32) -> i64 {
        Utc.with_ymd_and_hms(y, mo, d, h, mi, 0)
            .single()
            .map(|dt| dt.timestamp_millis())
            .unwrap_or_default()
    }

    #[test]
    fn cron_runs_in_its_time_zone_across_dst() -> Result<()> {
        // 09:00 New York is 14:00 UTC in winter and 13:00 UTC in summer.
        let nine_am = parse_timer_schedule(Some("0 9 * * *"), Some("America/New_York"), None)?;
        assert_eq!(
            nine_am.next_fire_after(utc_ms(2026, 3, 7, 12, 0))?,
            utc_ms(2026, 3, 7, 14, 0)
        );
        assert_eq!(
            nine_am.next_fire_after(utc_ms(2026, 3, 7, 15, 0))?,
            utc_ms(2026, 3, 8, 13, 0),
            "the first fire after the spring-forward change keeps 09:00 local"
        );
        assert_eq!(
            nine_am.next_fire_after(utc_ms(2026, 11, 1, 12, 0))?,
            utc_ms(2026, 11, 1, 14, 0),
            "the first fire after the fall-back change keeps 09:00 local"
        );

        // 02:30 does not exist on 2026-03-08 in New York: it fires once at the first valid
        // time after the gap and does not skip the day.
        let gap = parse_timer_schedule(Some("30 2 * * *"), Some("America/New_York"), None)?;
        let in_gap = gap.next_fire_after(utc_ms(2026, 3, 8, 5, 0))?;
        assert!(
            in_gap >= utc_ms(2026, 3, 8, 7, 0) && in_gap < utc_ms(2026, 3, 8, 8, 0),
            "fired at {in_gap}"
        );

        // 01:30 happens twice on 2026-11-01 in New York: it fires once.
        let overlap = parse_timer_schedule(Some("30 1 * * *"), Some("America/New_York"), None)?;
        let first = overlap.next_fire_after(utc_ms(2026, 11, 1, 4, 0))?;
        assert_eq!(first, utc_ms(2026, 11, 1, 5, 30));
        assert_eq!(
            overlap.next_fire_after(first)?,
            utc_ms(2026, 11, 2, 6, 30),
            "the repeated 01:30 must not fire a second time"
        );

        // A zone name that is not IANA, or `tz` on an interval timer, is refused.
        assert!(parse_timer_schedule(Some("0 9 * * *"), Some("Mars/Olympus"), None).is_err());
        assert!(parse_timer_schedule(None, Some("UTC"), Some(60)).is_err());

        // Without `tz`, cron follows the local wall clock.
        let local = parse_timer_schedule(Some("0 9 * * *"), None, None)?;
        let next = local.next_fire_after(utc_ms(2026, 6, 1, 0, 0))?;
        let local_next = Local
            .timestamp_millis_opt(next)
            .single()
            .map(|dt| dt.format("%H:%M").to_string());
        assert_eq!(local_next.as_deref(), Some("09:00"));
        Ok(())
    }
}
