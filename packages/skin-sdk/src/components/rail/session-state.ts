import type { SessionState } from "../../types.js";

/** True for a session that ended: completed, failed or cancelled. */
export function isFinished(state: SessionState): boolean {
  return state === "completed" || state === "failed" || state === "cancelled";
}

/** True for a session that is in the queue, at work, or waits for the user. */
export function isRunning(state: SessionState): boolean {
  return (
    state === "queued" || state === "thinking" || state === "acting" || state === "waiting_input"
  );
}
