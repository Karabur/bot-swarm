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
});
