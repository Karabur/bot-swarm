import { getDefaultSkinClient, type SkinSdkClient } from "./ipc.js";
import type {
  ApprovalRequestState,
  BotAggregateState,
  BotFaceChoice,
  BotId,
  BotState,
  CrewSettings,
  FlowEdge,
  FlowKind,
  NodeId,
  PowerThrottleEvent,
  ProjectId,
  SessionId,
  SessionKind,
  SessionTurnView,
  SubagentTreeNode,
  WorldBot,
  WorldDelta,
  WorldNode,
  WorldProject,
  WorldSession,
  WorldSnapshot,
  WorldSubagent,
} from "./types.js";

const MAX_RECENT_FLOWS = 250;
/** Session states after which no turn of the session runs: its open turns are stale. */
const ENDED_SESSION_STATES: ReadonlySet<string> = new Set(["completed", "failed", "cancelled"]);
/** Live turns retained per session for streaming chat rendering. */
const MAX_TURNS_PER_SESSION = 50;

export interface SessionFilter {
  projectId?: ProjectId;
  botId?: BotId;
  kind?: SessionKind;
}

export interface FlowFilter {
  limit?: number;
  kind?: FlowKind;
  entityId?: string;
}

/**
 * Whether `bot` works in `projectId`. A host that sends `project_ids` lists the Projects that
 * attach the Bot; an older host does not, and there a global Bot works in every Project.
 */
export function botWorksInProject(bot: WorldBot, projectId: ProjectId): boolean {
  if (bot.project_ids) {
    return bot.project_ids.length > 0
      ? bot.project_ids.includes(projectId)
      : bot.project_id === projectId;
  }
  return bot.project_id === projectId || !bot.project_id;
}

const NO_CREW_SETTINGS: CrewSettings = { bot_order: [], project_order: [], faces: {} };

/** `items` in the order of `ids`. An item that is not in `ids` comes after them, as it was. */
function inOrder<T extends { id: string }>(items: T[], ids: string[]): T[] {
  if (ids.length === 0) return items;
  const rank = new Map(ids.map((id, index) => [id, index]));
  const rankOf = (item: T): number => rank.get(item.id) ?? ids.length;
  return items.sort((a, b) => rankOf(a) - rankOf(b));
}

/** Reactive client-side World Graph store hydrated via IPC and patched by `WorldDelta`. */
export class WorldStore {
  private readonly client: SkinSdkClient;
  private nodes = new Map<NodeId, WorldNode>();
  private projects = new Map<ProjectId, WorldProject>();
  private bots = new Map<BotId, WorldBot>();
  private sessions = new Map<SessionId, WorldSession>();
  private subagents = new Map<string, WorldSubagent>();
  private recentFlows: FlowEdge[] = [];
  private approvals = new Map<string, ApprovalRequestState>();
  private turns = new Map<SessionId, SessionTurnView[]>();
  private crew = NO_CREW_SETTINGS;
  private powerThrottle: PowerThrottleEvent = { target_fps: 60 };
  private generatedAtMs = 0;
  private listeners = new Set<() => void>();
  private version = 0;
  private unsubs: Array<() => void> = [];
  private connected = false;

  constructor(client?: SkinSdkClient) {
    this.client = client ?? getDefaultSkinClient();
  }

  /**
   * Subscribes to any store state change. Returns an unsubscribe function. `subscribe` and
   * `getVersion` are bound, so React's `useSyncExternalStore` can take them as they are.
   */
  subscribe = (listener: () => void): (() => void) => {
    this.listeners.add(listener);
    return () => {
      this.listeners.delete(listener);
    };
  };

  /** A number that grows with each state change. */
  getVersion = (): number => this.version;

  private emit(): void {
    this.version += 1;
    for (const listener of this.listeners) {
      listener();
    }
  }

  /** Fetches a fresh `WorldSnapshot` and the crew settings from Core and replaces the state. */
  async hydrate(): Promise<WorldSnapshot> {
    const [snapshot, crew] = await Promise.all([
      this.client.world_get_snapshot(),
      // The crew shows without them too: in the order it arrived, with drawn faces.
      this.client.crew_settings_get().catch(() => undefined),
    ]);
    if (crew) this.crew = crew;
    this.loadSnapshot(snapshot);
    return snapshot;
  }

  /** The user's order and faces. `setOrder` and `setFace` change them. */
  getCrewSettings(): CrewSettings {
    return this.crew;
  }

  loadCrewSettings(crew: CrewSettings): void {
    this.crew = crew;
    this.emit();
  }

