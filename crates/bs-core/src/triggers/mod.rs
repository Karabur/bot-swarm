//! Event Trigger Bus: persistent cron/interval scheduler, OS environment hooks,
//! verified HMAC webhooks, and Slack Socket Mode stream (`T4.1`, `T4.2`, `T4.3`).

pub mod env_hooks;
pub mod linux_events;
#[cfg(target_os = "macos")]
pub mod macos_events;
pub mod scheduler;
pub mod slack_socket;
pub mod webhooks;

pub use env_hooks::{EnvEvent, EnvTriggerEngine, DEFAULT_FS_DEBOUNCE_MS};
#[cfg(target_os = "linux")]
pub use linux_events::spawn_linux_dbus_monitor;
pub use linux_events::{
    map_logind_dbus_line, parse_logind_dbus_line, process_dbus_lines, LinuxDbusSignal,
};
#[cfg(target_os = "macos")]
pub use macos_events::spawn_macos_event_monitor;
pub use scheduler::{
    Clock, ManualTestClock, SystemClock, TriggerScheduler, SLEEP_JUMP_THRESHOLD_MS,
};
pub use slack_socket::{SlackFrameOutcome, SlackSocketClient, SLACK_API_BASE};
pub use webhooks::{webhook_router, WebhookHookConfig, WebhookState};

use crate::error::{CoreError, Result};
use crate::policy_gate::enforce_policy;
use crate::scheduler::{BackgroundSessionRequest, SessionScheduler};
use bs_proto::{
    BotId, BotManifest, PolicyAction, PolicyCheckContext, PolicyGate, ProjectId, SessionId,
    SessionKind, TriggerAction, TriggerProvenance, TriggerSpec,
};
use bs_storage::{ConfigTrustVerifier, StorageDb};
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};
use tokio::sync::broadcast;

/// Notification emitted when a trigger action targets a deterministic workflow (`workflow = "..."`)
/// to be executed by the Phase 5 workflow engine.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkflowTriggerEvent {
    pub session_id: SessionId,
    pub project_id: Option<ProjectId>,
    pub bot_id: BotId,
    pub workflow_id: String,
    pub params: Option<serde_json::Value>,
}

/// Normalized external integration event dispatched by webhooks, Socket Mode, or pollers (`T4.3`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct IntegrationEvent {
    pub connector: String,
    pub event: String,
    pub payload: serde_json::Value,
    pub verified_signature: bool,
    pub delivery_id: Option<String>,
}

/// Reads and verifies `bot.toml` via `ConfigTrustVerifier` (`SEC-S2`), returning `Ok(Some(manifest))`
/// only when `TrustStatus::Trusted`.
pub(crate) async fn load_trusted_bot_manifest(
    db: &StorageDb,
    bot_toml_path: &Path,
) -> Result<Option<BotManifest>> {
    let status = ConfigTrustVerifier::verify_file(db, bot_toml_path).await?;
    if !status.is_trusted() {
        tracing::warn!(
            path = %bot_toml_path.display(),
            status = ?status,
            "ignoring triggers in untrusted bot.toml"
        );
        return Ok(None);
    }
    let path_owned = bot_toml_path.to_path_buf();
    let raw = tokio::fs::read_to_string(&path_owned).await?;
    let manifest: BotManifest = toml::from_str(&raw)
        .map_err(|err| CoreError::InvalidOperation(format!("invalid bot.toml: {err}")))?;
    Ok(Some(manifest))
}

