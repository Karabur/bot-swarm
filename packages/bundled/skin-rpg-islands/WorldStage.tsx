import { useMemo, useRef, useState, type MouseEvent, type ReactNode } from "react";
import {
  useDrawer,
  usePrefersReducedMotion,
  useWorld,
  type ContextMountSpec,
  type ProjectId,
} from "@bot-swarm/skin-sdk";
import { entityDrawerRequest } from "./drawer-requests.js";
import { useLeadBotId } from "./useLeadBotId.js";
import { useMapKeyboard } from "./useMapKeyboard.js";
import { useWorldCanvas } from "./useWorldCanvas.js";
import {
  WORLD_HEIGHT,
  WORLD_WIDTH,
  computeWorldLayout,
  type WorldRenderEntity,
} from "./world-canvas.js";

export interface WorldStageProps {
  /** The Project whose island is on the stage. */
  projectId?: ProjectId;
  /** The context mounts of the Project. The external ones are drawn as portals. */
  mounts?: ContextMountSpec[];
}

/** The text of the tooltip and its place, in CSS pixels from the corner of the canvas. */
interface Tooltip {
  text: string;
  left: number;
  top: number;
}

/** The place of a mouse event on the canvas: `left` and `top` in CSS pixels, `x` and `y` in canvas pixels. */
function locate(ev: MouseEvent<HTMLCanvasElement>): Record<"left" | "top" | "x" | "y", number> {
  const canvas = ev.currentTarget;
  const rect = canvas.getBoundingClientRect();
  const left = ev.clientX - rect.left;
  const top = ev.clientY - rect.top;
  return {
    left,
    top,
    x: left * (rect.width > 0 ? canvas.width / rect.width : 1),
    y: top * (rect.height > 0 ? canvas.height / rect.height : 1),
  };
}

/**
 * The world of one Project on a canvas. A click, or Enter on the keyboard selection, opens the
 * panel of an entity in the drawer. `data-animation` tells if the animation loop runs.
 */
export function WorldStage({ projectId, mounts }: WorldStageProps): ReactNode {
  const world = useWorld();
  const drawer = useDrawer();
  const leadBotId = useLeadBotId(projectId);
  const reducedMotion = usePrefersReducedMotion();
  const targetFps = world.getPowerThrottle().target_fps;
  // The store is the same object after a World change; its version is not.
  const worldVersion = world.getVersion();
  const layout = useMemo(
    () => computeWorldLayout(world.getSnapshot(), projectId, mounts),
    [world, worldVersion, projectId, mounts],
  );

  const canvasRef = useRef<HTMLCanvasElement>(null);
  const engineRef = useWorldCanvas(canvasRef, { layout, targetFps, reducedMotion });
  const [tooltip, setTooltip] = useState<Tooltip | null>(null);

  const activate = (entity: WorldRenderEntity): void => {
    const request = entityDrawerRequest(entity, projectId, leadBotId);
    if (request) drawer.open(request);
  };
  const keyboard = useMapKeyboard(engineRef, activate);

  const onClick = (ev: MouseEvent<HTMLCanvasElement>): void => {
    const { x, y } = locate(ev);
    const hit = engineRef.current?.hitTest(x, y);
    if (hit) activate(hit);
  };
  const onMouseMove = (ev: MouseEvent<HTMLCanvasElement>): void => {
    const { x, y, left, top } = locate(ev);
    const text = engineRef.current?.hitTest(x, y)?.intentTooltip;
    setTooltip(text ? { text, left: left + 12, top: top + 12 } : null);
  };

  return (
    <main
      className="rpg-stage"
      data-animation={reducedMotion || targetFps <= 0 ? "paused" : "running"}
    >
      <canvas
        ref={canvasRef}
        className="rpg-canvas"
        width={WORLD_WIDTH}
        height={WORLD_HEIGHT}
        tabIndex={0}
        role="application"
        aria-roledescription="world map"
        aria-label="Project world. Arrow keys move between places and Bots, Enter or Space opens the selected one, Escape clears the selection."
        onClick={onClick}
        onMouseMove={onMouseMove}
        onKeyDown={keyboard.onKeyDown}
      />
      <div
        className="rpg-tooltip"
        data-testid="rpg-tooltip"
        style={tooltip ? { display: "block", left: tooltip.left, top: tooltip.top } : undefined}
      >
        {tooltip?.text}
      </div>
      <div className="rpg-sr-only" aria-live="polite" data-testid="rpg-live">
        {keyboard.announcement}
      </div>
    </main>
  );
}
