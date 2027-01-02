//! Live Semantic World Graph store and delta broadcaster (`T3.1`, `FR-S1`).

use crate::error::Result;
use bs_proto::{
    harness_provider_id, ActivityKind, BotId, BotState, ChangeReqId, DagStepView, FlowEdge, NodeId,
    ProjectId, SessionId, SessionKind, SessionOutputChannel, SessionState, SubagentId, TokenUsage,
    WorldBot, WorldDelta, WorldEntity, WorldEntityKind, WorldNode, WorldProject, WorldSession,
    WorldSnapshot, WorldSubagent,
};
use bs_storage::{StorageDb, StoredTrustStatus};
use chrono::Utc;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::RwLock;
use tokio::sync::broadcast;

/// Maximum number of recent [`FlowEdge`] events retained in [`WorldHub`].
pub const MAX_RECENT_FLOWS: usize = 500;

/// Maximum number of terminal (`Completed`, `Failed`, `Cancelled`) sessions kept in the live
/// graph. Older terminal sessions are dropped from the graph (with an `EntityRemoved` delta);
/// they stay in storage. Running and waiting sessions are never dropped (review-3 R10).
pub const MAX_RECENT_TERMINAL_SESSIONS: usize = 200;

/// Broadcast channel capacity for live [`WorldDelta`] subscribers.
pub const WORLD_DELTA_CHANNEL_CAPACITY: usize = 2048;

/// A Bot scope: `(project_id, bot_id)`, the same key the `bots` map uses.
type ScopeKey = (Option<ProjectId>, BotId);

/// Incremental rollup of the sessions of one Bot scope, so a session update does not rescan
/// every session (review-3 R10).
#[derive(Debug, Default)]
struct ScopeAgg {
    needs_input: usize,
    error: usize,
    working: usize,
    /// Sessions that set the Bot's activity, keyed so the last entry wins:
    /// `(state priority, updated_at_ms, session id)`.
    active: BTreeMap<(u8, u64, SessionId), ActivityKind>,
}

impl ScopeAgg {
    fn is_empty(&self) -> bool {
        self.needs_input == 0 && self.error == 0 && self.working == 0 && self.active.is_empty()
    }

    fn apply(&mut self, session: &WorldSession, add: bool) {
        let counter = match session_state_to_bot_state(session.state) {
            BotState::NeedsInput => Some(&mut self.needs_input),
            BotState::Error => Some(&mut self.error),
            BotState::Working => Some(&mut self.working),
            BotState::Idle | BotState::Paused | BotState::PendingConfigTrust => None,
        };
        if let Some(counter) = counter {
            if add {
                *counter += 1;
            } else {
                *counter = counter.saturating_sub(1);
            }
        }
        if is_activity_state(session.state) {
            let key = (
                state_priority(session.state),
                session.updated_at_ms,
                session.id.clone(),
            );
            if add {
                self.active.insert(key, session.activity);
            } else {
                self.active.remove(&key);
            }
        }
    }

    fn rollup(&self) -> (BotState, ActivityKind) {
        let state = if self.needs_input > 0 {
            BotState::NeedsInput
        } else if self.error > 0 {
            BotState::Error
        } else if self.working > 0 {
            BotState::Working
        } else {
            BotState::Idle
        };
        let activity = self
            .active
            .last_key_value()
            .map(|(_, activity)| *activity)
            .unwrap_or(ActivityKind::Idle);
        (state, activity)
    }
}

#[derive(Debug, Default)]
struct WorldState {
    nodes: BTreeMap<NodeId, WorldNode>,
    projects: BTreeMap<ProjectId, WorldProject>,
    bots: BTreeMap<ScopeKey, WorldBot>,
    sessions: BTreeMap<SessionId, WorldSession>,
    subagents: BTreeMap<SubagentId, WorldSubagent>,
    recent_flows: VecDeque<FlowEdge>,
    /// Session rollups per `(session.project_id, session.bot_id)`.
    scope_aggs: BTreeMap<ScopeKey, ScopeAgg>,
    /// Terminal sessions in the graph, oldest first; capped at
    /// [`MAX_RECENT_TERMINAL_SESSIONS`].
    recent_terminal: VecDeque<SessionId>,
    /// Global Bots attached to each local Project with a trusted `project.toml` (its
    /// `project.settings.toml` `bots`).
    attachments: BTreeMap<ProjectId, BTreeSet<BotId>>,
}

impl WorldState {
    /// Inserts or replaces a session and keeps the scope rollups in step.
    fn put_session(&mut self, session: WorldSession) {
        if let Some(old) = self.sessions.remove(&session.id) {
            self.unindex(&old);
        }
        self.index(&session);
        self.sessions.insert(session.id.clone(), session);
    }

    /// Removes a session and its rollup contribution.
    fn take_session(&mut self, session_id: &SessionId) -> Option<WorldSession> {
        let removed = self.sessions.remove(session_id)?;
        self.unindex(&removed);
        self.recent_terminal.retain(|id| id != session_id);
        Some(removed)
    }

    fn index(&mut self, session: &WorldSession) {
        if let Some(bot_id) = &session.bot_id {
            self.scope_aggs
                .entry((session.project_id.clone(), bot_id.clone()))
                .or_default()
                .apply(session, true);
        }
    }

    fn unindex(&mut self, session: &WorldSession) {
        if let Some(bot_id) = &session.bot_id {
            let key = (session.project_id.clone(), bot_id.clone());
            if let Some(agg) = self.scope_aggs.get_mut(&key) {
                agg.apply(session, false);
                if agg.is_empty() {
                    self.scope_aggs.remove(&key);
                }
            }
        }
    }

    fn scope_rollup(&self, key: &ScopeKey) -> (BotState, ActivityKind) {
        self.scope_aggs
            .get(key)
            .map(ScopeAgg::rollup)
            .unwrap_or((BotState::Idle, ActivityKind::Idle))
    }

    /// Rollup of the Bot stored under `key`. A global Bot (`key.0 == None`) works in many
    /// Projects, so its rollup covers its sessions everywhere except in Projects that have a
    /// Project-scoped Bot of the same id.
    fn bot_rollup(&self, key: &ScopeKey) -> (BotState, ActivityKind) {
        if key.0.is_some() {
            return self.scope_rollup(key);
        }
        let mut merged = ScopeAgg::default();
        for ((project, bot), agg) in &self.scope_aggs {
            if bot != &key.1
                || (project.is_some() && self.bots.contains_key(&(project.clone(), bot.clone())))
            {
                continue;
            }
            merged.needs_input += agg.needs_input;
            merged.error += agg.error;
            merged.working += agg.working;
            merged
                .active
                .extend(agg.active.iter().map(|(k, v)| (k.clone(), *v)));
        }
        merged.rollup()
    }

    /// Projects of a local Bot: its own scope, or the Projects that list it in `bots`.
    fn project_ids_for(&self, bot: &WorldBot) -> Vec<ProjectId> {
        match &bot.project_id {
            Some(scope) => vec![scope.clone()],
            None => self
                .attachments
                .iter()
                .filter(|(_, bots)| bots.contains(&bot.id))
                .map(|(project, _)| project.clone())
                .collect(),
        }
    }

    /// Records whether a session is terminal. Returns the terminal sessions that fall out of
    /// the bounded recent list.
    fn track_terminal(&mut self, session_id: &SessionId, terminal: bool) -> Vec<SessionId> {
        self.recent_terminal.retain(|id| id != session_id);
        if !terminal {
            return Vec::new();
        }
        self.recent_terminal.push_back(session_id.clone());
        let mut evicted = Vec::new();
        while self.recent_terminal.len() > MAX_RECENT_TERMINAL_SESSIONS {
            if let Some(oldest) = self.recent_terminal.pop_front() {
                evicted.push(oldest);
            }
        }
        evicted
    }
}

/// In-memory Semantic World Graph store with storage hydration, snapshot synthesis,
/// and ordered [`WorldDelta`] broadcasting (`FR-S1`).
#[derive(Debug)]
pub struct WorldHub {
    local_node_id: NodeId,
    state: RwLock<WorldState>,
    deltas_tx: broadcast::Sender<WorldDelta>,
}

impl WorldHub {
    /// Creates a new [`WorldHub`] seeded with the local host [`WorldNode`].
    pub fn new(local_node: WorldNode) -> Self {
        let local_node_id = local_node.id.clone();
        let mut initial = WorldState::default();
        initial.nodes.insert(local_node_id.clone(), local_node);
        let (deltas_tx, _) = broadcast::channel(WORLD_DELTA_CHANNEL_CAPACITY);
        Self {
            local_node_id,
            state: RwLock::new(initial),
            deltas_tx,
        }
    }

