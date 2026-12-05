import type { SkinSdkClient } from "../../ipc.js";
import type { SessionId, WorktreeActionOutcome } from "../../types.js";
import { errorMessage } from "../../utils/errors.js";

/** An inspector action that asks for confirmation first. */
export type InspectorAction = "cancel" | "merge" | "discard";

/** Result line of the last inspector action. */
export interface InspectorActionResult {
  action: InspectorAction;
  ok: boolean;
  text: string;
  /** What Core did with the worktree. Absent for `cancel`, and when the call failed. */
  outcome?: WorktreeActionOutcome;
}

export const CONFIRM_TEXT: Record<InspectorAction, { question: string; button: string }> = {
  cancel: {
    question: "Cancel this session? The agent stops; its worktree is kept.",
    button: "Yes, cancel session",
  },
  merge: {
    question: "Merge the task branch into the repository HEAD? This changes your branch.",
    button: "Yes, merge",
  },
  discard: {
    question:
      "Discard this task's work? The worktree and its branch are deleted, uncommitted changes included. Nothing is merged. This cannot be undone.",
    button: "Yes, discard",
  },
};

/** Runs `action` on the session and returns its result line. Throws when Core refuses the call. */
export async function runInspectorAction(
  client: SkinSdkClient,
  sessionId: SessionId,
  action: InspectorAction,
): Promise<InspectorActionResult> {
  switch (action) {
    case "cancel":
      await client.session_cancel({ session_id: sessionId });
      return { action, ok: true, text: "Session cancelled." };
    case "merge": {
      const res = await client.worktree_merge({ session_id: sessionId, cleanup: true });
      // A conflict or an empty branch is a result, not a success: say so plainly.
      return { action, ok: res.outcome === "merged", text: res.message, outcome: res.outcome };
    }
    case "discard": {
      const res = await client.worktree_discard({ session_id: sessionId });
      return { action, ok: res.outcome === "discarded", text: res.message, outcome: res.outcome };
    }
  }
}

/** The result line of an action whose call failed. It says what state the work is in now. */
export function failedAction(action: InspectorAction, err: unknown): InspectorActionResult {
  const reason = errorMessage(err);
  const text: Record<InspectorAction, string> = {
    cancel: `Cancel failed: ${reason}`,
    merge: `Merge failed: ${reason}. Nothing was merged; the worktree is unchanged.`,
    discard: `Discard failed: ${reason}. The worktree was kept.`,
  };
  return { action, ok: false, text: text[action] };
}
