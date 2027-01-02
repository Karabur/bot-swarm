import type { SkinSdkClient } from "./ipc.js";

export interface UiStateSetOptions {
  /** Coalesce host IPC writes over this window (ms). Default: 0 (next microtask). */
  debounceMs?: number;
}

function readLocalStorage(key: string): { found: true; value: unknown } | { found: false } {
  if (typeof localStorage === "undefined") return { found: false };
  try {
    const raw = localStorage.getItem(key);
    if (raw === null) return { found: false };
    return { found: true, value: JSON.parse(raw) as unknown };
  } catch {
    return { found: false };
  }
}

function writeLocalStorage(key: string, value: unknown): void {
  if (typeof localStorage === "undefined") return;
  try {
    localStorage.setItem(key, JSON.stringify(value));
  } catch {
    // Storage full or unavailable; host persistence still holds the state.
  }
}

function removeLocalStorage(key: string): void {
  if (typeof localStorage === "undefined") return;
  try {
    localStorage.removeItem(key);
  } catch {
    // Ignore storage errors.
  }
}

/**
 * Reactive UI state store backed by Core (`ui_state_get` / `ui_state_set` -> `<home>/ui-state.json`)
 * with `localStorage` as a synchronous warm cache.
 *
 * Updates apply immediately in memory, mirror to `localStorage`, and persist to Core so state
 * survives restarts even when WKWebView resets custom-scheme storage. Pending debounced writes
 * flush automatically on `pointerup`, `blur`, `visibilitychange`, `pagehide`, `beforeunload`,
 * and Core's `bs://ui-state-flush` shutdown event.
 */
export class UiStateStore {
  private readonly client: SkinSdkClient;
  private readonly values = new Map<string, unknown>();
  private readonly removed = new Set<string>();
  private readonly localWrites = new Set<string>();
  private readonly listeners = new Map<string, Set<() => void>>();
  private readonly pendingEntries = new Map<string, unknown>();
  private readonly pendingRemovals = new Set<string>();
  private timer: ReturnType<typeof setTimeout> | null = null;
  private microtaskScheduled = false;

  constructor(client: SkinSdkClient) {
    this.client = client;
  }

  /**
   * Returns the stored value for `key`, or `fallback` when absent. Stable across repeated calls
   * with the same `fallback` reference so React's `useSyncExternalStore` does not loop.
   */
  get<T>(key: string, fallback: T): T {
    if (this.values.has(key)) {
      return this.values.get(key) as T;
    }
    if (!this.removed.has(key)) {
      const cached = readLocalStorage(key);
      if (cached.found) {
        this.values.set(key, cached.value);
        return cached.value as T;
      }
    }
    return fallback;
  }

  /** Updates `key` immediately in memory and `localStorage`, and schedules a Core IPC save. */
  set<T>(key: string, value: T, options?: UiStateSetOptions): void {
    const prev = this.values.get(key);
    const had = this.values.has(key);
    this.removed.delete(key);
    this.localWrites.add(key);
    this.values.set(key, value);
    writeLocalStorage(key, value);
    this.pendingRemovals.delete(key);
    this.pendingEntries.set(key, value);
    if (!had || !Object.is(prev, value)) {
      this.notify(key);
    }
    this.scheduleFlush(options?.debounceMs ?? 0);
  }

  /** Removes `key` from memory, `localStorage`, and Core storage. */
  remove(key: string): void {
    const had = this.values.has(key);
    this.values.delete(key);
    this.removed.add(key);
    this.localWrites.add(key);
    removeLocalStorage(key);
    this.pendingEntries.delete(key);
    this.pendingRemovals.add(key);
    if (had) {
      this.notify(key);
    }
    this.scheduleFlush(0);
  }

  /** Subscribes to changes of `key`. Returns an unsubscribe function. */
  subscribe(key: string, listener: () => void): () => void {
    let set = this.listeners.get(key);
    if (!set) {
      set = new Set();
      this.listeners.set(key, set);
    }
    set.add(listener);
    return () => {
      set?.delete(listener);
      if (set?.size === 0) {
        this.listeners.delete(key);
      }
    };
  }

