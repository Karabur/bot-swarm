import { useState } from "react";
import type { SkinSdkClient } from "../../ipc.js";
import { useSkinClient } from "../../sdk-context.js";
import type { SessionId } from "../../types.js";
import { errorMessage } from "../../utils/errors.js";

export type RailAction = "stop" | "merge";

interface RailActionResult {
  ok: boolean;
  text: string;
}

/** State of the inline Stop / Merge action of one session. */
export interface RailActionState {
  /** First click arms the action; the second click runs it. */
  confirming?: RailAction;
  busy?: RailAction;
  result?: RailActionResult;
}

export interface RailActions {
  stateOf: (sessionId: SessionId) => RailActionState;
  /** Arms `action` on the first click and runs it on the second. */
  trigger: (sessionId: SessionId, action: RailAction) => Promise<void>;
}

const IDLE: RailActionState = {};

async function runRailAction(
  client: SkinSdkClient,
  sessionId: SessionId,
  action: RailAction,
): Promise<RailActionResult> {
  if (action === "stop") {
    await client.session_cancel({ session_id: sessionId });
    return { ok: true, text: "Stopped." };
  }
  const res = await client.worktree_merge({ session_id: sessionId, cleanup: true });
  return { ok: res.outcome === "merged", text: res.message };
}

/**
 * The inline Stop / Merge actions of the rail, one state per session. The rail holds the
 * state, not the card: a card that moves to the finished group keeps its result.
 */
export function useRailActions(): RailActions {
  const client = useSkinClient();
  const [states, setStates] = useState<Record<SessionId, RailActionState | undefined>>({});

  const stateOf = (sessionId: SessionId): RailActionState => states[sessionId] ?? IDLE;
  const setState = (sessionId: SessionId, state: RailActionState): void =>
    setStates((prev) => ({ ...prev, [sessionId]: state }));

  async function trigger(sessionId: SessionId, action: RailAction): Promise<void> {
    const current = stateOf(sessionId);
    if (current.busy) return;
    if (current.confirming !== action) {
      setState(sessionId, { confirming: action });
      return;
    }
    setState(sessionId, { busy: action });
    try {
      setState(sessionId, { result: await runRailAction(client, sessionId, action) });
    } catch (err) {
      const verb = action === "stop" ? "Stop" : "Merge";
      setState(sessionId, { result: { ok: false, text: `${verb} failed: ${errorMessage(err)}` } });
    }
  }

  return { stateOf, trigger };
}
