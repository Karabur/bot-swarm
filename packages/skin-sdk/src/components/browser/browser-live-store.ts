import { useEffect, useLayoutEffect, useSyncExternalStore } from "react";
import type { SkinSdkClient } from "../../ipc.js";
import { useSkinClient } from "../../sdk-context.js";
import type { BrowserLiveFrame, BrowserLiveState, BrowserLiveTab } from "../../types.js";

/**
 * How the sandboxed browser is shown in the main window:
 * - `mini`: floating bottom-right live preview card.
 * - `expanded`: centered 70% interactive modal popup.
 * - `minimized`: compact icon above the composer on the right, with no preview stream
 *   (animated colored icon while browsing; grayed-out static icon when suspended/idle).
 */
export type BrowserViewMode = "mini" | "expanded" | "minimized";

export interface BrowserLiveStoreState {
  tabs: BrowserLiveTab[];
  selectedTabId: string | null;
  framesByTab: Record<string, BrowserLiveFrame>;
  viewMode: BrowserViewMode;
  /**
   * `true` when the user explicitly clicked the minimize button. While `true`, new browsing
   * activity stays minimized (animated colored icon) instead of auto-expanding the preview.
   */
  manuallyMinimized: boolean;
  /** Number of inline composer docks currently mounted. */
  dockCount: number;
}

const INITIAL: BrowserLiveStoreState = {
  tabs: [],
  selectedTabId: null,
  framesByTab: {},
  viewMode: "mini",
  manuallyMinimized: false,
  dockCount: 0,
};

/**
 * Shared live browser state for one `SkinSdkClient`.
 *
 * `<BrowserLiveOverlay>` connects the store to Core events (`connect()`), while
 * `<BrowserMinimizedDock>` passively reads the state and registers its inline slot so the
 * minimized icon renders above the input in normal layout flow instead of floating.
 * While minimized or suspended, the store unsubscribes from `bs://browser-live-frame` so no
 * preview stream frames are processed.
 */
export class BrowserLiveStore {
  private state: BrowserLiveStoreState = INITIAL;
  private listeners = new Set<() => void>();
  private connections = 0;
  private baseStop: (() => void) | null = null;
  private frameStop: (() => void) | null = null;
  private lastBackendActiveTabId: string | null = null;
  private wasAllSuspended = false;

  constructor(private readonly client: SkinSdkClient) {}

  getState = (): BrowserLiveStoreState => this.state;

  subscribe = (listener: () => void): (() => void) => {
    this.listeners.add(listener);
    return () => {
      this.listeners.delete(listener);
    };
  };

  /** Connects to Core live browser events while `<BrowserLiveOverlay>` is mounted. */
  connect(): () => void {
    this.connections += 1;
    if (this.connections === 1) this.startBase();
    return () => {
      this.connections = Math.max(0, this.connections - 1);
      if (this.connections === 0) this.stopAll();
    };
  }

  /** Registers an inline composer dock where the minimized icon should render. */
  registerDock(): () => void {
    this.update({ ...this.state, dockCount: this.state.dockCount + 1 });
    return () => {
      this.update({ ...this.state, dockCount: Math.max(0, this.state.dockCount - 1) });
    };
  }

  /** User explicitly minimized the preview (stays minimized on future browsing until restored). */
  minimizeByUser(): void {
    this.update({
      ...this.state,
      viewMode: "minimized",
      manuallyMinimized: true,
      framesByTab: {},
    });
    this.syncFrameSubscription();
  }

  /** User clicked the minimized icon to restore the preview (waking Chromium if suspended). */
  restoreByUser(): void {
    const activeTab =
      this.state.tabs.find((t) => t.tab_id === this.state.selectedTabId) ??
      this.state.tabs[0] ??
      null;
    const wasMinimized = this.state.viewMode === "minimized";
    this.update({
      ...this.state,
      viewMode: "mini",
      manuallyMinimized: false,
    });
    this.syncFrameSubscription();
    if (activeTab?.suspended) {
      void this.client
        .browser_live_resume({ tab_id: activeTab.tab_id })
        .then((next) => {
          if (this.connections > 0) this.applyLiveState(next);
        })
        .catch(() => {});
    } else if (wasMinimized && this.connections > 0) {
      void this.refreshFrame();
    }
  }