/// Inputs of a workflow run started by a trigger: the trigger's `params` (an object; any other
/// value goes under `params`), the event payload under `trigger_event`, and a default `prompt`
/// when `params` has none.
pub(crate) fn workflow_trigger_inputs(
    workflow: &str,
    params: Option<&serde_json::Value>,
    context_payload: Option<&serde_json::Value>,
) -> serde_json::Value {
    let mut inputs = match params {
        Some(serde_json::Value::Object(map)) => map.clone(),
        Some(serde_json::Value::Null) | None => serde_json::Map::new(),
        Some(other) => {
            let mut map = serde_json::Map::new();
            map.insert("params".to_owned(), other.clone());
            map
        }
    };
    if let Some(payload) = context_payload {
        inputs
            .entry("trigger_event")
            .or_insert_with(|| payload.clone());
    }
    inputs
        .entry("prompt")
        .or_insert_with(|| serde_json::Value::String(format!("Execute workflow `{workflow}`")));
    serde_json::Value::Object(inputs)
}

/// Enforces `PolicyGate::check(TriggerFire)` and spawns a `SessionKind::Automation` session
/// for a matched trigger action.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn dispatch_trigger_action(
    node_id: &bs_proto::NodeId,
    scheduler: &SessionScheduler,
    policy_gate: &dyn PolicyGate,
    workflow_tx: Option<&broadcast::Sender<WorkflowTriggerEvent>>,
    project_id: Option<ProjectId>,
    bot_id: BotId,
    trigger_summary: String,
    title: String,
    provenance: TriggerProvenance,
    action: &TriggerAction,
    context_payload: Option<&serde_json::Value>,
) -> Result<SessionId> {
    let policy_ctx = PolicyCheckContext {
        node_id: node_id.clone(),
        project_id: project_id.clone(),
        bot_id: Some(bot_id.clone()),
        session_id: None,
        session_kind: Some(SessionKind::Automation),
        trigger_provenance: Some(provenance.clone()),
    };
    enforce_policy(
        policy_gate,
        &policy_ctx,
        &PolicyAction::TriggerFire { trigger_summary },
    )?;

    let (prompt, workflow_id, workflow_params) = match action {
        TriggerAction::SessionPrompt { session_prompt } => {
            let prompt = match context_payload {
                Some(payload) => format!(
                    "{session_prompt}\n\n## Trigger Event Payload\n```json\n{}\n```",
                    serde_json::to_string_pretty(payload)?
                ),
                None => session_prompt.clone(),
            };
            (prompt, None, None)
        }
        TriggerAction::Workflow { workflow, params } => {
            // The seed prompt is the run's inputs as a JSON object. The seed is persisted, so
            // the inputs survive a restart before the run's first step.
            let inputs = workflow_trigger_inputs(workflow, params.as_ref(), context_payload);
            (
                serde_json::to_string_pretty(&inputs)?,
                Some(workflow.clone()),
                params.clone(),
            )
        }
    };

    let context_refs = match context_payload {
        Some(payload) => vec![serde_json::to_string(payload)?],
        None => Vec::new(),
    };

    let session_id = scheduler
        .start_background_session(BackgroundSessionRequest {
            project_id: project_id.clone(),
            bot_id: Some(bot_id.clone()),
            kind: SessionKind::Automation,
            title,
            prompt,
            distilled_brief: None,
            context_refs,
            workflow_id: workflow_id.clone(),
            isolate_worktree: false,
            trigger_provenance: Some(provenance),
        })
        .await?;

    if let (Some(wf_id), Some(tx)) = (workflow_id, workflow_tx) {
        let _ = tx.send(WorkflowTriggerEvent {
            session_id: session_id.clone(),
            project_id,
            bot_id,
            workflow_id: wf_id,
            params: workflow_params,
        });
    }

    Ok(session_id)
}

#[derive(Debug, Clone)]
struct RegisteredIntegrationTrigger {
    project_id: Option<ProjectId>,
    bot_id: BotId,
    trigger_key: String,
    connector: String,
    event: String,
    filter: Option<serde_json::Value>,
    cooldown_sec: Option<u64>,
    action: TriggerAction,
}

