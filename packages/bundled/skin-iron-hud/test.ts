function assert(cond: boolean, msg: string): void {
  if (!cond) {
    throw new Error(`skin-iron-hud test failed: ${msg}`);
  }
}

const HELMET_HIT_POLYGON: Array<[number, number]> = [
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

assert(HELMET_HIT_POLYGON.length >= 6, "helmet polygon must have >= 6 vertices");
for (const [x, y] of HELMET_HIT_POLYGON) {
  assert(x >= 0 && x <= 1 && y >= 0 && y <= 1, "polygon coordinates normalized 0..=1");
}

function mapStateToEyeColor(state: string, idleColor: string): string {
  if (state === "error" || state === "needs_input") return "#f05a5a";
  if (state === "working") return "#f5a623";
  return idleColor;
}

assert(mapStateToEyeColor("idle", "#38bdf8") === "#38bdf8", "idle glow uses setting");
assert(mapStateToEyeColor("working", "#38bdf8") === "#f5a623", "working glow is amber");
assert(mapStateToEyeColor("needs_input", "#38bdf8") === "#f05a5a", "needs_input glow is crimson");