    /// Convenience constructor creating a default local [`WorldNode`] for `node_id`.
    pub fn with_local_node_id(node_id: NodeId) -> Self {
        let local_node = WorldNode {
            id: node_id.clone(),
            name: node_id.as_str().to_owned(),
            online: true,
            os: std::env::consts::OS.to_owned(),
            is_local: true,
            last_seen_ms: Some(now_ms_u64()),
        };
        Self::new(local_node)
    }

    /// Returns the local [`NodeId`] associated with this hub.
    pub fn local_node_id(&self) -> &NodeId {
        &self.local_node_id
    }

    /// Hydrates projects, persistent bots, and persisted sessions from [`StorageDb`].
    ///
    /// Every non-terminal session is loaded; of the terminal ones only the newest
    /// [`MAX_RECENT_TERMINAL_SESSIONS`] are (review-3 R10).
    pub async fn hydrate_from_storage(&self, db: &StorageDb) -> Result<()> {
        let projects = db.projects().list_projects().await?;
        let bots = db.bots().list_all_bots().await?;
        let sessions = db.sessions().list_sessions(None, None).await?;
        let mut usage_totals = db.token_usage().session_totals().await?;

        let (mut terminal, live): (Vec<_>, Vec<_>) =
            sessions.into_iter().partition(|s| s.state.is_terminal());
        terminal.sort_by(|a, b| {
            (a.updated_at_ms, &a.session_id).cmp(&(b.updated_at_ms, &b.session_id))
        });
        let skip = terminal.len().saturating_sub(MAX_RECENT_TERMINAL_SESSIONS);
        let terminal: Vec<_> = terminal.into_iter().skip(skip).collect();

        let mut guard = self
            .state
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());

        guard.projects.clear();
        guard.attachments.clear();
        for rec in projects {
            if rec.trust_status == StoredTrustStatus::Trusted {
                guard.attachments.insert(
                    rec.project_id.clone(),
                    rec.manifest.bots.iter().cloned().collect(),
                );
            }
            let proj = WorldProject {
                id: rec.project_id.clone(),
                name: rec.name,
                node_id: self.local_node_id.clone(),
                anchor_path: Some(rec.anchor_path),
                pending_config_trust: rec.trust_status != StoredTrustStatus::Trusted,
                icon: rec.manifest.icon,
            };
            guard.projects.insert(rec.project_id, proj);
        }

        guard.bots.clear();
        // What each Bot runs now: the best guess for a session until its next turn starts.
        let mut bot_harnesses: BTreeMap<ScopeKey, String> = BTreeMap::new();
        for rec in bots {
            if let Some(provider) = harness_provider_id(&rec.manifest.harness) {
                bot_harnesses.insert((rec.scope_project_id.clone(), rec.bot_id.clone()), provider);
            }
            let base_state = if rec.trust_status != StoredTrustStatus::Trusted {
                BotState::PendingConfigTrust
            } else if rec.paused {
                BotState::Paused
            } else {
                BotState::Idle
            };
            let bot = WorldBot {
                id: rec.bot_id.clone(),
                node_id: self.local_node_id.clone(),
                project_id: rec.scope_project_id.clone(),
                name: rec.manifest.name,
                role: rec.manifest.role,
                state: base_state,
                activity: ActivityKind::Idle,
                paused: rec.paused,
                project_ids: Vec::new(),
                coordinator: rec.manifest.coordinator,
            };
            let mut bot = bot;
            bot.project_ids = guard.project_ids_for(&bot);
            guard.bots.insert((rec.scope_project_id, rec.bot_id), bot);
        }

        guard.sessions.clear();
        guard.scope_aggs.clear();
        guard.recent_terminal.clear();
        for rec in live.into_iter().chain(terminal) {
            let activity = default_activity_for_session(rec.kind, rec.state);
            let terminal = rec.state.is_terminal();
            let harness = rec
                .bot_id
                .as_ref()
                .and_then(|bot_id| find_bot_key(&guard.bots, rec.project_id.as_ref(), bot_id))
                .and_then(|key| bot_harnesses.get(&key).cloned());
            let sess = WorldSession {
                id: rec.session_id.clone(),
                kind: rec.kind,
                node_id: self.local_node_id.clone(),
                project_id: rec.project_id,
                bot_id: rec.bot_id,
                origin_session_id: rec.origin_session_id,
                title: rec.title,
                state: rec.state,
                activity,
                worktree_branch: rec.worktree_branch,
                harness,
                progress: None,
                complexity: None,
                dag_steps: Vec::new(),
                token_usage: usage_totals.remove(&rec.session_id),
                created_at_ms: rec.created_at_ms.max(0) as u64,
                updated_at_ms: rec.updated_at_ms.max(0) as u64,
            };
            guard.put_session(sess);
            if terminal {
                guard.recent_terminal.push_back(rec.session_id);
            }
        }

        // Recompute aggregate state and activity for hydrated bots.
        let bot_keys: Vec<ScopeKey> = guard.bots.keys().cloned().collect();
        for key in bot_keys {
            let (agg_state, agg_activity) = guard.bot_rollup(&key);
            if let Some(bot) = guard.bots.get_mut(&key) {
                bot.state = resolve_bot_state(bot.state, bot.paused, agg_state);
                bot.activity = agg_activity;
            }
        }

