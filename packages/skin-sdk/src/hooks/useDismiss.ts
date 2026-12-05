import { useEffect, useEffectEvent, type RefObject } from "react";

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
  const onPointerDown = useEffectEvent((ev: Event): void => {
    const path = ev.composedPath();
    const pressedInside = inside.some((ref) => ref.current !== null && path.includes(ref.current));
    if (!pressedInside) onDismiss();
  });
  const onKeyDown = useEffectEvent((ev: KeyboardEvent): void => {
    if (ev.key !== "Escape") return;
    ev.preventDefault();
    ev.stopPropagation();
    onDismiss();
  });

  useEffect(() => {
    if (!active) return;
    // In the capture phase: a handler below that stops the event cannot keep the menu open.
    document.addEventListener("pointerdown", onPointerDown, true);
    document.addEventListener("keydown", onKeyDown, true);
    return () => {
      document.removeEventListener("pointerdown", onPointerDown, true);
      document.removeEventListener("keydown", onKeyDown, true);
    };
  }, [active]);
}
