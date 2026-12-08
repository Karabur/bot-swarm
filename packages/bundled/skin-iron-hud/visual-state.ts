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
}

/** The eye glow while all Bots are idle, until the `eye_idle_color` setting arrives. */
export const DEFAULT_IDLE_EYE_COLOR = "#38bdf8";

/** A closed shape in window coordinates normalized to 0..1, as `skin_set_hit_regions` takes it. */
export type HitPolygon = Array<[number, number]>;

/** Normalized (0..1) concave helmet silhouette polygon for click-through hit-testing. */
export const HELMET_HIT_POLYGON: HitPolygon = [
  [0.5, 0.05],
  [0.74, 0.13],
  [0.84, 0.35],
  [0.8, 0.6],
  [0.86, 0.68],
  [0.73, 0.87],
  [0.6, 0.95],
  [0.4, 0.95],
  [0.27, 0.87],
  [0.14, 0.68],
  [0.2, 0.6],
  [0.16, 0.35],
  [0.26, 0.13],
];

export const FULL_WINDOW_POLYGON: HitPolygon = [
  [0, 0],
  [1, 0],
  [1, 1],
  [0, 1],
];

/** Axis-aligned rectangle (CSS px) → normalized polygon for `skin_set_hit_regions`. */
export function rectToHitPolygon(
  rect: { left: number; top: number; right: number; bottom: number },
  width: number,
  height: number,
): HitPolygon {
  const clamp = (v: number): number => Math.min(1, Math.max(0, v));
  const w = Math.max(1, width);
  const h = Math.max(1, height);
  const l = clamp(rect.left / w);
  const r = clamp(rect.right / w);
  const t = clamp(rect.top / h);
  const b = clamp(rect.bottom / h);
  return [
    [l, t],
    [r, t],
    [r, b],
    [l, b],
  ];
}

export function resolveHudVisualState(
  bots: WorldBot[],
  sessions: WorldSession[],
  idleColor = DEFAULT_IDLE_EYE_COLOR,
): HudVisualState {
  const alertCount =
    bots.filter((b) => b.state === "needs_input" || b.state === "error").length +
    sessions.filter((s) => s.state === "waiting_input" || s.state === "failed").length;
  const hasActiveTask = sessions.some(
    (s) =>
      s.kind !== "chat" &&
      (s.state === "queued" ||
        s.state === "thinking" ||
        s.state === "acting" ||
        s.state === "waiting_input"),
  );

  const hasError =
    bots.some((b) => b.state === "error") || sessions.some((s) => s.state === "failed");
  const needsInput =
    bots.some((b) => b.state === "needs_input") ||
    sessions.some((s) => s.state === "waiting_input");
  const isWorking = bots.some((b) => b.state === "working") || hasActiveTask;

  if (hasError) return { status: "error", eyeColor: "#f05a5a", pulse: true, alertCount };
  if (needsInput) return { status: "needs_input", eyeColor: "#f05a5a", pulse: true, alertCount };
  if (isWorking) return { status: "working", eyeColor: "#f5a623", pulse: true, alertCount };
  return { status: "idle", eyeColor: idleColor, pulse: false, alertCount };
}

/** Accepts `#rgb`, `#rrggbb` or `#rrggbbaa`; anything else is `null`. */
export function parseEyeColor(raw: unknown): string | null {
  if (typeof raw !== "string") return null;
  const v = raw.trim();
  return /^#(?:[0-9a-fA-F]{3}|[0-9a-fA-F]{6}|[0-9a-fA-F]{8})$/.test(v) ? v : null;
}
