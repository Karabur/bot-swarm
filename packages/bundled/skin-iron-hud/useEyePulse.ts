import { useEffect, useRef, type RefObject } from "react";
import { usePrefersReducedMotion, useWorld } from "@bot-swarm/skin-sdk";

export interface EyePulse {
  /** Refs for the two eye elements. The hook sets their `opacity` attribute. */
  leftRef: RefObject<SVGPolygonElement | null>;
  rightRef: RefObject<SVGPolygonElement | null>;
  /** True while the eyes must not animate: Core asked for 0 FPS, or the user for less motion. */
  paused: boolean;
}

/**
 * Makes the eyes glow brighter and dimmer while `pulse` is true. The opacity changes at most
 * `target_fps` times a second (the power throttle of Core), and goes straight to the DOM: a
 * frame does not render the component.
 */
export function useEyePulse(pulse: boolean): EyePulse {
  const world = useWorld();
  // The eye pulse is decoration: none for users who ask for less motion (review-3 U22).
  const reducedMotion = usePrefersReducedMotion();
  const leftRef = useRef<SVGPolygonElement>(null);
  const rightRef = useRef<SVGPolygonElement>(null);
  const targetFps = world.getPowerThrottle().target_fps;
  const paused = targetFps <= 0 || reducedMotion;

  useEffect(() => {
    const setOpacity = (opacity: number): void => {
      leftRef.current?.setAttribute("opacity", String(opacity));
      rightRef.current?.setAttribute("opacity", String(opacity));
    };
    if (paused || !pulse) {
      setOpacity(1);
      return;
    }
    const interval = 1000 / Math.max(1, targetFps);
    let lastTick = 0;
    let frame = requestAnimationFrame(function step(ts: number): void {
      if (ts - lastTick >= interval) {
        lastTick = ts;
        setOpacity(0.65 + 0.35 * Math.abs(Math.sin(ts / 320)));
      }
      frame = requestAnimationFrame(step);
    });
    return () => cancelAnimationFrame(frame);
  }, [paused, pulse, targetFps]);

  return { leftRef, rightRef, paused };
}
