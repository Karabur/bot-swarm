import type {
  LaunchCatalogItemParams,
  MobileRpcTransport,
  SubmitSignedApprovalParams,
} from "./rpc.js";
import type {
  ActiveModal,
  HlcTimestamp,
  MobileTab,
  PairedPeerRecord,
  RemoteNodeStatus,
  RemotePendingApprovalsBundle,
  RemoteSessionControlAction,
  SessionState,
  VaultLockState,
  WireGroupMessage,
  WorldBot,
  WorldDelta,
  WorldNode,
  WorldProject,
  WorldSession,
  WorldSnapshot,
  WorldSubagent,
} from "./types.js";

const ACTIVE_SESSION_STATES = new Set<SessionState>([
  "queued",
  "thinking",
  "acting",
  "waiting_input",
  "waiting_subagents",
]);

export function isSessionActive(state: SessionState): boolean {
  return ACTIVE_SESSION_STATES.has(state);
}

/** Strict HTML escaping for any untrusted remote or user string. */
export function escapeHtml(value: unknown): string {
  const str = value === null || value === undefined ? "" : String(value);
  return str
    .replaceAll("&", "&amp;")
    .replaceAll("<", "&lt;")
    .replaceAll(">", "&gt;")
    .replaceAll('"', "&quot;")
    .replaceAll("'", "&#39;");
}

/**
 * Safely renders a small markdown subset (fenced code, inline code, bold, `@mentions`, line breaks)
 * by escaping all HTML before emitting fixed safe tags.
 */
