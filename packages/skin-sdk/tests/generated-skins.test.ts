// @vitest-environment node
//
// The bundled skins' `skin.js` files are generated from `skin.tsx` but committed, because dev
// runs (`cargo run`, `./run.sh`) copy `packages/bundled` as is. This test fails when a
// committed `skin.js` is stale (review-3 OPS-GENERATED). To fix a failure, run
// `npm run build:skins`.
import { describe, expect, it } from "vitest";

// Node modules and the build script are loaded at run time: the package has no Node type
// declarations.
type NodeFs = { readFileSync(path: string, enc: "utf8"): string };
type NodePath = { resolve(...parts: string[]): string };
type Esbuild = {
  build(opts: object): Promise<{ errors: unknown[] }>;
};
type SdkResolver = {
  onResolve(opts: { filter: RegExp }, resolve: (args: { path: string }) => object): void;
};
type SkinBuild = {
  bundledDir: string;
  listSkins(): string[];
  buildSkin(name: string, opts: { write: false }): Promise<string>;
};
const load = <T>(spec: string): Promise<T> => import(/* @vite-ignore */ spec) as Promise<T>;
const { readFileSync } = await load<NodeFs>("node:fs");
const { resolve } = await load<NodePath>("node:path");
const { build } = await load<Esbuild>("esbuild");
const { bundledDir, listSkins, buildSkin } = await load<SkinBuild>("../scripts/build-skins.mjs");

describe("generated skin.js files", () => {
  const skins = listSkins();

  it("finds the bundled skins", () => {
    expect(skins.length).toBeGreaterThanOrEqual(3);
  });

  for (const skin of skins) {
    it(`${skin}/skin.js matches a fresh build of skin.tsx`, async () => {
      const fresh = await buildSkin(skin, { write: false });
      const committed = readFileSync(resolve(bundledDir, skin, "skin.js"), "utf8");
      expect(committed === fresh, `${skin}/skin.js is stale; run npm run build:skins`).toBe(true);
    });

    // A name that the app does not serve stops the whole page: the window stays white.
    it(`${skin}/skin.js imports only what the app serves`, async () => {
      const served = {
        name: "served-by-the-app",
        setup(sdk: SdkResolver) {
          sdk.onResolve({ filter: /^skin:/ }, ({ path }) => {
            const name = /^skin:\/\/sdk\/(index|react|react-dom|jsx-runtime)\.js$/.exec(path)?.[1];
            if (!name) return { errors: [{ text: `the app does not serve ${path}` }] };
            const file = name === "index" ? "index.ts" : `vendor/${name}.ts`;
            return { path: resolve(bundledDir, "../skin-sdk/src", file) };
          });
        },
      };
      const linked = await build({
        entryPoints: [resolve(bundledDir, skin, "skin.js")],
        bundle: true,
        write: false,
        outdir: "out",
        format: "esm",
        logLevel: "silent",
        plugins: [served],
      });
      expect(linked.errors).toEqual([]);
    });
  }
});
