// A Bot's `@mention` in a chat message: a button with a popover that opens the Bot's chat.
import { act, fireEvent, waitFor } from "@testing-library/react";
import { describe, expect, it, vi } from "vitest";
import type { ChatMessage } from "../src/types.js";
import { mountChat } from "./chat-fixture.js";
import { callsOf, createTestSdk, hostResult, need, type TestSdk } from "./harness.js";
import { twoProjectSnapshot } from "./projects-fixture.js";

function storedMessage(body: string): ChatMessage {
  return {
    msg_id: "gmsg_1",
    sender_kind: "bot",
    sender_id: "bot_main",
    sender_name: "Main",
    body,
    created_at_ms: 1,
    mentions: [],
    task_callback: null,
  };
}

function sdkWithHistory(body: string): TestSdk {
  const sdk = createTestSdk();
  act(() => sdk.store.loadSnapshot(twoProjectSnapshot()));
  sdk.transport.onInvoke("group_chat_history", () => [storedMessage(body)]);
  return sdk;
}

const mention = (id: string) => `[data-mentioned-bot="${id}"]`;
const card = () => document.querySelector<HTMLElement>(".bs-mention-card");

describe("Bot mentions in messages", () => {
  it("opens the chat of a mentioned Bot of the Project from its popover", async () => {
    const sdk = sdkWithHistory("Ask @reviewer, not @nobody or ops@reviewer.com. `@main` is code.");
    const onOpenBotChat = vi.fn();
    const chat = mountChat(sdk, { mode: "group", projectId: "proj_acme", onOpenBotChat });
    await waitFor(() => expect(chat.messageIds()).toEqual(["gmsg_1"]));

    const body = need(chat.container, ".bs-msg-body");
    expect(body.querySelectorAll(".bs-mention")).toHaveLength(1);
    expect(body.textContent).toBe("Ask @reviewer, not @nobody or ops@reviewer.com. @main is code.");

    const button = need<HTMLButtonElement>(body, mention("bot_reviewer"));
    fireEvent.click(button);
    expect(button.getAttribute("aria-expanded")).toBe("true");
    const popover = card()!;
    expect(popover.textContent).toContain("Security Auditor");
    const action = need<HTMLButtonElement>(popover, '[data-action="chat-with-bot"]');
    expect(action.textContent).toBe("Chat with Reviewer");
    expect(document.activeElement).toBe(action);

    fireEvent.click(action);
    await waitFor(() => expect(onOpenBotChat).toHaveBeenCalledWith("bot_reviewer", "proj_acme"));
    expect(card()).toBeNull();
    expect(callsOf(sdk, "project_attach_bot")).toEqual([]);
  });

  it("adds a Bot from outside the Project to it before the chat opens", async () => {
    const sdk = sdkWithHistory("@writer can document this");
    sdk.transport.onInvoke("project_attach_bot", () => hostResult("project_attach_bot"));
    const onOpenBotChat = vi.fn();
    const chat = mountChat(sdk, { mode: "group", projectId: "proj_acme", onOpenBotChat });
    await waitFor(() => expect(chat.container.querySelector(mention("bot_writer"))).not.toBeNull());

    fireEvent.click(need(chat.container, mention("bot_writer")));
    expect(card()!.textContent).toContain("Writer is not in Acme Billing.");
    fireEvent.click(need(card()!, '[data-action="chat-with-bot"]'));
    await waitFor(() => expect(onOpenBotChat).toHaveBeenCalledWith("bot_writer", "proj_acme"));
    expect(callsOf(sdk, "project_attach_bot")).toEqual([
      { project_id: "proj_acme", bot_id: "bot_writer" },
    ]);
  });

  it("offers no chat with a Bot that belongs to another Project", async () => {
    const sdk = sdkWithHistory("@reviewer is in Acme");
    const onOpenBotChat = vi.fn();
    const chat = mountChat(sdk, { mode: "group", projectId: "proj_beta", onOpenBotChat });
    await waitFor(() => expect(chat.container.querySelector(mention("bot_reviewer"))).not.toBeNull());

    fireEvent.click(need(chat.container, mention("bot_reviewer")));
    expect(card()!.textContent).toContain("cannot join Beta Launch");
    expect(card()!.querySelector('[data-action="chat-with-bot"]')).toBeNull();
    fireEvent.keyDown(document, { key: "Escape" });
    expect(card()).toBeNull();
  });

  it("shows mentions as plain text when the chat cannot open chats", async () => {
    const sdk = sdkWithHistory("Ask @reviewer");
    const chat = mountChat(sdk, { mode: "group", projectId: "proj_acme" });
    await waitFor(() => expect(chat.messageIds()).toEqual(["gmsg_1"]));
    expect(chat.container.querySelector(".bs-mention")).toBeNull();
    expect(need(chat.container, ".bs-msg-body").textContent).toBe("Ask @reviewer");
  });
});
