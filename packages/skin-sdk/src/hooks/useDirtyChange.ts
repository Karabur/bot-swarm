import { useEffect, useRef } from "react";

/**
 * Tells the parent when a form starts or stops holding unsaved input. `onDirtyChange` runs
 * only when `dirty` changes. A new form is clean, so there is no call on mount.
 */
export function useDirtyChange(dirty: boolean, onDirtyChange?: (dirty: boolean) => void): void {
  const reported = useRef(false);
  useEffect(() => {
    if (dirty === reported.current) return;
    reported.current = dirty;
    onDirtyChange?.(dirty);
  }, [dirty, onDirtyChange]);
}
