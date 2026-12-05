// @vitest-environment node
//
// review-3 U22: the shared styles keep the focus ring, the reduced-motion variant and the
// keyboard path to the Bot edit button.
import { describe, expect, it } from "vitest";

// `node:fs` is loaded at run time: the package has no Node type declarations.
type NodeFs = { readFileSync(path: URL, enc: "utf8"): string };
const { readFileSync } = (await import(/* @vite-ignore */ "node:fs" as string)) as NodeFs;

/** The text of a CSS file. `file` is a path from `src/`. */
const css = (file: string): string =>
  readFileSync(new URL(`../src/${file}`, import.meta.url), "utf8");

describe("SDK styles", () => {
  it("base.css has a focus ring and a reduced-motion variant", () => {
    const base = css("styles/base.css");
    expect(base).toContain(":focus-visible");
    expect(base).toContain("prefers-reduced-motion: reduce");
  });

  it("the Bot edit button shows on keyboard focus", () => {
    expect(css("components/BotRoster.css")).toContain(".bs-row-wrap:focus-within .bs-edit-trigger");
  });

  it("theme.css has no Shadow DOM selectors", () => {
    expect(css("styles/theme.css")).not.toContain(":host");
  });
});
