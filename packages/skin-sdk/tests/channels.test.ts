// review-3 U24: one group chat channel id per Project (`proj:<id>:workspace`) on desktop, and
// the terms of docs/requirements.md (Projects, Bots, group chat).
import { beforeEach, describe, expect, it, vi } from "vitest";
import {
  BsBotRoster,
  BsChatPane,
  BsNodeProjectSwitcher,
  SkinSdkClient,
  WorldStore,
  canonicalChannelId,
  channelDisplayName,
  projectWorkspaceChannelId,
  registerAllSkinSdkElements,
  setSkinIpcTransport,
} from "../src/index.js";
import { MockIpcTransport, createSampleSnapshot } from "./mock-ipc.js";

describe("group chat channel ids (review-3 U24)", () => {
  it("maps the old short names to the Project's channel", () => {
    expect(canonicalChannelId("workspace", "proj_a")).toBe("proj:proj_a:workspace");
    expect(canonicalChannelId("group", "proj_a")).toBe("proj:proj_a:workspace");
    expect(canonicalChannelId("proj:proj_a:design", "proj_a")).toBe("proj:proj_a:design");
    expect(canonicalChannelId("workspace", null)).toBe("workspace");
    expect(projectWorkspaceChannelId("p")).toBe("proj:p:workspace");
    expect(channelDisplayName("proj:proj_a:workspace")).toBe("workspace");
    expect(channelDisplayName("global:general")).toBe("general");
  });
});

describe("desktop components use the canonical channel and the shared terms", () => {
  let transport: MockIpcTransport;
  let client: SkinSdkClient;
  let store: WorldStore;

  beforeEach(() => {
    document.body.innerHTML = "";
    registerAllSkinSdkElements();
    transport = new MockIpcTransport();
    setSkinIpcTransport(transport);
    client = new SkinSdkClient(transport);
    store = new WorldStore(client);
    store.loadSnapshot(createSampleSnapshot());
    transport.onInvoke("group_chat_history", () => []);
    transport.onInvoke("group_chat_post", () => ({
      msg_id: "m1",
      woken_bots: [],
      woken_sessions: [],
      paused_for_turn_limit: false,
      consecutive_bot_turns: 0,
    }));
  });

  it("group chat posts and reads proj:<id>:workspace and follows a Project switch", async () => {
    const chat = new BsChatPane();
    chat.store = store;
    chat.client = client;
    chat.mode = "group";
    chat.projectId = "proj_acme";
    chat.channelId = "workspace";
    document.body.appendChild(chat);
    expect(chat.channelId).toBe("proj:proj_acme:workspace");
    await vi.waitFor(() => {
      expect(transport.calls.some((c) => c.cmd === "group_chat_history")).toBe(true);
    });
    expect(
      transport.calls.find((c) => c.cmd === "group_chat_history")?.args?.channel_id,
    ).toBe("proj:proj_acme:workspace");
    // The heading shows the short name.
    expect(chat.shadowRoot?.textContent).toContain("# workspace");

    chat.channelId = projectWorkspaceChannelId("proj_acme");
    chat.projectId = "proj_mobile";
    expect(chat.channelId).toBe("proj:proj_mobile:workspace");

    const input = chat.shadowRoot?.querySelector<HTMLTextAreaElement>('[data-field="chat-input"]');
    if (!input) throw new Error("no input");
    input.value = "hello";
    input.dispatchEvent(new Event("input"));
    await chat.sendCurrentDraft();
    expect(transport.calls.find((c) => c.cmd === "group_chat_post")?.args?.channel_id).toBe(
      "proj:proj_mobile:workspace",
    );
  });

  it("roster and switcher say Projects, Group chat and Bots", () => {
    const roster = new BsBotRoster();
    roster.store = store;
    roster.client = client;
    roster.projectId = "proj_acme";
    document.body.appendChild(roster);
    const text = roster.shadowRoot?.textContent ?? "";
    expect(text).toContain("Group chat");
    expect(text).toContain("Bots");
    expect(text).not.toContain("Agents");

    let channel: string | undefined;
    roster.addEventListener("bs-group-select", (ev) => {
      channel = (ev as CustomEvent<{ channelId: string }>).detail.channelId;
    });
    roster.shadowRoot
      ?.querySelector<HTMLButtonElement>('[data-action="select-group-chat"]')
      ?.click();
    expect(channel).toBe("proj:proj_acme:workspace");

    const switcher = new BsNodeProjectSwitcher();
    switcher.store = store;
    switcher.client = client;
    document.body.appendChild(switcher);
    expect(switcher.shadowRoot?.textContent).toContain("Projects");
    expect(switcher.shadowRoot?.textContent).not.toContain("Workspace");
  });
});
