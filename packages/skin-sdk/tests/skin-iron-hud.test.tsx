// The Iron HUD skin (T7.2): `packages/bundled/skin-iron-hud`.
import { act, fireEvent, waitFor } from "@testing-library/react";
import { afterEach, describe, expect, it } from "vitest";
import { IronHud } from "../../bundled/skin-iron-hud/IronHud.js";
import {
  HELMET_HIT_POLYGON,
  rectToHitPolygon,
} from "../../bundled/skin-iron-hud/hit-polygons.js";
import {
  parseEyeColor,
  resolveHudVisualState,
} from "../../bundled/skin-iron-hud/visual-state.js";
import type { ActivityKind, BotState, WorldSnapshot } from "../src/types.js";
import { callsOf, createTestSdk, need, renderWithSdk, type TestSdk } from "./harness.js";
import { createSampleSnapshot } from "./mock-ipc.js";

/** The sample World with no work in it: all Bots are idle and there are no Sessions. */
function idleSnapshot(): WorldSnapshot {
  const snapshot = createSampleSnapshot();
  snapshot.bots = snapshot.bots.map((bot) => ({ ...bot, state: "idle", activity: "idle" }));
  snapshot.sessions = [];
  return snapshot;
}

/** Renders the HUD over `snapshot`. Give answers to Core commands on `sdk` before the call. */
function mountHud(sdk: TestSdk = createTestSdk(), snapshot: WorldSnapshot = idleSnapshot()) {
  sdk.store.loadSnapshot(snapshot);
  const view = renderWithSdk(<IronHud />, sdk);
  return {
    ...view,
    sdk,
    root: need<HTMLElement>(view.container, "[data-hud-status]"),
    click: (selector: string) => fireEvent.click(need(view.container, selector)),
    eyeFill: () => need(view.container, "#eye-left").getAttribute("fill"),
    eyeOpacity: () => need(view.container, "#eye-left").getAttribute("opacity"),
    /** The kind of the open drawer panel, or null. */
    drawerKind: () =>
      view.container
        .querySelector('[data-testid="drawer-backdrop"]')
        ?.getAttribute("data-drawer-kind") ?? null,
    /** The polygons of the last `skin_set_hit_regions` call. */
    hitPolygons: () => callsOf(sdk, "skin_set_hit_regions").at(-1)?.polygons as unknown[],
  };
}

function setMainBotState(sdk: TestSdk, state: BotState, activity: ActivityKind): void {
  act(() =>
    sdk.store.applyDelta({
      type: "entity_upserted",
      entity: {
        entity_kind: "bot",
        id: "bot_main",
        node_id: "node_local",
        project_id: "proj_acme",
        name: "Main",
        state,
        activity,
        paused: false,
      },
    }),
  );
}

function mockReducedMotion(matches: boolean): void {
  window.matchMedia = ((query: string) => ({
    matches: query.includes("prefers-reduced-motion") ? matches : false,
    media: query,
    addEventListener: () => {},
    removeEventListener: () => {},
  })) as unknown as typeof window.matchMedia;
}

