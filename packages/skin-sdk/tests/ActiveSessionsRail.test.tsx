import { act, fireEvent, waitFor } from "@testing-library/react";
import type { ReactNode } from "react";
import { describe, expect, it, vi } from "vitest";
import { ActiveSessionsRail } from "../src/components/rail/ActiveSessionsRail.js";
import type { WorldSession } from "../src/types.js";
import { createTestSdk, renderWithSdk, type TestSdk } from "./harness.js";

/** Adds copies of the sample task to the World, each with the given changes. */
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
  it("keeps finished tasks in one collapsed group at the end", () => {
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

    // Running tasks show; the badge counts only them.
    expect(q(card("sess_task_1"))).toBeTruthy();
    expect(getByTitle("1 running").textContent).toBe("1");
    // Finished tasks are hidden behind one row, which is the last thing in the rail.
    expect(q(card("sess_done_1"))).toBeNull();
    const toggle = q(TOGGLE)!;
    expect(toggle.textContent).toContain("Completed (2)");
    expect(toggle.textContent).toContain("1 failed");
    expect(toggle.getAttribute("aria-expanded")).toBe("false");
    expect(container.firstElementChild?.lastElementChild).toBe(getByTestId("rail-done"));

    fireEvent.click(toggle);
    expect(q(TOGGLE)?.getAttribute("aria-expanded")).toBe("true");
    expect(q(`[data-testid="rail-done"] ${card("sess_done_1")}`)).toBeTruthy();
    expect(q(`[data-testid="rail-done"] ${card("sess_done_2")}`)).toBeTruthy();
    // The group already says "Completed"; a completed card does not repeat it, a failed one says so.
    const meta = (id: string): string =>
      q(`${card(id)} [data-testid="session-meta"]`)?.textContent ?? "";
    expect(meta("sess_done_1")).toContain("task");
    expect(meta("sess_done_1")).not.toContain("completed");
    expect(meta("sess_done_2")).toContain("failed");

    fireEvent.click(q(TOGGLE)!);
    expect(q(card("sess_done_1"))).toBeNull();
  });

  it("reports the selected session; Stop asks once more and shows a failure", async () => {
    const sdk = createTestSdk();
    const onSelectSession = vi.fn();
    const { container, getByTestId } = renderWithSdk(
      <ActiveSessionsRail projectId="proj_acme" onSelectSession={onSelectSession} />,
      sdk,
    );
    const cancelCalls = (): number =>
      sdk.transport.calls.filter((c) => c.cmd === "session_cancel").length;

    fireEvent.click(container.querySelector(card("sess_task_1"))!);
    expect(onSelectSession).toHaveBeenCalledTimes(1);
    expect(onSelectSession).toHaveBeenCalledWith("sess_task_1");

    // Stop is a real button that asks once more and shows a failure.
    sdk.transport.onInvoke("session_cancel", () => {
      throw new Error("session already finished");
    });
    const stopBtn = (): HTMLButtonElement =>
      container.querySelector<HTMLButtonElement>(
        `${card("sess_task_1")} button[data-action="stop-session"]`,
      )!;
    expect(stopBtn().tagName).toBe("BUTTON");
    expect(stopBtn().textContent).toBe("Stop");
    expect(stopBtn().getAttribute("aria-label")).toBe("Cancel task");
    fireEvent.click(stopBtn());
    expect(cancelCalls()).toBe(0);
    expect(stopBtn().getAttribute("data-confirming")).toBe("true");
    expect(stopBtn().textContent).toBe("Confirm stop?");
    expect(stopBtn().getAttribute("aria-label")).toBe("Confirm: Cancel task");
    expect(onSelectSession).toHaveBeenCalledTimes(1);
    fireEvent.click(stopBtn());
    await waitFor(() => {
      const res = getByTestId("rail-result");
      expect(res.getAttribute("data-ok")).toBe("false");
      expect(res.textContent).toBe("Stop failed: session already finished");
    });
    expect(cancelCalls()).toBe(1);
    expect(stopBtn().getAttribute("data-confirming")).toBe("false");
    expect(stopBtn().disabled).toBe(false);
    expect(onSelectSession).toHaveBeenCalledTimes(1);
  });

  it("selects through the title button too, once for each click", () => {
    const sdk = createTestSdk();
    const onSelectSession = vi.fn();
    const { getByRole } = renderWithSdk(
      <ActiveSessionsRail projectId="proj_acme" onSelectSession={onSelectSession} />,
      sdk,
    );
    fireEvent.click(getByRole("button", { name: "Fix billing tax rounding" }));
    expect(onSelectSession).toHaveBeenCalledTimes(1);
    expect(onSelectSession).toHaveBeenCalledWith("sess_task_1");
  });

  it("marks the card of `selectedSessionId`", () => {
    const sdk = createTestSdk();
    addTasks(sdk, { id: "sess_task_2", title: "Second task" });
    const { container, getByRole } = renderWithSdk(
      <ActiveSessionsRail projectId="proj_acme" selectedSessionId="sess_task_2" />,
      sdk,
    );
    const selected = (id: string): string | null | undefined =>
      container.querySelector(card(id))?.getAttribute("data-selected");

    expect(selected("sess_task_1")).toBe("false");
    expect(selected("sess_task_2")).toBe("true");
    expect(getByRole("button", { name: "Second task" }).getAttribute("aria-pressed")).toBe("true");
    // The parent holds the selection: a click alone does not move it.
    fireEvent.click(container.querySelector(card("sess_task_1"))!);
    expect(selected("sess_task_1")).toBe("false");
  });

  it("stops a running task on the second click", async () => {
    const sdk = createTestSdk();
    const { container, getByTestId } = renderWithSdk(<ActiveSessionsRail projectId="proj_acme" />, sdk);
    const stopBtn = (): HTMLButtonElement =>
      container.querySelector<HTMLButtonElement>('[data-action="stop-session"]')!;

    fireEvent.click(stopBtn());
    fireEvent.click(stopBtn());
    await waitFor(() => {
      expect(getByTestId("rail-result").textContent).toBe("Stopped.");
    });
    expect(getByTestId("rail-result").getAttribute("data-ok")).toBe("true");
    expect(sdk.transport.calls.find((c) => c.cmd === "session_cancel")?.args).toEqual({
      session_id: "sess_task_1",
    });
  });

  it("merges a completed task with a worktree on the second click, and keeps the result", async () => {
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
    const mergeBtn = (): HTMLButtonElement =>
      container.querySelector<HTMLButtonElement>(`${card("sess_done_1")} [data-action="merge-session"]`)!;

    fireEvent.click(container.querySelector(TOGGLE)!);
    expect(mergeBtn().textContent).toBe("Merge");
    expect(mergeBtn().getAttribute("title")).toBe("Merge bs/main/billing-tax-fix");
    fireEvent.click(mergeBtn());
    expect(mergeBtn().textContent).toBe("Confirm merge?");
    expect(sdk.transport.calls.some((c) => c.cmd === "worktree_merge")).toBe(false);
    fireEvent.click(mergeBtn());
    await waitFor(() => {
      // A conflict is a result, not a success.
      expect(getByTestId("rail-result").getAttribute("data-ok")).toBe("false");
    });
    expect(getByTestId("rail-result").textContent).toBe("Not merged: conflict in tax.rs.");
    expect(sdk.transport.calls.find((c) => c.cmd === "worktree_merge")?.args).toEqual({
      session_id: "sess_done_1",
      cleanup: true,
    });

    // The result is still there after the group closes and opens again.
    fireEvent.click(container.querySelector(TOGGLE)!);
    expect(queryByTestId("rail-result")).toBeNull();
    fireEvent.click(container.querySelector(TOGGLE)!);
    expect(getByTestId("rail-result").textContent).toBe("Not merged: conflict in tax.rs.");
  });

  it("offers no action for a failed task, or for a completed task with no worktree", () => {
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
    expect(container.querySelector(`${card("sess_task_1")} [data-action="stop-session"]`)).toBeTruthy();
  });

  it("filters by kind and by Bot; without a kind it hides chats", () => {
    const sdk = createTestSdk();
    addTasks(sdk, { id: "sess_other_bot", bot_id: "bot_reviewer" });
    const ids = (ui: ReactNode): (string | null)[] =>
      Array.from(renderWithSdk(ui, sdk).container.querySelectorAll("[data-session-id]"))
        .map((el) => el.getAttribute("data-session-id"))
        .sort();

    expect(ids(<ActiveSessionsRail projectId="proj_acme" />)).toEqual(["sess_other_bot", "sess_task_1"]);
    expect(ids(<ActiveSessionsRail kindFilter="chat" />)).toEqual(["sess_chat_1"]);
    expect(ids(<ActiveSessionsRail botId="bot_reviewer" />)).toEqual(["sess_other_bot"]);
    expect(ids(<ActiveSessionsRail projectId="proj_none" />)).toEqual([]);
  });

  it("shows the progress of a task, and a note when no task runs", () => {
    const sdk = createTestSdk();
    const { container, getByTitle } = renderWithSdk(<ActiveSessionsRail projectId="proj_acme" />, sdk);
    const fill = (): HTMLElement | null =>
      container.querySelector<HTMLElement>(`${card("sess_task_1")} [style]`);
    expect(fill()?.style.width).toBe("65%");
    expect(container.textContent).not.toContain("No background tasks running.");

    const snapshot = sdk.store.getSnapshot();
    act(() =>
      sdk.store.loadSnapshot({
        ...snapshot,
        sessions: snapshot.sessions.map((s) => ({ ...s, state: "cancelled" as const })),
      }),
    );
    expect(getByTitle("0 running").textContent).toBe("0");
    expect(container.textContent).toContain("No background tasks running.");
    expect(container.querySelector(TOGGLE)?.textContent).toContain("Completed (1)");
  });
});
