import { useCallback, useRef, useState, useSyncExternalStore } from "react";
import { useOptionalSkinClient } from "../sdk-context.js";
import { getUiStateStore, type UiStateSetOptions } from "../ui-state.js";

export type StoredStateOptions = UiStateSetOptions;

function readFallback<T>(key: string, initial: T): T {
  if (typeof localStorage === "undefined") return initial;
  try {
    const text = localStorage.getItem(key);
    return text === null ? initial : (JSON.parse(text) as T);
  } catch {
    return initial;
  }
}

const NOOP_UNSUB = (): void => {};

/**
 * State that the app remembers after a restart: backed by Core (`<home>/ui-state.json`) when
 * inside `<SkinProvider>`, with `localStorage` as a synchronous warm cache. Without either it
 * behaves as normal React state.
 */
export function useStoredState<T>(
  key: string,
  initial: T,
  options?: StoredStateOptions,
): [T, (next: T | ((prev: T) => T)) => void] {
  const client = useOptionalSkinClient();
  const uiState = client ? getUiStateStore(client) : null;
  const initialRef = useRef(initial);
  const optionsRef = useRef(options);
  optionsRef.current = options;

  const [localValue, setLocalValue] = useState<T>(() =>
    uiState ? initial : readFallback(key, initial),
  );

  const subscribe = useCallback(
    (listener: () => void) => (uiState ? uiState.subscribe(key, listener) : NOOP_UNSUB),
    [uiState, key],
  );
  const getSnapshot = useCallback(
    () => (uiState ? uiState.get(key, initialRef.current) : initialRef.current),
    [uiState, key],
  );
  const syncedValue = useSyncExternalStore(subscribe, getSnapshot, getSnapshot);

  const value = uiState ? syncedValue : localValue;

  const store = useCallback(
    (next: T | ((prev: T) => T)): void => {
      if (uiState) {
        const current = uiState.get(key, initialRef.current);
        const resolved = typeof next === "function" ? (next as (prev: T) => T)(current) : next;
        uiState.set(key, resolved, optionsRef.current);
        return;
      }
      setLocalValue((prev) => {
        const resolved = typeof next === "function" ? (next as (prev: T) => T)(prev) : next;
        if (typeof localStorage !== "undefined") {
          try {
            localStorage.setItem(key, JSON.stringify(resolved));
          } catch {
            // No storage: the state lives until the app closes.
          }
        }
        return resolved;
      });
    },
    [uiState, key],
  );

  return [value, store];
}
