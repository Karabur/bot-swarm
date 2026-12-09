import { useSyncExternalStore } from "react";
import type { SkinSdkClient } from "../../ipc.js";
import { useSkinClient } from "../../sdk-context.js";
import type { ApprovalSlotSubject, ApprovalsState, WaitingApproval } from "../../types.js";

const EMPTY: ApprovalsState = { waiting: [], slot: null };

/** The approvals state of one client: read once, then kept current by Core's event. */
class ApprovalsStore {
  private state = EMPTY;
  private listeners = new Set<() => void>();
  private stop: (() => void) | null = null;

  constructor(private readonly client: SkinSdkClient) {}

  getState = (): ApprovalsState => this.state;

  subscribe = (listener: () => void): (() => void) => {
    this.listeners.add(listener);
    if (this.listeners.size === 1) this.start();
    return () => {
      this.listeners.delete(listener);
      if (this.listeners.size === 0) {
        this.stop?.();
        this.stop = null;
      }
    };
  };

  private set(state: ApprovalsState | undefined): void {
    // A host without approvals (an old host, a preview) answers nothing: the state stays empty.
    if (!state || !Array.isArray(state.waiting)) return;
    this.state = state;
    for (const listener of this.listeners) listener();
  }

  private start(): void {
    let stopped = false;
    this.stop = () => {
      stopped = true;
    };
    void this.client
      .onApprovals((state) => this.set(state))
      .then((unlisten) => {
        if (stopped) unlisten();
        else this.stop = unlisten;
      })
      .catch(() => {});
    void this.client
      .approvals_state()
      .then((state) => {
        if (!stopped && this.state === EMPTY) this.set(state);
      })
      .catch(() => {});
  }
}

const stores = new WeakMap<SkinSdkClient, ApprovalsStore>();

/**
 * What waits for the user's decision, and the height of the open approval slot. Use it for
 * badges: a skin shows that something waits, never the item itself.
 */
export function useApprovals(): ApprovalsState {
  const client = useSkinClient();
  let store = stores.get(client);
  if (!store) {
    store = new ApprovalsStore(client);
    stores.set(client, store);
  }
  return useSyncExternalStore(store.subscribe, store.getState);
}

/**
 * Whether Core shows `item` in a slot with `subject`. The same rule as in Core: an item of a
 * Bot belongs to the chat of that Bot; an item of a Project with no Bot belongs to every chat
 * of that Project; an item with neither belongs to the Packages view.
 */
export function approvalBelongsTo(item: WaitingApproval, subject: ApprovalSlotSubject): boolean {
  if (item.bot_id) {
    return (
      subject.bot_id === item.bot_id &&
      (!item.project_id || !subject.project_id || subject.project_id === item.project_id)
    );
  }
  if (item.project_id) return subject.project_id === item.project_id;
  return subject.packages === true;
}

/** How many approvals wait in the context `subject`. */
export function countWaitingApprovals(state: ApprovalsState, subject: ApprovalSlotSubject): number {
  return state.waiting.filter((item) => approvalBelongsTo(item, subject)).length;
}
