import { useEffect, useRef, type KeyboardEvent, type PointerEvent, type ReactNode } from "react";
import "./ResizeHandle.css";

/** One press of an arrow key. */
const STEP_PX = 16;

/**
 * The edge of a side panel that the user drags to make it wider or narrower. The arrow keys do
 * the same, and a double click brings the first width back. The handle is a child of the panel;
 * the panel has `position: relative`.
 */
export function ResizeHandle(props: {
  /** What it resizes: "Left side". */
  label: string;
  /** The side of the window where the panel is. The handle is on its other edge. */
  side: "left" | "right";
  width: number;
  min: number;
  max: number;
  initial: number;
  onResize: (width: number) => void;
}): ReactNode {
  const { side, min, max } = props;
  const stopRef = useRef<(() => void) | null>(null);
  useEffect(() => () => stopRef.current?.(), []);
  const clamp = (width: number): number => Math.round(Math.max(min, Math.min(max, width)));
  const latest = useRef(props.onResize);
  latest.current = props.onResize;

  function onPointerDown(ev: PointerEvent<HTMLDivElement>): void {
    if (ev.button !== 0) return;
    ev.preventDefault();
    const startX = ev.clientX;
    // A small window can show the panel narrower than its stored width.
    const start = ev.currentTarget.parentElement?.offsetWidth || props.width;
    const root = document.documentElement;
    const onMove = (at: globalThis.PointerEvent): void => {
      const moved = at.clientX - startX;
      latest.current(clamp(start + (side === "left" ? moved : -moved)));
    };
    const stop = (): void => {
      window.removeEventListener("pointermove", onMove);
      window.removeEventListener("pointerup", stop);
      window.removeEventListener("pointercancel", stop);
      delete root.dataset.bsResizing;
      stopRef.current = null;
    };
    root.dataset.bsResizing = "true";
    window.addEventListener("pointermove", onMove);
    window.addEventListener("pointerup", stop);
    window.addEventListener("pointercancel", stop);
    stopRef.current = stop;
  }

  function onKeyDown(ev: KeyboardEvent<HTMLDivElement>): void {
    if (ev.altKey || ev.metaKey || ev.ctrlKey || (ev.key !== "ArrowLeft" && ev.key !== "ArrowRight")) return;
    ev.preventDefault();
    const wider = (ev.key === "ArrowRight") === (side === "left");
    props.onResize(clamp(props.width + (wider ? STEP_PX : -STEP_PX)));
  }

  return (
    <div
      className="bs-resize-handle"
      data-side={side}
      role="separator"
      aria-orientation="vertical"
      aria-label={`Width: ${props.label}`}
      aria-valuenow={props.width}
      aria-valuemin={min}
      aria-valuemax={max}
      tabIndex={0}
      onPointerDown={onPointerDown}
      onDoubleClick={() => props.onResize(props.initial)}
      onKeyDown={onKeyDown}
    />
  );
}
