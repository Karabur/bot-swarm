import { useEffect, useRef, type RefObject } from "react";
import { RpgWorldCanvas, type WorldLayout } from "./world-canvas.js";

export interface WorldCanvasSettings {
  layout: WorldLayout;
  /** The frame rate that Core allows. 0 pauses the animation loop. */
  targetFps: number;
  /** Draw still frames only, for users who ask for less motion. */
  reducedMotion: boolean;
}

/**
 * Owns the canvas engine of the world: creates it on the canvas of `canvasRef`, gives it each
 * new setting, and stops its animation loop on unmount. The returned ref holds the engine
 * while the canvas is mounted.
 */
export function useWorldCanvas(
  canvasRef: RefObject<HTMLCanvasElement | null>,
  { layout, targetFps, reducedMotion }: WorldCanvasSettings,
): RefObject<RpgWorldCanvas | null> {
  const engineRef = useRef<RpgWorldCanvas | null>(null);

  // This effect is first, so the effects below find the engine.
  useEffect(() => {
    const canvas = canvasRef.current;
    if (!canvas) return;
    const engine = new RpgWorldCanvas(canvas);
    engineRef.current = engine;
    engine.start();
    return () => {
      engine.stop();
      engineRef.current = null;
    };
  }, [canvasRef]);

  // Each setter draws the new state, and starts or stops the loop when the setting asks for it.
  useEffect(() => {
    engineRef.current?.setLayout(layout);
  }, [layout]);

  useEffect(() => {
    engineRef.current?.setTargetFps(targetFps);
  }, [targetFps]);

  useEffect(() => {
    engineRef.current?.setReducedMotion(reducedMotion);
  }, [reducedMotion]);

  return engineRef;
}
