import type {
  PairedPeerRecord,
  RemoteCatalogWithItems,
  RemoteNodeStatus,
  RemotePendingApprovalsBundle,
  RemoteSessionControlAction,
  VaultLockState,
  WireGroupMessage,
  WorldDelta,
  WorldSnapshot,
} from "./types.js";

export interface SubmitSignedApprovalParams {
  nodeId: string;
  reqId: string;
  payloadSha256: string;
  approved: boolean;
  note?: string | null;
}

export interface SendChatMessageParams {
  nodeId: string;
  channelId: string;
  projectId?: string | null;
  botId?: string | null;
  body: string;
  mentions: string[];
}

export interface SpinOffTaskParams {
  nodeId: string;
  projectId?: string | null;
  botId: string;
  originSessionId?: string | null;
  title: string;
  prompt: string;
  useWorktree: boolean;
}

export interface LaunchCatalogItemParams {
  nodeId: string;
  catalogId: string;
  itemId: string;
  projectId?: string | null;
  botId?: string | null;
  params: Record<string, unknown>;
}

/**
 * Abstract RPC transport between Mobile UI and Tauri Rust peer client (or in-memory test mock).
 */
export interface MobileRpcTransport {
  getWorldSnapshot(): Promise<WorldSnapshot>;
  pairNode(uri: string): Promise<PairedPeerRecord>;
  listNodesStatus(): Promise<RemoteNodeStatus[]>;
  setNodePaused(nodeId: string, paused: boolean): Promise<{ paused: boolean }>;
  unsealVault(
    nodeId: string,
    passphrase: string,
  ): Promise<{ ok: boolean; lock_state: VaultLockState; error?: string | null }>;
  listPendingApprovals(): Promise<RemotePendingApprovalsBundle[]>;
  submitSignedApproval(
    params: SubmitSignedApprovalParams,
  ): Promise<{ req_id: string; accepted: boolean; error?: string | null }>;
  syncChatMessages(
    nodeId: string,
    channelId: string,
    projectId?: string | null,
  ): Promise<WireGroupMessage[]>;
  sendChatMessage(
    params: SendChatMessageParams,
  ): Promise<{ msg_id: string; hlc: string }>;
  spinOffTask(params: SpinOffTaskParams): Promise<{ session_id: string }>;
  controlSession(
    nodeId: string,
    sessionId: string,
    action: RemoteSessionControlAction,
  ): Promise<{ session_id: string; ok: boolean; detail?: string | null }>;
  listCatalogs(
    nodeId: string,
    projectId?: string | null,
  ): Promise<RemoteCatalogWithItems[]>;
  launchCatalogItem(
    params: LaunchCatalogItemParams,
  ): Promise<{ session_id: string; workflow_run_id?: string | null }>;
  searchProjectContext(
    nodeId: string,
    projectId: string,
    query: string,
    limit?: number,
  ): Promise<string[]>;
  /**
   * `onResync` gets a full merged snapshot when the relay lagged and lost deltas; the caller
   * replaces its world state with it.
   */
  subscribeWorldDeltas(
    listener: (delta: WorldDelta) => void,
    onResync?: (snapshot: WorldSnapshot) => void,
  ): Promise<() => void>;
}

interface TauriGlobal {
  core?: {
    invoke<T>(cmd: string, args?: Record<string, unknown>): Promise<T>;
  };
  event?: {
    listen<T>(
      event: string,
      handler: (event: { payload: T }) => void,
    ): Promise<() => void>;
  };
}

function getTauriGlobal(): TauriGlobal | undefined {
  if (typeof window === "undefined") {
    return undefined;
  }
  return (window as unknown as { __TAURI__?: TauriGlobal }).__TAURI__;
}

/** Production Tauri v2 IPC transport delegating directly to `window.__TAURI__`. */
export class TauriMobileRpcTransport implements MobileRpcTransport {
  private invoke<T>(cmd: string, args?: Record<string, unknown>): Promise<T> {
    const tauri = getTauriGlobal();
    if (!tauri?.core?.invoke) {
      return Promise.reject(
        new Error("Tauri runtime unavailable (window.__TAURI__.core.invoke missing)"),
      );
    }
    return tauri.core.invoke<T>(cmd, args);
  }

  getWorldSnapshot(): Promise<WorldSnapshot> {
    return this.invoke("mobile_get_world_snapshot");
  }

