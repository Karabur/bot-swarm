//! Recursive ad-hoc subagent manager (`T3.5`, `FR-U2`, `FR-S1`, `SEC-U4`).

use crate::error::{HarnessError, Result};
use crate::runner::{BoxFuture, CancellationToken, HarnessEvent};
use bs_mcp::McpSessionPrincipal;
use bs_proto::{
    ActivityKind, PolicyAction, PolicyDecision, PolicyGate, SessionId, SessionState, SubagentId,
    WorldSubagent,
};
use serde::Serialize;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;

/// Default maximum recursive nesting depth for ephemeral ad-hoc subagents (`T3.5`).
pub const DEFAULT_MAX_SUBAGENT_DEPTH: u8 = 4;

/// How long a cancelled subagent's executor may take to clean up (for example to kill its CLI
/// process) before the manager stops waiting for it.
const CANCEL_GRACE: Duration = Duration::from_secs(5);

/// Object-safe async execution callback for a spawned ephemeral subagent.
pub trait SubagentExecutor: Send + Sync {
    /// Executes the focused subagent prompt using `subagent_cancel` for cancellation.
    fn execute<'a>(
        &'a self,
        subagent: &'a WorldSubagent,
        prompt: &'a str,
        events_tx: mpsc::Sender<HarnessEvent>,
        subagent_cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<String>>;
}

#[derive(Clone)]
struct SubagentEntry {
    world: WorldSubagent,
    depth: u8,
    cancel: CancellationToken,
    output: Option<String>,
    error: Option<String>,
}

/// Status of one subagent as reported by `subagent.status`.
#[derive(Debug, Clone, Serialize)]
pub struct SubagentSnapshot {
    #[serde(flatten)]
    pub world: WorldSubagent,
    pub depth: u8,
    /// Final answer of its own work, once that work completed (also while it waits for its
    /// subagents).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output: Option<String>,
    /// Failure reason, once its own work failed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// What [`SubagentManager::cancel_in_session`] did with a subagent of the session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SubagentCancel {
    /// The subagent had not finished (it ran, or waited for its subagents); it and every
    /// subagent below it are now cancelled. Holds its state when the cancel was sent; the
    /// state becomes `cancelled` when it and its subagents have stopped.
    Cancelled(SessionState),
    /// The subagent had already ended in this state; nothing was cancelled.
    AlreadyEnded(SessionState),
}

impl SubagentCancel {
    /// The `subagent.cancel` answer for `subagent_id`.
    pub fn to_json(self, subagent_id: &SubagentId) -> serde_json::Value {
        match self {
            Self::Cancelled(state) => serde_json::json!({
                "cancelled": true,
                "subagent_id": subagent_id,
                "state": state,
            }),
            Self::AlreadyEnded(state) => serde_json::json!({
                "cancelled": false,
                "subagent_id": subagent_id,
                "state": state,
                "message": format!("the subagent had already ended ({})", state.as_str()),
            }),
        }
    }
}

/// Handle to a running background subagent returned by [`SubagentManager::spawn_async`].
pub struct SpawnedSubagent {
    pub subagent_id: SubagentId,
    pub depth: u8,
    pub world: WorldSubagent,
    pub cancel: CancellationToken,
    pub handle: JoinHandle<Result<String>>,
}

type Entries = HashMap<SubagentId, SubagentEntry>;

/// `true` when a subagent below `ancestor` (at any depth) has not finished yet.
fn has_live_descendant(entries: &Entries, ancestor: &SubagentId) -> bool {
    entries
        .iter()
        .any(|(id, e)| !e.world.state.is_terminal() && is_strict_descendant(entries, id, ancestor))
}

/// `true` when `candidate` is below `ancestor` in the parent chain (not `ancestor` itself).
fn is_strict_descendant(entries: &Entries, candidate: &SubagentId, ancestor: &SubagentId) -> bool {
    let mut current = entries
        .get(candidate)
        .and_then(|e| e.world.parent_subagent_id.as_ref());
    // Depth is bounded, but guard against a malformed chain anyway.
    for _ in 0..=usize::from(u8::MAX) {
        let Some(id) = current else {
            return false;
        };
        if id == ancestor {
            return true;
        }
        current = entries
            .get(id)
            .and_then(|e| e.world.parent_subagent_id.as_ref());
    }
    false
}

