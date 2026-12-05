// The chat pane: what it shows, the composer, the menus and the callbacks. The sessions,
// stored history and streamed replies are in ChatPane.conversations.test.tsx.
import { act, fireEvent, waitFor } from "@testing-library/react";
import { describe, expect, it, vi } from "vitest";
import type { ChatMessage } from "../src/types.js";
import { projectWorkspaceChannelId } from "../src/utils/channels.js";
import { mountChat, settle } from "./chat-fixture.js";
import { createTestSdk } from "./harness.js";
import { createSampleSnapshot } from "./mock-ipc.js";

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
  it("renders safely against XSS, supports @bot autocomplete, send, and spin off task", async () => {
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
        body: "Here is a fix:\n```ts\nconst x = 1;\n```\n<script>window.__xss=1</script> [bad](javascript:alert(1))",
        created_at_ms: 101,
      },
    }));
    sdk.transport.onInvoke("session_spawn_task", () => ({ session_id: "sess_spawned_1" }));
    const onTaskSpawned = vi.fn();
    const chat = mountChat(sdk, { ...DM, onTaskSpawned });
    const { container } = chat;

    // Trigger @bot autocomplete
    chat.type("Hey @rev");
    expect(container.querySelector('[data-testid="mention-autocomplete"]')).toBeTruthy();
    fireEvent.click(container.querySelector('[data-mention-bot="bot_reviewer"]')!);
    expect(chat.input().value).toBe("Hey @reviewer ");
    expect(container.querySelector('[data-testid="mention-autocomplete"]')).toBeNull();
    expect(document.activeElement).toBe(chat.input());

    // Send message
    fireEvent.click(container.querySelector('[data-action="send-chat"]')!);
    expect(chat.input().value).toBe("");
    await waitFor(() => expect(chat.messageIds().length).toBeGreaterThanOrEqual(2));
    expect(chat.callsOf("chat_send_message")[0]).toEqual({
      bot_id: "bot_main",
      project_id: "proj_acme",
      session_id: null,
      body: "Hey @reviewer",
    });

    // XSS verification: no <script> tag or javascript: <a> injected
    expect(container.querySelector("script")).toBeNull();
    expect(container.querySelector('a[href^="javascript:"]')).toBeNull();
    expect(container.textContent).toContain("<script>window.__xss=1</script>");
    expect(container.querySelector("pre code")?.textContent).toContain("const x = 1;");

    // Spin off task from bot reply, through its right-click menu
    expect(container.querySelector('[data-action="spin-off-task"]')).toBeNull();
    const reply = container.querySelector('[data-sender-kind="bot"][data-msg-id="m_bot"]')!;
    expect(reply.getAttribute("aria-haspopup")).toBe("menu");
    expect(reply.getAttribute("tabindex")).toBe("0");
    fireEvent.contextMenu(reply, { clientX: 20, clientY: 20 });
    const menu = container.querySelector('[data-testid="message-menu"]')!;
    expect(menu.getAttribute("role")).toBe("menu");
    const spin = menu.querySelector<HTMLButtonElement>(
      '[data-action="spin-off-task"][data-msg-id="m_bot"]',
    )!;
    expect(spin.getAttribute("role")).toBe("menuitem");
    expect(spin.textContent).toBe("Spin off as Task");
    expect(document.activeElement).toBe(spin);
    fireEvent.click(spin);
    expect(container.querySelector('[data-testid="message-menu"]')).toBeNull();

    await waitFor(() => expect(onTaskSpawned).toHaveBeenCalledWith("sess_spawned_1"));
    const spawn = chat.callsOf("session_spawn_task")[0];
    expect(spawn).toMatchObject({
      bot_id: "bot_main",
      project_id: "proj_acme",
      origin_session_id: "sess_chat_1",
      title: "Here is a fix:",
      isolate_worktree: true,
    });
    expect(spawn?.distilled_brief).toContain("Here is a fix");
    expect(spawn).not.toHaveProperty("prompt");
  });

  it("closes the menu of a message on Escape and on a press outside, and copies the text", async () => {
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
      const menu = (): Element | null => container.querySelector('[data-testid="message-menu"]');

      fireEvent.contextMenu(message, { clientX: 5, clientY: 5 });
      expect(menu()).toBeTruthy();
      fireEvent.keyDown(document.activeElement!, { key: "Escape" });
      expect(menu()).toBeNull();

      // The keyboard opens the menu too.
      fireEvent.keyDown(message, { key: "F10", shiftKey: true });
      expect(menu()).toBeTruthy();
      fireEvent.pointerDown(menu()!);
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

  it("follows the latest message only while the user is at the bottom", async () => {
    // happy-dom has no layout: give every element a list of 1000 px in a view of 400 px.
    const proto = HTMLElement.prototype;
    Object.defineProperty(proto, "scrollHeight", { configurable: true, get: () => 1000 });
    Object.defineProperty(proto, "clientHeight", { configurable: true, get: () => 400 });
    try {
      const sdk = createTestSdk();
      sdk.transport.onInvoke("chat_send_message", () => ({ session_id: "sess_chat_1" }));
      const chat = mountChat(sdk, DM);
      const list = chat.container.querySelector<HTMLElement>(".bs-chat-scroll")!;
      const scrollTo = (top: number): void => {
        list.scrollTop = top;
        fireEvent.scroll(list);
      };
      // Any world change renders the pane again (a Bot changes state, a turn streams).
      const worldChange = (): void => act(() => sdk.store.loadSnapshot(createSampleSnapshot()));

      // At the bottom: a render keeps the latest message in view.
      expect(list.scrollTop).toBe(1000);
      worldChange();
      expect(list.scrollTop).toBe(1000);

      // The user scrolls up to read: renders leave the position alone.
      scrollTo(120);
      worldChange();
      worldChange();
      expect(list.scrollTop).toBe(120);

      // A few pixels above the bottom still count as the bottom.
      scrollTo(590);
      worldChange();
      expect(list.scrollTop).toBe(1000);

      // Scrolled up again, then back to the bottom: following starts again.
      scrollTo(300);
      worldChange();
      expect(list.scrollTop).toBe(300);
      scrollTo(600);
      worldChange();
      expect(list.scrollTop).toBe(1000);

      // A message the user sends is always in view, also after scrolling up.
      scrollTo(50);
      worldChange();
      expect(list.scrollTop).toBe(50);
      chat.send("hello");
      await waitFor(() => expect(chat.messageIds().length).toBeGreaterThanOrEqual(1));
      expect(list.scrollTop).toBe(1000);

      // Another Bot's conversation opens at its latest message.
      scrollTo(10);
      worldChange();
      expect(list.scrollTop).toBe(10);
      chat.setProps({ ...DM, botId: "bot_reviewer" });
      expect(list.scrollTop).toBe(1000);
    } finally {
      delete (proto as unknown as Record<string, unknown>).scrollHeight;
      delete (proto as unknown as Record<string, unknown>).clientHeight;
    }
  });

  it("puts the focus in the composer when it mounts and when the conversation changes", () => {
    const sdk = createTestSdk();
    const chat = mountChat(sdk, DM);
    expect(document.activeElement).toBe(chat.input());

    for (const next of [
      { ...DM, botId: "bot_reviewer" },
      { ...DM, botId: "bot_reviewer", projectId: "proj_other" },
      { mode: "group", projectId: "proj_other", channelId: "workspace" } as const,
      { mode: "group", projectId: "proj_other", channelId: "design" } as const,
    ]) {
      chat.input().blur();
      expect(document.activeElement).not.toBe(chat.input());
      chat.setProps(next);
      expect(document.activeElement).toBe(chat.input());
    }
  });

  it("keeps the composer, its text and its focus while the World changes", () => {
    const sdk = createTestSdk();
    const chat = mountChat(sdk, DM);
    const input = chat.input();
    chat.type("half a thou");
    input.setSelectionRange(4, 4);

    act(() => sdk.store.loadSnapshot(createSampleSnapshot()));
    act(() =>
      sdk.store.applyDelta({
        type: "session_output_delta",
        session_id: "sess_chat_1",
        turn_id: "turn_x",
        channel: "assistant",
        text: "streaming",
      }),
    );

    expect(chat.input()).toBe(input);
    expect(input.value).toBe("half a thou");
    expect(input.selectionStart).toBe(4);
    expect(document.activeElement).toBe(input);
    // The draft stays when the user opens another conversation.
    chat.setProps({ ...DM, botId: "bot_reviewer" });
    expect(chat.input().value).toBe("half a thou");
  });

  it("shows the Bot or the channel in the header, the empty stage and the placeholder", () => {
    const sdk = createTestSdk();
    const chat = mountChat(sdk, DM);
    const { container } = chat;
    const root = container.firstElementChild!;
    expect(root.className).toBe("bs-root bs-chat-pane");
    expect(container.querySelector("header h3")?.textContent).toBe("Main");
    expect(container.querySelector("header")?.textContent).toContain("Coordinator");
    expect(container.querySelector("header .bs-dot-working")).toBeTruthy();
    expect(container.textContent).toContain("Ask Main anything");
    expect(chat.input().placeholder).toBe("Message Main…");
    expect(container.querySelector('[data-action="send-chat"]')?.getAttribute("aria-label")).toBe(
      "Send message",
    );
    expect(container.textContent).toContain("↵ send · ⌘↵ background task");

    chat.setProps({ mode: "group", projectId: "proj_acme", channelId: "workspace" });
    expect(container.querySelector("header h3")?.textContent).toBe("# workspace");
    expect(container.querySelector("header")?.textContent).toContain("2 Bots listening");
    expect(container.querySelector("header .bs-dot")).toBeNull();
    expect(container.textContent).toContain("Collaborate in #workspace");
    expect(chat.input().placeholder).toBe("Message #workspace (@ to mention a Bot)…");
    // One Bot of the sample World is working.
    const working = container.querySelector('[data-testid="bot-working"]');
    expect(working?.getAttribute("role")).toBe("status");
    expect(working?.textContent).toBe("Main is working");
  });

  it("posts to the group chat channel and mentions a Bot from its pill", async () => {
    const sdk = createTestSdk();
    sdk.transport.onInvoke("group_chat_post", () => ({
      msg_id: "gmsg_1",
      woken_bots: ["bot_reviewer"],
      paused_for_turn_limit: false,
    }));
    const chat = mountChat(sdk, { mode: "group", projectId: "proj_acme", channelId: "engineering" });

    chat.type("Check");
    fireEvent.click(chat.container.querySelector('[title="Mention Reviewer"]')!);
    expect(chat.input().value).toBe("Check @reviewer ");
    chat.send("Check @reviewer please");

    await waitFor(() => {
      expect(chat.callsOf("group_chat_post")[0]).toEqual({
        channel_id: "engineering",
        project_id: "proj_acme",
        body: "Check @reviewer please",
      });
    });
    // The stored message takes the place of the one the pane showed at once.
    await waitFor(() => expect(chat.messageIds()).toEqual(["gmsg_1"]));
    // A message of the group chat names its author.
    expect(chat.container.querySelector('[data-msg-id="gmsg_1"] .bs-msg-author')?.textContent).toBe(
      "You",
    );
  });

  it("group chat posts and reads proj:<id>:workspace and follows a Project switch", async () => {
    const sdk = createTestSdk();
    sdk.transport.onInvoke("group_chat_history", () => []);
    sdk.transport.onInvoke("group_chat_post", () => ({
      msg_id: "m1",
      woken_bots: [],
      woken_sessions: [],
      paused_for_turn_limit: false,
      consecutive_bot_turns: 0,
    }));
    const chat = mountChat(sdk, { mode: "group", projectId: "proj_acme", channelId: "workspace" });
    await waitFor(() => expect(chat.callsOf("group_chat_history").length).toBe(1));
    expect(chat.callsOf("group_chat_history")[0]).toEqual({
      channel_id: "proj:proj_acme:workspace",
      project_id: "proj_acme",
    });
    // The heading shows the short name.
    expect(chat.container.textContent).toContain("# workspace");

    // The parent still names the first Project's channel after it changed the Project.
    chat.setProps({
      mode: "group",
      projectId: "proj_mobile",
      channelId: projectWorkspaceChannelId("proj_acme"),
    });
    chat.send("hello");
    await waitFor(() => expect(chat.callsOf("group_chat_post").length).toBe(1));
    expect(chat.callsOf("group_chat_post")[0]?.channel_id).toBe("proj:proj_mobile:workspace");
    expect(chat.callsOf("group_chat_history").at(-1)?.channel_id).toBe(
      "proj:proj_mobile:workspace",
    );
  });

  it("runs the draft as a background Task from the Task button and from ⌘Enter", async () => {
    const sdk = createTestSdk();
    let n = 0;
    sdk.transport.onInvoke("session_spawn_task", () => ({ session_id: `sess_task_${++n}` }));
    const onTaskSpawned = vi.fn();
    const chat = mountChat(sdk, { ...DM, onTaskSpawned });

    chat.type("Fix the tax rounding\nand add tests");
    fireEvent.click(chat.container.querySelector('[data-action="spawn-draft-task"]')!);
    expect(chat.input().value).toBe("");
    await waitFor(() => expect(onTaskSpawned).toHaveBeenCalledWith("sess_task_1"));
    expect(chat.callsOf("session_spawn_task")[0]).toEqual({
      bot_id: "bot_main",
      project_id: "proj_acme",
      origin_session_id: null,
      title: "Fix the tax rounding",
      distilled_brief: "Fix the tax rounding\nand add tests",
      isolate_worktree: true,
    });

    chat.type("Second task");
    fireEvent.keyDown(chat.input(), { key: "Enter", metaKey: true });
    await waitFor(() => expect(onTaskSpawned).toHaveBeenCalledWith("sess_task_2"));
    // The Task did not go out as a chat message.
    expect(chat.callsOf("chat_send_message")).toEqual([]);

    // The starter of an empty conversation does the same with its own brief.
    fireEvent.click(chat.getByText("Audit codebase in background task"));
    await waitFor(() => expect(onTaskSpawned).toHaveBeenCalledWith("sess_task_3"));
    expect(chat.callsOf("session_spawn_task")[2]?.distilled_brief).toBe(
      "Audit repository health and test coverage",
    );
  });

  it("shows why a Task did not start", async () => {
    const sdk = createTestSdk();
    sdk.transport.onInvoke("session_spawn_task", () => {
      throw new Error("no worktree");
    });
    const onTaskSpawned = vi.fn();
    const chat = mountChat(sdk, { ...DM, onTaskSpawned });
    chat.type("Do it");
    fireEvent.click(chat.container.querySelector('[data-action="spawn-draft-task"]')!);
    await waitFor(() =>
      expect(chat.container.querySelector(".bs-error")?.textContent).toBe("no worktree"),
    );
    expect(onTaskSpawned).not.toHaveBeenCalled();
  });

  it("sends with Enter, keeps Shift+Enter for a new line, and sends a starter", async () => {
    const sdk = createTestSdk();
    sdk.transport.onInvoke("chat_send_message", () => ({ session_id: "sess_chat_1" }));
    const chat = mountChat(sdk, DM);

    chat.type("line one");
    fireEvent.keyDown(chat.input(), { key: "Enter", shiftKey: true });
    expect(chat.callsOf("chat_send_message")).toEqual([]);
    fireEvent.keyDown(chat.input(), { key: "Enter" });
    await waitFor(() => expect(chat.callsOf("chat_send_message").length).toBe(1));
    expect(chat.callsOf("chat_send_message")[0]?.body).toBe("line one");

    chat.setProps({ ...DM, botId: "bot_reviewer" });
    fireEvent.click(chat.getByText("Summarize project status"));
    await waitFor(() => expect(chat.callsOf("chat_send_message").length).toBe(2));
    expect(chat.callsOf("chat_send_message")[1]).toMatchObject({
      bot_id: "bot_reviewer",
      body: "Summarize the current project status and next priorities.",
    });
  });

  it("shows the card of a finished Task and reports Inspect", async () => {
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
    expect(card.textContent).toContain("Fix tax");
    expect(card.textContent).toContain("Branch: bs/main/fix-tax");
    expect(card.querySelector(".bs-dot-completed")).toBeTruthy();
    // A Task card has no right-click menu.
    expect(card.closest("[data-sender-kind]")?.hasAttribute("aria-haspopup")).toBe(false);

    fireEvent.click(card.querySelector('[data-action="inspect-callback"]')!);
    expect(onInspectSession).toHaveBeenCalledWith("sess_spawned_1");
  });

  it("shows history that arrives late without taking the focus, and nothing after it unmounts", async () => {
    const sdk = createTestSdk();
    let release: (v: unknown) => void = () => {};
    sdk.transport.onInvoke("chat_history", () => new Promise((resolve) => (release = resolve)));
    sdk.transport.onInvoke("chat_send_message", () => new Promise(() => {}));
    const history = { session_id: "sess_old", messages: [storedMessage({})] };
    const errors = vi.spyOn(console, "error").mockImplementation(() => {});
    try {
      const chat = mountChat(sdk, DM);
      // The user works somewhere else when the history arrives.
      const elsewhere = document.createElement("button");
      document.body.appendChild(elsewhere);
      elsewhere.focus();
      await waitFor(() => expect(chat.callsOf("chat_history").length).toBe(1));
      await act(async () => release(history));
      await waitFor(() => expect(chat.messageIds()).toEqual(["ev_1"]));
      expect(document.activeElement).toBe(elsewhere);
      elsewhere.remove();

      // A load and a send that end after the pane left the page change nothing and do not throw.
      chat.setProps({ ...DM, botId: "bot_reviewer" });
      chat.send("still on its way");
      await waitFor(() => expect(chat.callsOf("chat_history").length).toBe(2));
      chat.unmount();
      await act(async () => release(history));
      await settle();
      expect(chat.container.childElementCount).toBe(0);
      expect(errors).not.toHaveBeenCalled();
    } finally {
      errors.mockRestore();
    }
  });
});