        Ok(())
    }

    /// Returns a point-in-time [`WorldSnapshot`].
    ///
    /// For any standalone session where `bot_id.is_none()`, synthesizes an ephemeral contractor
    /// [`WorldBot`] (`role = Some("ephemeral_contractor")`) in the snapshot so spatial skins
    /// never encounter dangling sessions.
    pub fn snapshot(&self) -> WorldSnapshot {
        let guard = self
            .state
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        build_snapshot(&guard)
    }

    /// Atomically captures a [`WorldSnapshot`] and opens a live [`broadcast::Receiver<WorldDelta>`]
    /// under the state lock so no deltas are missed between snapshot and subscription.
    pub fn snapshot_and_subscribe(&self) -> (WorldSnapshot, broadcast::Receiver<WorldDelta>) {
        let guard = self
            .state
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let rx = self.deltas_tx.subscribe();
        (build_snapshot(&guard), rx)
    }

    /// Subscribes to live [`WorldDelta`] events (buffer capacity `2048`).
    pub fn subscribe(&self) -> broadcast::Receiver<WorldDelta> {
        self.deltas_tx.subscribe()
    }

    /// Inserts or updates a [`WorldNode`] and broadcasts `EntityUpserted`.
    pub fn upsert_node(&self, node: WorldNode) {
        let mut guard = self
            .state
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.nodes.insert(node.id.clone(), node.clone());
        let _ = self.deltas_tx.send(WorldDelta::EntityUpserted {
            entity: WorldEntity::Node(node),
        });
    }

    /// Inserts or updates a [`WorldProject`] and broadcasts `EntityUpserted`.
    pub fn upsert_project(&self, project: WorldProject) {
        let mut guard = self
            .state
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.projects.insert(project.id.clone(), project.clone());
        let _ = self.deltas_tx.send(WorldDelta::EntityUpserted {
            entity: WorldEntity::Project(project),
        });
    }

    /// Removes a [`WorldProject`], its sessions (and their subagents), any Project-scoped Bots,
    /// and its Bot attachments from the live World Graph, broadcasting `EntityRemoved` / updated
    /// Bot `EntityUpserted` deltas. Returns `true` if the Project existed in the graph.
    pub fn remove_project(&self, project_id: &ProjectId) -> bool {
        let mut guard = self
            .state
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let existed = guard.projects.remove(project_id).is_some();
        guard.attachments.remove(project_id);

        // Remove all sessions belonging to this Project (and their child subagents).
        let session_ids: Vec<SessionId> = guard
            .sessions
            .values()
            .filter(|s| s.project_id.as_ref() == Some(project_id))
            .map(|s| s.id.clone())
            .collect();
        for sid in session_ids {
            self.remove_session_locked(&mut guard, &sid);
        }

        // Remove any Project-scoped Bots owned exclusively by this Project.
        let scoped_bot_keys: Vec<ScopeKey> = guard
            .bots
            .keys()
            .filter(|(scope, _)| scope.as_ref() == Some(project_id))
            .cloned()
            .collect();
        for key in scoped_bot_keys {
            if let Some(removed_bot) = guard.bots.remove(&key) {
                let _ = self.deltas_tx.send(WorldDelta::EntityRemoved {
                    entity_kind: WorldEntityKind::Bot,
                    id: removed_bot.id.as_str().to_owned(),
                });
            }
        }

        // Refresh `project_ids` on remaining local Bots (e.g. global Bots that were attached).
        let local_keys: Vec<ScopeKey> = guard
            .bots
            .iter()
            .filter(|(_, b)| b.node_id == self.local_node_id)
            .map(|(k, _)| k.clone())
            .collect();
        for key in local_keys {
            let Some(bot) = guard.bots.get(&key) else {
                continue;
            };
            let project_ids = guard.project_ids_for(bot);
            if let Some(bot) = guard.bots.get_mut(&key) {
                if bot.project_ids != project_ids {
                    bot.project_ids = project_ids;
                    let _ = self.deltas_tx.send(WorldDelta::EntityUpserted {
                        entity: WorldEntity::Bot(bot.clone()),
                    });
                }
            }
        }

        if existed {
            let _ = self.deltas_tx.send(WorldDelta::EntityRemoved {
                entity_kind: WorldEntityKind::Project,
                id: project_id.as_str().to_owned(),
            });
        }
        existed
    }

    /// Inserts or updates a [`WorldBot`] and broadcasts `EntityUpserted`.
    ///
    /// For a Bot of this node, `project_ids` is set from the attached Projects (see
    /// [`Self::set_project_bots`]); a remote Bot keeps what its node sent.
    pub fn upsert_bot(&self, mut bot: WorldBot) {
        let mut guard = self
            .state
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if bot.node_id == self.local_node_id {
            bot.project_ids = guard.project_ids_for(&bot);
        }
        guard
            .bots
            .insert((bot.project_id.clone(), bot.id.clone()), bot.clone());
        let _ = self.deltas_tx.send(WorldDelta::EntityUpserted {
            entity: WorldEntity::Bot(bot),
        });
    }

    /// Sets the global Bots attached to a local Project (its `project.settings.toml` `bots`; empty
    /// when the Project is not trusted or is gone) and broadcasts every Bot whose
    /// `project_ids` changed.
    pub fn set_project_bots(&self, project_id: &ProjectId, bots: &[BotId]) {
        let mut guard = self
            .state
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let next: BTreeSet<BotId> = bots.iter().cloned().collect();
        if next.is_empty() {
            guard.attachments.remove(project_id);
        } else {
            guard.attachments.insert(project_id.clone(), next);
        }
        let keys: Vec<ScopeKey> = guard
            .bots
            .iter()
            .filter(|(_, b)| b.node_id == self.local_node_id)
            .map(|(k, _)| k.clone())
            .collect();
        for key in keys {
            let Some(bot) = guard.bots.get(&key) else {
                continue;
            };
            let project_ids = guard.project_ids_for(bot);
            if let Some(bot) = guard.bots.get_mut(&key) {
                if bot.project_ids != project_ids {
                    bot.project_ids = project_ids;
                    let _ = self.deltas_tx.send(WorldDelta::EntityUpserted {
                        entity: WorldEntity::Bot(bot.clone()),
                    });
                }
            }
        }
    }

    /// Inserts or updates a [`WorldSession`], updates the owning Bot's aggregate state if present,
    /// and broadcasts the corresponding [`WorldDelta`]s in linearizable order.
    ///
    /// An incoming session keeps what is already known for it when it does not carry it: the
    /// workflow DAG (`dag_steps` empty, `progress` unset) and `token_usage`. So state updates
    /// built from storage records do not erase a workflow's DAG or reset the usage counter.
    ///
    /// A terminal session joins the bounded recent list; the oldest terminal sessions beyond
    /// [`MAX_RECENT_TERMINAL_SESSIONS`] leave the graph with an `EntityRemoved` delta.
    pub fn upsert_session(&self, session: WorldSession) {
        let mut guard = self
            .state
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        self.upsert_session_locked(&mut guard, session);
    }

    fn upsert_session_locked(&self, guard: &mut WorldState, mut session: WorldSession) {
        if let Some(existing) = guard.sessions.get(&session.id) {
            if session.dag_steps.is_empty() && !existing.dag_steps.is_empty() {
                session.dag_steps = existing.dag_steps.clone();
            }
            if session.progress.is_none() {
                session.progress = existing.progress;
            }
            if session.token_usage.is_none() {
                session.token_usage = existing.token_usage;
            }
            if session.harness.is_none() {
                session.harness = existing.harness.clone();
            }
        }
        let bot_id = session.bot_id.clone();
        let project_id = session.project_id.clone();
        let session_id = session.id.clone();
        let terminal = session.state.is_terminal();
        guard.put_session(session.clone());

        let _ = self.deltas_tx.send(WorldDelta::EntityUpserted {
            entity: WorldEntity::Session(session),
        });

        if let Some(bot_id) = bot_id {
            self.refresh_bot_locked(guard, project_id.as_ref(), &bot_id);
        }

        for evicted in guard.track_terminal(&session_id, terminal) {
            self.remove_session_locked(guard, &evicted);
        }
    }

    /// Recomputes the rollup of the Bot that owns sessions in `(project_id, bot_id)` and
    /// broadcasts the Bot when its state or activity changed.
    fn refresh_bot_locked(
        &self,
        guard: &mut WorldState,
        project_id: Option<&ProjectId>,
        bot_id: &BotId,
    ) {
        let Some(key) = find_bot_key(&guard.bots, project_id, bot_id) else {
            return;
        };
        let (agg_state, agg_activity) = guard.bot_rollup(&key);
        if let Some(bot) = guard.bots.get_mut(&key) {
            let next_state = resolve_bot_state(bot.state, bot.paused, agg_state);
            if bot.state != next_state || bot.activity != agg_activity {
                bot.state = next_state;
                bot.activity = agg_activity;
                let updated_bot = bot.clone();
                let _ = self.deltas_tx.send(WorldDelta::EntityUpserted {
                    entity: WorldEntity::Bot(updated_bot),
                });
            }
        }
    }

    /// Removes a session and its associated subagents from the live World Graph.
    pub fn remove_session(&self, session_id: &SessionId) -> bool {
        let mut guard = self
            .state
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        self.remove_session_locked(&mut guard, session_id)
    }

    fn remove_session_locked(&self, guard: &mut WorldState, session_id: &SessionId) -> bool {
        let Some(removed_session) = guard.take_session(session_id) else {
            return false;
        };

        let child_subagents: Vec<SubagentId> = guard
            .subagents
            .values()
            .filter(|sub| &sub.session_id == session_id)
            .map(|sub| sub.id.clone())
            .collect();
        for sub_id in child_subagents {
            if guard.subagents.remove(&sub_id).is_some() {
                let _ = self.deltas_tx.send(WorldDelta::EntityRemoved {
                    entity_kind: WorldEntityKind::Subagent,
                    id: sub_id.into_inner(),
                });
            }
        }

        let _ = self.deltas_tx.send(WorldDelta::EntityRemoved {
            entity_kind: WorldEntityKind::Session,
            id: session_id.as_str().to_owned(),
        });

        if let Some(bot_id) = removed_session.bot_id {
            self.refresh_bot_locked(guard, removed_session.project_id.as_ref(), &bot_id);
        }

        true
    }

    /// Inserts or updates a [`WorldSubagent`] and broadcasts `EntityUpserted`.
    pub fn upsert_subagent(&self, subagent: WorldSubagent) {
        let mut guard = self
            .state
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard
            .subagents
            .insert(subagent.id.clone(), subagent.clone());
        let _ = self.deltas_tx.send(WorldDelta::EntityUpserted {
            entity: WorldEntity::Subagent(subagent),
        });
    }

    /// Removes a [`WorldSubagent`] by ID and broadcasts `EntityRemoved` if it existed.
    pub fn remove_subagent(&self, subagent_id: &SubagentId) -> bool {
        let mut guard = self
            .state
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if guard.subagents.remove(subagent_id).is_some() {
            let _ = self.deltas_tx.send(WorldDelta::EntityRemoved {
                entity_kind: WorldEntityKind::Subagent,
                id: subagent_id.as_str().to_owned(),
            });
            true
        } else {
            false
        }
    }

    /// Appends a [`FlowEdge`] into the bounded ring buffer (cap `500`) and broadcasts `FlowEmitted`.
    pub fn emit_flow(&self, flow: FlowEdge) {
        let mut guard = self
            .state
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if guard.recent_flows.len() >= MAX_RECENT_FLOWS {
            guard.recent_flows.pop_front();
        }
        guard.recent_flows.push_back(flow.clone());
        let _ = self.deltas_tx.send(WorldDelta::FlowEmitted { flow });
    }

    /// Broadcasts an [`WorldDelta::ApprovalRequested`] event.
    pub fn emit_approval_requested(
        &self,
        change_req_id: ChangeReqId,
        target_package_id: String,
        rationale: String,
        bot_id: Option<BotId>,
        session_id: Option<SessionId>,
    ) {
        let _ = self.deltas_tx.send(WorldDelta::ApprovalRequested {
            change_req_id,
            target_package_id,
            rationale,
            bot_id,
            session_id,
        });
    }

    /// Broadcasts a [`WorldDelta::ApprovalResolved`] event.
    pub fn emit_approval_resolved(
        &self,
        change_req_id: ChangeReqId,
        approved: bool,
        reviewer_note: Option<String>,
    ) {
        let _ = self.deltas_tx.send(WorldDelta::ApprovalResolved {
            change_req_id,
            approved,
            reviewer_note,
        });
    }

    /// Broadcasts a transient [`WorldDelta::SessionOutputDelta`] chunk (not stored in snapshots).
    pub fn emit_session_output(
        &self,
        session_id: &SessionId,
        turn_id: &str,
        channel: SessionOutputChannel,
        text: String,
        continuation: bool,
    ) {
        let _ = self.deltas_tx.send(WorldDelta::SessionOutputDelta {
            session_id: session_id.clone(),
            turn_id: turn_id.to_owned(),
            channel,
            text,
            continuation,
        });
    }

    /// Adds `usage` to the running token total of a session and broadcasts the upsert.
    /// Returns `false` when the session is unknown.
    pub fn add_session_token_usage(&self, session_id: &SessionId, usage: TokenUsage) -> bool {
        if usage.is_empty() {
            return true;
        }
        self.modify_session(session_id, |session| {
            let mut total = session.token_usage.unwrap_or_default();
            total += usage;
            session.token_usage = Some(total);
            session.updated_at_ms = now_ms_u64();
            true
        })
    }

    /// Records the harness that runs the session's turn (a harness spec such as `cli:claude`
    /// or `api:anthropic/<model>`), as a provider id, and broadcasts the session when it
    /// changed. Returns `false` when the session is unknown.
    pub fn set_session_harness(&self, session_id: &SessionId, harness: &str) -> bool {
        let Some(provider) = harness_provider_id(harness) else {
            return self.session(session_id).is_some();
        };
        self.modify_session(session_id, |session| {
            if session.harness.as_deref() == Some(provider.as_str()) {
                return false;
            }
            session.harness = Some(provider);
            true
        })
    }

    /// Changes one session in place under the write lock and broadcasts it, so concurrent
    /// helpers cannot overwrite each other's fields (review-3 R24). `change` returns `false`
    /// when it changed nothing; then nothing is broadcast. Returns `false` when the session
    /// is unknown.
    pub fn modify_session(
        &self,
        session_id: &SessionId,
        change: impl FnOnce(&mut WorldSession) -> bool,
    ) -> bool {
        let mut guard = self
            .state
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let Some(mut session) = guard.sessions.get(session_id).cloned() else {
            return false;
        };
        if change(&mut session) {
            self.upsert_session_locked(&mut guard, session);
        }
        true
    }

    /// Broadcasts a transient [`WorldDelta::SessionToolStarted`] event.
    #[allow(clippy::too_many_arguments)]
    pub fn emit_session_tool_started(
        &self,
        session_id: &SessionId,
        turn_id: &str,
        call_id: &str,
        tool_name: &str,
        activity_kind: ActivityKind,
        summary: String,
        detail: Option<String>,
    ) {
        let _ = self.deltas_tx.send(WorldDelta::SessionToolStarted {
            session_id: session_id.clone(),
            turn_id: turn_id.to_owned(),
            call_id: call_id.to_owned(),
            tool_name: tool_name.to_owned(),
            activity_kind,
            summary,
            detail,
            started_at_ms: now_ms_u64(),
        });
    }

    /// Broadcasts a transient [`WorldDelta::SessionToolFinished`] event.
    pub fn emit_session_tool_finished(
        &self,
        session_id: &SessionId,
        turn_id: &str,
        call_id: &str,
        tool_name: &str,
        is_error: bool,
        output: Option<String>,
    ) {
        let _ = self.deltas_tx.send(WorldDelta::SessionToolFinished {
            session_id: session_id.clone(),
            turn_id: turn_id.to_owned(),
            call_id: call_id.to_owned(),
            tool_name: tool_name.to_owned(),
            is_error,
            output,
            finished_at_ms: now_ms_u64(),
        });
    }

    /// Broadcasts a transient [`WorldDelta::SessionTurnFinished`] event.
    pub fn emit_session_turn_finished(
        &self,
        session_id: &SessionId,
        turn_id: &str,
        final_state: SessionState,
        output_text: String,
    ) {
        let _ = self.deltas_tx.send(WorldDelta::SessionTurnFinished {
            session_id: session_id.clone(),
            turn_id: turn_id.to_owned(),
            final_state,
            output_text,
        });
    }

    /// Updates the live `activity` (and optionally `state`) of an existing session and
    /// broadcasts the upsert. Returns `false` when the session is unknown.
    pub fn update_session_activity(
        &self,
        session_id: &SessionId,
        activity: ActivityKind,
        state: Option<SessionState>,
    ) -> bool {
        self.modify_session(session_id, |session| {
            // A tool event that arrives after the turn ended is stale: it must not show the
            // session as working again. The scheduler starts each turn with its own state.
            if session.state.is_terminal() {
                return false;
            }
            let next_state = state.unwrap_or(session.state);
            if session.activity == activity && session.state == next_state {
                return false;
            }
            session.activity = activity;
            session.state = next_state;
            session.updated_at_ms = now_ms_u64();
            true
        })
    }

    /// Replaces the workflow DAG (`dag_steps`) and `progress` of an existing session and
    /// broadcasts the upsert. Returns `false` when the session is unknown.
    pub fn update_session_dag(
        &self,
        session_id: &SessionId,
        dag_steps: Vec<DagStepView>,
        progress: Option<f32>,
    ) -> bool {
        self.modify_session(session_id, |session| {
            session.dag_steps = dag_steps;
            session.progress = progress;
            session.updated_at_ms = now_ms_u64();
            true
        })
    }

    /// Computes a Bot's deterministic aggregate [`BotState`] across its sessions in every scope
    /// (`NeedsInput` > `Error` > `Working` > `Idle`).
    pub fn compute_bot_aggregate_state(&self, bot_id: &BotId) -> BotState {
        let guard = self
            .state
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard
            .scope_aggs
            .iter()
            .filter(|((_, id), _)| id == bot_id)
            .map(|(_, agg)| agg.rollup().0)
            .max_by_key(|state| bot_state_priority(*state))
            .unwrap_or(BotState::Idle)
    }

    /// Returns one session of the live graph, if it is there.
    pub fn session(&self, session_id: &SessionId) -> Option<WorldSession> {
        let guard = self
            .state
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.sessions.get(session_id).cloned()
    }

    /// Returns the Bot registered under exactly `(project_id, bot_id)`, if any.
    pub fn bot(&self, project_id: Option<&ProjectId>, bot_id: &BotId) -> Option<WorldBot> {
        let guard = self
            .state
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard
            .bots
            .get(&(project_id.cloned(), bot_id.clone()))
            .cloned()
    }

    /// Returns every registered Bot (without the synthesized contractor Bots).
    pub fn bots(&self) -> Vec<WorldBot> {
        let guard = self
            .state
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.bots.values().cloned().collect()
    }

    /// Returns one node, if it is known.
    pub fn node(&self, node_id: &NodeId) -> Option<WorldNode> {
        let guard = self
            .state
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.nodes.get(node_id).cloned()
    }
}

