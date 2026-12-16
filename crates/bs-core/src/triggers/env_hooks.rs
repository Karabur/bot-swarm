//! OS environment hook normalization, per-trigger cooldowns, and `fs.changed` burst coalescer (`T4.2`, `FR-U4`, `FR-S4`).

use crate::error::Result;
use crate::scheduler::SessionScheduler;
use crate::triggers::scheduler::Clock;
use crate::triggers::{
    dispatch_trigger_action, isolated_outcome, load_trusted_bot_manifest, WorkflowTriggerEvent,
};
use bs_proto::{
    BotId, BotManifest, EnvEventKind, NodeId, PolicyGate, ProjectId, SessionId, TriggerAction,
    TriggerProvenance, TriggerSpec,
};
use bs_storage::StorageDb;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use tokio::sync::broadcast;

/// Default quiet window for coalescing `FsChanged` bursts (`1,000ms`).
pub const DEFAULT_FS_DEBOUNCE_MS: i64 = 1_000;

/// Normalized OS / runtime lifecycle event routed through [`EnvTriggerEngine`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum EnvEvent {
    AppStarted,
    ScreenUnlocked,
    ScreenLocked,
    NodeOnline,
    FsChanged {
        project_id: Option<ProjectId>,
        paths: Vec<PathBuf>,
    },
    PowerOnBattery,
    PowerAcConnected,
}

impl EnvEvent {
    /// Returns the matching [`EnvEventKind`] from `bs_proto`.
    pub fn kind(&self) -> EnvEventKind {
        match self {
            Self::AppStarted => EnvEventKind::AppStarted,
            Self::ScreenUnlocked => EnvEventKind::ScreenUnlocked,
            Self::ScreenLocked => EnvEventKind::ScreenLocked,
            Self::NodeOnline => EnvEventKind::NodeOnline,
            Self::FsChanged { .. } => EnvEventKind::FsChanged,
            Self::PowerOnBattery => EnvEventKind::PowerOnBattery,
            Self::PowerAcConnected => EnvEventKind::PowerAcConnected,
        }
    }
}

#[derive(Debug, Clone)]
struct RegisteredEnvTrigger {
    project_id: Option<ProjectId>,
    bot_id: BotId,
    /// Stable key of the trigger, used for its persisted cooldown.
    trigger_key: String,
    trigger_id: Option<String>,
    event: EnvEventKind,
    cooldown_sec: Option<u64>,
    action: TriggerAction,
}

#[derive(Debug, Clone)]
struct PendingFsBurst {
    paths: BTreeSet<PathBuf>,
    due_ms: i64,
}

/// Evaluates [`EnvEvent`]s against trusted Bot `[[triggers]]` (`kind = "environment"`),
/// enforcing per-trigger `cooldown_sec` and coalescing `FsChanged` bursts over a quiet window.
pub struct EnvTriggerEngine {
    node_id: NodeId,
    db: StorageDb,
    scheduler: Arc<SessionScheduler>,
    policy_gate: Arc<dyn PolicyGate>,
    clock: Arc<dyn Clock>,
    paused: Arc<AtomicBool>,
    fs_debounce_ms: i64,
    triggers: RwLock<Vec<RegisteredEnvTrigger>>,
    pending_fs: Mutex<HashMap<Option<ProjectId>, PendingFsBurst>>,
    workflow_tx: broadcast::Sender<WorkflowTriggerEvent>,
}

impl std::fmt::Debug for EnvTriggerEngine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EnvTriggerEngine")
            .field("node_id", &self.node_id)
            .field("fs_debounce_ms", &self.fs_debounce_ms)
            .finish_non_exhaustive()
    }
}

impl EnvTriggerEngine {
    /// Creates an [`EnvTriggerEngine`] with the default `1,000ms` `FsChanged` debounce window.
    pub fn new(
        node_id: NodeId,
        db: StorageDb,
        scheduler: Arc<SessionScheduler>,
        policy_gate: Arc<dyn PolicyGate>,
        clock: Arc<dyn Clock>,
        paused: Arc<AtomicBool>,
    ) -> Self {
        Self::with_fs_debounce_ms(
            node_id,
            db,
            scheduler,
            policy_gate,
            clock,
            paused,
            DEFAULT_FS_DEBOUNCE_MS,
        )
    }

