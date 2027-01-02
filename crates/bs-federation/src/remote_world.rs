//! Multi-node Semantic World Graph aggregator (`T8.6`, `FR-U7`).

const MAX_RECENT_FLOWS: usize = 256;
use bs_proto::{
    BotId, FlowEdge, NodeId, ProjectId, SessionId, SubagentId, WorldBot, WorldDelta, WorldEntity,
    WorldEntityKind, WorldNode, WorldProject, WorldSession, WorldSnapshot, WorldSubagent,
};
use chrono::Utc;
use std::collections::{BTreeMap, HashSet, VecDeque};
use std::sync::RwLock;
use tokio::sync::broadcast;

const AGGREGATOR_CHANNEL_CAPACITY: usize = 2048;

#[derive(Debug, Default)]
struct AggregatorState {
    nodes: BTreeMap<NodeId, WorldNode>,
    projects: BTreeMap<(NodeId, ProjectId), WorldProject>,
    bots: BTreeMap<(NodeId, Option<ProjectId>, BotId), WorldBot>,
    sessions: BTreeMap<(NodeId, SessionId), WorldSession>,
    subagents: BTreeMap<(NodeId, SubagentId), WorldSubagent>,
    recent_flows: VecDeque<FlowEdge>,
    seen_flow_ids: HashSet<String>,
}

/// Aggregates local and remote [`WorldSnapshot`] / [`WorldDelta`] streams keyed by [`NodeId`]
/// into a unified federated World Graph view for Desktop/Mobile UIs (`FR-U7`).
#[derive(Debug)]
pub struct FederatedWorldAggregator {
    state: RwLock<AggregatorState>,
    deltas_tx: broadcast::Sender<WorldDelta>,
}

impl Default for FederatedWorldAggregator {
    fn default() -> Self {
        Self::new()
    }
}

impl FederatedWorldAggregator {
    /// Creates an empty [`FederatedWorldAggregator`].
    pub fn new() -> Self {
        let (deltas_tx, _) = broadcast::channel(AGGREGATOR_CHANNEL_CAPACITY);
        Self {
            state: RwLock::new(AggregatorState::default()),
            deltas_tx,
        }
    }

    /// Subscribes to aggregated live [`WorldDelta`] events across all nodes.
    pub fn subscribe(&self) -> broadcast::Receiver<WorldDelta> {
        self.deltas_tx.subscribe()
    }

    /// Replaces the tracked World Graph state for `source_node_id` with `snapshot`.
    pub fn upsert_snapshot(&self, source_node_id: &NodeId, snapshot: WorldSnapshot) {
        let mut guard = self
            .state
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());

        // Remove stale entities previously owned by `source_node_id`.
        guard.nodes.remove(source_node_id);
        guard.projects.retain(|(nid, _), _| nid != source_node_id);
        guard.bots.retain(|(nid, _, _), _| nid != source_node_id);
        // Sessions and subagents the new snapshot no longer has get an `EntityRemoved`, so a
        // resync snapshot (sent after a lagged stream) also clears what was removed meanwhile
        // (review-3 R21).
        let stale_sessions: Vec<SessionId> = guard
            .sessions
            .keys()
            .filter(|(nid, _)| nid == source_node_id)
            .map(|(_, id)| id.clone())
            .collect();
        let stale_subagents: Vec<SubagentId> = guard
            .subagents
            .keys()
            .filter(|(nid, _)| nid == source_node_id)
            .map(|(_, id)| id.clone())
            .collect();
        guard.sessions.retain(|(nid, _), _| nid != source_node_id);
        guard.subagents.retain(|(nid, _), _| nid != source_node_id);
        let kept_sessions: HashSet<&SessionId> = snapshot.sessions.iter().map(|s| &s.id).collect();
        let kept_subagents: HashSet<&SubagentId> =
            snapshot.subagents.iter().map(|s| &s.id).collect();
        for id in stale_subagents {
            if !kept_subagents.contains(&id) {
                let _ = self.deltas_tx.send(WorldDelta::EntityRemoved {
                    entity_kind: WorldEntityKind::Subagent,
                    id: id.as_str().to_owned(),
                });
            }
        }
        for id in stale_sessions {
            if !kept_sessions.contains(&id) {
                let _ = self.deltas_tx.send(WorldDelta::EntityRemoved {
                    entity_kind: WorldEntityKind::Session,
                    id: id.as_str().to_owned(),
                });
            }
        }