fn build_snapshot(state: &WorldState) -> WorldSnapshot {
    let mut bots: Vec<WorldBot> = state.bots.values().cloned().collect();

    // Synthesize transient contractor WorldBots for standalone sessions (`bot_id == None`).
    for session in state.sessions.values() {
        if session.bot_id.is_none() {
            bots.push(synthesize_contractor_bot(session));
        }
    }

    WorldSnapshot {
        generated_at_ms: now_ms_u64(),
        nodes: state.nodes.values().cloned().collect(),
        projects: state.projects.values().cloned().collect(),
        bots,
        sessions: state.sessions.values().cloned().collect(),
        subagents: state.subagents.values().cloned().collect(),
        recent_flows: state.recent_flows.iter().cloned().collect(),
    }
}

fn synthesize_contractor_bot(session: &WorldSession) -> WorldBot {
    let state = session_state_to_bot_state(session.state);
    WorldBot {
        id: BotId::new(format!("contractor_{}", session.id.as_str())),
        node_id: session.node_id.clone(),
        project_id: session.project_id.clone(),
        name: format!("Contractor: {}", session.title),
        role: Some("ephemeral_contractor".to_owned()),
        state,
        activity: session.activity,
        paused: false,
        project_ids: session.project_id.iter().cloned().collect(),
        coordinator: false,
    }
}

