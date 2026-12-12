import { describe, expect, it } from "vitest";
import {
  loadLucideCatalog,
  lucideKey,
  lucideName,
  searchLucideIcons,
} from "../src/utils/lucide-catalog.js";

describe("lucide catalog", () => {
  it("turns names into Lucide's export keys and back", () => {
    expect(lucideKey("rocket")).toBe("Rocket");
    expect(lucideKey("building-2")).toBe("Building2");
    expect(lucideKey("arrow-down-0-1")).toBe("ArrowDown01");
    for (const key of ["Rocket", "Building2", "ArrowDown01", "CircleAlert"]) {
      expect(lucideKey(lucideName(key))).toBe(key);
    }
    expect(lucideName("CircleAlert")).toBe("circle-alert");
  });

  it("loads every icon once, finds aliases, and ranks search matches", async () => {
    const catalog = await loadLucideCatalog();
    expect(catalog.icons.length).toBeGreaterThan(1000);
    const names = catalog.icons.map((i) => i.name);
    expect(new Set(names).size).toBe(names.length);
    expect(catalog.find("rocket")).toBeDefined();
    // An alias finds the same icon as its current name.
    expect(catalog.find("alert-circle")).toBe(catalog.find("circle-alert"));
    expect(catalog.find("no-such-icon")).toBeUndefined();
    expect(await loadLucideCatalog()).toBe(catalog);

    const hits = searchLucideIcons(catalog.icons, "rocket").map((i) => i.name);
    expect(hits[0]).toBe("rocket");
    // A word of the name, and an alias, match too.
    const alert = catalog.find("alert-circle");
    expect(searchLucideIcons(catalog.icons, "alert").map((i) => i.node)).toContain(alert);
    expect(searchLucideIcons(catalog.icons, "  ")).toHaveLength(catalog.icons.length);
  });
});
