import { build } from "esbuild";
import { execFileSync } from "node:child_process";
import { copyFileSync, mkdirSync, rmSync } from "node:fs";
import { dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const here = dirname(fileURLToPath(import.meta.url));
const pkgRoot = resolve(here, "..");
const distDir = resolve(pkgRoot, "dist");

rmSync(distDir, { recursive: true, force: true });
mkdirSync(distDir, { recursive: true });

await build({
  entryPoints: [resolve(pkgRoot, "src/index.ts")],
  outfile: resolve(distDir, "index.js"),
  bundle: true,
  format: "esm",
  target: "es2022",
  sourcemap: true,
  platform: "browser",
});

copyFileSync(resolve(pkgRoot, "src/theme.css"), resolve(distDir, "theme.css"));

const tscBin = resolve(pkgRoot, "../../node_modules/.bin/tsc");
execFileSync(tscBin, ["-p", resolve(pkgRoot, "tsconfig.build.json")], {
  cwd: pkgRoot,
  stdio: "inherit",
});
