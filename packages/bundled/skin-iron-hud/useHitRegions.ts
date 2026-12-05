import { useEffect, type RefObject } from "react";
import { useSkinClient } from "@bot-swarm/skin-sdk";
import { HELMET_HIT_POLYGON, rectToHitPolygon, type HitPolygon } from "./hit-polygons.js";

export interface HitRegionsInput {
  /** The toolbar element. Its `current` is null while the toolbar is closed. */
  toolbarRef: RefObject<HTMLElement | null>;
  toolbarOpen: boolean;
  /** True while a drawer (chat, settings, …) is open. */
  drawerOpen: boolean;
}

/**
 * Tells Core where the HUD takes clicks; a click outside these polygons goes to the window
 * below. Besides the helmet: the open toolbar, and the whole window while a drawer is open.
 * Publishes the regions again when one of them changes and when the window changes size.
 */
export function useHitRegions({ toolbarRef, toolbarOpen, drawerOpen }: HitRegionsInput): void {
  const client = useSkinClient();

  useEffect(() => {
    const publish = (): void => {
      const w = window.innerWidth || 1;
      const h = window.innerHeight || 1;
      const polygons: HitPolygon[] = [HELMET_HIT_POLYGON];
      if (drawerOpen) {
        polygons.push(rectToHitPolygon({ left: 0, top: 0, right: w, bottom: h }, w, h));
      } else if (toolbarOpen) {
        const rect = toolbarRef.current?.getBoundingClientRect();
        if (rect && rect.width > 0 && rect.height > 0) polygons.push(rectToHitPolygon(rect, w, h));
      }
      void client.skin_set_hit_regions({ polygons }).catch(() => {});
    };
    publish();
    window.addEventListener("resize", publish);
    return () => window.removeEventListener("resize", publish);
  }, [client, toolbarRef, toolbarOpen, drawerOpen]);
}