  pairNode(uri: string): Promise<PairedPeerRecord> {
    return this.invoke("mobile_pair_node", { uri });
  }

  listNodesStatus(): Promise<RemoteNodeStatus[]> {
    return this.invoke("mobile_list_nodes_status");
  }

  setNodePaused(nodeId: string, paused: boolean): Promise<{ paused: boolean }> {
    return this.invoke("mobile_set_node_paused", { nodeId, paused });
  }

  unsealVault(
    nodeId: string,
    passphrase: string,
  ): Promise<{ ok: boolean; lock_state: VaultLockState; error?: string | null }> {
    return this.invoke("mobile_unseal_vault", { nodeId, passphrase });
  }

  listPendingApprovals(): Promise<RemotePendingApprovalsBundle[]> {
    return this.invoke("mobile_list_pending_approvals");
  }

  submitSignedApproval(
    params: SubmitSignedApprovalParams,
  ): Promise<{ req_id: string; accepted: boolean; error?: string | null }> {
    return this.invoke("mobile_submit_signed_approval", { ...params });
  }

  syncChatMessages(
    nodeId: string,
    channelId: string,
    projectId?: string | null,
  ): Promise<WireGroupMessage[]> {
    return this.invoke("mobile_sync_chat_messages", {
      nodeId,
      channelId,
      projectId,
    });
  }

  sendChatMessage(
    params: SendChatMessageParams,
  ): Promise<{ msg_id: string; hlc: string }> {
    return this.invoke("mobile_send_chat_message", { ...params });
  }

  spinOffTask(params: SpinOffTaskParams): Promise<{ session_id: string }> {
    return this.invoke("mobile_spin_off_task", { ...params });
  }

  controlSession(
    nodeId: string,
    sessionId: string,
    action: RemoteSessionControlAction,
  ): Promise<{ session_id: string; ok: boolean; detail?: string | null }> {
    return this.invoke("mobile_control_session", {
      nodeId,
      sessionId,
      action,
    });
  }

  listCatalogs(
    nodeId: string,
    projectId?: string | null,
  ): Promise<RemoteCatalogWithItems[]> {
    return this.invoke("mobile_list_catalogs", { nodeId, projectId });
  }

  launchCatalogItem(
    params: LaunchCatalogItemParams,
  ): Promise<{ session_id: string; workflow_run_id?: string | null }> {
    return this.invoke("mobile_launch_catalog_item", { ...params });
  }

  searchProjectContext(
    nodeId: string,
    projectId: string,
    query: string,
    limit?: number,
  ): Promise<string[]> {
    return this.invoke("mobile_search_project_context", {
      nodeId,
      projectId,
      query,
      limit,
    });
  }

  async subscribeWorldDeltas(
    listener: (delta: WorldDelta) => void,
    onResync?: (snapshot: WorldSnapshot) => void,
  ): Promise<() => void> {
    const tauri = getTauriGlobal();
    if (!tauri?.event?.listen) {
      return () => undefined;
    }
    const unlistenDelta = await tauri.event.listen<WorldDelta>("bs://world-delta", (ev) => {
      listener(ev.payload);
    });
    if (!onResync) {
      return unlistenDelta;
    }
    const unlistenResync = await tauri.event.listen<WorldSnapshot>(
      "bs://world-resync",
      (ev) => {
        onResync(ev.payload);
      },
    );
    return () => {
      unlistenDelta();
      unlistenResync();
    };
  }
}

export interface MockMobileRpcSeed {
  snapshot?: WorldSnapshot;
  nodeStatuses?: RemoteNodeStatus[];
  approvals?: RemotePendingApprovalsBundle[];
  messages?: Record<string, WireGroupMessage[]>;
  catalogsByNode?: Record<string, RemoteCatalogWithItems[]>;
  contextItemsByProject?: Record<string, string[]>;
}

/**
 * In-memory mockable `MobileRpcTransport` for Vitest tests and browser-only offline preview.
 */
export class MockMobileRpcTransport implements MobileRpcTransport {
  snapshot: WorldSnapshot;
  nodeStatuses: RemoteNodeStatus[];
  approvals: RemotePendingApprovalsBundle[];
  messages: Record<string, WireGroupMessage[]>;
  catalogsByNode: Record<string, RemoteCatalogWithItems[]>;
  contextItemsByProject: Record<string, string[]>;
  private deltaListeners = new Set<(delta: WorldDelta) => void>();
  private seq = 1;