        for mut node in snapshot.nodes {
            if &node.id == source_node_id || guard.nodes.is_empty() || node.id == *source_node_id {
                if node.id != *source_node_id {
                    node.id = source_node_id.clone();
                }
                guard.nodes.insert(node.id.clone(), node.clone());
                let _ = self.deltas_tx.send(WorldDelta::EntityUpserted {
                    entity: WorldEntity::Node(node),
                });
            }
        }

        for proj in snapshot.projects {
            guard
                .projects
                .insert((source_node_id.clone(), proj.id.clone()), proj.clone());
            let _ = self.deltas_tx.send(WorldDelta::EntityUpserted {
                entity: WorldEntity::Project(proj),
            });
        }

        for bot in snapshot.bots {
            guard.bots.insert(
                (
                    source_node_id.clone(),
                    bot.project_id.clone(),
                    bot.id.clone(),
                ),
                bot.clone(),
            );
            let _ = self.deltas_tx.send(WorldDelta::EntityUpserted {
                entity: WorldEntity::Bot(bot),
            });
        }

        for sess in snapshot.sessions {
            guard
                .sessions
                .insert((source_node_id.clone(), sess.id.clone()), sess.clone());
            let _ = self.deltas_tx.send(WorldDelta::EntityUpserted {
                entity: WorldEntity::Session(sess),
            });
        }

        for sub in snapshot.subagents {
            guard
                .subagents
                .insert((source_node_id.clone(), sub.id.clone()), sub.clone());
            let _ = self.deltas_tx.send(WorldDelta::EntityUpserted {
                entity: WorldEntity::Subagent(sub),
            });
        }

