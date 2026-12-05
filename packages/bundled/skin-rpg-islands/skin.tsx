import {
  BsDrawerHost,
  createSkinSdk,
  type ContextMountSpec,
  type ProjectId,
  type SkinSdkHandle,
} from "@bot-swarm/skin-sdk";
import {
  RpgWorldCanvas,
  computeWorldLayout,
  type WorldRenderEntity,
} from "./world-canvas.js";

export interface RpgIslandsOptions {
  sdk?: SkinSdkHandle;
  autoConnect?: boolean;
  mountsByProject?: Record<string, ContextMountSpec[]>;
}

export interface RpgIslandsController {
  sdk: SkinSdkHandle;
  worldCanvas: RpgWorldCanvas;
  selectProject(projectId: ProjectId): void;
  activateEntity(entity: WorldRenderEntity): void;
  destroy(): void;
}

/** Mounts the spatial 2D Canvas RPG Islands showcase skin driven by `WorldStore` and `@bot-swarm/skin-sdk`. */
export function mountRpgIslands(
  container: HTMLElement,
  opts?: RpgIslandsOptions,
): RpgIslandsController {
  const sdk = opts?.sdk ?? createSkinSdk();
  const { store, client, drawer } = sdk;

  let activeProjectId: ProjectId | undefined = store.getProjects()[0]?.id;
  const mountsByProject = opts?.mountsByProject ?? {};

  const shell = document.createElement("div");
  shell.className = "rpg-shell";

  const bar = document.createElement("header");
  bar.className = "rpg-island-bar";

  const islandsTabs = document.createElement("div");
  islandsTabs.className = "rpg-islands-tabs";
  // Islands are this skin's picture of Projects; say so (review-3 U24).
  islandsTabs.setAttribute("role", "group");
  islandsTabs.setAttribute("aria-label", "Projects");

  const quickActions = document.createElement("div");
  quickActions.className = "rpg-quick-actions";

  /** `meaning` names the feature in Bot Swarm's own terms (tooltip and accessible name). */
  const addQuickBtn = (
    label: string,
    meaning: string,
    action: string,
    fn: () => void,
  ): void => {
    const btn = document.createElement("button");
    btn.type = "button";
    btn.className = "rpg-btn";
    btn.textContent = label;
    btn.title = meaning;
    btn.setAttribute("aria-label", `${label}: ${meaning}`);
    btn.dataset.action = action;
    btn.addEventListener("click", fn);
    quickActions.appendChild(btn);
  };

  addQuickBtn("Quest Board", "Workflows", "open-quest-board", () => {
    drawer.openWorkflowLauncher(activeProjectId);
  });
  addQuickBtn("Portals", "Project context mounts", "open-portals", () => {
    drawer.openContextManager(activeProjectId ?? "proj_default");
  });
  addQuickBtn("Hero Sheet", "Edit Bot", "open-hero-editor", () => {
    const botId = store.getBots(activeProjectId)[0]?.id ?? "bot_main";
    drawer.openBotEditor(botId);
  });
  addQuickBtn("Packages", "Packages and skins", "open-packages", () => {
    drawer.openPackageManager();
  });

  bar.append(islandsTabs, quickActions);

  const stage = document.createElement("main");
  stage.className = "rpg-stage";
  const canvas = document.createElement("canvas");
  canvas.className = "rpg-canvas";
  canvas.width = 1280;
  canvas.height = 760;

  const tooltip = document.createElement("div");
  tooltip.className = "rpg-tooltip";
  // Keyboard equivalent of the mouse world (review-3 U22): focus the map, arrows move
  // between places, Enter opens one; a live region reads out the selection.
  canvas.tabIndex = 0;
  canvas.setAttribute("role", "application");
  canvas.setAttribute("aria-roledescription", "world map");
  canvas.setAttribute(
    "aria-label",
    "Project world. Arrow keys move between places and Bots, Enter or Space opens the selected one, Escape clears the selection.",
  );
  const liveRegion = document.createElement("div");
  liveRegion.className = "rpg-sr-only";
  liveRegion.setAttribute("aria-live", "polite");
  liveRegion.dataset.testid = "rpg-live";
  stage.append(canvas, tooltip, liveRegion);

  const drawerHost =
    drawer.host instanceof BsDrawerHost ? drawer.host : new BsDrawerHost();
  drawerHost.store = store;
  drawerHost.client = client;

  shell.append(bar, stage, drawerHost);
  container.replaceChildren(shell);

  const initialLayout = computeWorldLayout(
    store.getSnapshot(),
    activeProjectId,
    activeProjectId ? mountsByProject[activeProjectId] ?? [] : [],
  );
  const worldCanvas = new RpgWorldCanvas(canvas, initialLayout);

  const activateEntity = (entity: WorldRenderEntity): void => {
    switch (entity.kind) {
      case "command_tent": {
        const botId = store.getBots(activeProjectId)[0]?.id ?? "bot_main";
        drawer.openBotChat(botId, { projectId: activeProjectId });
        break;
      }
      case "hero": {
        if (entity.botId) {
          drawer.openBotChat(entity.botId, { projectId: activeProjectId });
        }
        break;
      }
      case "quest_board": {
        drawer.openWorkflowLauncher(activeProjectId);
        break;
      }
      case "portal": {
        drawer.openContextManager(activeProjectId ?? "proj_default");
        break;
      }
      case "monster":
      case "watchtower":
      case "minion": {
        if (entity.sessionId) {
          drawer.openSessionInspector(entity.sessionId);
        }
        break;
      }
    }
  };

  const renderIslandTabs = (): void => {
    const projects = store.getProjects();
    if (!activeProjectId && projects.length > 0) {
      activeProjectId = projects[0].id;
    }
    const buttons: HTMLElement[] = [];
    for (const proj of projects) {
      const btn = document.createElement("button");
      btn.type = "button";
      btn.className = "rpg-btn";
      btn.dataset.islandProjectId = proj.id;
      btn.dataset.active = String(proj.id === activeProjectId);
      btn.textContent = `🏝 ${proj.name}`;
      btn.title = `Project: ${proj.name}`;
      btn.setAttribute("aria-pressed", String(proj.id === activeProjectId));
      btn.addEventListener("click", () => {
        selectProject(proj.id);
      });
      buttons.push(btn);
    }
    islandsTabs.replaceChildren(...buttons);
  };

  const syncWorld = (): void => {
    renderIslandTabs();
    const mounts = activeProjectId ? mountsByProject[activeProjectId] ?? [] : [];
    const layout = computeWorldLayout(
      store.getSnapshot(),
      activeProjectId,
      mounts,
      canvas.width,
      canvas.height,
    );
    worldCanvas.setLayout(layout);
    worldCanvas.setTargetFps(store.getPowerThrottle().target_fps);
  };

  const selectProject = (projectId: ProjectId): void => {
    activeProjectId = projectId;
    syncWorld();
  };

  canvas.addEventListener("click", (ev) => {
    const rect = canvas.getBoundingClientRect();
    const scaleX = rect.width > 0 ? canvas.width / rect.width : 1;
    const scaleY = rect.height > 0 ? canvas.height / rect.height : 1;
    const x = (ev.clientX - rect.left) * scaleX;
    const y = (ev.clientY - rect.top) * scaleY;
    const hit = worldCanvas.hitTest(x, y);
    if (hit) {
      activateEntity(hit);
    }
  });

  canvas.addEventListener("mousemove", (ev) => {
    const rect = canvas.getBoundingClientRect();
    const scaleX = rect.width > 0 ? canvas.width / rect.width : 1;
    const scaleY = rect.height > 0 ? canvas.height / rect.height : 1;
    const x = (ev.clientX - rect.left) * scaleX;
    const y = (ev.clientY - rect.top) * scaleY;
    const hit = worldCanvas.hitTest(x, y);
    if (hit?.intentTooltip) {
      tooltip.style.display = "block";
      tooltip.style.left = `${ev.clientX - rect.left + 12}px`;
      tooltip.style.top = `${ev.clientY - rect.top + 12}px`;
      tooltip.textContent = hit.intentTooltip;
    } else {
      tooltip.style.display = "none";
    }
  });

  const describe = (entity: WorldRenderEntity): string =>
    entity.intentTooltip ? `${entity.label}: ${entity.intentTooltip}` : entity.label;

  /** Moves the keyboard selection by `step` through the entities, wrapping around. */
  const moveFocus = (step: number): void => {
    const entities = worldCanvas.getLayout().entities;
    if (entities.length === 0) {
      liveRegion.textContent = "Nothing on this island yet.";
      return;
    }
    const current = worldCanvas.getFocusedEntity();
    const idx = current ? entities.findIndex((e) => e.id === current.id) : -1;
    const next =
      idx < 0
        ? step > 0
          ? 0
          : entities.length - 1
        : (idx + step + entities.length) % entities.length;
    const entity = entities[next];
    worldCanvas.setFocusedEntity(entity.id);
    liveRegion.textContent = `${describe(entity)} (${next + 1} of ${entities.length})`;
  };

  canvas.addEventListener("keydown", (ev) => {
    switch (ev.key) {
      case "ArrowRight":
      case "ArrowDown":
        ev.preventDefault();
        moveFocus(1);
        break;
      case "ArrowLeft":
      case "ArrowUp":
        ev.preventDefault();
        moveFocus(-1);
        break;
      case "Home":
        ev.preventDefault();
        worldCanvas.setFocusedEntity(null);
        moveFocus(1);
        break;
      case "Enter":
      case " ": {
        const entity = worldCanvas.getFocusedEntity();
        if (entity) {
          ev.preventDefault();
          activateEntity(entity);
        }
        break;
      }
      case "Escape":
        if (worldCanvas.getFocusedEntity()) {
          worldCanvas.setFocusedEntity(null);
          liveRegion.textContent = "";
        }
        break;
    }
  });

  // Less motion when the user asks for it (review-3 U22).
  const motionQuery =
    typeof window !== "undefined" && typeof window.matchMedia === "function"
      ? window.matchMedia("(prefers-reduced-motion: reduce)")
      : null;
  const onMotionChange = (): void => worldCanvas.setReducedMotion(Boolean(motionQuery?.matches));
  motionQuery?.addEventListener?.("change", onMotionChange);

  const unsub = store.subscribe(() => syncWorld());
  syncWorld();
  onMotionChange();
  worldCanvas.start();

  if (opts?.autoConnect !== false) {
    void store.connect();
  }

  return {
    sdk,
    worldCanvas,
    selectProject,
    activateEntity,
    destroy: () => {
      unsub();
      motionQuery?.removeEventListener?.("change", onMotionChange);
      worldCanvas.stop();
    },
  };
}

if (typeof document !== "undefined") {
  const app = document.getElementById("app");
  if (app) {
    mountRpgIslands(app);
  }
}
