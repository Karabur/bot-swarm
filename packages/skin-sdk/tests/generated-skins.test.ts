// @vitest-environment node
//
// The bundled skins' `skin.js` files are generated from `skin.ts` but committed, because dev
// runs (`cargo run`, `./run.sh`) copy `packages/bundled` as is and the skin tests import
// `skin.js`. This test fails when a committed `skin.js` is stale (review-3 OPS-GENERATED).
// It runs esbuild with the exact flags of `apps/bs-desktop/scripts/package-macos.sh`.
// To fix a failure, run that script's step 2, or:
//   node_modules/.bin/esbuild packages/bundled/<skin>/skin.ts <flags> --outfile=packages/bundled/<skin>/skin.js
import { describe, expect, it } from "vitest";

// Node modules are loaded at run time: the package has no Node type declarations.
type NodeFs = { readFileSync(path: string, enc: "utf8"): string };
type NodePath = { resolve(...parts: string[]): string };
type NodeChildProcess = {
  execFileSync(file: string, args: string[], options: { cwd: string; encoding: "utf8" }): string;
};
const nodeImport = <T>(name: string): Promise<T> =>
  import(/* @vite-ignore */ "node:" + name) as Promise<T>;
const { readFileSync } = await nodeImport<NodeFs>("fs");
const { resolve } = await nodeImport<NodePath>("path");
const { execFileSync } = await nodeImport<NodeChildProcess>("child_process");

const cwd = (globalThis as unknown as { process: { cwd(): string } }).process.cwd();
const repoRoot = cwd.endsWith("skin-sdk") ? resolve(cwd, "../..") : cwd;
const packageScript = resolve(repoRoot, "apps/bs-desktop/scripts/package-macos.sh");
const esbuildBin = resolve(repoRoot, "node_modules/.bin/esbuild");

/** The skin names and esbuild flags (without `--outfile`) of package-macos.sh step 2. */
function packagingRecipe(): { skins: string[]; flags: string[] } {
  const lines = readFileSync(packageScript, "utf8").split("\n");
  const loop = lines.find((line: string) => /^for skin in .*; do$/.test(line.trim()));
  if (!loop) throw new Error("package-macos.sh: skin loop not found");
  const skins = loop.trim().replace(/^for skin in /, "").replace(/; do$/, "").split(/\s+/);

  const start = lines.findIndex((line: string) => line.includes('"${SKIN_DIR}/skin.ts"'));
  if (start < 0) throw new Error("package-macos.sh: esbuild call not found");
  const flags: string[] = [];
  for (const line of lines.slice(start + 1)) {
    const token = line.trim().replace(/\s*\\$/, "");
    if (token.startsWith("--outfile")) break;
    if (!token.startsWith("--")) throw new Error(`package-macos.sh: unexpected line: ${line}`);
    flags.push(token);
  }
  return { skins, flags };
}

describe("generated skin.js files", () => {
  const { skins, flags } = packagingRecipe();

  it("reads the packaging recipe", () => {
    expect(skins.length).toBeGreaterThanOrEqual(3);
    expect(flags).toContain("--bundle");
  });

  for (const skin of skins) {
    it(`${skin}/skin.js matches a fresh build of skin.ts`, () => {
      const dir = resolve(repoRoot, "packages/bundled", skin);
      const fresh = execFileSync(esbuildBin, [resolve(dir, "skin.ts"), ...flags, "--log-level=warning"], {
        cwd: repoRoot,
        encoding: "utf8",
      });
      const committed = readFileSync(resolve(dir, "skin.js"), "utf8");
      expect(committed === fresh, `${skin}/skin.js is stale; rebuild it from skin.ts`).toBe(true);
    });
  }
});
