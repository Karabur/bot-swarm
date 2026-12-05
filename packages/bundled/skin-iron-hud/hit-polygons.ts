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