  constructor(seed: MockMobileRpcSeed = {}) {
    this.snapshot = seed.snapshot ?? {
      generated_at_ms: Date.now(),
      nodes: [],
      projects: [],
      bots: [],
      sessions: [],
      subagents: [],
      recent_flows: [],
    };
    this.nodeStatuses = seed.nodeStatuses ?? [];
    this.approvals = seed.approvals ?? [];
    this.messages = seed.messages ?? {};
    this.catalogsByNode = seed.catalogsByNode ?? {};
    this.contextItemsByProject = seed.contextItemsByProject ?? {};
  }

  emitWorldDelta(delta: WorldDelta): void {
    for (const listener of this.deltaListeners) {
      listener(delta);
    }
  }

  async getWorldSnapshot(): Promise<WorldSnapshot> {
    return structuredClone(this.snapshot);
  }

  async pairNode(uri: string): Promise<PairedPeerRecord> {
    const url = new URL(uri);
    const id = `node_${url.hostname.replace(/[^a-zA-Z0-9_-]/g, "_")}`;
    const fp = url.searchParams.get("fp") ?? "0".repeat(64);
    if (!this.snapshot.nodes.some((n) => n.id === id)) {
      this.snapshot.nodes.push({
        id,
        name: url.hostname,
        online: true,
        os: "linux",
        is_local: false,
        last_seen_ms: Date.now(),
      });
      this.nodeStatuses.push({
        node_id: id,
        vault_state: "locked",
        active_session_count: 0,
        paused: false,
        pending_approval_count: 0,
      });
    }
    return {
      peer_id: id,
      role: "peer_node",
      ed25519_pubkey_hex: "aa".repeat(32),
      cert_sha256_hex: fp,
      last_endpoint: `${url.hostname}:${url.port}`,
      paired_at_ms: Date.now(),
    };
  }

  async listNodesStatus(): Promise<RemoteNodeStatus[]> {
    return structuredClone(this.nodeStatuses);
  }

  async setNodePaused(
    nodeId: string,
    paused: boolean,
  ): Promise<{ paused: boolean }> {
    const status = this.nodeStatuses.find((n) => n.node_id === nodeId);
    if (status) {
      status.paused = paused;
    }
    for (const bot of this.snapshot.bots) {
      if (bot.node_id === nodeId) {
        bot.paused = paused;
        bot.state = paused ? "paused" : "idle";
      }
    }
    return { paused };
  }

  async unsealVault(
    nodeId: string,
    passphrase: string,
  ): Promise<{ ok: boolean; lock_state: VaultLockState; error?: string | null }> {
    if (!passphrase.trim()) {
      return {
        ok: false,
        lock_state: "locked",
        error: "Passphrase cannot be empty",
      };
    }
    const status = this.nodeStatuses.find((n) => n.node_id === nodeId);
    if (status) {
      status.vault_state = "unlocked";
    }
    return { ok: true, lock_state: "unlocked", error: null };
  }

  async listPendingApprovals(): Promise<RemotePendingApprovalsBundle[]> {
    return structuredClone(this.approvals);
  }

  async submitSignedApproval(
    params: SubmitSignedApprovalParams,
  ): Promise<{ req_id: string; accepted: boolean; error?: string | null }> {
    for (const bundle of this.approvals) {
      if (bundle.node_id === params.nodeId) {
        bundle.change_requests = bundle.change_requests.filter(
          (req) => req.req_id !== params.reqId,
        );
      }
    }
    const status = this.nodeStatuses.find((n) => n.node_id === params.nodeId);
    if (status && status.pending_approval_count > 0) {
      status.pending_approval_count -= 1;
    }
    return { req_id: params.reqId, accepted: true, error: null };
  }

  private channelKey(
    nodeId: string,
    channelId: string,
    projectId?: string | null,
  ): string {
    return `${nodeId}::${projectId ?? ""}::${channelId}`;
  }

  async syncChatMessages(
    nodeId: string,
    channelId: string,
    projectId?: string | null,
  ): Promise<WireGroupMessage[]> {
    const key = this.channelKey(nodeId, channelId, projectId);
    return structuredClone(this.messages[key] ?? []);
  }