        for flow in snapshot.recent_flows {
            push_flow_dedup(&mut guard, flow, &self.deltas_tx);
        }
    }

    /// Applies an incremental [`WorldDelta`] originating from `source_node_id`.
    pub fn apply_delta(&self, source_node_id: &NodeId, delta: WorldDelta) {
        let mut guard = self
            .state
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());

        match &delta {
            WorldDelta::EntityUpserted { entity } => match entity {
                WorldEntity::Node(node) => {
                    guard.nodes.insert(node.id.clone(), node.clone());
                }
                WorldEntity::Project(proj) => {
                    guard
                        .projects
                        .insert((source_node_id.clone(), proj.id.clone()), proj.clone());
                }
                WorldEntity::Bot(bot) => {
                    guard.bots.insert(
                        (
                            source_node_id.clone(),
                            bot.project_id.clone(),
                            bot.id.clone(),
                        ),
                        bot.clone(),
                    );
                }
                WorldEntity::Session(sess) => {
                    guard
                        .sessions
                        .insert((source_node_id.clone(), sess.id.clone()), sess.clone());
                }
                WorldEntity::Subagent(sub) => {
                    guard
                        .subagents
                        .insert((source_node_id.clone(), sub.id.clone()), sub.clone());
                }
            },
            WorldDelta::EntityRemoved { entity_kind, id } => match entity_kind {
                WorldEntityKind::Node => {
                    guard.nodes.retain(|nid, _| nid.as_str() != id);
                }
                WorldEntityKind::Project => {
                    guard
                        .projects
                        .retain(|(nid, pid), _| nid != source_node_id || pid.as_str() != id);
                }
                WorldEntityKind::Bot => {
                    guard
                        .bots
                        .retain(|(nid, _, bid), _| nid != source_node_id || bid.as_str() != id);
                }
                WorldEntityKind::Session => {
                    guard
                        .sessions
                        .retain(|(nid, sid), _| nid != source_node_id || sid.as_str() != id);
                    guard.subagents.retain(|(nid, _), sub| {
                        nid != source_node_id || sub.session_id.as_str() != id
                    });
                }
                WorldEntityKind::Subagent => {
                    guard
                        .subagents
                        .retain(|(nid, sid), _| nid != source_node_id || sid.as_str() != id);
                }
            },
            WorldDelta::FlowEmitted { flow } => {
                push_flow_dedup(&mut guard, flow.clone(), &self.deltas_tx);
                return;
            }
            WorldDelta::ApprovalRequested { .. }
            | WorldDelta::ApprovalResolved { .. }
            | WorldDelta::SessionOutputDelta { .. }
            | WorldDelta::SessionToolStarted { .. }
            | WorldDelta::SessionToolFinished { .. }
            | WorldDelta::SessionTurnFinished { .. } => {}
        }

        let _ = self.deltas_tx.send(delta);
    }

    /// Marks `node_id` as `online = false` when its peer link disconnects and broadcasts the update.
    ///
    /// Returns `true` if `node_id` was present in the aggregator.
    pub fn mark_node_offline(&self, node_id: &NodeId) -> bool {
        let mut guard = self
            .state
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());

        let Some(node) = guard.nodes.get_mut(node_id) else {
            return false;
        };
        node.online = false;
        let updated = node.clone();

        // Prune transient subagents belonging to an unreachable node.
        let removed_subs: Vec<SubagentId> = guard
            .subagents
            .keys()
            .filter(|(nid, _)| nid == node_id)
            .map(|(_, sid)| sid.clone())
            .collect();
        for sid in removed_subs {
            guard.subagents.remove(&(node_id.clone(), sid.clone()));
            let _ = self.deltas_tx.send(WorldDelta::EntityRemoved {
                entity_kind: WorldEntityKind::Subagent,
                id: sid.into_inner(),
            });
        }

        let _ = self.deltas_tx.send(WorldDelta::EntityUpserted {
            entity: WorldEntity::Node(updated),
        });
        true
    }

    /// Completely prunes `node_id` and all of its entities from the aggregator.
    pub fn prune_node(&self, node_id: &NodeId) -> bool {
        let mut guard = self
            .state
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());

        let existed = guard.nodes.remove(node_id).is_some();
        guard.projects.retain(|(nid, _), _| nid != node_id);
        guard.bots.retain(|(nid, _, _), _| nid != node_id);
        guard.sessions.retain(|(nid, _), _| nid != node_id);
        guard.subagents.retain(|(nid, _), _| nid != node_id);

        if existed {
            let _ = self.deltas_tx.send(WorldDelta::EntityRemoved {
                entity_kind: WorldEntityKind::Node,
                id: node_id.as_str().to_owned(),
            });
        }
        existed
    }

    /// Returns a merged [`WorldSnapshot`] containing all tracked nodes, projects, bots,
    /// sessions, subagents, and recent flows.
    pub fn merged_snapshot(&self) -> WorldSnapshot {
        let guard = self
            .state
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner());

        WorldSnapshot {
            generated_at_ms: Utc::now().timestamp_millis().max(0) as u64,
            nodes: guard.nodes.values().cloned().collect(),
            projects: guard.projects.values().cloned().collect(),
            bots: guard.bots.values().cloned().collect(),
            sessions: guard.sessions.values().cloned().collect(),
            subagents: guard.subagents.values().cloned().collect(),
            recent_flows: guard.recent_flows.iter().cloned().collect(),
        }
    }

    /// Returns a [`WorldSnapshot`] scoped strictly to `node_id` (e.g., when switching islands).
    pub fn snapshot_for_node(&self, node_id: &NodeId) -> Option<WorldSnapshot> {
        let guard = self
            .state
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner());

        let node = guard.nodes.get(node_id)?.clone();
        Some(WorldSnapshot {
            generated_at_ms: Utc::now().timestamp_millis().max(0) as u64,
            nodes: vec![node],
            projects: guard
                .projects
                .iter()
                .filter(|((nid, _), _)| nid == node_id)
                .map(|(_, v)| v.clone())
                .collect(),
            bots: guard
                .bots
                .iter()
                .filter(|((nid, _, _), _)| nid == node_id)
                .map(|(_, v)| v.clone())
                .collect(),
            sessions: guard
                .sessions
                .iter()
                .filter(|((nid, _), _)| nid == node_id)
                .map(|(_, v)| v.clone())
                .collect(),
            subagents: guard
                .subagents
                .iter()
                .filter(|((nid, _), _)| nid == node_id)
                .map(|(_, v)| v.clone())
                .collect(),
            recent_flows: Vec::new(),
        })
    }
}