  /** Loads stored UI state from Core and updates any keys not modified locally since startup. */
  async hydrate(): Promise<void> {
    let data: Record<string, unknown> | undefined;
    try {
      data = await this.client.ui_state_get();
    } catch {
      return;
    }
    if (!data || typeof data !== "object" || Array.isArray(data)) {
      return;
    }
    const changed: string[] = [];
    for (const [key, value] of Object.entries(data)) {
      if (this.localWrites.has(key)) continue;
      this.removed.delete(key);
      this.values.set(key, value);
      writeLocalStorage(key, value);
      changed.push(key);
    }
    for (const key of changed) {
      this.notify(key);
    }
  }

  /** Sends all pending updates to Core immediately. */
  async flush(): Promise<void> {
    if (this.timer !== null) {
      clearTimeout(this.timer);
      this.timer = null;
    }
    this.microtaskScheduled = false;
    if (this.pendingEntries.size === 0 && this.pendingRemovals.size === 0) {
      return;
    }
    const entries: Record<string, unknown> = Object.fromEntries(this.pendingEntries);
    const remove = this.pendingRemovals.size > 0 ? Array.from(this.pendingRemovals) : null;
    this.pendingEntries.clear();
    this.pendingRemovals.clear();
    try {
      await this.client.ui_state_set({ entries, remove });
    } catch {
      // Ignore IPC failures in previews/tests or older hosts.
    }
  }

  /**
   * Attaches lifecycle listeners that flush pending writes before the window closes, hides, or
   * exits. Returns a cleanup function.
   */
  async connect(): Promise<() => void> {
    const flushNow = (): void => {
      void this.flush();
    };
    const onVisibility = (): void => {
      if (typeof document !== "undefined" && document.visibilityState === "hidden") {
        void this.flush();
      }
    };
    const cleanups: Array<() => void> = [];
    if (typeof window !== "undefined") {
      window.addEventListener("pagehide", flushNow);
      window.addEventListener("beforeunload", flushNow);
      window.addEventListener("blur", flushNow);
      window.addEventListener("pointerup", flushNow);
      cleanups.push(() => {
        window.removeEventListener("pagehide", flushNow);
        window.removeEventListener("beforeunload", flushNow);
        window.removeEventListener("blur", flushNow);
        window.removeEventListener("pointerup", flushNow);
      });
    }
    if (typeof document !== "undefined") {
      document.addEventListener("visibilitychange", onVisibility);
      cleanups.push(() => {
        document.removeEventListener("visibilitychange", onVisibility);
      });
    }
    const unsubEvent = await this.client.onUiStateFlush(flushNow).catch(() => () => {});
    cleanups.push(unsubEvent);
    return () => {
      for (const cleanup of cleanups) {
        cleanup();
      }
    };
  }

  private scheduleFlush(debounceMs: number): void {
    if (debounceMs <= 0) {
      if (this.timer !== null) {
        clearTimeout(this.timer);
        this.timer = null;
      }
      if (!this.microtaskScheduled) {
        this.microtaskScheduled = true;
        queueMicrotask(() => {
          if (this.microtaskScheduled) {
            void this.flush();
          }
        });
      }
      return;
    }
    if (this.microtaskScheduled) return;
    if (this.timer !== null) {
      clearTimeout(this.timer);
    }
    this.timer = setTimeout(() => {
      this.timer = null;
      void this.flush();
    }, debounceMs);
  }

  private notify(key: string): void {
    const set = this.listeners.get(key);
    if (!set) return;
    for (const listener of set) {
      listener();
    }
  }
}

const storesByClient = new WeakMap<SkinSdkClient, UiStateStore>();

/** Returns the `UiStateStore` associated with `client` (one per client instance). */
export function getUiStateStore(client: SkinSdkClient): UiStateStore {
  let store = storesByClient.get(client);
  if (!store) {
    store = new UiStateStore(client);
    storesByClient.set(client, store);
  }
  return store;
}