fn find_bot_key(
    bots: &BTreeMap<ScopeKey, WorldBot>,
    project_id: Option<&ProjectId>,
    bot_id: &BotId,
) -> Option<ScopeKey> {
    let exact = (project_id.cloned(), bot_id.clone());
    if bots.contains_key(&exact) {
        return Some(exact);
    }
    let global = (None, bot_id.clone());
    if bots.contains_key(&global) {
        return Some(global);
    }
    bots.keys().find(|(_, id)| id == bot_id).cloned()
}

/// Session states whose activity can become the Bot's activity.
fn is_activity_state(state: SessionState) -> bool {
    matches!(
        state,
        SessionState::WaitingInput | SessionState::Thinking | SessionState::Acting
    )
}

fn resolve_bot_state(current: BotState, paused: bool, session_agg: BotState) -> BotState {
    if session_agg != BotState::Idle {
        return session_agg;
    }
    if current == BotState::PendingConfigTrust {
        return BotState::PendingConfigTrust;
    }
    if paused {
        return BotState::Paused;
    }
    BotState::Idle
}

fn session_state_to_bot_state(state: SessionState) -> BotState {
    match state {
        SessionState::WaitingInput => BotState::NeedsInput,
        SessionState::Failed => BotState::Error,
        SessionState::Queued
        | SessionState::Thinking
        | SessionState::Acting
        | SessionState::WaitingSubagents => BotState::Working,
        SessionState::Completed | SessionState::Cancelled => BotState::Idle,
    }
}

fn bot_state_priority(state: BotState) -> u8 {
    match state {
        BotState::NeedsInput => 4,
        BotState::Error => 3,
        BotState::Working => 2,
        BotState::Idle | BotState::Paused | BotState::PendingConfigTrust => 1,
    }
}

fn state_priority(state: SessionState) -> u8 {
    match state {
        SessionState::WaitingInput => 4,
        SessionState::Acting | SessionState::Thinking | SessionState::WaitingSubagents => 3,
        SessionState::Failed => 2,
        SessionState::Queued | SessionState::Completed | SessionState::Cancelled => 1,
    }
}

fn default_activity_for_session(kind: SessionKind, state: SessionState) -> ActivityKind {
    match state {
        SessionState::WaitingInput => ActivityKind::WaitingHuman,
        SessionState::WaitingSubagents => ActivityKind::Waiting,
        SessionState::Thinking => ActivityKind::Thinking,
        SessionState::Acting => match kind {
            SessionKind::Chat => ActivityKind::Chatting,
            SessionKind::Task | SessionKind::Automation => ActivityKind::Editing,
        },
        SessionState::Queued
        | SessionState::Completed
        | SessionState::Failed
        | SessionState::Cancelled => ActivityKind::Idle,
    }
}

