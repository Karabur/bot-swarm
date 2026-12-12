// A chat pane never stays locked: a send the host does not answer ends as "not sent", a pane's
// own send shows "Sending…" (not the Bot's "Thinking…"), a turn whose "finished" delta was
// lost does not keep the Bot working, and a steer that comes after the reply is sent as a
// message.
import { act, fireEvent, waitFor } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { SEND_TIMEOUT_MS } from "../src/components/chat/useChatActions.js";
import type { WorldSession } from "../src/types.js";
import { mountChat, settle } from "./chat-fixture.js";
import { createTestSdk } from "./harness.js";

const DM = { mode: "dm", botId: "bot_main", projectId: "proj_acme" } as const;
const QUEUED = { output_text: "", summary: "", final_state: "queued" };

function chatSession(id: string, state: WorldSession["state"]): WorldSession {
  return {
    id,
    kind: "chat",
    node_id: "node_local",
    project_id: "proj_acme",
    bot_id: "bot_main",
    origin_session_id: null,
    title: "Chat",
    state,
    activity: state === "completed" ? "idle" : "thinking",
    worktree_branch: null,
    progress: null,
    complexity: null,
    dag_steps: [],
    created_at_ms: 1,
    updated_at_ms: 2,
  };
}

afterEach(() => {
  vi.useRealTimers();
});

describe("<ChatPane> never stays locked", () => {
  it("shows a send the host does not answer as not sent, and takes the next message", async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    const sdk = createTestSdk();
    let answer = true;
    sdk.transport.onInvoke("chat_send_message", () =>
      answer ? { session_id: "sess_1", ...QUEUED } : new Promise(() => {}),
    );
    const chat = mountChat(sdk, DM);
    const { container } = chat;
    const working = () => container.querySelector('[data-testid="bot-working"]');

    answer = false;
    chat.send("Hello?");
    // The pane's own send: "Sending…", no Queue / Steer, the composer waits.
    expect(working()?.textContent).toBe("Sending…");
    expect(container.querySelector('[data-testid="delivery-toggle"]')).toBeNull();

    await act(async () => {
      await vi.advanceTimersByTimeAsync(SEND_TIMEOUT_MS + 10);
    });
    expect(working()).toBeNull();
    expect(container.textContent).toContain("did not take the message");
    expect(container.querySelector('[data-action="retry-send"]')).toBeTruthy();

    answer = true;
    chat.send("Second try");
    await waitFor(() => expect(chat.callsOf("chat_send_message").length).toBe(2));
  });

  it("does not keep the Bot working when the turn's finished delta was lost", async () => {
    const sdk = createTestSdk();
    sdk.transport.onInvoke("chat_send_message", () => ({ session_id: "sess_2", ...QUEUED }));
    const chat = mountChat(sdk, DM);
    const { container } = chat;
    const working = () => container.querySelector('[data-testid="bot-working"]');

    chat.send("Start");
    await settle();
    act(() => {
      sdk.store.applyDelta({
        type: "entity_upserted",
        entity: { entity_kind: "session", ...chatSession("sess_2", "thinking") },
      });
      sdk.store.applyDelta({
        type: "session_output_delta",
        session_id: "sess_2",
        turn_id: "turn_lost",
        channel: "thinking",
        text: "hmm",
      });
    });
    expect(working()?.textContent).toBe("Thinking…");
    expect(container.querySelector('[data-testid="delivery-toggle"]')).toBeTruthy();

    // The turn ends, but its "finished" delta never arrives: the session's state says so.
    act(() => {
      sdk.store.applyDelta({
        type: "entity_upserted",
        entity: { entity_kind: "session", ...chatSession("sess_2", "completed") },
      });
    });
    expect(working()).toBeNull();
    expect(container.querySelector('[data-testid="delivery-toggle"]')).toBeNull();

    chat.send("Next");
    await waitFor(() => expect(chat.callsOf("chat_send_message").length).toBe(2));
  });

  it("sends a steer as a message when the reply ended before it arrived", async () => {
    const sdk = createTestSdk();
    sdk.transport.onInvoke("chat_send_message", () => ({ session_id: "sess_3", ...QUEUED }));
    const chat = mountChat(sdk, DM);
    const { container } = chat;

    chat.send("Start");
    await settle();
    act(() =>
      sdk.store.applyDelta({
        type: "session_output_delta",
        session_id: "sess_3",
        turn_id: "turn_1",
        channel: "assistant",
        text: "Working on it",
      }),
    );
    sdk.transport.onInvoke("session_steer", () => {
      // The reply ends while the steer is on its way; Core no longer runs the session.
      sdk.store.applyDelta({
        type: "session_turn_finished",
        session_id: "sess_3",
        turn_id: "turn_1",
        final_state: "completed",
        output_text: "Done",
      });
      throw new Error("session not found: sess_3");
    });
    fireEvent.click(container.querySelector('button[data-delivery="steer"]')!);
    chat.send("Also the docs");
    await waitFor(() => expect(chat.callsOf("chat_send_message").length).toBe(2));
    expect(chat.callsOf("chat_send_message")[1]).toMatchObject({
      session_id: "sess_3",
      body: "Also the docs",
    });
    await settle();
    expect(container.querySelector('[data-failed="true"]')).toBeNull();
    expect(container.querySelector('[data-sender-kind] [data-delivery="steer"]')).toBeNull();
  });
});