  /** Stores the user's order of the Bots or the Projects. It shows at once. */
  setOrder(order: { bots?: BotId[]; projects?: ProjectId[] }): Promise<void> {
    return this.changeCrew(
      {
        ...this.crew,
        bot_order: order.bots ?? this.crew.bot_order,
        project_order: order.projects ?? this.crew.project_order,
      },
      () => this.client.crew_set_order(order),
    );
  }

  /** Stores the face the user chose for a Bot; `null` brings back the drawn one. */
  setFace(botId: BotId, face: BotFaceChoice | null): Promise<void> {
    const { [botId]: _old, ...faces } = this.crew.faces;
    return this.changeCrew(
      { ...this.crew, faces: face ? { ...faces, [botId]: face } : faces },
      () => this.client.crew_set_face({ bot_id: botId, face }),
    );
  }

  /** Shows `next` before Core stored it. After a failure Core's settings show again. */
  private async changeCrew(next: CrewSettings, save: () => Promise<CrewSettings>): Promise<void> {
    this.loadCrewSettings(next);
    try {
      await save();
    } catch (err) {
      const stored = await this.client.crew_settings_get().catch(() => undefined);
      if (stored) this.loadCrewSettings(stored);
      throw err;
    }
  }

  /** Replaces store state directly from a `WorldSnapshot` (useful in tests/previews). */
  loadSnapshot(snapshot: WorldSnapshot): void {
    this.generatedAtMs = snapshot.generated_at_ms;
    this.nodes = new Map(snapshot.nodes.map((n) => [n.id, n]));
    this.projects = new Map(snapshot.projects.map((p) => [p.id, p]));
    this.bots = new Map(snapshot.bots.map((b) => [b.id, b]));
    this.sessions = new Map(snapshot.sessions.map((s) => [s.id, s]));
    // A snapshot replaces lost deltas, but it holds no turns: a turn whose "finished" delta
    // was lost would show as running for ever. Its session's state says whether it still runs.
    for (const sessionId of this.turns.keys()) this.closeStaleTurns(sessionId);
    this.subagents = new Map(snapshot.subagents.map((sub) => [sub.id, sub]));
    this.recentFlows = [...snapshot.recent_flows]
      .sort((a, b) => b.timestamp_ms - a.timestamp_ms)
      .slice(0, MAX_RECENT_FLOWS);
    this.emit();
  }

  /**
   * Hydrates and attaches live `bs://world-delta`, `bs://world-resync`, `bs://power-throttle`,
   * and `bs://skin-reload` listeners.
   */
  async connect(): Promise<void> {
    if (this.connected) {
      return;
    }
    this.connected = true;
    const [unsubDelta, unsubResync, unsubThrottle, unsubReload] = await Promise.all([
      this.client.onWorldDelta((delta) => this.applyDelta(delta)),
      this.client.onWorldResync((snapshot) => this.loadSnapshot(snapshot)),
      this.client.onPowerThrottle((ev) => this.applyPowerThrottle(ev)),
      this.client.onSkinReload(() => {
        void this.hydrate();
      }),
    ]);
    this.unsubs = [unsubDelta, unsubResync, unsubThrottle, unsubReload];
    await this.hydrate();
  }

  /** Detaches all event listeners cleanly. */
  disconnect(): void {
    for (const unsub of this.unsubs) {
      unsub();
    }
    this.unsubs = [];
    this.connected = false;
  }

  /** Disconnects and reconnects, re-hydrating the snapshot (for `<1s` hot-reload). */
  async reconnect(): Promise<void> {
    this.disconnect();
    await this.connect();
  }

  applyPowerThrottle(ev: PowerThrottleEvent): void {
    this.powerThrottle = { ...ev };
    this.emit();
  }

