// The chat pane: composer, menus, scrolling, group channels, and task callbacks.
// Sessions, stored history, and streamed replies live in ChatPane.conversations.test.tsx.
import { act, fireEvent, waitFor } from "@testing-library/react";
import { describe, expect, it, vi } from "vitest";
import type { ChatMessage } from "../src/types.js";
import { projectWorkspaceChannelId } from "../src/utils/channels.js";
import { mountChat } from "./chat-fixture.js";
import { createTestSdk } from "./harness.js";

const DM = { mode: "dm", botId: "bot_main", projectId: "proj_acme" } as const;

function storedMessage(over: Partial<ChatMessage>): ChatMessage {
  return {
    msg_id: "ev_1",
    sender_kind: "bot",
    sender_id: "bot_main",
    sender_name: "Main",
    body: "Stored answer",
    created_at_ms: 1,
    mentions: [],
    task_callback: null,
    ...over,
  };
}

describe("<ChatPane>", () => {
  it("supports @bot autocomplete, sending messages, and spinning off a reply as a Task", async () => {
    const sdk = createTestSdk();
    sdk.transport.onInvoke("chat_send_message", (args) => ({
      session_id: "sess_chat_1",
      message: {
        msg_id: "m_user",
        sender_kind: "user",
        sender_id: "user",
        body: String(args?.body ?? ""),
        created_at_ms: 100,
      },
      reply: {
        msg_id: "m_bot",
        sender_kind: "bot",
        sender_id: "bot_main",
        sender_name: "Main",
        body: "Here is a fix:\n```ts\nconst x = 1;\n```",
        created_at_ms: 101,
      },
    }));
    sdk.transport.onInvoke("session_spawn_task", () => ({ session_id: "sess_spawned_1" }));
    const onTaskSpawned = vi.fn();
    const chat = mountChat(sdk, { ...DM, onTaskSpawned });
    const { container } = chat;

    // @bot autocomplete inserts slug and returns focus to input.
    chat.type("Hey @rev");
    fireEvent.click(container.querySelector('[data-mention-bot="bot_reviewer"]')!);
    expect(chat.input().value).toBe("Hey @reviewer ");
    expect(container.querySelector('[data-testid="mention-autocomplete"]')).toBeNull();
    expect(document.activeElement).toBe(chat.input());

    // Send message.
    fireEvent.click(container.querySelector('[data-action="send-chat"]')!);
    expect(chat.input().value).toBe("");
    await waitFor(() => expect(chat.messageIds().length).toBeGreaterThanOrEqual(2));
    expect(chat.callsOf("chat_send_message")[0]).toEqual({
      bot_id: "bot_main",
      project_id: "proj_acme",
      session_id: null,
      body: "Hey @reviewer",
    });

    // Spin off task from bot reply via context menu.
    const reply = container.querySelector('[data-sender-kind="bot"][data-msg-id="m_bot"]')!;
    fireEvent.contextMenu(reply, { clientX: 20, clientY: 20 });
    const spin = container.querySelector<HTMLButtonElement>('[data-action="spin-off-task"]')!;
    expect(document.activeElement).toBe(spin);
    fireEvent.click(spin);
    expect(container.querySelector('[data-testid="message-menu"]')).toBeNull();

    await waitFor(() => expect(onTaskSpawned).toHaveBeenCalledWith("sess_spawned_1"));
    expect(chat.callsOf("session_spawn_task")[0]).toMatchObject({
      bot_id: "bot_main",
      project_id: "proj_acme",
      origin_session_id: "sess_chat_1",
      title: "Here is a fix:",
      isolate_worktree: true,
    });
  });

  it("opens message menu via keyboard, copies text, and dismisses on Escape or outside press", async () => {
    const sdk = createTestSdk();
    sdk.transport.onInvoke("chat_history", () => ({
      session_id: "sess_old",
      messages: [storedMessage({})],
    }));
    const writeText = vi.fn(() => Promise.resolve());
    Object.defineProperty(navigator, "clipboard", { configurable: true, value: { writeText } });
    try {
      const chat = mountChat(sdk, DM);
      await waitFor(() => expect(chat.messageIds()).toEqual(["ev_1"]));
      const { container } = chat;
      const message = container.querySelector('[data-sender-kind="bot"]')!;
      const menu = () => container.querySelector('[data-testid="message-menu"]');

      fireEvent.contextMenu(message, { clientX: 5, clientY: 5 });
      expect(menu()).toBeTruthy();
      fireEvent.keyDown(document.activeElement!, { key: "Escape" });
      expect(menu()).toBeNull();

      fireEvent.keyDown(message, { key: "F10", shiftKey: true });
      expect(menu()).toBeTruthy();
      fireEvent.pointerDown(document.body);
      expect(menu()).toBeNull();

      fireEvent.keyDown(message, { key: "ContextMenu" });
      fireEvent.click(menu()!.querySelector('[data-action="copy-message"]')!);
      expect(writeText).toHaveBeenCalledWith("Stored answer");
      expect(menu()).toBeNull();
    } finally {
      delete (navigator as unknown as Record<string, unknown>).clipboard;
    }
  });

  it("auto-follows latest messages unless the user scrolled up, and resumes on send or switch", async () => {
    const proto = HTMLElement.prototype;
    Object.defineProperty(proto, "scrollHeight", { configurable: true, get: () => 1000 });
    Object.defineProperty(proto, "clientHeight", { configurable: true, get: () => 400 });
    try {
      const sdk = createTestSdk();
      sdk.transport.onInvoke("chat_send_message", () => ({ session_id: "sess_chat_1" }));
      const chat = mountChat(sdk, DM);
      const list = chat.container.querySelector<HTMLElement>(".bs-chat-scroll")!;
      const scrollTo = (top: number) => {
        list.scrollTop = top;
        fireEvent.scroll(list);
      };

      expect(list.scrollTop).toBe(1000);

      // Scrolled up: sending does scroll back to bottom.
      scrollTo(120);
      chat.send("hello");
      await waitFor(() => expect(chat.messageIds().length).toBeGreaterThanOrEqual(1));
      expect(list.scrollTop).toBe(1000);

      // Scrolled up again: streaming update leaves position alone.
      scrollTo(120);
      act(() =>
        sdk.store.applyDelta({
          type: "session_output_delta",
          session_id: "sess_chat_1",
          turn_id: "turn_s",
          channel: "assistant",
          text: "streamed",
        }),
      );
      expect(list.scrollTop).toBe(120);

      // Switching Bot opens at bottom.
      chat.setProps({ ...DM, botId: "bot_reviewer" });
      expect(list.scrollTop).toBe(1000);
    } finally {
      delete (proto as unknown as Record<string, unknown>).scrollHeight;
      delete (proto as unknown as Record<string, unknown>).clientHeight;
    }
  });

  it("focuses the composer on mount and conversation switch, and keeps the draft of each conversation", () => {
    const sdk = createTestSdk();
    const chat = mountChat(sdk, DM);
    expect(document.activeElement).toBe(chat.input());

    chat.type("half a thought");
    chat.input().blur();
    chat.setProps({ ...DM, botId: "bot_reviewer" });
    expect(document.activeElement).toBe(chat.input());
    expect(chat.input().value).toBe("");
    chat.setProps(DM);
    expect(chat.input().value).toBe("half a thought");
  });

  it("posts to group chat channels, supports mention pills, and follows Project switches", async () => {
    const sdk = createTestSdk();
    sdk.transport.onInvoke("group_chat_history", () => []);
    sdk.transport.onInvoke("group_chat_post", () => ({
      msg_id: "gmsg_1",
      woken_bots: ["bot_reviewer"],
      paused_for_turn_limit: false,
    }));
    const chat = mountChat(sdk, { mode: "group", projectId: "proj_acme", channelId: "workspace" });
    await waitFor(() => expect(chat.callsOf("group_chat_history").length).toBe(1));
    expect(chat.callsOf("group_chat_history")[0]).toEqual({
      channel_id: "proj:proj_acme:workspace",
      project_id: "proj_acme",
    });

    chat.type("Check");
    fireEvent.click(chat.container.querySelector('[title="Mention Reviewer"]')!);
    expect(chat.input().value).toBe("Check @reviewer ");

    // Switching Project redirects the workspace channel to the new Project.
    chat.setProps({
      mode: "group",
      projectId: "proj_mobile",
      channelId: projectWorkspaceChannelId("proj_acme"),
    });
    chat.send("hello");
    await waitFor(() => expect(chat.callsOf("group_chat_post").length).toBe(1));
    expect(chat.callsOf("group_chat_post")[0]?.channel_id).toBe("proj:proj_mobile:workspace");
    await waitFor(() => expect(chat.messageIds()).toEqual(["gmsg_1"]));
  });

  it("handles Enter vs Shift+Enter, ⌘Enter / Task button, starters, and task spawn errors", async () => {
    const sdk = createTestSdk();
    let n = 0;
    sdk.transport.onInvoke("chat_send_message", () => ({ session_id: "sess_chat_1" }));
    sdk.transport.onInvoke("session_spawn_task", () => ({ session_id: `sess_task_${++n}` }));
    const onTaskSpawned = vi.fn();
    const chat = mountChat(sdk, { ...DM, onTaskSpawned });

    chat.type("line one");
    fireEvent.keyDown(chat.input(), { key: "Enter", shiftKey: true });
    expect(chat.callsOf("chat_send_message")).toEqual([]);
    fireEvent.keyDown(chat.input(), { key: "Enter" });
    await waitFor(() => expect(chat.callsOf("chat_send_message").length).toBe(1));

    chat.type("Fix tax\nand tests");
    fireEvent.keyDown(chat.input(), { key: "Enter", metaKey: true });
    await waitFor(() => expect(onTaskSpawned).toHaveBeenCalledWith("sess_task_1"));
    expect(chat.callsOf("session_spawn_task")[0]).toMatchObject({
      title: "Fix tax",
      distilled_brief: "Fix tax\nand tests",
    });

    sdk.transport.onInvoke("session_spawn_task", () => {
      throw new Error("no worktree");
    });
    chat.type("Do it");
    fireEvent.click(chat.container.querySelector('[data-action="spawn-draft-task"]')!);
    await waitFor(() =>
      expect(chat.container.querySelector(".bs-error")?.textContent).toBe("no worktree"),
    );
  });

  it("renders Task Completed callback cards and reports Inspect clicks", async () => {
    const sdk = createTestSdk();
    sdk.transport.onInvoke("chat_history", () => ({
      session_id: "sess_old",
      messages: [
        storedMessage({
          msg_id: "cb_1",
          sender_kind: "system",
          sender_id: "sess_spawned_1",
          sender_name: "Task Completed",
          body: "All tests pass",
          task_callback: {
            task_session_id: "sess_spawned_1",
            title: "Fix tax",
            status: "completed",
            summary: "All tests pass",
            worktree_branch: "bs/main/fix-tax",
          },
        }),
      ],
    }));
    const onInspectSession = vi.fn();
    const chat = mountChat(sdk, { ...DM, onInspectSession });
    const card = await waitFor(() => {
      const found = chat.container.querySelector('[data-task-callback="sess_spawned_1"]');
      expect(found).toBeTruthy();
      return found!;
    });
    expect(card.textContent).toContain("Branch: bs/main/fix-tax");
    fireEvent.click(card.querySelector('[data-action="inspect-callback"]')!);
    expect(onInspectSession).toHaveBeenCalledWith("sess_spawned_1");
  });
});
