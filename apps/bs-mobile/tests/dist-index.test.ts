// @vitest-environment node
//
// `dist/index.html` is committed because Tauri's codegen needs `frontendDist` to exist when
// `cargo build -p bs-mobile` runs, also before `npm run build`. `npm run build` copies it from
// `index.html`; this test keeps the committed copy in step (review-3 OPS-GENERATED).
import { describe, expect, it } from "vitest";

// Node modules are loaded at run time: the package has no Node type declarations.
const { readFileSync } = (await import(/* @vite-ignore */ "node:" + "fs")) as {
  readFileSync(path: string, enc: "utf8"): string;
};
const { resolve } = (await import(/* @vite-ignore */ "node:" + "path")) as {
  resolve(...parts: string[]): string;
};
const cwd = (globalThis as unknown as { process: { cwd(): string } }).process.cwd();
const appRoot = cwd.endsWith("bs-mobile") ? cwd : resolve(cwd, "apps/bs-mobile");

describe("mobile dist/index.html", () => {
  it("is the same as the index.html source", () => {
    const source = readFileSync(resolve(appRoot, "index.html"), "utf8");
    const dist = readFileSync(resolve(appRoot, "dist/index.html"), "utf8");
    expect(dist === source, "copy apps/bs-mobile/index.html to dist/ (npm run build does it)").toBe(true);
  });
});
