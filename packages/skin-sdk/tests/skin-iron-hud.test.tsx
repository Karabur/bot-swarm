// The Iron HUD skin (T7.2): `packages/bundled/skin-iron-hud`.
import { act, fireEvent, waitFor } from "@testing-library/react";
import { afterEach, describe, expect, it } from "vitest";
import { IronHud } from "../../bundled/skin-iron-hud/IronHud.js";
import {
  HELMET_HIT_POLYGON,
  parseEyeColor,
  rectToHitPolygon,
  resolveHudVisualState,
} from "../../bundled/skin-iron-hud/visual-state.js";
import type { ActivityKind, BotState, WorldSnapshot } from "../src/types.js";
import { callsOf, createTestSdk, need, renderWithSdk, type TestSdk } from "./harness.js";
import { createSampleSnapshot } from "./mock-ipc.js";

function idleSnapshot(): WorldSnapshot {
  const snapshot = createSampleSnapshot();
  snapshot.bots = snapshot.bots.map((bot) => ({ ...bot, state: "idle", activity: "idle" }));
  snapshot.sessions = [];
  return snapshot;
}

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
    drawerKind: () =>
      view.container
        .querySelector('[data-testid="drawer-backdrop"]')
        ?.getAttribute("data-drawer-kind") ?? null,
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

  it("reflects Bot state in eye color and alert pill, and pulses eyes unless throttled or reduced-motion", async () => {
    const sdk = createTestSdk();
    sdk.transport.onInvoke("plugin_get_settings", () => ({
      plugin_id: "bundled.skin-iron-hud",
      schema: {},
      values: { eye_idle_color: "#22d3ee" },
    }));
    const view = mountHud(sdk);
    const pill = () => view.container.querySelector('[data-testid="hud-alert-pill"]');

    await waitFor(() => expect(view.eyeFill()).toBe("#22d3ee"));
    expect(pill()).toBeNull();

    setMainBotState(sdk, "working", "editing");
    expect(view.eyeFill()).toBe("#f5a623");
    await waitFor(() => expect(view.eyeOpacity()).not.toBe("1"));

    // 0 FPS pauses the pulse.
    act(() => sdk.store.applyPowerThrottle({ target_fps: 0, reason: "occluded" }));
    expect(view.root.dataset.animation).toBe("paused");
    expect(view.eyeOpacity()).toBe("1");

    // Needs input switches eyes to crimson with alert pill.
    setMainBotState(sdk, "needs_input", "waiting_human");
    expect(view.eyeFill()).toBe("#f05a5a");
    expect(pill()?.textContent).toBe("1");
    view.unmount();

    // prefers-reduced-motion keeps animation paused.
    mockReducedMotion(true);
    const reduced = mountHud(createTestSdk(), createSampleSnapshot());
    expect(reduced.root.dataset.animation).toBe("paused");
    expect(reduced.eyeOpacity()).toBe("1");
  });

  it("opens drawers, toggles toolbar, and handles drag, hide, skin switch, hit regions, and settings save", async () => {
    const sdk = createTestSdk();
    sdk.transport.onInvoke("catalog_list", () => []);
    sdk.transport.onInvoke("plugin_get_settings", () => ({
      plugin_id: "bundled.skin-iron-hud",
      schema: { eye_idle_color: { type: "string", label: "Idle Eye Glow Color" } },
      values: { eye_idle_color: "#38bdf8" },
    }));
    sdk.transport.onInvoke("plugin_save_settings", () => null);
    const view = mountHud(sdk, createSampleSnapshot());

    // Toolbar toggle updates hit regions.
    const published = callsOf(sdk, "skin_set_hit_regions").length;
    view.click('[data-action="toggle-hud-menu"]');
    expect(view.container.querySelector('[data-testid="hud-popover"]')).toBeNull();
    expect(callsOf(sdk, "skin_set_hit_regions").length).toBe(published + 1);
    view.click('[data-action="toggle-hud-menu"]');

    // Drag only on primary button; hide & switch skin invoke Core commands.
    const handle = need(view.container, '[data-action="drag-hud"]');
    fireEvent.mouseDown(handle, { button: 2 });
    expect(callsOf(sdk, "skin_window_start_drag")).toHaveLength(0);
    fireEvent.mouseDown(handle, { button: 0 });
    expect(callsOf(sdk, "skin_window_start_drag")).toHaveLength(1);

    view.click('[data-action="hide-hud"]');
    expect(callsOf(sdk, "skin_window_hide")).toHaveLength(1);
    view.click('[data-action="switch-to-dashboard"]');
    expect(callsOf(sdk, "skin_activate")).toEqual([{ skin_id: "bundled.skin-classic-dashboard" }]);

    // Drawers expand hit region to full window and restore on close.
    view.click('[data-action="open-chat"]');
    expect(view.drawerKind()).toBe("bot_chat");
    expect(view.hitPolygons()).toHaveLength(2);
    view.click('[data-action="open-workflows"]');
    expect(view.drawerKind()).toBe("workflow_launcher");
    view.click('[data-action="open-tasks"]');
    expect(view.drawerKind()).toBe("session_inspector");

    // Saving HUD settings updates idle eye color live.
    view.click('[data-action="open-hud-settings"]');
    const input = await waitFor(() =>
      need<HTMLInputElement>(view.container, '[data-setting-input="eye_idle_color"]'),
    );
    fireEvent.change(input, { target: { value: "#22c55e" } });
    view.click('[data-action="save-settings"]');
    await waitFor(() =>
      expect(callsOf(sdk, "plugin_save_settings")).toEqual([
        { plugin_id: "bundled.skin-iron-hud", values: { eye_idle_color: "#22c55e" } },
      ]),
    );

    view.click('[data-action="close-drawer"]');
    expect(view.hitPolygons()).toEqual([HELMET_HIT_POLYGON]);
  });
});

describe("skin-iron-hud helpers", () => {
  it("prioritizes error > needs_input > working > idle", () => {
    const { bots, sessions } = createSampleSnapshot();
    expect(resolveHudVisualState(bots, sessions)).toMatchObject({ status: "needs_input", alertCount: 1 });
    expect(resolveHudVisualState(bots, [])).toMatchObject({ status: "working", eyeColor: "#f5a623" });
    expect(resolveHudVisualState([{ ...bots[0], state: "error" }], sessions).status).toBe("error");
    expect(resolveHudVisualState([], [], "#123456")).toEqual({
      status: "idle",
      eyeColor: "#123456",
      pulse: false,
      alertCount: 0,
    });
  });

  it("validates hex eye colors and clamps hit polygons to 0..1", () => {
    expect(parseEyeColor(" #22c55e ")).toBe("#22c55e");
    expect(parseEyeColor("#abc")).toBe("#abc");
    expect(parseEyeColor("green")).toBeNull();
    expect(parseEyeColor("#12345")).toBeNull();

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
