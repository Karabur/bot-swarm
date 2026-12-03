// @vitest-environment happy-dom
import { afterEach, describe, expect, it, vi } from "vitest";
import { MockMobileRpcTransport } from "../src/rpc.js";
import { groupChannelId, MobileStore, WORKSPACE_CHANNEL } from "../src/state.js";
import type { WorldSnapshot } from "../src/types.js";
import {
  createProjectChatDraft,
  renderProjectChatView,
} from "../src/views/project-chat-view.js";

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
    sessions: [],
    subagents: [],
    recent_flows: [],
  };
}

describe("mobile group chat uses the canonical channel id (review-3 U24)", () => {
  afterEach(() => {
    document.body.innerHTML = "";
    vi.restoreAllMocks();
  });

  it("formats the same ids as bs-core project_channel_id / global_channel_id", () => {
    expect(groupChannelId("proj_a")).toBe("proj:proj_a:workspace");
    expect(groupChannelId(null)).toBe("global:workspace");
  });

  it("syncs and sends the Project group chat on proj:<id>:workspace", async () => {
    const rpc = new MockMobileRpcTransport({ snapshot: seed() });
    const syncSpy = vi.spyOn(rpc, "syncChatMessages");
    const sendSpy = vi.spyOn(rpc, "sendChatMessage");
    const store = new MobileStore(rpc);
    await store.bootstrap();

    expect(store.getState().selectedChannel).toBe(WORKSPACE_CHANNEL);
    expect(syncSpy).toHaveBeenCalledWith("node_a", "proj:proj_a:workspace", "proj_a");

    await store.sendChatMessage("hello @main");
    expect(sendSpy).toHaveBeenCalledWith(
      expect.objectContaining({
        channelId: "proj:proj_a:workspace",
        projectId: "proj_a",
        botId: null,
      }),
    );
    const sent = store.getChannelMessages();
    expect(sent.map((m) => [m.channel_id, m.body])).toEqual([
      ["proj:proj_a:workspace", "hello @main"],
    ]);

    // A Bot's own channel still uses the Bot id and addresses that Bot.
    await store.selectChannel("bot_main");
    await store.sendChatMessage("direct");
    expect(sendSpy).toHaveBeenLastCalledWith(
      expect.objectContaining({ channelId: "bot_main", botId: "bot_main" }),
    );

    // Without a Project, the group chat is the global one.
    await store.selectProject(null);
    expect(store.getActiveChannelId()).toBe("global:workspace");
  });

  it("labels the group chat #workspace, like the desktop", async () => {
    const store = new MobileStore(new MockMobileRpcTransport({ snapshot: seed() }));
    await store.bootstrap();
    const container = document.createElement("div");
    renderProjectChatView(container, store, createProjectChatDraft());
    const pill = container.querySelector(
      `[data-action="select-channel"][data-channel-id="${WORKSPACE_CHANNEL}"]`,
    );
    expect(pill?.textContent).toBe("#workspace");
    expect(
      container.querySelector<HTMLTextAreaElement>('[data-role="chat-input"]')?.placeholder,
    ).toContain("#workspace");
    expect(container.textContent).not.toContain("#group");
  });
});