/// Cancels `root` and every subagent below it.
///
/// A child token is already a child of its parent's token, so the parent's token reaches it;
/// the registry walk makes the cascade not depend on how the tokens were made.
fn cancel_tree(entries: &Entries, root: &SubagentId) {
    for (id, entry) in entries {
        if id == root || is_strict_descendant(entries, id, root) {
            entry.cancel.cancel();
        }
    }
}

/// Manages recursive ephemeral subagents with depth limits, `PolicyGate`, and cascading cancellation.
///
/// A subagent is finished (`completed`, `failed` or `cancelled`) only when it and all its
/// subagents are finished. When its own work ends while a subagent below it still runs, it is
/// `waiting_subagents` until they have all finished. Cancelling a subagent cancels all the
/// subagents below it.
pub struct SubagentManager {
    policy_gate: Arc<dyn PolicyGate>,
    executor: Arc<dyn SubagentExecutor>,
    max_depth: u8,
    entries: Arc<Mutex<Entries>>,
    /// Bumped when a subagent finishes or is forgotten; a waiting parent watches it.
    finished: Arc<watch::Sender<u64>>,
}

impl SubagentManager {
    /// Creates a [`SubagentManager`] with `DEFAULT_MAX_SUBAGENT_DEPTH` (`4`).
    pub fn new(policy_gate: Arc<dyn PolicyGate>, executor: Arc<dyn SubagentExecutor>) -> Self {
        Self::with_max_depth(policy_gate, executor, DEFAULT_MAX_SUBAGENT_DEPTH)
    }

    /// Creates a [`SubagentManager`] with an explicit maximum nesting depth.
    pub fn with_max_depth(
        policy_gate: Arc<dyn PolicyGate>,
        executor: Arc<dyn SubagentExecutor>,
        max_depth: u8,
    ) -> Self {
        Self {
            policy_gate,
            executor,
            max_depth,
            entries: Arc::new(Mutex::new(HashMap::new())),
            finished: Arc::new(watch::Sender::new(0)),
        }
    }

    /// Returns the configured maximum subagent nesting depth.
    pub fn max_depth(&self) -> u8 {
        self.max_depth
    }

