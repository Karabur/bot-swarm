//! Registers the `[[triggers]]` of every trusted Bot and keeps them in step (`T4.1`–`T4.3`).
//!
//! Both apps use one [`TriggerHost`]. It owns the three trigger engines of `bs-core`:
//!
//! - [`TriggerScheduler`]: cron and interval timers, with sleep/wake catch-up.
//! - [`EnvTriggerEngine`]: OS and app events (app start, screen lock, power, file changes).
//! - [`IntegrationDispatcher`]: events from webhooks, Slack and polling.
//!
//! Each engine loads a Bot's triggers only when the `bot.toml` on disk still has its trusted
//! hash (`SEC-S2`). The host loads every Bot at start, and loads a Bot again whenever the World
//! Graph says it changed: a new Bot, an approved or rejected config, a pause, or a removal. So a
//! Bot that the config monitor moves to pending loses its triggers at once.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bs_core::{
    Clock, EnvEvent, EnvTriggerEngine, IntegrationDispatcher, SessionScheduler, SystemClock,
    TriggerScheduler, WorkflowTriggerEvent, WorldHub,
};
use bs_proto::{
    BotId, BotState, FlowEdge, FlowKind, NodeId, PolicyGate, ProjectId, WorldDelta, WorldEntity,
    WorldEntityKind,
};
use bs_storage::{StorageDb, StoredTrustStatus};
use tokio::sync::broadcast;
use tokio::task::JoinHandle;
use tracing::{debug, info, warn};

use crate::config_watch::bot_toml_path;

/// How often timers are checked.
pub const TIMER_POLL_INTERVAL: Duration = Duration::from_secs(15);
/// How often pending file-change bursts are checked for their quiet window.
const FS_FLUSH_INTERVAL: Duration = Duration::from_millis(500);
/// How often the wall clock is compared with the monotonic clock to find a system wake.
const WAKE_CHECK_INTERVAL: Duration = Duration::from_secs(10);

/// Shows a workflow run that a trigger queued: a `TaskSpawned` flow edge from the Bot to the
/// run's session.
fn announce_triggered_workflow(world_hub: &WorldHub, event: &WorkflowTriggerEvent) {
    info!(
        bot_id = %event.bot_id,
        session_id = %event.session_id,
        workflow_id = %event.workflow_id,
        "trigger queued a workflow run"
    );
    world_hub.emit_flow(FlowEdge {
        id: format!("flow_{}", ulid::Ulid::new().to_string().to_lowercase()),
        timestamp_ms: chrono::Utc::now().timestamp_millis().max(0) as u64,
        from_id: event.bot_id.to_string(),
        to_id: event.session_id.to_string(),
        kind: FlowKind::TaskSpawned,
        summary: format!("Workflow `{}` (trigger)", event.workflow_id),
    });
}

/// What [`TriggerHost::start`] runs.
#[derive(Debug, Clone, Copy)]
pub struct TriggerHostOptions {
    /// Check timers every [`TIMER_POLL_INTERVAL`]. Off when the caller ticks the timers itself.
    pub run_timer_loop: bool,
    /// Listen to OS events (screen lock, power source, system wake). Off in tests.
    pub watch_os_events: bool,
}

/// What [`TriggerHost::sync_bot`] did for one Bot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BotTriggerSync {
    /// The Bot's triggers are registered (it may have none).
    Registered,
    /// The Bot has no trusted, unpaused config: its triggers are removed.
    Removed,
}

/// The trigger engines of one node.
pub struct TriggerHost {
    db: StorageDb,
    world_hub: Arc<WorldHub>,
    timers: Arc<TriggerScheduler>,
    env: Arc<EnvTriggerEngine>,
    integrations: Arc<IntegrationDispatcher>,
    tasks: Mutex<Vec<JoinHandle<()>>>,
    os_events: broadcast::Sender<EnvEvent>,
    /// Source of `fs.changed` events; `None` until [`TriggerHost::start`] watches the OS.
    fs_watcher: Mutex<Option<Arc<crate::fs_watch::ProjectFsWatcher>>>,
}

impl std::fmt::Debug for TriggerHost {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TriggerHost").finish_non_exhaustive()
    }
}

impl Drop for TriggerHost {
    fn drop(&mut self) {
        for task in self
            .tasks
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .drain(..)
        {
            task.abort();
        }
    }
}