fn push_flow_dedup(
    guard: &mut AggregatorState,
    flow: FlowEdge,
    deltas_tx: &broadcast::Sender<WorldDelta>,
) {
    if !guard.seen_flow_ids.insert(flow.id.clone()) {
        return;
    }
    if guard.recent_flows.len() >= MAX_RECENT_FLOWS {
        if let Some(evicted) = guard.recent_flows.pop_front() {
            guard.seen_flow_ids.remove(&evicted.id);
        }
    }
    guard.recent_flows.push_back(flow.clone());
    let _ = deltas_tx.send(WorldDelta::FlowEmitted { flow });
}

#[cfg(test)]
mod tests {
    use super::*;
    use bs_proto::{ActivityKind, BotState, SessionKind, SessionState};

    #[test]
    fn multi_node_merge_and_disconnect_marks_offline() {
        let agg = FederatedWorldAggregator::new();
        let mut rx = agg.subscribe();

        let node_a = NodeId::new("node_mac");
        let node_b = NodeId::new("node_linux");
        let proj = ProjectId::new("proj_acme");

        agg.upsert_snapshot(
            &node_a,
            WorldSnapshot {
                generated_at_ms: 100,
                nodes: vec![WorldNode {
                    id: node_a.clone(),
                    name: "MacBook".to_owned(),
                    online: true,
                    os: "macos".to_owned(),
                    is_local: true,
                    last_seen_ms: Some(100),
                }],
                projects: vec![WorldProject {
                    id: proj.clone(),
                    name: "Acme".to_owned(),
                    node_id: node_a.clone(),
                    anchor_path: None,
                    pending_config_trust: false,
                    icon: None,
                }],
                bots: vec![WorldBot {
                    id: BotId::new("bot_main"),
                    node_id: node_a.clone(),
                    project_id: Some(proj.clone()),
                    name: "Main".to_owned(),
                    role: None,
                    state: BotState::Idle,
                    activity: ActivityKind::Idle,
                    paused: false,
                    project_ids: Vec::new(),
                    coordinator: false,
                }],
                sessions: Vec::new(),
                subagents: Vec::new(),
                recent_flows: Vec::new(),
            },
        );

        let sess_b = SessionId::new_ulid();
        let sub_b = SubagentId::new_ulid();
        agg.upsert_snapshot(
            &node_b,
            WorldSnapshot {
                generated_at_ms: 120,
                nodes: vec![WorldNode {
                    id: node_b.clone(),
                    name: "Linux GPU".to_owned(),
                    online: true,
                    os: "linux".to_owned(),
                    is_local: false,
                    last_seen_ms: Some(120),
                }],
                projects: vec![WorldProject {
                    id: proj.clone(),
                    name: "Acme".to_owned(),
                    node_id: node_b.clone(),
                    anchor_path: None,
                    pending_config_trust: false,
                    icon: None,
                }],
                bots: vec![WorldBot {
                    id: BotId::new("bot_gpu"),
                    node_id: node_b.clone(),
                    project_id: Some(proj.clone()),
                    name: "GPU Worker".to_owned(),
                    role: Some("Trainer".to_owned()),
                    state: BotState::Working,
                    activity: ActivityKind::RunningCli,
                    paused: false,
                    project_ids: Vec::new(),
                    coordinator: false,
                }],
                sessions: vec![WorldSession {
                    id: sess_b.clone(),
                    kind: SessionKind::Task,
                    node_id: node_b.clone(),
                    project_id: Some(proj),
                    bot_id: Some(BotId::new("bot_gpu")),
                    origin_session_id: None,
                    title: "Train model".to_owned(),
                    state: SessionState::Acting,
                    activity: ActivityKind::RunningCli,
                    worktree_branch: None,
                    harness: None,
                    progress: Some(0.4),
                    complexity: Some(4),
                    dag_steps: Vec::new(),
                    token_usage: None,
                    created_at_ms: 100,
                    updated_at_ms: 120,
                }],
                subagents: vec![WorldSubagent {
                    id: sub_b.clone(),
                    session_id: sess_b,
                    parent_subagent_id: None,
                    role: "eval".to_owned(),
                    state: SessionState::Acting,
                    activity: ActivityKind::Testing,
                }],
                recent_flows: Vec::new(),
            },
        );

        let merged = agg.merged_snapshot();
        assert_eq!(merged.nodes.len(), 2);
        assert_eq!(merged.projects.len(), 2);
        assert_eq!(merged.bots.len(), 2);
        assert_eq!(merged.sessions.len(), 1);
        assert_eq!(merged.subagents.len(), 1);

        // Live delta update on Node B
        agg.apply_delta(
            &node_b,
            WorldDelta::EntityUpserted {
                entity: WorldEntity::Bot(WorldBot {
                    id: BotId::new("bot_gpu"),
                    node_id: node_b.clone(),
                    project_id: Some(ProjectId::new("proj_acme")),
                    name: "GPU Worker".to_owned(),
                    role: Some("Trainer".to_owned()),
                    state: BotState::NeedsInput,
                    activity: ActivityKind::WaitingHuman,
                    paused: false,
                    project_ids: Vec::new(),
                    coordinator: false,
                }),
            },
        );
        let b_snap = agg
            .snapshot_for_node(&node_b)
            .expect("node_b snapshot exists");
        assert_eq!(b_snap.bots[0].state, BotState::NeedsInput);

        // Disconnect marks Node B offline and prunes transient subagents.
        assert!(agg.mark_node_offline(&node_b));
        let after_disconnect = agg.merged_snapshot();
        let node_b_view = after_disconnect
            .nodes
            .iter()
            .find(|n| n.id == node_b)
            .expect("node_b still present");
        assert!(!node_b_view.online);
        assert!(after_disconnect.subagents.is_empty());

        // Drain broadcast channel and confirm offline delta was emitted.
        let mut saw_offline_node = false;
        while let Ok(delta) = rx.try_recv() {
            if let WorldDelta::EntityUpserted {
                entity: WorldEntity::Node(n),
            } = delta
            {
                if n.id == node_b && !n.online {
                    saw_offline_node = true;
                }
            }
        }
        assert!(saw_offline_node);
    }

