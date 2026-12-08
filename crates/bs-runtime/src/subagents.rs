//! Recursive ad-hoc subagents in the production runtime (`T3.5`, `FR-U2`, `SEC-U4`).
//!
//! One [`SubagentManager`] serves the whole node. A subagent runs with the harness, sandbox and
//! workspace of the session turn that started it: the executor reuses the turn's runner and
//! request (inherited sandbox scope), with a fresh prompt, no history, and a principal that
//! names the subagent. Subagents exist only while the session's turn runs: they are cancelled
//! with it, and forgotten when it ends.
//!
//! API harnesses reach the manager directly ([`bs_harnesses::ApiAgentRunner`]); CLI harnesses
//! reach it through the Core MCP tools `subagent.spawn`, `subagent.status` and `subagent.cancel`
//! (see [`mcp_spawn`], [`mcp_status`], [`mcp_cancel`]). Both paths check the nesting depth and
//! `PolicyGate` (`SubagentSpawn`) in [`SubagentManager::spawn_async`].

use crate::runtime::RuntimeShared;
use bs_harnesses::{
    AgentRunner, BoxFuture, CancellationToken, HarnessError, HarnessEvent, SubagentExecutor,
    TurnRequest,
};
use bs_mcp::{
    CallToolResult, McpSessionPrincipal, SubagentCancelParams, SubagentSpawnParams,
    SubagentStatusParams,
};
use bs_proto::{SessionId, WorldSubagent};
use serde_json::json;
use std::sync::{Arc, Weak};
use tokio::sync::mpsc;

/// The running turn of a session: what a subagent of that session runs with.
#[derive(Clone)]
pub(crate) struct ActiveTurn {
    pub runner: Arc<dyn AgentRunner>,
    pub request: TurnRequest,
    /// Cancelled when the turn attempt ends; every subagent token is a child of it.
    pub cancel: CancellationToken,
    /// The turn's event stream into the World Graph.
    pub events_tx: mpsc::Sender<HarnessEvent>,
}

/// Registers the running turn attempt of a session and removes it on drop.
pub(crate) struct ActiveTurnGuard {
    shared: Arc<RuntimeShared>,
    session_id: SessionId,
    cancel: CancellationToken,
}

impl ActiveTurnGuard {
    pub fn register(shared: &Arc<RuntimeShared>, session_id: &SessionId, turn: ActiveTurn) -> Self {
        let cancel = turn.cancel.clone();
        shared
            .active_turns
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert(session_id.clone(), turn);
        Self {
            shared: Arc::clone(shared),
            session_id: session_id.clone(),
            cancel,
        }
    }
}

impl Drop for ActiveTurnGuard {
    fn drop(&mut self) {
        // Drop the registry's event sender first: the turn's event forwarder waits for every
        // sender to close.
        drop(
            self.shared
                .active_turns
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .remove(&self.session_id),
        );
        // Ephemeral subagents never outlive the turn attempt that started them.
        self.cancel.cancel();
        self.shared.subagents.end_session(&self.session_id);
    }
}

fn active_turn(shared: &RuntimeShared, session_id: &SessionId) -> Option<ActiveTurn> {
    shared
        .active_turns
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .get(session_id)
        .cloned()
}

/// Prompt of a subagent run.
fn subagent_prompt(role: &str, prompt: &str) -> String {
    format!(
        "You are an ad-hoc subagent with the role `{role}`. The agent of this session started \
         you for one focused job. Do only this job, then answer with the result: your final \
         answer goes back to that agent, not to the user.\n\n## Job\n{prompt}"
    )
}

/// Revokes a subagent's own Core MCP token when its run ends.
struct SubagentTokenGuard {
    shared: Arc<RuntimeShared>,
    token: String,
}

impl Drop for SubagentTokenGuard {
    fn drop(&mut self) {
        if let Some((server, _)) = self.shared.mcp_server() {
            server.revoke_token(&self.token);
        }
    }
}

/// Production [`SubagentExecutor`]: runs a subagent with its session's running harness.
pub(crate) struct RuntimeSubagentExecutor {
    shared: Weak<RuntimeShared>,
}

impl RuntimeSubagentExecutor {
    pub fn new(shared: Weak<RuntimeShared>) -> Self {
        Self { shared }
    }
}