  /** Applies an incremental `WorldDelta` mutation and notifies subscribers. */
  applyDelta(delta: WorldDelta): void {
    switch (delta.type) {
      case "entity_upserted": {
        const { entity } = delta;
        switch (entity.entity_kind) {
          case "node": {
            const { entity_kind: _k, ...node } = entity;
            this.nodes.set(node.id, node);
            break;
          }
          case "project": {
            const { entity_kind: _k, ...project } = entity;
            this.projects.set(project.id, project);
            break;
          }
          case "bot": {
            const { entity_kind: _k, ...bot } = entity;
            this.bots.set(bot.id, bot);
            break;
          }
          case "session": {
            const { entity_kind: _k, ...session } = entity;
            this.sessions.set(session.id, session);
            this.closeStaleTurns(session.id);
            break;
          }
          case "subagent": {
            const { entity_kind: _k, ...subagent } = entity;
            this.subagents.set(subagent.id, subagent);
            break;
          }
        }
        break;
      }
      case "entity_removed": {
        switch (delta.entity_kind) {
          case "node":
            this.nodes.delete(delta.id);
            break;
          case "project":
            this.projects.delete(delta.id);
            break;
          case "bot":
            this.bots.delete(delta.id);
            break;
          case "session":
            this.sessions.delete(delta.id);
            break;
          case "subagent":
            this.subagents.delete(delta.id);
            break;
        }
        break;
      }
      case "flow_emitted": {
        const filtered = this.recentFlows.filter((f) => f.id !== delta.flow.id);
        this.recentFlows = [delta.flow, ...filtered]
          .sort((a, b) => b.timestamp_ms - a.timestamp_ms)
          .slice(0, MAX_RECENT_FLOWS);
        break;
      }
      case "approval_requested": {
        this.approvals.set(delta.change_req_id, {
          change_req_id: delta.change_req_id,
          target_package_id: delta.target_package_id,
          rationale: delta.rationale,
          bot_id: delta.bot_id,
          session_id: delta.session_id,
          resolved: false,
        });
        break;
      }
      case "session_output_delta": {
        const turn = this.ensureTurn(delta.session_id, delta.turn_id);
        // A continuation chunk is a streamed token delta of the current message; any other
        // chunk is a new whole harness message, separated from earlier ones.
        if (delta.channel === "assistant") {
          turn.assistant_text = !turn.assistant_text
            ? delta.text
            : delta.continuation
              ? `${turn.assistant_text}${delta.text}`
              : `${turn.assistant_text}\n\n${delta.text}`;
        } else {
          turn.thinking_text = !turn.thinking_text
            ? delta.text
            : delta.continuation
              ? `${turn.thinking_text}${delta.text}`
              : `${turn.thinking_text}\n${delta.text}`;
        }
        break;
      }
      case "session_turn_finished": {
        const turn = this.ensureTurn(delta.session_id, delta.turn_id);
        turn.finished = true;
        turn.final_state = delta.final_state;
        turn.assistant_text = delta.output_text;
        break;
      }
      case "approval_resolved": {
        const existing = this.approvals.get(delta.change_req_id);
        if (existing) {
          this.approvals.set(delta.change_req_id, {
            ...existing,
            resolved: true,
            approved: delta.approved,
            reviewer_note: delta.reviewer_note,
          });
        } else {
          this.approvals.set(delta.change_req_id, {
            change_req_id: delta.change_req_id,
            target_package_id: "",
            rationale: "",
            resolved: true,
            approved: delta.approved,
            reviewer_note: delta.reviewer_note,
          });
        }
        break;
      }
    }
    this.emit();
  }

  /**
   * Marks the open turns of `sessionId` finished when the session ended or is gone. A turn
   * that really finishes later still gets its final text from its own delta.
   */
  private closeStaleTurns(sessionId: SessionId): void {
    const session = this.sessions.get(sessionId);
    if (session && !ENDED_SESSION_STATES.has(session.state)) return;
    for (const turn of this.turns.get(sessionId) ?? []) turn.finished = true;
  }

  private ensureTurn(sessionId: SessionId, turnId: string): SessionTurnView {
    const list = this.turns.get(sessionId) ?? [];
    let turn = list.find((t) => t.turn_id === turnId);
    if (!turn) {
      turn = {
        session_id: sessionId,
        turn_id: turnId,
        assistant_text: "",
        thinking_text: "",
        finished: false,
        started_at_ms: Date.now(),
      };
      list.push(turn);
      if (list.length > MAX_TURNS_PER_SESSION) {
        list.splice(0, list.length - MAX_TURNS_PER_SESSION);
      }
      this.turns.set(sessionId, list);
    }
    return turn;
  }

  /** Live and finished agent turns of `sessionId`, oldest first (streamed via deltas). */
  getSessionTurns(sessionId: SessionId): SessionTurnView[] {
    return (this.turns.get(sessionId) ?? []).map((t) => ({ ...t }));
  }

  /** The most recent turn of `sessionId`, if any delta has been received for it. */
  getLatestTurn(sessionId: SessionId): SessionTurnView | undefined {
    const list = this.turns.get(sessionId);
    const last = list?.[list.length - 1];
    return last ? { ...last } : undefined;
  }

  getSnapshot(): WorldSnapshot {
    return {
      generated_at_ms: this.generatedAtMs,
      nodes: this.getNodes(),
      projects: this.getProjects(),
      bots: this.getBots(),
      sessions: this.getSessions(),
      subagents: Array.from(this.subagents.values()),
      recent_flows: [...this.recentFlows],
    };
  }

  getNodes(): WorldNode[] {
    return Array.from(this.nodes.values());
  }

