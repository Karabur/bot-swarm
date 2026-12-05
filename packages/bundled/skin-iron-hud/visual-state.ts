import type { WorldBot, WorldSession } from "@bot-swarm/skin-sdk";

export type HudAggregateStatus = "idle" | "working" | "needs_input" | "error";

/** What the helmet shows for the whole World: one status, one eye color, one alert count. */
export interface HudVisualState {
  status: HudAggregateStatus;
  eyeColor: string;
  /** The eyes pulse while a Bot works or waits for the user. */
  pulse: boolean;
  /** Bots and Sessions that need the user or failed. */
  alertCount: number;
  activeTasks: number;
}

/** The eye glow while all Bots are idle, until the `eye_idle_color` setting arrives. */
export const DEFAULT_IDLE_EYE_COLOR = "#38bdf8";

export function resolveHudVisualState(
  bots: WorldBot[],
  sessions: WorldSession[],
  idleColor = DEFAULT_IDLE_EYE_COLOR,
): HudVisualState {
  const alertCount =
    bots.filter((b) => b.state === "needs_input" || b.state === "error").length +
    sessions.filter((s) => s.state === "waiting_input" || s.state === "failed").length;
  const activeTasks = sessions.filter(
    (s) =>
      s.kind !== "chat" &&
      (s.state === "queued" ||
        s.state === "thinking" ||
        s.state === "acting" ||
        s.state === "waiting_input"),
  ).length;

  const hasError =
    bots.some((b) => b.state === "error") || sessions.some((s) => s.state === "failed");
  const needsInput =
    bots.some((b) => b.state === "needs_input") ||
    sessions.some((s) => s.state === "waiting_input");
  const isWorking = bots.some((b) => b.state === "working") || activeTasks > 0;

  let status: HudAggregateStatus = "idle";
  let eyeColor = idleColor;
  let pulse = false;

  if (hasError) {
    status = "error";
    eyeColor = "#f05a5a";
    pulse = true;
  } else if (needsInput) {
    status = "needs_input";
    eyeColor = "#f05a5a";
    pulse = true;
  } else if (isWorking) {
    status = "working";
    eyeColor = "#f5a623";
    pulse = true;
  }

  return { status, eyeColor, pulse, alertCount, activeTasks };
}

/** Accepts `#rgb`, `#rrggbb` or `#rrggbbaa`; anything else is `null`. */
export function parseEyeColor(raw: unknown): string | null {
  if (typeof raw !== "string") return null;
  const v = raw.trim();
  return /^#(?:[0-9a-fA-F]{3}|[0-9a-fA-F]{6}|[0-9a-fA-F]{8})$/.test(v) ? v : null;
}
