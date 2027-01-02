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

  it("distinguishes thinking from waiting and shows live and completed tool calls", async () => {
    const sdk = createTestSdk();
    sdk.transport.onInvoke("chat_send_message", () => ({ session_id: "sess_wait", ...QUEUED }));
    const chat = mountChat(sdk, DM);
    const { container } = chat;
    const working = () => container.querySelector('[data-testid="bot-working"]');
    const toolCalls = () => container.querySelector('[data-testid="bot-tool-calls"]');

    chat.send("Render scene");
    await settle();

    // 1. Model thinking: phase="thinking"
    act(() => {
      sdk.store.applyDelta({
        type: "entity_upserted",
        entity: { entity_kind: "session", ...chatSession("sess_wait", "thinking") },
      });
    });
    expect(working()?.textContent).toBe("Thinking…");
    expect(working()?.getAttribute("data-phase")).toBe("thinking");

    // 2. Waiting tool call starts: phase="waiting" and active tool call is visible immediately.
    const now = Date.now();
    act(() => {
      sdk.store.applyDelta({
        type: "session_tool_started",
        session_id: "sess_wait",
        turn_id: "turn_w",
        call_id: "c_mcp",
        tool_name: "mcp.call",
        activity_kind: "waiting",
        summary: "higgsfield:sandbox_exec",
        started_at_ms: now - 5_000,
      });
      sdk.store.applyDelta({
        type: "session_tool_started",
        session_id: "sess_wait",
        turn_id: "turn_w",
        call_id: "c_sleep",
        tool_name: "Bash",
        activity_kind: "waiting",
        summary: "Bash(sleep 420)",
        started_at_ms: now - 65_000,
      });
      sdk.store.applyDelta({
        type: "entity_upserted",
        entity: {
          entity_kind: "session",
          ...chatSession("sess_wait", "acting"),
          activity: "waiting",
        },
      });
    });
    expect(working()?.textContent).toContain("Waiting…");
    expect(working()?.querySelector('[data-testid="bot-working-time"]')?.textContent).toBe("1m 05s");
    expect(working()?.getAttribute("data-phase")).toBe("waiting");
    expect(toolCalls()?.textContent).toContain("higgsfield:sandbox_exec");
    expect(toolCalls()?.textContent).toContain("Bash(sleep 420)");
    expect(toolCalls()?.textContent).toContain("1m 05s");

    // 3. First tool finishes while sleep keeps running: still waiting, completed step tucked behind toggle.
    act(() => {
      sdk.store.applyDelta({
        type: "session_tool_finished",
        session_id: "sess_wait",
        turn_id: "turn_w",
        call_id: "c_mcp",
        tool_name: "mcp.call",
        is_error: false,
        finished_at_ms: now - 3_000,
      });
    });
    expect(working()?.textContent).toContain("Waiting…");
    expect(working()?.querySelector('[data-testid="bot-working-time"]')?.textContent).toBe("1m 05s");
    expect(toolCalls()?.querySelector('[data-tool-call="c_sleep"]')).toBeTruthy();
    expect(toolCalls()?.querySelector('[data-tool-call="c_mcp"]')).toBeNull();
    fireEvent.click(container.querySelector('[data-action="toggle-tool-calls"]')!);
    expect(toolCalls()?.querySelector('[data-tool-call="c_mcp"]')).toBeTruthy();

    // 4. Turn finishes: working area clears, finished reply keeps a collapsed tool-call disclosure.
    act(() => {
      sdk.store.applyDelta({
        type: "entity_upserted",
        entity: { entity_kind: "session", ...chatSession("sess_wait", "completed") },
      });
      sdk.store.applyDelta({
        type: "session_turn_finished",
        session_id: "sess_wait",
        turn_id: "turn_w",
        final_state: "completed",
        output_text: "Both renders are ready.",
      });
    });
    expect(working()).toBeNull();
    const msgTools = container.querySelector('[data-testid="message-tool-calls"]');
    expect(msgTools?.textContent).toContain("2 tool calls");
    fireEvent.click(container.querySelector('[data-action="toggle-message-tool-calls"]')!);
    expect(msgTools?.textContent).toContain("Bash(sleep 420)");
    expect(msgTools?.textContent).toContain("higgsfield:sandbox_exec");
  });

  it("expands live and finished tool calls on click to show full details and output", async () => {
    const sdk = createTestSdk();
    sdk.transport.onInvoke("chat_send_message", () => ({ session_id: "sess_exp", ...QUEUED }));
    const chat = mountChat(sdk, DM);
    const { container } = chat;

    chat.send("Run long command");
    await settle();

    const fullCommand =
      "export TMPPREFIX=$TMPDIR/zsh; cd /Users/ant/work/super-game; mkdir -p $TMPDIR/scene && sed -n '/\\[display\\]/,/^\\[[a-ce-z]/p' project.godot";
    const now = Date.now();
    act(() => {
      sdk.store.applyDelta({
        type: "session_tool_started",
        session_id: "sess_exp",
        turn_id: "turn_e",
        call_id: "c_bash",
        tool_name: "Bash",
        activity_kind: "running_cli",
        summary: "Bash(export TMPPREFIX=$TMPDIR/zsh; cd /Users/ant/work/super-game; mkdir -p $TMPDIR/s…)",
        detail: fullCommand,
        started_at_ms: now - 4_000,
      });
      sdk.store.applyDelta({
        type: "entity_upserted",
        entity: {
          entity_kind: "session",
          ...chatSession("sess_exp", "acting"),
          activity: "running_cli",
        },
      });
    });

    // Collapsed initially: full detail is hidden until clicked.
    const liveItem = () => container.querySelector('[data-tool-call="c_bash"]')!;
    expect(liveItem().querySelector('[data-testid="tool-call-detail"]')).toBeNull();

    // Click to expand: shows full command without truncation.
    fireEvent.click(liveItem().querySelector('[data-action="toggle-tool-detail"]')!);
    expect(liveItem().getAttribute("data-expanded")).toBe("true");
    expect(liveItem().querySelector('[data-testid="tool-call-input"]')?.textContent).toBe(
      fullCommand,
    );

    // Click again to collapse.
    fireEvent.click(liveItem().querySelector('[data-action="toggle-tool-detail"]')!);
    expect(liveItem().querySelector('[data-testid="tool-call-detail"]')).toBeNull();

    // Finish tool with output and finish turn: finished tool call is also expandable.
    act(() => {
      sdk.store.applyDelta({
        type: "session_tool_finished",
        session_id: "sess_exp",
        turn_id: "turn_e",
        call_id: "c_bash",
        tool_name: "Bash",
        is_error: false,
        output: "window/size/viewport_width=1920\nwindow/size/viewport_height=1080",
        finished_at_ms: now - 1_000,
      });
      sdk.store.applyDelta({
        type: "entity_upserted",
        entity: { entity_kind: "session", ...chatSession("sess_exp", "completed") },
      });
      sdk.store.applyDelta({
        type: "session_turn_finished",
        session_id: "sess_exp",
        turn_id: "turn_e",
        final_state: "completed",
        output_text: "Checked display config.",
      });
    });

    fireEvent.click(container.querySelector('[data-action="toggle-message-tool-calls"]')!);
    const finishedItem = container.querySelector('[data-tool-call="c_bash"]')!;
    fireEvent.click(finishedItem.querySelector('[data-action="toggle-tool-detail"]')!);
    expect(finishedItem.querySelector('[data-testid="tool-call-input"]')?.textContent).toBe(
      fullCommand,
    );
    expect(finishedItem.querySelector('[data-testid="tool-call-output"]')?.textContent).toContain(
      "viewport_width=1920",
    );
  });

  it("shows total turn elapsed time across waiting, thinking, and tool steps after 30 seconds", async () => {
    vi.useFakeTimers({ now: new Date("2026-12-26T18:00:00Z").getTime() });
    const sdk = createTestSdk();
    sdk.transport.onInvoke("chat_send_message", () => ({ session_id: "sess_timer", ...QUEUED }));
    const chat = mountChat(sdk, DM);
    const { container } = chat;
    const working = () => container.querySelector('[data-testid="bot-working"]');
    const workingTime = () => container.querySelector('[data-testid="bot-working-time"]');

    chat.send("Think hard");
    await act(async () => {
      await Promise.resolve();
    });

    const start = Date.now();
    act(() => {
      sdk.store.applyDelta({
        type: "entity_upserted",
        entity: {
          entity_kind: "session",
          ...chatSession("sess_timer", "thinking"),
          updated_at_ms: start,
        },
      });
    });

    // Under 30s: no elapsed time shown.
    expect(workingTime()).toBeNull();
    await act(async () => {
      await vi.advanceTimersByTimeAsync(29_000);
    });
    expect(workingTime()).toBeNull();

    // Past 30s: shows total elapsed time and keeps ticking.
    await act(async () => {
      await vi.advanceTimersByTimeAsync(2_000);
    });
    expect(workingTime()?.textContent).toBe("31s");

    // Switching to waiting keeps total turn elapsed time (while the tool row shows its own step time).
    const waitStart = Date.now();
    act(() => {
      sdk.store.applyDelta({
        type: "session_tool_started",
        session_id: "sess_timer",
        turn_id: "turn_t",
        call_id: "c_wait",
        tool_name: "mcp.call",
        activity_kind: "waiting",
        summary: "higgsfield:media_upload",
        started_at_ms: waitStart,
      });
      sdk.store.applyDelta({
        type: "entity_upserted",
        entity: {
          entity_kind: "session",
          ...chatSession("sess_timer", "acting"),
          activity: "waiting",
          updated_at_ms: waitStart,
        },
      });
    });
    expect(working()?.getAttribute("data-phase")).toBe("waiting");
    expect(workingTime()?.textContent).toBe("31s");

    await act(async () => {
      await vi.advanceTimersByTimeAsync(35_000);
    });
    expect(workingTime()?.textContent).toBe("1m 06s");
    expect(
      container.querySelector('[data-tool-call="c_wait"] .bs-tool-time')?.textContent,
    ).toBe("35s");

    // Tool finishes and Bot returns to thinking: root still shows total elapsed time (does not vanish).
    const thinkAgainAt = Date.now();
    act(() => {
      sdk.store.applyDelta({
        type: "session_tool_finished",
        session_id: "sess_timer",
        turn_id: "turn_t",
        call_id: "c_wait",
        tool_name: "mcp.call",
        is_error: false,
        finished_at_ms: thinkAgainAt,
      });
      sdk.store.applyDelta({
        type: "entity_upserted",
        entity: {
          entity_kind: "session",
          ...chatSession("sess_timer", "thinking"),
          activity: "thinking",
          updated_at_ms: thinkAgainAt,
        },
      });
    });
    expect(working()?.getAttribute("data-phase")).toBe("thinking");
    expect(workingTime()?.textContent).toBe("1m 06s");

    await act(async () => {
      await vi.advanceTimersByTimeAsync(4_000);
    });
    expect(workingTime()?.textContent).toBe("1m 10s");

    // Running another tool step (working phase) also keeps total turn elapsed time.
    const cliStart = Date.now();
    act(() => {
      sdk.store.applyDelta({
        type: "session_tool_started",
        session_id: "sess_timer",
        turn_id: "turn_t",
        call_id: "c_cli",
        tool_name: "Bash",
        activity_kind: "running_cli",
        summary: "Bash(cargo test)",
        started_at_ms: cliStart,
      });
      sdk.store.applyDelta({
        type: "entity_upserted",
        entity: {
          entity_kind: "session",
          ...chatSession("sess_timer", "acting"),
          activity: "running_cli",
          updated_at_ms: cliStart,
        },
      });
    });
    expect(working()?.getAttribute("data-phase")).toBe("working");
    expect(workingTime()?.textContent).toBe("1m 10s");

    // Ending the turn and starting a new one resets the timer for the new turn.
    const endAt = Date.now();
    act(() => {
      sdk.store.applyDelta({
        type: "entity_upserted",
        entity: {
          entity_kind: "session",
          ...chatSession("sess_timer", "completed"),
          updated_at_ms: endAt,
        },
      });
      sdk.store.applyDelta({
        type: "session_turn_finished",
        session_id: "sess_timer",
        turn_id: "turn_t",
        final_state: "completed",
        output_text: "Done.",
      });
    });
    expect(working()).toBeNull();

    await act(async () => {
      await vi.advanceTimersByTimeAsync(5_000);
    });
    const nextStart = Date.now();
    act(() => {
      sdk.store.applyDelta({
        type: "entity_upserted",
        entity: {
          entity_kind: "session",
          ...chatSession("sess_timer", "thinking"),
          updated_at_ms: nextStart,
        },
      });
    });
    expect(workingTime()).toBeNull();
  });

  it("shows total elapsed time instead of only the last step when many tools have run", async () => {
    vi.useFakeTimers({ now: new Date("2026-12-26T18:15:00Z").getTime() });
    const sdk = createTestSdk();
    sdk.transport.onInvoke("chat_send_message", () => ({ session_id: "sess_many", ...QUEUED }));
    const chat = mountChat(sdk, DM);
    const { container } = chat;
    const workingTime = () => container.querySelector('[data-testid="bot-working-time"]');

    chat.send("Run pipeline");
    await act(async () => {
      await Promise.resolve();
    });

    const now = Date.now();
    const turnStart = now - 600_000; // 10 minutes ago
    act(() => {
      // Simulate >100 completed steps so earlier ones are trimmed by WorldStore.
      for (let i = 0; i < 105; i++) {
        const tStart = turnStart + i * 3_000;
        sdk.store.applyDelta({
          type: "session_tool_started",
          session_id: "sess_many",
          turn_id: "turn_m",
          call_id: `done_${i}`,
          tool_name: "Bash",
          activity_kind: "running_cli",
          summary: `step ${i}`,
          started_at_ms: tStart,
        });
        sdk.store.applyDelta({
          type: "session_tool_finished",
          session_id: "sess_many",
          turn_id: "turn_m",
          call_id: `done_${i}`,
          tool_name: "Bash",
          is_error: false,
          finished_at_ms: tStart + 2_000,
        });
      }
      // Currently running waiting tool started 2m 44s ago.
      sdk.store.applyDelta({
        type: "session_tool_started",
        session_id: "sess_many",
        turn_id: "turn_m",
        call_id: "c_sleep",
        tool_name: "Bash",
        activity_kind: "waiting",
        summary: "Bash(sleep 200)",
        started_at_ms: now - 164_000,
      });
      sdk.store.applyDelta({
        type: "entity_upserted",
        entity: {
          entity_kind: "session",
          ...chatSession("sess_many", "acting"),
          activity: "waiting",
          updated_at_ms: now - 164_000,
        },
      });
    });

    // Root shows total turn time (10m 00s), while the active tool row shows its own duration (2m 44s).
    expect(workingTime()?.textContent).toBe("10m 00s");
    expect(
      container.querySelector('[data-tool-call="c_sleep"] .bs-tool-time')?.textContent,
    ).toBe("2m 44s");
  });

  it("renders a formatted date and time below each chat message for hover display", async () => {
    const sdk = createTestSdk();
    const msgTime = new Date(2026, 11, 26, 18, 37).getTime();
    sdk.transport.onInvoke("chat_history", () => ({
      session_id: "sess_hist",
      messages: [
        {
          msg_id: "m_user",
          sender_kind: "user",
          sender_id: "user",
          body: "Hello",
          created_at_ms: msgTime,
        },
        {
          msg_id: "m_bot",
          sender_kind: "bot",
          sender_id: "bot_main",
          sender_name: "Main",
          body: "Hi there",
          created_at_ms: msgTime + 60_000,
        },
      ],
    }));

    const chat = mountChat(sdk, { ...DM, sessionId: "sess_hist" });
    await waitFor(() =>
      expect(chat.container.querySelector('[data-msg-id="m_bot"]')).toBeTruthy(),
    );

    const userTime = chat.container.querySelector(
      '[data-msg-id="m_user"] [data-testid="message-time"]',
    );
    const botTime = chat.container.querySelector(
      '[data-msg-id="m_bot"] [data-testid="message-time"]',
    );
    expect(userTime).toBeTruthy();
    expect(botTime).toBeTruthy();
    expect(userTime?.getAttribute("datetime")).toBe(new Date(msgTime).toISOString());
    expect(userTime?.textContent).toContain("26");
    expect(botTime?.getAttribute("datetime")).toBe(new Date(msgTime + 60_000).toISOString());
  });
});