  async sendChatMessage(
    params: SendChatMessageParams,
  ): Promise<{ msg_id: string; hlc: string }> {
    const now = Date.now();
    const msgId = `msg_${this.seq++}`;
    const hlcObj = {
      wall_ms: now,
      logical: this.seq,
      node_id: "mobile_client",
    };
    const key = this.channelKey(
      params.nodeId,
      params.channelId,
      params.projectId,
    );
    const list = (this.messages[key] ??= []);
    list.push({
      msg_id: msgId,
      channel_id: params.channelId,
      project_id: params.projectId ?? null,
      hlc: hlcObj,
      origin_node_id: "mobile_client",
      sender_kind: "human",
      sender_id: "admin",
      body: params.body,
      mentions: params.mentions,
      reply_to_msg_id: null,
      created_at_ms: now,
    });
    return {
      msg_id: msgId,
      hlc: `${now}:${this.seq}:mobile_client`,
    };
  }

  async spinOffTask(params: SpinOffTaskParams): Promise<{ session_id: string }> {
    const sessionId = `sess_task_${this.seq++}`;
    const now = Date.now();
    this.snapshot.sessions.push({
      id: sessionId,
      kind: "task",
      node_id: params.nodeId,
      project_id: params.projectId ?? null,
      bot_id: params.botId,
      origin_session_id: params.originSessionId ?? null,
      title: params.title,
      state: "queued",
      activity: "thinking",
      worktree_branch: params.useWorktree ? `bs/${params.botId}/${sessionId}` : null,
      progress: 0,
      complexity: null,
      dag_steps: [],
      created_at_ms: now,
      updated_at_ms: now,
    });
    return { session_id: sessionId };
  }

  async controlSession(
    _nodeId: string,
    sessionId: string,
    action: RemoteSessionControlAction,
  ): Promise<{ session_id: string; ok: boolean; detail?: string | null }> {
    const session = this.snapshot.sessions.find((s) => s.id === sessionId);
    if (!session) {
      return { session_id: sessionId, ok: false, detail: "Session not found" };
    }
    if (action.kind === "cancel") {
      session.state = "cancelled";
      session.updated_at_ms = Date.now();
    } else if (action.kind === "steer") {
      session.updated_at_ms = Date.now();
    } else if (action.kind === "merge_worktree") {
      session.worktree_branch = null;
      session.updated_at_ms = Date.now();
    }
    return { session_id: sessionId, ok: true, detail: action.kind };
  }

  async listCatalogs(
    nodeId: string,
    _projectId?: string | null,
  ): Promise<RemoteCatalogWithItems[]> {
    return structuredClone(this.catalogsByNode[nodeId] ?? []);
  }

  async launchCatalogItem(
    params: LaunchCatalogItemParams,
  ): Promise<{ session_id: string; workflow_run_id?: string | null }> {
    const sessionId = `sess_cat_${this.seq++}`;
    const now = Date.now();
    this.snapshot.sessions.push({
      id: sessionId,
      kind: "task",
      node_id: params.nodeId,
      project_id: params.projectId ?? null,
      bot_id: params.botId ?? null,
      origin_session_id: null,
      title: `${params.catalogId}:${params.itemId}`,
      state: "acting",
      activity: "running_cli",
      worktree_branch: null,
      progress: 0.1,
      complexity: null,
      dag_steps: [
        {
          step_id: "step_1",
          label: `Run ${params.itemId}`,
          status: "running",
          depends_on: [],
          iteration: 1,
        },
      ],
      created_at_ms: now,
      updated_at_ms: now,
    });
    return { session_id: sessionId, workflow_run_id: `wf_${sessionId}` };
  }

  async searchProjectContext(
    _nodeId: string,
    projectId: string,
    query: string,
    limit = 20,
  ): Promise<string[]> {
    const items = this.contextItemsByProject[projectId] ?? [];
    const q = query.trim().toLowerCase();
    const matched = q
      ? items.filter((item) => item.toLowerCase().includes(q))
      : items;
    return matched.slice(0, limit);
  }

  async subscribeWorldDeltas(
    listener: (delta: WorldDelta) => void,
  ): Promise<() => void> {
    this.deltaListeners.add(listener);
    return () => {
      this.deltaListeners.delete(listener);
    };
  }
}

