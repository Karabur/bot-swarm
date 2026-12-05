// The chat pane's conversations: one session and transcript per Bot and Project, the stored
// history, the reply that streams in from World deltas, and failed sends.
import { act, fireEvent, waitFor } from "@testing-library/react";
import { describe, expect, it } from "vitest";
import type { ChatMessage } from "../src/types.js";
import { mountChat } from "./chat-fixture.js";
import { createTestSdk } from "./harness.js";

const DM = { mode: "dm", botId: "bot_main", projectId: "proj_acme" } as const;
const QUEUED = { output_text: "", summary: "", final_state: "queued" };

function stored(over: Partial<ChatMessage>): ChatMessage {
  return {
    msg_id: "ev_1",
    sender_kind: "user",
    sender_id: "user",
    sender_name: "You",
    body: "Earlier hello",
    created_at_ms: 1,
    mentions: [],
    task_callback: null,
    ...over,
  };
}

describe("<ChatPane> conversations", () => {
  it("streams the bot reply from World deltas after an enqueue-only send", async () => {
    const sdk = createTestSdk();
    sdk.transport.onInvoke("chat_send_message", () => ({ session_id: "sess_stream_1", ...QUEUED }));
    const chat = mountChat(sdk, DM);
    const { container } = chat;
    const working = (): Element | null => container.querySelector('[data-testid="bot-working"]');
    const toggle = (): Element | null => container.querySelector('[data-testid="delivery-toggle"]');
    const note = (delivery: string): Element | null =>
      container.querySelector(`[data-sender-kind] [data-delivery="${delivery}"]`);

    chat.send("Summarize status");
    // The Bot works from the moment the message goes out.
    expect(working()?.textContent).toBe("Main · Thinking…");
    await waitFor(() => expect(chat.callsOf("chat_send_message").length).toBe(1));

    act(() =>
      sdk.store.applyDelta({
        type: "session_output_delta",
        session_id: "sess_stream_1",
        turn_id: "turn_1",
        channel: "assistant",
        text: "Partial **answer**",
      }),
    );
    const reply = (): Element | null => container.querySelector('[data-msg-id="turn_turn_1"]');
    expect(reply()?.textContent).toContain("Partial");
    expect(reply()?.querySelector("strong")?.textContent).toBe("answer");
    // The Bot is working: the "working" row shows, and a DM has no author line per reply.
    expect(working()).toBeTruthy();
    expect(reply()?.querySelector(".bs-msg-author")).toBeNull();
    // The message that started the reply was not sent while the Bot was working.
    expect(note("queue")).toBeNull();

    // While the turn runs, the composer offers Queue / Steer; Steer calls session_steer.
    expect(toggle()?.getAttribute("aria-label")).toBe("While the Bot is working");
    expect(chat.input().placeholder).toContain("Queue a message");
    const steer = container.querySelector<HTMLButtonElement>('button[data-delivery="steer"]')!;
    fireEvent.click(steer);
    expect(steer.getAttribute("aria-pressed")).toBe("true");
    expect(document.activeElement).toBe(chat.input());
    expect(chat.input().placeholder).toContain("Steer Main");
    expect(container.querySelector('[data-action="send-chat"]')?.getAttribute("aria-label")).toBe(
      "Steer the current reply",
    );
    chat.send("Focus on the tests");
    await waitFor(() => {
      expect(chat.callsOf("session_steer")).toEqual([
        { session_id: "sess_stream_1", instruction: "Focus on the tests" },
      ]);
    });
    expect(note("steer")?.textContent).toBe("Steered the current reply");
    expect(chat.callsOf("chat_send_message").length).toBe(1);

    // Queue sends a normal message; it says so while the reply before it is still running.
    fireEvent.click(container.querySelector('button[data-delivery="queue"]')!);
    chat.send("And then the docs");
    await waitFor(() => expect(chat.callsOf("chat_send_message").length).toBe(2));
    expect(chat.callsOf("chat_send_message")[1]).toMatchObject({
      session_id: "sess_stream_1",
      body: "And then the docs",
    });
    expect(note("queue")?.textContent).toBe("Queued · sent after the current reply");

    act(() =>
      sdk.store.applyDelta({
        type: "session_turn_finished",
        session_id: "sess_stream_1",
        turn_id: "turn_1",
        final_state: "completed",
        output_text: "Final answer",
      }),
    );
    expect(reply()?.textContent).toContain("Final answer");
    expect(working()).toBeNull();
    expect(toggle()).toBeNull();
    expect(note("queue")).toBeNull();
    expect(note("steer")).toBeTruthy();
    // Three user messages (one steered, one queued) and one bot turn, in the order they came.
    expect(chat.messageIds().length).toBe(4);
    expect(chat.messageIds()[1]).toBe("turn_turn_1");
  });

  it("keeps a separate session and transcript per bot and project (review-3 U4)", async () => {
    const sdk = createTestSdk();
    let n = 0;
    sdk.transport.onInvoke("chat_send_message", (args) => ({
      session_id: `sess_${String(args?.bot_id)}_${++n}`,
      ...QUEUED,
    }));
    const chat = mountChat(sdk, DM);
    const send = async (text: string): Promise<Record<string, unknown> | undefined> => {
      const before = chat.callsOf("chat_send_message").length;
      chat.send(text);
      await waitFor(() => expect(chat.callsOf("chat_send_message").length).toBe(before + 1));
      // The answer of the host is in the conversation before the next step.
      await waitFor(() =>
        expect(chat.container.querySelector('[data-testid="bot-working"]')).toBeNull(),
      );
      return chat.callsOf("chat_send_message").at(-1);
    };

    expect(await send("Secret for main")).toMatchObject({ bot_id: "bot_main", session_id: null });
    expect(chat.container.textContent).toContain("Secret for main");

    // Switching Bot shows an empty transcript and starts a new session.
    chat.setProps({ ...DM, botId: "bot_reviewer" });
    expect(chat.messageIds()).toEqual([]);
    expect(chat.container.textContent).not.toContain("Secret for main");
    expect(await send("Hi reviewer")).toMatchObject({ bot_id: "bot_reviewer", session_id: null });
    expect(await send("Again")).toMatchObject({ session_id: "sess_bot_reviewer_2" });

    // Switching Project does the same for the same Bot.
    chat.setProps({ ...DM, botId: "bot_reviewer", projectId: "proj_other" });
    expect(chat.messageIds()).toEqual([]);
    expect(await send("Other project")).toMatchObject({
      bot_id: "bot_reviewer",
      project_id: "proj_other",
      session_id: null,
    });

    // Coming back restores the first conversation and continues its session.
    chat.setProps(DM);
    expect(chat.messageIds().length).toBe(1);
    expect(chat.container.textContent).toContain("Secret for main");
    expect(chat.container.textContent).not.toContain("Hi reviewer");
    expect(await send("More for main")).toMatchObject({
      bot_id: "bot_main",
      session_id: "sess_bot_main_1",
    });
  });

  it("marks a failed send as not sent with Retry and gives the draft back (review-3 U23)", async () => {
    const sdk = createTestSdk();
    let fail = true;
    sdk.transport.onInvoke("chat_send_message", () => {
      if (fail) throw new Error("host unreachable");
      return { session_id: "sess_ok", ...QUEUED };
    });
    const chat = mountChat(sdk, DM);
    const { container } = chat;
    const failed = (): Element | null =>
      container.querySelector('[data-sender-kind][data-failed="true"]');

    chat.send("Important text");
    expect(chat.input().value).toBe("");
    await waitFor(() => expect(failed()).toBeTruthy());
    expect(failed()?.textContent).toContain("Important text");
    expect(failed()?.textContent).toContain("Not sent");
    // A message that was not sent has no right-click menu.
    expect(failed()?.hasAttribute("aria-haspopup")).toBe(false);
    expect(container.querySelector(".bs-error")?.textContent).toBe("host unreachable");
    expect(chat.input().value).toBe("Important text");

    fail = false;
    fireEvent.click(container.querySelector('[data-action="retry-send"]')!);
    // Retry sent the restored draft, so the composer is empty again.
    expect(chat.input().value).toBe("");
    await waitFor(() => expect(chat.callsOf("chat_send_message").length).toBe(2));
    await waitFor(() => expect(container.querySelector('[data-testid="bot-working"]')).toBeNull());
    expect(failed()).toBeNull();
    expect(chat.messageIds().length).toBe(1);
    expect(container.querySelector("[data-sender-kind]")?.textContent).toContain("Important text");
    expect(container.querySelector(".bs-error")).toBeNull();

    // The session of the retried message goes on.
    chat.send("Next");
    await waitFor(() => expect(chat.callsOf("chat_send_message").length).toBe(3));
    expect(chat.callsOf("chat_send_message")[2]).toMatchObject({ session_id: "sess_ok" });
  });

  it("keeps the text the user typed after a send that fails", async () => {
    const sdk = createTestSdk();
    let refuse: (err: Error) => void = () => {};
    sdk.transport.onInvoke(
      "chat_send_message",
      () => new Promise((_resolve, reject) => (refuse = reject)),
    );
    const chat = mountChat(sdk, DM);
    chat.send("First");
    await waitFor(() => expect(chat.callsOf("chat_send_message").length).toBe(1));
    // Send is off while the message is on its way.
    chat.type("Second thought");
    expect(chat.container.querySelector('[data-action="send-chat"]')).toHaveProperty(
      "disabled",
      true,
    );
    await act(async () => refuse(new Error("host unreachable")));
    await waitFor(() => expect(chat.container.querySelector('[data-failed="true"]')).toBeTruthy());
    expect(chat.input().value).toBe("Second thought");
  });

  it("loads a bot's stored chat and continues its session (review-3 U5)", async () => {
    const sdk = createTestSdk();
    sdk.transport.onInvoke("chat_history", (args) =>
      args?.bot_id === "bot_main"
        ? {
            session_id: "sess_old",
            messages: [
              stored({ msg_id: "ev_1", body: "Yesterday's question" }),
              stored({
                msg_id: "ev_2",
                sender_kind: "bot",
                sender_id: "bot_main",
                sender_name: "Main",
                body: "## Answer\n1. first\n2. second",
                created_at_ms: 2,
              }),
            ],
          }
        : { session_id: null, messages: [] },
    );
    sdk.transport.onInvoke("chat_send_message", () => ({ session_id: "sess_old", ...QUEUED }));
    const chat = mountChat(sdk, DM);
    const { container } = chat;

    await waitFor(() => {
      expect(container.querySelector('[data-msg-id="ev_2"] h2')?.textContent).toBe("Answer");
    });
    expect(container.querySelectorAll('[data-msg-id="ev_2"] ol li').length).toBe(2);
    expect(chat.callsOf("chat_history")).toEqual([
      { bot_id: "bot_main", project_id: "proj_acme", session_id: null },
    ]);

    chat.send("Follow-up");
    await waitFor(() => expect(chat.callsOf("chat_send_message").length).toBe(1));
    expect(chat.callsOf("chat_send_message")[0]).toMatchObject({ session_id: "sess_old" });

    // Another Bot loads its own (empty) history.
    chat.setProps({ ...DM, botId: "bot_reviewer" });
    await waitFor(() => expect(chat.callsOf("chat_history").length).toBe(2));
    expect(chat.messageIds()).toEqual([]);
    chat.send("Hello reviewer");
    await waitFor(() => expect(chat.callsOf("chat_send_message").length).toBe(2));
    expect(chat.callsOf("chat_send_message")[1]).toMatchObject({ session_id: null });

    // The first Bot's history is still there; it is not read a second time.
    chat.setProps(DM);
    expect(chat.messageIds().slice(0, 2)).toEqual(["ev_1", "ev_2"]);
    expect(chat.callsOf("chat_history").length).toBe(2);
  });

  it("does not show a streamed turn twice once the history holds it", async () => {
    const sdk = createTestSdk();
    sdk.transport.onInvoke("chat_history", () => ({
      session_id: "sess_old",
      messages: [
        stored({ msg_id: "ev_1", sender_kind: "bot", sender_id: "bot_main", body: "Stored reply" }),
      ],
    }));
    // The World already holds the finished turn that the history stores as `ev_1`.
    for (const delta of [
      { type: "session_output_delta", channel: "assistant", text: "Stored reply" },
      { type: "session_turn_finished", final_state: "completed", output_text: "Stored reply" },
    ] as const) {
      sdk.store.applyDelta({ ...delta, session_id: "sess_old", turn_id: "turn_old" });
    }
    const chat = mountChat(sdk, DM);
    await waitFor(() => expect(chat.messageIds()).toEqual(["ev_1"]));

    // A turn that starts after the load shows.
    act(() =>
      sdk.store.applyDelta({
        type: "session_output_delta",
        session_id: "sess_old",
        turn_id: "turn_new",
        channel: "assistant",
        text: "Fresh",
      }),
    );
    expect(chat.messageIds()).toEqual(["ev_1", "turn_turn_new"]);
  });

  it("says when the stored history cannot be read, and reads it again on the next visit", async () => {
    const sdk = createTestSdk();
    let fail = true;
    sdk.transport.onInvoke("chat_history", () => {
      if (fail) throw new Error("database locked");
      return { session_id: "sess_old", messages: [stored({})] };
    });
    const chat = mountChat(sdk, DM);
    const error = (): Element | null => chat.container.querySelector('[data-testid="history-error"]');
    await waitFor(() => {
      expect(error()?.textContent).toBe("Earlier messages could not be loaded: database locked");
    });
    expect(chat.callsOf("chat_history").length).toBe(1);

    fail = false;
    chat.setProps({ ...DM, botId: "bot_reviewer" });
    chat.setProps(DM);
    await waitFor(() => expect(chat.messageIds()).toEqual(["ev_1"]));
    expect(error()).toBeNull();
  });

  it("continues the session that the sessionId prop names, for that conversation only", async () => {
    const sdk = createTestSdk();
    sdk.transport.onInvoke("chat_send_message", (args) => ({
      session_id: String(args?.session_id ?? "sess_new"),
      ...QUEUED,
    }));
    const chat = mountChat(sdk, { ...DM, sessionId: "sess_given" });
    await waitFor(() => expect(chat.callsOf("chat_history").length).toBe(1));
    expect(chat.callsOf("chat_history")[0]).toMatchObject({ session_id: "sess_given" });
    chat.send("Go on");
    await waitFor(() => expect(chat.callsOf("chat_send_message").length).toBe(1));
    expect(chat.callsOf("chat_send_message")[0]).toMatchObject({ session_id: "sess_given" });

    // The session does not move to another Bot.
    chat.setProps({ ...DM, botId: "bot_reviewer", sessionId: "sess_given" });
    await waitFor(() => expect(chat.callsOf("chat_history").length).toBe(2));
    expect(chat.callsOf("chat_history")[1]).toMatchObject({
      bot_id: "bot_reviewer",
      session_id: null,
    });
  });

  it("shows group chat history and the woken bots' replies (review-3 U5)", async () => {
    const sdk = createTestSdk();
    const channel = [stored({ msg_id: "msg_1" })];
    sdk.transport.onInvoke("group_chat_history", () => structuredClone(channel));
    sdk.transport.onInvoke("group_chat_post", (args) => {
      channel.push(stored({ msg_id: "msg_2", body: String(args?.body), created_at_ms: 2 }));
      return {
        msg_id: "msg_2",
        woken_bots: ["bot_main"],
        woken_sessions: [],
        paused_for_turn_limit: false,
        consecutive_bot_turns: 0,
      };
    });
    const chat = mountChat(sdk, { mode: "group", projectId: "proj_acme", channelId: "workspace" });
    const { container } = chat;
    await waitFor(() => {
      expect(container.querySelector('[data-msg-id="msg_1"]')?.textContent).toContain("Earlier hello");
    });

    chat.send("@main what changed?");
    await waitFor(() => expect(chat.callsOf("group_chat_history").length).toBe(2));
    await waitFor(() => expect(chat.messageIds()).toEqual(["msg_1", "msg_2"]));

    // The woken Bot answers in the channel; the host reports it as a group_message flow.
    channel.push(
      stored({
        msg_id: "msg_3",
        sender_kind: "bot",
        sender_id: "bot_main",
        sender_name: "Main",
        body: "| file | change |\n| --- | ---: |\n| tax.rs | <b>round</b> |",
        created_at_ms: 3,
      }),
    );
    act(() =>
      sdk.store.applyDelta({
        type: "flow_emitted",
        flow: {
          id: "flow_reply",
          timestamp_ms: 3,
          from_id: "bot_main",
          to_id: "proj:proj_acme:workspace",
          kind: "group_message",
          summary: "table",
        },
      }),
    );
    await waitFor(() => {
      expect(container.querySelector('[data-msg-id="msg_3"] table td')?.textContent).toBe("tax.rs");
    });
    const cell = container.querySelectorAll('[data-msg-id="msg_3"] td')[1];
    expect(cell?.textContent).toBe("<b>round</b>");
    expect(cell?.querySelector("b")).toBeNull();
    expect(chat.messageIds()).toEqual(["msg_1", "msg_2", "msg_3"]);
    // A flow of another channel does not read this one again.
    const loads = chat.callsOf("group_chat_history").length;
    act(() =>
      sdk.store.applyDelta({
        type: "flow_emitted",
        flow: {
          id: "flow_other",
          timestamp_ms: 4,
          from_id: "bot_main",
          to_id: "proj:proj_acme:design",
          kind: "group_message",
          summary: "other",
        },
      }),
    );
    expect(chat.callsOf("group_chat_history").length).toBe(loads);
  });

  it("files a reply under the conversation it was sent from when the bot changes mid-send", async () => {
    const sdk = createTestSdk();
    let release: (v: unknown) => void = () => {};
    sdk.transport.onInvoke("chat_send_message", () => new Promise((resolve) => (release = resolve)));
    const chat = mountChat(sdk, DM);
    chat.send("Slow message");
    await waitFor(() => expect(chat.callsOf("chat_send_message").length).toBe(1));

    chat.setProps({ ...DM, botId: "bot_reviewer" });
    // The other Bot's conversation is not waiting for an answer.
    expect(chat.container.querySelector('[data-testid="bot-working"]')).toBeNull();
    await act(async () => release({ session_id: "sess_main_late", ...QUEUED }));
    expect(chat.messageIds()).toEqual([]);

    sdk.transport.onInvoke("chat_send_message", (args) => ({
      session_id: String(args?.session_id ?? "sess_reviewer"),
      ...QUEUED,
    }));
    chat.send("For the reviewer");
    await waitFor(() => expect(chat.callsOf("chat_send_message").length).toBe(2));
    expect(chat.callsOf("chat_send_message")[1]).toMatchObject({
      bot_id: "bot_reviewer",
      session_id: null,
    });

    chat.setProps(DM);
    expect(chat.container.textContent).toContain("Slow message");
    chat.send("Next for main");
    await waitFor(() => expect(chat.callsOf("chat_send_message").length).toBe(3));
    expect(chat.callsOf("chat_send_message")[2]).toMatchObject({
      bot_id: "bot_main",
      session_id: "sess_main_late",
    });
  });

  it("does not give the text of a failed send to another Bot's composer", async () => {
    const sdk = createTestSdk();
    let refuse: (err: Error) => void = () => {};
    sdk.transport.onInvoke(
      "chat_send_message",
      () => new Promise((_resolve, reject) => (refuse = reject)),
    );
    const chat = mountChat(sdk, DM);
    chat.send("Only for main");
    await waitFor(() => expect(chat.callsOf("chat_send_message").length).toBe(1));
    chat.setProps({ ...DM, botId: "bot_reviewer" });
    await act(async () => refuse(new Error("host unreachable")));

    expect(chat.input().value).toBe("");
    expect(chat.container.querySelector(".bs-error")).toBeNull();
    // The message waits in its own conversation, as not sent.
    chat.setProps(DM);
    expect(chat.container.querySelector('[data-failed="true"]')?.textContent).toContain(
      "Only for main",
    );
    expect(chat.container.querySelector('[data-action="retry-send"]')).toBeTruthy();
    // A conversation opens without the error text of its last visit.
    expect(chat.container.querySelector(".bs-error")).toBeNull();
  });
});
