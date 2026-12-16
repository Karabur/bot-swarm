// The top of the sidebar: the "new chat" button (Project, then Bot) and the search box.
import { act, fireEvent, waitFor } from "@testing-library/react";
import { describe, expect, it, vi } from "vitest";
import { NewChatBar } from "../src/components/projects/NewChatBar.js";
import { callsOf, createTestSdk, need, renderWithSdk, type TestSdk } from "./harness.js";
import { twoProjectSnapshot } from "./projects-fixture.js";

function sdkWithTwoProjects(): TestSdk {
  const sdk = createTestSdk();
  act(() => sdk.store.loadSnapshot(twoProjectSnapshot()));
  sdk.transport.onInvoke("chat_command_run", () => ({
    kind: "new_session",
    session_id: "sess_new",
    reused: false,
  }));
  return sdk;
}

const pickedIds = (picker: HTMLElement, attr: string): Array<string | null> =>
  Array.from(picker.querySelectorAll(`[${attr}]`)).map((el) => el.getAttribute(attr));

describe("<NewChatBar>", () => {
  it("asks for a Project, then a Bot, then starts the chat", async () => {
    const sdk = sdkWithTwoProjects();
    const onOpenChat = vi.fn();
    const view = renderWithSdk(<NewChatBar onOpenChat={onOpenChat} />, sdk);
    const button = view.getByRole("button", { name: "New chat" });

    fireEvent.click(button);
    expect(button.getAttribute("aria-expanded")).toBe("true");
    const projects = view.getByRole("dialog", { name: "New chat: choose a Project" });
    // "No Project" (empty id) first, then the Projects.
    expect(pickedIds(projects, "data-picker-project")).toEqual(["", "proj_acme", "proj_beta"]);
    expect(document.activeElement).toBe(need(projects, '[data-field="chat-picker-search"]'));

    fireEvent.click(need(projects, '[data-picker-project="proj_beta"]'));
    const bots = view.getByRole("dialog", { name: "New chat with Beta Launch" });
    expect(view.queryByRole("dialog", { name: "New chat: choose a Project" })).toBeNull();
    expect(pickedIds(bots, "data-picker-bot")).toEqual(["bot_writer"]);

    fireEvent.click(need(bots, '[data-picker-bot="bot_writer"]'));
    await waitFor(() => expect(onOpenChat).toHaveBeenCalledWith("bot_writer", "proj_beta", "sess_new"));
    expect(callsOf(sdk, "chat_command_run")).toEqual([
      { name: "new", args: "", bot_id: "bot_writer", project_id: "proj_beta", session_id: null },
    ]);
    expect(view.queryByRole("dialog")).toBeNull();
  });

  it("starts a chat without a Project with any Bot, and goes back to the Projects", async () => {
    const sdk = sdkWithTwoProjects();
    const onOpenChat = vi.fn();
    const view = renderWithSdk(<NewChatBar onOpenChat={onOpenChat} />, sdk);
    fireEvent.click(view.getByRole("button", { name: "New chat" }));

    fireEvent.click(need(view.getByRole("dialog"), '[data-picker-project="proj_acme"]'));
    fireEvent.click(need(view.getByRole("dialog"), '[data-action="picker-back"]'));
    const projects = view.getByRole("dialog", { name: "New chat: choose a Project" });

    // Keyboard: Enter picks the highlighted row, "No Project".
    fireEvent.keyDown(need(projects, '[data-field="chat-picker-search"]'), { key: "Enter" });
    const bots = view.getByRole("dialog", { name: "New chat without a Project" });
    // Every Bot can work without a Project, a Project-scoped one too; none needs to join.
    const rows = Array.from(bots.querySelectorAll("[data-picker-bot]"));
    expect(rows.map((el) => el.getAttribute("data-member"))).toEqual(["true", "true", "true"]);

    fireEvent.click(need(bots, '[data-picker-bot="bot_main"]'));
    await waitFor(() => expect(onOpenChat).toHaveBeenCalledWith("bot_main", null, "sess_new"));
    expect(callsOf(sdk, "chat_command_run")).toEqual([
      { name: "new", args: "", bot_id: "bot_main", project_id: null, session_id: null },
    ]);
    expect(callsOf(sdk, "project_attach_bot")).toEqual([]);
  });

  it("filters the Projects by the search and closes on Escape", () => {
    const sdk = sdkWithTwoProjects();
    const view = renderWithSdk(<NewChatBar />, sdk);
    const button = view.getByRole("button", { name: "New chat" });
    fireEvent.click(button);
    const projects = view.getByRole("dialog");
    const search = need(projects, '[data-field="chat-picker-search"]');
    fireEvent.change(search, { target: { value: "beta" } });
    expect(pickedIds(projects, "data-picker-project")).toEqual(["proj_beta"]);

    fireEvent.keyDown(search, { key: "Escape" });
    expect(view.queryByRole("dialog")).toBeNull();
    expect(button.getAttribute("aria-expanded")).toBe("false");
  });

  it("has a search box that does not change the sidebar yet", () => {
    const sdk = sdkWithTwoProjects();
    const view = renderWithSdk(<NewChatBar />, sdk);
    const search = view.getByRole("searchbox", { name: "Search" });
    fireEvent.change(search, { target: { value: "acme" } });
    expect(sdk.transport.calls).toEqual([]);
  });
});
