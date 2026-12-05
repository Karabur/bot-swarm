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

// One build with code splitting: `index.js` (the SDK), `react.js` and `jsx-runtime.js` (the
// React copy that skins import) share React through a common chunk, so a page holds one React.
// CSS imported by the SDK goes to `index.css`.
await build({
  entryPoints: {
    index: resolve(pkgRoot, "src/index.ts"),
    react: resolve(pkgRoot, "src/vendor/react.ts"),
    "jsx-runtime": resolve(pkgRoot, "src/vendor/jsx-runtime.ts"),
  },
  outdir: distDir,
  bundle: true,
  splitting: true,
  format: "esm",
  target: "es2022",
  sourcemap: true,
  platform: "browser",
  jsx: "automatic",
  define: { "process.env.NODE_ENV": '"production"' },
});

copyFileSync(resolve(pkgRoot, "src/theme.css"), resolve(distDir, "theme.css"));

const tscBin = resolve(pkgRoot, "../../node_modules/.bin/tsc");
execFileSync(tscBin, ["-p", resolve(pkgRoot, "tsconfig.build.json")], {
  cwd: pkgRoot,
  stdio: "inherit",
});