    /// Spawns an ephemeral subagent in the background and returns its [`SpawnedSubagent`] handle.
    pub async fn spawn_async(
        &self,
        principal: &McpSessionPrincipal,
        parent_subagent_id: Option<SubagentId>,
        role: impl Into<String>,
        prompt: impl Into<String>,
        root_cancel: &CancellationToken,
        events_tx: mpsc::Sender<HarnessEvent>,
    ) -> Result<SpawnedSubagent> {
        let role = role.into();
        let prompt = prompt.into();

        let parent_subagent_id = self.effective_parent(principal, parent_subagent_id)?;
        let (depth, parent_cancel) = match &parent_subagent_id {
            Some(pid) => {
                let guard = self.entries.lock().unwrap_or_else(|e| e.into_inner());
                let parent = guard
                    .get(pid)
                    .filter(|p| p.world.session_id == principal.session_id)
                    .ok_or_else(|| HarnessError::SubagentNotFound(pid.to_string()))?;
                (parent.depth.saturating_add(1), parent.cancel.clone())
            }
            None => (1u8, root_cancel.clone()),
        };

        if depth > self.max_depth {
            return Err(HarnessError::MaxSubagentDepthExceeded {
                depth,
                max_depth: self.max_depth,
            });
        }

        // SEC-U4: Gate subagent spawn through PolicyGate.
        let policy_ctx = principal.to_policy_context();
        let policy_action = PolicyAction::SubagentSpawn {
            depth,
            role: role.clone(),
        };
        match self.policy_gate.check(&policy_ctx, &policy_action) {
            PolicyDecision::Allow => {}
            PolicyDecision::Deny { reason } => return Err(HarnessError::PolicyDenied(reason)),
            PolicyDecision::RequireUserApproval { prompt } => {
                return Err(HarnessError::PolicyDenied(format!(
                    "user approval required: {prompt}"
                )));
            }
        }

        let subagent_id = SubagentId::new_ulid();
        let child_cancel = parent_cancel.child_token();
        let world = WorldSubagent {
            id: subagent_id.clone(),
            session_id: principal.session_id.clone(),
            parent_subagent_id,
            role,
            state: SessionState::Acting,
            activity: ActivityKind::Thinking,
        };

        {
            let mut guard = self.entries.lock().unwrap_or_else(|e| e.into_inner());
            // A finished subagent stays finished: nothing new runs under it. Checked under the
            // same lock as the insert, so the parent cannot finish in between.
            if let Some(pid) = &world.parent_subagent_id {
                match guard.get(pid).map(|p| p.world.state) {
                    None => return Err(HarnessError::SubagentNotFound(pid.to_string())),
                    Some(state) if state.is_terminal() => {
                        return Err(HarnessError::SubagentNotFound(format!(
                            "{pid} (it has already ended: {state})"
                        )));
                    }
                    Some(_) => {}
                }
            }
            guard.insert(
                subagent_id.clone(),
                SubagentEntry {
                    world: world.clone(),
                    depth,
                    cancel: child_cancel.clone(),
                    output: None,
                    error: None,
                },
            );
        }

        let _ = events_tx
            .send(HarnessEvent::SubagentSpawned(world.clone()))
            .await;

        let executor = Arc::clone(&self.executor);
        let entries = Arc::clone(&self.entries);
        let task_world = world.clone();
        let task_id = subagent_id.clone();
        let task_cancel = child_cancel.clone();
        let task_events = events_tx.clone();
        let finished = Arc::clone(&self.finished);

        let handle = tokio::spawn(async move {
            let mut outcome = if task_cancel.is_cancelled() {
                Err(HarnessError::Cancelled)
            } else {
                let mut exec_fut = executor.execute(
                    &task_world,
                    &prompt,
                    task_events.clone(),
                    task_cancel.clone(),
                );
                tokio::select! {
                    biased;
                    _ = task_cancel.cancelled() => {
                        // The executor got the same token: let it stop its work (a CLI child
                        // process is killed, not orphaned) before the future is dropped.
                        let _ = tokio::time::timeout(CANCEL_GRACE, &mut exec_fut).await;
                        Err(HarnessError::Cancelled)
                    }
                    res = &mut exec_fut => res,
                }
            };

            let mut final_state = match &outcome {
                Ok(_) => SessionState::Completed,
                Err(HarnessError::Cancelled) => SessionState::Cancelled,
                Err(_) => SessionState::Failed,
            };

            // Its own work is done. It finishes only when every subagent below it has finished:
            // until then it waits (`waiting_subagents`). Subscribe before the first check, so a
            // subagent that finishes in between still wakes it.
            let mut finished_rx = finished.subscribe();
            let mut waited = false;
            loop {
                let waiting = {
                    let mut guard = entries.lock().unwrap_or_else(|e| e.into_inner());
                    let live_below = has_live_descendant(&guard, &task_id);
                    if !live_below && waited && task_cancel.is_cancelled() {
                        // Cancelled while it waited: its subagents were cancelled with it.
                        final_state = SessionState::Cancelled;
                        outcome = Err(HarnessError::Cancelled);
                    }
                    let Some(entry) = guard.get_mut(&task_id) else {
                        // Forgotten (the turn ended): nothing to wait for or record.
                        break;
                    };
                    entry.world.activity = ActivityKind::Idle;
                    if !waited {
                        // Keep its own answer (or failure) visible while it waits.
                        match &outcome {
                            Ok(text) => entry.output = Some(text.clone()),
                            Err(HarnessError::Cancelled) => {}
                            Err(err) => entry.error = Some(err.to_string()),
                        }
                    }
                    if live_below {
                        let first = entry.world.state != SessionState::WaitingSubagents;
                        entry.world.state = SessionState::WaitingSubagents;
                        first.then(|| entry.world.clone())
                    } else {
                        // Set under the lock that saw no live subagent below it, so none can
                        // start under it before it is final.
                        entry.world.state = final_state;
                        break;
                    }
                };
                if let Some(world) = waiting {
                    let _ = task_events.send(HarnessEvent::SubagentUpdated(world)).await;
                }
                waited = true;
                if finished_rx.changed().await.is_err() {
                    break;
                }
            }
            finished.send_modify(|n| *n = n.wrapping_add(1));

            let _ = task_events
                .send(HarnessEvent::SubagentFinished {
                    subagent_id: task_id,
                    status: final_state,
                })
                .await;

            outcome
        });

        Ok(SpawnedSubagent {
            subagent_id,
            depth,
            world,
            cancel: child_cancel,
            handle,
        })
    }

