// Lucide icons and provider logos (`utils/icons.ts`).
import { describe, expect, it } from "vitest";
import { ICONS, PROVIDER_LOGOS, icon, providerLogo } from "../src/index.js";
import { providerIcon } from "../src/components/model-menu.js";

describe("icons", () => {
  it("draws a Lucide icon as a 1em outline in the text color", () => {
    const svg = icon("check");
    expect(svg.tagName.toLowerCase()).toBe("svg");
    expect(svg.getAttribute("class")).toBe("bs-icon");
    expect(svg.getAttribute("width")).toBe("1em");
    expect(svg.getAttribute("fill")).toBe("none");
    expect(svg.getAttribute("stroke")).toBe("currentColor");
    expect(svg.getAttribute("aria-hidden")).toBe("true");
    expect(svg.children.length).toBe(ICONS.check.length);
  });

  it("fills a provider logo with the text color, and gives other providers a plug", () => {
    for (const id of Object.keys(PROVIDER_LOGOS)) {
      const logo = providerLogo(id);
      expect(logo.getAttribute("fill")).toBe("currentColor");
      expect(logo.querySelector("path")?.getAttribute("d")).toBeTruthy();
    }
    const fallback = providerLogo("something-else");
    expect(fallback.getAttribute("fill")).toBe("none");
    expect(fallback.children.length).toBe(ICONS.plug.length);
  });

  it("marks the model menu icon with its provider", () => {
    expect(providerIcon("claude").dataset.provider).toBe("claude");
    expect(providerIcon("codex").getAttribute("fill")).toBe("currentColor");
    const api = providerIcon("api:openrouter");
    expect(api.dataset.provider).toBe("api");
    expect(api.getAttribute("stroke")).toBe("currentColor");
  });
});
