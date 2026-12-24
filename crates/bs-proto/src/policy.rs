//! Pre-wired `PolicyGate` trait, check context, action variants, and decision types (`SEC-U4`, `RES-1`).

use crate::ids::{BotId, NodeId, ProjectId, SessionId};
use crate::world::SessionKind;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// Provenance explaining what initiated the session or action under policy review.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TriggerProvenance {
    /// Initiated directly by an interactive human user.
    UserInteractive,
    /// Initiated by a scheduled cron or interval timer trigger.
    Timer,
    /// Initiated by a local OS or filesystem environment event.
    LocalEnvironment,
    /// Initiated by an external connector webhook, socket, or poller.
    ExternalIntegration {
        connector: String,
        verified_signature: bool,
    },
}

/// Execution context supplied to every [`PolicyGate::check`] invocation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PolicyCheckContext {
    pub node_id: NodeId,
    #[serde(default)]
    pub project_id: Option<ProjectId>,
    #[serde(default)]
    pub bot_id: Option<BotId>,
    #[serde(default)]
    pub session_id: Option<SessionId>,
    #[serde(default)]
    pub session_kind: Option<SessionKind>,
    #[serde(default)]
    pub trigger_provenance: Option<TriggerProvenance>,
}

/// Sensitive runtime operation gated by [`PolicyGate`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum PolicyAction {
    TriggerFire {
        trigger_summary: String,
    },
    SessionStart {
        kind: SessionKind,
    },
    SubagentSpawn {
        depth: u8,
        role: String,
    },
    ToolCall {
        tool_name: String,
    },
    ContextAccess {
        mount_kind: String,
        write: bool,
        target: String,
    },
    ExecSpawn {
        binary: String,
        cwd: PathBuf,
    },
    GroupChatRoute {
        channel_id: String,
        consecutive_bot_turns: u32,
    },
    SecretLeaseRequest {
        secret_name: String,
        sink_kind: String,
    },
    BrowserNavigate {
        profile_id: String,
        url: String,
    },
    BrowserFillSecret {
        secret_id: String,
        provider_id: String,
        origin: String,
    },
    BrowserTakeoverRequest {
        profile_id: String,
        reason: String,
    },
    McpServerCall {
        server_id: String,
        server_name: String,
        action_kind: String,
        action_name: String,
    },
    McpServerManage {
        operation: String,
        server_name: String,
        scope: String,
    },
}

/// Outcome returned by [`PolicyGate::check`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "decision", rename_all = "snake_case")]
pub enum PolicyDecision {
    Allow,
    Deny { reason: String },
    RequireUserApproval { prompt: String },
}

impl PolicyDecision {
    /// Returns `true` only when the action is unconditionally permitted.
    pub fn is_allowed(&self) -> bool {
        matches!(self, Self::Allow)
    }
}

/// Synchronous, object-safe policy evaluation seam enforced before sensitive actions.
pub trait PolicyGate: Send + Sync {
    /// Evaluates whether `action` is permitted under `ctx`.
    fn check(&self, ctx: &PolicyCheckContext, action: &PolicyAction) -> PolicyDecision;
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::Result;
    use std::sync::Arc;

    struct TestDenyExecGate;

    impl PolicyGate for TestDenyExecGate {
        fn check(&self, ctx: &PolicyCheckContext, action: &PolicyAction) -> PolicyDecision {
            match (&ctx.trigger_provenance, action) {
                (
                    Some(TriggerProvenance::ExternalIntegration {
                        verified_signature: false,
                        ..
                    }),
                    PolicyAction::ExecSpawn { binary, .. },
                ) => PolicyDecision::Deny {
                    reason: format!("unverified integration cannot exec `{binary}`"),
                },
                _ => PolicyDecision::Allow,
            }
        }
    }

    #[test]
    fn policy_gate_trait_is_object_safe_and_round_trips_json() -> Result<()> {
        let gate: Arc<dyn PolicyGate> = Arc::new(TestDenyExecGate);

        let ctx = PolicyCheckContext {
            node_id: NodeId::new("node_local"),
            project_id: Some(ProjectId::new("proj_acme")),
            bot_id: Some(BotId::new("bot_main")),
            session_id: Some(SessionId::new("sess_01j9x9a1b2c3d4e5f6g7h8j9k0")),
            session_kind: Some(SessionKind::Automation),
            trigger_provenance: Some(TriggerProvenance::ExternalIntegration {
                connector: "github".to_owned(),
                verified_signature: false,
            }),
        };

        let exec_action = PolicyAction::ExecSpawn {
            binary: "sh".to_owned(),
            cwd: PathBuf::from("/tmp/worktree"),
        };

        let decision = gate.check(&ctx, &exec_action);
        assert!(!decision.is_allowed());
        assert_eq!(
            decision,
            PolicyDecision::Deny {
                reason: "unverified integration cannot exec `sh`".to_owned(),
            }
        );

        let ctx_json = serde_json::to_string(&ctx)?;
        assert_eq!(serde_json::from_str::<PolicyCheckContext>(&ctx_json)?, ctx);

        let action_json = serde_json::to_string(&exec_action)?;
        assert_eq!(
            serde_json::from_str::<PolicyAction>(&action_json)?,
            exec_action
        );

        let decision_json = serde_json::to_string(&decision)?;
        assert_eq!(
            serde_json::from_str::<PolicyDecision>(&decision_json)?,
            decision
        );

        let all_actions = [
            PolicyAction::TriggerFire {
                trigger_summary: "cron 0 9 * * 1-5".to_owned(),
            },
            PolicyAction::SessionStart {
                kind: SessionKind::Chat,
            },
            PolicyAction::SubagentSpawn {
                depth: 2,
                role: "researcher".to_owned(),
            },
            PolicyAction::ToolCall {
                tool_name: "session.spawn_task".to_owned(),
            },
            PolicyAction::ContextAccess {
                mount_kind: "ssh_dir".to_owned(),
                write: false,
                target: "/srv/billing".to_owned(),
            },
            exec_action,
            PolicyAction::GroupChatRoute {
                channel_id: "chan_general".to_owned(),
                consecutive_bot_turns: 3,
            },
            PolicyAction::SecretLeaseRequest {
                secret_name: "linear_token".to_owned(),
                sink_kind: "http_proxy".to_owned(),
            },
        ];

        for action in all_actions {
            let json = serde_json::to_string(&action)?;
            let round_trip: PolicyAction = serde_json::from_str(&json)?;
            assert_eq!(round_trip, action);
        }

        let approval = PolicyDecision::RequireUserApproval {
            prompt: "Allow write to prod?".to_owned(),
        };
        assert!(!approval.is_allowed());
        assert!(PolicyDecision::Allow.is_allowed());
        Ok(())
    }
}