    /// Spawns a subagent and awaits its completion, returning `(subagent_id, output)`.
    pub async fn spawn_and_await(
        &self,
        principal: &McpSessionPrincipal,
        parent_subagent_id: Option<SubagentId>,
        role: impl Into<String>,
        prompt: impl Into<String>,
        root_cancel: &CancellationToken,
        events_tx: mpsc::Sender<HarnessEvent>,
    ) -> Result<(SubagentId, String)> {
        let spawned = self
            .spawn_async(
                principal,
                parent_subagent_id,
                role,
                prompt,
                root_cancel,
                events_tx,
            )
            .await?;
        let id = spawned.subagent_id;
        let output = spawned.handle.await.map_err(|err| {
            HarnessError::ToolExecution(format!("subagent task panicked: {err}"))
        })??;
        Ok((id, output))
    }

    /// Resolves the parent of a new subagent for `principal`.
    ///
    /// A caller that is itself a subagent always spawns under itself or one of its own
    /// descendants, so it cannot reset the nesting depth by naming a shallower parent (or none).
    fn effective_parent(
        &self,
        principal: &McpSessionPrincipal,
        requested: Option<SubagentId>,
    ) -> Result<Option<SubagentId>> {
        let Some(caller) = principal.subagent_id.clone() else {
            return Ok(requested);
        };
        match requested {
            None => Ok(Some(caller)),
            Some(pid) if self.is_descendant_or_self(&pid, &caller) => Ok(Some(pid)),
            Some(pid) => Err(HarnessError::SubagentNotFound(format!(
                "{pid} (a subagent can only spawn under itself or its own subagents)"
            ))),
        }
    }

    fn is_descendant_or_self(&self, candidate: &SubagentId, ancestor: &SubagentId) -> bool {
        let guard = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        candidate == ancestor || is_strict_descendant(&guard, candidate, ancestor)
    }

    /// Status of one or all subagents of `session_id` (never another session's).
    pub fn status_in_session(
        &self,
        session_id: &SessionId,
        subagent_id: Option<&SubagentId>,
    ) -> Vec<SubagentSnapshot> {
        let guard = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        let mut items: Vec<SubagentSnapshot> = guard
            .iter()
            .filter(|(id, e)| {
                &e.world.session_id == session_id && subagent_id.is_none_or(|want| want == *id)
            })
            .map(|(_, e)| SubagentSnapshot {
                world: e.world.clone(),
                depth: e.depth,
                output: e.output.clone(),
                error: e.error.clone(),
            })
            .collect();
        items.sort_by(|a, b| a.world.id.as_str().cmp(b.world.id.as_str()));
        items
    }

    /// Cancels `subagent_id` and every subagent below it, only if it belongs to `session_id`
    /// and has not finished (it runs, or waits for its subagents). A finished subagent has no
    /// running subagent below it and is not cancelled again.
    ///
    /// Returns `None` when `session_id` has no subagent `subagent_id`.
    pub fn cancel_in_session(
        &self,
        session_id: &SessionId,
        subagent_id: &SubagentId,
    ) -> Option<SubagentCancel> {
        let guard = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        let entry = guard
            .get(subagent_id)
            .filter(|e| &e.world.session_id == session_id)?;
        let state = entry.world.state;
        if state.is_terminal() {
            return Some(SubagentCancel::AlreadyEnded(state));
        }
        cancel_tree(&guard, subagent_id);
        Some(SubagentCancel::Cancelled(state))
    }

    /// Cancels every subagent of `session_id` and forgets them (called when the turn ends).
    pub fn end_session(&self, session_id: &SessionId) {
        {
            let mut guard = self.entries.lock().unwrap_or_else(|e| e.into_inner());
            guard.retain(|_, entry| {
                if &entry.world.session_id == session_id {
                    entry.cancel.cancel();
                    false
                } else {
                    true
                }
            });
        }
        // A parent that waits for a forgotten subagent stops waiting.
        self.finished.send_modify(|n| *n = n.wrapping_add(1));
    }

    /// Returns the current [`WorldSubagent`] snapshot for one or all tracked subagents.
    pub fn status(&self, subagent_id: Option<&SubagentId>) -> Vec<WorldSubagent> {
        let guard = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        match subagent_id {
            Some(id) => guard
                .get(id)
                .map(|e| vec![e.world.clone()])
                .unwrap_or_default(),
            None => guard.values().map(|e| e.world.clone()).collect(),
        }
    }

