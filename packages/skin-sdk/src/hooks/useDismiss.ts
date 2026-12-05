import { useEffect, useRef, type RefObject } from "react";

/**
 * Closes a menu or popover the usual ways: while `active`, a pointer press outside the
 * `inside` elements and the Escape key call `onDismiss`. Escape stops there, so it does not
 * also close what the menu is in (a drawer, for example).
 *
 *   const menuRef = useRef<HTMLDivElement>(null);
 *   useDismiss(open, [menuRef, buttonRef], () => setOpen(false));
 */
export function useDismiss(
  active: boolean,
  inside: ReadonlyArray<RefObject<Element | null>>,
  onDismiss: () => void,
): void {
  // The listeners stay in place across renders and call what the latest render gave.
  const latest = useRef({ inside, onDismiss });
  useEffect(() => {
    latest.current = { inside, onDismiss };
  });

  useEffect(() => {
    if (!active) return;
    const onPointerDown = (ev: Event): void => {
      const path = ev.composedPath();
      const pressedInside = latest.current.inside.some(
        (ref) => ref.current !== null && path.includes(ref.current),
      );
      if (!pressedInside) latest.current.onDismiss();
    };
    const onKeyDown = (ev: KeyboardEvent): void => {
      if (ev.key !== "Escape") return;
      ev.preventDefault();
      ev.stopPropagation();
      latest.current.onDismiss();
    };
    // In the capture phase: a handler below that stops the event cannot keep the menu open.
    document.addEventListener("pointerdown", onPointerDown, true);
    document.addEventListener("keydown", onKeyDown, true);
    return () => {
      document.removeEventListener("pointerdown", onPointerDown, true);
      document.removeEventListener("keydown", onKeyDown, true);
    };
  }, [active]);
}
