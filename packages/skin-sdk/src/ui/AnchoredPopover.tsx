import { useLayoutEffect, useRef, useState, type ReactNode, type RefObject } from "react";
import { createPortal } from "react-dom";
import { useDismiss } from "../hooks/useDismiss.js";

interface Place {
  left: number;
  top: number;
}

const GAP = 6;
const MARGIN = 8;

/** Right of the anchor (left of it when there is no room), top-aligned, kept in the window. */
function placeBeside(anchor: DOMRect, width: number, height: number): Place {
  const viewW = window.innerWidth;
  const viewH = window.innerHeight;
  let left = anchor.right + GAP;
  if (left + width > viewW - MARGIN) left = Math.max(MARGIN, anchor.left - GAP - width);
  const top = Math.max(MARGIN, Math.min(anchor.top, viewH - height - MARGIN));
  return { left: Math.round(left), top: Math.round(top) };
}

/** Below the anchor (above it when there is no room), left-aligned, kept in the window. */
function placeBelow(anchor: DOMRect, width: number, height: number): Place {
  const viewW = window.innerWidth;
  const viewH = window.innerHeight;
  const left = Math.max(MARGIN, Math.min(anchor.left, viewW - width - MARGIN));
  let top = anchor.bottom + GAP;
  if (top + height > viewH - MARGIN) top = Math.max(MARGIN, anchor.top - GAP - height);
  return { left: Math.round(left), top: Math.round(top) };
}

/**
 * A popover next to a control: a dialog in `document.body`. By default it is placed right of
 * `anchorRef` (or left of it, near the window's right edge), for a control in the sidebar;
 * with `placement="below"` it is under the anchor (or above it), for a word in a text. A press outside it and Escape
 * call `onClose`; then the anchor gets the focus back. A press on the anchor is left to the
 * anchor, which toggles the popover.
 */
export function AnchoredPopover(props: {
  anchorRef: RefObject<HTMLElement | null>;
  label: string;
  className?: string;
  /** Where the popover goes: `beside` the anchor (default) or `below` it. */
  placement?: "beside" | "below";
  onClose: () => void;
  children: ReactNode;
}): ReactNode {
  const { anchorRef, onClose } = props;
  const placeAt = props.placement === "below" ? placeBelow : placeBeside;
  const ref = useRef<HTMLDivElement>(null);
  const [place, setPlace] = useState<Place>();

  function close(): void {
    const focused = document.activeElement;
    if (!focused || focused === document.body || ref.current?.contains(focused)) {
      anchorRef.current?.focus();
    }
    onClose();
  }

  useDismiss(true, [ref, anchorRef], close);

  useLayoutEffect(() => {
    const anchor = anchorRef.current;
    const box = ref.current;
    if (!anchor || !box) return;
    const update = (): void => {
      const next = placeAt(anchor.getBoundingClientRect(), box.offsetWidth, box.offsetHeight);
      setPlace((prev) => (prev?.left === next.left && prev.top === next.top ? prev : next));
    };
    update();
    window.addEventListener("resize", update);
    if (typeof ResizeObserver === "undefined") return () => window.removeEventListener("resize", update);
    const observer = new ResizeObserver(update);
    observer.observe(box);
    return () => {
      observer.disconnect();
      window.removeEventListener("resize", update);
    };
  }, [anchorRef, placeAt]);

  return createPortal(
    <div
      ref={ref}
      role="dialog"
      aria-label={props.label}
      className={`bs-root bs-popover ${props.className ?? ""}`}
      style={place ? { left: place.left, top: place.top } : { visibility: "hidden" }}
    >
      {props.children}
    </div>,
    document.body,
  );
}
