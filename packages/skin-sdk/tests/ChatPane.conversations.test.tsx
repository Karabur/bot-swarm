// ChatPane conversations: per-Bot/Project isolation, stored history, streaming, steer/queue, and retries.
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
  it("streams replies from World deltas and supports Steer / Queue while working", async () => {
    const sdk = createTestSdk();
    sdk.transport.onInvoke("chat_send_message", () => ({ session_id: "sess_stream_1", ...QUEUED }));
    const chat = mountChat(sdk, DM);
    const { container } = chat;
    const working = () => container.querySelector('[data-testid="bot-working"]');
    const toggle = () => container.querySelector('[data-testid="delivery-toggle"]');
    const note = (delivery: string) =>
      container.querySelector(`[data-sender-kind] [data-delivery="${delivery}"]`);

    chat.send("Summarize status");
    expect(working()).toBeTruthy();
    // The DM working row shows an animated brain and the activity, without the Bot's name.
    expect(working()?.querySelector("svg.bs-working-icon[aria-hidden='true']")).toBeTruthy();
    // The pane's own send says so; the Bot's activity shows once it works.
    expect(working()?.textContent).toBe("Sending…");
    await waitFor(() => expect(chat.callsOf("chat_send_message").length).toBe(1));

    act(() =>
      sdk.store.applyDelta({
        type: "session_output_delta",
        session_id: "sess_stream_1",
        turn_id: "turn_1",
        channel: "assistant",
        text: "Partial answer",
      }),
    );
    const reply = () => container.querySelector('[data-msg-id="turn_turn_1"]');
    expect(reply()?.textContent).toContain("Partial answer");
    expect(toggle()).toBeTruthy();

    // Steer sends session_steer rather than chat_send_message.
    fireEvent.click(container.querySelector('button[data-delivery="steer"]')!);
    chat.send("Focus on the tests");
    await waitFor(() => {
      expect(chat.callsOf("session_steer")).toEqual([
        { session_id: "sess_stream_1", instruction: "Focus on the tests" },
      ]);
    });
    expect(note("steer")).toBeTruthy();
    expect(chat.callsOf("chat_send_message").length).toBe(1);

    // Queue sends chat_send_message and shows queued badge until reply finishes.
    fireEvent.click(container.querySelector('button[data-delivery="queue"]')!);
    chat.send("And then the docs");
    await waitFor(() => expect(chat.callsOf("chat_send_message").length).toBe(2));
    expect(note("queue")).toBeTruthy();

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
    expect(chat.messageIds().length).toBe(4);
  });

  it("keeps separate sessions and transcripts per Bot and Project, including mid-send switches", async () => {
    const sdk = createTestSdk();
    let releaseMain: (v: unknown) => void = () => {};
    let n = 0;
    sdk.transport.onInvoke("chat_send_message", (args) => {
      if (args?.body === "Slow message") {
        return new Promise((resolve) => (releaseMain = resolve));
      }
      return { session_id: `sess_${String(args?.bot_id)}_${++n}`, ...QUEUED };
    });
    const chat = mountChat(sdk, DM);

    chat.send("Slow message");
    await waitFor(() => expect(chat.callsOf("chat_send_message").length).toBe(1));

    // Switching Bot mid-send isolates transcript and files the late reply under Main.
    chat.setProps({ ...DM, botId: "bot_reviewer" });
    expect(chat.messageIds()).toEqual([]);
    await act(async () => releaseMain({ session_id: "sess_main_1", ...QUEUED }));
    expect(chat.messageIds()).toEqual([]);

    chat.send("Hi reviewer");
    await waitFor(() => expect(chat.callsOf("chat_send_message").length).toBe(2));
    expect(chat.callsOf("chat_send_message")[1]).toMatchObject({ bot_id: "bot_reviewer", session_id: null });

    // Switching Project isolates the same Bot.
    chat.setProps({ ...DM, botId: "bot_reviewer", projectId: "proj_other" });
    expect(chat.messageIds()).toEqual([]);

    // Returning to Main restores its transcript and continues its session.
    chat.setProps(DM);
    expect(chat.container.textContent).toContain("Slow message");
    chat.send("More for main");
    await waitFor(() => expect(chat.callsOf("chat_send_message").length).toBe(3));
    expect(chat.callsOf("chat_send_message")[2]).toMatchObject({
      bot_id: "bot_main",
      session_id: "sess_main_1",
    });
  });

  it("marks failed sends with Retry, restores draft only if empty and on same Bot", async () => {
    const sdk = createTestSdk();
    let refuse: (err: Error) => void = () => {};
    let mode: "fail" | "hang" | "ok" = "fail";
    sdk.transport.onInvoke("chat_send_message", () => {
      if (mode === "fail") throw new Error("host unreachable");
      if (mode === "hang") return new Promise((_r, reject) => (refuse = reject));
      return { session_id: "sess_ok", ...QUEUED };
    });
    const chat = mountChat(sdk, DM);
    const { container } = chat;
    const failed = () => container.querySelector('[data-sender-kind][data-failed="true"]');

    // Immediate failure restores draft and offers Retry.
    chat.send("Important text");
    await waitFor(() => expect(failed()).toBeTruthy());
    expect(chat.value()).toBe("Important text");

    mode = "ok";
    fireEvent.click(container.querySelector('[data-action="retry-send"]')!);
    expect(chat.value()).toBe("");
    await waitFor(() => expect(failed()).toBeNull());
    expect(chat.messageIds().length).toBe(1);

    // If the user typed new text while in-flight, failure does not overwrite it.
    mode = "hang";
    chat.send("First");
    await waitFor(() => expect(chat.callsOf("chat_send_message").length).toBe(3));
    chat.type("Second thought");
    await act(async () => refuse(new Error("boom")));
    await waitFor(() => expect(failed()).toBeTruthy());
    expect(chat.value()).toBe("Second thought");

    // If the user switched Bot while in-flight, failure does not leak into the other Bot's draft.
    chat.type("");
    chat.send("Only for main");
    await waitFor(() => expect(chat.callsOf("chat_send_message").length).toBe(4));
    chat.setProps({ ...DM, botId: "bot_reviewer" });
    await act(async () => refuse(new Error("boom")));
    expect(chat.value()).toBe("");
    expect(container.querySelector(".bs-error")).toBeNull();
  });

  it("loads stored chat history, deduplicates finished streamed turns, and retries failed loads on revisit", async () => {
    const sdk = createTestSdk();
    let fail = true;
    sdk.transport.onInvoke("chat_history", () => {
      if (fail) throw new Error("database locked");
      return {
        session_id: "sess_old",
        messages: [stored({ msg_id: "ev_1", sender_kind: "bot", sender_id: "bot_main", body: "Stored reply" })],
      };
    });
    // Pre-populate a finished turn that is already in history.
    sdk.store.applyDelta({
      type: "session_output_delta",
      session_id: "sess_old",
      turn_id: "turn_old",
      channel: "assistant",
      text: "Stored reply",
    });
    sdk.store.applyDelta({
      type: "session_turn_finished",
      session_id: "sess_old",
      turn_id: "turn_old",
      final_state: "completed",
      output_text: "Stored reply",
    });

    const chat = mountChat(sdk, DM);
    await waitFor(() => {
      expect(chat.container.querySelector('[data-testid="history-error"]')?.textContent).toContain("database locked");
    });

    // Revisit retries history load and deduplicates the already-stored turn.
    fail = false;
    chat.setProps({ ...DM, botId: "bot_reviewer" });
    chat.setProps(DM);
    await waitFor(() => expect(chat.messageIds()).toEqual(["ev_1"]));
    expect(chat.container.querySelector('[data-testid="history-error"]')).toBeNull();

    // A new streamed turn after load appears.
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

  it("keeps one transcript per chat of a Bot and sends to the chat that is open", async () => {
    const sdk = createTestSdk();
    const transcripts: Record<string, ChatMessage[]> = {
      sess_a: [
        // An older chat that `/new` of an older host started opens with a divider.
        stored({
          msg_id: "ev_div",
          sender_kind: "system",
          sender_id: "session_divider",
          sender_name: "Bot Swarm",
          body: "New session started",
        }),
        stored({ msg_id: "ev_a", body: "First chat" }),
      ],
      sess_b: [stored({ msg_id: "ev_b", body: "Second chat" })],
    };
    sdk.transport.onInvoke("chat_history", (args) => {
      const id = String(args?.session_id ?? "sess_b");
      return { session_id: id, messages: transcripts[id] ?? [] };
    });
    sdk.transport.onInvoke("chat_send_message", (args) => ({
      session_id: String(args?.session_id),
      ...QUEUED,
    }));
    const opened: string[] = [];
    const onSessionChange = (id: string) => opened.push(id);

    // Without a chat named, the pane shows the Bot's latest chat and reports it.
    const chat = mountChat(sdk, { ...DM, onSessionChange });
    await waitFor(() => expect(chat.messageIds()).toEqual(["ev_b"]));
    expect(chat.callsOf("chat_history")[0]).toMatchObject({ bot_id: "bot_main", session_id: null });
    expect(opened).toEqual(["sess_b"]);

    // Opening the older chat shows its own transcript; a message goes to it.
    chat.setProps({ ...DM, sessionId: "sess_a", onSessionChange });
    await waitFor(() => expect(chat.messageIds()).toEqual(["ev_div", "ev_a"]));
    expect(chat.container.querySelector('[data-testid="session-divider"]')?.textContent).toBe(
      "New session started",
    );
    chat.send("Hello A");
    await waitFor(() => expect(chat.callsOf("chat_send_message")).toHaveLength(1));
    expect(chat.callsOf("chat_send_message")[0]).toMatchObject({ session_id: "sess_a" });

    // Back to the newer chat: its transcript, without the message sent to the other one.
    chat.setProps({ ...DM, sessionId: "sess_b", onSessionChange });
    await waitFor(() => expect(chat.messageIds()).toEqual(["ev_b"]));
    expect(chat.container.textContent).not.toContain("Hello A");
    chat.send("Hello B");
    await waitFor(() => expect(chat.callsOf("chat_send_message")).toHaveLength(2));
    expect(chat.callsOf("chat_send_message")[1]).toMatchObject({ session_id: "sess_b" });
    // A chat the skin named is not reported back.
    expect(opened).toEqual(["sess_b"]);
  });

  it("shows a finished chat's history with Resume in place of the composer", async () => {
    const sdk = createTestSdk();
    let finishedAt: number | null = 50;
    sdk.transport.onInvoke("chat_history", () => ({
      session_id: "sess_done",
      messages: [stored({ msg_id: "ev_done", body: "All done" })],
    }));
    sdk.transport.onInvoke("chat_list", () => [
      {
        session_id: "sess_done",
        project_id: "proj_acme",
        title: "All done",
        created_at_ms: 1,
        updated_at_ms: 50,
        finished_at_ms: finishedAt,
      },
    ]);
    sdk.transport.onInvoke("chat_resume", () => {
      finishedAt = null;
      return null;
    });
    const chat = mountChat(sdk, { ...DM, sessionId: "sess_done" });
    const { container } = chat;
    const resume = () => container.querySelector<HTMLButtonElement>('[data-action="resume-chat"]');
    await waitFor(() => expect(resume()).toBeTruthy());
    expect(chat.messageIds()).toEqual(["ev_done"]);
    expect(container.querySelector('[data-field="chat-input"]')).toBeNull();
    expect(container.textContent).toContain("This topic is finished.");

    fireEvent.click(resume() as HTMLButtonElement);
    expect(chat.callsOf("chat_resume")).toEqual([{ session_id: "sess_done" }]);
    await waitFor(() => expect(container.querySelector('[data-field="chat-input"]')).toBeTruthy());
    expect(resume()).toBeNull();
  });

  it("applies sessionId prop only to the initial conversation and reloads group history on matching flows", async () => {
    const sdk = createTestSdk();
    sdk.transport.onInvoke("chat_send_message", (args) => ({
      session_id: String(args?.session_id ?? "sess_new"),
      ...QUEUED,
    }));
    const chat = mountChat(sdk, { ...DM, sessionId: "sess_given" });
    await waitFor(() => expect(chat.callsOf("chat_history")[0]).toMatchObject({ session_id: "sess_given" }));

    chat.setProps({ ...DM, botId: "bot_reviewer", sessionId: "sess_given" });
    await waitFor(() =>
      expect(chat.callsOf("chat_history")[1]).toMatchObject({ bot_id: "bot_reviewer", session_id: null }),
    );
    chat.unmount();

    // Group chat reloads when a group_message flow hits the open channel, ignoring other channels.
    const channel = [stored({ msg_id: "msg_1" })];
    sdk.transport.onInvoke("group_chat_history", () => structuredClone(channel));
    const group = mountChat(sdk, { mode: "group", projectId: "proj_acme", channelId: "workspace" });
    await waitFor(() => expect(group.messageIds()).toEqual(["msg_1"]));

    channel.push(stored({ msg_id: "msg_2", sender_kind: "bot", sender_id: "bot_main", body: "Reply", created_at_ms: 2 }));
    act(() =>
      sdk.store.applyDelta({
        type: "flow_emitted",
        flow: {
          id: "flow_reply",
          timestamp_ms: 2,
          from_id: "bot_main",
          to_id: "proj:proj_acme:workspace",
          kind: "group_message",
          summary: "reply",
        },
      }),
    );
    await waitFor(() => expect(group.messageIds()).toEqual(["msg_1", "msg_2"]));

    const loads = group.callsOf("group_chat_history").length;
    act(() =>
      sdk.store.applyDelta({
        type: "flow_emitted",
        flow: {
          id: "flow_other",
          timestamp_ms: 3,
          from_id: "bot_main",
          to_id: "proj:proj_acme:design",
          kind: "group_message",
          summary: "other",
        },
      }),
    );
    expect(group.callsOf("group_chat_history").length).toBe(loads);
  });
});
