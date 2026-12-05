import { beforeEach, describe, expect, it, vi } from "vitest";

vi.mock("@bot-swarm/skin-sdk", () => import("../src/index.js"));
vi.mock("skin://sdk/index.js", () => import("../src/index.js"));

import {
  BsDrawerHost,
  WorldStore,
  SkinSdkClient,
  createSkinSdk,
  registerAllSkinSdkElements,
  setSkinIpcTransport,
} from "@bot-swarm/skin-sdk";
import { mountClassicDashboard } from "../../bundled/skin-classic-dashboard/skin.js";
import {
  HELMET_HIT_POLYGON,
  mountIronHud,
} from "../../bundled/skin-iron-hud/skin.js";
import { mountRpgIslands } from "../../bundled/skin-rpg-islands/skin.js";
import { MockIpcTransport, createSampleSnapshot } from "./mock-ipc.js";

describe("Bundled v1 skins (T7.1 - T7.3)", () => {
  let transport: MockIpcTransport;
  let client: SkinSdkClient;
  let store: WorldStore;
  let host: BsDrawerHost;

  beforeEach(() => {
    document.body.innerHTML = "";
    registerAllSkinSdkElements();
    transport = new MockIpcTransport();
    setSkinIpcTransport(transport);
    client = new SkinSdkClient(transport);
    store = new WorldStore(client);
    transport.onInvoke("world_get_snapshot", () => createSampleSnapshot());
    transport.onInvoke("catalog_list", () => []);
    transport.onInvoke("package_list_all", () => []);
    transport.onInvoke("bot_read_workspace", (args) => ({
      bot_id: String(args?.bot_id ?? "bot_main"),
      soul_md: "# Soul",
      agents_md: "# Agents",
      bot_toml: 'name = "Main"\nharness = "claude"\n',
      recent_memories: [],
    }));
    host = new BsDrawerHost();
  });

  it("T7.1 FR-U11 lint: skin-classic-dashboard has zero direct __TAURI__ or __TAURI_INTERNALS__ calls", async () => {
    const fsSpec = "node:" + "fs";
    const pathSpec = "node:" + "path";
    const fs = (await import(/* @vite-ignore */ fsSpec)) as {
      readFileSync(path: string, enc: string): string;
    };
    const path = (await import(/* @vite-ignore */ pathSpec)) as {
      resolve(...parts: string[]): string;
    };
    const cwd = (globalThis as unknown as { process: { cwd(): string } }).process.cwd();
    const base = cwd.endsWith("skin-sdk")
      ? path.resolve(cwd, "../bundled/skin-classic-dashboard")
      : path.resolve(cwd, "packages/bundled/skin-classic-dashboard");
    for (const file of ["skin.tsx", "skin.js", "index.html", "style.css", "test.ts"]) {
      const content = fs.readFileSync(path.resolve(base, file), "utf8");
      expect(content).not.toContain("__TAURI__");
      expect(content).not.toContain("__TAURI_INTERNALS__");
    }
  });

  it("T7.1: mounts skin-classic-dashboard with SDK panels and drawer triggers", async () => {
    const sdk = createSkinSdk({ client, store, drawerHost: host });
    await store.connect();

    const mount = document.createElement("div");
    document.body.appendChild(mount);
    mountClassicDashboard(mount, { sdk, autoConnect: false });

    expect(mount.querySelector("bs-node-project-switcher")).toBeTruthy();
    expect(mount.querySelector("bs-bot-roster")).toBeTruthy();
    expect(mount.querySelector("bs-chat-pane")).toBeTruthy();
    expect(mount.querySelector("bs-active-sessions-rail")).toBeTruthy();
    expect(mount.querySelector("bs-drawer-host")).toBeTruthy();
    // The shell grid has 3 columns; a 4th child wraps into a second row and shortens the panes.
    expect(mount.querySelector(".dash-shell")?.children.length).toBe(3);

    mount.querySelector<HTMLButtonElement>('[data-action="open-workflows"]')?.click();
    expect(host.state).toMatchObject({ open: true, kind: "workflow_launcher" });

    mount.querySelector<HTMLButtonElement>('[data-action="open-context"]')?.click();
    expect(host.state).toMatchObject({ open: true, kind: "context_manager" });

    mount.querySelector<HTMLButtonElement>('[data-action="open-packages"]')?.click();
    expect(host.state).toMatchObject({ open: true, kind: "package_manager" });

    // The footer is one row of four icon buttons; each has a name for tooltips and screen readers.
    const footerBtns = Array.from(
      mount.querySelectorAll<HTMLButtonElement>(".dash-sidebar-footer > button"),
    );
    expect(footerBtns.map((b) => b.dataset.action)).toEqual([
      "open-settings",
      "open-workflows",
      "open-context",
      "open-packages",
    ]);
    for (const btn of footerBtns) {
      expect(btn.querySelector("svg")).toBeTruthy();
      expect(btn.textContent).toBe("");
      expect(btn.getAttribute("aria-label")).toBe(btn.title);
      expect(btn.title.length).toBeGreaterThan(0);
    }

    // Settings opens the Core-owned window; the skin does not render settings itself.
    expect(transport.calls.some((c) => c.cmd === "settings_open_window")).toBe(false);
    mount.querySelector<HTMLButtonElement>('[data-action="open-settings"]')?.click();
    expect(transport.calls.filter((c) => c.cmd === "settings_open_window")).toHaveLength(1);
    expect(host.state).toMatchObject({ open: true, kind: "package_manager" });

    // The Bot editor ("Agent Soul") is still reachable from the roster's edit button.
    mount
      .querySelector("bs-bot-roster")
      ?.shadowRoot?.querySelector<HTMLButtonElement>("[data-edit-bot]")
      ?.click();
    expect(host.state).toMatchObject({ open: true, kind: "bot_editor" });

    const rail = mount.querySelector("bs-active-sessions-rail");
    rail?.shadowRoot
      ?.querySelector<HTMLButtonElement>('[data-session-id="sess_task_1"]')
      ?.click();
    expect(host.state).toMatchObject({ open: true, kind: "session_inspector" });
    store.disconnect();
  });

  it("T7.2: mounts skin-iron-hud, sets polygon hit regions, reacts to state & power-throttle", async () => {
    const idleSnap = createSampleSnapshot();
    idleSnap.bots = idleSnap.bots.map((b) => ({ ...b, state: "idle", activity: "idle" }));
    idleSnap.sessions = [];
    transport.onInvoke("world_get_snapshot", () => idleSnap);
    transport.onInvoke("plugin_get_settings", () => ({
      plugin_id: "bundled.skin-iron-hud",
      schema: {},
      values: { eye_idle_color: "#22d3ee" },
    }));

    const sdk = createSkinSdk({ client, store, drawerHost: host });
    await store.connect();

    const mount = document.createElement("div");
    document.body.appendChild(mount);
    const ctrl = mountIronHud(mount, { sdk, autoConnect: false });

    const hitCall = transport.calls.find((c) => c.cmd === "skin_set_hit_regions");
    expect(hitCall?.args).toEqual({ polygons: [HELMET_HIT_POLYGON] });
    for (const [x, y] of HELMET_HIT_POLYGON) {
      expect(x).toBeGreaterThanOrEqual(0);
      expect(x).toBeLessThanOrEqual(1);
      expect(y).toBeGreaterThanOrEqual(0);
      expect(y).toBeLessThanOrEqual(1);
    }

    await vi.waitFor(() => {
      expect(mount.querySelector("#eye-left")?.getAttribute("fill")).toBe("#22d3ee");
    });

    // Bot transitions to working -> amber glow
    transport.emitEvent("bs://world-delta", {
      type: "entity_upserted",
      entity: {
        entity_kind: "bot",
        id: "bot_main",
        node_id: "node_local",
        project_id: "proj_acme",
        name: "Main",
        state: "working",
        activity: "editing",
        paused: false,
      },
    });
    expect(mount.querySelector("#eye-left")?.getAttribute("fill")).toBe("#f5a623");

    // Bot transitions to needs_input -> crimson glow + alert pill
    transport.emitEvent("bs://world-delta", {
      type: "entity_upserted",
      entity: {
        entity_kind: "bot",
        id: "bot_main",
        node_id: "node_local",
        project_id: "proj_acme",
        name: "Main",
        state: "needs_input",
        activity: "waiting_human",
        paused: false,
      },
    });
    expect(mount.querySelector("#eye-left")?.getAttribute("fill")).toBe("#f05a5a");
    expect(
      mount.querySelector('[data-testid="hud-alert-pill"]')?.textContent,
    ).toBe("1");

    // Power throttle 0 FPS pauses animation loop
    transport.emitEvent("bs://power-throttle", { target_fps: 0, reason: "occluded" });
    expect(ctrl.isAnimationPaused()).toBe(true);

    mount.querySelector<HTMLButtonElement>('[data-action="open-chat"]')?.click();
    expect(host.state).toMatchObject({ open: true, kind: "bot_chat" });

    ctrl.destroy();
    store.disconnect();
  });

  it("review-3 U11: the Iron HUD can be moved, hidden and configured", async () => {
    let saved: Record<string, unknown> | null = null;
    transport.onInvoke("plugin_get_settings", () => ({
      plugin_id: "bundled.skin-iron-hud",
      schema: { eye_idle_color: { type: "string", label: "Idle Eye Glow Color" } },
      values: { eye_idle_color: "#38bdf8" },
    }));
    transport.onInvoke("plugin_save_settings", (args) => {
      saved = (args?.values ?? null) as Record<string, unknown> | null;
      return null;
    });
    transport.onInvoke("skin_window_start_drag", () => null);
    transport.onInvoke("skin_window_hide", () => null);
    transport.onInvoke("skin_activate", () => null);
    const idleSnap = createSampleSnapshot();
    idleSnap.bots = idleSnap.bots.map((b) => ({ ...b, state: "idle", activity: "idle" }));
    idleSnap.sessions = [];
    transport.onInvoke("world_get_snapshot", () => idleSnap);

    const sdk = createSkinSdk({ client, store, drawerHost: host });
    await store.connect();
    const mount = document.createElement("div");
    document.body.appendChild(mount);
    const ctrl = mountIronHud(mount, { sdk, autoConnect: false });

    // Drag handle starts a native window drag.
    mount
      .querySelector('[data-action="drag-hud"]')
      ?.dispatchEvent(new MouseEvent("mousedown", { button: 0, bubbles: true }));
    expect(transport.calls.some((c) => c.cmd === "skin_window_start_drag")).toBe(true);

    // Hide control hides the window.
    mount.querySelector<HTMLButtonElement>('[data-action="hide-hud"]')?.click();
    expect(transport.calls.some((c) => c.cmd === "skin_window_hide")).toBe(true);

    // Dashboard control switches back to the Classic Dashboard skin.
    mount.querySelector<HTMLButtonElement>('[data-action="switch-to-dashboard"]')?.click();
    const activate = transport.calls.find((c) => c.cmd === "skin_activate");
    expect(activate?.args).toEqual({ skin_id: "bundled.skin-classic-dashboard" });

    // Settings open the settings form for the HUD's own package.
    const before = transport.calls.length;
    mount.querySelector<HTMLButtonElement>('[data-action="open-hud-settings"]')?.click();
    expect(host.state).toMatchObject({ open: true, kind: "plugin_settings" });
    // With a drawer open the whole window takes clicks.
    const hit = transport.calls
      .slice(before)
      .filter((c) => c.cmd === "skin_set_hit_regions")
      .pop();
    expect((hit?.args?.polygons as unknown[]).length).toBe(2);

    const form = host.shadowRoot?.querySelector("bs-plugin-settings-form") as
      | (HTMLElement & { saveSettings(): Promise<void> })
      | null;
    expect(form).toBeTruthy();
    await vi.waitFor(() => {
      expect(form?.shadowRoot?.querySelector('[data-setting-input="eye_idle_color"]')).toBeTruthy();
    });
    const input = form?.shadowRoot?.querySelector<HTMLInputElement>(
      '[data-setting-input="eye_idle_color"]',
    );
    if (!input || !form) throw new Error("settings input missing");
    input.value = "#22c55e";
    input.dispatchEvent(new Event("input"));
    await form.saveSettings();
    expect(saved).toEqual({ eye_idle_color: "#22c55e" });
    expect(mount.querySelector("#eye-left")?.getAttribute("fill")).toBe("#22c55e");

    ctrl.destroy();
    store.disconnect();
  });

  it("T7.3: mounts skin-rpg-islands, lays out multi-project/subagent world, obeys FPS throttle, and opens drawers", async () => {
    const snap = createSampleSnapshot();
    snap.projects.push({
      id: "proj_mobile",
      name: "Mobile App",
      node_id: "node_local",
      pending_config_trust: false,
    });
    snap.sessions.push({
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
    transport.onInvoke("world_get_snapshot", () => snap);

    const sdk = createSkinSdk({ client, store, drawerHost: host });
    await store.connect();

    const mount = document.createElement("div");
    document.body.appendChild(mount);
    const ctrl = mountRpgIslands(mount, {
      sdk,
      autoConnect: false,
      mountsByProject: {
        proj_acme: [
          { kind: "ssh_dir", host: "staging.internal", path: "/srv/app", credential: "{{BS_SECRET:ssh}}" },
          { kind: "google_drive", folder_id: "folder_1234", credential: "{{BS_SECRET:gdrive}}" },
          { kind: "linear", team: "ACME", credential: "{{BS_SECRET:linear}}" },
        ],
      },
    });

    const layout = ctrl.worldCanvas.getLayout();
    expect(layout.projectId).toBe("proj_acme");
    expect(layout.entities.some((e) => e.kind === "command_tent")).toBe(true);
    expect(layout.entities.some((e) => e.kind === "quest_board")).toBe(true);
    expect(layout.entities.filter((e) => e.kind === "portal")).toHaveLength(3);
    expect(layout.entities.filter((e) => e.kind === "hero")).toHaveLength(2);
    expect(layout.entities.filter((e) => e.kind === "watchtower")).toHaveLength(1);
    expect(layout.entities.filter((e) => e.kind === "minion")).toHaveLength(1);
    expect(layout.projectiles.length).toBeGreaterThanOrEqual(1);

    const monster = layout.entities.find((e) => e.id === "sess_task_1");
    expect(monster?.kind).toBe("monster");
    expect(monster?.hp).toBeCloseTo(0.35, 2);

    // Complete active subagent via WorldDelta -> minion vanishes
    transport.emitEvent("bs://world-delta", {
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
    });
    expect(
      ctrl.worldCanvas.getLayout().entities.filter((e) => e.kind === "minion"),
    ).toHaveLength(0);

    // Power throttle 0 FPS pauses canvas loop
    transport.emitEvent("bs://power-throttle", { target_fps: 0 });
    expect(ctrl.worldCanvas.isPaused()).toBe(true);

    // Clicking Quest Board, Monster, and Hero opens exact drawers
    const questBoard = ctrl.worldCanvas
      .getLayout()
      .entities.find((e) => e.kind === "quest_board");
    expect(questBoard).toBeTruthy();
    if (questBoard) ctrl.activateEntity(questBoard);
    expect(host.state).toMatchObject({ open: true, kind: "workflow_launcher" });

    if (monster) ctrl.activateEntity(monster);
    expect(host.state).toMatchObject({ open: true, kind: "session_inspector" });

    const hero = ctrl.worldCanvas
      .getLayout()
      .entities.find((e) => e.id === "bot_main");
    if (hero) ctrl.activateEntity(hero);
    expect(host.state).toMatchObject({ open: true, kind: "bot_chat" });

    // Switch island to proj_mobile
    mount
      .querySelector<HTMLButtonElement>('[data-island-project-id="proj_mobile"]')
      ?.click();
    expect(ctrl.worldCanvas.getLayout().projectId).toBe("proj_mobile");

    ctrl.destroy();
    store.disconnect();
  });
});
