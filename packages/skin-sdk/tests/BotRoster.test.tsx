import { act, fireEvent, waitFor } from "@testing-library/react";
import { describe, expect, it, vi } from "vitest";
import { BotRoster } from "../src/components/BotRoster.js";
import type { ChatListItem } from "../src/ipc.js";
import { callsOf, createTestSdk, renderWithSdk } from "./harness.js";

describe("<BotRoster>", () => {
  it("lists the Project's Bots and marks selection for Bot vs group chat", () => {
    const sdk = createTestSdk();
    const view = renderWithSdk(
      <BotRoster projectId="proj_acme" selectedBotId="bot_main" />,
      sdk,
    );

    expect(
      view.container.querySelector('[data-bot-id="bot_main"]')?.getAttribute("data-selected"),
    ).toBe("true");
    expect(
      view.container.querySelector('[data-bot-id="bot_reviewer"]')?.getAttribute("data-selected"),
    ).toBe("false");

    view.rerender(<BotRoster projectId="proj_acme" selectedBotId="bot_main" groupActive />);
    expect(
      view.container.querySelector('[data-action="select-group-chat"]')?.getAttribute("data-selected"),
    ).toBe("true");
    expect(
      view.container.querySelector('[data-bot-id="bot_main"]')?.getAttribute("data-selected"),
    ).toBe("false");
  });

  it("reports Bot, group chat and edit clicks without bubbling edit into select", () => {
    const sdk = createTestSdk();
    const onSelectBot = vi.fn();
    const onSelectGroup = vi.fn();
    const onEditBot = vi.fn();
    const { container, getByRole } = renderWithSdk(
      <BotRoster
        projectId="proj_acme"
        onSelectBot={onSelectBot}
        onSelectGroup={onSelectGroup}
        onEditBot={onEditBot}
      />,
      sdk,
    );

    fireEvent.click(container.querySelector('[data-bot-id="bot_reviewer"]')!);
    expect(onSelectBot).toHaveBeenCalledWith("bot_reviewer");

    fireEvent.click(container.querySelector('[data-action="select-group-chat"]')!);
    expect(onSelectGroup).toHaveBeenCalledWith("proj:proj_acme:workspace");

    fireEvent.click(getByRole("button", { name: "Edit Main" }));
    expect(onEditBot).toHaveBeenCalledWith("bot_main");
    expect(onSelectBot).toHaveBeenCalledTimes(1);
  });

  it("lists each Bot's chats under it, newest first, and marks the open chat", async () => {
    const sdk = createTestSdk();
    sdk.transport.onInvoke("chat_list", (args) =>
      args?.bot_id === "bot_main" ? chats(3) : [],
    );
    const onSelectBot = vi.fn();
    const onSelectChat = vi.fn();
    const view = renderWithSdk(
      <BotRoster
        projectId="proj_acme"
        selectedBotId="bot_main"
        selectedSessionId="sess_2"
        onSelectBot={onSelectBot}
        onSelectChat={onSelectChat}
      />,
      sdk,
    );
    await waitFor(() => expect(chatRows(view.container, "bot_main")).toHaveLength(3));
    expect(callsOf(sdk, "chat_list")).toContainEqual({ bot_id: "bot_main", project_id: "proj_acme" });
    expect(chatRows(view.container, "bot_main").map((r) => r.textContent)).toEqual([
      "Chat 1",
      "Chat 2",
      "Chat 3",
    ]);
    expect(chatRows(view.container, "bot_reviewer")).toHaveLength(0);

    // The open chat's row is selected, not the Bot row.
    const selected = (el: Element | null | undefined) => el?.getAttribute("data-selected");
    expect(selected(view.container.querySelector('[data-chat-session-id="sess_2"]'))).toBe("true");
    expect(selected(view.container.querySelector('[data-chat-session-id="sess_1"]'))).toBe("false");
    expect(selected(view.container.querySelector('[data-bot-id="bot_main"]'))).toBe("false");

    // A chat row opens that chat; the Bot row opens the Bot's most recent chat.
    fireEvent.click(view.container.querySelector('[data-chat-session-id="sess_3"]')!);
    expect(onSelectChat).toHaveBeenCalledWith("bot_main", "sess_3");
    fireEvent.click(view.container.querySelector('[data-bot-id="bot_main"]')!);
    expect(onSelectBot).toHaveBeenCalledWith("bot_main", "sess_1");
  });

  it("shows the five newest chats and the open one, and Show more lists all", async () => {
    const sdk = createTestSdk();
    sdk.transport.onInvoke("chat_list", (args) => (args?.bot_id === "bot_main" ? chats(8) : []));
    const view = renderWithSdk(
      <BotRoster projectId="proj_acme" selectedBotId="bot_main" selectedSessionId="sess_7" />,
      sdk,
    );
    const ids = () =>
      chatRows(view.container, "bot_main").map((r) => r.getAttribute("data-chat-session-id"));
    await waitFor(() => expect(ids()).toEqual(["sess_1", "sess_2", "sess_3", "sess_4", "sess_5", "sess_7"]));

    const more = view.container.querySelector<HTMLButtonElement>('[data-action="toggle-more-chats"]')!;
    expect(more.textContent).toBe("Show more");
    fireEvent.click(more);
    expect(ids()).toHaveLength(8);
    expect(more.textContent).toBe("Show less");
    expect(more.getAttribute("aria-expanded")).toBe("true");
  });

  it("starts a new chat from the Bot's + and opens it", async () => {
    const sdk = createTestSdk();
    let list = chats(1);
    sdk.transport.onInvoke("chat_list", (args) => (args?.bot_id === "bot_main" ? list : []));
    sdk.transport.onInvoke("chat_command_run", () => {
      list = [{ ...chats(1)[0], session_id: "sess_new", title: "New chat" }, ...chats(1)];
      return { kind: "new_session", session_id: "sess_new", reused: false };
    });
    const onSelectChat = vi.fn();
    const view = renderWithSdk(
      <BotRoster projectId="proj_acme" onSelectChat={onSelectChat} />,
      sdk,
    );
    await waitFor(() => expect(chatRows(view.container, "bot_main")).toHaveLength(1));

    fireEvent.click(view.getByRole("button", { name: "New chat with Main" }));
    await waitFor(() => expect(onSelectChat).toHaveBeenCalledWith("bot_main", "sess_new"));
    expect(callsOf(sdk, "chat_command_run")).toEqual([
      { name: "new", args: "", bot_id: "bot_main", project_id: "proj_acme", session_id: null },
    ]);
    await waitFor(() =>
      expect(chatRows(view.container, "bot_main").map((r) => r.textContent)).toEqual([
        "New chat",
        "Chat 1",
      ]),
    );
  });

  it("loads a Bot's chats again when one of its chats changes in the World", async () => {
    const sdk = createTestSdk();
    let title = "New chat";
    sdk.transport.onInvoke("chat_list", (args) =>
      args?.bot_id === "bot_main" ? [{ ...chats(1)[0], title }] : [],
    );
    const view = renderWithSdk(<BotRoster projectId="proj_acme" />, sdk);
    await waitFor(() => expect(chatRows(view.container, "bot_main")[0]?.textContent).toBe("New chat"));

    // The first message starts a turn: the chat session changes, and its title arrives.
    title = "Plan the release";
    act(() =>
      sdk.store.applyDelta({
        type: "entity_upserted",
        entity: {
          entity_kind: "session",
          id: "sess_1",
          kind: "chat",
          node_id: "node_local",
          project_id: "proj_acme",
          bot_id: "bot_main",
          title: "Chat with bot_main",
          state: "thinking",
          activity: "thinking",
          created_at_ms: 1,
          updated_at_ms: 50,
        },
      } as never),
    );
    await waitFor(() =>
      expect(chatRows(view.container, "bot_main")[0]?.textContent).toBe("Plan the release"),
    );
  });
});

/** `count` chats of a Bot, newest first: `sess_1` (`Chat 1`) is the newest. */
function chats(count: number): ChatListItem[] {
  return Array.from({ length: count }, (_, i) => ({
    session_id: `sess_${i + 1}`,
    title: `Chat ${i + 1}`,
    created_at_ms: 100 - i,
    updated_at_ms: 100 - i,
  }));
}

function chatRows(container: HTMLElement, botId: string): HTMLElement[] {
  return Array.from(
    container.querySelectorAll<HTMLElement>(`[data-bot-group="${botId}"] [data-chat-session-id]`),
  );
}