fn now_ms_u64() -> u64 {
    Utc::now().timestamp_millis().max(0) as u64
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::Result;
    use bs_proto::{BotManifest, FlowKind, ProjectManifest};
    use bs_storage::{BotRecord, ProjectRecord, SessionRecord};
    use std::collections::HashMap;
    use tempfile::TempDir;

    /// The old full-scan rollup, kept as an oracle for the incremental one.
    fn compute_scope_rollup(
        sessions: &BTreeMap<SessionId, WorldSession>,
        project_id: Option<&ProjectId>,
        bot_id: &BotId,
    ) -> (BotState, ActivityKind) {
        let matching: Vec<&WorldSession> = sessions
            .values()
            .filter(|s| s.bot_id.as_ref() == Some(bot_id) && s.project_id.as_ref() == project_id)
            .collect();

        let agg_state = aggregate_bot_state_from_sessions(matching.iter().copied());
        let agg_activity = matching
            .iter()
            .filter(|s| {
                matches!(
                    s.state,
                    SessionState::WaitingInput | SessionState::Thinking | SessionState::Acting
                )
            })
            .max_by_key(|s| (state_priority(s.state), s.updated_at_ms))
            .map(|s| s.activity)
            .unwrap_or(ActivityKind::Idle);

        (agg_state, agg_activity)
    }

    fn aggregate_bot_state_from_sessions<'a>(
        sessions: impl IntoIterator<Item = &'a WorldSession>,
    ) -> BotState {
        let mut best_priority = 0u8;
        let mut best_state = BotState::Idle;

        for sess in sessions {
            let candidate = session_state_to_bot_state(sess.state);
            let priority = bot_state_priority(candidate);
            if priority > best_priority {
                best_priority = priority;
                best_state = candidate;
            }
        }

        best_state
    }

    fn apply_delta_to_snapshot(snap: &mut WorldSnapshot, delta: WorldDelta) {
        match delta {
            WorldDelta::EntityUpserted { entity } => match entity {
                WorldEntity::Node(node) => {
                    if let Some(existing) = snap.nodes.iter_mut().find(|n| n.id == node.id) {
                        *existing = node;
                    } else {
                        snap.nodes.push(node);
                    }
                }
                WorldEntity::Project(project) => {
                    if let Some(existing) = snap.projects.iter_mut().find(|p| p.id == project.id) {
                        *existing = project;
                    } else {
                        snap.projects.push(project);
                    }
                }
                WorldEntity::Bot(bot) => {
                    if let Some(existing) = snap
                        .bots
                        .iter_mut()
                        .find(|b| b.id == bot.id && b.project_id == bot.project_id)
                    {
                        *existing = bot;
                    } else {
                        snap.bots.push(bot);
                    }
                }
                WorldEntity::Session(session) => {
                    if let Some(existing) = snap.sessions.iter_mut().find(|s| s.id == session.id) {
                        *existing = session;
                    } else {
                        snap.sessions.push(session);
                    }
                }
                WorldEntity::Subagent(sub) => {
                    if let Some(existing) = snap.subagents.iter_mut().find(|s| s.id == sub.id) {
                        *existing = sub;
                    } else {
                        snap.subagents.push(sub);
                    }
                }
            },
            WorldDelta::EntityRemoved { entity_kind, id } => match entity_kind {
                WorldEntityKind::Subagent => snap.subagents.retain(|s| s.id.as_str() != id),
                WorldEntityKind::Session => snap.sessions.retain(|s| s.id.as_str() != id),
                WorldEntityKind::Bot => snap.bots.retain(|b| b.id.as_str() != id),
                WorldEntityKind::Project => snap.projects.retain(|p| p.id.as_str() != id),
                WorldEntityKind::Node => snap.nodes.retain(|n| n.id.as_str() != id),
            },
            WorldDelta::FlowEmitted { flow } => {
                if snap.recent_flows.len() >= MAX_RECENT_FLOWS {
                    snap.recent_flows.remove(0);
                }
                snap.recent_flows.push(flow);
            }
            WorldDelta::ApprovalRequested { .. }
            | WorldDelta::ApprovalResolved { .. }
            | WorldDelta::SessionOutputDelta { .. }
            | WorldDelta::SessionToolStarted { .. }
            | WorldDelta::SessionToolFinished { .. }
            | WorldDelta::SessionTurnFinished { .. } => {}
        }
    }

    fn normalize_snapshot(snap: &mut WorldSnapshot) {
        snap.generated_at_ms = 0;
        snap.nodes.sort_by(|a, b| a.id.cmp(&b.id));
        snap.projects.sort_by(|a, b| a.id.cmp(&b.id));
        snap.bots
            .sort_by(|a, b| (&a.project_id, &a.id).cmp(&(&b.project_id, &b.id)));
        snap.sessions.sort_by(|a, b| a.id.cmp(&b.id));
        snap.subagents.sort_by(|a, b| a.id.cmp(&b.id));
    }

    #[tokio::test]
    async fn hydrate_subscribe_parallel_deltas_match_fresh_snapshot() -> Result<()> {
        let dir = TempDir::new()?;
        let db = StorageDb::open_and_migrate(dir.path().join("state.db")).await?;

        let project_id = ProjectId::new("proj_acme");
        let bot_id = BotId::new("bot_main");
        let hydrated_sess_id = SessionId::new_ulid();

        db.projects()
            .upsert_project(&ProjectRecord {
                project_id: project_id.clone(),
                name: "Acme".to_owned(),
                anchor_path: dir.path().to_string_lossy().into_owned(),
                repo_path: None,
                manifest: ProjectManifest {
                    icon: None,
                    project_id: project_id.clone(),
                    name: "Acme".to_owned(),
                    bots: Vec::new(),
                    context: Vec::new(),
                },
                trust_status: StoredTrustStatus::Trusted,
                updated_at_ms: 1000,
            })
            .await?;

        db.bots()
            .upsert_bot(&BotRecord {
                scope_project_id: Some(project_id.clone()),
                bot_id: bot_id.clone(),
                workspace_path: dir.path().join("bot").to_string_lossy().into_owned(),
                manifest: BotManifest {
                    id: Some(bot_id.clone()),
                    name: "Main".to_owned(),
                    role: Some("Coordinator".to_owned()),
                    harness: "claude".to_owned(),
                    max_concurrent_sessions: 4,
                    triggers: Vec::new(),
                    allowed_secrets: Vec::new(),
                    cli_mode: None,
                    model: None,
                    effort: None,
                    coordinator: false,
                },
                trust_status: StoredTrustStatus::Trusted,
                paused: false,
                updated_at_ms: 1000,
            })
            .await?;

        db.sessions()
            .upsert_session(&SessionRecord {
                session_id: hydrated_sess_id.clone(),
                project_id: Some(project_id.clone()),
                bot_id: Some(bot_id.clone()),
                kind: SessionKind::Chat,
                channel_key: Some("dm:bot_main".to_owned()),
                origin_session_id: None,
                title: "Main Chat".to_owned(),
                state: SessionState::Completed,
                worktree_path: None,
                worktree_branch: None,
                trigger_provenance: None,
                created_at_ms: 1000,
                updated_at_ms: 1000,
            })
            .await?;

        let hub = std::sync::Arc::new(WorldHub::with_local_node_id(NodeId::new("node_local")));
        hub.hydrate_from_storage(&db).await?;

        let (mut accumulated, mut rx) = hub.snapshot_and_subscribe();
        assert_eq!(accumulated.projects.len(), 1);
        assert_eq!(accumulated.bots.len(), 1);
        assert_eq!(accumulated.sessions.len(), 1);
        // A hydrated session shows what its Bot runs.
        assert_eq!(accumulated.sessions[0].harness.as_deref(), Some("claude"));

        // Run parallel session/subagent/flow mutations across tasks.
        let mut handles = Vec::new();
        for idx in 0..4usize {
            let hub_c = std::sync::Arc::clone(&hub);
            let proj_c = project_id.clone();
            let bot_c = bot_id.clone();
            handles.push(tokio::spawn(async move {
                let sess_id = SessionId::new_ulid();
                let sub_id = SubagentId::new_ulid();
                let now = 2000 + idx as u64;

                hub_c.upsert_session(WorldSession {
                    id: sess_id.clone(),
                    kind: SessionKind::Task,
                    node_id: NodeId::new("node_local"),
                    project_id: Some(proj_c),
                    bot_id: Some(bot_c),
                    origin_session_id: None,
                    title: format!("Task {idx}"),
                    state: SessionState::Acting,
                    activity: ActivityKind::Editing,
                    worktree_branch: None,
                    harness: None,
                    progress: Some(0.5),
                    complexity: Some(2),
                    dag_steps: Vec::new(),
                    token_usage: None,
                    created_at_ms: now,
                    updated_at_ms: now,
                });

                hub_c.upsert_subagent(WorldSubagent {
                    id: sub_id.clone(),
                    session_id: sess_id.clone(),
                    parent_subagent_id: None,
                    role: format!("worker-{idx}"),
                    state: SessionState::Acting,
                    activity: ActivityKind::RunningCli,
                });

                hub_c.emit_flow(FlowEdge {
                    id: format!("flow_{idx}"),
                    timestamp_ms: now,
                    from_id: sess_id.to_string(),
                    to_id: sub_id.to_string(),
                    kind: FlowKind::SubagentSpawned,
                    summary: format!("Spawned worker-{idx}"),
                });

                if idx % 2 == 0 {
                    assert!(hub_c.remove_subagent(&sub_id));
                }
            }));
        }

        for handle in handles {
            handle.await?;
        }

        while let Ok(delta) = rx.try_recv() {
            apply_delta_to_snapshot(&mut accumulated, delta);
        }

        let mut fresh = hub.snapshot();
        normalize_snapshot(&mut accumulated);
        normalize_snapshot(&mut fresh);
        assert_eq!(accumulated, fresh);
        Ok(())
    }

    #[test]
    fn snapshot_synthesizes_ephemeral_contractor_for_standalone_sessions() {
        let hub = WorldHub::with_local_node_id(NodeId::new("node_local"));
        let standalone_id = SessionId::new_ulid();

        hub.upsert_session(WorldSession {
            id: standalone_id.clone(),
            kind: SessionKind::Task,
            node_id: NodeId::new("node_local"),
            project_id: None,
            bot_id: None,
            origin_session_id: None,
            title: "One-off fix".to_owned(),
            state: SessionState::Thinking,
            activity: ActivityKind::Reading,
            worktree_branch: None,
            harness: None,
            progress: None,
            complexity: None,
            dag_steps: Vec::new(),
            token_usage: None,
            created_at_ms: 100,
            updated_at_ms: 100,
        });

        let snap = hub.snapshot();
        assert_eq!(snap.sessions.len(), 1);
        assert_eq!(snap.bots.len(), 1);
        let contractor = &snap.bots[0];
        assert_eq!(contractor.role.as_deref(), Some("ephemeral_contractor"));
        assert_eq!(contractor.state, BotState::Working);
        assert_eq!(contractor.activity, ActivityKind::Reading);
        assert!(contractor.id.as_str().contains(standalone_id.as_str()));
    }

    #[test]
    fn aggregate_bot_state_respects_priority_and_flow_buffer_caps_at_500() {
        let hub = WorldHub::with_local_node_id(NodeId::new("node_local"));
        let bot_id = BotId::new("bot_main");
        let mut sessions = HashMap::new();

        for (name, state) in [
            ("done", SessionState::Completed),
            ("work", SessionState::Acting),
            ("err", SessionState::Failed),
            ("need", SessionState::WaitingInput),
        ] {
            let sid = SessionId::new_ulid();
            sessions.insert(name, sid.clone());
            hub.upsert_session(WorldSession {
                id: sid,
                kind: SessionKind::Task,
                node_id: NodeId::new("node_local"),
                project_id: None,
                bot_id: Some(bot_id.clone()),
                origin_session_id: None,
                title: name.to_owned(),
                state,
                activity: ActivityKind::Idle,
                worktree_branch: None,
                harness: None,
                progress: None,
                complexity: None,
                dag_steps: Vec::new(),
                token_usage: None,
                created_at_ms: 10,
                updated_at_ms: 10,
            });
        }

        // NeedsInput > Error > Working > Idle
        assert_eq!(
            hub.compute_bot_aggregate_state(&bot_id),
            BotState::NeedsInput
        );

        hub.remove_session(&sessions["need"]);
        assert_eq!(hub.compute_bot_aggregate_state(&bot_id), BotState::Error);

        hub.remove_session(&sessions["err"]);
        assert_eq!(hub.compute_bot_aggregate_state(&bot_id), BotState::Working);

        hub.remove_session(&sessions["work"]);
        assert_eq!(hub.compute_bot_aggregate_state(&bot_id), BotState::Idle);

        for i in 0..550 {
            hub.emit_flow(FlowEdge {
                id: format!("flow_{i}"),
                timestamp_ms: i as u64,
                from_id: "a".to_owned(),
                to_id: "b".to_owned(),
                kind: FlowKind::GroupMessage,
                summary: format!("msg {i}"),
            });
        }
        let snap = hub.snapshot();
        assert_eq!(snap.recent_flows.len(), MAX_RECENT_FLOWS);
        assert_eq!(snap.recent_flows[0].id, "flow_50");
        assert_eq!(snap.recent_flows[499].id, "flow_549");
    }

    fn test_session(
        id: SessionId,
        project_id: Option<ProjectId>,
        bot_id: Option<BotId>,
        state: SessionState,
        activity: ActivityKind,
        updated_at_ms: u64,
    ) -> WorldSession {
        WorldSession {
            id,
            kind: SessionKind::Task,
            node_id: NodeId::new("node_local"),
            project_id,
            bot_id,
            origin_session_id: None,
            title: "t".to_owned(),
            state,
            activity,
            worktree_branch: None,
            harness: None,
            progress: None,
            complexity: None,
            dag_steps: Vec::new(),
            token_usage: None,
            created_at_ms: 1,
            updated_at_ms,
        }
    }

    /// A global Bot's state rolls up its sessions in every Project, except a Project that has
    /// its own Bot of that id; its `project_ids` follow the attached Projects.
    #[test]
    fn a_global_bot_rolls_up_project_sessions_and_lists_its_projects() {
        let hub = WorldHub::with_local_node_id(NodeId::new("node_local"));
        let bot_id = BotId::new("bot_main");
        let bot = |project_id: Option<ProjectId>| WorldBot {
            id: bot_id.clone(),
            node_id: NodeId::new("node_local"),
            project_id,
            name: "Main".to_owned(),
            role: None,
            state: BotState::Idle,
            activity: ActivityKind::Idle,
            paused: false,
            project_ids: Vec::new(),
            coordinator: false,
        };
        let proj_a = ProjectId::new("proj_a");
        let proj_b = ProjectId::new("proj_b");
        hub.set_project_bots(&proj_a, std::slice::from_ref(&bot_id));
        hub.upsert_bot(bot(None));
        hub.upsert_bot(bot(Some(proj_b.clone())));
        let global = || hub.bot(None, &bot_id).expect("global bot");
        assert_eq!(global().project_ids, vec![proj_a.clone()]);
        assert_eq!(
            hub.bot(Some(&proj_b), &bot_id).map(|b| b.project_ids),
            Some(vec![proj_b.clone()])
        );

        // A session of proj_b's own Bot does not change the global Bot.
        hub.upsert_session(test_session(
            SessionId::new("sess_b"),
            Some(proj_b.clone()),
            Some(bot_id.clone()),
            SessionState::WaitingInput,
            ActivityKind::Idle,
            1,
        ));
        assert_eq!(global().state, BotState::Idle);
        hub.upsert_session(test_session(
            SessionId::new("sess_a"),
            Some(proj_a.clone()),
            Some(bot_id.clone()),
            SessionState::Acting,
            ActivityKind::Editing,
            2,
        ));
        assert_eq!(global().state, BotState::Working);
        assert_eq!(global().activity, ActivityKind::Editing);

        hub.set_project_bots(&proj_a, &[]);
        assert!(global().project_ids.is_empty());
    }

    #[test]
    fn terminal_sessions_are_capped_and_live_ones_kept() {
        let hub = WorldHub::with_local_node_id(NodeId::new("node_local"));
        let bot_id = BotId::new("bot_main");
        hub.upsert_bot(WorldBot {
            id: bot_id.clone(),
            node_id: NodeId::new("node_local"),
            project_id: None,
            name: "Main".to_owned(),
            role: None,
            state: BotState::Idle,
            activity: ActivityKind::Idle,
            paused: false,
            project_ids: Vec::new(),
            coordinator: false,
        });
        let (mut accumulated, mut rx) = hub.snapshot_and_subscribe();

        let live = SessionId::new_ulid();
        hub.upsert_session(test_session(
            live.clone(),
            None,
            Some(bot_id.clone()),
            SessionState::Acting,
            ActivityKind::Editing,
            1,
        ));
        let mut done = Vec::new();
        for i in 0..(MAX_RECENT_TERMINAL_SESSIONS + 50) {
            let id = SessionId::new_ulid();
            done.push(id.clone());
            hub.upsert_session(test_session(
                id,
                None,
                Some(bot_id.clone()),
                SessionState::Completed,
                ActivityKind::Idle,
                10 + i as u64,
            ));
            // Accumulate as we go so the broadcast buffer never lags.
            while let Ok(delta) = rx.try_recv() {
                apply_delta_to_snapshot(&mut accumulated, delta);
            }
        }

        let snap = hub.snapshot();
        assert_eq!(snap.sessions.len(), MAX_RECENT_TERMINAL_SESSIONS + 1);
        assert!(hub.session(&live).is_some());
        assert!(hub.session(&done[0]).is_none());
        assert!(hub.session(&done[49]).is_none());
        assert!(hub.session(&done[50]).is_some());
        assert_eq!(hub.compute_bot_aggregate_state(&bot_id), BotState::Working);

        // A terminal session that runs again leaves the terminal list; when it ends it is
        // the newest one, so the oldest kept one goes.
        let mut again = test_session(
            done[50].clone(),
            None,
            Some(bot_id.clone()),
            SessionState::Thinking,
            ActivityKind::Thinking,
            5000,
        );
        hub.upsert_session(again.clone());
        again.state = SessionState::Completed;
        hub.upsert_session(again);
        hub.upsert_session(test_session(
            live.clone(),
            None,
            Some(bot_id.clone()),
            SessionState::Completed,
            ActivityKind::Idle,
            6000,
        ));
        assert!(hub.session(&done[50]).is_some());
        assert!(hub.session(&done[51]).is_none());
        assert!(hub.session(&live).is_some());
        assert_eq!(hub.compute_bot_aggregate_state(&bot_id), BotState::Idle);
        assert_eq!(hub.snapshot().sessions.len(), MAX_RECENT_TERMINAL_SESSIONS);

        while let Ok(delta) = rx.try_recv() {
            apply_delta_to_snapshot(&mut accumulated, delta);
        }
        let mut fresh = hub.snapshot();
        normalize_snapshot(&mut accumulated);
        normalize_snapshot(&mut fresh);
        assert_eq!(accumulated, fresh);
    }

    #[test]
    fn incremental_rollup_matches_full_scan() {
        let hub = WorldHub::with_local_node_id(NodeId::new("node_local"));
        let scopes: Vec<ScopeKey> = vec![
            (None, BotId::new("bot_a")),
            (Some(ProjectId::new("proj_x")), BotId::new("bot_a")),
            (Some(ProjectId::new("proj_x")), BotId::new("bot_b")),
        ];
        for (project_id, bot_id) in &scopes {
            hub.upsert_bot(WorldBot {
                id: bot_id.clone(),
                node_id: NodeId::new("node_local"),
                project_id: project_id.clone(),
                name: bot_id.to_string(),
                role: None,
                state: BotState::Idle,
                activity: ActivityKind::Idle,
                paused: false,
                project_ids: Vec::new(),
                coordinator: false,
            });
        }
        let states = [
            SessionState::Queued,
            SessionState::Thinking,
            SessionState::Acting,
            SessionState::WaitingInput,
            SessionState::Completed,
            SessionState::Failed,
            SessionState::Cancelled,
        ];
        let activities = [
            ActivityKind::Idle,
            ActivityKind::Thinking,
            ActivityKind::Editing,
            ActivityKind::WaitingHuman,
        ];
        let ids: Vec<SessionId> = (0..12).map(|_| SessionId::new_ulid()).collect();
        let mut seed: u64 = 0x9e37_79b9_7f4a_7c15;
        let mut next = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed as usize
        };
        for step in 0..2000u64 {
            let id = ids[next() % ids.len()].clone();
            if next() % 10 == 0 {
                hub.remove_session(&id);
            } else {
                let (project_id, bot_id) = scopes[next() % scopes.len()].clone();
                hub.upsert_session(test_session(
                    id,
                    project_id,
                    Some(bot_id),
                    states[next() % states.len()],
                    activities[next() % activities.len()],
                    step % 7,
                ));
            }
            let guard = hub
                .state
                .read()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            for key in &scopes {
                assert_eq!(
                    guard.scope_rollup(key),
                    compute_scope_rollup(&guard.sessions, key.0.as_ref(), &key.1),
                    "step {step} scope {key:?}"
                );
            }
        }
    }

    #[tokio::test]
    async fn hydrate_keeps_live_sessions_and_newest_terminal_ones() -> Result<()> {
        let dir = TempDir::new()?;
        let db = StorageDb::open_and_migrate(dir.path().join("state.db")).await?;
        let record = |state: SessionState, at: i64| SessionRecord {
            session_id: SessionId::new_ulid(),
            project_id: None,
            bot_id: None,
            kind: SessionKind::Task,
            channel_key: None,
            origin_session_id: None,
            title: "t".to_owned(),
            state,
            worktree_path: None,
            worktree_branch: None,
            trigger_provenance: None,
            created_at_ms: at,
            updated_at_ms: at,
        };
        let waiting = record(SessionState::WaitingInput, 1);
        db.sessions().upsert_session(&waiting).await?;
        let mut terminal = Vec::new();
        for i in 0..(MAX_RECENT_TERMINAL_SESSIONS + 5) {
            let rec = record(SessionState::Completed, 10 + i as i64);
            db.sessions().upsert_session(&rec).await?;
            terminal.push(rec.session_id);
        }

        let hub = WorldHub::with_local_node_id(NodeId::new("node_local"));
        hub.hydrate_from_storage(&db).await?;
        assert_eq!(
            hub.snapshot().sessions.len(),
            MAX_RECENT_TERMINAL_SESSIONS + 1
        );
        assert!(hub.session(&waiting.session_id).is_some());
        assert!(hub.session(&terminal[4]).is_none());
        assert!(hub.session(&terminal[5]).is_some());
        Ok(())
    }

    #[test]
    fn session_harness_is_set_by_the_turn_and_kept_across_upserts() {
        let hub = WorldHub::with_local_node_id(NodeId::new("node_local"));
        let id = SessionId::new_ulid();
        let session = |state| test_session(id.clone(), None, None, state, ActivityKind::Idle, 1);
        assert!(!hub.set_session_harness(&id, "cli:claude"));

        hub.upsert_session(session(SessionState::Queued));
        let mut rx = hub.subscribe();
        assert!(hub.set_session_harness(&id, "cli:codex"));
        assert_eq!(
            hub.session(&id).and_then(|s| s.harness).as_deref(),
            Some("codex")
        );
        assert!(matches!(
            rx.try_recv(),
            Ok(WorldDelta::EntityUpserted { entity: WorldEntity::Session(s) })
                if s.harness.as_deref() == Some("codex")
        ));

        // The same harness again broadcasts nothing; an unknown spec changes nothing.
        assert!(hub.set_session_harness(&id, "codex"));
        assert!(hub.set_session_harness(&id, "cli:gemini"));
        assert!(rx.try_recv().is_err());
        assert_eq!(
            hub.session(&id).and_then(|s| s.harness).as_deref(),
            Some("codex")
        );

        // A state change from a session record (no harness) keeps the known harness.
        hub.upsert_session(session(SessionState::Completed));
        assert_eq!(
            hub.session(&id).and_then(|s| s.harness).as_deref(),
            Some("codex")
        );

        assert!(hub.set_session_harness(&id, "api:anthropic/claude-x"));
        assert_eq!(
            hub.session(&id).and_then(|s| s.harness).as_deref(),
            Some("api:anthropic")
        );
    }

    /// A tool event that arrives after the turn ended does not show the session as working.
    #[test]
    fn a_late_tool_event_does_not_revive_an_ended_session() {
        let hub = WorldHub::with_local_node_id(NodeId::new("node_local"));
        let id = SessionId::new_ulid();
        hub.upsert_session(test_session(
            id.clone(),
            None,
            None,
            SessionState::Completed,
            ActivityKind::Idle,
            1,
        ));
        hub.update_session_activity(&id, ActivityKind::Thinking, Some(SessionState::Thinking));
        let session = hub.session(&id).expect("session");
        assert_eq!(session.state, SessionState::Completed);
        assert_eq!(session.activity, ActivityKind::Idle);
    }

    #[test]
    fn concurrent_helpers_do_not_lose_updates() {
        let hub = std::sync::Arc::new(WorldHub::with_local_node_id(NodeId::new("node_local")));
        let id = SessionId::new_ulid();
        hub.upsert_session(test_session(
            id.clone(),
            None,
            None,
            SessionState::Acting,
            ActivityKind::Editing,
            1,
        ));
        let threads: Vec<_> = (0..8)
            .map(|t| {
                let hub = std::sync::Arc::clone(&hub);
                let id = id.clone();
                std::thread::spawn(move || {
                    for i in 0..200u64 {
                        assert!(hub.add_session_token_usage(
                            &id,
                            TokenUsage {
                                input_tokens: 1,
                                ..TokenUsage::default()
                            },
                        ));
                        let activity = if (t + i) % 2 == 0 {
                            ActivityKind::Reading
                        } else {
                            ActivityKind::Editing
                        };
                        assert!(hub.update_session_activity(&id, activity, None));
                    }
                })
            })
            .collect();
        for thread in threads {
            assert!(thread.join().is_ok());
        }
        let total = hub.session(&id).and_then(|s| s.token_usage);
        assert_eq!(total.map(|u| u.input_tokens), Some(8 * 200));
    }

    #[test]
    fn remove_project_clears_project_sessions_scoped_bots_and_global_attachments() {
        let hub = WorldHub::with_local_node_id(NodeId::new("node_local"));
        let proj_a = ProjectId::new("proj_a");
        let proj_b = ProjectId::new("proj_b");
        let global_bot = BotId::new("bot_global");
        let scoped_bot = BotId::new("bot_scoped");

        hub.upsert_project(WorldProject {
            id: proj_a.clone(),
            name: "Alpha".to_owned(),
            node_id: NodeId::new("node_local"),
            anchor_path: None,
            pending_config_trust: false,
            icon: None,
        });
        hub.upsert_project(WorldProject {
            id: proj_b.clone(),
            name: "Beta".to_owned(),
            node_id: NodeId::new("node_local"),
            anchor_path: None,
            pending_config_trust: false,
            icon: None,
        });
        hub.set_project_bots(&proj_a, std::slice::from_ref(&global_bot));
        hub.set_project_bots(&proj_b, std::slice::from_ref(&global_bot));
        hub.upsert_bot(WorldBot {
            id: global_bot.clone(),
            node_id: NodeId::new("node_local"),
            project_id: None,
            name: "Global".to_owned(),
            role: None,
            state: BotState::Idle,
            activity: ActivityKind::Idle,
            paused: false,
            project_ids: Vec::new(),
            coordinator: false,
        });
        hub.upsert_bot(WorldBot {
            id: scoped_bot.clone(),
            node_id: NodeId::new("node_local"),
            project_id: Some(proj_a.clone()),
            name: "Scoped".to_owned(),
            role: None,
            state: BotState::Idle,
            activity: ActivityKind::Idle,
            paused: false,
            project_ids: Vec::new(),
            coordinator: false,
        });
        let sess_a = SessionId::new_ulid();
        let sess_b = SessionId::new_ulid();
        hub.upsert_session(test_session(
            sess_a.clone(),
            Some(proj_a.clone()),
            Some(global_bot.clone()),
            SessionState::Acting,
            ActivityKind::Editing,
            10,
        ));
        hub.upsert_session(test_session(
            sess_b.clone(),
            Some(proj_b.clone()),
            Some(global_bot.clone()),
            SessionState::Completed,
            ActivityKind::Idle,
            20,
        ));

        let mut rx = hub.subscribe();
        assert!(hub.remove_project(&proj_a));
        assert!(!hub.remove_project(&proj_a));

        let snap = hub.snapshot();
        assert_eq!(snap.projects.len(), 1);
        assert_eq!(snap.projects[0].id, proj_b);
        assert_eq!(snap.sessions.len(), 1);
        assert_eq!(snap.sessions[0].id, sess_b);
        assert_eq!(snap.bots.len(), 1);
        assert_eq!(snap.bots[0].id, global_bot);
        assert_eq!(snap.bots[0].project_ids, vec![proj_b]);
        assert_eq!(snap.bots[0].state, BotState::Idle);

        let mut deltas = Vec::new();
        while let Ok(delta) = rx.try_recv() {
            deltas.push(delta);
        }
        assert!(deltas.iter().any(|d| matches!(
            d,
            WorldDelta::EntityRemoved { entity_kind: WorldEntityKind::Session, id }
                if id == sess_a.as_str()
        )));
        assert!(deltas.iter().any(|d| matches!(
            d,
            WorldDelta::EntityRemoved { entity_kind: WorldEntityKind::Bot, id }
                if id == scoped_bot.as_str()
        )));
        assert!(deltas.iter().any(|d| matches!(
            d,
            WorldDelta::EntityRemoved { entity_kind: WorldEntityKind::Project, id }
                if id == proj_a.as_str()
        )));
    }
}
