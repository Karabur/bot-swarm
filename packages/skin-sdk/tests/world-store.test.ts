import { describe, expect, it, vi } from "vitest";
import { SkinSdkClient, WorldStore } from "../src/index.js";
import { MockIpcTransport, createSampleSnapshot } from "./mock-ipc.js";

describe("WorldStore", () => {
  it("hydrates snapshot and supports selectors", async () => {
    const transport = new MockIpcTransport();
    const snapshot = createSampleSnapshot();
    transport.onInvoke("world_get_snapshot", () => snapshot);

    const store = new WorldStore(new SkinSdkClient(transport));
    await store.connect();

    expect(store.getNodes()).toHaveLength(2);
    expect(store.getProjects("node_local")).toHaveLength(1);
    expect(store.getBots("proj_acme")).toHaveLength(2);

    const agg = store.getBotAggregateState("bot_main");
    expect(agg.activeSessionCount).toBe(2);
    expect(agg.state).toBe("needs_input");

    const tasks = store.getSessions({ projectId: "proj_acme", kind: "task" });
    expect(tasks.map((s) => s.id)).toEqual(["sess_task_1"]);

    const tree = store.getSubagentTree("sess_task_1");
    expect(tree).toHaveLength(1);
    expect(tree[0].subagent.id).toBe("sub_root");
    expect(tree[0].children).toHaveLength(1);
    expect(tree[0].children[0].subagent.id).toBe("sub_child");

    expect(store.getRecentFlows(5)).toHaveLength(1);
    store.disconnect();
  });

  it("applies all WorldDelta variants and power-throttle events reactively", async () => {
    const transport = new MockIpcTransport();
    const snapshot = createSampleSnapshot();
    transport.onInvoke("world_get_snapshot", () => snapshot);

    const store = new WorldStore(new SkinSdkClient(transport));
    const listener = vi.fn();
    store.subscribe(listener);
    await store.connect();

    // 1. entity_upserted (node, project, bot, session, subagent)
    transport.emitEvent("bs://world-delta", {
      type: "entity_upserted",
      entity: {
        entity_kind: "bot",
        id: "bot_docs",
        node_id: "node_local",
        project_id: "proj_acme",
        name: "Docs",
        role: "Writer",
        state: "idle",
        activity: "idle",
        paused: false,
      },
    });
    expect(store.getBots("proj_acme").some((b) => b.id === "bot_docs")).toBe(
      true,
    );

    transport.emitEvent("bs://world-delta", {
      type: "entity_upserted",
      entity: {
        entity_kind: "node",
        id: "node_remote",
        name: "Remote",
        online: true,
        os: "linux",
        is_local: false,
      },
    });
    expect(store.getNodes().some((n) => n.id === "node_remote")).toBe(true);

    transport.emitEvent("bs://world-delta", {
      type: "entity_upserted",
      entity: {
        entity_kind: "project",
        id: "proj_beta",
        name: "Beta",
        node_id: "node_remote",
        pending_config_trust: true,
      },
    });
    expect(store.getProjects("node_remote")).toHaveLength(1);

    transport.emitEvent("bs://world-delta", {
      type: "entity_upserted",
      entity: {
        entity_kind: "session",
        id: "sess_auto_1",
        kind: "automation",
        node_id: "node_local",
        project_id: "proj_acme",
        bot_id: "bot_reviewer",
        title: "Nightly audit",
        state: "thinking",
        activity: "reading",
        dag_steps: [],
        created_at_ms: 100,
        updated_at_ms: 200,
      },
    });
    expect(store.getSessions({ kind: "automation" })).toHaveLength(1);

    transport.emitEvent("bs://world-delta", {
      type: "entity_upserted",
      entity: {
        entity_kind: "subagent",
        id: "sub_new",
        session_id: "sess_task_1",
        parent_subagent_id: null,
        role: "linter",
        state: "acting",
        activity: "running_cli",
      },
    });
    expect(store.getSubagentTree("sess_task_1")).toHaveLength(2);

    // 2. entity_removed
    transport.emitEvent("bs://world-delta", {
      type: "entity_removed",
      entity_kind: "bot",
      id: "bot_docs",
    });
    expect(store.getBots("proj_acme").some((b) => b.id === "bot_docs")).toBe(
      false,
    );

    // 3. flow_emitted
    transport.emitEvent("bs://world-delta", {
      type: "flow_emitted",
      flow: {
        id: "flow_2",
        timestamp_ms: 1_764_470_001_000,
        from_id: "sess_task_1",
        to_id: "sess_chat_1",
        kind: "task_callback",
        summary: "Tax rounding fixed",
      },
    });
    expect(store.getRecentFlows(1)[0].id).toBe("flow_2");
    expect(store.getRecentFlows({ kind: "task_callback" })).toHaveLength(1);

    // 4. approval_requested & approval_resolved
    transport.emitEvent("bs://world-delta", {
      type: "approval_requested",
      change_req_id: "chg_01",
      target_package_id: "skin-classic",
      rationale: "Add badge",
      bot_id: "bot_main",
      session_id: "sess_task_1",
    });
    expect(store.getPendingApprovals()).toHaveLength(1);

    transport.emitEvent("bs://world-delta", {
      type: "approval_resolved",
      change_req_id: "chg_01",
      approved: true,
      reviewer_note: "LGTM",
    });
    expect(store.getPendingApprovals()).toHaveLength(0);
    expect(store.getAllApprovals()[0].approved).toBe(true);

    // 5. power-throttle
    transport.emitEvent("bs://power-throttle", {
      target_fps: 15,
      reason: "on_battery",
    });
    expect(store.getPowerThrottle().target_fps).toBe(15);

    expect(listener.mock.calls.length).toBeGreaterThanOrEqual(8);
    store.disconnect();
  });

  it("re-hydrates cleanly on bs://skin-reload", async () => {
    const transport = new MockIpcTransport();
    let count = 0;
    transport.onInvoke("world_get_snapshot", () => {
      count += 1;
      const snap = createSampleSnapshot();
      snap.generated_at_ms = count;
      return snap;
    });

    const store = new WorldStore(new SkinSdkClient(transport));
    await store.connect();
    expect(store.getSnapshot().generated_at_ms).toBe(1);

    transport.emitEvent("bs://skin-reload", { package_id: "skin-classic" });
    await vi.waitFor(() => {
      expect(store.getSnapshot().generated_at_ms).toBe(2);
    });
    store.disconnect();
  });
  it("joins continuation deltas without a separator and starts new messages with one", () => {
    const store = new WorldStore(new SkinSdkClient(new MockIpcTransport()));
    const chunk = (
      channel: "assistant" | "thinking",
      text: string,
      continuation?: boolean,
    ) =>
      store.applyDelta({
        type: "session_output_delta",
        session_id: "sess_stream",
        turn_id: "turn_s",
        channel,
        text,
        continuation,
      });

    chunk("thinking", "Plan");
    chunk("thinking", "ning", true);
    chunk("assistant", "Read");
    chunk("assistant", "ing files", true);
    chunk("assistant", "Done", false);
    chunk("assistant", ".", true);

    const turn = store.getLatestTurn("sess_stream");
    expect(turn?.thinking_text).toBe("Planning");
    expect(turn?.assistant_text).toBe("Reading files\n\nDone.");
  });

  it("assembles streamed agent turns from session_output_delta / session_turn_finished", () => {
    const store = new WorldStore(new SkinSdkClient(new MockIpcTransport()));
    const listener = vi.fn();
    store.subscribe(listener);

    store.applyDelta({
      type: "session_output_delta",
      session_id: "sess_chat_1",
      turn_id: "turn_a",
      channel: "thinking",
      text: "Planning",
    });
    store.applyDelta({
      type: "session_output_delta",
      session_id: "sess_chat_1",
      turn_id: "turn_a",
      channel: "assistant",
      text: "Reading files",
    });
    store.applyDelta({
      type: "session_output_delta",
      session_id: "sess_chat_1",
      turn_id: "turn_a",
      channel: "assistant",
      text: "Done.",
    });
    let turn = store.getLatestTurn("sess_chat_1");
    expect(turn?.finished).toBe(false);
    expect(turn?.thinking_text).toBe("Planning");
    expect(turn?.assistant_text).toBe("Reading files\n\nDone.");

    store.applyDelta({
      type: "session_turn_finished",
      session_id: "sess_chat_1",
      turn_id: "turn_a",
      final_state: "completed",
      output_text: "Done.",
    });
    turn = store.getLatestTurn("sess_chat_1");
    expect(turn?.finished).toBe(true);
    expect(turn?.final_state).toBe("completed");
    expect(turn?.assistant_text).toBe("Done.");

    store.applyDelta({
      type: "session_turn_finished",
      session_id: "sess_chat_1",
      turn_id: "turn_b",
      final_state: "failed",
      output_text: "`cli:claude` failed: auth expired",
    });
    const turns = store.getSessionTurns("sess_chat_1");
    expect(turns.map((t) => t.turn_id)).toEqual(["turn_a", "turn_b"]);
    expect(turns[1].final_state).toBe("failed");
    expect(store.getSessionTurns("sess_other")).toEqual([]);
    expect(listener).toHaveBeenCalledTimes(5);
  });

  it("lists the Bots a Project attaches (project_ids), with the old rule for older hosts", async () => {
    const transport = new MockIpcTransport();
    const snapshot = createSampleSnapshot();
    const base = snapshot.bots[0];
    snapshot.bots = [
      { ...base, id: "bot_main", project_id: null, project_ids: ["proj_acme", "proj_beta"] },
      { ...base, id: "bot_idle", project_id: null, project_ids: [] },
      { ...base, id: "bot_scoped", project_id: "proj_beta", project_ids: [] },
      { ...base, id: "bot_legacy", project_id: null, project_ids: undefined },
    ];
    transport.onInvoke("world_get_snapshot", () => snapshot);
    const store = new WorldStore(new SkinSdkClient(transport));
    await store.connect();

    const ids = (project: string) => store.getBots(project).map((b) => b.id).sort();
    expect(ids("proj_acme")).toEqual(["bot_legacy", "bot_main"]);
    expect(ids("proj_beta")).toEqual(["bot_legacy", "bot_main", "bot_scoped"]);
    expect(store.getBots().map((b) => b.id)).toContain("bot_idle");
  });

  it("lists the coordinator (Crewmate) first", async () => {
    const transport = new MockIpcTransport();
    const snapshot = createSampleSnapshot();
    const base = snapshot.bots[0];
    snapshot.bots = [
      { ...base, id: "bot_a", project_id: null, project_ids: ["proj_acme"] },
      { ...base, id: "bot_crewmate", project_id: null, project_ids: [], coordinator: true },
      { ...base, id: "bot_b", project_id: null, project_ids: ["proj_acme"] },
    ];
    transport.onInvoke("world_get_snapshot", () => snapshot);
    const store = new WorldStore(new SkinSdkClient(transport));
    await store.connect();

    expect(store.getBots().map((b) => b.id)).toEqual(["bot_crewmate", "bot_a", "bot_b"]);
    expect(store.getBots("proj_acme").map((b) => b.id)).toEqual(["bot_a", "bot_b"]);
  });

  it("replaces the World on a bs://world-resync snapshot (review-3 R21)", async () => {
    const transport = new MockIpcTransport();
    transport.onInvoke("world_get_snapshot", () => createSampleSnapshot());
    const store = new WorldStore(new SkinSdkClient(transport));
    await store.connect();
    expect(store.getSessions().length).toBeGreaterThan(0);

    const resync = createSampleSnapshot();
    resync.sessions = [];
    transport.emitEvent("bs://world-resync", resync);
    expect(store.getSessions()).toEqual([]);
    store.disconnect();
  });
  it("closes a turn whose finished delta was lost when a resync shows its session ended", async () => {
    const transport = new MockIpcTransport();
    const snapshot = createSampleSnapshot();
    transport.onInvoke("world_get_snapshot", () => snapshot);
    const store = new WorldStore(new SkinSdkClient(transport));
    await store.connect();

    transport.emitEvent("bs://world-delta", {
      type: "session_output_delta",
      session_id: "sess_chat_1",
      turn_id: "turn_lost",
      channel: "assistant",
      text: "Half a reply",
    });
    expect(store.getLatestTurn("sess_chat_1")?.finished).toBe(false);

    // The forwarder lagged: Core sends a snapshot instead of the lost deltas.
    const ended = createSampleSnapshot();
    ended.sessions = ended.sessions.map((s) =>
      s.id === "sess_chat_1" ? { ...s, state: "completed" as const } : s,
    );
    transport.emitEvent("bs://world-resync", ended);
    expect(store.getLatestTurn("sess_chat_1")).toMatchObject({
      finished: true,
      assistant_text: "Half a reply",
    });
    store.disconnect();
  });

  it("tracks live tool calls per turn and closes running calls when the turn ends", () => {
    const store = new WorldStore(new SkinSdkClient(new MockIpcTransport()));

    store.applyDelta({
      type: "session_tool_started",
      session_id: "sess_tools",
      turn_id: "turn_t",
      call_id: "call_1",
      tool_name: "mcp.call",
      activity_kind: "waiting",
      summary: "higgsfield:sandbox_exec",
      started_at_ms: 1000,
    });
    store.applyDelta({
      type: "session_tool_started",
      session_id: "sess_tools",
      turn_id: "turn_t",
      call_id: "call_2",
      tool_name: "Bash",
      activity_kind: "waiting",
      summary: "Bash(sleep 420)",
      started_at_ms: 1500,
    });
    store.applyDelta({
      type: "session_tool_finished",
      session_id: "sess_tools",
      turn_id: "turn_t",
      call_id: "call_1",
      tool_name: "mcp.call",
      is_error: false,
      finished_at_ms: 3000,
    });

    const activeTurn = store.getLatestTurn("sess_tools");
    expect(activeTurn?.tool_calls).toHaveLength(2);
    expect(activeTurn?.tool_calls[0]).toMatchObject({
      call_id: "call_1",
      summary: "higgsfield:sandbox_exec",
      finished_at_ms: 3000,
      is_error: false,
    });
    expect(activeTurn?.tool_calls[1].finished_at_ms).toBeUndefined();

    store.applyDelta({
      type: "session_turn_finished",
      session_id: "sess_tools",
      turn_id: "turn_t",
      final_state: "completed",
      output_text: "All done",
    });

    const ended = store.getLatestTurn("sess_tools");
    expect(ended?.finished).toBe(true);
    expect(ended?.tool_calls[1].finished_at_ms).toBeTypeOf("number");
  });

  it("tracks sessionBusySince across busy updates and resyncs, clearing when the turn ends", () => {
    const store = new WorldStore(new SkinSdkClient(new MockIpcTransport()));
    const t0 = 1_750_000_000_000;
    const baseSession = {
      entity_kind: "session" as const,
      id: "sess_busy",
      kind: "chat" as const,
      node_id: "node_local",
      project_id: "proj_acme",
      bot_id: "bot_main",
      title: "Busy",
      activity: "thinking" as const,
      dag_steps: [],
      created_at_ms: t0,
    };

    store.applyDelta({
      type: "entity_upserted",
      entity: { ...baseSession, state: "thinking", updated_at_ms: t0 },
    });
    expect(store.getSessionBusySince("sess_busy")).toBe(t0);

    // Subsequent activity updates during the same turn do not advance busySince.
    store.applyDelta({
      type: "entity_upserted",
      entity: { ...baseSession, state: "acting", activity: "waiting", updated_at_ms: t0 + 90_000 },
    });
    expect(store.getSessionBusySince("sess_busy")).toBe(t0);

    // Resync preserves busySince while the session remains busy.
    const snap = createSampleSnapshot();
    snap.sessions.push({
      id: "sess_busy",
      kind: "chat",
      node_id: "node_local",
      project_id: "proj_acme",
      bot_id: "bot_main",
      title: "Busy",
      state: "acting",
      activity: "waiting",
      dag_steps: [],
      created_at_ms: t0,
      updated_at_ms: t0 + 120_000,
    });
    store.loadSnapshot(snap);
    expect(store.getSessionBusySince("sess_busy")).toBe(t0);

    // Ending the turn clears busySince.
    store.applyDelta({
      type: "session_turn_finished",
      session_id: "sess_busy",
      turn_id: "turn_1",
      final_state: "completed",
      output_text: "Done",
    });
    expect(store.getSessionBusySince("sess_busy")).toBeUndefined();
  });
});
