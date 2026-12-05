import { useEffect, useRef, useState, type DependencyList } from "react";
import { errorMessage } from "../utils/errors.js";

export interface LoadState<T> {
  /** The loaded value. `undefined` before the first load ends, and after a failed load. */
  data: T | undefined;
  /** The message of a failed load, or `null`. */
  error: string | null;
  loading: boolean;
  /** Loads again. `data` stays in place until the new value arrives. */
  reload: () => void;
}

/**
 * Loads a value when the component mounts and each time `deps` change. A change of `deps`
 * clears `data` first, so the component never shows the value of the previous subject.
 *
 *   const client = useSkinClient();
 *   const packages = useLoad(() => client.package_list_all(), [client]);
 *   if (packages.error) return <div className="bs-error">{packages.error}</div>;
 *   if (!packages.data) return <div className="bs-muted">Loading...</div>;
 */
export function useLoad<T>(load: () => Promise<T>, deps: DependencyList): LoadState<T> {
  const [state, setState] = useState<Omit<LoadState<T>, "reload">>({
    data: undefined,
    error: null,
    loading: true,
  });
  const [attempt, setAttempt] = useState(0);
  const lastAttempt = useRef(attempt);

  useEffect(() => {
    const isReload = lastAttempt.current !== attempt;
    lastAttempt.current = attempt;
    let cancelled = false;
    setState((prev) => ({ data: isReload ? prev.data : undefined, error: null, loading: true }));
    load().then(
      (data) => {
        if (!cancelled) setState({ data, error: null, loading: false });
      },
      (err: unknown) => {
        if (!cancelled) setState({ data: undefined, error: errorMessage(err), loading: false });
      },
    );
    return () => {
      cancelled = true;
    };
    // `load` is a new function on each render; `deps` say when to run it again.
  }, [...deps, attempt]);

  return { ...state, reload: () => setAttempt((n) => n + 1) };
}
