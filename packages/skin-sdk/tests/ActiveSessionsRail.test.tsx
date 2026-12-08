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
    expect(toggle.textContent).toContain("Completed (2)");
    expect(toggle.textContent).toContain("1 failed");
    expect(container.firstElementChild?.lastElementChild).toBe(getByTestId("rail-done"));

    fireEvent.click(toggle);
    expect(q(`[data-testid="rail-done"] ${card("sess_done_1")}`)).toBeTruthy();
    expect(q(`[data-testid="rail-done"] ${card("sess_done_2")}`)).toBeTruthy();
    expect(q(`${card("sess_done_1")} [data-testid="session-meta"]`)?.textContent).not.toContain("completed");
    expect(q(`${card("sess_done_2")} [data-testid="session-meta"]`)?.textContent).toContain("failed");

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