describe("skin-iron-hud", () => {
  const originalMatchMedia = window.matchMedia;

  afterEach(() => {
    window.matchMedia = originalMatchMedia;
  });

  it("publishes the helmet polygon as the hit region", () => {
    const view = mountHud();
    expect(callsOf(view.sdk, "skin_set_hit_regions")[0]).toEqual({
      polygons: [HELMET_HIT_POLYGON],
    });
    for (const [x, y] of HELMET_HIT_POLYGON) {
      expect(x).toBeGreaterThanOrEqual(0);
      expect(x).toBeLessThanOrEqual(1);
      expect(y).toBeGreaterThanOrEqual(0);
      expect(y).toBeLessThanOrEqual(1);
    }
  });

  it("shows the state of the Bots in the eye color and the alert pill", async () => {
    const sdk = createTestSdk();
    sdk.transport.onInvoke("plugin_get_settings", () => ({
      plugin_id: "bundled.skin-iron-hud",
      schema: {},
      values: { eye_idle_color: "#22d3ee" },
    }));
    const view = mountHud(sdk);
    const pill = (): Element | null =>
      view.container.querySelector('[data-testid="hud-alert-pill"]');

    // Idle: the color of the `eye_idle_color` setting, on the eyes and the arc core.
    await waitFor(() => expect(view.eyeFill()).toBe("#22d3ee"));
    expect(need(view.container, "#eye-right").getAttribute("fill")).toBe("#22d3ee");
    expect(need(view.container, "#arc-core").getAttribute("fill")).toBe("#22d3ee");
    expect(view.root.dataset.hudStatus).toBe("idle");
    expect(pill()).toBeNull();

    // A Bot works: amber.
    setMainBotState(sdk, "working", "editing");
    expect(view.eyeFill()).toBe("#f5a623");
    expect(view.root.dataset.hudStatus).toBe("working");

    // A Bot needs the user: crimson, and the alert pill counts it.
    setMainBotState(sdk, "needs_input", "waiting_human");
    expect(view.eyeFill()).toBe("#f05a5a");
    expect(view.root.dataset.hudStatus).toBe("needs_input");
    expect(pill()?.textContent).toBe("1");
  });

  it("pulses the eyes while a Bot works, and stops when Core asks for 0 FPS", async () => {
    const view = mountHud();
    expect(view.root.dataset.animation).toBe("running");
    expect(view.eyeOpacity()).toBe("1");

    setMainBotState(view.sdk, "working", "editing");
    await waitFor(() => expect(view.eyeOpacity()).not.toBe("1"));
    const opacity = Number(view.eyeOpacity());
    expect(opacity).toBeGreaterThanOrEqual(0.65);
    expect(opacity).toBeLessThan(1);
    expect(need(view.container, "#eye-right").getAttribute("opacity")).toBe(view.eyeOpacity());

    act(() => view.sdk.store.applyPowerThrottle({ target_fps: 0, reason: "occluded" }));
    expect(view.root.dataset.animation).toBe("paused");
    expect(view.eyeOpacity()).toBe("1");

    act(() => view.sdk.store.applyPowerThrottle({ target_fps: 30 }));
    expect(view.root.dataset.animation).toBe("running");
  });

  it("does not pulse the eyes for a user who asks for less motion (review-3 U22)", () => {
    mockReducedMotion(true);
    const view = mountHud(createTestSdk(), createSampleSnapshot());
    expect(view.root.dataset.hudStatus).not.toBe("idle");
    expect(view.root.dataset.animation).toBe("paused");
    expect(view.eyeOpacity()).toBe("1");
  });

  it("opens the chat, the workflows and the Tasks in the drawer", () => {
    const sdk = createTestSdk();
    sdk.transport.onInvoke("catalog_list", () => []);
    const view = mountHud(sdk, createSampleSnapshot());
    expect(view.drawerKind()).toBeNull();

    view.click('[data-action="open-chat"]');
    expect(view.drawerKind()).toBe("bot_chat");
    view.click('[data-action="open-workflows"]');
    expect(view.drawerKind()).toBe("workflow_launcher");
    view.click('[data-action="open-tasks"]');
    expect(view.drawerKind()).toBe("session_inspector");
  });

  it("hides and shows the toolbar on a click on the helmet", () => {
    const view = mountHud();
    const helmet = need(view.container, '[data-action="toggle-hud-menu"]');
    const toolbar = (): Element | null =>
      view.container.querySelector('[data-testid="hud-popover"]');
    expect(helmet.getAttribute("aria-label")).toBe("Iron HUD");
    expect(helmet.getAttribute("aria-expanded")).toBe("true");
    expect(toolbar()).toBeTruthy();

    const published = callsOf(view.sdk, "skin_set_hit_regions").length;
    fireEvent.click(helmet);
    expect(helmet.getAttribute("aria-expanded")).toBe("false");
    expect(toolbar()).toBeNull();
    // The hit regions follow the toolbar.
    expect(callsOf(view.sdk, "skin_set_hit_regions").length).toBe(published + 1);

    fireEvent.click(helmet);
    expect(helmet.getAttribute("aria-expanded")).toBe("true");
    expect(toolbar()).toBeTruthy();
  });

  it("review-3 U11: the Iron HUD can be moved, hidden and configured", async () => {
    const sdk = createTestSdk();
    sdk.transport.onInvoke("plugin_get_settings", () => ({
      plugin_id: "bundled.skin-iron-hud",
      schema: { eye_idle_color: { type: "string", label: "Idle Eye Glow Color" } },
      values: { eye_idle_color: "#38bdf8" },
    }));
    sdk.transport.onInvoke("plugin_save_settings", () => null);
    const view = mountHud(sdk);

    // The drag handle starts a native window drag, with the main mouse button only.
    const handle = need(view.container, '[data-action="drag-hud"]');
    fireEvent.mouseDown(handle, { button: 2 });
    expect(callsOf(sdk, "skin_window_start_drag")).toHaveLength(0);
    fireEvent.mouseDown(handle, { button: 0 });
    expect(callsOf(sdk, "skin_window_start_drag")).toHaveLength(1);

    // The hide control hides the window.
    view.click('[data-action="hide-hud"]');
    expect(callsOf(sdk, "skin_window_hide")).toHaveLength(1);

    // The Dashboard control switches back to the Classic Dashboard skin.
    view.click('[data-action="switch-to-dashboard"]');
    expect(callsOf(sdk, "skin_activate")).toEqual([{ skin_id: "bundled.skin-classic-dashboard" }]);

    // The settings control opens the settings form of the HUD's own package.
    expect(view.hitPolygons()).toHaveLength(1);
    view.click('[data-action="open-hud-settings"]');
    expect(view.drawerKind()).toBe("plugin_settings");
    expect(need(view.container, "#bs-drawer-title").textContent).toBe("Iron HUD settings");
    // With a drawer open the whole window takes clicks.
    expect(view.hitPolygons()).toHaveLength(2);

    // A saved eye color shows on the helmet at once.
    const input = await waitFor(() =>
      need<HTMLInputElement>(view.container, '[data-setting-input="eye_idle_color"]'),
    );
    fireEvent.change(input, { target: { value: "#22c55e" } });
    view.click('[data-action="save-settings"]');
    await waitFor(() => expect(view.eyeFill()).toBe("#22c55e"));
    expect(callsOf(sdk, "plugin_save_settings")).toEqual([
      { plugin_id: "bundled.skin-iron-hud", values: { eye_idle_color: "#22c55e" } },
    ]);

    // Without the drawer, only the helmet takes clicks again (the toolbar has no size here).
    view.click('[data-action="close-drawer"]');
    expect(view.drawerKind()).toBeNull();
    expect(view.hitPolygons()).toEqual([HELMET_HIT_POLYGON]);
  });

  it("names the icon-only controls", () => {
    const view = mountHud();
    const settings = need<HTMLButtonElement>(view.container, '[data-action="open-hud-settings"]');
    expect(settings.getAttribute("aria-label")).toBe("Iron HUD settings");
    expect(settings.title).toBe("Iron HUD settings");
    const hide = need<HTMLButtonElement>(view.container, '[data-action="hide-hud"]');
    expect(hide.getAttribute("aria-label")).toBe("Hide the HUD");
    expect(hide.title).toContain("tray");
  });
});