impl TriggerHost {
    /// Creates the three engines. They share `paused` (the tray's *Pause All Bots & Triggers*)
    /// and the system clock.
    pub fn new(
        node_id: NodeId,
        db: StorageDb,
        world_hub: Arc<WorldHub>,
        scheduler: Arc<SessionScheduler>,
        policy_gate: Arc<dyn PolicyGate>,
        paused: Arc<AtomicBool>,
    ) -> Arc<Self> {
        let clock: Arc<dyn Clock> = Arc::new(SystemClock::new());
        let timers = Arc::new(TriggerScheduler::new(
            node_id.clone(),
            db.clone(),
            Arc::clone(&scheduler),
            Arc::clone(&policy_gate),
            Arc::clone(&clock),
            Arc::clone(&paused),
        ));
        Self::with_timer_scheduler(
            node_id,
            db,
            world_hub,
            scheduler,
            policy_gate,
            paused,
            clock,
            timers,
        )
    }

    /// Like [`TriggerHost::new`], with a timer scheduler that the caller created (and may tick
    /// itself) and a clock (tests use a manual one).
    #[allow(clippy::too_many_arguments)]
    pub fn with_timer_scheduler(
        node_id: NodeId,
        db: StorageDb,
        world_hub: Arc<WorldHub>,
        scheduler: Arc<SessionScheduler>,
        policy_gate: Arc<dyn PolicyGate>,
        paused: Arc<AtomicBool>,
        clock: Arc<dyn Clock>,
        timers: Arc<TriggerScheduler>,
    ) -> Arc<Self> {
        let env = Arc::new(EnvTriggerEngine::new(
            node_id.clone(),
            db.clone(),
            Arc::clone(&scheduler),
            Arc::clone(&policy_gate),
            Arc::clone(&clock),
            Arc::clone(&paused),
        ));
        let integrations = Arc::new(IntegrationDispatcher::new(
            node_id,
            db.clone(),
            scheduler,
            policy_gate,
            clock,
            paused,
        ));
        Arc::new(Self {
            db,
            world_hub,
            timers,
            env,
            integrations,
            tasks: Mutex::new(Vec::new()),
            os_events: broadcast::channel(64).0,
            fs_watcher: Mutex::new(None),
        })
    }

    /// The timer engine.
    pub fn timers(&self) -> &Arc<TriggerScheduler> {
        &self.timers
    }

    /// The OS and app event engine. Feed it with [`TriggerHost::env_event`].
    pub fn env(&self) -> &Arc<EnvTriggerEngine> {
        &self.env
    }

    /// The engine for webhook, Slack and polling events.
    pub fn integrations(&self) -> &Arc<IntegrationDispatcher> {
        &self.integrations
    }

    /// Workflow runs that triggers asked for, from all three engines.
    pub fn subscribe_workflows(&self) -> Vec<broadcast::Receiver<WorkflowTriggerEvent>> {
        vec![
            self.timers.subscribe_workflows(),
            self.env.subscribe_workflows(),
            self.integrations.subscribe_workflows(),
        ]
    }

    /// OS events as they arrive (screen lock, power source, wake). The desktop uses the power
    /// events to slow down skins on battery.
    pub fn subscribe_os_events(&self) -> broadcast::Receiver<EnvEvent> {
        self.os_events.subscribe()
    }

    /// Sends an OS or app event to the environment engine. Errors are logged.
    pub async fn env_event(&self, event: EnvEvent) {
        let kind = event.kind();
        match self.env.handle_event(event).await {
            Ok(started) if !started.is_empty() => {
                info!(?kind, sessions = started.len(), "environment trigger fired");
            }
            Ok(_) => {}
            Err(err) => warn!(?kind, error = %err, "environment trigger failed"),
        }
    }

    /// Registers the triggers of one Bot from its `bot.toml` on disk, or removes them when the
    /// Bot is unknown, paused, or not trusted.
    pub async fn sync_bot(&self, project_id: Option<&ProjectId>, bot_id: &BotId) -> BotTriggerSync {
        let record = match self.db.bots().get_bot(project_id, bot_id).await {
            Ok(record) => record,
            Err(err) => {
                warn!(%bot_id, error = %err, "could not load a Bot for its triggers");
                None
            }
        };
        let Some(bot) =
            record.filter(|b| b.trust_status == StoredTrustStatus::Trusted && !b.paused)
        else {
            self.remove_bot(project_id, bot_id);
            return BotTriggerSync::Removed;
        };
        let path: PathBuf = bot_toml_path(&bot);
        let project = bot.scope_project_id.clone();
        // Each engine checks the file hash itself and removes the Bot's triggers when the file
        // is not trusted.
        let timers = self
            .timers
            .load_bot_manifest(project.clone(), bot.bot_id.clone(), &path)
            .await;
        let env = self
            .env
            .load_bot_manifest(project.clone(), bot.bot_id.clone(), &path)
            .await;
        let integrations = self
            .integrations
            .load_bot_manifest(project, bot.bot_id.clone(), &path)
            .await;
        match (timers, env, integrations) {
            (Ok(true), Ok(true), Ok(true)) => {
                debug!(%bot_id, "Bot triggers registered");
                BotTriggerSync::Registered
            }
            (timers, env, integrations) => {
                for err in [timers.err(), env.err(), integrations.err()]
                    .into_iter()
                    .flatten()
                {
                    warn!(%bot_id, error = %err, "could not register the Bot's triggers");
                }
                self.remove_bot(project_id, bot_id);
                BotTriggerSync::Removed
            }
        }
    }

