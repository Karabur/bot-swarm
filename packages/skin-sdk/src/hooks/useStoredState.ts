import { useState } from "react";

function read<T>(key: string, initial: T): T {
  try {
    const text = localStorage.getItem(key);
    return text === null ? initial : (JSON.parse(text) as T);
  } catch {
    return initial;
  }
}

/**
 * State that the app remembers after a restart, as JSON in `localStorage`. Without a working
 * storage it is normal state.
 */
export function useStoredState<T>(key: string, initial: T): [T, (next: T) => void] {
  const [value, setValue] = useState(() => read(key, initial));
  const store = (next: T): void => {
    setValue(next);
    try {
      localStorage.setItem(key, JSON.stringify(next));
    } catch {
      // No storage: the state lives until the app closes.
    }
  };
  return [value, store];
}