  /** The Projects, in the user's order. */
  getProjects(nodeId?: NodeId): WorldProject[] {
    const all = inOrder(Array.from(this.projects.values()), this.crew.project_order);
    if (!nodeId) {
      return all;
    }
    return all.filter((p) => p.node_id === nodeId);
  }

  /**
   * The Bots, in the user's order. Before the user sets one, the coordinator (Crewmate) is
   * first and the others are in the order they arrived.
   */
  getBots(projectId?: ProjectId | null): WorldBot[] {
    const arrived = Array.from(this.bots.values()).sort(
      (a, b) => Number(b.coordinator === true) - Number(a.coordinator === true),
    );
    const all = inOrder(arrived, this.crew.bot_order);
    if (projectId === undefined) {
      return all;
    }
    if (projectId === null) {
      return all.filter((b) => !b.project_id);
    }
    return all.filter((b) => botWorksInProject(b, projectId));
  }

  /** The Bot to ask when the user does not know whom: the coordinator, else the first Bot. */
  getLeadBot(projectId?: ProjectId | null): WorldBot | undefined {
    const bots = this.getBots(projectId);
    return bots.find((b) => b.coordinator === true) ?? bots[0];
  }

  getBotAggregateState(botId: BotId): BotAggregateState {
    const bot = this.bots.get(botId);
    const sessions = this.getSessions({ botId });
    const activeSessions = sessions.filter(
      (s) =>
        s.state === "queued" ||
        s.state === "thinking" ||
        s.state === "acting" ||
        s.state === "waiting_input",
    );

    let state: BotState = bot?.state ?? "idle";
    if (bot?.paused) {
      state = "paused";
    } else if (bot?.state === "pending_config_trust") {
      state = "pending_config_trust";
    } else if (activeSessions.some((s) => s.state === "waiting_input")) {
      state = "needs_input";
    } else if (activeSessions.length > 0 && state === "idle") {
      state = "working";
    }

    return {
      bot,
      state,
      activeSessionCount: activeSessions.length,
      sessions,
    };
  }

  getSessions(filter?: SessionFilter): WorldSession[] {
    let result = Array.from(this.sessions.values());
    if (filter?.projectId !== undefined) {
      result = result.filter((s) => s.project_id === filter.projectId);
    }
    if (filter?.botId !== undefined) {
      result = result.filter((s) => s.bot_id === filter.botId);
    }
    if (filter?.kind !== undefined) {
      result = result.filter((s) => s.kind === filter.kind);
    }
    return result.sort((a, b) => b.updated_at_ms - a.updated_at_ms);
  }

  getSession(sessionId: SessionId): WorldSession | undefined {
    return this.sessions.get(sessionId);
  }

  getSubagentTree(sessionId: SessionId): SubagentTreeNode[] {
    const items = Array.from(this.subagents.values()).filter(
      (s) => s.session_id === sessionId,
    );
    const nodeMap = new Map<string, SubagentTreeNode>();
    for (const item of items) {
      nodeMap.set(item.id, { subagent: item, children: [] });
    }
    const roots: SubagentTreeNode[] = [];
    for (const item of items) {
      const treeNode = nodeMap.get(item.id);
      if (!treeNode) continue;
      if (item.parent_subagent_id && nodeMap.has(item.parent_subagent_id)) {
        nodeMap.get(item.parent_subagent_id)?.children.push(treeNode);
      } else {
        roots.push(treeNode);
      }
    }
    return roots;
  }

  getRecentFlows(limitOrFilter?: number | FlowFilter): FlowEdge[] {
    let items = this.recentFlows;
    let limit = 50;
    if (typeof limitOrFilter === "number") {
      limit = limitOrFilter;
    } else if (limitOrFilter) {
      if (limitOrFilter.kind) {
        items = items.filter((f) => f.kind === limitOrFilter.kind);
      }
      if (limitOrFilter.entityId) {
        const eid = limitOrFilter.entityId;
        items = items.filter((f) => f.from_id === eid || f.to_id === eid);
      }
      if (limitOrFilter.limit !== undefined) {
        limit = limitOrFilter.limit;
      }
    }
    return items.slice(0, Math.max(0, limit));
  }

  getPendingApprovals(): ApprovalRequestState[] {
    return Array.from(this.approvals.values()).filter((a) => !a.resolved);
  }

  getAllApprovals(): ApprovalRequestState[] {
    return Array.from(this.approvals.values());
  }

  getPowerThrottle(): PowerThrottleEvent {
    return { ...this.powerThrottle };
  }
}

let defaultStore: WorldStore | null = null;

/** Returns the shared default `WorldStore` instance. */
export function getDefaultWorldStore(): WorldStore {
  if (!defaultStore) {
    defaultStore = new WorldStore(getDefaultSkinClient());
  }
  return defaultStore;
}
