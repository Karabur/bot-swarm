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

/** The sample World with a second Project and an automation Session. */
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

/**
 * Puts a test double in place of the frame timer of the browser. The result holds the frames
 * that wait to run: it is empty when no animation loop runs.
 */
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

/** What the live region says for each entity of `layout` when the keyboard selects it. */
function announcements(layout: WorldLayout): string[] {
  const count = layout.entities.length;
  return layout.entities.map(
    (entity, index) => `${entity.label}: ${entity.intentTooltip} (${index + 1} of ${count})`,
  );
}

function entityOf(layout: WorldLayout, id: string): WorldRenderEntity {
  const entity = layout.entities.find((e) => e.id === id);
  if (!entity) throw new Error(`no entity ${id}`);
  return entity;
}

interface MountOptions {
  snapshot?: WorldSnapshot;
  mountsByProject?: Record<string, ContextMountSpec[]>;
  reducedMotion?: boolean;
}

function mountIslands(options: MountOptions = {}) {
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
  // happy-dom has no 2D context, so the engine draws nothing; the tests read the world from
  // the live region. The canvas has no size on the page either, so a point of the world is
  // the same point of the window.
  const canvas = need<HTMLCanvasElement>(view.container, '[role="application"]');
  const live = need(view.container, '[data-testid="rpg-live"]');
  const press = (key: string): boolean => fireEvent.keyDown(canvas, { key });
  return {
    ...view,
    sdk,
    canvas,
    /** The frames that wait to run. Empty: the animation loop does not run. */
    frames,
    press,
    announcement: (): string => live.textContent ?? "",
    /** Selects each entity of the map in turn with the keyboard. Returns what the live region says for each. */
    walkMap: (): string[] => {
      press("Home");
      const said = [live.textContent ?? ""];
      const count = Number(/of (\d+)\)$/.exec(said[0])?.[1]);
      for (let i = 1; i < count; i += 1) {
        press("ArrowRight");
        said.push(live.textContent ?? "");
      }
      return said;
    },
    clickEntity: (entity: WorldRenderEntity): boolean =>
      fireEvent.click(canvas, { clientX: entity.x, clientY: entity.y }),
    click: (selector: string): boolean => fireEvent.click(need(view.container, selector)),
    animation: (): string | null =>
      need(view.container, "[data-animation]").getAttribute("data-animation"),
    /** The kind of the open drawer panel, or null. */
    drawerKind: (): string | null =>
      view.container
        .querySelector('[data-testid="drawer-backdrop"]')
        ?.getAttribute("data-drawer-kind") ?? null,
    drawerTitle: (): string | null =>
      view.container.querySelector('[role="dialog"] h2')?.textContent ?? null,
  };
}

afterEach(() => {
  vi.unstubAllGlobals();
  window.matchMedia = originalMatchMedia;
});

describe("computeWorldLayout", () => {
  it("lays out the places, Bots, Sessions, subagents and flows of a Project", () => {
    const layout = computeWorldLayout(twoProjectSnapshot(), "proj_acme", ACME_MOUNTS);
    const ofKind = (kind: WorldRenderEntity["kind"]): WorldRenderEntity[] =>
      layout.entities.filter((e) => e.kind === kind);

    expect(layout.projectId).toBe("proj_acme");
    expect(ofKind("command_tent")).toHaveLength(1);
    expect(ofKind("quest_board")).toHaveLength(1);
    expect(ofKind("portal")).toHaveLength(3);
    expect(ofKind("hero")).toHaveLength(2);
    expect(ofKind("watchtower")).toHaveLength(1);
    expect(ofKind("minion")).toHaveLength(1);
    expect(layout.projectiles.length).toBeGreaterThanOrEqual(1);

    // A Task is a monster. Its health is the work that is left.
    const monster = entityOf(layout, "sess_task_1");
    expect(monster.kind).toBe("monster");
    expect(monster.hp).toBeCloseTo(0.35, 2);
  });

  it("uses the first Project when none is selected", () => {
    expect(computeWorldLayout(twoProjectSnapshot()).projectId).toBe("proj_acme");
  });
});