    #[test]
    fn resync_snapshot_removes_sessions_it_no_longer_has() {
        let agg = FederatedWorldAggregator::new();
        let node = NodeId::new("node_mac");
        let session = |id: &SessionId| WorldSession {
            id: id.clone(),
            kind: SessionKind::Task,
            node_id: node.clone(),
            project_id: None,
            bot_id: None,
            origin_session_id: None,
            title: "t".to_owned(),
            state: SessionState::Completed,
            activity: ActivityKind::Idle,
            worktree_branch: None,
            harness: None,
            progress: None,
            complexity: None,
            dag_steps: Vec::new(),
            token_usage: None,
            created_at_ms: 1,
            updated_at_ms: 1,
        };
        let gone = SessionId::new_ulid();
        let kept = SessionId::new_ulid();
        let snap = |sessions: Vec<WorldSession>| WorldSnapshot {
            generated_at_ms: 1,
            nodes: Vec::new(),
            projects: Vec::new(),
            bots: Vec::new(),
            sessions,
            subagents: Vec::new(),
            recent_flows: Vec::new(),
        };
        agg.upsert_snapshot(&node, snap(vec![session(&gone), session(&kept)]));
        let mut rx = agg.subscribe();
        agg.upsert_snapshot(&node, snap(vec![session(&kept)]));

        let mut removed = Vec::new();
        while let Ok(delta) = rx.try_recv() {
            if let WorldDelta::EntityRemoved { entity_kind, id } = delta {
                assert_eq!(entity_kind, WorldEntityKind::Session);
                removed.push(id);
            }
        }
        assert_eq!(removed, vec![gone.as_str().to_owned()]);
        assert_eq!(agg.merged_snapshot().sessions.len(), 1);
    }
}
