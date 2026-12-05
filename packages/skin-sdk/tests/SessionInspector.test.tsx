import { act, fireEvent, waitFor } from "@testing-library/react";
import { describe, expect, it } from "vitest";
import { SessionInspector } from "../src/components/inspector/SessionInspector.js";
import type { SessionId, WorktreeDiffResponse, WorktreeMergeResponse } from "../src/types.js";
import { createTestSdk, hostResult, renderWithSdk, type TestSdk } from "./harness.js";

/**
 * Renders the inspector and gives short helpers to query it, click in it and read IPC calls.
 * `null` renders it with no session.
 */
function renderInspector(sdk: TestSdk, sessionId: SessionId | null = "sess_task_1") {
  const view = renderWithSdk(<SessionInspector sessionId={sessionId ?? undefined} />, sdk);
  const q = <T extends Element = HTMLButtonElement>(sel: string): T | null =>
    view.container.querySelector<T>(sel);
  return {
    ...view,
    q,
    click: (sel: string) => fireEvent.click(q(sel)!),
    calls: (cmd: string) => sdk.transport.calls.filter((c) => c.cmd === cmd),
    /** Renders the same inspector again for another session. */
    show: (id: SessionId) =>
      view.rerender(<SessionInspector sessionId={id} />),
  };
}

const STEER_INPUT = '[data-field="steer-input"]';