  /** User expanded the preview into the centered modal popup. */
  expandByUser(): void {
    const wasMinimized = this.state.viewMode === "minimized";
    this.update({
      ...this.state,
      viewMode: "expanded",
      manuallyMinimized: false,
    });
    this.syncFrameSubscription();
    if (wasMinimized && this.connections > 0) {
      void this.refreshFrame();
    }
  }

  /** Collapses the expanded modal popup back to the corner preview. */
  collapseToMini(): void {
    this.update({
      ...this.state,
      viewMode: "mini",
      manuallyMinimized: false,
    });
    this.syncFrameSubscription();
  }

  selectTab(tabId: string): void {
    if (this.state.selectedTabId === tabId) return;
    this.update({ ...this.state, selectedTabId: tabId });
  }

  updateTab(updated: BrowserLiveTab): void {
    const nextTabs = this.state.tabs.map((t) => (t.tab_id === updated.tab_id ? updated : t));
    this.update({ ...this.state, tabs: nextTabs });
  }

  applyLiveState(live: BrowserLiveState | undefined | null): void {
    if (!live || !Array.isArray(live.tabs)) return;
    if (live.tabs.length === 0) {
      this.lastBackendActiveTabId = null;
      this.wasAllSuspended = false;
      this.update({
        ...this.state,
        tabs: [],
        selectedTabId: null,
        framesByTab: {},
        viewMode: "mini",
        manuallyMinimized: false,
      });
      this.syncFrameSubscription();
      return;
    }

    const allSuspended = live.tabs.every((t) => Boolean(t.suspended));
    const backendActive = live.active_tab_id ?? live.tabs[0]?.tab_id ?? null;
    const prevSelected = this.state.selectedTabId;
    const prevSelectedTab = prevSelected
      ? live.tabs.find((t) => t.tab_id === prevSelected) ?? null
      : null;

    // Follow the backend's active tab whenever it changes (e.g. Bot opened or interacted with
    // another tab), or if the previously selected tab is gone / suspended while another tab runs.
    const backendSwitched = backendActive !== null && backendActive !== this.lastBackendActiveTabId;
    const prevSuspendedWhileActive = Boolean(prevSelectedTab?.suspended) && !allSuspended;
    const selectedTabId =
      backendSwitched || !prevSelectedTab || prevSuspendedWhileActive
        ? backendActive
        : prevSelectedTab.tab_id;
    this.lastBackendActiveTabId = backendActive;

    let viewMode = this.state.viewMode;
    if (allSuspended) {
      // Bot finished browsing and freed resources: auto-minimize to the grayed-out icon while
      // preserving `manuallyMinimized` so we know whether to auto-expand on next browsing.
      viewMode = "minimized";
    } else if (this.wasAllSuspended) {
      // Bot resumed/started new browsing: auto-expand unless the user manually minimized.
      viewMode = this.state.manuallyMinimized ? "minimized" : "mini";
    }
    const wokeFromSuspended = this.wasAllSuspended && !allSuspended;
    this.wasAllSuspended = allSuspended;

    let framesByTab = this.state.framesByTab;
    if (viewMode === "minimized" || allSuspended) {
      framesByTab = {};
    } else {
      const activeIds = new Set(live.tabs.filter((t) => !t.suspended).map((t) => t.tab_id));
      let changed = false;
      const pruned: Record<string, BrowserLiveFrame> = {};
      for (const [id, frame] of Object.entries(framesByTab)) {
        if (activeIds.has(id)) pruned[id] = frame;
        else changed = true;
      }
      if (changed) framesByTab = pruned;
    }

    const switchedSelected = selectedTabId !== prevSelected;
    this.update({
      ...this.state,
      tabs: live.tabs,
      selectedTabId,
      framesByTab,
      viewMode,
    });
    this.syncFrameSubscription();

    if (
      viewMode !== "minimized" &&
      !allSuspended &&
      selectedTabId &&
      !framesByTab[selectedTabId] &&
      (wokeFromSuspended || switchedSelected) &&
      this.connections > 0
    ) {
      void this.refreshFrame();
    }
  }

  async hydrate(): Promise<void> {
    try {
      const snap = await this.client.browser_live_state();
      if (this.connections === 0 || !snap || !Array.isArray(snap.tabs)) return;
      this.applyLiveState({ tabs: snap.tabs, active_tab_id: snap.active_tab_id });
      if (snap.initial_frame && this.state.viewMode !== "minimized") {
        this.applyFrame(snap.initial_frame);
      }
    } catch {
      // Ignore on hosts without browser support or during teardown.
    }
  }

