// @vitest-environment happy-dom
import { afterEach, describe, expect, it } from "vitest";
import { mountMobileApp } from "../src/main.js";
import { MockMobileRpcTransport } from "../src/rpc.js";
import { MobileStore } from "../src/state.js";
import type { WorldSnapshot } from "../src/types.js";

function wait(ms: number): Promise<void> {
  return new Promise((resolve) => setTimeout(resolve, ms));
}

function seed(): WorldSnapshot {
  return {
    generated_at_ms: 1,
    nodes: [
      { id: "node_a", name: "Node A", online: true, os: "macos", is_local: true, last_seen_ms: 1 },
    ],
    projects: [
      { id: "proj_a", name: "Project A", node_id: "node_a", anchor_path: "/a", pending_config_trust: false },
    ],
    bots: [
      {
        id: "bot_main",
        node_id: "node_a",
        project_id: "proj_a",
        name: "Main",
        role: "Coordinator",
        state: "idle",
        activity: "idle",
        paused: false,
      },
    ],
    sessions: [
      {
        id: "sess_1",
        kind: "task",
        node_id: "node_a",
        project_id: "proj_a",
        bot_id: "bot_main",
        origin_session_id: null,
        title: "Task one",
        state: "acting",
        activity: "testing",
        worktree_branch: null,
        progress: 0.1,
        complexity: null,
        dag_steps: [],
        created_at_ms: 1,
        updated_at_ms: 2,
      },
    ],
    subagents: [],
    recent_flows: [],
  };
}

async function mount(delayMs: number) {
  const rpc = new MockMobileRpcTransport({ snapshot: seed() });
  const store = new MobileStore(rpc);
  await store.bootstrap();
  const root = document.createElement("div");
  document.body.appendChild(root);
  const unmount = mountMobileApp(root, store, { worldRenderDelayMs: delayMs });
  return { rpc, store, root, unmount };
}

describe("mobile repaint keeps the user's place (review-3 U15)", () => {
  afterEach(() => {
    document.body.innerHTML = "";
  });

  it("streamed session and bot updates do not touch the chat composer", async () => {
    const { rpc, root, unmount } = await mount(0);
    const input = root.querySelector<HTMLTextAreaElement>('[data-role="chat-input"]')!;
    input.focus();
    input.value = "half-typed message";
    input.dispatchEvent(new Event("input"));
    input.setSelectionRange(4, 9);

    for (let i = 0; i < 5; i++) {
      rpc.emitWorldDelta({
        type: "entity_upserted",
        entity: { entity_kind: "session", ...seed().sessions[0]!, progress: i / 10 },
      });
      rpc.emitWorldDelta({
        type: "entity_upserted",
        entity: { entity_kind: "bot", ...seed().bots[0]!, state: i % 2 ? "working" : "idle" },
      });
    }
    await wait(5);

    // The same element is still there, focused, with its text and caret.
    expect(root.querySelector('[data-role="chat-input"]')).toBe(input);
    expect(document.activeElement).toBe(input);
    expect(input.value).toBe("half-typed message");
    expect([input.selectionStart, input.selectionEnd]).toEqual([4, 9]);
    unmount();
  });

  it("a repaint of the chat view puts focus and caret back on the new composer", async () => {
    const { rpc, store, root, unmount } = await mount(0);
    const input = root.querySelector<HTMLTextAreaElement>('[data-role="chat-input"]')!;
    input.focus();
    input.value = "draft text";
    input.dispatchEvent(new Event("input"));
    input.setSelectionRange(2, 5);

    // A new message arrives in the channel: the message list must repaint.
    await rpc.sendChatMessage({
      nodeId: "node_a",
      channelId: store.getActiveChannelId(),
      projectId: "proj_a",
      botId: null,
      body: "from another device",
      mentions: [],
    });
    await store.syncActiveChat();

    const next = root.querySelector<HTMLTextAreaElement>('[data-role="chat-input"]')!;
    expect(root.textContent).toContain("from another device");
    expect(next).not.toBe(input);
    expect(document.activeElement).toBe(next);
    expect(next.value).toBe("draft text");
    expect([next.selectionStart, next.selectionEnd]).toEqual([2, 5]);
    unmount();
  });

  it("a burst of World deltas repaints once after the batch delay", async () => {
    const { rpc, store, root, unmount } = await mount(30);
    store.setActiveTab("tasks");
    const progress = () =>
      root.querySelector('[data-session-id="sess_1"] .progress-fill')?.getAttribute("style");
    expect(progress()).toContain("width:10%");

    for (let i = 2; i <= 6; i++) {
      rpc.emitWorldDelta({
        type: "entity_upserted",
        entity: { entity_kind: "session", ...seed().sessions[0]!, progress: i / 10 },
      });
    }
    // Not painted yet: the deltas wait for the batch.
    expect(progress()).toContain("width:10%");
    await wait(60);
    expect(progress()).toContain("width:60%");

    // The steer input keeps focus and text across the batched repaint.
    const steer = root.querySelector<HTMLInputElement>('[data-steer-input="sess_1"]')!;
    steer.focus();
    steer.value = "look at VAT";
    steer.dispatchEvent(new Event("input"));
    rpc.emitWorldDelta({
      type: "entity_upserted",
      entity: { entity_kind: "session", ...seed().sessions[0]!, progress: 0.7 },
    });
    await wait(60);
    const nextSteer = root.querySelector<HTMLInputElement>('[data-steer-input="sess_1"]')!;
    expect(progress()).toContain("width:70%");
    expect(document.activeElement).toBe(nextSteer);
    expect(nextSteer.value).toBe("look at VAT");
    unmount();
  });
});
