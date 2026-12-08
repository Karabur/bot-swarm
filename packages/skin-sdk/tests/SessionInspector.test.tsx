import { act, fireEvent, waitFor } from "@testing-library/react";
import { describe, expect, it } from "vitest";
import { SessionInspector } from "../src/components/inspector/SessionInspector.js";
import type { SessionId, WorktreeDiffResponse, WorktreeMergeResponse } from "../src/types.js";
import { createTestSdk, hostResult, renderWithSdk, type TestSdk } from "./harness.js";

function renderInspector(sdk: TestSdk, sessionId: SessionId | null = "sess_task_1") {
  const view = renderWithSdk(<SessionInspector sessionId={sessionId ?? undefined} />, sdk);
  const q = <T extends Element = HTMLButtonElement>(sel: string): T | null =>
    view.container.querySelector<T>(sel);
  return {
    ...view,
    q,
    click: (sel: string) => fireEvent.click(q(sel)!),
    calls: (cmd: string) => sdk.transport.calls.filter((c) => c.cmd === cmd),
    show: (id: SessionId) => view.rerender(<SessionInspector sessionId={id} />),
  };
}

const STEER_INPUT = '[data-field="steer-input"]';

describe("<SessionInspector>", () => {
  it("shows subagents and DAG, and handles steer, confirmed cancel, diff, and merge", async () => {
    const sdk = createTestSdk();
    const diff = hostResult<WorktreeDiffResponse>("worktree_get_diff");
    const merged = hostResult<WorktreeMergeResponse>("worktree_merge");
    sdk.transport.onInvoke("worktree_get_diff", () => diff);
    sdk.transport.onInvoke("worktree_merge", () => merged);
    const { q, click, calls, getByRole } = renderInspector(sdk);

    expect(q('[data-subagent-id="sub_root"] [data-subagent-id="sub_child"]')).toBeTruthy();
    expect(getByRole("img", { name: "Workflow DAG graph" })).toBeTruthy();

    // Steer trims input and clears draft on success.
    fireEvent.change(q(STEER_INPUT)!, { target: { value: "  Focus on edge cases " } });
    click('[data-action="steer-session"]');
    await waitFor(() => {
      expect(calls("session_steer")[0]?.args).toEqual({
        session_id: "sess_task_1",
        instruction: "Focus on edge cases",
      });
      expect(q<HTMLInputElement>(STEER_INPUT)?.value).toBe("");
    });

    // Cancel requires confirmation; Back aborts.
    click('[data-action="cancel-session"]');
    click('[data-action="dismiss-confirm"]');
    expect(calls("session_cancel")).toHaveLength(0);

    click('[data-action="cancel-session"]');
    click('[data-action="confirm-action"]');
    await waitFor(() => {
      expect(q('[data-action-result="cancel"]')?.textContent).toBe("Session cancelled.");
    });

    // Diff & Merge.
    click('[data-action="load-diff"]');
    await waitFor(() => {
      expect(q('[data-testid="worktree-diff"]')?.textContent).toBe(diff.unified_diff);
    });

    click('[data-action="merge-worktree"]');
    expect(q('[data-testid="action-result"]')).toBeNull();
    click('[data-action="confirm-action"]');
    await waitFor(() => {
      const res = q('[data-action-result="merge"]');
      expect(res?.textContent).toBe(merged.message);
      expect(res?.getAttribute("data-ok")).toBe("true");
    });
    expect(calls("worktree_merge")[0]?.args).toEqual({ session_id: "sess_task_1", cleanup: true });
  });

  it("reports merge failure/conflict and clears diff after confirmed discard", async () => {
    const sdk = createTestSdk();
    sdk.transport.onInvoke("worktree_get_diff", () => ({
      changed_files: [],
      porcelain_status: "",
      unified_diff: "",
    }));
    const { q, click, calls } = renderInspector(sdk);

    sdk.transport.onInvoke("worktree_merge", () => {
      throw new Error("worktree has uncommitted changes");
    });
    click('[data-action="merge-worktree"]');
    click('[data-action="confirm-action"]');
    await waitFor(() => {
      const res = q('[data-action-result="merge"]');
      expect(res?.getAttribute("data-ok")).toBe("false");
      expect(res?.textContent).toContain("Merge failed: worktree has uncommitted changes");
    });

    sdk.transport.onInvoke("worktree_merge", () => ({
      session_id: "sess_task_1",
      outcome: "conflict",
      commit_sha: null,
      conflicting_files: ["tax.rs"],
      worktree_removed: false,
      message: "Not merged: conflict in tax.rs.",
    }));
    click('[data-action="merge-worktree"]');
    click('[data-action="confirm-action"]');
    await waitFor(() => {
      expect(q('[data-action-result="merge"]')?.getAttribute("data-outcome")).toBe("conflict");
    });

    // Load diff, fail discard (diff stays), then succeed discard (diff cleared).
    click('[data-action="load-diff"]');
    await waitFor(() => expect(q('[data-testid="worktree-diff"]')?.textContent).toBe("(empty diff)"));

    sdk.transport.onInvoke("worktree_discard", () => {
      throw new Error("the task still runs");
    });
    click('[data-action="discard-worktree"]');
    click('[data-action="confirm-action"]');
    await waitFor(() => {
      expect(q('[data-action-result="discard"]')?.getAttribute("data-ok")).toBe("false");
    });
    expect(q('[data-testid="worktree-diff"]')).toBeTruthy();

    const discarded = hostResult<WorktreeMergeResponse>("worktree_discard");
    sdk.transport.onInvoke("worktree_discard", () => discarded);
    click('[data-action="discard-worktree"]');
    click('[data-action="confirm-action"]');
    await waitFor(() => {
      expect(q('[data-action-result="discard"]')?.getAttribute("data-ok")).toBe("true");
    });
    expect(calls("worktree_discard")[0]?.args).toEqual({ session_id: "sess_task_1" });
    expect(q('[data-testid="worktree-diff"]')).toBeNull();
  });

  it("disables destructive buttons while an action is in flight", async () => {
    const sdk = createTestSdk();
    let finish = (): void => {};
    sdk.transport.onInvoke("session_cancel", () => new Promise<void>((r) => (finish = r)));
    const { q, click } = renderInspector(sdk);
    const disabled = (action: string) => q(`[data-action="${action}"]`)?.disabled;

    click('[data-action="cancel-session"]');
    click('[data-action="confirm-action"]');
    await waitFor(() => expect(disabled("cancel-session")).toBe(true));
    expect(disabled("merge-worktree")).toBe(true);
    expect(disabled("discard-worktree")).toBe(true);

    await act(async () => finish());
    expect(disabled("cancel-session")).toBe(false);
  });

  it("keeps steer draft on error and replaces older steer error with newer diff error", async () => {
    const sdk = createTestSdk();
    sdk.transport.onInvoke("session_steer", () => {
      throw new Error("session is not running");
    });
    sdk.transport.onInvoke("worktree_get_diff", () => {
      throw new Error("worktree not found");
    });
    const { q, click, calls, findByText } = renderInspector(sdk);

    fireEvent.change(q(STEER_INPUT)!, { target: { value: "   " } });
    click('[data-action="steer-session"]');
    expect(calls("session_steer")).toHaveLength(0);

    fireEvent.change(q(STEER_INPUT)!, { target: { value: "Stop refactoring" } });
    click('[data-action="steer-session"]');
    expect(await findByText("session is not running")).toBeTruthy();
    expect(q<HTMLInputElement>(STEER_INPUT)?.value).toBe("Stop refactoring");

    click('[data-action="load-diff"]');
    expect(await findByText("worktree not found")).toBeTruthy();
  });

  it("resets local diff, result, and confirmation state when switching sessions", async () => {
    const sdk = createTestSdk();
    const snapshot = sdk.store.getSnapshot();
    const task = snapshot.sessions.find((s) => s.id === "sess_task_1")!;
    sdk.store.loadSnapshot({
      ...snapshot,
      sessions: [...snapshot.sessions, { ...task, id: "sess_task_2", title: "Second task" }],
    });
    sdk.transport.onInvoke("worktree_get_diff", () => ({
      changed_files: ["tax.rs"],
      porcelain_status: "",
      unified_diff: "+one",
    }));
    const { q, click, show, container } = renderInspector(sdk);

    click('[data-action="load-diff"]');
    await waitFor(() => expect(q('[data-testid="worktree-diff"]')).toBeTruthy());
    click('[data-action="merge-worktree"]');
    expect(q("[data-confirm]")).toBeTruthy();

    show("sess_task_2");
    expect(container.textContent).toContain("Second task");
    expect(q('[data-testid="worktree-diff"]')).toBeNull();
    expect(q("[data-confirm]")).toBeNull();
  });
});
