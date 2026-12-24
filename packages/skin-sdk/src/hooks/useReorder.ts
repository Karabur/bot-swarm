import { useEffect, useRef, useState, type KeyboardEvent, type MouseEvent, type PointerEvent } from "react";

/** A press becomes a drag after this many pixels, so a click with a small movement stays a click. */
const DRAG_START_PX = 5;

export interface Reorder {
  /** The attributes and handlers of the element of the entry `id`. */
  entryProps: (id: string) => {
    "data-reorder-id": string;
    "data-dragging": boolean | undefined;
    /** Where the dragged entry goes: a line shows on this side of the entry. */
    "data-drop": "before" | "after" | undefined;
    onClickCapture: (ev: MouseEvent) => void;
  };
  /** The attributes and handlers of the row that the user drags, or moves with ⌥↑ and ⌥↓. */
  rowProps: (id: string) => {
    "aria-keyshortcuts": string;
    onPointerDown: (ev: PointerEvent<HTMLElement>) => void;
    onKeyDown: (ev: KeyboardEvent<HTMLElement>) => void;
  };
}

/**
 * The user puts the entries `ids` of a vertical list in their own order: drag a row, or press
 * ⌥↑ or ⌥↓ on it. `onReorder` gets the new order. Esc stops a drag. Nothing moves until the
 * user lets go: a line shows where the entry goes.
 */
export function useReorder(ids: string[], onReorder: (ids: string[]) => void): Reorder {
  const [drag, setDrag] = useState<{ id: string; to: number } | null>(null);
  const stopDrag = useRef<(() => void) | null>(null);
  /** The click that ends a drag must not open the row. */
  const dragged = useRef(false);
  const latest = useRef({ ids, onReorder });
  latest.current = { ids, onReorder };
  useEffect(() => () => stopDrag.current?.(), []);

  /** Puts `id` before the entry that is now at `to` (`ids.length`: at the end). */
  function move(id: string, to: number): void {
    const now = latest.current.ids;
    const from = now.indexOf(id);
    if (from < 0 || to === from || to === from + 1) return;
    const rest = now.filter((other) => other !== id);
    rest.splice(to > from ? to - 1 : to, 0, id);
    latest.current.onReorder(rest);
  }

  function onPointerDown(id: string, ev: PointerEvent<HTMLElement>): void {
    if (ev.button !== 0 || ev.pointerType === "touch" || latest.current.ids.length < 2) return;
    const list = ev.currentTarget.closest("[data-reorder-id]")?.parentElement;
    if (!list) return;
    const startY = ev.clientY;
    let to: number | null = null;

    const onMove = (at: globalThis.PointerEvent): void => {
      if (to === null && Math.abs(at.clientY - startY) < DRAG_START_PX) return;
      const entries = latest.current.ids.map((other) =>
        list.querySelector(`[data-reorder-id="${CSS.escape(other)}"]`)?.getBoundingClientRect(),
      );
      to = entries.filter((box) => box && at.clientY > box.top + box.height / 2).length;
      dragged.current = true;
      setDrag({ id, to });
    };
    const end = (): void => {
      window.removeEventListener("pointermove", onMove);
      window.removeEventListener("pointerup", onUp);
      window.removeEventListener("pointercancel", cancel);
      window.removeEventListener("keydown", onKey, true);
      stopDrag.current = null;
      setDrag(null);
    };
    // The click event of this press comes before the timer.
    const allowClicks = (): void => void setTimeout(() => (dragged.current = false));
    const cancel = (): void => {
      end();
      allowClicks();
    };
    const onUp = (): void => {
      cancel();
      if (to !== null) move(id, to);
    };
    const onKey = (key: globalThis.KeyboardEvent): void => {
      if (key.key !== "Escape" || to === null) return;
      key.preventDefault();
      key.stopPropagation();
      end();
      // The button is still down: its click must not open the row.
      window.addEventListener("pointerup", allowClicks, { once: true });
    };
    window.addEventListener("pointermove", onMove);
    window.addEventListener("pointerup", onUp);
    window.addEventListener("pointercancel", cancel);
    window.addEventListener("keydown", onKey, true);
    stopDrag.current = end;
  }

  function onKeyDown(id: string, ev: KeyboardEvent<HTMLElement>): void {
    if (!ev.altKey || ev.metaKey || ev.ctrlKey || (ev.key !== "ArrowUp" && ev.key !== "ArrowDown")) return;
    ev.preventDefault();
    const from = ids.indexOf(id);
    const to = ev.key === "ArrowUp" ? from - 1 : from + 2;
    if (to >= 0 && to <= ids.length) move(id, to);
  }

  return {
    entryProps: (id) => {
      const index = ids.indexOf(id);
      const drop =
        drag?.to === index ? "before" : drag?.to === ids.length && index === ids.length - 1 ? "after" : undefined;
      return {
        "data-reorder-id": id,
        "data-dragging": drag?.id === id || undefined,
        "data-drop": drop,
        onClickCapture: (ev) => {
          if (!dragged.current) return;
          ev.preventDefault();
          ev.stopPropagation();
        },
      };
    },
    rowProps: (id) => ({
      "aria-keyshortcuts": "Alt+ArrowUp Alt+ArrowDown",
      onPointerDown: (ev) => onPointerDown(id, ev),
      onKeyDown: (ev) => onKeyDown(id, ev),
    }),
  };
}