describe("skin-iron-hud helpers", () => {
  it("resolveHudVisualState puts an error before a wait, and a wait before work", () => {
    const { bots, sessions } = createSampleSnapshot();
    // The sample World: a Bot works, and its chat waits for the user.
    expect(resolveHudVisualState(bots, sessions)).toMatchObject({
      status: "needs_input",
      eyeColor: "#f05a5a",
      pulse: true,
      alertCount: 1,
      activeTasks: 1,
    });
    expect(resolveHudVisualState(bots, [])).toMatchObject({
      status: "working",
      eyeColor: "#f5a623",
    });
    expect(resolveHudVisualState([{ ...bots[0], state: "error" }], sessions).status).toBe("error");
    expect(resolveHudVisualState([], [], "#123456")).toEqual({
      status: "idle",
      eyeColor: "#123456",
      pulse: false,
      alertCount: 0,
      activeTasks: 0,
    });
  });

  it("parseEyeColor accepts hex colors only", () => {
    expect(parseEyeColor(" #22c55e ")).toBe("#22c55e");
    expect(parseEyeColor("#abc")).toBe("#abc");
    expect(parseEyeColor("#11223344")).toBe("#11223344");
    expect(parseEyeColor("green")).toBeNull();
    expect(parseEyeColor("#12345")).toBeNull();
    expect(parseEyeColor(42)).toBeNull();
  });

  it("rectToHitPolygon normalizes a rectangle and keeps it inside the window", () => {
    expect(rectToHitPolygon({ left: 30, top: 180, right: 270, bottom: 360 }, 300, 360)).toEqual([
      [0.1, 0.5],
      [0.9, 0.5],
      [0.9, 1],
      [0.1, 1],
    ]);
    expect(rectToHitPolygon({ left: -10, top: -10, right: 400, bottom: 400 }, 300, 360)).toEqual([
      [0, 0],
      [1, 0],
      [1, 1],
      [0, 1],
    ]);
  });
});
