import { useEffect, useReducer, type Dispatch } from "react";
import type { ProjectManifestView } from "../../ipc.js";
import { useSkinClient } from "../../sdk-context.js";
import type { ContextMountSpec, ProjectId } from "../../types.js";
import { errorMessage } from "../../utils/errors.js";
import { mergeMounts } from "./mounts.js";

export interface ContextMountsState {
  /** The mounts in the editor: the stored ones, then the ones the user added. */
  mounts: ContextMountSpec[];
  /**
   * The stored manifest of the Project (review-3 U6). `null` before the load ends and for a
   * Project the host lacks.
   */
  stored: ProjectManifestView | null;
  loading: boolean;
  /** Why the last load failed, or `null`. */
  loadError: string | null;
  /** Goes up by one to load again after a failed load. */
  attempt: number;
}

export type ContextMountsAction =
  | { type: "add"; mount: ContextMountSpec }
  | { type: "remove"; index: number }
  | { type: "retryLoad" }
  | { type: "loaded"; view: ProjectManifestView | null }
  | { type: "loadFailed"; error: string };

function reduce(state: ContextMountsState, action: ContextMountsAction): ContextMountsState {
  switch (action.type) {
    case "add":
      return { ...state, mounts: [...state.mounts, action.mount] };
    case "remove":
      return { ...state, mounts: state.mounts.filter((_, index) => index !== action.index) };
    case "retryLoad":
      return { ...state, loading: true, attempt: state.attempt + 1 };
    case "loaded":
      return {
        ...state,
        stored: action.view,
        loading: false,
        loadError: null,
        // Mounts added before the load finished are kept after the stored ones.
        mounts: mergeMounts(action.view?.manifest.context ?? [], state.mounts),
      };
    case "loadFailed":
      return { ...state, loading: false, loadError: action.error };
  }
}

/**
 * The mounts of one Project: loads the stored ones once, and again after each `retryLoad`.
 * The state belongs to the `projectId` of the first render, so give the component that calls
 * this hook a `key` of the Project.
 */
export function useContextMounts(
  projectId: ProjectId | null | undefined,
): [ContextMountsState, Dispatch<ContextMountsAction>] {
  const client = useSkinClient();
  const [state, dispatch] = useReducer(reduce, {
    mounts: [],
    stored: null,
    loading: Boolean(projectId),
    loadError: null,
    attempt: 0,
  });

  useEffect(() => {
    if (!projectId) return;
    let cancelled = false;
    client.project_read_manifest({ project_id: projectId }).then(
      (view) => {
        if (!cancelled) dispatch({ type: "loaded", view: view ?? null });
      },
      (err: unknown) => {
        if (!cancelled) dispatch({ type: "loadFailed", error: errorMessage(err) });
      },
    );
    return () => {
      cancelled = true;
    };
  }, [client, projectId, state.attempt]);

  return [state, dispatch];
}
