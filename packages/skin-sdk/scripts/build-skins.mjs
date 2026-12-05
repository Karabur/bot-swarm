// Builds each bundled skin's `skin.tsx` into the committed `skin.js` next to it.
//
//   node packages/skin-sdk/scripts/build-skins.mjs
//
// A skin does not bundle the SDK or React. It imports them from `skin://sdk/`, which the
// desktop app serves from `packages/skin-sdk/dist`, so the page holds one copy of each.
import { build } from "esbuild";
import { existsSync, readdirSync } from "node:fs";
import { dirname, resolve } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";

const here = dirname(fileURLToPath(import.meta.url));
export const bundledDir = resolve(here, "../../bundled");

/** Names of the bundled skin packages (folders with a `skin.tsx`). */
export function listSkins() {
  return readdirSync(bundledDir)
    .filter((name) => existsSync(resolve(bundledDir, name, "skin.tsx")))
    .sort();
}

/** Builds one skin and returns the text of its `skin.js`. `write: false` leaves the file alone. */
export async function buildSkin(name, { write = true } = {}) {
  const dir = resolve(bundledDir, name);
  const result = await build({
    entryPoints: [resolve(dir, "skin.tsx")],
    outfile: resolve(dir, "skin.js"),
    absWorkingDir: dir,
    bundle: true,
    format: "esm",
    target: "es2022",
    platform: "browser",
    jsx: "automatic",
    alias: {
      "@bot-swarm/skin-sdk": "skin://sdk/index.js",
      react: "skin://sdk/react.js",
      "react/jsx-runtime": "skin://sdk/jsx-runtime.js",
    },
    external: ["skin://*"],
    logLevel: "warning",
    write,
  });
  return write ? undefined : result.outputFiles[0].text;
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  for (const name of listSkins()) {
    await buildSkin(name);
    console.log(`built ${name}/skin.js`);
  }
}