/// Dispatches verified [`IntegrationEvent`]s to matching trusted Bot `[[triggers]]` (`T4.3`).
pub struct IntegrationDispatcher {
    node_id: bs_proto::NodeId,
    db: StorageDb,
    scheduler: Arc<SessionScheduler>,
    policy_gate: Arc<dyn PolicyGate>,
    clock: Arc<dyn Clock>,
    paused: Arc<AtomicBool>,
    triggers: RwLock<Vec<RegisteredIntegrationTrigger>>,
    workflow_tx: broadcast::Sender<WorkflowTriggerEvent>,
}

impl std::fmt::Debug for IntegrationDispatcher {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("IntegrationDispatcher")
            .field("node_id", &self.node_id)
            .finish_non_exhaustive()
    }
}

impl IntegrationDispatcher {
    /// Creates an [`IntegrationDispatcher`] sharing `paused` and `clock`.
    pub fn new(
        node_id: bs_proto::NodeId,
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
            triggers: RwLock::new(Vec::new()),
            workflow_tx,
        }
    }

    /// Loads `[[triggers]]` (`TriggerSpec::Integration`) from `bot_toml_path` ONLY if
    /// `ConfigTrustVerifier::verify_file` returns `TrustStatus::Trusted`.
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

    /// Registers integration triggers from an already-verified [`BotManifest`].
    pub fn register_trusted_manifest(
        &self,
        project_id: Option<ProjectId>,
        bot_id: BotId,
        manifest: &BotManifest,
    ) -> usize {
        self.remove_bot_triggers(project_id.as_ref(), &bot_id);
        let mut added = Vec::new();
        for (idx, spec) in manifest.triggers.iter().enumerate() {
            if let TriggerSpec::Integration {
                id,
                connector,
                event,
                filter,
                cooldown_sec,
                action,
            } = spec
            {
                let suffix = id.clone().unwrap_or_else(|| format!("int_{idx}"));
                let scope = project_id.as_ref().map(|p| p.as_str()).unwrap_or("global");
                let trigger_key = format!("int:{scope}:{bot_id}:{suffix}");
                added.push(RegisteredIntegrationTrigger {
                    project_id: project_id.clone(),
                    bot_id: bot_id.clone(),
                    trigger_key,
                    connector: connector.to_ascii_lowercase(),
                    event: event.clone(),
                    filter: filter.clone(),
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

    /// Removes all integration triggers registered for `(project_id, bot_id)`.
    pub fn remove_bot_triggers(&self, project_id: Option<&ProjectId>, bot_id: &BotId) {
        let mut guard = self
            .triggers
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.retain(|t| !(t.project_id.as_ref() == project_id && &t.bot_id == bot_id));
    }

    /// Subscribes to workflow trigger dispatches.
    pub fn subscribe_workflows(&self) -> broadcast::Receiver<WorkflowTriggerEvent> {
        self.workflow_tx.subscribe()
    }

    /// Dispatches a normalized [`IntegrationEvent`] against all matching trusted triggers.
    pub async fn dispatch_event(&self, event: IntegrationEvent) -> Result<Vec<SessionId>> {
        if self.paused.load(Ordering::Relaxed) {
            return Ok(Vec::new());
        }

        let now_ms = self.clock.now_ms();
        let norm_connector = event.connector.to_ascii_lowercase();
        let candidates: Vec<RegisteredIntegrationTrigger> = {
            let guard = self
                .triggers
                .read()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard
                .iter()
                .filter(|t| {
                    t.connector == norm_connector
                        && event_matches(&t.event, &event.event)
                        && t.filter
                            .as_ref()
                            .is_none_or(|f| json_subset_matches(f, &event.payload))
                })
                .cloned()
                .collect()
        };

        let mut spawned = Vec::new();
        let mut first_err = None;
        for trig in candidates {
            // One failing trigger (a denied policy, a paused or broken Bot) does not stop the
            // others that match the same event.
            match self.fire_trigger(&trig, &event, now_ms).await {
                Ok(Some(session_id)) => spawned.push(session_id),
                Ok(None) => {}
                Err(err) => {
                    tracing::warn!(
                        trigger_key = %trig.trigger_key,
                        error = %err,
                        "integration trigger dispatch failed"
                    );
                    first_err.get_or_insert(err);
                }
            }
        }
        isolated_outcome(spawned, first_err)
    }

    /// Fires one matching trigger for `event`. Skips it when the event's delivery id was
    /// already dispatched to this trigger (a provider retry) or the trigger is cooling down.
    /// Both checks are persisted, so they hold across restarts.
    async fn fire_trigger(
        &self,
        trig: &RegisteredIntegrationTrigger,
        event: &IntegrationEvent,
        now_ms: i64,
    ) -> Result<Option<SessionId>> {
        let repo = self.db.triggers();
        let delivery_key = event.delivery_id.as_deref().map(|id| {
            format!(
                "{}|{}:{id}",
                trig.trigger_key,
                event.connector.to_ascii_lowercase()
            )
        });
        if let Some(key) = &delivery_key {
            if !repo
                .try_claim_delivery(key, now_ms, DELIVERY_DEDUPE_TTL_MS)
                .await?
            {
                tracing::debug!(delivery_key = %key, "duplicate integration delivery skipped");
                return Ok(None);
            }
        }

        let result = async {
            if let Some(cooldown_sec) = trig.cooldown_sec {
                let cooldown_ms = (cooldown_sec as i64).saturating_mul(1000);
                if !repo
                    .try_take_cooldown(&trig.trigger_key, now_ms, cooldown_ms)
                    .await?
                {
                    return Ok(None);
                }
            }
            dispatch_trigger_action(
                &self.node_id,
                &self.scheduler,
                self.policy_gate.as_ref(),
                Some(&self.workflow_tx),
                trig.project_id.clone(),
                trig.bot_id.clone(),
                format!("integration:{}:{}", event.connector, event.event),
                format!("Integration: {}:{}", event.connector, event.event),
                TriggerProvenance::ExternalIntegration {
                    connector: event.connector.clone(),
                    verified_signature: event.verified_signature,
                },
                &trig.action,
                Some(&event.payload),
            )
            .await
            .map(Some)
        }
        .await;

        // A failed dispatch gives the delivery back, so a redelivery can try again.
        if let (Err(_), Some(key)) = (&result, &delivery_key) {
            if let Err(err) = repo.release_delivery(key).await {
                tracing::warn!(delivery_key = %key, error = %err, "could not release delivery");
            }
        }
        result
    }
}

/// How long a dispatched delivery id is remembered, so provider retries of it are dropped
/// (`72 h`).
pub const DELIVERY_DEDUPE_TTL_MS: i64 = 72 * 60 * 60 * 1000;

/// Result of dispatching one event to several triggers whose errors were isolated: the started
/// sessions, or the first error when every trigger that tried failed.
pub(crate) fn isolated_outcome(
    spawned: Vec<SessionId>,
    first_err: Option<CoreError>,
) -> Result<Vec<SessionId>> {
    match first_err {
        Some(err) if spawned.is_empty() => Err(err),
        _ => Ok(spawned),
    }
}

fn event_matches(configured: &str, actual: &str) -> bool {
    configured == "*"
        || configured.eq_ignore_ascii_case(actual)
        || actual.strip_prefix(&format!("{configured}.")).is_some()
}

/// Deep JSON subset match: every key in `filter` must match the corresponding value in `payload`.
pub(crate) fn json_subset_matches(filter: &serde_json::Value, payload: &serde_json::Value) -> bool {
    match (filter, payload) {
        (serde_json::Value::Object(f_map), serde_json::Value::Object(p_map)) => {
            f_map.iter().all(|(k, f_val)| {
                p_map
                    .get(k)
                    .is_some_and(|p_val| json_subset_matches(f_val, p_val))
            })
        }
        (serde_json::Value::Array(f_arr), serde_json::Value::Array(p_arr)) => {
            f_arr.iter().all(|f_item| {
                p_arr
                    .iter()
                    .any(|p_item| json_subset_matches(f_item, p_item))
            })
        }
        _ => filter == payload,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scheduler::{
        BoxFuture, CancellationToken, SessionExecutor, SessionTurnContext, SessionTurnResult,
    };
    use crate::world_hub::WorldHub;
    use bs_proto::{EnvEventKind, NodeId, PolicyAction, PolicyCheckContext, PolicyDecision};
    use bs_sandbox::WorktreeManager;
    use serde_json::json;
    use tempfile::TempDir;

    struct NoopExecutor;
    impl SessionExecutor for NoopExecutor {
        fn execute_turn(
            &self,
            _ctx: SessionTurnContext,
            _cancel: CancellationToken,
        ) -> BoxFuture<'_, Result<SessionTurnResult>> {
            Box::pin(async move { Ok(SessionTurnResult::completed("ok")) })
        }
    }

    /// Denies trigger fires of one Bot and allows everything else.
    struct DenyBotGate(BotId);
    impl PolicyGate for DenyBotGate {
        fn check(&self, ctx: &PolicyCheckContext, _action: &PolicyAction) -> PolicyDecision {
            if ctx.bot_id.as_ref() == Some(&self.0) {
                PolicyDecision::Deny {
                    reason: "denied in test".to_owned(),
                }
            } else {
                PolicyDecision::Allow
            }
        }
    }

    fn manifest(bot: &str, triggers: Vec<TriggerSpec>) -> BotManifest {
        BotManifest {
            id: Some(BotId::new(bot)),
            name: bot.to_owned(),
            role: None,
            harness: "claude".to_owned(),
            max_concurrent_sessions: 4,
            triggers,
            allowed_secrets: Vec::new(),
            cli_mode: None,
            model: None,
            effort: None,
            coordinator: false,
        }
    }

    fn prompt(text: &str) -> TriggerAction {
        TriggerAction::SessionPrompt {
            session_prompt: text.to_owned(),
        }
    }

    struct Rig {
        node_id: NodeId,
        db: StorageDb,
        sessions: Arc<SessionScheduler>,
        gate: Arc<dyn PolicyGate>,
        clock: Arc<ManualTestClock>,
    }

    impl Rig {
        async fn new(dir: &TempDir) -> anyhow::Result<Self> {
            let db = StorageDb::open_and_migrate(dir.path().join("state.db")).await?;
            let node_id = NodeId::new("node_local");
            let gate: Arc<dyn PolicyGate> = Arc::new(DenyBotGate(BotId::new("bot_bad")));
            let sessions = Arc::new(SessionScheduler::new(
                node_id.clone(),
                db.clone(),
                Arc::new(WorldHub::with_local_node_id(node_id.clone())),
                Arc::clone(&gate),
                Arc::new(NoopExecutor),
                Arc::new(WorktreeManager::new()),
            ));
            Ok(Self {
                node_id,
                db,
                sessions,
                gate,
                clock: Arc::new(ManualTestClock::new(1_767_225_600_000)),
            })
        }

        /// A fresh dispatcher on the same database, as after a restart.
        fn dispatcher(&self) -> IntegrationDispatcher {
            let d = IntegrationDispatcher::new(
                self.node_id.clone(),
                self.db.clone(),
                Arc::clone(&self.sessions),
                Arc::clone(&self.gate),
                self.clock.clone(),
                Arc::new(AtomicBool::new(false)),
            );
            for bot in ["bot_bad", "bot_good"] {
                d.register_trusted_manifest(
                    None,
                    BotId::new(bot),
                    &manifest(
                        bot,
                        vec![TriggerSpec::Integration {
                            id: Some("merged".to_owned()),
                            connector: "github".to_owned(),
                            event: "pull_request".to_owned(),
                            filter: None,
                            cooldown_sec: None,
                            action: prompt("review the merge"),
                        }],
                    ),
                );
            }
            d
        }

        fn env_engine(&self) -> EnvTriggerEngine {
            let engine = EnvTriggerEngine::new(
                self.node_id.clone(),
                self.db.clone(),
                Arc::clone(&self.sessions),
                Arc::clone(&self.gate),
                self.clock.clone(),
                Arc::new(AtomicBool::new(false)),
            );
            engine.register_trusted_manifest(
                None,
                BotId::new("bot_good"),
                &manifest(
                    "bot_good",
                    vec![TriggerSpec::Environment {
                        id: Some("hello".to_owned()),
                        event: EnvEventKind::AppStarted,
                        cooldown_sec: Some(3_600),
                        action: prompt("say hello"),
                    }],
                ),
            );
            engine
        }
    }

    fn github_event(delivery: &str) -> IntegrationEvent {
        IntegrationEvent {
            connector: "github".to_owned(),
            event: "pull_request.merged".to_owned(),
            payload: json!({ "number": 7 }),
            verified_signature: true,
            delivery_id: Some(delivery.to_owned()),
        }
    }

    #[tokio::test]
    async fn deliveries_dedupe_across_restarts_and_one_failing_trigger_does_not_stop_others(
    ) -> anyhow::Result<()> {
        let dir = TempDir::new()?;
        let rig = Rig::new(&dir).await?;

        // bot_bad is denied, bot_good still runs.
        let first = rig.dispatcher().dispatch_event(github_event("d1")).await?;
        assert_eq!(first.len(), 1);

        // The provider retries d1 after a restart: bot_good does not run again. bot_bad's
        // claim was released when it failed, so it tries again and fails again.
        let retried = rig.dispatcher().dispatch_event(github_event("d1")).await;
        assert!(
            retried.is_err(),
            "only the failing trigger ran: {retried:?}"
        );

        // A new delivery runs bot_good again.
        let next = rig.dispatcher().dispatch_event(github_event("d2")).await?;
        assert_eq!(next.len(), 1);

        // Past the dedupe TTL the id is forgotten.
        rig.clock.advance_ms(DELIVERY_DEDUPE_TTL_MS + 1);
        let late = rig.dispatcher().dispatch_event(github_event("d1")).await?;
        assert_eq!(late.len(), 1);
        Ok(())
    }

    #[tokio::test]
    async fn app_started_cooldown_survives_a_restart() -> anyhow::Result<()> {
        let dir = TempDir::new()?;
        let rig = Rig::new(&dir).await?;
        assert_eq!(
            rig.env_engine()
                .handle_event(EnvEvent::AppStarted)
                .await?
                .len(),
            1
        );
        // A crash loop: every boot builds a new engine and sends app.started again.
        for _ in 0..3 {
            rig.clock.advance_ms(5_000);
            assert!(rig
                .env_engine()
                .handle_event(EnvEvent::AppStarted)
                .await?
                .is_empty());
        }
        rig.clock.advance_ms(3_600_000);
        assert_eq!(
            rig.env_engine()
                .handle_event(EnvEvent::AppStarted)
                .await?
                .len(),
            1
        );
        Ok(())
    }

    #[test]
    fn workflow_trigger_inputs_carry_params_and_event() {
        let inputs = workflow_trigger_inputs(
            "wf",
            Some(&json!({ "level": "high" })),
            Some(&json!({ "pr": 7 })),
        );
        assert_eq!(
            inputs,
            json!({
                "level": "high",
                "trigger_event": { "pr": 7 },
                "prompt": "Execute workflow `wf`",
            })
        );
        let inputs = workflow_trigger_inputs("wf", Some(&json!({ "prompt": "go" })), None);
        assert_eq!(inputs, json!({ "prompt": "go" }));
        let inputs = workflow_trigger_inputs("wf", Some(&json!([1, 2])), None);
        assert_eq!(inputs["params"], json!([1, 2]));
    }
}
