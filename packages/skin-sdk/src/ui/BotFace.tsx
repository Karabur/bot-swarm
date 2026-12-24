import type { ReactNode } from "react";
import { useWorld } from "../sdk-context.js";
import type { BotFaceChoice, WorldBot } from "../types.js";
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

/** How many of each part a face can have. The look 0, the cap, is only for the coordinator. */
export const FACE_PARTS = { shape: SHAPES.length, look: FEATURES.length, color: COLORS } as const;

type FaceOwner = Pick<WorldBot, "id" | "coordinator">;

/** The face that the app draws from the id of a Bot: the same one everywhere, without a set-up. */
export function drawnFace(bot: FaceOwner): BotFaceChoice {
  if (bot.coordinator === true) return { shape: 0, look: 0, color: 0 };
  const h = hash(bot.id);
  return {
    shape: h % SHAPES.length,
    look: 1 + ((h >>> 5) % (FEATURES.length - 1)),
    color: 1 + ((h >>> 13) % (COLORS - 1)),
  };
}

/** The face the user chose, if this SDK knows each part of it; else the drawn one. */
export function faceOf(bot: FaceOwner, chosen: BotFaceChoice | undefined): BotFaceChoice {
  if (!chosen) return drawnFace(bot);
  // The coordinator always has its cap, and nobody else has it.
  const look = bot.coordinator === true ? 0 : chosen.look;
  const known =
    chosen.shape in SHAPES && look in FEATURES && chosen.color < COLORS && (look > 0 || bot.coordinator === true);
  return known ? { ...chosen, look } : drawnFace(bot);
}

/** A face from its parts. */
export function FaceDrawing({ face, size, id }: { face: BotFaceChoice; size: number; id?: string }): ReactNode {
  const color = `var(--bs-face-${face.color})`;
  return (
    <svg className="bs-face" data-face={id} width={size} height={size} viewBox="0 0 32 32" aria-hidden="true">
      {/* A rim behind the head: hair and hats that go past it also show on a dark background. */}
      <g className="bs-face-rim" style={{ stroke: color }}>{FEATURES[face.look]}</g>
      <path d={SHAPES[face.shape]} data-head="" style={{ fill: color }} />
      {FEATURES[face.look]}
    </svg>
  );
}

/**
 * The face of a Bot: the main way to recognize it. The user can choose it in the Bot's profile;
 * else it is drawn from the Bot's id. The coordinator (Crewmate) always has its cap.
 */
export function BotFace({ bot, size = 20 }: { bot: FaceOwner; size?: number }): ReactNode {
  const chosen = useWorld().getCrewSettings().faces[bot.id];
  return <FaceDrawing face={faceOf(bot, chosen)} size={size} id={bot.id} />;
}

/** The mark of "Everyone": all Bots of a Project together. */
export function EveryoneFace({ size = 20 }: { size?: number }): ReactNode {
  return (
    <span className="bs-face bs-face-everyone" style={{ width: size, height: size }} aria-hidden="true">
      <Icon name="users" />
    </span>
  );
}
