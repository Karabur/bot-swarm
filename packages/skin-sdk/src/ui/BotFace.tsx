import type { ReactNode } from "react";
import type { WorldBot } from "../types.js";
import { Icon } from "./Icon.js";
import "./BotFace.css";

const SHAPES = [
  "M16 2a14 14 0 100 28a14 14 0 000-28z",
  "M9 3h14a6 6 0 016 6v14a6 6 0 01-6 6H9a6 6 0 01-6-6V9a6 6 0 016-6z",
  "M16 2c8 0 12 7 12 14s-4 14-12 14S4 23 4 16 8 2 16 2z",
  "M16 2l12 8v12l-12 8L4 22V10z",
  "M16 3c5 0 13 3 13 13 0 9-6 13-13 13S3 25 3 16C3 6 11 3 16 3z",
];

const EYES = (
  <>
    <circle cx="11.5" cy="16" r="1.8" className="bs-face-fill" />
    <circle cx="20.5" cy="16" r="1.8" className="bs-face-fill" />
  </>
);
const SMILE = <path d="M12 21.5q4 3 8 0" className="bs-face-line" />;

/** What makes a face different besides its shape. The first one is the coordinator's cap. */
const FEATURES: ReactNode[] = [
  <><path d="M5 11q11-9 22 0z" className="bs-face-fill" />{EYES}{SMILE}</>,
  <>
    <circle cx="11" cy="15.5" r="4" className="bs-face-line" />
    <circle cx="21" cy="15.5" r="4" className="bs-face-line" />
    <path d="M15 15h2" className="bs-face-line" />
    {SMILE}
  </>,
  <>
    <path d="M9 12.5q2.500-2 5-.5M23 10.5q-2.500-1.500-5 0" className="bs-face-line" />
    {EYES}
    <path d="M13 21.5q3 1.500 6 0" className="bs-face-line" />
  </>,
  <>
    <path d="M10 11q6-9 12 0z" className="bs-face-fill" />
    <path d="M6.5 11.500h19" className="bs-face-line" />
    {EYES}{SMILE}
  </>,
  <>
    <circle cx="20.5" cy="15.5" r="4.2" className="bs-face-line" />
    <path d="M24 18l1 7" className="bs-face-line" />
    {EYES}{SMILE}
  </>,
  <>
    <path d="M6 13h9v4a4.500 4 0 01-9 0zM17 13h9v4a4.500 4 0 01-9 0z" className="bs-face-fill" />
    <path d="M14 14h4M12 23q4 2 8 0" className="bs-face-line" />
  </>,
  <><path d="M8 9q-1-6 4-5 4-4 8 0 5-1 4 5z" className="bs-face-fill" />{EYES}{SMILE}</>,
  <>
    <path d="M16 3v6M12 4v4M20 4v4" className="bs-face-line" />
    {EYES}
    <circle cx="16" cy="22" r="2" className="bs-face-fill" />
  </>,
  <>{EYES}<path d="M10 21q3-3 6 0 3-3 6 0" className="bs-face-line" /></>,
  <><path d="M7 10l9-8 9 8z" className="bs-face-fill" />{EYES}{SMILE}</>,
];

/** Face colors in theme.css: `--bs-face-0` (the coordinator) to `--bs-face-9`. */
const COLORS = 10;

function hash(text: string): number {
  let h = 2166136261;
  for (const char of text) h = Math.imul(h ^ (char.codePointAt(0) ?? 0), 16777619) >>> 0;
  // Mix the bits, so that ids that differ in one letter get different faces.
  h = Math.imul(h ^ (h >>> 16), 0x85ebca6b);
  h = Math.imul(h ^ (h >>> 13), 0xc2b2ae35);
  return (h ^ (h >>> 16)) >>> 0;
}

/**
 * The face of a Bot: the main way to recognize it. It is drawn from the Bot's id, so a Bot has
 * the same face everywhere, without a set-up. The coordinator (Crewmate) always has its cap.
 */
export function BotFace({
  bot,
  size = 20,
}: {
  bot: Pick<WorldBot, "id" | "coordinator">;
  size?: number;
}): ReactNode {
  const h = hash(bot.id);
  const lead = bot.coordinator === true;
  const shape = lead ? 0 : h % SHAPES.length;
  const feature = lead ? 0 : 1 + ((h >>> 5) % (FEATURES.length - 1));
  const color = lead ? 0 : 1 + ((h >>> 13) % (COLORS - 1));
  return (
    <svg className="bs-face" data-face={bot.id} width={size} height={size} viewBox="0 0 32 32" aria-hidden="true">
      <path d={SHAPES[shape]} style={{ fill: `var(--bs-face-${color})` }} />
      {FEATURES[feature]}
    </svg>
  );
}

/** The mark of "Everyone": all Bots of a Project together. */
export function EveryoneFace({ size = 20 }: { size?: number }): ReactNode {
  return (
    <span className="bs-face bs-face-everyone" style={{ width: size, height: size }} aria-hidden="true">
      <Icon name="users" />
    </span>
  );
}