    fn remove_bot(&self, project_id: Option<&ProjectId>, bot_id: &BotId) {
        self.timers.remove_bot_triggers(project_id, bot_id);
        self.env.remove_bot_triggers(project_id, bot_id);
        self.integrations.remove_bot_triggers(project_id, bot_id);
    }

    /// Watches Project files while some Bot has an `fs.changed` trigger.
    pub async fn refresh_fs_watches(&self) {
        let watcher = self
            .fs_watcher
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone();
        if let Some(watcher) = watcher {
            let active = self.env.has_triggers_for(bs_proto::EnvEventKind::FsChanged);
            watcher.refresh(&self.db, active).await;
        }
    }

    /// The Project roots watched for `fs.changed` now.
    pub fn watched_project_roots(&self) -> Vec<PathBuf> {
        self.fs_watcher
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .as_ref()
            .map(|w| w.roots())
            .unwrap_or_default()
    }

    /// Registers the triggers of every Bot in `state.db`. Returns how many Bots have them.
    pub async fn sync_all(&self) -> usize {
        let bots = match self.db.bots().list_all_bots().await {
            Ok(bots) => bots,
            Err(err) => {
                warn!(error = %err, "could not list Bots for their triggers");
                return 0;
            }
        };
        let mut registered = 0;
        for bot in bots {
            if self
                .sync_bot(bot.scope_project_id.as_ref(), &bot.bot_id)
                .await
                == BotTriggerSync::Registered
            {
                registered += 1;
            }
        }
        registered
    }

    /// Loads every Bot, follows Bot changes in the World Graph, and starts the background
    /// loops (see [`TriggerHostOptions`]). Sends [`EnvEvent::AppStarted`] once the Bots are
    /// loaded.
    pub async fn start(self: &Arc<Self>, options: TriggerHostOptions) {
        // Subscribe first, so no change between the load and the subscription is missed.
        let mut deltas = self.world_hub.subscribe();
        let registered = self.sync_all().await;
        info!(bots_with_triggers = registered, "triggers loaded");

        let mut tasks = Vec::new();
        let weak = Arc::downgrade(self);
        tasks.push(tokio::spawn(async move {
            // A Bot is upserted on every activity change; load it again only when its state or
            // pause flag changed.
            let mut seen: HashMap<(Option<ProjectId>, BotId), (BotState, bool)> = HashMap::new();
            loop {
                let delta = match deltas.recv().await {
                    Ok(delta) => delta,
                    Err(broadcast::error::RecvError::Lagged(_)) => {
                        // Some changes were missed: load everything again.
                        let Some(host) = weak.upgrade() else { break };
                        host.sync_all().await;
                        continue;
                    }
                    Err(broadcast::error::RecvError::Closed) => break,
                };
                let Some(host) = weak.upgrade() else { break };
                match delta {
                    WorldDelta::EntityUpserted {
                        entity: WorldEntity::Bot(bot),
                    } => {
                        let key = (bot.project_id.clone(), bot.id.clone());
                        let now = (bot.state, bot.paused);
                        if seen.insert(key, now) != Some(now) {
                            host.sync_bot(bot.project_id.as_ref(), &bot.id).await;
                            host.refresh_fs_watches().await;
                        }
                    }
                    WorldDelta::EntityUpserted {
                        entity: WorldEntity::Project(_),
                    }
                    | WorldDelta::EntityRemoved {
                        entity_kind: WorldEntityKind::Project,
                        ..
                    } => {
                        host.refresh_fs_watches().await;
                    }
                    WorldDelta::EntityRemoved {
                        entity_kind: WorldEntityKind::Bot,
                        ..
                    } => {
                        // The id alone does not say which scope; load all Bots again.
                        seen.clear();
                        host.sync_all().await;
                        host.refresh_fs_watches().await;
                    }
                    _ => {}
                }
            }
        }));

        let env = Arc::clone(&self.env);
        tasks.push(tokio::spawn(async move {
            let mut ticker = tokio::time::interval(FS_FLUSH_INTERVAL);
            loop {
                ticker.tick().await;
                if let Err(err) = env.flush_due_fs_events().await {
                    warn!(error = %err, "file-change trigger failed");
                }
            }
        }));

        // A workflow trigger has already queued its run: the engine put the workflow id and the
        // inputs (`params` + event payload) in the persisted session seed, and the workflow
        // executor resumes or starts the run from it. Here the run only gets the same World
        // Graph flow edge as runs started by `start_workflow_run`.
        for mut rx in self.subscribe_workflows() {
            let world_hub = Arc::clone(&self.world_hub);
            tasks.push(tokio::spawn(async move {
                loop {
                    match rx.recv().await {
                        Ok(event) => announce_triggered_workflow(&world_hub, &event),
                        Err(broadcast::error::RecvError::Lagged(missed)) => {
                            warn!(missed, "missed workflow trigger notices");
                        }
                        Err(broadcast::error::RecvError::Closed) => break,
                    }
                }
            }));
        }

        if options.run_timer_loop {
            tasks.push(self.timers.spawn_loop(TIMER_POLL_INTERVAL));
        }
        if options.watch_os_events {
            tasks.extend(self.watch_os_events());
            tasks.push(self.watch_project_files());
        }
        self.tasks
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .extend(tasks);

        self.refresh_fs_watches().await;
        self.env_event(EnvEvent::AppStarted).await;
    }

