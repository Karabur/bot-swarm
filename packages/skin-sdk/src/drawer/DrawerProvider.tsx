import {
  createContext,
  useCallback,
  useContext,
  useMemo,
  useRef,
  useState,
  type ReactNode,
} from "react";
import { DrawerDialog } from "./DrawerDialog.js";
import { DrawerPanel } from "./DrawerPanel.js";
import type { DrawerRequest } from "./drawer-request.js";

export interface DrawerApi {
  /** What the drawer shows now, or `null` when it is closed. */
  current: DrawerRequest | null;
  /**
   * Opens a panel in the drawer, in place of the open one. When the open panel holds unsaved
   * edits, the drawer asks the user first.
   */
  open: (request: DrawerRequest) => void;
  /** Closes the drawer. When the open panel holds unsaved edits, the drawer asks first. */
  close: () => void;
}

const DrawerContext = createContext<DrawerApi | null>(null);

/** Opens SDK panels (chat, inspector, editors) in a modal drawer over the skin. */
export function useDrawer(): DrawerApi {
  const drawer = useContext(DrawerContext);
  if (!drawer) throw new Error("useDrawer() must be inside <DrawerProvider> (see mountSkin).");
  return drawer;
}

/** What the user asked for while the open panel holds unsaved edits. */
type Pending = { next: DrawerRequest | null };

/** Holds the drawer of a skin and renders it after `children`. */
export function DrawerProvider({ children }: { children: ReactNode }): ReactNode {
  // `id` grows with each opened panel, so a panel never keeps the state of the one before.
  const [shown, setShown] = useState<{ request: DrawerRequest; id: number } | null>(null);
  const [pending, setPending] = useState<Pending | null>(null);
  const dirty = useRef(false);
  const lastId = useRef(0);

  const show = useCallback((next: DrawerRequest | null): void => {
    dirty.current = false;
    lastId.current += 1;
    setPending(null);
    setShown(next ? { request: next, id: lastId.current } : null);
  }, []);

  /** Shows `next` now, or after the user agrees to drop the unsaved edits. */
  const guarded = useCallback(
    (next: DrawerRequest | null): void => {
      if (dirty.current) setPending({ next });
      else show(next);
    },
    [show],
  );

  const current = shown?.request ?? null;
  const api = useMemo<DrawerApi>(
    () => ({ current, open: guarded, close: () => guarded(null) }),
    [current, guarded],
  );
  const setDirty = useCallback((value: boolean): void => {
    dirty.current = value;
  }, []);
  const forceClose = useCallback(() => show(null), [show]);

  return (
    <DrawerContext.Provider value={api}>
      {children}
      {shown && (
        <DrawerDialog
          request={shown.request}
          askDiscard={pending !== null}
          onDiscard={() => show(pending?.next ?? null)}
          onKeepEditing={() => setPending(null)}
          onClose={api.close}
        >
          <DrawerPanel
            key={shown.id}
            request={shown.request}
            onDirtyChange={setDirty}
            onDone={forceClose}
          />
        </DrawerDialog>
      )}
    </DrawerContext.Provider>
  );
}
