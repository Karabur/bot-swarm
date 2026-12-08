// The RPG Islands skin (T7.3): `packages/bundled/skin-rpg-islands`.
import { act, fireEvent } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { RpgIslands } from "../../bundled/skin-rpg-islands/RpgIslands.js";
import {
  computeWorldLayout,
  type WorldLayout,
  type WorldRenderEntity,
} from "../../bundled/skin-rpg-islands/world-canvas.js";
import type { ContextMountSpec, WorldSnapshot } from "../src/index.js";
import { createTestSdk, need, renderWithSdk } from "./harness.js";
import { createSampleSnapshot } from "./mock-ipc.js";

const ACME_MOUNTS: ContextMountSpec[] = [
  { kind: "ssh_dir", host: "staging.internal", path: "/srv/app", credential: "{{BS_SECRET:ssh}}" },
  { kind: "google_drive", folder_id: "folder_1234", credential: "{{BS_SECRET:gdrive}}" },
  { kind: "linear", team: "ACME", credential: "{{BS_SECRET:linear}}" },
];

function twoProjectSnapshot(): WorldSnapshot {
  const snapshot = createSampleSnapshot();
  snapshot.projects.push({
    id: "proj_mobile",
    name: "Mobile App",
    node_id: "node_local",
    pending_config_trust: false,
  });
  snapshot.sessions.push({
    id: "sess_auto_1",
    kind: "automation",
    node_id: "node_local",
    project_id: "proj_acme",
    bot_id: "bot_reviewer",
    title: "Nightly PR Guard",
    state: "acting",
    activity: "testing",
    dag_steps: [],
    created_at_ms: 100,
    updated_at_ms: 200,
  });
  return snapshot;
}

function stubAnimationFrames(): Map<number, FrameRequestCallback> {
  const waiting = new Map<number, FrameRequestCallback>();
  let lastId = 0;
  vi.stubGlobal("requestAnimationFrame", (callback: FrameRequestCallback): number => {
    lastId += 1;
    waiting.set(lastId, callback);
    return lastId;
  });
  vi.stubGlobal("cancelAnimationFrame", (id: number): void => {
    waiting.delete(id);
  });
  return waiting;
}

const originalMatchMedia = window.matchMedia;

function mockReducedMotion(matches: boolean): void {
  window.matchMedia = ((query: string) => ({
    matches: query.includes("prefers-reduced-motion") ? matches : false,
    media: query,
    addEventListener: () => {},
    removeEventListener: () => {},
  })) as unknown as typeof window.matchMedia;
}

function entityOf(layout: WorldLayout, id: string): WorldRenderEntity {
  const entity = layout.entities.find((e) => e.id === id);
  if (!entity) throw new Error(`no entity ${id}`);
  return entity;
}

function mountIslands(
  options: {
    snapshot?: WorldSnapshot;
    mountsByProject?: Record<string, ContextMountSpec[]>;
    reducedMotion?: boolean;
  } = {},
) {
  const frames = stubAnimationFrames();
  mockReducedMotion(options.reducedMotion ?? false);
  const sdk = createTestSdk();
  if (options.snapshot) sdk.store.loadSnapshot(options.snapshot);
  sdk.transport.onInvoke("catalog_list", () => []);
  sdk.transport.onInvoke("package_list_all", () => []);
  sdk.transport.onInvoke("bot_read_workspace", (args) => ({
    bot_id: String(args?.bot_id),
    soul_md: "# Soul",
    agents_md: "# Agents",
    bot_toml: 'name = "Main"\n',
    recent_memories: [],
  }));
  const view = renderWithSdk(<RpgIslands mountsByProject={options.mountsByProject} />, sdk);
  const canvas = need<HTMLCanvasElement>(view.container, '[role="application"]');
  const live = need(view.container, '[data-testid="rpg-live"]');
  const press = (key: string) => fireEvent.keyDown(canvas, { key });
  return {
    ...view,
    sdk,
    canvas,
    frames,
    press,
    announcement: () => live.textContent ?? "",
    clickEntity: (entity: WorldRenderEntity) =>
      fireEvent.click(canvas, { clientX: entity.x, clientY: entity.y }),
    click: (selector: string) => fireEvent.click(need(view.container, selector)),
    animation: () => need(view.container, "[data-animation]").getAttribute("data-animation"),
    drawerKind: () =>
      view.container
        .querySelector('[data-testid="drawer-backdrop"]')
        ?.getAttribute("data-drawer-kind") ?? null,
    drawerTitle: () => view.container.querySelector('[role="dialog"] h2')?.textContent ?? null,
  };
}

afterEach(() => {
  vi.unstubAllGlobals();
  window.matchMedia = originalMatchMedia;
});

describe("computeWorldLayout", () => {
  it("lays out places, Bots, Sessions, subagents, portals, and flows of a Project", () => {
    const layout = computeWorldLayout(twoProjectSnapshot(), "proj_acme", ACME_MOUNTS);
    const ofKind = (kind: WorldRenderEntity["kind"]) => layout.entities.filter((e) => e.kind === kind);

    expect(layout.projectId).toBe("proj_acme");
    expect(ofKind("portal")).toHaveLength(3);
    expect(ofKind("hero")).toHaveLength(2);
    expect(ofKind("watchtower")).toHaveLength(1);
    expect(ofKind("minion")).toHaveLength(1);
    expect(entityOf(layout, "sess_task_1")).toMatchObject({ kind: "monster" });
    expect(entityOf(layout, "sess_task_1").hp).toBeCloseTo(0.35, 2);
    expect(computeWorldLayout(twoProjectSnapshot()).projectId).toBe("proj_acme");
  });
});