    /// Starts the Project file watcher and forwards its changes as `fs.changed` events.
    fn watch_project_files(self: &Arc<Self>) -> JoinHandle<()> {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<(ProjectId, PathBuf)>();
        *self.fs_watcher.lock().unwrap_or_else(|p| p.into_inner()) =
            Some(Arc::new(crate::fs_watch::ProjectFsWatcher::new(tx)));
        let weak = Arc::downgrade(self);
        tokio::spawn(async move {
            while let Some((project_id, path)) = rx.recv().await {
                let Some(host) = weak.upgrade() else { break };
                // The engine batches a burst over its quiet window.
                if let Err(err) = host
                    .env
                    .handle_event(EnvEvent::FsChanged {
                        project_id: Some(project_id),
                        paths: vec![path],
                    })
                    .await
                {
                    warn!(error = %err, "file-change trigger failed");
                }
            }
        })
    }

    /// Starts the OS event sources and the wake detector. Each event goes to the environment
    /// engine and to [`TriggerHost::subscribe_os_events`].
    fn watch_os_events(self: &Arc<Self>) -> Vec<JoinHandle<()>> {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<EnvEvent>();
        let mut tasks = Vec::new();

        #[cfg(target_os = "macos")]
        if let Err(err) = bs_core::spawn_macos_event_monitor(tx.clone()) {
            warn!(error = %err, "could not start the macOS event monitor");
        }
        #[cfg(target_os = "linux")]
        {
            // The D-Bus monitor feeds the engine directly; it stops with the process.
            let (_keep, shutdown) = tokio::sync::watch::channel(false);
            std::mem::forget(_keep);
            tasks.push(bs_core::spawn_linux_dbus_monitor(
                Arc::clone(&self.env),
                shutdown,
            ));
        }

        // A system wake shows as a wall-clock jump that the monotonic clock did not see.
        let wake_tx = tx;
        tasks.push(tokio::spawn(async move {
            let mut ticker = tokio::time::interval(WAKE_CHECK_INTERVAL);
            let mut last_wall = std::time::SystemTime::now();
            let mut last_mono = std::time::Instant::now();
            loop {
                ticker.tick().await;
                let wall = std::time::SystemTime::now();
                let mono = std::time::Instant::now();
                let wall_ms = wall
                    .duration_since(last_wall)
                    .map(|d| d.as_millis() as i64)
                    .unwrap_or(0);
                let mono_ms = mono.duration_since(last_mono).as_millis() as i64;
                last_wall = wall;
                last_mono = mono;
                if wall_ms.saturating_sub(mono_ms) > bs_core::SLEEP_JUMP_THRESHOLD_MS
                    && wake_tx.send(EnvEvent::NodeOnline).is_err()
                {
                    break;
                }
            }
        }));

        let weak = Arc::downgrade(self);
        tasks.push(tokio::spawn(async move {
            while let Some(event) = rx.recv().await {
                let Some(host) = weak.upgrade() else { break };
                info!(?event, "OS event");
                let _ = host.os_events.send(event.clone());
                host.env_event(event).await;
            }
        }));
        tasks
    }
}
