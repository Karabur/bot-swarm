//! PolicyGate implementations and structured audit logging (`T1.6`, `SEC-U4`, `RES-1`).

use crate::error::{CoreError, Result};
use bs_proto::{PolicyAction, PolicyCheckContext, PolicyDecision, PolicyGate};
use bs_storage::{AuditRepo, NewAuditLog, StorageDb};
use chrono::Utc;
use std::sync::{Arc, Mutex, RwLock};
use tokio::sync::{mpsc, oneshot};

const DEFAULT_AUDIT_QUEUE_CAPACITY: usize = 1024;

type PolicyRule =
    Box<dyn Fn(&PolicyCheckContext, &PolicyAction) -> Option<PolicyDecision> + Send + Sync>;

enum AuditOp {
    Log(NewAuditLog),
    Flush(oneshot::Sender<()>),
}

#[derive(Clone)]
struct AuditRecorder {
    db: StorageDb,
    tx: mpsc::Sender<AuditOp>,
    pending_rx: Arc<Mutex<Option<mpsc::Receiver<AuditOp>>>>,
}

impl std::fmt::Debug for AuditRecorder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AuditRecorder")
            .field("db", &self.db)
            .finish_non_exhaustive()
    }
}

impl AuditRecorder {
    fn new(db: StorageDb, capacity: usize) -> Self {
        let cap = capacity.max(1);
        let (tx, rx) = mpsc::channel(cap);
        let recorder = Self {
            db,
            tx,
            pending_rx: Arc::new(Mutex::new(Some(rx))),
        };
        recorder.ensure_worker_spawned();
        recorder
    }

    fn ensure_worker_spawned(&self) {
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let mut guard = self
            .pending_rx
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(rx) = guard.take() {
            let repo = AuditRepo::new(self.db.clone());
            handle.spawn(run_audit_worker(repo, rx));
        }
    }

    fn record(&self, ctx: &PolicyCheckContext, action: &PolicyAction, decision: &PolicyDecision) {
        self.ensure_worker_spawned();
        let entry = build_audit_entry(ctx, action, decision);
        if let Err(err) = self.tx.try_send(AuditOp::Log(entry)) {
            tracing::warn!(error = %err, "failed to enqueue policy audit log entry");
        }
    }

    async fn flush(&self) -> Result<()> {
        self.ensure_worker_spawned();
        let (tx, rx) = oneshot::channel();
        self.tx
            .send(AuditOp::Flush(tx))
            .await
            .map_err(|_| CoreError::ChannelClosed("policy audit worker"))?;
        rx.await
            .map_err(|_| CoreError::ChannelClosed("policy audit flush"))?;
        Ok(())
    }
}

async fn run_audit_worker(repo: AuditRepo, mut rx: mpsc::Receiver<AuditOp>) {
    while let Some(op) = rx.recv().await {
        match op {
            AuditOp::Log(entry) => {
                if let Err(err) = repo.insert_audit_log(&entry).await {
                    tracing::warn!(error = %err, "failed to persist policy audit log entry");
                }
            }
            AuditOp::Flush(done) => {
                let _ = done.send(());
            }
        }
    }
}

fn build_audit_entry(
    ctx: &PolicyCheckContext,
    action: &PolicyAction,
    decision: &PolicyDecision,
) -> NewAuditLog {
    let actor = if let Some(bot_id) = &ctx.bot_id {
        format!("bot:{bot_id}")
    } else if let Some(session_id) = &ctx.session_id {
        format!("session:{session_id}")
    } else {
        format!("node:{}", ctx.node_id)
    };

    let (action_kind, target) = match action {
        PolicyAction::TriggerFire { trigger_summary } => {
            ("policy.trigger_fire", trigger_summary.clone())
        }
        PolicyAction::SessionStart { kind } => ("policy.session_start", kind.as_str().to_owned()),
        PolicyAction::SubagentSpawn { depth, role } => {
            ("policy.subagent_spawn", format!("depth:{depth}:{role}"))
        }
        PolicyAction::ToolCall { tool_name } => ("policy.tool_call", tool_name.clone()),
        PolicyAction::ContextAccess {
            mount_kind,
            write,
            target,
        } => (
            "policy.context_access",
            format!(
                "{mount_kind}:{}:{target}",
                if *write { "write" } else { "read" }
            ),
        ),
        PolicyAction::ExecSpawn { binary, cwd } => {
            ("policy.exec_spawn", format!("{binary}@{}", cwd.display()))
        }
        PolicyAction::GroupChatRoute {
            channel_id,
            consecutive_bot_turns,
        } => (
            "policy.group_chat_route",
            format!("{channel_id}#turn:{consecutive_bot_turns}"),
        ),
        PolicyAction::SecretLeaseRequest {
            secret_name,
            sink_kind,
        } => (
            "policy.secret_lease_request",
            format!("{secret_name}:{sink_kind}"),
        ),
        PolicyAction::BrowserNavigate { profile_id, url } => (
            "policy.browser_navigate",
            format!("{profile_id}:{url}"),
        ),
        PolicyAction::BrowserFillSecret {
            secret_id,
            provider_id,
            origin,
        } => (
            "policy.browser_fill_secret",
            format!("{provider_id}:{secret_id}@{origin}"),
        ),
        PolicyAction::BrowserTakeoverRequest { profile_id, reason } => (
            "policy.browser_takeover_request",
            format!("{profile_id}:{reason}"),
        ),
        PolicyAction::McpServerCall {
            server_name,
            action_kind,
            action_name,
            ..
        } => (
            "policy.mcp_server_call",
            format!("{server_name}:{action_kind}:{action_name}"),
        ),
        PolicyAction::McpServerManage {
            operation,
            server_name,
            scope,
        } => (
            "policy.mcp_server_manage",
            format!("{operation}:{scope}:{server_name}"),
        ),
    };

    let decision_str = match decision {
        PolicyDecision::Allow => "allow",
        PolicyDecision::Deny { .. } => "deny",
        PolicyDecision::RequireUserApproval { .. } => "require_user_approval",
    };

    NewAuditLog {
        timestamp_ms: Utc::now().timestamp_millis(),
        actor,
        action_kind: action_kind.to_owned(),
        target,
        decision: decision_str.to_owned(),
        details: serde_json::json!({
            "context": ctx,
            "action": action,
            "decision": decision,
        }),
    }
}

