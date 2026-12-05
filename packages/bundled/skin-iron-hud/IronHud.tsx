import { useRef, useState, type ReactNode } from "react";
import { useDrawer, useWorld } from "@bot-swarm/skin-sdk";
import { HelmetSvg } from "./HelmetSvg.js";
import { HudToolbar } from "./HudToolbar.js";
import { useEyePulse } from "./useEyePulse.js";
import { useHitRegions } from "./useHitRegions.js";
import { useIdleEyeColor } from "./useIdleEyeColor.js";
import { resolveHudVisualState } from "./visual-state.js";

/**
 * The floating Iron HUD skin: a helmet in a frameless, transparent window. The color of its
 * eyes shows the state of all Bots; a click on the helmet shows or hides a small toolbar.
 * Clicks outside the helmet and the toolbar go through to the window below.
 *
 * The root element shows the state for styles and tests: `data-hud-status` is the status of
 * the World, and `data-animation` is `paused` while the eyes must not pulse.
 */
export function IronHud(): ReactNode {
  const world = useWorld();
  const drawer = useDrawer();
  const { idleColor, applySettings } = useIdleEyeColor();
  const [toolbarOpen, setToolbarOpen] = useState(true);
  const toolbarRef = useRef<HTMLDivElement>(null);

  const visual = resolveHudVisualState(world.getBots(), world.getSessions(), idleColor);
  const eyes = useEyePulse(visual.pulse);
  useHitRegions({ toolbarRef, toolbarOpen, drawerOpen: drawer.current !== null });

  return (
    <div
      className="hud-root"
      data-hud-status={visual.status}
      data-animation={eyes.paused ? "paused" : "running"}
    >
      <button
        type="button"
        className="hud-helmet-btn"
        data-action="toggle-hud-menu"
        aria-label="Iron HUD"
        aria-expanded={toolbarOpen}
        onClick={() => setToolbarOpen(!toolbarOpen)}
      >
        <HelmetSvg
          eyeColor={visual.eyeColor}
          eyeLeftRef={eyes.leftRef}
          eyeRightRef={eyes.rightRef}
        />
        {visual.alertCount > 0 && (
          <span className="hud-alert-pill" data-testid="hud-alert-pill">
            {visual.alertCount}
          </span>
        )}
      </button>
      {toolbarOpen && <HudToolbar ref={toolbarRef} onSettingsSaved={applySettings} />}
    </div>
  );
}