impl SubagentExecutor for RuntimeSubagentExecutor {
    fn execute<'a>(
        &'a self,
        subagent: &'a WorldSubagent,
        prompt: &'a str,
        events_tx: mpsc::Sender<HarnessEvent>,
        subagent_cancel: CancellationToken,
    ) -> BoxFuture<'a, bs_harnesses::Result<String>> {
        Box::pin(async move {
            let shared = self.shared.upgrade().ok_or_else(|| {
                HarnessError::ToolExecution("Bot Swarm runtime is shutting down".to_owned())
            })?;
            let turn = active_turn(&shared, &subagent.session_id).ok_or_else(|| {
                HarnessError::ToolExecution(format!(
                    "session `{}` has no running turn for subagent `{}`",
                    subagent.session_id, subagent.id
                ))
            })?;

            let mut request = turn.request;
            request.principal.subagent_id = Some(subagent.id.clone());
            request.prompt = subagent_prompt(&subagent.role, prompt);
            request.history.clear();
            request.external_session_id = None;

            // A CLI subagent talks to Core MCP with its own token, so the tools see it as the
            // subagent (nested spawns go under it, and the depth limit holds).
            let _token_guard = match (&request.mcp_token, shared.mcp_server()) {
                (Some(_), Some((server, _))) => {
                    let token = server.register_session_token(request.principal.clone());
                    request.mcp_token = Some(token.clone());
                    Some(SubagentTokenGuard {
                        shared: Arc::clone(&shared),
                        token,
                    })
                }
                _ => None,
            };

            // Only subagent lifecycle and token-usage events reach the session: the subagent's
            // text (streamed or final), tools and CLI session id belong to the subagent.
            let (inner_tx, mut inner_rx) = mpsc::channel::<HarnessEvent>(256);
            let own_id = subagent.id.clone();
            let relay = tokio::spawn(async move {
                while let Some(event) = inner_rx.recv().await {
                    let event = match event {
                        HarnessEvent::SubagentSpawned(mut child) => {
                            // A CLI's own subagents (claude `Task`) hang under this subagent.
                            if child.parent_subagent_id.is_none() {
                                child.parent_subagent_id = Some(own_id.clone());
                            }
                            HarnessEvent::SubagentSpawned(child)
                        }
                        // Lifecycle and token spend only: never the child's text, which
                        // would mix into the session's streamed reply.
                        event @ (HarnessEvent::SubagentUpdated(_)
                        | HarnessEvent::SubagentFinished { .. }
                        | HarnessEvent::TokenUsage { .. }) => event,
                        _ => continue,
                    };
                    let _ = events_tx.send(event).await;
                }
            });

            let outcome = turn
                .runner
                .run_turn(request, inner_tx, subagent_cancel)
                .await;
            let _ = relay.await;
            let outcome = outcome?;
            if outcome.cancelled {
                return Err(HarnessError::Cancelled);
            }
            Ok(outcome.final_message.trim().to_owned())
        })
    }
}

fn fail(msg: impl std::fmt::Display) -> CallToolResult {
    CallToolResult::error(msg.to_string())
}

fn json_result(value: &serde_json::Value) -> Result<CallToolResult, CallToolResult> {
    CallToolResult::json(value).map_err(fail)
}

/// `subagent.spawn` for a Core MCP caller (CLI harnesses).
pub(crate) async fn mcp_spawn(
    shared: &Arc<RuntimeShared>,
    principal: &McpSessionPrincipal,
    params: SubagentSpawnParams,
) -> Result<CallToolResult, CallToolResult> {
    if params.role.trim().is_empty() || params.prompt.trim().is_empty() {
        return Err(fail("`role` and `prompt` must not be empty"));
    }
    let turn = active_turn(shared, &principal.session_id).ok_or_else(|| {
        fail("subagents can only be spawned while this session's turn is running")
    })?;
    let spawned = shared
        .subagents
        .spawn_async(
            principal,
            params.parent_subagent_id,
            params.role,
            params.prompt,
            &turn.cancel,
            turn.events_tx.clone(),
        )
        .await
        .map_err(fail)?;
    let subagent_id = spawned.subagent_id.clone();
    let depth = spawned.depth;
    if !params.wait.unwrap_or(true) {
        return json_result(&json!({
            "subagent_id": subagent_id,
            "depth": depth,
            "state": "acting",
        }));
    }
    match spawned.handle.await {
        Ok(Ok(output)) => json_result(&json!({
            "subagent_id": subagent_id,
            "depth": depth,
            "state": "completed",
            "output": output,
        })),
        Ok(Err(HarnessError::Cancelled)) => {
            Err(fail(format!("subagent `{subagent_id}` was cancelled")))
        }
        Ok(Err(err)) => Err(fail(format!("subagent `{subagent_id}` failed: {err}"))),
        Err(join) => Err(fail(format!("subagent `{subagent_id}` stopped: {join}"))),
    }
}

/// `subagent.status` for a Core MCP caller: only subagents of the caller's own session.
pub(crate) fn mcp_status(
    shared: &RuntimeShared,
    principal: &McpSessionPrincipal,
    params: SubagentStatusParams,
) -> Result<CallToolResult, CallToolResult> {
    let items = shared
        .subagents
        .status_in_session(&principal.session_id, params.subagent_id.as_ref());
    if let Some(id) = &params.subagent_id {
        if items.is_empty() {
            return Err(fail(format!("subagent `{id}` not found in this session")));
        }
    }
    json_result(&json!({ "subagents": items }))
}

/// `subagent.cancel` for a Core MCP caller: only subagents of the caller's own session.
pub(crate) fn mcp_cancel(
    shared: &RuntimeShared,
    principal: &McpSessionPrincipal,
    params: SubagentCancelParams,
) -> Result<CallToolResult, CallToolResult> {
    // A subagent that already ended is not cancelled again: the answer says so.
    let Some(outcome) = shared
        .subagents
        .cancel_in_session(&principal.session_id, &params.subagent_id)
    else {
        return Err(fail(format!(
            "subagent `{}` not found in this session",
            params.subagent_id
        )));
    };
    json_result(&outcome.to_json(&params.subagent_id))
}