    /// Cancels `subagent_id` and all nested child subagents via [`CancellationToken`].
    pub fn cancel_subagent(&self, subagent_id: &SubagentId) -> bool {
        let guard = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        if !guard.contains_key(subagent_id) {
            return false;
        }
        cancel_tree(&guard, subagent_id);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bs_proto::{NodeId, PolicyCheckContext, SessionId, SessionKind, TriggerProvenance};

    struct AllowAll;
    impl PolicyGate for AllowAll {
        fn check(&self, _ctx: &PolicyCheckContext, _action: &PolicyAction) -> PolicyDecision {
            PolicyDecision::Allow
        }
    }

    struct Echo;
    impl SubagentExecutor for Echo {
        fn execute<'a>(
            &'a self,
            subagent: &'a WorldSubagent,
            _prompt: &'a str,
            _events_tx: mpsc::Sender<HarnessEvent>,
            _cancel: CancellationToken,
        ) -> BoxFuture<'a, Result<String>> {
            Box::pin(async move { Ok(subagent.role.clone()) })
        }
    }

    fn principal(session_id: &SessionId) -> McpSessionPrincipal {
        McpSessionPrincipal {
            node_id: NodeId::new("node_test"),
            project_id: None,
            bot_id: None,
            session_id: session_id.clone(),
            session_kind: SessionKind::Chat,
            trigger_provenance: TriggerProvenance::UserInteractive,
            subagent_id: None,
            coordinator: false,
        }
    }

    #[tokio::test]
    async fn a_subagent_cannot_reset_its_depth_or_reach_another_session() -> Result<()> {
        let mgr = SubagentManager::new(Arc::new(AllowAll), Arc::new(Echo));
        let session = SessionId::new_ulid();
        let root = principal(&session);
        let cancel = CancellationToken::new();
        let (tx, _rx) = mpsc::channel(64);

        let first = mgr
            .spawn_async(&root, None, "a", "p", &cancel, tx.clone())
            .await?;
        let second = mgr
            .spawn_async(&root, None, "b", "p", &cancel, tx.clone())
            .await?;

        // A call from subagent `first` without a parent nests under `first`.
        let mut as_first = root.clone();
        as_first.subagent_id = Some(first.subagent_id.clone());
        let nested = mgr
            .spawn_async(&as_first, None, "c", "p", &cancel, tx.clone())
            .await?;
        assert_eq!(nested.depth, 2);
        assert_eq!(
            nested.world.parent_subagent_id.as_ref(),
            Some(&first.subagent_id)
        );

        // It cannot name a sibling (shallower or unrelated) as parent.
        let err = mgr
            .spawn_async(
                &as_first,
                Some(second.subagent_id.clone()),
                "d",
                "p",
                &cancel,
                tx.clone(),
            )
            .await
            .err();
        assert!(matches!(err, Some(HarnessError::SubagentNotFound(_))));

        // Another session cannot spawn under, see, or cancel this session's subagents.
        let other_session = SessionId::new_ulid();
        let other = principal(&other_session);
        let err = mgr
            .spawn_async(
                &other,
                Some(first.subagent_id.clone()),
                "e",
                "p",
                &cancel,
                tx.clone(),
            )
            .await
            .err();
        assert!(matches!(err, Some(HarnessError::SubagentNotFound(_))));
        assert!(mgr.status_in_session(&other_session, None).is_empty());
        assert_eq!(
            mgr.cancel_in_session(&other_session, &first.subagent_id),
            None
        );

        assert_eq!(
            first
                .handle
                .await
                .map_err(|e| HarnessError::ToolExecution(e.to_string()))??,
            "a"
        );
        assert_eq!(mgr.status_in_session(&session, None).len(), 3);
        mgr.end_session(&session);
        assert!(mgr.status_in_session(&session, None).is_empty());
        Ok(())
    }

    struct WaitForCancel;
    impl SubagentExecutor for WaitForCancel {
        fn execute<'a>(
            &'a self,
            _subagent: &'a WorldSubagent,
            _prompt: &'a str,
            _events_tx: mpsc::Sender<HarnessEvent>,
            cancel: CancellationToken,
        ) -> BoxFuture<'a, Result<String>> {
            Box::pin(async move {
                cancel.cancelled().await;
                Err(HarnessError::Cancelled)
            })
        }
    }

    #[tokio::test]
    async fn cancel_reports_a_subagent_that_already_ended_and_does_not_cancel_it() -> Result<()> {
        let mgr = SubagentManager::new(Arc::new(AllowAll), Arc::new(Echo));
        let session = SessionId::new_ulid();
        let root = principal(&session);
        let cancel = CancellationToken::new();
        let (tx, _rx) = mpsc::channel(64);

        let done = mgr.spawn_async(&root, None, "a", "p", &cancel, tx).await?;
        done.handle
            .await
            .map_err(|e| HarnessError::ToolExecution(e.to_string()))??;

        let outcome = mgr.cancel_in_session(&session, &done.subagent_id);
        assert_eq!(
            outcome,
            Some(SubagentCancel::AlreadyEnded(SessionState::Completed))
        );
        assert!(!done.cancel.is_cancelled());
        let answer = outcome
            .map(|o| o.to_json(&done.subagent_id))
            .unwrap_or_default();
        assert_eq!(answer["cancelled"], false);
        assert_eq!(answer["subagent_id"], done.subagent_id.as_str());
        assert_eq!(answer["state"], "completed");
        assert_eq!(
            answer["message"],
            "the subagent had already ended (completed)"
        );
        let snapshot = mgr.status_in_session(&session, Some(&done.subagent_id));
        assert_eq!(snapshot[0].world.state, SessionState::Completed);
        assert_eq!(snapshot[0].output.as_deref(), Some("a"));
        Ok(())
    }

    #[tokio::test]
    async fn cancel_stops_a_running_subagent() -> Result<()> {
        let mgr = SubagentManager::new(Arc::new(AllowAll), Arc::new(WaitForCancel));
        let session = SessionId::new_ulid();
        let root = principal(&session);
        let cancel = CancellationToken::new();
        let (tx, _rx) = mpsc::channel(64);

        let running = mgr.spawn_async(&root, None, "a", "p", &cancel, tx).await?;
        let outcome = mgr.cancel_in_session(&session, &running.subagent_id);
        assert_eq!(
            outcome,
            Some(SubagentCancel::Cancelled(SessionState::Acting))
        );
        assert!(running.cancel.is_cancelled());
        let answer = outcome
            .map(|o| o.to_json(&running.subagent_id))
            .unwrap_or_default();
        assert_eq!(answer["cancelled"], true);
        assert_eq!(answer["state"], "acting");

        let res = running
            .handle
            .await
            .map_err(|e| HarnessError::ToolExecution(e.to_string()))?;
        assert!(matches!(res, Err(HarnessError::Cancelled)));
        // Once it stopped, a second cancel says that it had already ended.
        assert_eq!(
            mgr.cancel_in_session(&session, &running.subagent_id),
            Some(SubagentCancel::AlreadyEnded(SessionState::Cancelled))
        );
        Ok(())
    }

    /// Runs each subagent until the test opens the gate of its role, or until it is cancelled.
    /// A role that starts with `fail` fails when its gate opens.
    #[derive(Default)]
    struct Gated {
        gates: Mutex<HashMap<String, Arc<tokio::sync::Notify>>>,
    }

    impl Gated {
        fn gate(&self, role: &str) -> Arc<tokio::sync::Notify> {
            let mut gates = self.gates.lock().unwrap_or_else(|e| e.into_inner());
            Arc::clone(gates.entry(role.to_owned()).or_default())
        }

        fn open(&self, role: &str) {
            self.gate(role).notify_one();
        }
    }

    impl SubagentExecutor for Gated {
        fn execute<'a>(
            &'a self,
            subagent: &'a WorldSubagent,
            _prompt: &'a str,
            _events_tx: mpsc::Sender<HarnessEvent>,
            cancel: CancellationToken,
        ) -> BoxFuture<'a, Result<String>> {
            let gate = self.gate(&subagent.role);
            Box::pin(async move {
                tokio::select! {
                    _ = gate.notified() => {
                        if subagent.role.starts_with("fail") {
                            Err(HarnessError::ToolExecution("boom".to_owned()))
                        } else {
                            Ok(subagent.role.clone())
                        }
                    }
                    _ = cancel.cancelled() => Err(HarnessError::Cancelled),
                }
            })
        }
    }

    const WAIT: Duration = Duration::from_secs(10);

    async fn join(spawned: SpawnedSubagent) -> Result<String> {
        tokio::time::timeout(WAIT, spawned.handle)
            .await
            .map_err(|_| HarnessError::ToolExecution("subagent did not finish".to_owned()))?
            .map_err(|e| HarnessError::ToolExecution(e.to_string()))?
    }

    /// Waits for the `SubagentUpdated` event that puts `id` in `waiting_subagents`.
    async fn wait_for_waiting(
        rx: &mut mpsc::Receiver<HarnessEvent>,
        id: &SubagentId,
    ) -> Result<WorldSubagent> {
        tokio::time::timeout(WAIT, async {
            while let Some(event) = rx.recv().await {
                if let HarnessEvent::SubagentUpdated(world) = event {
                    if &world.id == id {
                        return Ok(world);
                    }
                }
            }
            Err(HarnessError::ToolExecution(
                "event stream closed".to_owned(),
            ))
        })
        .await
        .map_err(|_| HarnessError::ToolExecution("no waiting_subagents update".to_owned()))?
    }

    fn state_of(mgr: &SubagentManager, session: &SessionId, id: &SubagentId) -> SessionState {
        mgr.status_in_session(session, Some(id))
            .first()
            .map_or(SessionState::Queued, |s| s.world.state)
    }

    fn as_subagent(root: &McpSessionPrincipal, id: &SubagentId) -> McpSessionPrincipal {
        let mut principal = root.clone();
        principal.subagent_id = Some(id.clone());
        principal
    }

    #[tokio::test]
    async fn a_parent_waits_for_its_subagents_and_finishes_after_them() -> Result<()> {
        let exec = Arc::new(Gated::default());
        let mgr = SubagentManager::new(Arc::new(AllowAll), exec.clone());
        let session = SessionId::new_ulid();
        let root = principal(&session);
        let cancel = CancellationToken::new();
        let (tx, mut rx) = mpsc::channel(64);

        let parent = mgr
            .spawn_async(&root, None, "parent", "p", &cancel, tx.clone())
            .await?;
        let as_parent = as_subagent(&root, &parent.subagent_id);
        let child = mgr
            .spawn_async(&as_parent, None, "child", "p", &cancel, tx.clone())
            .await?;
        let as_child = as_subagent(&root, &child.subagent_id);
        let grandchild = mgr
            .spawn_async(&as_child, None, "fail-grandchild", "p", &cancel, tx.clone())
            .await?;

        // The parent's own work ends while its subagents run: it waits.
        exec.open("parent");
        let world = wait_for_waiting(&mut rx, &parent.subagent_id).await?;
        assert_eq!(world.state, SessionState::WaitingSubagents);
        assert_eq!(world.activity, ActivityKind::Idle);
        let snapshot = mgr.status_in_session(&session, Some(&parent.subagent_id));
        assert_eq!(snapshot[0].world.state, SessionState::WaitingSubagents);
        assert_eq!(snapshot[0].output.as_deref(), Some("parent"));
        assert!(!parent.handle.is_finished());

        // The child's own work ends, but its grandchild still runs: both wait.
        exec.open("child");
        wait_for_waiting(&mut rx, &child.subagent_id).await?;
        assert_eq!(
            state_of(&mgr, &session, &parent.subagent_id),
            SessionState::WaitingSubagents
        );

        // A failed grandchild does not fail its ancestors; they finish after it.
        exec.open("fail-grandchild");
        assert!(matches!(
            join(grandchild).await,
            Err(HarnessError::ToolExecution(_))
        ));
        let parent_id = parent.subagent_id.clone();
        assert_eq!(join(child).await?, "child");
        assert_eq!(join(parent).await?, "parent");
        assert_eq!(
            state_of(&mgr, &session, &parent_id),
            SessionState::Completed
        );

        // A finished subagent stays finished: nothing new starts under it.
        let err = mgr
            .spawn_async(&as_parent, None, "late", "p", &cancel, tx.clone())
            .await
            .err();
        assert!(matches!(err, Some(HarnessError::SubagentNotFound(_))));
        Ok(())
    }

    #[tokio::test]
    async fn cancelling_a_running_parent_cancels_every_subagent_below_it() -> Result<()> {
        let exec = Arc::new(Gated::default());
        let mgr = SubagentManager::new(Arc::new(AllowAll), exec.clone());
        let session = SessionId::new_ulid();
        let root = principal(&session);
        let cancel = CancellationToken::new();
        let (tx, _rx) = mpsc::channel(64);

        let parent = mgr
            .spawn_async(&root, None, "parent", "p", &cancel, tx.clone())
            .await?;
        let child = mgr
            .spawn_async(
                &as_subagent(&root, &parent.subagent_id),
                None,
                "child",
                "p",
                &cancel,
                tx.clone(),
            )
            .await?;
        let grandchild = mgr
            .spawn_async(
                &as_subagent(&root, &child.subagent_id),
                None,
                "grandchild",
                "p",
                &cancel,
                tx.clone(),
            )
            .await?;
        let sibling = mgr
            .spawn_async(&root, None, "sibling", "p", &cancel, tx.clone())
            .await?;

        assert_eq!(
            mgr.cancel_in_session(&session, &parent.subagent_id),
            Some(SubagentCancel::Cancelled(SessionState::Acting))
        );
        let ids = [
            parent.subagent_id.clone(),
            child.subagent_id.clone(),
            grandchild.subagent_id.clone(),
        ];
        for spawned in [grandchild, child, parent] {
            assert!(matches!(join(spawned).await, Err(HarnessError::Cancelled)));
        }
        for id in &ids {
            assert_eq!(state_of(&mgr, &session, id), SessionState::Cancelled);
        }
        // A subagent outside the cancelled tree keeps running.
        assert!(!sibling.cancel.is_cancelled());
        exec.open("sibling");
        assert_eq!(join(sibling).await?, "sibling");
        Ok(())
    }

    #[tokio::test]
    async fn cancelling_a_waiting_parent_cancels_its_subagents_and_ends_it_cancelled() -> Result<()>
    {
        let exec = Arc::new(Gated::default());
        let mgr = SubagentManager::new(Arc::new(AllowAll), exec.clone());
        let session = SessionId::new_ulid();
        let root = principal(&session);
        let cancel = CancellationToken::new();
        let (tx, mut rx) = mpsc::channel(64);

        let parent = mgr
            .spawn_async(&root, None, "parent", "p", &cancel, tx.clone())
            .await?;
        let child = mgr
            .spawn_async(
                &as_subagent(&root, &parent.subagent_id),
                None,
                "child",
                "p",
                &cancel,
                tx.clone(),
            )
            .await?;
        exec.open("parent");
        wait_for_waiting(&mut rx, &parent.subagent_id).await?;

        let outcome = mgr.cancel_in_session(&session, &parent.subagent_id);
        assert_eq!(
            outcome,
            Some(SubagentCancel::Cancelled(SessionState::WaitingSubagents))
        );
        let answer = outcome
            .map(|o| o.to_json(&parent.subagent_id))
            .unwrap_or_default();
        assert_eq!(answer["cancelled"], true);
        assert_eq!(answer["state"], "waiting_subagents");

        let child_id = child.subagent_id.clone();
        let parent_id = parent.subagent_id.clone();
        assert!(matches!(join(child).await, Err(HarnessError::Cancelled)));
        assert!(matches!(join(parent).await, Err(HarnessError::Cancelled)));
        assert_eq!(state_of(&mgr, &session, &child_id), SessionState::Cancelled);
        let snapshot = mgr.status_in_session(&session, Some(&parent_id));
        assert_eq!(snapshot[0].world.state, SessionState::Cancelled);
        // Its own answer stays visible.
        assert_eq!(snapshot[0].output.as_deref(), Some("parent"));
        assert_eq!(
            mgr.cancel_in_session(&session, &parent_id),
            Some(SubagentCancel::AlreadyEnded(SessionState::Cancelled))
        );
        Ok(())
    }

    #[tokio::test]
    async fn the_end_of_the_turn_releases_a_waiting_parent() -> Result<()> {
        let exec = Arc::new(Gated::default());
        let mgr = SubagentManager::new(Arc::new(AllowAll), exec.clone());
        let session = SessionId::new_ulid();
        let root = principal(&session);
        let cancel = CancellationToken::new();
        let (tx, mut rx) = mpsc::channel(64);

        let parent = mgr
            .spawn_async(&root, None, "parent", "p", &cancel, tx.clone())
            .await?;
        let child = mgr
            .spawn_async(
                &as_subagent(&root, &parent.subagent_id),
                None,
                "child",
                "p",
                &cancel,
                tx.clone(),
            )
            .await?;
        exec.open("parent");
        wait_for_waiting(&mut rx, &parent.subagent_id).await?;

        mgr.end_session(&session);
        assert!(matches!(join(child).await, Err(HarnessError::Cancelled)));
        assert!(matches!(join(parent).await, Err(HarnessError::Cancelled)));
        assert!(mgr.status_in_session(&session, None).is_empty());
        Ok(())
    }
}