    /// Creates an [`EnvTriggerEngine`] with a custom `FsChanged` debounce quiet window in ms.
    pub fn with_fs_debounce_ms(
        node_id: NodeId,
        db: StorageDb,
        scheduler: Arc<SessionScheduler>,
        policy_gate: Arc<dyn PolicyGate>,
        clock: Arc<dyn Clock>,
        paused: Arc<AtomicBool>,
        fs_debounce_ms: i64,
    ) -> Self {
        let (workflow_tx, _) = broadcast::channel(128);
        Self {
            node_id,
            db,
            scheduler,
            policy_gate,
            clock,
            paused,
            fs_debounce_ms: fs_debounce_ms.max(0),
            triggers: RwLock::new(Vec::new()),
            pending_fs: Mutex::new(HashMap::new()),
            workflow_tx,
        }
    }

    /// Loads `TriggerSpec::Environment` triggers ONLY if `bot.toml` is `TrustStatus::Trusted` (`SEC-S2`).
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
        self.register_trusted_manifest(project_id, bot_id, &manifest);
        Ok(true)
    }

    /// Registers `TriggerSpec::Environment` entries from a verified [`BotManifest`].
    pub fn register_trusted_manifest(
        &self,
        project_id: Option<ProjectId>,
        bot_id: BotId,
        manifest: &BotManifest,
    ) -> usize {
        self.remove_bot_triggers(project_id.as_ref(), &bot_id);
        let mut added = Vec::new();
        for (idx, spec) in manifest.triggers.iter().enumerate() {
            if let TriggerSpec::Environment {
                id,
                event,
                cooldown_sec,
                action,
            } = spec
            {
                let suffix = id.clone().unwrap_or_else(|| format!("env_{idx}"));
                let scope = project_id.as_ref().map(|p| p.as_str()).unwrap_or("global");
                added.push(RegisteredEnvTrigger {
                    project_id: project_id.clone(),
                    bot_id: bot_id.clone(),
                    trigger_key: format!("env:{scope}:{bot_id}:{suffix}"),
                    trigger_id: id.clone(),
                    event: *event,
                    cooldown_sec: *cooldown_sec,
                    action: action.clone(),
                });
            }
        }
        let count = added.len();
        let mut guard = self
            .triggers
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.extend(added);
        count
    }

    /// Removes all environment triggers for `(project_id, bot_id)`.
    pub fn remove_bot_triggers(&self, project_id: Option<&ProjectId>, bot_id: &BotId) {
        let mut guard = self
            .triggers
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.retain(|t| !(t.project_id.as_ref() == project_id && &t.bot_id == bot_id));
    }

    /// Whether any registered trigger listens for `kind`.
    pub fn has_triggers_for(&self, kind: EnvEventKind) -> bool {
        self.triggers
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .iter()
            .any(|t| t.event == kind)
    }

    /// Subscribes to deterministic workflow trigger dispatches.
    pub fn subscribe_workflows(&self) -> broadcast::Receiver<WorkflowTriggerEvent> {
        self.workflow_tx.subscribe()
    }

    /// Processes an [`EnvEvent`].
    ///
    /// - `FsChanged` events are coalesced into a per-project burst buffer until the quiet window
    ///   (`fs_debounce_ms`) elapses, then dispatched as one batched session by [`Self::flush_due_fs_events`].
    /// - All other events evaluate immediately against matching triggers and `cooldown_sec`.
    pub async fn handle_event(&self, event: EnvEvent) -> Result<Vec<SessionId>> {
        if self.paused.load(Ordering::Relaxed) {
            return Ok(Vec::new());
        }

        let now_ms = self.clock.now_ms();

        if let EnvEvent::FsChanged { project_id, paths } = event {
            if paths.is_empty() {
                return Ok(Vec::new());
            }
            {
                let mut pending = self
                    .pending_fs
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                let entry = pending.entry(project_id).or_insert_with(|| PendingFsBurst {
                    paths: BTreeSet::new(),
                    due_ms: now_ms.saturating_add(self.fs_debounce_ms),
                });
                for p in paths {
                    entry.paths.insert(p);
                }
                entry.due_ms = now_ms.saturating_add(self.fs_debounce_ms);
            }
            if self.fs_debounce_ms == 0 {
                return self.flush_due_fs_events().await;
            }
            return Ok(Vec::new());
        }

        let kind = event.kind();
        let payload = serde_json::json!({
            "event": kind,
            "observed_at_ms": now_ms,
        });
        self.fire_matching_triggers(None, kind, &payload, now_ms)
            .await
    }

    /// Flushes any `FsChanged` burst whose quiet window (`due_ms`) has elapsed at `clock.now_ms()`,
    /// spawning at most 1 batched `SessionKind::Automation` session per matching trigger.
    pub async fn flush_due_fs_events(&self) -> Result<Vec<SessionId>> {
        if self.paused.load(Ordering::Relaxed) {
            return Ok(Vec::new());
        }

        let now_ms = self.clock.now_ms();
        let ready: Vec<(Option<ProjectId>, BTreeSet<PathBuf>)> = {
            let mut pending = self
                .pending_fs
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let due_keys: Vec<Option<ProjectId>> = pending
                .iter()
                .filter_map(|(k, v)| (now_ms >= v.due_ms).then_some(k.clone()))
                .collect();
            let mut out = Vec::with_capacity(due_keys.len());
            for key in due_keys {
                if let Some(burst) = pending.remove(&key) {
                    out.push((key, burst.paths));
                }
            }
            out
        };

        let mut spawned = Vec::new();
        for (project_id, paths) in ready {
            let path_strings: Vec<String> = paths
                .iter()
                .map(|p| p.to_string_lossy().into_owned())
                .collect();
            let payload = serde_json::json!({
                "event": "fs.changed",
                "project_id": project_id,
                "paths": path_strings,
                "observed_at_ms": now_ms,
            });
            let mut sids = self
                .fire_matching_triggers(
                    project_id.as_ref(),
                    EnvEventKind::FsChanged,
                    &payload,
                    now_ms,
                )
                .await?;
            spawned.append(&mut sids);
        }

        Ok(spawned)
    }

    async fn fire_matching_triggers(
        &self,
        scope_project_id: Option<&ProjectId>,
        kind: EnvEventKind,
        payload: &serde_json::Value,
        now_ms: i64,
    ) -> Result<Vec<SessionId>> {
        let candidates: Vec<RegisteredEnvTrigger> = {
            let guard = self
                .triggers
                .read()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard
                .iter()
                .filter(|t| {
                    t.event == kind
                        && (scope_project_id.is_none()
                            || t.project_id.is_none()
                            || t.project_id.as_ref() == scope_project_id)
                })
                .cloned()
                .collect()
        };

        let mut spawned = Vec::new();
        let mut first_err = None;
        for trig in candidates {
            // One failing trigger does not stop the others for the same event.
            match self.fire_trigger(&trig, kind, payload, now_ms).await {
                Ok(Some(session_id)) => spawned.push(session_id),
                Ok(None) => {}
                Err(err) => {
                    tracing::warn!(
                        trigger_key = %trig.trigger_key,
                        error = %err,
                        "environment trigger dispatch failed"
                    );
                    first_err.get_or_insert(err);
                }
            }
        }
        isolated_outcome(spawned, first_err)
    }

    /// Fires one trigger unless its persisted cooldown is still running. The cooldown lives in
    /// SQLite, so an `app.started` trigger does not fire on every boot of a crash loop.
    async fn fire_trigger(
        &self,
        trig: &RegisteredEnvTrigger,
        kind: EnvEventKind,
        payload: &serde_json::Value,
        now_ms: i64,
    ) -> Result<Option<SessionId>> {
        if let Some(cooldown_sec) = trig.cooldown_sec {
            let cooldown_ms = (cooldown_sec as i64).saturating_mul(1000);
            if !self
                .db
                .triggers()
                .try_take_cooldown(&trig.trigger_key, now_ms, cooldown_ms)
                .await?
            {
                return Ok(None);
            }
        }

        let label = trig
            .trigger_id
            .clone()
            .unwrap_or_else(|| format!("{kind:?}"));
        dispatch_trigger_action(
            &self.node_id,
            &self.scheduler,
            self.policy_gate.as_ref(),
            Some(&self.workflow_tx),
            trig.project_id.clone(),
            trig.bot_id.clone(),
            format!("env:{label}"),
            format!("Env Trigger: {label}"),
            TriggerProvenance::LocalEnvironment,
            &trig.action,
            Some(payload),
        )
        .await
        .map(Some)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::policy_gate::AllowAllV1PolicyGate;
    use crate::scheduler::{
        BoxFuture, CancellationToken, SessionExecutor, SessionTurnContext, SessionTurnResult,
    };
    use crate::triggers::scheduler::ManualTestClock;
    use crate::world_hub::WorldHub;
    use anyhow::Result;
    use bs_sandbox::WorktreeManager;
    use tempfile::TempDir;

    struct RecordingExecutor {
        prompts: Mutex<Vec<String>>,
    }

    impl RecordingExecutor {
        fn new() -> Self {
            Self {
                prompts: Mutex::new(Vec::new()),
            }
        }
    }

    impl SessionExecutor for RecordingExecutor {
        fn execute_turn(
            &self,
            ctx: SessionTurnContext,
            _cancel: CancellationToken,
        ) -> BoxFuture<'_, crate::error::Result<SessionTurnResult>> {
            Box::pin(async move {
                self.prompts
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .push(ctx.input_prompt);
                Ok(SessionTurnResult::completed("handled"))
            })
        }
    }

    #[tokio::test]
    async fn screen_unlocked_cooldown_suppresses_duplicates_and_fs_changed_coalesces_bursts(
    ) -> Result<()> {
        let dir = TempDir::new()?;
        let db = StorageDb::open_and_migrate(dir.path().join("state.db")).await?;
        let node_id = NodeId::new("node_local");
        let hub = Arc::new(WorldHub::with_local_node_id(node_id.clone()));
        let gate = Arc::new(AllowAllV1PolicyGate::new(db.clone()));
        let exec = Arc::new(RecordingExecutor::new());
        let sess_sched = Arc::new(SessionScheduler::new(
            node_id.clone(),
            db.clone(),
            hub,
            gate.clone(),
            Arc::clone(&exec) as Arc<dyn SessionExecutor>,
            Arc::new(WorktreeManager::new()),
        ));

        let clock = Arc::new(ManualTestClock::new(1_767_225_600_000));
        let paused = Arc::new(AtomicBool::new(false));
        let engine =
            EnvTriggerEngine::new(node_id, db.clone(), sess_sched, gate, clock.clone(), paused);

        let proj_id = ProjectId::new("proj_demo");
        let bot_id = BotId::new("bot_watcher");
        let manifest = BotManifest {
            id: Some(bot_id.clone()),
            name: "Watcher".to_owned(),
            role: None,
            harness: "claude".to_owned(),
            max_concurrent_sessions: 4,
            triggers: vec![
                TriggerSpec::Environment {
                    id: Some("unlock".to_owned()),
                    event: EnvEventKind::ScreenUnlocked,
                    cooldown_sec: Some(60),
                    action: TriggerAction::SessionPrompt {
                        session_prompt: "Welcome back".to_owned(),
                    },
                },
                TriggerSpec::Environment {
                    id: Some("fs_watch".to_owned()),
                    event: EnvEventKind::FsChanged,
                    cooldown_sec: None,
                    action: TriggerAction::SessionPrompt {
                        session_prompt: "Inspect changed files".to_owned(),
                    },
                },
            ],
            allowed_secrets: Vec::new(),
            cli_mode: None,
            model: None,
            effort: None,
            coordinator: false,
        };
        engine.register_trusted_manifest(Some(proj_id.clone()), bot_id, &manifest);

        // 1. Inject 5 ScreenUnlocked events within 10s (cooldown = 60s) -> only 1 fires.
        let mut total_unlock_fired = 0usize;
        for _ in 0..5 {
            let fired = engine.handle_event(EnvEvent::ScreenUnlocked).await?;
            total_unlock_fired += fired.len();
            clock.advance_ms(2_000);
        }
        assert_eq!(total_unlock_fired, 1);

        // Once 60s elapses, next ScreenUnlocked fires again.
        clock.advance_ms(60_000);
        let after_cooldown = engine.handle_event(EnvEvent::ScreenUnlocked).await?;
        assert_eq!(after_cooldown.len(), 1);

        // 2. Inject FsChanged burst of 25 files -> 1 coalesced Automation session containing all 25 paths.
        for i in 0..25 {
            let fired = engine
                .handle_event(EnvEvent::FsChanged {
                    project_id: Some(proj_id.clone()),
                    paths: vec![PathBuf::from(format!("src/file_{i:02}.rs"))],
                })
                .await?;
            assert!(fired.is_empty(), "must wait for 1000ms quiet window");
            clock.advance_ms(50);
        }

        // Still inside quiet window (only 50ms since last event).
        assert!(engine.flush_due_fs_events().await?.is_empty());

        // Advance past 1000ms quiet window -> fires 1 coalesced session!
        clock.advance_ms(1_000);
        let coalesced = engine.flush_due_fs_events().await?;
        assert_eq!(coalesced.len(), 1);

        let events = db
            .sessions()
            .list_session_events(&coalesced[0], None, None)
            .await?;
        let seed_payload = &events[0].payload;
        let prompt = seed_payload["prompt"].as_str().unwrap_or_default();
        for i in 0..25 {
            assert!(
                prompt.contains(&format!("src/file_{i:02}.rs")),
                "missing path {i} in coalesced prompt"
            );
        }
        Ok(())
    }
}