/// Evaluates `action` against `gate`, turning denials or approval requirements into [`CoreError`].
pub fn enforce_policy(
    gate: &dyn PolicyGate,
    ctx: &PolicyCheckContext,
    action: &PolicyAction,
) -> Result<()> {
    match gate.check(ctx, action) {
        PolicyDecision::Allow => Ok(()),
        PolicyDecision::Deny { reason } => Err(CoreError::PolicyDenied { reason }),
        PolicyDecision::RequireUserApproval { prompt } => {
            Err(CoreError::PolicyRequiresApproval { prompt })
        }
    }
}

/// Default v1 [`PolicyGate`] that permits all actions while recording structured audit entries
/// asynchronously to `audit_logs` via `StorageDb`.
#[derive(Debug, Clone)]
pub struct AllowAllV1PolicyGate {
    recorder: AuditRecorder,
}

impl AllowAllV1PolicyGate {
    /// Creates an [`AllowAllV1PolicyGate`] backed by `db` with default bounded audit queue size.
    pub fn new(db: StorageDb) -> Self {
        Self::with_capacity(db, DEFAULT_AUDIT_QUEUE_CAPACITY)
    }

    /// Creates an [`AllowAllV1PolicyGate`] with an explicit bounded audit queue capacity.
    pub fn with_capacity(db: StorageDb, queue_capacity: usize) -> Self {
        Self {
            recorder: AuditRecorder::new(db, queue_capacity),
        }
    }

    /// Flushes all previously queued audit entries to SQLite.
    pub async fn flush(&self) -> Result<()> {
        self.recorder.flush().await
    }
}

impl PolicyGate for AllowAllV1PolicyGate {
    fn check(&self, ctx: &PolicyCheckContext, action: &PolicyAction) -> PolicyDecision {
        let decision = PolicyDecision::Allow;
        self.recorder.record(ctx, action, &decision);
        decision
    }
}

/// Configurable rule-based mock [`PolicyGate`] for testing policy denials, approvals, and audit trails.
#[derive(Clone)]
pub struct RuleMockPolicyGate {
    recorder: AuditRecorder,
    rules: Arc<RwLock<Vec<PolicyRule>>>,
}

impl std::fmt::Debug for RuleMockPolicyGate {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let rule_count = self.rules.read().map(|r| r.len()).unwrap_or(0);
        f.debug_struct("RuleMockPolicyGate")
            .field("rule_count", &rule_count)
            .finish_non_exhaustive()
    }
}

impl RuleMockPolicyGate {
    /// Creates a [`RuleMockPolicyGate`] backed by `db` that defaults to `Allow` when no rules match.
    pub fn new(db: StorageDb) -> Self {
        Self {
            recorder: AuditRecorder::new(db, DEFAULT_AUDIT_QUEUE_CAPACITY),
            rules: Arc::new(RwLock::new(Vec::new())),
        }
    }

    /// Builder-style registration of a predicate rule evaluated in registration order.
    pub fn with_rule<F>(self, rule: F) -> Self
    where
        F: Fn(&PolicyCheckContext, &PolicyAction) -> Option<PolicyDecision> + Send + Sync + 'static,
    {
        self.add_rule(rule);
        self
    }

    /// Registers a predicate rule evaluated in registration order.
    pub fn add_rule<F>(&self, rule: F)
    where
        F: Fn(&PolicyCheckContext, &PolicyAction) -> Option<PolicyDecision> + Send + Sync + 'static,
    {
        let mut guard = self
            .rules
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.push(Box::new(rule));
    }

    /// Flushes all previously queued audit entries to SQLite.
    pub async fn flush(&self) -> Result<()> {
        self.recorder.flush().await
    }
}

