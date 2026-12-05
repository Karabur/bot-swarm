import { useState, type KeyboardEvent, type RefObject } from "react";
import type { RpgWorldCanvas, WorldRenderEntity } from "./world-canvas.js";

export interface MapKeyboard {
  /** The text for the live region: the selected entity, or "" when there is none. */
  announcement: string;
  /** The `keydown` handler of the canvas. */
  onKeyDown: (ev: KeyboardEvent) => void;
}

function describe(entity: WorldRenderEntity): string {
  return entity.intentTooltip ? `${entity.label}: ${entity.intentTooltip}` : entity.label;
}

/**
 * Keyboard equivalent of the mouse world (review-3 U22): focus the map, arrows move between
 * places, Enter opens one; a live region reads out the selection.
 */
export function useMapKeyboard(
  engineRef: RefObject<RpgWorldCanvas | null>,
  onActivate: (entity: WorldRenderEntity) => void,
): MapKeyboard {
  const [announcement, setAnnouncement] = useState("");

  /** Moves the keyboard selection by `step` through the entities, wrapping around. */
  const moveFocus = (engine: RpgWorldCanvas, step: number): void => {
    const entities = engine.getLayout().entities;
    if (entities.length === 0) {
      setAnnouncement("Nothing on this island yet.");
      return;
    }
    const current = engine.getFocusedEntity();
    const idx = current ? entities.findIndex((e) => e.id === current.id) : -1;
    const next =
      idx < 0
        ? step > 0
          ? 0
          : entities.length - 1
        : (idx + step + entities.length) % entities.length;
    const entity = entities[next];
    engine.setFocusedEntity(entity.id);
    setAnnouncement(`${describe(entity)} (${next + 1} of ${entities.length})`);
  };

  const onKeyDown = (ev: KeyboardEvent): void => {
    const engine = engineRef.current;
    if (!engine) return;
    switch (ev.key) {
      case "ArrowRight":
      case "ArrowDown":
        ev.preventDefault();
        moveFocus(engine, 1);
        break;
      case "ArrowLeft":
      case "ArrowUp":
        ev.preventDefault();
        moveFocus(engine, -1);
        break;
      case "Home":
        ev.preventDefault();
        engine.setFocusedEntity(null);
        moveFocus(engine, 1);
        break;
      case "Enter":
      case " ": {
        const entity = engine.getFocusedEntity();
        if (entity) {
          ev.preventDefault();
          onActivate(entity);
        }
        break;
      }
      case "Escape":
        if (engine.getFocusedEntity()) {
          engine.setFocusedEntity(null);
          setAnnouncement("");
        }
        break;
    }
  };

  return { announcement, onKeyDown };
}