describe("skin-rpg-islands", () => {
  it("shows the world of the first Project, with its context mounts as portals", () => {
    const snapshot = twoProjectSnapshot();
    const view = mountIslands({ snapshot, mountsByProject: { proj_acme: ACME_MOUNTS } });

    const said = view.walkMap();
    expect(said).toEqual(announcements(computeWorldLayout(snapshot, "proj_acme", ACME_MOUNTS)));
    expect(said.filter((text) => text.startsWith("SSH:staging.internal"))).toHaveLength(1);
    expect(said.filter((text) => text.includes("Mystic Portal"))).toHaveLength(3);
    expect(said.filter((text) => text.includes("Watchtower: "))).toHaveLength(1);
  });

  it("takes a subagent off the map when it completes", () => {
    const view = mountIslands({ snapshot: twoProjectSnapshot() });
    const minions = (): string[] => view.walkMap().filter((text) => text.includes("Minion "));
    expect(minions()).toHaveLength(1);

    act(() =>
      view.sdk.store.applyDelta({
        type: "entity_upserted",
        entity: {
          entity_kind: "subagent",
          id: "sub_root",
          session_id: "sess_task_1",
          parent_subagent_id: null,
          role: "test-runner",
          state: "completed",
          activity: "idle",
        },
      }),
    );
    expect(minions()).toHaveLength(0);
  });

  it("pauses the animation loop while Core allows 0 FPS, and stops it on unmount", () => {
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
  });

  it("prefers-reduced-motion stops the animation loop", () => {
    const view = mountIslands({ reducedMotion: true });
    expect(view.animation()).toBe("paused");
    expect(view.frames.size).toBe(0);

    // A World change does not start it again.
    act(() => view.sdk.store.applyPowerThrottle({ target_fps: 30 }));
    expect(view.animation()).toBe("paused");
    expect(view.frames.size).toBe(0);
  });

  it("opens the panel of a clicked entity", () => {
    const snapshot = twoProjectSnapshot();
    const view = mountIslands({ snapshot, mountsByProject: { proj_acme: ACME_MOUNTS } });
    const layout = computeWorldLayout(snapshot, "proj_acme", ACME_MOUNTS);
    expect(view.drawerKind()).toBeNull();

    view.clickEntity(entityOf(layout, "quest_board"));
    expect(view.drawerKind()).toBe("workflow_launcher");

    view.clickEntity(entityOf(layout, "sess_task_1"));
    expect(view.drawerKind()).toBe("session_inspector");
    expect(view.drawerTitle()).toContain("sess_task_1");

    view.clickEntity(entityOf(layout, "bot_reviewer"));
    expect(view.drawerKind()).toBe("bot_chat");
    expect(view.drawerTitle()).toContain("bot_reviewer");

    // The Command Tent is the chat of the first Bot of the Project.
    view.clickEntity(entityOf(layout, "command_tent"));
    expect(view.drawerKind()).toBe("bot_chat");
    expect(view.drawerTitle()).toContain("bot_main");

    view.clickEntity(entityOf(layout, "portal_0"));
    expect(view.drawerKind()).toBe("context_manager");
    expect(view.drawerTitle()).toContain("proj_acme");

    view.clickEntity(entityOf(layout, "sess_auto_1"));
    expect(view.drawerKind()).toBe("session_inspector");
    expect(view.drawerTitle()).toContain("sess_auto_1");
  });

  it("opens no panel for a click on empty ground", () => {
    const view = mountIslands();
    fireEvent.click(view.canvas, { clientX: 5, clientY: 5 });
    expect(view.drawerKind()).toBeNull();
  });

  it("shows the island of the clicked Project tab", () => {
    const snapshot = twoProjectSnapshot();
    const view = mountIslands({ snapshot, mountsByProject: { proj_acme: ACME_MOUNTS } });
    const pressed = (projectId: string): string | null =>
      need(view.container, `[data-island-project-id="${projectId}"]`).getAttribute("aria-pressed");
    expect(need(view.container, '[role="group"]').getAttribute("aria-label")).toBe("Projects");
    const tab = need<HTMLButtonElement>(view.container, '[data-island-project-id="proj_mobile"]');
    expect(tab.textContent).toBe("🏝 Mobile App");
    expect(tab.title).toBe("Project: Mobile App");
    expect(pressed("proj_acme")).toBe("true");
    expect(pressed("proj_mobile")).toBe("false");

    fireEvent.click(tab);
    expect(pressed("proj_acme")).toBe("false");
    expect(pressed("proj_mobile")).toBe("true");
    expect(tab.getAttribute("data-active")).toBe("true");
    // The new island has no Bots, Sessions or portals of the first Project.
    expect(view.walkMap()).toEqual(announcements(computeWorldLayout(snapshot, "proj_mobile")));

    // The panels are those of the selected Project.
    view.click('[data-action="open-portals"]');
    expect(view.drawerTitle()).toContain("proj_mobile");
  });

  it("opens the panels of the quick actions, each with a name in Bot Swarm's terms", () => {
    const view = mountIslands();
    const actions = [
      ["open-quest-board", "Quest Board", "Workflows", "workflow_launcher"],
      ["open-portals", "Portals", "Project context mounts", "context_manager"],
      ["open-hero-editor", "Hero Sheet", "Edit Bot", "bot_editor"],
      ["open-packages", "Packages", "Packages and skins", "package_manager"],
    ];
    for (const [action, label, meaning, drawerKind] of actions) {
      const button = need<HTMLButtonElement>(view.container, `[data-action="${action}"]`);
      expect(button.textContent).toBe(label);
      expect(button.title).toBe(meaning);
      expect(button.getAttribute("aria-label")).toBe(`${label}: ${meaning}`);
      fireEvent.click(button);
      expect(view.drawerKind()).toBe(drawerKind);
    }
  });

  it("shows the tooltip of the entity under the mouse", () => {
    const view = mountIslands();
    const tooltip = need<HTMLElement>(view.container, '[data-testid="rpg-tooltip"]');
    const tent = entityOf(computeWorldLayout(createSampleSnapshot()), "command_tent");
    expect(tooltip.style.display).toBe("");

    fireEvent.mouseMove(view.canvas, { clientX: tent.x, clientY: tent.y });
    expect(tooltip.textContent).toBe("Open Command Tent Chat");
    expect(tooltip.style.display).toBe("block");
    expect(tooltip.style.left).toBe(`${tent.x + 12}px`);
    expect(tooltip.style.top).toBe(`${tent.y + 12}px`);

    fireEvent.mouseMove(view.canvas, { clientX: 5, clientY: 5 });
    expect(tooltip.style.display).toBe("");
  });
});