export function renderSafeMarkdown(raw: string): string {
  let escaped = escapeHtml(raw);
  const blocks: string[] = [];

  const reserve = (html: string): string => {
    const idx = blocks.length;
    blocks.push(html);
    return `\u0000BLOCK_${idx}\u0000`;
  };

  escaped = escaped.replace(
    /```[a-zA-Z0-9_-]*\n?([\s\S]*?)```/g,
    (_m, code: string) => reserve(`<pre class="md-pre"><code>${code}</code></pre>`),
  );

  escaped = escaped.replace(
    /`([^`\n]+)`/g,
    (_m, code: string) => reserve(`<code class="md-code">${code}</code>`),
  );

  escaped = escaped.replace(/\*\*([^*\n]+)\*\*/g, "<strong>$1</strong>");
  escaped = escaped.replace(
    /(^|[\s(])@([a-zA-Z0-9_-]+)/g,
    '$1<span class="md-mention">@$2</span>',
  );
  escaped = escaped.replaceAll("\n", "<br />");

  return escaped.replace(/\u0000BLOCK_(\d+)\u0000/g, (_m, idxStr: string) => {
    return blocks[Number(idxStr)] ?? "";
  });
}

/**
 * The UI selection for a Project's shared group chat. The wire channel id is
 * `groupChannelId(projectId)`; other selections are Bot ids (a direct channel with that Bot).
 */
export const WORKSPACE_CHANNEL = "workspace";

/**
 * Canonical group chat channel id, the same one the desktop uses, so both clients share one
 * conversation: `proj:<project_id>:workspace` (bs-core `project_channel_id`), or
 * `global:workspace` when no Project is selected (review-3 U24).
 */
export function groupChannelId(projectId: string | null | undefined): string {
  return projectId ? `proj:${projectId}:${WORKSPACE_CHANNEL}` : `global:${WORKSPACE_CHANNEL}`;
}

export function slugFromBot(bot: WorldBot): string {
  const base = bot.name.trim().toLowerCase().replace(/[^a-z0-9_-]+/g, "-");
  return base.replace(/^-+|-+$/g, "") || bot.id;
}

export function extractMentions(body: string): string[] {
  const seen = new Set<string>();
  const out: string[] = [];
  const regex = /(?:^|[\s(])@([a-zA-Z0-9_-]+)/g;
  let match: RegExpExecArray | null;
  while ((match = regex.exec(body)) !== null) {
    const slug = match[1];
    if (slug && !seen.has(slug)) {
      seen.add(slug);
      out.push(slug);
    }
  }
  return out;
}

export function formatShortSha(sha: string): string {
  return sha.length > 12 ? `${sha.slice(0, 12)}…` : sha;
}

export function formatTime(ms: number): string {
  if (!Number.isFinite(ms) || ms <= 0) {
    return "";
  }
  try {
    return new Date(ms).toLocaleTimeString([], {
      hour: "2-digit",
      minute: "2-digit",
    });
  } catch {
    return "";
  }
}

function hlcComparable(hlc: HlcTimestamp | string): string {
  if (typeof hlc === "string") {
    return hlc;
  }
  const wall = String(hlc.wall_ms).padStart(16, "0");
  const logical = String(hlc.logical).padStart(6, "0");
  return `${wall}:${logical}:${hlc.node_id}`;
}

function upsertById<T extends { id: string }>(list: T[], item: T): T[] {
  const idx = list.findIndex((existing) => existing.id === item.id);
  if (idx === -1) {
    return [...list, item];
  }
  const next = list.slice();
  next[idx] = item;
  return next;
}

export interface MobileState {
  activeTab: MobileTab;
  activeModal: ActiveModal;
  snapshot: WorldSnapshot;
  nodeStatuses: RemoteNodeStatus[];
  approvals: RemotePendingApprovalsBundle[];
  selectedNodeId: string | null;
  selectedProjectId: string | null;
  selectedChannel: string;
  messagesByChannel: Record<string, WireGroupMessage[]>;
  loading: boolean;
  errorMessage: string | null;
  statusBanner: string | null;
  unsealErrorByNode: Record<string, string | null>;
}

/**
 * Why the store changed: `"ui"` for the user's own actions and their results, `"world"` for
 * streamed World deltas and background refreshes. The shell paints `"ui"` changes at once and
 * batches `"world"` changes, so a busy stream does not repaint on every event.
 */
export type StoreChange = "ui" | "world";

/** Reactive application store for the fixed-UI Mobile Remote Client. */
export class MobileStore {
  readonly rpc: MobileRpcTransport;
  private listeners = new Set<(change: StoreChange) => void>();
  private unlistenDeltas: (() => void) | null = null;
  private state: MobileState;

  constructor(rpc: MobileRpcTransport) {
    this.rpc = rpc;
    this.state = {
      activeTab: "chat",
      activeModal: null,
      snapshot: {
        generated_at_ms: 0,
        nodes: [],
        projects: [],
        bots: [],
        sessions: [],
        subagents: [],
        recent_flows: [],
      },
      nodeStatuses: [],
      approvals: [],
      selectedNodeId: null,
      selectedProjectId: null,
      selectedChannel: WORKSPACE_CHANNEL,
      messagesByChannel: {},
      loading: false,
      errorMessage: null,
      statusBanner: null,
      unsealErrorByNode: {},
    };
  }

  getState(): MobileState {
    return this.state;
  }

  subscribe(listener: (change: StoreChange) => void): () => void {
    this.listeners.add(listener);
    return () => {
      this.listeners.delete(listener);
    };
  }

  private notify(change: StoreChange = "ui"): void {
    for (const listener of this.listeners) {
      listener(change);
    }
  }

  private channelCacheKey(
    nodeId: string,
    projectId: string | null,
    channelId: string,
  ): string {
    return `${nodeId}::${projectId ?? ""}::${channelId}`;
  }

  async bootstrap(): Promise<void> {
    this.state = { ...this.state, loading: true, errorMessage: null };
    this.notify();

    try {
      if (!this.unlistenDeltas) {
        this.unlistenDeltas = await this.rpc.subscribeWorldDeltas(
          (delta) => {
            this.applyWorldDelta(delta);
          },
          (snapshot) => {
            this.applySnapshot(snapshot, "world");
          },
        );
      }

      const [snapshot, nodeStatuses, approvals] = await Promise.all([
        this.rpc.getWorldSnapshot(),
        this.rpc.listNodesStatus(),
        this.rpc.listPendingApprovals(),
      ]);

      this.state = {
        ...this.state,
        nodeStatuses,
        approvals,
        loading: false,
      };
      this.applySnapshot(snapshot);
      await this.syncActiveChat();
    } catch (err) {
      this.state = {
        ...this.state,
        loading: false,
        errorMessage: err instanceof Error ? err.message : String(err),
      };
      this.notify();
    }
  }

  async destroy(): Promise<void> {
    if (this.unlistenDeltas) {
      this.unlistenDeltas();
      this.unlistenDeltas = null;
    }
  }

  async refreshAll(): Promise<void> {
    try {
      const [snapshot, nodeStatuses, approvals] = await Promise.all([
        this.rpc.getWorldSnapshot(),
        this.rpc.listNodesStatus(),
        this.rpc.listPendingApprovals(),
      ]);
      this.state = {
        ...this.state,
        nodeStatuses,
        approvals,
        errorMessage: null,
      };
      this.applySnapshot(snapshot);
      await this.syncActiveChat();
    } catch (err) {
      this.state = {
        ...this.state,
        errorMessage: err instanceof Error ? err.message : String(err),
      };
      this.notify();
    }
  }

  async refreshApprovals(): Promise<void> {
    try {
      const approvals = await this.rpc.listPendingApprovals();
      this.state = { ...this.state, approvals };
      this.notify("world");
    } catch {
      // Keep existing approvals if background refresh fails.
    }
  }

  applySnapshot(snapshot: WorldSnapshot, change: StoreChange = "ui"): void {
    const validNodes = snapshot.nodes;
    let selectedNodeId = this.state.selectedNodeId;
    if (!selectedNodeId || !validNodes.some((n) => n.id === selectedNodeId)) {
      selectedNodeId = validNodes[0]?.id ?? null;
    }

    const projectsOnNode = snapshot.projects.filter(
      (p) => p.node_id === selectedNodeId,
    );
    let selectedProjectId = this.state.selectedProjectId;
    if (
      !selectedProjectId ||
      !projectsOnNode.some((p) => p.id === selectedProjectId)
    ) {
      selectedProjectId = projectsOnNode[0]?.id ?? null;
    }

    this.state = {
      ...this.state,
      snapshot,
      selectedNodeId,
      selectedProjectId,
    };
    this.notify(change);
  }

  applyWorldDelta(delta: WorldDelta): void {
    const snap = this.state.snapshot;
    if (delta.type === "entity_upserted") {
      const entity = delta.entity;
      let nextSnap: WorldSnapshot = snap;
      switch (entity.entity_kind) {
        case "node": {
          const { entity_kind: _k, ...node } = entity;
          nextSnap = { ...snap, nodes: upsertById<WorldNode>(snap.nodes, node) };
          break;
        }
        case "project": {
          const { entity_kind: _k, ...project } = entity;
          nextSnap = {
            ...snap,
            projects: upsertById<WorldProject>(snap.projects, project),
          };
          break;
        }
        case "bot": {
          const { entity_kind: _k, ...bot } = entity;
          nextSnap = { ...snap, bots: upsertById<WorldBot>(snap.bots, bot) };
          break;
        }
        case "session": {
          const { entity_kind: _k, ...session } = entity;
          nextSnap = {
            ...snap,
            sessions: upsertById<WorldSession>(snap.sessions, session),
          };
          break;
        }
        case "subagent": {
          const { entity_kind: _k, ...subagent } = entity;
          nextSnap = {
            ...snap,
            subagents: upsertById<WorldSubagent>(snap.subagents, subagent),
          };
          break;
        }
      }
      this.applySnapshot(nextSnap, "world");
      return;
    }

    if (delta.type === "entity_removed") {
      let nextSnap: WorldSnapshot = snap;
      switch (delta.entity_kind) {
        case "node":
          nextSnap = {
            ...snap,
            nodes: snap.nodes.filter((n) => n.id !== delta.id),
          };
          break;
        case "project":
          nextSnap = {
            ...snap,
            projects: snap.projects.filter((p) => p.id !== delta.id),
          };
          break;
        case "bot":
          nextSnap = {
            ...snap,
            bots: snap.bots.filter((b) => b.id !== delta.id),
          };
          break;
        case "session":
          nextSnap = {
            ...snap,
            sessions: snap.sessions.filter((s) => s.id !== delta.id),
          };
          break;
        case "subagent":
          nextSnap = {
            ...snap,
            subagents: snap.subagents.filter((s) => s.id !== delta.id),
          };
          break;
      }
      this.applySnapshot(nextSnap, "world");
      return;
    }

    if (delta.type === "flow_emitted") {
      const deduped = snap.recent_flows.filter((f) => f.id !== delta.flow.id);
      const nextFlows = [...deduped, delta.flow].slice(-100);
      this.state = {
        ...this.state,
        snapshot: { ...snap, recent_flows: nextFlows },
      };
      this.notify("world");
      return;
    }

    if (delta.type === "approval_requested") {
      const alreadyExists = this.state.approvals.some((bundle) =>
        bundle.change_requests.some((r) => r.req_id === delta.change_req_id),
      );
      if (!alreadyExists) {
        const inferredNodeId =
          snap.sessions.find((s) => s.id === delta.session_id)?.node_id ??
          snap.bots.find((b) => b.id === delta.bot_id)?.node_id ??
          this.state.selectedNodeId ??
          "node_unknown";
        const bundles = structuredClone(this.state.approvals);
        let targetBundle = bundles.find((b) => b.node_id === inferredNodeId);
        if (!targetBundle) {
          targetBundle = {
            node_id: inferredNodeId,
            change_requests: [],
            untrusted_configs: [],
            askpass_prompts: [],
          };
          bundles.push(targetBundle);
        }
        targetBundle.change_requests.push({
          req_id: delta.change_req_id,
          target_package_id: delta.target_package_id,
          rationale: delta.rationale,
          diff_text: "",
          permission_delta: {
            added_exec: [],
            removed_exec: [],
            added_net: [],
            removed_net: [],
            added_fs: [],
            removed_fs: [],
          },
          payload_sha256: "",
          created_at_ms: Date.now(),
        });
        this.state = { ...this.state, approvals: bundles };
      }
      this.notify("world");
      void this.refreshApprovals();
      return;
    }

    if (delta.type === "approval_resolved") {
      const nextApprovals = this.state.approvals.map((bundle) => ({
        ...bundle,
        change_requests: bundle.change_requests.filter(
          (req) => req.req_id !== delta.change_req_id,
        ),
      }));
      this.state = { ...this.state, approvals: nextApprovals };
      this.notify("world");
    }
  }

  setActiveTab(tab: MobileTab): void {
    this.state = { ...this.state, activeTab: tab };
    this.notify();
  }

  openModal(modal: ActiveModal): void {
    this.state = { ...this.state, activeModal: modal };
    this.notify();
  }

  clearMessagesBanner(): void {
    if (this.state.errorMessage || this.state.statusBanner) {
      this.state = { ...this.state, errorMessage: null, statusBanner: null };
      this.notify();
    }
  }

  setError(message: string | null): void {
    this.state = { ...this.state, errorMessage: message };
    this.notify();
  }

  setStatusBanner(message: string | null): void {
    this.state = { ...this.state, statusBanner: message };
    this.notify();
  }

  async selectNode(nodeId: string): Promise<void> {
    const projects = this.getProjectsForNode(nodeId);
    this.state = {
      ...this.state,
      selectedNodeId: nodeId,
      selectedProjectId: projects[0]?.id ?? null,
      selectedChannel: WORKSPACE_CHANNEL,
    };
    this.notify();
    await this.syncActiveChat();
  }

  async selectProject(projectId: string | null): Promise<void> {
    this.state = {
      ...this.state,
      selectedProjectId: projectId,
      selectedChannel: WORKSPACE_CHANNEL,
    };
    this.notify();
    await this.syncActiveChat();
  }

  async selectChannel(channel: string): Promise<void> {
    this.state = { ...this.state, selectedChannel: channel };
    this.notify();
    await this.syncActiveChat();
  }

  getSelectedNode(): WorldNode | null {
    return (
      this.state.snapshot.nodes.find(
        (n) => n.id === this.state.selectedNodeId,
      ) ?? null
    );
  }

  getProjectsForNode(nodeId?: string | null): WorldProject[] {
    const targetNode = nodeId ?? this.state.selectedNodeId;
    if (!targetNode) {
      return this.state.snapshot.projects;
    }
    return this.state.snapshot.projects.filter((p) => p.node_id === targetNode);
  }

  getBotsForScope(
    nodeId?: string | null,
    projectId?: string | null,
  ): WorldBot[] {
    const targetNode = nodeId ?? this.state.selectedNodeId;
    const targetProject =
      projectId === undefined ? this.state.selectedProjectId : projectId;
    return this.state.snapshot.bots.filter((b) => {
      if (targetNode && b.node_id !== targetNode) {
        return false;
      }
      if (targetProject && b.project_id && b.project_id !== targetProject) {
        return false;
      }
      return true;
    });
  }

  /** The wire channel id of the current selection (a canonical group id, or a Bot id). */
  getActiveChannelId(): string {
    return this.wireChannelId(this.state.selectedProjectId, this.state.selectedChannel);
  }

  private wireChannelId(projectId: string | null, selection: string): string {
    return selection === WORKSPACE_CHANNEL ? groupChannelId(projectId) : selection;
  }

  getChannelMessages(
    nodeId?: string | null,
    projectId?: string | null,
    channel?: string,
  ): WireGroupMessage[] {
    const n = nodeId ?? this.state.selectedNodeId;
    if (!n) {
      return [];
    }
    const p =
      projectId === undefined ? this.state.selectedProjectId : projectId;
    const ch = this.wireChannelId(p, channel ?? this.state.selectedChannel);
    return this.state.messagesByChannel[this.channelCacheKey(n, p, ch)] ?? [];
  }

  getRunningTaskCount(): number {
    return this.state.snapshot.sessions.filter(
      (s) =>
        (s.kind === "task" || s.kind === "automation") &&
        isSessionActive(s.state),
    ).length;
  }

  getPendingApprovalCount(): number {
    return this.state.approvals.reduce(
      (acc, bundle) =>
        acc +
        bundle.change_requests.length +
        bundle.untrusted_configs.length +
        bundle.askpass_prompts.length,
      0,
    );
  }

  getLockedVaultCount(): number {
    return this.state.nodeStatuses.filter((s) => s.vault_state === "locked")
      .length;
  }

  async syncActiveChat(): Promise<void> {
    const nodeId = this.state.selectedNodeId;
    if (!nodeId) {
      return;
    }
    const projectId = this.state.selectedProjectId;
    const channelId = this.getActiveChannelId();
    const messages = await this.rpc.syncChatMessages(
      nodeId,
      channelId,
      projectId,
    );
    const key = this.channelCacheKey(nodeId, projectId, channelId);
    const sorted = messages.slice().sort((a, b) => {
      const cmp = hlcComparable(a.hlc).localeCompare(hlcComparable(b.hlc));
      return cmp !== 0 ? cmp : a.created_at_ms - b.created_at_ms;
    });
    this.state = {
      ...this.state,
      messagesByChannel: {
        ...this.state.messagesByChannel,
        [key]: sorted,
      },
    };
    this.notify();
  }

  async sendChatMessage(body: string, mentions?: string[]): Promise<void> {
    const nodeId = this.state.selectedNodeId;
    if (!nodeId || !body.trim()) {
      return;
    }
    const projectId = this.state.selectedProjectId;
    const selection = this.state.selectedChannel;
    const channelId = this.getActiveChannelId();
    const botId = selection === WORKSPACE_CHANNEL ? null : selection;
    const parsedMentions = mentions ?? extractMentions(body);

    const res = await this.rpc.sendChatMessage({
      nodeId,
      channelId,
      projectId,
      botId,
      body,
      mentions: parsedMentions,
    });

    const key = this.channelCacheKey(nodeId, projectId, channelId);
    const existing = this.state.messagesByChannel[key] ?? [];
    if (!existing.some((m) => m.msg_id === res.msg_id)) {
      const nextMsg: WireGroupMessage = {
        msg_id: res.msg_id,
        channel_id: channelId,
        project_id: projectId,
        hlc: res.hlc,
        origin_node_id: "mobile_client",
        sender_kind: "human",
        sender_id: "admin",
        body,
        mentions: parsedMentions,
        reply_to_msg_id: null,
        created_at_ms: Date.now(),
      };
      this.state = {
        ...this.state,
        messagesByChannel: {
          ...this.state.messagesByChannel,
          [key]: [...existing, nextMsg],
        },
      };
      this.notify();
    }
    // The message is stored; a failed reload must not look like a failed send.
    try {
      await this.syncActiveChat();
    } catch (err) {
      this.setError(err instanceof Error ? err.message : String(err));
    }
  }

  async pairNode(uri: string): Promise<PairedPeerRecord> {
    const peer = await this.rpc.pairNode(uri);
    this.state = {
      ...this.state,
      statusBanner: `Paired ${peer.peer_id} (${peer.last_endpoint ?? "mTLS"})`,
      activeModal: null,
    };
    await this.refreshAll();
    return peer;
  }

  async setNodePaused(nodeId: string, paused: boolean): Promise<void> {
    const res = await this.rpc.setNodePaused(nodeId, paused);
    const nextStatuses = this.state.nodeStatuses.map((st) =>
      st.node_id === nodeId ? { ...st, paused: res.paused } : st,
    );
    const nextBots = this.state.snapshot.bots.map((bot) =>
      bot.node_id === nodeId
        ? { ...bot, paused: res.paused, state: res.paused ? ("paused" as const) : ("idle" as const) }
        : bot,
    );
    this.state = {
      ...this.state,
      nodeStatuses: nextStatuses,
      snapshot: { ...this.state.snapshot, bots: nextBots },
      statusBanner: res.paused
        ? `Paused all bots on ${nodeId}`
        : `Resumed bots on ${nodeId}`,
    };
    this.notify();
  }

  async unsealVault(
    nodeId: string,
    passphrase: string,
  ): Promise<{ ok: boolean; lock_state: VaultLockState; error?: string | null }> {
    let res: { ok: boolean; lock_state: VaultLockState; error?: string | null };
    try {
      res = await this.rpc.unsealVault(nodeId, passphrase);
    } catch (err) {
      // A transport error leaves the vault as it was; show it on the unlock panel.
      const current =
        this.state.nodeStatuses.find((st) => st.node_id === nodeId)?.vault_state ?? "locked";
      res = {
        ok: false,
        lock_state: current,
        error: err instanceof Error ? err.message : String(err),
      };
    }
    const nextStatuses = this.state.nodeStatuses.map((st) =>
      st.node_id === nodeId ? { ...st, vault_state: res.lock_state } : st,
    );
    this.state = {
      ...this.state,
      nodeStatuses: nextStatuses,
      unsealErrorByNode: {
        ...this.state.unsealErrorByNode,
        [nodeId]: res.ok ? null : (res.error ?? "Failed to unseal vault"),
      },
      statusBanner: res.ok ? `Vault unlocked on ${nodeId}` : this.state.statusBanner,
    };
    this.notify();
    return res;
  }

  /**
   * Signs and submits an approval decision. Throws if the transport fails or the node does not
   * accept it, so the caller can keep the card and show the reason.
   */
  async submitSignedApproval(
    params: SubmitSignedApprovalParams,
  ): Promise<{ req_id: string; accepted: boolean; error?: string | null }> {
    const res = await this.rpc.submitSignedApproval(params);
    if (!res.accepted) {
      throw new Error(res.error ?? "The node did not accept the decision");
    }
    const nextApprovals = this.state.approvals.map((bundle) =>
      bundle.node_id === params.nodeId
        ? {
            ...bundle,
            change_requests: bundle.change_requests.filter(
              (req) => req.req_id !== params.reqId,
            ),
          }
        : bundle,
    );
    const nextStatuses = this.state.nodeStatuses.map((st) =>
      st.node_id === params.nodeId
        ? {
            ...st,
            pending_approval_count: Math.max(0, st.pending_approval_count - 1),
          }
        : st,
    );
    this.state = {
      ...this.state,
      approvals: nextApprovals,
      nodeStatuses: nextStatuses,
      statusBanner: params.approved
        ? `Approved ${params.reqId}`
        : `Rejected ${params.reqId}`,
    };
    this.notify();
    return res;
  }

  async spinOffTask(params: {
    title: string;
    prompt: string;
    botId: string;
    useWorktree: boolean;
    originSessionId?: string | null;
  }): Promise<{ session_id: string }> {
    const nodeId = this.state.selectedNodeId;
    if (!nodeId) {
      throw new Error("No target node selected");
    }
    const res = await this.rpc.spinOffTask({
      nodeId,
      projectId: this.state.selectedProjectId,
      botId: params.botId,
      originSessionId: params.originSessionId ?? null,
      title: params.title,
      prompt: params.prompt,
      useWorktree: params.useWorktree,
    });
    this.state = {
      ...this.state,
      statusBanner: `Spawned task ${res.session_id}`,
      activeTab: "tasks",
    };
    await this.refreshAll();
    return res;
  }

  /** Steers, cancels or merges a session. Throws if the transport fails or the node refuses. */
  async controlSession(
    nodeId: string,
    sessionId: string,
    action: RemoteSessionControlAction,
  ): Promise<{ session_id: string; ok: boolean; detail?: string | null }> {
    const res = await this.rpc.controlSession(nodeId, sessionId, action);
    if (!res.ok) {
      throw new Error(res.detail ?? `Session action ${action.kind} failed`);
    }
    this.state = {
      ...this.state,
      statusBanner: `Session ${sessionId}: ${action.kind}`,
    };
    await this.refreshAll();
    return res;
  }

  async launchCatalogItem(
    params: LaunchCatalogItemParams,
  ): Promise<{ session_id: string; workflow_run_id?: string | null }> {
    const res = await this.rpc.launchCatalogItem(params);
    this.state = {
      ...this.state,
      activeModal: null,
      activeTab: "tasks",
      statusBanner: `Launched ${params.itemId} (${res.session_id})`,
    };
    await this.refreshAll();
    return res;
  }
}
