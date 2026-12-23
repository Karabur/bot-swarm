import { act, fireEvent, waitFor } from "@testing-library/react";
import { describe, expect, it, vi } from "vitest";
import { BotRoster } from "../src/components/BotRoster.js";
import type { ChatListItem } from "../src/ipc.js";
import { callsOf, createTestSdk, need, renderWithSdk } from "./harness.js";
import { twoProjectSnapshot } from "./projects-fixture.js";

function sdkWithTwoProjects() {
  const sdk = createTestSdk();
  act(() => sdk.store.loadSnapshot(twoProjectSnapshot()));
  return sdk;
}

describe("<BotRoster>", () => {
  it("lists every Bot, or only the focused Project's Bots, and marks the selected one", () => {
    const sdk = sdkWithTwoProjects();
    const view = renderWithSdk(<BotRoster selectedBotId="bot_main" />, sdk);
    const botIds = () =>
      Array.from(view.container.querySelectorAll("[data-bot-id]")).map((el) =>
        el.getAttribute("data-bot-id"),
      );
    expect(botIds()).toEqual(["bot_main", "bot_reviewer", "bot_writer"]);
    expect(need(view.container, '[data-bot-id="bot_main"]').getAttribute("data-selected")).toBe("true");
    expect(need(view.container, '[data-bot-id="bot_writer"]').getAttribute("data-selected")).toBe("false");
    // The group chat is a Project's, not the roster's.
    expect(view.container.querySelector('[data-action="select-group-chat"]')).toBeNull();

    view.rerender(<BotRoster focusProjectId="proj_beta" />);
    expect(botIds()).toEqual(["bot_writer"]);
  });

  it("lists the coordinator on its own, or the other Bots without it", () => {
    const sdk = createTestSdk();
    const snapshot = twoProjectSnapshot();
    snapshot.bots.push({
      ...snapshot.bots[0],
      id: "bot_crewmate",
      name: "Crewmate",
      project_ids: [],
      coordinator: true,
    });
    act(() => sdk.store.loadSnapshot(snapshot));
    const botIds = (root: HTMLElement) =>
      Array.from(root.querySelectorAll("[data-bot-id]")).map((el) => el.getAttribute("data-bot-id"));

    const top = renderWithSdk(<BotRoster coordinator="only" />, sdk);
    expect(botIds(top.container)).toEqual(["bot_crewmate"]);
    expect(top.queryByText("Bots")).toBeNull();
    top.unmount();

    const rest = renderWithSdk(<BotRoster coordinator="omit" />, sdk);
    expect(botIds(rest.container)).toEqual(["bot_main", "bot_reviewer", "bot_writer"]);
    rest.unmount();

    // No coordinator: nothing to show.
    act(() => sdk.store.loadSnapshot(twoProjectSnapshot()));
    expect(renderWithSdk(<BotRoster coordinator="only" />, sdk).container.innerHTML).toBe("");
  });

  it("reports edit clicks without opening a chat", () => {
    const sdk = createTestSdk();
    const onSelectChat = vi.fn();
    const onEditBot = vi.fn();
    const view = renderWithSdk(<BotRoster onSelectChat={onSelectChat} onEditBot={onEditBot} />, sdk);
    fireEvent.click(view.getByRole("button", { name: "Edit Main" }));
    expect(onEditBot).toHaveBeenCalledWith("bot_main");
    expect(onSelectChat).not.toHaveBeenCalled();
  });

  it("groups each Bot's active chats by Project or No Project with icons, and marks the open chat", async () => {
    const sdk = sdkWithTwoProjects();
    sdk.transport.onInvoke("chat_list", (args) =>
      args?.bot_id === "bot_writer"
        ? [
            chat(1, "proj_beta"),
            chat(2, "proj_acme"),
            { ...chat(3, null), title: "Loose chat" },
          ]
        : [],
    );
    const onSelectChat = vi.fn();
    const view = renderWithSdk(
      <BotRoster selectedBotId="bot_writer" selectedSessionId="sess_2" onSelectChat={onSelectChat} />,
      sdk,
    );
    await waitFor(() => expect(chatRows(view.container, "bot_writer")).toHaveLength(3));
    expect(callsOf(sdk, "chat_list")).toContainEqual({ bot_id: "bot_writer", all_projects: true });
    expect(titles(view.container, "bot_writer")).toEqual(["Chat 1", "Chat 2", "Loose chat"]);

    // Active chats are grouped under their Project (or "No Project" when unlinked), newest first.
    const groups = Array.from(
      view.container.querySelectorAll('[data-bot-group="bot_writer"] [data-bot-project-id]'),
    );
    expect(groups.map((el) => el.getAttribute("data-bot-project-id"))).toEqual([
      "proj_beta",
      "proj_acme",
      "",
    ]);
    expect(groups.map((el) => el.querySelector(".bs-sub-title")?.textContent)).toEqual([
      "Beta Launch",
      "Acme Billing",
      "No Project",
    ]);

    // Each Project subgroup header shows its Project icon, or the folder icon for "No Project".
    const groupIcon = (projectId: string) =>
      need(view.container, `[data-bot-group="bot_writer"] [data-bot-project-id="${projectId}"] .bs-proj-glyph`);
    await waitFor(() => expect(groupIcon("proj_beta").getAttribute("data-project-icon")).toBe("rocket"));
    expect(groupIcon("proj_beta").querySelector("svg")).not.toBeNull();
    expect(groupIcon("proj_acme").textContent).toBe("A");
    expect(groupIcon("").getAttribute("data-project-icon")).toBe("none");

    // Each session sits inside its own Project / No Project subgroup.
    expect(
      need(view.container, '[data-bot-project-group="proj_beta"] [data-chat-session-id="sess_1"]'),
    ).toBeTruthy();
    expect(
      need(view.container, '[data-bot-project-group="proj_acme"] [data-chat-session-id="sess_2"]'),
    ).toBeTruthy();
    expect(
      need(view.container, '[data-bot-project-group=""] [data-chat-session-id="sess_3"]'),
    ).toBeTruthy();

    const selected = (sel: string) => need(view.container, sel).getAttribute("data-selected");
    expect(selected('[data-chat-session-id="sess_2"]')).toBe("true");
    expect(selected('[data-chat-session-id="sess_1"]')).toBe("false");
    expect(selected('[data-bot-id="bot_writer"]')).toBe("false");

    // A chat row opens that chat; a Project subgroup row opens its newest chat; the Bot row opens the newest overall.
    fireEvent.click(need(view.container, '[data-chat-session-id="sess_2"]'));
    expect(onSelectChat).toHaveBeenLastCalledWith("bot_writer", "sess_2", "proj_acme");
    fireEvent.click(need(view.container, '[data-chat-session-id="sess_3"]'));
    expect(onSelectChat).toHaveBeenLastCalledWith("bot_writer", "sess_3", null);
    fireEvent.click(need(view.container, '[data-bot-project-id="proj_acme"]'));
    expect(onSelectChat).toHaveBeenLastCalledWith("bot_writer", "sess_2", "proj_acme");
    fireEvent.click(need(view.container, '[data-bot-project-id=""]'));
    expect(onSelectChat).toHaveBeenLastCalledWith("bot_writer", "sess_3", null);
    fireEvent.click(need(view.container, '[data-bot-id="bot_writer"]'));
    expect(onSelectChat).toHaveBeenLastCalledWith("bot_writer", "sess_1", "proj_beta");
  });

  it("starts a new chat directly from a Bot's Project or No Project subgroup button", async () => {
    const sdk = sdkWithTwoProjects();
    let list: ChatListItem[] = [chat(1, "proj_beta"), { ...chat(2, null), title: "Loose chat" }];
    sdk.transport.onInvoke("chat_list", (args) => (args?.bot_id === "bot_writer" ? list : []));
    let seq = 10;
    sdk.transport.onInvoke("chat_command_run", (args) => {
      const id = `sess_${++seq}`;
      const pid = (args?.project_id as string | null) ?? null;
      list = [{ ...chat(seq, pid), session_id: id, title: "New chat" }, ...list];
      return { kind: "new_session", session_id: id, reused: false };
    });
    const onSelectChat = vi.fn();
    const view = renderWithSdk(<BotRoster onSelectChat={onSelectChat} />, sdk);
    await waitFor(() => expect(chatRows(view.container, "bot_writer")).toHaveLength(2));

    // Direct new chat in Beta Launch (no picker dialog needed).
    fireEvent.click(view.getByRole("button", { name: "New chat with Writer in Beta Launch" }));
    await waitFor(() => expect(onSelectChat).toHaveBeenCalledWith("bot_writer", "sess_11", "proj_beta"));
    expect(view.queryByRole("dialog")).toBeNull();
    expect(callsOf(sdk, "chat_command_run").at(-1)).toEqual({
      name: "new",
      args: "",
      bot_id: "bot_writer",
      project_id: "proj_beta",
      session_id: null,
    });

    // Direct new chat in No Project (project_id: null).
    fireEvent.click(view.getByRole("button", { name: "New chat with Writer without a Project" }));
    await waitFor(() => expect(onSelectChat).toHaveBeenCalledWith("bot_writer", "sess_12", null));
    expect(callsOf(sdk, "chat_command_run").at(-1)).toEqual({
      name: "new",
      args: "",
      bot_id: "bot_writer",
      project_id: null,
      session_id: null,
    });
  });

  it("asks only for the focused Project's chats in focus mode", async () => {
    const sdk = sdkWithTwoProjects();
    sdk.transport.onInvoke("chat_list", () => [chat(1, "proj_beta")]);
    renderWithSdk(<BotRoster focusProjectId="proj_beta" />, sdk);
    await waitFor(() =>
      expect(callsOf(sdk, "chat_list")).toContainEqual({ bot_id: "bot_writer", project_id: "proj_beta" }),
    );
    expect(callsOf(sdk, "chat_list").map((args) => args?.bot_id)).toEqual(["bot_writer"]);
  });

  it("shows the five newest chats and the open one, and Show more lists all", async () => {
    const sdk = createTestSdk();
    sdk.transport.onInvoke("chat_list", (args) =>
      args?.bot_id === "bot_main" ? Array.from({ length: 8 }, (_, i) => chat(i + 1, "proj_acme")) : [],
    );
    const view = renderWithSdk(<BotRoster selectedBotId="bot_main" selectedSessionId="sess_7" />, sdk);
    const ids = () =>
      chatRows(view.container, "bot_main").map((r) => r.getAttribute("data-chat-session-id"));
    await waitFor(() => expect(ids()).toEqual(["sess_1", "sess_2", "sess_3", "sess_4", "sess_5", "sess_7"]));

    const more = need<HTMLButtonElement>(view.container, '[data-action="toggle-more-chats"]');
    expect(more.textContent).toBe("Show more");
    fireEvent.click(more);
    expect(ids()).toHaveLength(8);
    expect(more.textContent).toBe("Show less");
    expect(more.getAttribute("aria-expanded")).toBe("true");
  });

  it("starts a new chat from the Bot's picker of Projects and opens it", async () => {
    const sdk = sdkWithTwoProjects();
    let list = [chat(1, "proj_beta")];
    sdk.transport.onInvoke("chat_list", (args) => (args?.bot_id === "bot_writer" ? list : []));
    sdk.transport.onInvoke("chat_command_run", () => {
      list = [{ ...chat(9, "proj_beta"), title: "New chat" }, ...list];
      return { kind: "new_session", session_id: "sess_9", reused: false };
    });
    const onSelectChat = vi.fn();
    const view = renderWithSdk(<BotRoster onSelectChat={onSelectChat} />, sdk);
    await waitFor(() => expect(chatRows(view.container, "bot_writer")).toHaveLength(1));

    const button = view.getByRole("button", { name: "New chat with Writer" });
    fireEvent.click(button);
    expect(button.getAttribute("aria-expanded")).toBe("true");
    const picker = view.getByRole("dialog", { name: "New chat with Writer" });
    // "No Project" (empty id), the Bot's own Project, then the others.
    expect(
      Array.from(picker.querySelectorAll("[data-picker-project]")).map((el) =>
        el.getAttribute("data-picker-project"),
      ),
    ).toEqual(["", "proj_beta", "proj_acme"]);
    expect(Array.from(picker.querySelectorAll(".bs-picker-heading")).map((h) => h.textContent)).toEqual([
      "Writer's Projects",
      "Other Projects",
    ]);

    fireEvent.click(need(picker, '[data-picker-project="proj_beta"]'));
    await waitFor(() => expect(onSelectChat).toHaveBeenCalledWith("bot_writer", "sess_9", "proj_beta"));
    expect(callsOf(sdk, "chat_command_run")).toEqual([
      { name: "new", args: "", bot_id: "bot_writer", project_id: "proj_beta", session_id: null },
    ]);
    expect(view.queryByRole("dialog")).toBeNull();
    await waitFor(() => expect(titles(view.container, "bot_writer")).toEqual(["New chat", "Chat 1"]));
  });

  it("starts a chat without a Project from the Bot's picker", async () => {
    const sdk = sdkWithTwoProjects();
    sdk.transport.onInvoke("chat_list", () => []);
    sdk.transport.onInvoke("chat_command_run", () => ({
      kind: "new_session",
      session_id: "sess_free",
      reused: false,
    }));
    const onSelectChat = vi.fn();
    const view = renderWithSdk(<BotRoster onSelectChat={onSelectChat} />, sdk);
    // A Project-scoped Bot can work without a Project too.
    fireEvent.click(view.getByRole("button", { name: "New chat with Main" }));
    const picker = view.getByRole("dialog", { name: "New chat with Main" });
    const noProject = need(picker, '[data-picker-project=""]');
    expect(noProject.textContent).toContain("No Project");
    expect(noProject.getAttribute("data-member")).toBe("true");

    fireEvent.click(noProject);
    await waitFor(() => expect(onSelectChat).toHaveBeenCalledWith("bot_main", "sess_free", null));
    expect(callsOf(sdk, "chat_command_run")).toEqual([
      { name: "new", args: "", bot_id: "bot_main", project_id: null, session_id: null },
    ]);
    expect(callsOf(sdk, "project_attach_bot")).toEqual([]);
  });

  it("opens the picker when a Bot with no chat is clicked", async () => {
    const sdk = createTestSdk();
    sdk.transport.onInvoke("chat_list", () => []);
    const onSelectChat = vi.fn();
    const view = renderWithSdk(<BotRoster onSelectChat={onSelectChat} />, sdk);
    await waitFor(() => expect(callsOf(sdk, "chat_list").length).toBeGreaterThan(0));
    fireEvent.click(need(view.container, '[data-bot-id="bot_reviewer"]'));
    expect(view.getByRole("dialog", { name: "New chat with Reviewer" })).toBeTruthy();
    expect(onSelectChat).not.toHaveBeenCalled();
  });

  it("finishes a chat from its row; finished chats sit in a collapsed Completed group, last", async () => {
    const sdk = createTestSdk();
    let list: ChatListItem[] = [chat(1, "proj_acme"), chat(2, "proj_acme"), { ...chat(3, null), finished_at_ms: 90 }];
    sdk.transport.onInvoke("chat_list", (args) => (args?.bot_id === "bot_main" ? list : []));
    sdk.transport.onInvoke("chat_finish", (args) => {
      list = list.map((c) => (c.session_id === args?.session_id ? { ...c, finished_at_ms: 99 } : c));
      return null;
    });
    const onSelectChat = vi.fn();
    const view = renderWithSdk(<BotRoster onSelectChat={onSelectChat} />, sdk);
    const ids = () =>
      chatRows(view.container, "bot_main").map((r) => r.getAttribute("data-chat-session-id"));
    await waitFor(() => expect(ids()).toEqual(["sess_1", "sess_2"]));

    // The Completed group is the Bot's last item, collapsed, with its count.
    const group = need(view.container, '[data-bot-group="bot_main"] .bs-chat-list');
    const toggle = need<HTMLButtonElement>(view.container, '[data-action="toggle-completed-chats"]');
    expect(group.lastElementChild).toBe(toggle);
    expect(toggle.getAttribute("aria-expanded")).toBe("false");
    expect(toggle.textContent).toBe("Completed1");
    fireEvent.click(toggle);
    expect(ids()).toEqual(["sess_1", "sess_2", "sess_3"]);
    // A finished chat has no Finish button.
    expect(view.container.querySelector('[data-finish-chat="sess_3"]')).toBeNull();
    fireEvent.click(toggle);
    expect(ids()).toEqual(["sess_1", "sess_2"]);

    fireEvent.click(need(view.container, '[data-finish-chat="sess_1"]'));
    expect(callsOf(sdk, "chat_finish")).toEqual([{ session_id: "sess_1" }]);
    await waitFor(() => expect(ids()).toEqual(["sess_2"]));
    expect(need(view.container, '[data-action="toggle-completed-chats"]').textContent).toBe("Completed2");
    expect(onSelectChat).not.toHaveBeenCalled();

    // The Bot row opens the newest active chat, not a finished one.
    fireEvent.click(need(view.container, '[data-bot-id="bot_main"]'));
    expect(onSelectChat).toHaveBeenLastCalledWith("bot_main", "sess_2", "proj_acme");
  });

  it("turns Finish off while the chat works or waits", async () => {
    const sdk = createTestSdk();
    sdk.transport.onInvoke("chat_list", (args) => (args?.bot_id === "bot_main" ? [chat(1, "proj_acme")] : []));
    const view = renderWithSdk(<BotRoster />, sdk);
    const finish = () => need<HTMLButtonElement>(view.container, '[data-finish-chat="sess_1"]');
    await waitFor(() => expect(finish().disabled).toBe(false));
    const setState = (state: string, updated: number) =>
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
            title: "Chat",
            state,
            activity: "idle",
            created_at_ms: 1,
            updated_at_ms: updated,
          },
        } as never),
      );

    for (const [i, busy] of ["thinking", "waiting_input", "queued"].entries()) {
      setState(busy, 10 + i);
      await waitFor(() => expect(finish().disabled).toBe(true));
      expect(finish().title).toBe("Stop the work in this chat to finish it");
      fireEvent.click(finish());
    }
    expect(callsOf(sdk, "chat_finish")).toEqual([]);

    setState("completed", 20);
    await waitFor(() => expect(finish().disabled).toBe(false));
    expect(finish().title).toBe("Finish chat");
  });

  it("shows the open finished chat under the collapsed Completed group", async () => {
    const sdk = createTestSdk();
    sdk.transport.onInvoke("chat_list", (args) =>
      args?.bot_id === "bot_main"
        ? [chat(1, "proj_acme"), { ...chat(2, null), finished_at_ms: 9 }, { ...chat(3, null), finished_at_ms: 8 }]
        : [],
    );
    const view = renderWithSdk(<BotRoster selectedBotId="bot_main" selectedSessionId="sess_3" />, sdk);
    const ids = () =>
      chatRows(view.container, "bot_main").map((r) => r.getAttribute("data-chat-session-id"));
    await waitFor(() => expect(ids()).toEqual(["sess_1", "sess_3"]));
    expect(need(view.container, '[data-chat-session-id="sess_3"]').getAttribute("data-selected")).toBe("true");
    expect(need(view.container, '[data-bot-id="bot_main"]').getAttribute("data-selected")).toBe("false");
  });

  it("loads a Bot's chats again when one of its chats changes in the World", async () => {
    const sdk = createTestSdk();
    let title = "New chat";
    sdk.transport.onInvoke("chat_list", (args) =>
      args?.bot_id === "bot_main" ? [{ ...chat(1, "proj_acme"), title }] : [],
    );
    const view = renderWithSdk(<BotRoster />, sdk);
    await waitFor(() => expect(titles(view.container, "bot_main")).toEqual(["New chat"]));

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
    await waitFor(() => expect(titles(view.container, "bot_main")).toEqual(["Plan the release"]));
  });
});

/** Chat `n` of a Bot: `sess_<n>`, titled `Chat <n>`; a lower `n` is newer. */
function chat(n: number, projectId: string | null): ChatListItem {
  return {
    session_id: `sess_${n}`,
    project_id: projectId,
    title: `Chat ${n}`,
    created_at_ms: 100 - n,
    updated_at_ms: 100 - n,
  };
}

function chatRows(container: HTMLElement, botId: string): HTMLElement[] {
  return Array.from(
    container.querySelectorAll<HTMLElement>(`[data-bot-group="${botId}"] [data-chat-session-id]`),
  );
}

function titles(container: HTMLElement, botId: string): string[] {
  return chatRows(container, botId).map((r) => r.querySelector(".bs-chat-title")?.textContent ?? "");
}