describe("skin-rpg-islands accessibility (review-3 U22)", () => {
  it("the world map works from the keyboard", () => {
    const view = mountIslands();
    const layout = computeWorldLayout(createSampleSnapshot());
    expect(view.canvas.tabIndex).toBe(0);
    expect(view.canvas.getAttribute("aria-roledescription")).toBe("world map");
    expect(view.canvas.getAttribute("aria-label")).toContain("Arrow keys");
    expect(need(view.container, '[data-testid="rpg-live"]').getAttribute("aria-live")).toBe(
      "polite",
    );
    expect(view.announcement()).toBe("");

    // The first arrow key selects the first entity, and the live region reads it out.
    view.press("ArrowRight");
    expect(view.announcement()).toContain(layout.entities[0].label);
    expect(view.announcement()).toBe(announcements(layout)[0]);

    // Walk to the quest board and open it with Enter.
    for (let i = 0; i < layout.entities.length; i += 1) {
      if (view.announcement().startsWith("Quest Board")) break;
      view.press("ArrowRight");
    }
    expect(view.announcement()).toContain("Quest Board");
    expect(view.drawerKind()).toBeNull();
    view.press("Enter");
    expect(view.drawerKind()).toBe("workflow_launcher");
  });

  it("moves back, wraps around, jumps home and clears the selection", () => {
    const view = mountIslands();
    const said = announcements(computeWorldLayout(createSampleSnapshot()));

    // With no selection, a step back selects the last entity; a step forward wraps to the first.
    view.press("ArrowLeft");
    expect(view.announcement()).toBe(said.at(-1));
    view.press("ArrowDown");
    expect(view.announcement()).toBe(said[0]);
    view.press("ArrowUp");
    expect(view.announcement()).toBe(said.at(-1));
    view.press("Home");
    expect(view.announcement()).toBe(said[0]);

    view.press("Escape");
    expect(view.announcement()).toBe("");
    // Nothing is selected, so Space opens nothing.
    view.press(" ");
    expect(view.drawerKind()).toBeNull();

    // Space opens the selected entity: the Command Tent.
    view.press("ArrowRight");
    view.press(" ");
    expect(view.drawerKind()).toBe("bot_chat");
  });
});
