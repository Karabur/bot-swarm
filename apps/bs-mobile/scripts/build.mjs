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
  // Only a dev build (`BS_MOBILE_DEV_MOCK=1 npm run build`) may fall back to the in-memory
  // mock when there is no Tauri runtime; a normal build shows an error instead (review-3 U25).
  define: {
    __BS_MOBILE_DEV_MOCK__: JSON.stringify(process.env.BS_MOBILE_DEV_MOCK === "1"),
  },
});

copyFileSync(resolve(pkgRoot, "src/styles.css"), resolve(distDir, "styles.css"));
// `dist/index.html` is also committed (Tauri codegen needs it before a build); a test checks it.
copyFileSync(resolve(pkgRoot, "index.html"), resolve(distDir, "index.html"));
