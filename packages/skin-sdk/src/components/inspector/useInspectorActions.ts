import { useState } from "react";
import { useSkinClient } from "../../sdk-context.js";
import type { SessionId } from "../../types.js";
import { errorMessage } from "../../utils/errors.js";
import {
  failedAction,
  runInspectorAction,
  type InspectorAction,
  type InspectorActionResult,
} from "./inspector-actions.js";
import { useWorktreeDiff, type WorktreeDiff } from "./useWorktreeDiff.js";

export interface InspectorActions {
  /** True while a steer, cancel, merge or discard call runs. */
  busy: boolean;
  /** Action waiting for the user's confirmation. */
  pendingConfirm: InspectorAction | null;
  /** Result of the last confirmed action. A new request clears it. */
  result: InspectorActionResult | null;
  /** The message of a failed steer or diff load, or `null`. */
  error: string | null;
  diff: WorktreeDiff;
  /** Sends a live instruction to the session. Resolves to `false` when the call failed. */
  steer: (instruction: string) => Promise<boolean>;
  /** Asks for confirmation before `action` runs (see `confirmPending`). */
  requestAction: (action: InspectorAction) => void;
  dismissConfirm: () => void;
  /** Runs the action that waits for confirmation. */
  confirmPending: () => Promise<void>;
}

/** The state of the inspector's controls for one session: steer, cancel, diff, merge, discard. */
export function useInspectorActions(sessionId: SessionId): InspectorActions {
  const client = useSkinClient();
  const diff = useWorktreeDiff(sessionId);
  const [busy, setBusy] = useState(false);
  const [pendingConfirm, setPendingConfirm] = useState<InspectorAction | null>(null);
  const [result, setResult] = useState<InspectorActionResult | null>(null);
  const [steerError, setSteerError] = useState<string | null>(null);

  async function steer(instruction: string): Promise<boolean> {
    setBusy(true);
    setSteerError(null);
    try {
      await client.session_steer({ session_id: sessionId, instruction });
      return true;
    } catch (err) {
      setSteerError(errorMessage(err));
      return false;
    } finally {
      setBusy(false);
    }
  }

  function requestAction(action: InspectorAction): void {
    if (busy) return;
    setPendingConfirm(action);
    setResult(null);
  }

  async function confirmPending(): Promise<void> {
    const action = pendingConfirm;
    setPendingConfirm(null);
    if (!action) return;
    setBusy(true);
    setSteerError(null);
    try {
      setResult(await runInspectorAction(client, sessionId, action));
      // The loaded diff shows a worktree that a discard deletes.
      if (action === "discard") diff.clear();
    } catch (err) {
      setResult(failedAction(action, err));
    } finally {
      setBusy(false);
    }
  }

  return {
    busy,
    pendingConfirm,
    result,
    error: steerError ?? diff.error,
    diff,
    steer,
    requestAction,
    dismissConfirm: () => setPendingConfirm(null),
    confirmPending,
  };
}
