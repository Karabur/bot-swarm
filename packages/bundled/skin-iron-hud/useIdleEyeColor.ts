import { useState } from "react";
import { useLoad, useSkinClient } from "@bot-swarm/skin-sdk";
import { IRON_HUD_PLUGIN_ID } from "./skin-ids.js";
import { DEFAULT_IDLE_EYE_COLOR, parseEyeColor } from "./visual-state.js";

export interface IdleEyeColor {
  /** The eye glow while all Bots are idle. */
  idleColor: string;
  /** Takes the color from settings that the user saved now. An invalid color changes nothing. */
  applySettings: (values: Record<string, unknown>) => void;
}

/** The `eye_idle_color` setting of the skin: loaded from Core, then kept current after a save. */
export function useIdleEyeColor(): IdleEyeColor {
  const client = useSkinClient();
  const settings = useLoad(
    () => client.plugin_get_settings({ plugin_id: IRON_HUD_PLUGIN_ID }),
    [client],
  );
  const [savedColor, setSavedColor] = useState<string | null>(null);

  const idleColor =
    savedColor ?? parseEyeColor(settings.data?.values.eye_idle_color) ?? DEFAULT_IDLE_EYE_COLOR;
  const applySettings = (values: Record<string, unknown>): void => {
    const color = parseEyeColor(values.eye_idle_color);
    if (color) setSavedColor(color);
  };
  return { idleColor, applySettings };
}