/** Set at build time by `BS_MOBILE_DEV_MOCK=1 npm run build` (see `scripts/build.mjs`). */
declare const __BS_MOBILE_DEV_MOCK__: boolean | undefined;

/** True only in a dev build made with `BS_MOBILE_DEV_MOCK=1`. */
export function devMockEnabled(): boolean {
  return typeof __BS_MOBILE_DEV_MOCK__ !== "undefined" && __BS_MOBILE_DEV_MOCK__ === true;
}

export const MISSING_TAURI_MESSAGE =
  "Bot Swarm Mobile cannot reach its native bridge (window.__TAURI__ is missing). " +
  "Open it as the installed Bot Swarm app, not in a browser. " +
  "For a UI preview with fake data, build with BS_MOBILE_DEV_MOCK=1.";

/**
 * The transport of a build that has no Tauri runtime and no dev mock: every call fails with
 * `reason`, so nothing looks connected (review-3 U25).
 */
export class UnavailableMobileRpcTransport implements MobileRpcTransport {
  constructor(readonly reason: string = MISSING_TAURI_MESSAGE) {}

  private fail<T>(): Promise<T> {
    return Promise.reject(new Error(this.reason));
  }

  getWorldSnapshot(): Promise<WorldSnapshot> {
    return this.fail();
  }
  pairNode(_uri: string): Promise<PairedPeerRecord> {
    return this.fail();
  }
  listNodesStatus(): Promise<RemoteNodeStatus[]> {
    return this.fail();
  }
  setNodePaused(_nodeId: string, _paused: boolean): Promise<{ paused: boolean }> {
    return this.fail();
  }
  unsealVault(
    _nodeId: string,
    _passphrase: string,
  ): Promise<{ ok: boolean; lock_state: VaultLockState; error?: string | null }> {
    return this.fail();
  }
  listPendingApprovals(): Promise<RemotePendingApprovalsBundle[]> {
    return this.fail();
  }
  submitSignedApproval(
    _params: SubmitSignedApprovalParams,
  ): Promise<{ req_id: string; accepted: boolean; error?: string | null }> {
    return this.fail();
  }
  syncChatMessages(
    _nodeId: string,
    _channelId: string,
    _projectId?: string | null,
  ): Promise<WireGroupMessage[]> {
    return this.fail();
  }
  sendChatMessage(_params: SendChatMessageParams): Promise<{ msg_id: string; hlc: string }> {
    return this.fail();
  }
  spinOffTask(_params: SpinOffTaskParams): Promise<{ session_id: string }> {
    return this.fail();
  }
  controlSession(
    _nodeId: string,
    _sessionId: string,
    _action: RemoteSessionControlAction,
  ): Promise<{ session_id: string; ok: boolean; detail?: string | null }> {
    return this.fail();
  }
  listCatalogs(_nodeId: string, _projectId?: string | null): Promise<RemoteCatalogWithItems[]> {
    return this.fail();
  }
  launchCatalogItem(
    _params: LaunchCatalogItemParams,
  ): Promise<{ session_id: string; workflow_run_id?: string | null }> {
    return this.fail();
  }
  searchProjectContext(
    _nodeId: string,
    _projectId: string,
    _query: string,
    _limit?: number,
  ): Promise<string[]> {
    return this.fail();
  }
  subscribeWorldDeltas(
    _listener: (delta: WorldDelta) => void,
    _onResync?: (snapshot: WorldSnapshot) => void,
  ): Promise<() => void> {
    return this.fail();
  }
}

/**
 * The Tauri transport inside the app. Without Tauri, the in-memory mock only when `allowMock`
 * (default: the `BS_MOBILE_DEV_MOCK` build flag) is set; otherwise a transport that fails every
 * call with a clear error, so a misconfigured build never pairs with a fake (review-3 U25).
 */
export function createDefaultRpcTransport(
  opts: { allowMock?: boolean } = {},
): MobileRpcTransport {
  if (getTauriGlobal()?.core?.invoke) {
    return new TauriMobileRpcTransport();
  }
  if (opts.allowMock ?? devMockEnabled()) {
    console.warn("Bot Swarm Mobile: no Tauri runtime; using the in-memory dev mock.");
    return new MockMobileRpcTransport();
  }
  return new UnavailableMobileRpcTransport();
}
