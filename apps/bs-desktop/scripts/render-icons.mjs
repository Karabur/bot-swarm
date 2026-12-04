#!/usr/bin/env node
// Renders the app icon files from the SVG sources in apps/bs-desktop/icons.
//
//   icon.svg        full design (vortex with motion tails), used from 64 px up
//   icon-small.svg  simplified design (no glow, no tails, larger bots), used at 16 and 32 px
//
// Outputs:
//   icons/icon.icns              macOS bundle icon (package-macos.sh copies it)
//   icons/icon.png               64 px; Tauri embeds it in the binary as the window and tray
//                                icon, so it stays small (the release binary has a 25 MB limit)
//   ../bs-mobile/icons/icon.png  the same 64 px file
//
// The renderer is not a repo dependency. Install it next to this run, then run on macOS:
//   npm i --no-save @resvg/resvg-js@2.6.2 && node apps/bs-desktop/scripts/render-icons.mjs
import { execFileSync } from "node:child_process";
import { copyFileSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

let Resvg;
try {
  ({ Resvg } = await import("@resvg/resvg-js"));
} catch {
  console.error("Missing renderer: npm i --no-save @resvg/resvg-js@2.6.2");
  process.exit(1);
}

const iconsDir = resolve(dirname(fileURLToPath(import.meta.url)), "../icons");
const full = readFileSync(join(iconsDir, "icon.svg"), "utf8");
const small = readFileSync(join(iconsDir, "icon-small.svg"), "utf8");

const render = (svg, size) =>
  new Resvg(svg, { fitTo: { mode: "width", value: size } }).render().asPng();
// 32 px and below get the simplified design; detail in the full one falls below a pixel there.
const pick = (size) => (size <= 32 ? small : full);

const iconset = join(mkdtempSync(join(tmpdir(), "bs-icons-")), "icon.iconset");
execFileSync("mkdir", ["-p", iconset]);
for (const base of [16, 32, 128, 256, 512]) {
  writeFileSync(join(iconset, `icon_${base}x${base}.png`), render(pick(base), base));
  writeFileSync(join(iconset, `icon_${base}x${base}@2x.png`), render(pick(base * 2), base * 2));
}
execFileSync("iconutil", ["-c", "icns", iconset, "-o", join(iconsDir, "icon.icns")]);
rmSync(dirname(iconset), { recursive: true, force: true });

// The tray shows this at about 18-22 pt, so it uses the simplified design.
writeFileSync(join(iconsDir, "icon.png"), render(small, 64));
copyFileSync(join(iconsDir, "icon.png"), resolve(iconsDir, "../../bs-mobile/icons/icon.png"));
console.log(`Wrote ${join(iconsDir, "icon.icns")} and icon.png`);
