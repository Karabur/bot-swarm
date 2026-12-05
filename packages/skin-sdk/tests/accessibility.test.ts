// review-3 U22: drawer focus management, keyboard-reachable bot edit control, and
// prefers-reduced-motion variants.
import { beforeEach, describe, expect, it, vi } from "vitest";

vi.mock("@bot-swarm/skin-sdk", () => import("../src/index.js"));
vi.mock("skin://sdk/index.js", () => import("../src/index.js"));

import {
  BsBotRoster,
  BsDrawerHost,
  SHARED_COMPONENT_CSS,
  SkinSdkClient,
  WorldStore,
  deepActiveElement,
  registerAllSkinSdkElements,
  setSkinIpcTransport,
} from "@bot-swarm/skin-sdk";
import { MockIpcTransport, createSampleSnapshot } from "./mock-ipc.js";

const flush = async () => {
  for (let i = 0; i < 5; i += 1) await Promise.resolve();
};

describe("accessibility (review-3 U22)", () => {
  let transport: MockIpcTransport;
  let client: SkinSdkClient;
  let store: WorldStore;

  beforeEach(() => {
    document.body.innerHTML = "";
    registerAllSkinSdkElements();
    transport = new MockIpcTransport();
    setSkinIpcTransport(transport);
    client = new SkinSdkClient(transport);
    store = new WorldStore(client);
    store.loadSnapshot(createSampleSnapshot());
    transport.onInvoke("catalog_list", () => []);
    transport.onInvoke("package_list_all", () => []);
    transport.onInvoke("world_get_snapshot", () => createSampleSnapshot());
  });

  it("the drawer is a modal dialog that takes, keeps and gives back focus", async () => {
    const opener = document.createElement("button");
    opener.textContent = "open";
    document.body.appendChild(opener);
    const host = new BsDrawerHost();
    host.store = store;
    host.client = client;
    document.body.appendChild(host);
    opener.focus();

    host.openPackageManager();
    await flush();
    const dialog = host.shadowRoot?.querySelector('[role="dialog"]') as HTMLElement;
    expect(dialog.getAttribute("aria-modal")).toBe("true");
    expect(dialog.getAttribute("aria-labelledby")).toBe("bs-drawer-title");
    // Focus moved to the dialog, which names itself by its title.
    expect(deepActiveElement()).toBe(dialog);

    // Tab from the last control wraps to the first; Shift+Tab from the first to the last.
    const closeBtn = host.shadowRoot?.querySelector<HTMLButtonElement>(
      '[data-action="close-drawer"]',
    );
    closeBtn?.focus();
    // Close is the first control in the drawer.
    window.dispatchEvent(new KeyboardEvent("keydown", { key: "Tab", shiftKey: true }));
    expect(deepActiveElement()).not.toBe(closeBtn);
    expect(deepActiveElement()).not.toBe(opener);
    window.dispatchEvent(new KeyboardEvent("keydown", { key: "Tab" }));
    expect(deepActiveElement()).toBe(closeBtn);

    host.close();
    expect(document.activeElement).toBe(opener);
  });

  it("the bot edit control shows on keyboard focus and has a name", () => {
    const roster = new BsBotRoster();
    roster.store = store;
    roster.client = client;
    document.body.appendChild(roster);
    const edit = roster.shadowRoot?.querySelector<HTMLButtonElement>("[data-edit-bot]");
    expect(edit?.tagName).toBe("BUTTON");
    expect(edit?.getAttribute("aria-label")).toMatch(/^Edit /);
    const css = roster.shadowRoot?.querySelector("style")?.textContent ?? "";
    expect(css).toContain(".bs-row-wrap:focus-within .bs-edit-trigger");
  });

  it("shared component CSS has focus rings and a reduced-motion variant", () => {
    expect(SHARED_COMPONENT_CSS).toContain(":focus-visible");
    expect(SHARED_COMPONENT_CSS).toContain("prefers-reduced-motion: reduce");
  });
});
