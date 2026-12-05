import { useEffect, useState } from "react";
import { useSkinClient } from "../../sdk-context.js";
import type { SessionId, WorktreeDiffResponse } from "../../types.js";
import { errorMessage } from "../../utils/errors.js";

interface DiffState {
  /** The last diff that loaded, or `null`. It stays in place while a new one loads. */
  data: WorktreeDiffResponse | null;
  /** The message of a failed load, or `null`. */
  error: string | null;
  loading: boolean;
}

export interface WorktreeDiff extends DiffState {
  /** Loads the diff, or loads it again. */
  load: () => void;
  /** Forgets the loaded diff. */
  clear: () => void;
}

const EMPTY: DiffState = { data: null, error: null, loading: false };

/**
 * The worktree diff of a session. Nothing loads until `load()` is called. The hook keeps its
 * diff when `sessionId` changes, so mount the caller again (with a `key`) for a new session.
 */
export function useWorktreeDiff(sessionId: SessionId): WorktreeDiff {
  const client = useSkinClient();
  // 0 while no diff is wanted; each `load()` adds one.
  const [request, setRequest] = useState(0);
  const [state, setState] = useState(EMPTY);

  useEffect(() => {
    if (request === 0) return;
    let cancelled = false;
    setState((prev) => ({ ...prev, error: null, loading: true }));
    client.worktree_get_diff({ session_id: sessionId }).then(
      (data) => {
        if (!cancelled) setState({ data, error: null, loading: false });
      },
      (err: unknown) => {
        if (!cancelled) setState((prev) => ({ ...prev, error: errorMessage(err), loading: false }));
      },
    );
    return () => {
      cancelled = true;
    };
  }, [client, sessionId, request]);

  return {
    ...state,
    load: () => setRequest((n) => n + 1),
    clear: () => {
      // Request 0 also drops the answer of a load that still runs.
      setRequest(0);
      setState(EMPTY);
    },
  };
}