describe("skin-rpg-islands", () => {
  it("pauses animation on 0 FPS, prefers-reduced-motion, and unmount", () => {
    const view = mountIslands();
    expect(view.animation()).toBe("running");
    expect(view.frames.size).toBe(1);

    act(() => view.sdk.store.applyPowerThrottle({ target_fps: 0, reason: "occluded" }));
    expect(view.animation()).toBe("paused");
    expect(view.frames.size).toBe(0);

    act(() => view.sdk.store.applyPowerThrottle({ target_fps: 30 }));
    expect(view.animation()).toBe("running");
    expect(view.frames.size).toBe(1);

    view.unmount();
    expect(view.frames.size).toBe(0);

    const reduced = mountIslands({ reducedMotion: true });
    expect(reduced.animation()).toBe("paused");
    expect(reduced.frames.size).toBe(0);
    act(() => reduced.sdk.store.applyPowerThrottle({ target_fps: 30 }));
    expect(reduced.frames.size).toBe(0);
  });

  it("opens the right drawer for clicked entities and ignores clicks on empty ground", () => {
    const snapshot = twoProjectSnapshot();
    const view = mountIslands({ snapshot, mountsByProject: { proj_acme: ACME_MOUNTS } });
    const layout = computeWorldLayout(snapshot, "proj_acme", ACME_MOUNTS);

    fireEvent.click(view.canvas, { clientX: 5, clientY: 5 });
    expect(view.drawerKind()).toBeNull();

    view.clickEntity(entityOf(layout, "quest_board"));
    expect(view.drawerKind()).toBe("workflow_launcher");

    view.clickEntity(entityOf(layout, "sess_task_1"));
    expect(view.drawerKind()).toBe("session_inspector");
    expect(view.drawerTitle()).toContain("sess_task_1");

    view.clickEntity(entityOf(layout, "bot_reviewer"));
    expect(view.drawerKind()).toBe("bot_chat");
    expect(view.drawerTitle()).toContain("bot_reviewer");

    view.clickEntity(entityOf(layout, "command_tent"));
    expect(view.drawerTitle()).toContain("bot_main");

    view.clickEntity(entityOf(layout, "portal_0"));
    expect(view.drawerKind()).toBe("context_manager");

    view.clickEntity(entityOf(layout, "sess_auto_1"));
    expect(view.drawerTitle()).toContain("sess_auto_1");
  });

  it("switches Project islands, clears stale keyboard announcement, and opens quick-action drawers", () => {
    const view = mountIslands({ snapshot: twoProjectSnapshot(), mountsByProject: { proj_acme: ACME_MOUNTS } });
    view.press("ArrowRight");
    expect(view.announcement()).not.toBe("");

    view.click('[data-island-project-id="proj_mobile"]');
    expect(view.announcement()).toBe("");

    view.click('[data-action="open-portals"]');
    expect(view.drawerKind()).toBe("context_manager");
    expect(view.drawerTitle()).toContain("proj_mobile");

    view.click('[data-action="open-quest-board"]');
    expect(view.drawerKind()).toBe("workflow_launcher");
    view.click('[data-action="open-hero-editor"]');
    expect(view.drawerKind()).toBe("bot_editor");
    view.click('[data-action="open-packages"]');
    expect(view.drawerKind()).toBe("package_manager");
  });

  it("shows hover tooltip on entity and clears it on empty ground or mouseLeave", () => {
    const view = mountIslands();
    const tooltip = need<HTMLElement>(view.container, '[data-testid="rpg-tooltip"]');
    const tent = entityOf(computeWorldLayout(createSampleSnapshot()), "command_tent");

    fireEvent.mouseMove(view.canvas, { clientX: tent.x, clientY: tent.y });
    expect(tooltip.textContent).toBe("Open Command Tent Chat");
    expect(tooltip.style.display).toBe("block");

    fireEvent.mouseLeave(view.canvas);
    expect(tooltip.style.display).toBe("");
  });

  it("navigates and activates entities via keyboard (arrows, wrap, Home, Enter/Space, Escape)", () => {
    const view = mountIslands();
    const entities = computeWorldLayout(createSampleSnapshot()).entities;

    view.press("ArrowLeft");
    expect(view.announcement()).toContain(entities.at(-1)!.label);

    view.press("ArrowDown");
    expect(view.announcement()).toContain(entities[0].label);

    view.press("Escape");
    expect(view.announcement()).toBe("");
    view.press(" ");
    expect(view.drawerKind()).toBeNull();

    view.press("Home");
    view.press(" ");
    expect(view.drawerKind()).toBe("bot_chat");

    // Step to Quest Board and open with Enter.
    for (let i = 0; i < entities.length && !view.announcement().startsWith("Quest Board"); i += 1) {
      view.press("ArrowRight");
    }
    view.press("Enter");
    expect(view.drawerKind()).toBe("workflow_launcher");
  });
});