describe("<SessionInspector>", () => {
  it("shows the subagent tree and the DAG, and steers, cancels, loads the diff and merges", async () => {
    const sdk = createTestSdk();
    sdk.transport.onInvoke("worktree_get_diff", () => ({
      changed_files: ["tax.rs"],
      porcelain_status: "",
      unified_diff: "--- a/tax.rs\n+++ b/tax.rs\n+round_half_up()",
    }));
    sdk.transport.onInvoke("worktree_merge", () => ({
      session_id: "sess_task_1",
      outcome: "merged",
      commit_sha: "abc1234",
      conflicting_files: [],
      worktree_removed: true,
      message: "Merged into HEAD at abc1234",
    }));
    const { q, click, calls, getByRole } = renderInspector(sdk);

    // Subagent tree: the child is inside its parent.
    expect(q('[data-subagent-id="sub_root"]')).toBeTruthy();
    expect(q('[data-subagent-id="sub_root"] [data-subagent-id="sub_child"]')).toBeTruthy();

    // Embedded DAG
    expect(getByRole("img", { name: "Workflow DAG graph" })).toBeTruthy();
    expect(q('[data-step-id="test"]')).toBeTruthy();

    // Steer
    fireEvent.change(q(STEER_INPUT)!, { target: { value: "  Focus on edge cases " } });
    click('[data-action="steer-session"]');
    await waitFor(() => {
      expect(calls("session_steer")[0]?.args).toEqual({
        session_id: "sess_task_1",
        instruction: "Focus on edge cases",
      });
      expect(q<HTMLInputElement>(STEER_INPUT)?.value).toBe("");
    });

    // Cancel asks first; "Back" does nothing.
    click('[data-action="cancel-session"]');
    expect(q('[data-confirm="cancel"]')).toBeTruthy();
    expect(getByRole("alertdialog").getAttribute("aria-label")).toContain("Cancel this session?");
    click('[data-action="dismiss-confirm"]');
    expect(q("[data-confirm]")).toBeNull();
    expect(calls("session_cancel")).toHaveLength(0);

    click('[data-action="cancel-session"]');
    click('[data-action="confirm-action"]');
    await waitFor(() => {
      expect(calls("session_cancel")[0]?.args).toEqual({ session_id: "sess_task_1" });
      expect(q('[data-action-result="cancel"]')?.textContent).toBe("Session cancelled.");
    });
    expect(q('[data-action-result="cancel"]')?.hasAttribute("data-outcome")).toBe(false);

    // Diff & Merge
    click('[data-action="load-diff"]');
    await waitFor(() => {
      expect(q('[data-testid="worktree-diff"]')?.textContent).toContain("round_half_up()");
    });
    expect(q('[data-testid="worktree-changed-files"]')?.textContent).toBe("1 changed: tax.rs");

    click('[data-action="merge-worktree"]');
    expect(calls("worktree_merge")).toHaveLength(0);
    expect(q('[data-confirm="merge"]')).toBeTruthy();
    // A new request clears the result of the last action.
    expect(q('[data-testid="action-result"]')).toBeNull();
    click('[data-action="confirm-action"]');
    await waitFor(() => {
      const res = q('[data-action-result="merge"]');
      expect(res?.textContent).toContain("Merged into HEAD at abc1234");
      expect(res?.getAttribute("data-ok")).toBe("true");
      expect(res?.getAttribute("data-outcome")).toBe("merged");
    });
    expect(calls("worktree_merge")[0]?.args).toEqual({ session_id: "sess_task_1", cleanup: true });
  });

  it("discards through worktree_discard and reports a failed merge as a failure", async () => {
    const sdk = createTestSdk();
    const { q, click, calls } = renderInspector(sdk);

    // A merge the host refuses must not read as "discarded".
    sdk.transport.onInvoke("worktree_merge", () => {
      throw new Error("worktree has uncommitted changes");
    });
    click('[data-action="merge-worktree"]');
    click('[data-action="confirm-action"]');
    await waitFor(() => {
      const res = q('[data-action-result="merge"]');
      expect(res?.getAttribute("data-ok")).toBe("false");
      expect(res?.textContent).toContain("Merge failed: worktree has uncommitted changes");
      expect(res?.textContent).not.toContain("discarded");
    });

    // A conflict is a result, not a success.
    sdk.transport.onInvoke("worktree_merge", () => ({
      session_id: "sess_task_1",
      outcome: "conflict",
      commit_sha: null,
      conflicting_files: ["tax.rs"],
      worktree_removed: false,
      message: "Not merged: conflict in tax.rs. The merge was aborted; the worktree is kept.",
    }));
    click('[data-action="merge-worktree"]');
    click('[data-action="confirm-action"]');
    await waitFor(() => {
      const res = q('[data-action-result="merge"]');
      expect(res?.getAttribute("data-ok")).toBe("false");
      expect(res?.getAttribute("data-outcome")).toBe("conflict");
    });

    // Discard calls the real discard command, never worktree_merge.
    sdk.transport.onInvoke("worktree_discard", () => ({
      session_id: "sess_task_1",
      outcome: "discarded",
      commit_sha: null,
      conflicting_files: [],
      worktree_removed: true,
      message: "Discarded: worktree and branch bs/main/x deleted; nothing was merged.",
    }));
    const mergeCalls = calls("worktree_merge").length;
    click('[data-action="discard-worktree"]');
    expect(q('[data-confirm="discard"]')?.textContent).toContain("cannot be undone");
    click('[data-action="confirm-action"]');
    await waitFor(() => {
      expect(q('[data-action-result="discard"]')?.textContent).toContain("nothing was merged");
    });
    expect(calls("worktree_discard")[0]?.args).toEqual({ session_id: "sess_task_1" });
    expect(calls("worktree_merge")).toHaveLength(mergeCalls);
  });

  it("removes the loaded diff after a discard, and reports a discard that fails", async () => {
    const sdk = createTestSdk();
    sdk.transport.onInvoke("worktree_get_diff", () => ({
      changed_files: [],
      porcelain_status: "",
      unified_diff: "",
    }));
    sdk.transport.onInvoke("worktree_discard", () => {
      throw new Error("the task still runs");
    });
    const { q, click } = renderInspector(sdk);

    click('[data-action="load-diff"]');
    await waitFor(() => {
      expect(q('[data-testid="worktree-diff"]')?.textContent).toBe("(empty diff)");
    });
    expect(q('[data-testid="worktree-changed-files"]')?.textContent).toBe("No changed files.");

    click('[data-action="discard-worktree"]');
    click('[data-action="confirm-action"]');
    await waitFor(() => {
      const res = q('[data-action-result="discard"]');
      expect(res?.getAttribute("data-ok")).toBe("false");
      expect(res?.textContent).toBe("Discard failed: the task still runs. The worktree was kept.");
    });
    expect(q('[data-testid="worktree-diff"]')).toBeTruthy();

    sdk.transport.onInvoke("worktree_discard", () => ({
      session_id: "sess_task_1",
      outcome: "discarded",
      commit_sha: null,
      conflicting_files: [],
      worktree_removed: true,
      message: "Discarded.",
    }));
    click('[data-action="discard-worktree"]');
    click('[data-action="confirm-action"]');
    await waitFor(() => {
      expect(q('[data-action-result="discard"]')?.getAttribute("data-ok")).toBe("true");
    });
    expect(q('[data-testid="worktree-diff"]')).toBeNull();
    expect(q('[data-testid="worktree-changed-files"]')).toBeNull();
  });

  it("disables Cancel, Merge and Discard while an action runs", async () => {
    const sdk = createTestSdk();
    let finish = (): void => {};
    sdk.transport.onInvoke(
      "session_cancel",
      () => new Promise<void>((resolve) => (finish = resolve)),
    );
    const { q, click } = renderInspector(sdk);
    const disabled = (action: string): boolean | undefined => q(`[data-action="${action}"]`)?.disabled;

    click('[data-action="cancel-session"]');
    click('[data-action="confirm-action"]');
    await waitFor(() => expect(disabled("cancel-session")).toBe(true));
    expect(disabled("merge-worktree")).toBe(true);
    expect(disabled("discard-worktree")).toBe(true);
    expect(q('[data-action="merge-worktree"]')?.textContent).toBe("Working...");

    await act(async () => finish());
    expect(disabled("cancel-session")).toBe(false);
    expect(q('[data-action="merge-worktree"]')?.textContent).toBe("Merge Worktree");
    expect(q('[data-action-result="cancel"]')?.getAttribute("data-ok")).toBe("true");
  });

  it("keeps the instruction and shows the error when a steer fails", async () => {
    const sdk = createTestSdk();
    sdk.transport.onInvoke("session_steer", () => {
      throw new Error("session is not running");
    });
    const { q, click, calls, findByText } = renderInspector(sdk);

    // An empty instruction is not sent.
    fireEvent.change(q(STEER_INPUT)!, { target: { value: "   " } });
    click('[data-action="steer-session"]');
    expect(calls("session_steer")).toHaveLength(0);

    fireEvent.change(q(STEER_INPUT)!, { target: { value: "Stop refactoring" } });
    click('[data-action="steer-session"]');
    expect(await findByText("session is not running")).toBeTruthy();
    expect(q<HTMLInputElement>(STEER_INPUT)?.value).toBe("Stop refactoring");
  });

  it("shows the error of a diff that does not load", async () => {
    const sdk = createTestSdk();
    sdk.transport.onInvoke("worktree_get_diff", () => {
      throw new Error("worktree not found");
    });
    const { q, click, findByText } = renderInspector(sdk);

    click('[data-action="load-diff"]');
    expect(await findByText("worktree not found")).toBeTruthy();
    expect(q('[data-testid="worktree-diff"]')).toBeNull();
    expect(q('[data-action="load-diff"]')?.textContent).toBe("View Diff");
  });

  it("says so when no session is given or the session is unknown", () => {
    const sdk = createTestSdk();
    const { container, q, show } = renderInspector(sdk, null);
    expect(container.textContent).toBe("Select a session to inspect.");

    show("sess_gone");
    expect(container.textContent).toBe('Session "sess_gone" not found.');
    expect(q('[data-action="cancel-session"]')).toBeNull();
  });

  it("shows no worktree controls, DAG or subagents for a session that has none", () => {
    const sdk = createTestSdk();
    const { q, queryByRole, container } = renderInspector(sdk, "sess_chat_1");
    expect(container.textContent).toContain("Main Chat");
    expect(q('[data-action="cancel-session"]')).toBeTruthy();
    expect(q(STEER_INPUT)).toBeTruthy();
    expect(q('[data-action="load-diff"]')).toBeNull();
    expect(q('[data-action="merge-worktree"]')).toBeNull();
    expect(q("[data-subagent-id]")).toBeNull();
    expect(queryByRole("img")).toBeNull();
  });

  it("starts again with a clean state for another session", async () => {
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
    click('[data-action="cancel-session"]');
    click('[data-action="confirm-action"]');
    await waitFor(() => expect(q('[data-testid="action-result"]')).toBeTruthy());
    click('[data-action="merge-worktree"]');
    expect(q("[data-confirm]")).toBeTruthy();

    show("sess_task_2");
    expect(container.textContent).toContain("Second task");
    expect(q('[data-testid="worktree-diff"]')).toBeNull();
    expect(q('[data-testid="action-result"]')).toBeNull();
    expect(q("[data-confirm]")).toBeNull();
  });

  it("renders again when the World changes", () => {
    const sdk = createTestSdk();
    const { q, container } = renderInspector(sdk);
    const snapshot = sdk.store.getSnapshot();

    act(() => sdk.store.loadSnapshot({ ...snapshot, subagents: snapshot.subagents.slice(0, 1) }));
    expect(q('[data-subagent-id="sub_root"]')).toBeTruthy();
    expect(q('[data-subagent-id="sub_child"]')).toBeNull();

    act(() => sdk.store.loadSnapshot({ ...snapshot, sessions: [] }));
    expect(container.textContent).toBe('Session "sess_task_1" not found.');
  });

  it("shows the diff and the merge and discard results of the real host", async () => {
    const sdk = createTestSdk();
    const diff = hostResult<WorktreeDiffResponse>("worktree_get_diff");
    const merged = hostResult<WorktreeMergeResponse>("worktree_merge");
    const discarded = hostResult<WorktreeMergeResponse>("worktree_discard");
    sdk.transport.onInvoke("worktree_get_diff", () => diff);
    sdk.transport.onInvoke("worktree_merge", () => merged);
    sdk.transport.onInvoke("worktree_discard", () => discarded);
    const { q, click } = renderInspector(sdk);

    click('[data-action="load-diff"]');
    await waitFor(() => {
      expect(q('[data-testid="worktree-diff"]')?.textContent).toBe(diff.unified_diff);
    });
    expect(q('[data-testid="worktree-changed-files"]')?.textContent).toContain(diff.changed_files[0]);

    click('[data-action="merge-worktree"]');
    click('[data-action="confirm-action"]');
    await waitFor(() => {
      expect(q('[data-action-result="merge"]')?.textContent).toBe(merged.message);
    });
    expect(q('[data-action-result="merge"]')?.getAttribute("data-ok")).toBe("true");

    click('[data-action="discard-worktree"]');
    click('[data-action="confirm-action"]');
    await waitFor(() => {
      expect(q('[data-action-result="discard"]')?.textContent).toBe(discarded.message);
    });
    expect(q('[data-action-result="discard"]')?.getAttribute("data-ok")).toBe("true");
  });
});
