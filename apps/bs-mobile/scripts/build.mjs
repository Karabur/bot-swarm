import { build } from "esbuild";
import { copyFileSync, mkdirSync } from "node:fs";
import { dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const here = dirname(fileURLToPath(import.meta.url));
const pkgRoot = resolve(here, "..");
const distDir = resolve(pkgRoot, "dist");

mkdirSync(distDir, { recursive: true });

await build({
  entryPoints: [resolve(pkgRoot, "src/main.ts")],
  outfile: resolve(distDir, "app.js"),
  bundle: true,
  format: "esm",
  target: "es2022",
  sourcemap: true,
  platform: "browser",
});

copyFileSync(resolve(pkgRoot, "src/styles.css"), resolve(distDir, "styles.css"));