impl PolicyGate for RuleMockPolicyGate {
    fn check(&self, ctx: &PolicyCheckContext, action: &PolicyAction) -> PolicyDecision {
        let decision = {
            let guard = self
                .rules
                .read()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard
                .iter()
                .find_map(|rule| rule(ctx, action))
                .unwrap_or(PolicyDecision::Allow)
        };
        self.recorder.record(ctx, action, &decision);
        decision
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::Result;
    use bs_proto::{BotId, NodeId, ProjectId, SessionId, SessionKind, TriggerProvenance};
    use std::path::PathBuf;
    use tempfile::TempDir;

    fn sample_ctx() -> PolicyCheckContext {
        PolicyCheckContext {
            node_id: NodeId::new("node_test"),
            project_id: Some(ProjectId::new("proj_demo")),
            bot_id: Some(BotId::new("bot_main")),
            session_id: Some(SessionId::new("sess_01j9x9a1b2c3d4e5f6g7h8j9k0")),
            session_kind: Some(SessionKind::Chat),
            trigger_provenance: Some(TriggerProvenance::UserInteractive),
        }
    }

    #[tokio::test]
    async fn allow_all_policy_gate_logs_structured_audit_entries() -> Result<()> {
        let dir = TempDir::new()?;
        let db = StorageDb::open_and_migrate(dir.path().join("state.db")).await?;
        let gate = AllowAllV1PolicyGate::new(db.clone());

        let ctx = sample_ctx();
        let action1 = PolicyAction::SessionStart {
            kind: SessionKind::Chat,
        };
        let action2 = PolicyAction::ToolCall {
            tool_name: "session.spawn_task".to_owned(),
        };

        assert_eq!(gate.check(&ctx, &action1), PolicyDecision::Allow);
        assert_eq!(gate.check(&ctx, &action2), PolicyDecision::Allow);
        gate.flush().await?;

        let logs = db.audit().list_audit_logs(None, None).await?;
        assert_eq!(logs.len(), 2);

        // Listed newest first.
        assert_eq!(logs[0].action_kind, "policy.tool_call");
        assert_eq!(logs[0].target, "session.spawn_task");
        assert_eq!(logs[0].decision, "allow");
        assert_eq!(logs[0].actor, "bot:bot_main");
        assert_eq!(logs[0].details["context"]["bot_id"], "bot_main");

        assert_eq!(logs[1].action_kind, "policy.session_start");
        assert_eq!(logs[1].target, "chat");
        assert_eq!(logs[1].decision, "allow");
        Ok(())
    }

    #[tokio::test]
    async fn rule_mock_policy_gate_short_circuits_denials_and_audits_all_decisions() -> Result<()> {
        let dir = TempDir::new()?;
        let db = StorageDb::open_and_migrate(dir.path().join("state.db")).await?;

        let gate = RuleMockPolicyGate::new(db.clone())
            .with_rule(|ctx, action| match (&ctx.trigger_provenance, action) {
                (
                    Some(TriggerProvenance::ExternalIntegration {
                        verified_signature: false,
                        ..
                    }),
                    PolicyAction::ExecSpawn { binary, .. },
                ) => Some(PolicyDecision::Deny {
                    reason: format!("unverified integration cannot execute `{binary}`"),
                }),
                _ => None,
            })
            .with_rule(|_, action| match action {
                PolicyAction::SecretLeaseRequest { secret_name, .. }
                    if secret_name == "prod_deploy_key" =>
                {
                    Some(PolicyDecision::RequireUserApproval {
                        prompt: "Approve production deploy key lease?".to_owned(),
                    })
                }
                _ => None,
            });

        let mut ctx = sample_ctx();
        ctx.trigger_provenance = Some(TriggerProvenance::ExternalIntegration {
            connector: "github".to_owned(),
            verified_signature: false,
        });

        let exec = PolicyAction::ExecSpawn {
            binary: "rm".to_owned(),
            cwd: PathBuf::from("/tmp"),
        };
        let err = enforce_policy(&gate, &ctx, &exec).expect_err("exec must be denied");
        assert!(matches!(err, CoreError::PolicyDenied { .. }));

        let lease = PolicyAction::SecretLeaseRequest {
            secret_name: "prod_deploy_key".to_owned(),
            sink_kind: "http_proxy".to_owned(),
        };
        let approval_err =
            enforce_policy(&gate, &ctx, &lease).expect_err("secret lease must require approval");
        assert!(matches!(
            approval_err,
            CoreError::PolicyRequiresApproval { .. }
        ));

        let safe_tool = PolicyAction::ToolCall {
            tool_name: "swarm.list_bots".to_owned(),
        };
        enforce_policy(&gate, &ctx, &safe_tool)?;

        gate.flush().await?;

        let logs = db.audit().list_audit_logs(None, None).await?;
        assert_eq!(logs.len(), 3);
        assert_eq!(logs[0].decision, "allow");
        assert_eq!(logs[1].decision, "require_user_approval");
        assert_eq!(logs[2].decision, "deny");
        Ok(())
    }
}
