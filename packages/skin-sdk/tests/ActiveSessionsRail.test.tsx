import { fireEvent, waitFor } from "@testing-library/react";
import type { ReactNode } from "react";
import { describe, expect, it, vi } from "vitest";
import { ActiveSessionsRail } from "../src/components/rail/ActiveSessionsRail.js";
import type { WorldSession } from "../src/types.js";
import { createTestSdk, renderWithSdk, type TestSdk } from "./harness.js";

function addTasks(sdk: TestSdk, ...changes: Partial<WorldSession>[]): void {
  const snapshot = sdk.store.getSnapshot();
  const task = snapshot.sessions.find((s) => s.id === "sess_task_1")!;
  sdk.store.loadSnapshot({
    ...snapshot,
    sessions: [...snapshot.sessions, ...changes.map((change) => ({ ...task, ...change }))],
  });
}

const card = (id: string): string => `[data-session-id="${id}"]`;
const TOGGLE = '[data-action="toggle-finished"]';

describe("<ActiveSessionsRail>", () => {
  it("collapses finished tasks into a toggleable group at the end", () => {
    const sdk = createTestSdk();
    addTasks(
      sdk,
      { id: "sess_done_1", title: "Done one", state: "completed", progress: null },
      { id: "sess_done_2", title: "Broke", state: "failed", progress: null },
    );
    const { container, getByTitle, getByTestId } = renderWithSdk(
      <ActiveSessionsRail projectId="proj_acme" />,
      sdk,
    );
    const q = (sel: string): Element | null => container.querySelector(sel);

    expect(q(card("sess_task_1"))).toBeTruthy();
    expect(getByTitle("1 running").textContent).toBe("1");
    expect(q(card("sess_done_1"))).toBeNull();
    const toggle = q(TOGGLE)!;
    expect(toggle.textContent).toContain("Done (2)");
    expect(toggle.textContent).toContain("1 failed");
    expect(container.firstElementChild?.lastElementChild).toBe(getByTestId("rail-done"));

    fireEvent.click(toggle);
    expect(q(`[data-testid="rail-done"] ${card("sess_done_1")}`)).toBeTruthy();
    expect(q(`[data-testid="rail-done"] ${card("sess_done_2")}`)).toBeTruthy();
    expect(q(`${card("sess_done_1")} [data-testid="session-meta"]`)).toBeNull();
    expect(q(`${card("sess_done_2")} [data-testid="session-meta"]`)?.textContent).toBe("Failed");

    fireEvent.click(q(TOGGLE)!);
    expect(q(card("sess_done_1"))).toBeNull();
  });

  it("reports card selection and requires two clicks to Stop (handling errors and success)", async () => {
    const sdk = createTestSdk();
    const onSelectSession = vi.fn();
    const { container, getByTestId } = renderWithSdk(
      <ActiveSessionsRail projectId="proj_acme" onSelectSession={onSelectSession} />,
      sdk,
    );
    const cancelCalls = () => sdk.transport.calls.filter((c) => c.cmd === "session_cancel").length;
    const stopBtn = () =>
      container.querySelector<HTMLButtonElement>(`${card("sess_task_1")} [data-action="stop-session"]`)!;

    fireEvent.click(container.querySelector(card("sess_task_1"))!);
    expect(onSelectSession).toHaveBeenCalledWith("sess_task_1");

    sdk.transport.onInvoke("session_cancel", () => {
      throw new Error("session already finished");
    });
    fireEvent.click(stopBtn());
    expect(cancelCalls()).toBe(0);
    expect(stopBtn().getAttribute("data-confirming")).toBe("true");
    // Clicking Stop must not trigger card selection.
    expect(onSelectSession).toHaveBeenCalledTimes(1);

    fireEvent.click(stopBtn());
    await waitFor(() => {
      expect(getByTestId("rail-result").getAttribute("data-ok")).toBe("false");
      expect(getByTestId("rail-result").textContent).toBe("Stop failed: session already finished");
    });

    sdk.transport.onInvoke("session_cancel", () => null);
    fireEvent.click(stopBtn());
    fireEvent.click(stopBtn());
    await waitFor(() => expect(getByTestId("rail-result").textContent).toBe("Stopped."));
    expect(getByTestId("rail-result").getAttribute("data-ok")).toBe("true");
  });

  it("merges a completed task with a worktree on two clicks and preserves result across toggle", async () => {
    const sdk = createTestSdk();
    addTasks(sdk, { id: "sess_done_1", title: "Done one", state: "completed", progress: null });
    sdk.transport.onInvoke("worktree_merge", () => ({
      session_id: "sess_done_1",
      outcome: "conflict",
      commit_sha: null,
      conflicting_files: ["tax.rs"],
      worktree_removed: false,
      message: "Not merged: conflict in tax.rs.",
    }));
    const { container, getByTestId, queryByTestId } = renderWithSdk(
      <ActiveSessionsRail projectId="proj_acme" />,
      sdk,
    );
    const mergeBtn = () =>
      container.querySelector<HTMLButtonElement>(`${card("sess_done_1")} [data-action="merge-session"]`)!;

    fireEvent.click(container.querySelector(TOGGLE)!);
    fireEvent.click(mergeBtn());
    expect(sdk.transport.calls.some((c) => c.cmd === "worktree_merge")).toBe(false);
    fireEvent.click(mergeBtn());
    await waitFor(() => {
      expect(getByTestId("rail-result").getAttribute("data-ok")).toBe("false");
      expect(getByTestId("rail-result").textContent).toBe("Not merged: conflict in tax.rs.");
    });

    fireEvent.click(container.querySelector(TOGGLE)!);
    expect(queryByTestId("rail-result")).toBeNull();
    fireEvent.click(container.querySelector(TOGGLE)!);
    expect(getByTestId("rail-result").textContent).toBe("Not merged: conflict in tax.rs.");
  });

  it("offers no inline action for failed tasks or completed tasks without a worktree", () => {
    const sdk = createTestSdk();
    addTasks(
      sdk,
      { id: "sess_failed", state: "failed" },
      { id: "sess_plain", state: "completed", worktree_branch: null },
    );
    const { container } = renderWithSdk(<ActiveSessionsRail projectId="proj_acme" />, sdk);
    fireEvent.click(container.querySelector(TOGGLE)!);
    expect(container.querySelector(`${card("sess_failed")} [data-action]`)).toBeNull();
    expect(container.querySelector(`${card("sess_plain")} [data-action]`)).toBeNull();
  });

  it("shows only the state in the meta line, without the kind or the branch", () => {
    const sdk = createTestSdk();
    addTasks(sdk, { id: "sess_waiting", state: "waiting_input" });
    const { container } = renderWithSdk(<ActiveSessionsRail projectId="proj_acme" />, sdk);
    const meta = (id: string) => container.querySelector(`${card(id)} [data-testid="session-meta"]`)?.textContent;

    expect(meta("sess_task_1")).toBe("Working");
    expect(meta("sess_waiting")).toBe("Needs you");
    expect(container.querySelector(card("sess_task_1"))?.textContent).not.toContain("bs/main/billing-tax-fix");
  });

  it("keeps the branch in the Merge button title", () => {
    const sdk = createTestSdk();
    addTasks(sdk, { id: "sess_done_1", state: "completed", progress: null });
    const { container } = renderWithSdk(<ActiveSessionsRail projectId="proj_acme" />, sdk);
    fireEvent.click(container.querySelector(TOGGLE)!);
    const merge = container.querySelector(`${card("sess_done_1")} [data-action="merge-session"]`);
    expect(merge?.getAttribute("title")).toBe("Merge bs/main/billing-tax-fix");
    expect(container.querySelector(card("sess_done_1"))?.textContent).not.toContain("bs/main/");
  });

  it("shows the logo of the agent that runs the session, with its state, or the state dot", () => {
    const sdk = createTestSdk();
    addTasks(
      sdk,
      { id: "sess_claude", harness: "claude", state: "thinking" },
      { id: "sess_api", harness: "api:openrouter", state: "waiting_input" },
      { id: "sess_failed", harness: "codex", state: "failed" },
      { id: "sess_cancelled", harness: "agy", state: "cancelled" },
      { id: "sess_grok", harness: "grok", state: "acting" },
    );
    const { container } = renderWithSdk(<ActiveSessionsRail projectId="proj_acme" />, sdk);
    fireEvent.click(container.querySelector(TOGGLE)!);
    const agent = (id: string) => container.querySelector(`${card(id)} .bs-session-agent`);

    const claude = agent("sess_claude")!;
    expect(claude.getAttribute("aria-label")).toBe("Claude · Working");
    expect(claude.getAttribute("title")).toBe("Claude · Working");
    expect(claude.getAttribute("data-state")).toBe("thinking");
    expect(claude.querySelector("svg")?.getAttribute("data-provider")).toBe("claude");
    expect(container.querySelector(`${card("sess_claude")} .bs-dot`)).toBeNull();

    expect(agent("sess_api")?.getAttribute("aria-label")).toBe("openrouter API · Needs you");
    expect(agent("sess_api")?.querySelector("svg")?.getAttribute("data-provider")).toBe("api");
    expect(agent("sess_failed")?.getAttribute("aria-label")).toBe("Codex · Failed");
    expect(agent("sess_failed")?.getAttribute("data-state")).toBe("failed");
    expect(agent("sess_cancelled")?.getAttribute("aria-label")).toBe("Antigravity · Stopped");
    expect(agent("sess_cancelled")?.getAttribute("data-state")).toBe("cancelled");
    expect(agent("sess_grok")?.getAttribute("aria-label")).toBe("Grok · Working");
    expect(agent("sess_grok")?.querySelector("svg")?.getAttribute("data-provider")).toBe("grok");

    // No known agent: the state dot stays.
    expect(agent("sess_task_1")).toBeNull();
    expect(container.querySelector(`${card("sess_task_1")} .bs-dot-acting`)).toBeTruthy();
  });

  it("filters by kind, Bot, and Project, hiding chat by default", () => {
    const sdk = createTestSdk();
    addTasks(sdk, { id: "sess_other_bot", bot_id: "bot_reviewer" });
    const ids = (ui: ReactNode) =>
      Array.from(renderWithSdk(ui, sdk).container.querySelectorAll("[data-session-id]"))
        .map((el) => el.getAttribute("data-session-id"))
        .sort();

    expect(ids(<ActiveSessionsRail projectId="proj_acme" />)).toEqual(["sess_other_bot", "sess_task_1"]);
    expect(ids(<ActiveSessionsRail kindFilter="chat" />)).toEqual(["sess_chat_1"]);
    expect(ids(<ActiveSessionsRail botId="bot_reviewer" />)).toEqual(["sess_other_bot"]);
    expect(ids(<ActiveSessionsRail projectId="proj_none" />)).toEqual([]);
  });
});