  /** Fetches a fresh initial frame after restoring, waking, or switching to a newly active tab. */
  private async refreshFrame(): Promise<void> {
    try {
      const snap = await this.client.browser_live_state();
      if (this.connections === 0 || !snap || !Array.isArray(snap.tabs)) return;
      if (snap.initial_frame && this.state.viewMode !== "minimized") {
        this.applyFrame(snap.initial_frame);
      }
    } catch {
      // Ignore on hosts without browser support or during teardown.
    }
  }

  private applyFrame(frame: BrowserLiveFrame): void {
    if (this.state.viewMode === "minimized" || !frame?.tab_id || !frame.jpeg_b64) return;
    const nextTabs = this.state.tabs.map((t) =>
      t.tab_id === frame.tab_id
        ? {
            ...t,
            url: frame.url || t.url,
            title: frame.title || t.title,
          }
        : t,
    );
    this.update({
      ...this.state,
      tabs: nextTabs,
      framesByTab: { ...this.state.framesByTab, [frame.tab_id]: frame },
    });
  }

  private startBase(): void {
    let active = true;
    const unsubs: Array<() => void> = [];
    this.baseStop = () => {
      active = false;
      for (const u of unsubs) u();
      unsubs.length = 0;
    };

    void Promise.all([
      this.client.onBrowserLiveState((state) => {
        if (active) this.applyLiveState(state);
      }),
      this.client.onBrowserLiveExpand((ev) => {
        if (!active) return;
        const selectedTabId = ev?.tab_id ?? this.state.selectedTabId;
        this.lastBackendActiveTabId = selectedTabId;
        this.update({
          ...this.state,
          selectedTabId,
          viewMode: "expanded",
          manuallyMinimized: false,
        });
        this.syncFrameSubscription();
        void this.hydrate();
      }),
    ])
      .then(([uState, uExpand]) => {
        if (!active) {
          uState();
          uExpand();
          return;
        }
        unsubs.push(uState, uExpand);
        void this.hydrate();
      })
      .catch(() => {});

    this.syncFrameSubscription();
  }

  private syncFrameSubscription(): void {
    const allSuspended =
      this.state.tabs.length > 0 && this.state.tabs.every((t) => Boolean(t.suspended));
    const shouldStream =
      this.connections > 0 && this.state.viewMode !== "minimized" && !allSuspended;
    if (!shouldStream) {
      this.frameStop?.();
      this.frameStop = null;
      return;
    }
    if (this.frameStop) return;

    let active = true;
    let unsub: (() => void) | null = null;
    this.frameStop = () => {
      active = false;
      unsub?.();
      unsub = null;
    };

    void this.client
      .onBrowserLiveFrame((frame) => {
        if (active) this.applyFrame(frame);
      })
      .then((uFrame) => {
        if (!active) {
          uFrame();
          return;
        }
        unsub = uFrame;
      })
      .catch(() => {});
  }

  private stopAll(): void {
    this.baseStop?.();
    this.baseStop = null;
    this.frameStop?.();
    this.frameStop = null;
  }

  private update(next: BrowserLiveStoreState): void {
    this.state = next;
    for (const listener of this.listeners) listener();
  }
}

const stores = new WeakMap<SkinSdkClient, BrowserLiveStore>();

export function getBrowserLiveStore(client: SkinSdkClient): BrowserLiveStore {
  let store = stores.get(client);
  if (!store) {
    store = new BrowserLiveStore(client);
    stores.set(client, store);
  }
  return store;
}

/** Subscribes passively to the live browser store for the current client. */
export function useBrowserLiveState(): { store: BrowserLiveStore; state: BrowserLiveStoreState } {
  const client = useSkinClient();
  const store = getBrowserLiveStore(client);
  const state = useSyncExternalStore(store.subscribe, store.getState);
  return { store, state };
}

/** Connects the store to Core events for the lifetime of `<BrowserLiveOverlay>`. */
export function useBrowserLiveConnection(store: BrowserLiveStore): void {
  useEffect(() => store.connect(), [store]);
}

/** Registers an inline composer dock for the lifetime of `<BrowserMinimizedDock>`. */
export function useBrowserMinimizedDockSlot(store: BrowserLiveStore): void {
  useLayoutEffect(() => store.registerDock(), [store]);
}
